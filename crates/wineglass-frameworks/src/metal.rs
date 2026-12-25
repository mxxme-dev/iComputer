//! Guest-memory Metal operations and software rendering for supported shader stages.
mod gpu_batch;
mod metadata;
mod programs;
pub(super) mod render;
mod sprite_shader;
mod texture;
mod ui_geometry;
mod ui_probe;
mod ui_shader;
use wineglass_runtime::stubs::{GuestCallback, GuestCallbackResult};

#[derive(Debug, Clone)]
struct Completion {
    invoke: u64,
    bytes: Vec<u8>,
}
pub(super) fn copy_callback(mem: &GuestMemory, ptr: u64) -> Option<(u64, Vec<u8>)> {
    let block = Completion::snapshot(mem, ptr)?;
    Some((block.invoke, block.bytes))
}
impl Completion {
    fn snapshot(mem: &GuestMemory, ptr: u64) -> Option<Self> {
        let invoke = mem.read_u64(ptr.checked_add(16)?).ok()?;
        let descriptor = mem.read_u64(ptr.checked_add(24)?).ok()?;
        let size = mem.read_u64(descriptor.checked_add(8)?).ok()?;
        if invoke == 0 || invoke & 3 != 0 || !(32..=65536).contains(&size) {
            return None;
        }
        Some(Self {
            invoke,
            bytes: mem.read_bytes(ptr, size as usize).ok()?,
        })
    }
}
fn completion_chain(
    id: u64,
    blocks: Arc<Vec<Completion>>,
    index: usize,
    mem: &mut GuestMemory,
) -> GuestCallbackResult {
    let Some(block) = blocks.get(index) else {
        return GuestCallbackResult::Return(0);
    };
    let Some(base) = mem.allocate_scratch(block.bytes.len() as u64) else {
        return GuestCallbackResult::Fail("Metal completion allocation failed");
    };
    if mem.write_bytes(base, &block.bytes).is_err() {
        mem.release_scratch(base);
        return GuestCallbackResult::Fail("Metal completion copy failed");
    }
    GuestCallbackResult::Call(
        GuestCallback::new(block.invoke, [base, id, 0, 0, 0, 0, 0, 0], move |_, mem| {
            completion_chain(id, blocks.clone(), index + 1, mem)
        })
        .with_scratch(base),
    )
}
fn finish(id: u64, cmd: &mut Command, mem: &mut GuestMemory) -> StubOutcome {
    if cmd.completions.is_empty() && cmd.scheduled.is_empty() {
        return StubOutcome::Return(0);
    }
    // Software work is synchronous. Preserve registration order within each phase.
    let mut callbacks = std::mem::take(&mut cmd.scheduled);
    callbacks.append(&mut cmd.completions);
    let blocks = Arc::new(callbacks);
    if std::env::var_os("WINEGLASS_METAL_TRACE").is_some() {
        eprintln!(
            "[metal] commit {id:#x} status={} handlers={} invoke={:#x}",
            cmd.status,
            blocks.len(),
            blocks[0].invoke
        );
    }
    match completion_chain(id, blocks, 0, mem) {
        GuestCallbackResult::Call(cb) => StubOutcome::GuestCallback(cb),
        _ => StubOutcome::Return(0),
    }
}
use super::{stub_handler, FrameworkState, GuestMemory, StubOutcome, StubRegistry};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Default)]
pub(super) struct State {
    pub(super) device: Option<u64>,
    textures: texture::Store,
    programs: programs::Programs,
    pub(super) render: render::Render,
    queues: HashSet<u64>,
    buffers: HashMap<u64, (u64, u64)>,
    metadata: metadata::Metadata,
    commands: HashMap<u64, Command>,
    encoders: HashMap<u64, u64>,
    discard_after_encoder: HashMap<u64, [u64; 2]>,
    // Set only for a sampled guest display batch. Counts host-side work,
    // not GPU queue latency or time spent running guest completion callbacks.
    sampled_commits: Option<(u32, std::time::Duration, std::time::Duration)>,
}

impl FrameworkState {
    pub fn begin_metal_commit_sample(&mut self) {
        self.metal.sampled_commits = Some(Default::default());
    }

    pub fn finish_metal_commit_sample(
        &mut self,
    ) -> Option<(u32, std::time::Duration, std::time::Duration)> {
        self.metal.sampled_commits.take()
    }
}

#[derive(Debug, Clone, Default)]
struct Command {
    present: Option<u64>,
    queue: u64,
    status: u64,
    first_error: Option<&'static str>,
    work: Vec<Blit>,
    scheduled: Vec<Completion>,
    completions: Vec<Completion>,
}

impl Command {
    /// Preserve the first failure if a subsequent request uses the failed command.
    fn fail(&mut self, reason: &'static str) -> bool {
        if self.status > 1 || self.first_error.is_some() {
            false
        } else {
            self.first_error = Some(reason);
            true
        }
    }
    fn can_encode(&self) -> bool {
        self.status <= 1 && self.first_error.is_none()
    }
}

#[derive(Debug, Clone)]
enum Blit {
    Fullscreen(programs::FullDraw),
    Canvas(programs::ui_bridge::Draw),
    GpuCanvas(u64, programs::ui_bridge::Draw),
    BeginRender(u64, Result<gpu_batch::ClearPass, &'static str>),
    EndRender(u64),
    DiscardUiDepthStencil([u64; 2]),
    ClearUiDepthStencil(render::UiPass),
    Clear(u64, [u8; 4]),
    Copy(u64, u64, usize),
    Region(texture::RegionCopy),
    Fill(u64, u8, usize),
}

pub(super) use texture::descriptor_2d;
pub(crate) fn set_live_resident_gpu(
    presenter: Option<Arc<wineglass_graphics::resident_present::SharedPresentGpu>>,
) {
    gpu_batch::set_presenter(presenter);
}
pub(super) fn message_with_stack(
    g: &mut FrameworkState,
    sel: &str,
    args: [u64; 8],
    sp: u64,
    mem: &GuestMemory,
) -> Option<StubOutcome> {
    if sel == "copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:sourceSize:toTexture:destinationSlice:destinationLevel:destinationOrigin:"
        && g.objc.object_class(args[0]) == Some("MTLBlitCommandEncoder")
    {
        let owner = g.metal.encoders.get(&args[0])?;
        let command = g.metal.commands.get_mut(owner)?;
        if command.can_encode() {
            match texture::RegionCopy::decode(args, sp, mem) {
                Some(copy) => command.work.push(Blit::Region(copy)),
                None => { command.fail("invalid-region-copy-arguments"); }
            }
        }
        return Some(StubOutcome::Return(0));
    }
    programs::ui_bridge::extended(g, sel, args, sp, mem)
}

pub(super) fn install(reg: &mut StubRegistry, state: Arc<Mutex<FrameworkState>>) {
    reg.register(
        "MTLCreateSystemDefaultDevice",
        stub_handler(move |_, _, _| {
            let mut g = state.lock().unwrap();
            if let Some(id) = g.metal.device {
                return StubOutcome::Return(id);
            }
            eprintln!(
                "[metal] software textures, fullscreen blits and recognized canvas programs enabled"
            );
            let device = g.objc.alloc_object("MTLDevice");
            g.metal.device = Some(device);
            StubOutcome::Return(device)
        }),
    );
}

impl State {
    fn range(&self, buffer: u64, offset: u64, count: u64) -> Option<u64> {
        let &(ptr, size) = self.buffers.get(&buffer)?;
        (offset.checked_add(count)? <= size).then(|| ptr + offset)
    }
}

pub(super) fn message(
    g: &mut FrameworkState,
    sel: &str,
    args: [u64; 8],
    mem: &mut GuestMemory,
) -> Option<StubOutcome> {
    let device = g.metal.device?;
    let [id, _, a, b, c, d, e, ..] = args;
    let ret = |value| Some(StubOutcome::Return(value));
    if let Some(value) = metadata::send(g, sel, args, mem) {
        return ret(value);
    }
    if let Some(value) = programs::send(g, sel, args, mem) {
        return Some(value);
    }
    if let Some(value) = texture::send(g, sel, args, mem) {
        return ret(value);
    }
    if id == device {
        return match sel {
            "maxBufferLength" => ret(64 * 1024 * 1024),
            "supportsTextureSampleCount:" => ret((a == 1) as u64),
            "name" => ret(g.ns_string("iComputer software buffers".into())),
            "newCommandQueue" | "newCommandQueueWithMaxCommandBufferCount:" => {
                let queue = g.objc.alloc_object("MTLCommandQueue");
                g.metal.queues.insert(queue);
                ret(queue)
            }
            "newBufferWithLength:options:" | "newBufferWithBytes:length:options:" => {
                let copy = sel == "newBufferWithBytes:length:options:";
                let len = if copy { b } else { a };
                if len == 0 || len > 64 * 1024 * 1024 {
                    return ret(0);
                }
                let data = if copy {
                    let Ok(bytes) = mem.read_contiguous_bytes(a, len as usize) else {
                        return ret(0);
                    };
                    Some(bytes)
                } else {
                    None
                };
                let Some(ptr) = mem.allocate_scratch(len) else {
                    return ret(0);
                };
                if let Some(bytes) = data {
                    if mem.write_bytes(ptr, &bytes).is_err() {
                        mem.release_scratch(ptr);
                        return ret(0);
                    }
                }
                let buffer = g.objc.alloc_object("MTLBuffer");
                g.metal.buffers.insert(buffer, (ptr, len));
                ret(buffer)
            }
            _ => None,
        };
    }
    if g.metal.queues.contains(&id) {
        return match sel {
            "device" => ret(device),
            "commandBuffer"
            | "commandBufferWithUnretainedReferences"
            | "commandBufferWithDescriptor:" => {
                let cmd = g.objc.alloc_object("MTLCommandBuffer");
                g.metal.commands.insert(
                    cmd,
                    Command {
                        queue: id,
                        ..Default::default()
                    },
                );
                ret(cmd)
            }
            _ => None,
        };
    }
    if let Some(&(ptr, size)) = g.metal.buffers.get(&id) {
        return match sel {
            "device" => ret(device),
            "contents" => ret(ptr),
            "length" | "allocatedSize" => ret(size),
            // Every allocated buffer has CPU-visible guest memory; report shared storage.
            "storageMode" => ret(0),
            _ => None,
        };
    }
    let screen = g.screen();
    // Conservatively do not recycle abandoned drawables while ANY other
    // command buffer or encoder might still hold an encoded texture reference.
    let idle_after_commit = sel == "commit"
        && (g.metal.render.has_abandoned_drawables()
            || g.metal
                .commands
                .get(&id)
                .is_some_and(|cmd| cmd.present.is_some() && cmd.first_error.is_some()))
        && g.metal.encoders.is_empty()
        && g.metal
            .commands
            .iter()
            .all(|(other, cmd)| *other == id || cmd.status >= 4);
    if let Some(cmd) = g.metal.commands.get_mut(&id) {
        return match sel {
            "device" => ret(device),
            "commandQueue" => ret(cmd.queue),
            "addCompletedHandler:" | "addScheduledHandler:" if cmd.status <= 1 => {
                if let Some(block) = Completion::snapshot(mem, a) {
                    if sel == "addScheduledHandler:" {
                        cmd.scheduled.push(block)
                    } else {
                        cmd.completions.push(block)
                    }
                } else {
                    eprintln!("[metal] invalid completion block {a:#x}");
                }
                ret(0)
            }
            // Metal block handlers are registered before commit, even if a
            // previous encode failed. A terminal buffer never accepts a new block.
            "addCompletedHandler:" | "addScheduledHandler:" => ret(0),
            "status" => ret(cmd.status),
            "enqueue" if cmd.status == 0 => {
                cmd.status = 1;
                ret(0)
            }
            "presentDrawable:"
            | "presentDrawable:atTime:"
            | "presentDrawable:afterMinimumDuration:"
                if cmd.can_encode() =>
            {
                cmd.present = Some(a);
                ret(0)
            }
            "renderCommandEncoderWithDescriptor:" if cmd.can_encode() && a != 0 => {
                let enc = g.objc.alloc_object("MTLRenderCommandEncoder");
                g.metal.encoders.insert(enc, id);
                let checked_pass = g.metal.render.checked_ui_pass(a);
                if let Err(why) = checked_pass {
                    if ui_probe::failure("pass", why, 0) {
                        eprintln!("[metal:first-pass-reject] cmd={id:#x} enc={enc:#x} descriptor={a:#x} reason={why} attachments(slot,texture,format,resolve,load,store,level,slice,plane)={:?}",
                            g.metal.render.debug_attachments(a, &g.metal.textures));
                    }
                }
                let pass = checked_pass.ok();
                if pass.is_some() {
                    let discard = g.metal.render.discard_after_pass(a, &g.metal.textures);
                    if discard != [0; 2] {
                        g.metal.discard_after_encoder.insert(enc, discard);
                    }
                }
                if gpu_batch::enabled() {
                    cmd.work
                        .push(Blit::BeginRender(enc, g.metal.render.gpu_clear_pass(a)));
                }
                g.metal
                    .programs
                    .begin(enc, g.metal.render.destination(a), pass);
                if let Some(pass) =
                    pass.filter(|p| p.clear_depth.is_some() || p.clear_stencil.is_some())
                {
                    cmd.work.push(Blit::ClearUiDepthStencil(pass));
                }
                for (texture, color) in g.metal.render.clears(a) {
                    cmd.work.push(Blit::Clear(texture, color));
                }
                ret(enc)
            }
            "blitCommandEncoder" if cmd.can_encode() => {
                let enc = g.objc.alloc_object("MTLBlitCommandEncoder");
                g.metal.encoders.insert(enc, id);
                ret(enc)
            }
            "commit" if cmd.status <= 1 && cmd.first_error.is_some() => {
                // Invalid work never executes. Submission still completes the
                // actual guest blocks once, with an observable error status.
                cmd.status = 5;
                g.metal.metadata.close_groups(id);
                cmd.work.clear();
                if let Some(drawable) = cmd.present.take() {
                    g.metal.render.abandon_drawable(drawable);
                }
                if idle_after_commit {
                    g.metal.render.recycle_abandoned(&g.metal.textures);
                }
                Some(finish(id, cmd, mem))
            }
            "commit" if cmd.status <= 1 => {
                if std::env::var_os("WINEGLASS_METAL_TRACE").is_some() {
                    static COUNT: std::sync::atomic::AtomicU32 =
                        std::sync::atomic::AtomicU32::new(0);
                    if COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 24 {
                        eprintln!(
                            "[commands] {id:#x} pending={:?} work={:?}",
                            g.metal
                                .encoders
                                .iter()
                                .filter(|(_, v)| **v == id)
                                .collect::<Vec<_>>(),
                            cmd.work.iter().take(6).collect::<Vec<_>>()
                        );
                        for op in &cmd.work {
                            match *op {
                                Blit::Clear(tex, _) => eprintln!(
                                    "[target] {tex:#x} {:?}",
                                    g.metal.textures.summary(tex)
                                ),
                                Blit::Fullscreen(draw) => eprintln!(
                                    "[blit] {:#x} {:?} -> {:#x} {:?}",
                                    draw.src,
                                    g.metal.textures.summary(draw.src),
                                    draw.dst,
                                    g.metal.textures.summary(draw.dst)
                                ),
                                _ => {}
                            }
                        }
                    }
                }
                if g.metal.encoders.values().any(|&v| v == id) {
                    cmd.fail("commit-with-unended-encoder");
                    cmd.status = 5;
                    cmd.work.clear();
                    if let Some(drawable) = cmd.present.take() {
                        g.metal.render.abandon_drawable(drawable);
                    }
                    return Some(finish(id, cmd, mem));
                }
                g.metal.metadata.close_groups(id);
                let work_start = g
                    .metal
                    .sampled_commits
                    .as_ref()
                    .map(|_| std::time::Instant::now());
                let mut failed_op = "present-drawable";
                let execution = gpu_batch::execute_work(
                    id,
                    std::mem::take(&mut cmd.work),
                    &mut g.metal.textures,
                    &g.metal.buffers,
                    mem,
                );
                let mut ok = execution.is_ok();
                if let Err(why) = execution {
                    failed_op = why;
                }
                let work_end = work_start.map(|_| std::time::Instant::now());
                let sampled_present = work_end.is_some() && ok && cmd.present.is_some();
                let requested_drawable = cmd.present.take();
                if ok {
                    if let Some(drawable) = requested_drawable {
                        let shown = g.metal.render.present(&g.metal.textures, drawable, screen);
                        ok = shown;
                        if !shown {
                            failed_op = "present-drawable";
                        }
                        if std::env::var_os("WINEGLASS_METAL_TRACE").is_some() {
                            eprintln!("[metal] present {drawable:#x} pixels={shown}");
                        }
                    }
                }
                if let (Some((count, work, present)), Some(t0), Some(t1)) =
                    (g.metal.sampled_commits.as_mut(), work_start, work_end)
                {
                    *count = count.saturating_add(1);
                    *work = work.saturating_add(t1.duration_since(t0));
                    if sampled_present {
                        *present = present.saturating_add(t1.elapsed());
                    }
                }
                if ok {
                    cmd.status = 4;
                } else {
                    let first = cmd.fail(failed_op);
                    cmd.status = 5;
                    if first && ui_probe::failure("execute", failed_op, 0) {
                        eprintln!("[metal:first-command-error] cmd={id:#x} reason={failed_op}");
                    }
                    if let Some(drawable) = requested_drawable {
                        g.metal.render.abandon_drawable(drawable);
                    }
                }
                if idle_after_commit {
                    g.metal.render.recycle_abandoned(&g.metal.textures);
                }
                Some(finish(id, cmd, mem))
            }
            // A second commit never executes work or guest callbacks again.
            "commit" => ret(0),
            "waitUntilCompleted" | "waitUntilScheduled" if cmd.status >= 4 => ret(0),
            "renderCommandEncoderWithDescriptor:" | "computeCommandEncoder" => {
                let previous = cmd.status;
                let reason = if sel == "computeCommandEncoder" {
                    "unsupported-compute-encoder"
                } else if a == 0 {
                    "nil-render-pass-descriptor"
                } else {
                    "render-encoder-on-closed-command"
                };
                cmd.fail(reason);
                let first = cmd.first_error.unwrap_or("none-already-submitted");
                if ui_probe::failure("encoder", first, previous) {
                    eprintln!("[metal:encoder-reject] cmd={id:#x} selector={sel} previous_status={previous} descriptor_nil={} reason={reason} first_command_error={first}", a == 0);
                }
                eprintln!("[metal] unsupported encoder {sel}");
                ret(0)
            }
            _ => None,
        };
    }
    let &owner = g.metal.encoders.get(&id)?;
    if sel.starts_with("draw") {
        g.metal
            .commands
            .get_mut(&owner)?
            .fail("unrecognized-shader-draw");
        eprintln!("[metal] unsupported shader draw {sel}");
        return ret(0);
    }
    let op = match sel {
        "endEncoding" => {
            let discard = g.metal.discard_after_encoder.remove(&id);
            if g.objc.object_class(id) == Some("MTLRenderCommandEncoder") {
                if let Some(cmd) = g.metal.commands.get_mut(&owner) {
                    if cmd.can_encode() {
                        if gpu_batch::enabled() {
                            cmd.work.push(Blit::EndRender(id));
                        }
                        if let Some(planes) = discard {
                            cmd.work.push(Blit::DiscardUiDepthStencil(planes));
                        }
                    }
                }
            }
            g.metal.metadata.close_groups(id);
            g.metal.programs.end(id);
            g.metal.encoders.remove(&id);
            return ret(0);
        }
        "copyFromBuffer:sourceOffset:toBuffer:destinationOffset:size:" => g
            .metal
            .range(a, b, e)
            .zip(g.metal.range(c, d, e))
            .map(|(src, dst)| Blit::Copy(src, dst, e as usize)),
        "fillBuffer:range:value:" => g
            .metal
            .range(a, b, c)
            .map(|dst| Blit::Fill(dst, d as u8, c as usize)),
        _ => return None,
    };
    let cmd = g.metal.commands.get_mut(&owner)?;
    if let Some(op) = op.filter(|_| cmd.can_encode()) {
        cmd.work.push(op);
    } else {
        cmd.fail("invalid-blit-range-or-closed-command");
    }
    ret(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_command_error_survives_secondary_encoder_failure() {
        let mut cmd = Command::default();
        assert!(cmd.fail("unmodeled-depth-bias"));
        assert!(!cmd.fail("render-encoder-on-closed-command"));
        assert_eq!(cmd.status, 0);
        assert!(!cmd.can_encode());
        assert_eq!(cmd.first_error, Some("unmodeled-depth-bias"));
    }
    #[test]
    fn blits_commit_in_order_and_reject_out_of_bounds_ranges() {
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut reg = StubRegistry::new();
        install(&mut reg, state.clone());
        let mut mem = GuestMemory::new();
        let Some(StubOutcome::Return(device)) =
            reg.dispatch("_MTLCreateSystemDefaultDevice", [0; 8], 0, 0, 0, &mut mem)
        else {
            panic!("no device")
        };
        let mut g = state.lock().unwrap();
        let mut send = |id, sel: &str, values: &[u64], mem: &mut GuestMemory| {
            let mut args = [0; 8];
            args[0] = id;
            args[2..2 + values.len()].copy_from_slice(values);
            let Some(StubOutcome::Return(value)) = message(&mut g, sel, args, mem) else {
                panic!("{sel}")
            };
            value
        };
        let queue = send(device, "newCommandQueue", &[], &mut mem);
        let src = send(device, "newBufferWithLength:options:", &[16, 0], &mut mem);
        let dst = send(device, "newBufferWithLength:options:", &[16, 0], &mut mem);
        let ptr = send(dst, "contents", &[], &mut mem);
        let cmd = send(queue, "commandBuffer", &[], &mut mem);
        let enc = send(cmd, "blitCommandEncoder", &[], &mut mem);
        send(enc, "fillBuffer:range:value:", &[src, 4, 8, 42], &mut mem);
        send(
            enc,
            "copyFromBuffer:sourceOffset:toBuffer:destinationOffset:size:",
            &[src, 4, dst, 0, 8],
            &mut mem,
        );
        send(enc, "endEncoding", &[], &mut mem);
        assert_eq!(mem.read_u64(ptr).unwrap(), 0);
        send(cmd, "commit", &[], &mut mem);
        assert_eq!(send(cmd, "status", &[], &mut mem), 4);
        assert_eq!(mem.read_bytes(ptr, 8).unwrap(), [42; 8]);
        let bad = send(queue, "commandBuffer", &[], &mut mem);
        let enc = send(bad, "blitCommandEncoder", &[], &mut mem);
        send(
            enc,
            "fillBuffer:range:value:",
            &[dst, u64::MAX, 8, 255],
            &mut mem,
        );
        send(enc, "endEncoding", &[], &mut mem);
        send(bad, "commit", &[], &mut mem);
        assert_eq!(send(bad, "status", &[], &mut mem), 5);
        assert_eq!(mem.read_bytes(ptr, 8).unwrap(), [42; 8]);
    }
    // Synthetic guest block: out = out*4 + captured_tag; remember true command ID.
    // Exercises guest code via Machine, not a host-only "assume completion".
    fn verify_guest_completion_lifecycle(bad: bool) {
        use wineglass_runtime::{CpuState, Machine, ResolvedImport};
        const CODE: u64 = 0x1100;
        const DESC: u64 = 0x1200;
        const BLOCK: u64 = 0x1300;
        const OUT: u64 = 0x1400;
        const STUB: u64 = 0x3000;
        const CMD: u64 = 0x24;
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x3000);
        for (i, w) in [
            0xf940_1008, // ldr x8,[x0,#32]
            0xf940_0109, // ldr x9,[x8]
            0xf940_140a, // ldr x10,[x0,#40]
            0x8b09_0949, // add x9,x10,x9,lsl #2
            0xf900_0109, // str x9,[x8]
            0xf900_0501, // str x1,[x8,#8]
            0xd65f_03c0, // ret
        ]
        .into_iter()
        .enumerate()
        {
            mem.write_u32(CODE + 4 * i as u64, w).unwrap();
        }
        mem.write_u64(DESC + 8, 48).unwrap();
        mem.write_u64(BLOCK + 16, CODE).unwrap();
        mem.write_u64(BLOCK + 24, DESC).unwrap();
        mem.write_u64(BLOCK + 32, OUT).unwrap();
        let state = Arc::new(Mutex::new(FrameworkState::new()));
        let mut g = state.lock().unwrap();
        g.metal.device = Some(0x20);
        g.metal.commands.insert(CMD, Command::default());
        let send = |g: &mut FrameworkState, m: &mut GuestMemory, id: u64, sel: &str, x: u64| {
            let args = [id, 0, x, 0, 0, 0, 0, 0];
            match message(g, sel, args, m) {
                Some(StubOutcome::Return(v)) => v,
                _ => panic!("{sel}"),
            }
        };
        send(&mut g, &mut mem, CMD, "enqueue", 0);
        if bad {
            let enc = send(&mut g, &mut mem, CMD, "blitCommandEncoder", 0);
            assert!(enc != 0);
            send(&mut g, &mut mem, enc, "drawUnsupportedFixture:", 0);
            send(&mut g, &mut mem, enc, "endEncoding", 0);
            // Failed recording rejects more encoders but is not yet a terminal
            // command. Handler registration must still succeed.
            assert_eq!(
                send(
                    &mut g,
                    &mut mem,
                    CMD,
                    "renderCommandEncoderWithDescriptor:",
                    1
                ),
                0
            );
            assert_eq!(
                g.metal.commands[&CMD].first_error,
                Some("unrecognized-shader-draw")
            );
        }
        assert_eq!(send(&mut g, &mut mem, CMD, "status", 0), 1);
        // Register completion before scheduled on purpose. The order of real
        // callbacks is scheduled(1), then completions(2,3) on both outcomes.
        for (sel, tag) in [
            ("addCompletedHandler:", 2),
            ("addScheduledHandler:", 1),
            ("addCompletedHandler:", 3),
        ] {
            mem.write_u64(BLOCK + 40, tag).unwrap();
            send(&mut g, &mut mem, CMD, sel, BLOCK);
        }
        mem.write_u64(BLOCK + 40, 99).unwrap();
        assert_eq!(g.metal.commands[&CMD].completions.len(), 2);
        assert_eq!(g.metal.commands[&CMD].scheduled.len(), 1);
        assert_eq!(mem.read_u64(OUT).unwrap(), 0);
        drop(g);
        let mut reg = StubRegistry::new();
        let st = state.clone();
        reg.register(
            "metalCommitFixture",
            stub_handler(move |_, m, _| {
                message(
                    &mut st.lock().unwrap(),
                    "commit",
                    [CMD, 0, 0, 0, 0, 0, 0, 0],
                    m,
                )
                .unwrap()
            }),
        );
        let imports = vec![ResolvedImport {
            name: "_metalCommitFixture".into(),
            known: true,
            library: None,
            stub_addr: STUB,
        }];
        let mut machine = Machine::new(CpuState::new(STUB, 0x4000), mem, reg, imports);
        machine.call_guest_callback(STUB, &[], &[], 384).unwrap();
        assert_eq!(machine.memory.read_u64(OUT).unwrap(), 27); // (1*4+2)*4+3
        assert_eq!(machine.memory.read_u64(OUT + 8).unwrap(), CMD);
        {
            let mut g = state.lock().unwrap();
            assert_eq!(
                send(&mut g, &mut machine.memory, CMD, "status", 0),
                if bad { 5 } else { 4 }
            );
            send(
                &mut g,
                &mut machine.memory,
                CMD,
                "addCompletedHandler:",
                BLOCK,
            );
            assert!(g.metal.commands[&CMD].completions.is_empty());
            assert!(g.metal.commands[&CMD].scheduled.is_empty());
        }
        machine.call_guest_callback(STUB, &[], &[], 384).unwrap();
        assert_eq!(machine.memory.read_u64(OUT).unwrap(), 27);
    }
    #[test]
    fn failed_recording_retains_late_guest_completion_blocks_and_submits_only_once() {
        verify_guest_completion_lifecycle(true)
    }
    #[test]
    fn successful_commit_executes_guest_blocks_once_in_phase_order() {
        verify_guest_completion_lifecycle(false)
    }
}

#[cfg(test)]
mod commit_timing_tests {
    use super::*;

    #[test]
    fn failed_clear_preserves_front_and_defers_drawable_reuse_until_idle() {
        use wineglass_graphics::SceneNode;
        let mut g = FrameworkState::new();
        let mut mem = GuestMemory::new();
        g.metal.device = Some(g.objc.alloc_object("MTLDevice"));
        let drawable = render::drawable(&mut g, 1, 2, 2, 70);
        let tex = match render::send(
            &mut g,
            "texture",
            [drawable, 0, 0, 0, 0, 0, 0, 0],
            [0; 8],
            &mut mem,
        )
        .unwrap()
        {
            StubOutcome::Return(v) => v,
            _ => panic!(),
        };
        assert!(g.metal.textures.clear(tex, [255, 0, 0, 255]));
        assert!(g
            .metal
            .render
            .present(&g.metal.textures, drawable, (2., 2.)));
        let old = render::drawable(&mut g, 1, 2, 2, 70);
        assert_eq!(old, drawable);
        let failed = g.objc.alloc_object("MTLCommandBuffer");
        let pending = g.objc.alloc_object("MTLCommandBuffer");
        g.metal.commands.insert(
            failed,
            Command {
                present: Some(old),
                work: vec![Blit::ClearUiDepthStencil(render::UiPass {
                    depth: 0xdead,
                    clear_depth: Some(0.5),
                    ..Default::default()
                })],
                ..Default::default()
            },
        );
        g.metal.commands.insert(pending, Command::default());
        message(&mut g, "commit", [failed, 0, 0, 0, 0, 0, 0, 0], &mut mem).unwrap();
        assert_eq!(g.metal.commands[&failed].status, 5);
        let other = render::drawable(&mut g, 1, 2, 2, 70);
        assert_ne!(other, old);
        message(&mut g, "commit", [pending, 0, 0, 0, 0, 0, 0, 0], &mut mem).unwrap();
        assert_eq!(render::drawable(&mut g, 1, 2, 2, 70), old);
        let pixel = |g: &FrameworkState| -> [u8; 4] {
            match g.metal.render.front.as_ref().unwrap() {
                SceneNode::Surface { draws, .. } => draws[0].texture.as_ref().unwrap().rgba[..4]
                    .try_into()
                    .unwrap(),
                _ => panic!(),
            }
        };
        assert_eq!(pixel(&g), [255, 0, 0, 255]);
        let next = g.objc.alloc_object("MTLCommandBuffer");
        g.metal.commands.insert(
            next,
            Command {
                present: Some(old),
                work: vec![Blit::Clear(tex, [0, 0, 255, 255])],
                ..Default::default()
            },
        );
        message(&mut g, "commit", [next, 0, 0, 0, 0, 0, 0, 0], &mut mem).unwrap();
        assert_eq!(g.metal.commands[&next].status, 4);
        assert_eq!(pixel(&g), [0, 0, 255, 255]);
    }
    #[test]
    fn metal_commit_sample_counts_only_actual_execution_and_resets() {
        let mut g = FrameworkState::new();
        let mut mem = GuestMemory::new();
        g.metal.device = Some(g.objc.alloc_object("MTLDevice"));
        let cmd = g.objc.alloc_object("MTLCommandBuffer");
        g.metal.commands.insert(cmd, Command::default());
        let args = [cmd, 0, 0, 0, 0, 0, 0, 0];
        assert!(g.finish_metal_commit_sample().is_none());
        g.begin_metal_commit_sample();
        message(&mut g, "commit", args, &mut mem).unwrap();
        message(&mut g, "commit", args, &mut mem).unwrap();
        assert_eq!(g.metal.commands[&cmd].status, 4);
        let (commits, _, present) = g.finish_metal_commit_sample().unwrap();
        assert_eq!(commits, 1);
        assert!(present.is_zero());
        assert!(g.finish_metal_commit_sample().is_none());
        g.begin_metal_commit_sample();
        assert_eq!(g.finish_metal_commit_sample(), Some(Default::default()));
    }
}
