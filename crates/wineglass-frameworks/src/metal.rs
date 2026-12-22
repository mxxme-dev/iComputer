//! Guest-memory Metal operations and software rendering for supported shader stages.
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
    commands: HashMap<u64, Command>,
    encoders: HashMap<u64, u64>,
}

#[derive(Debug, Clone, Default)]
struct Command {
    present: Option<u64>,
    queue: u64,
    status: u64,
    work: Vec<Blit>,
    scheduled: Vec<Completion>,
    completions: Vec<Completion>,
}

#[derive(Debug, Clone)]
enum Blit {
    Fullscreen(programs::FullDraw),
    Canvas(programs::ui_bridge::Draw),
    ClearUiDepthStencil(render::UiPass),
    Clear(u64, [u8; 4]),
    Copy(u64, u64, usize),
    Region(texture::RegionCopy),
    Fill(u64, u8, usize),
}

pub(super) use texture::descriptor_2d;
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
        if command.status <= 1 {
            match texture::RegionCopy::decode(args, sp, mem) {
                Some(copy) => command.work.push(Blit::Region(copy)),
                None => command.status = 5,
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
                    let Ok(bytes) = mem.read_bytes(a, len as usize) else {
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
            _ => None,
        };
    }
    let screen = g.screen();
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
            "status" => ret(cmd.status),
            "enqueue" if cmd.status == 0 => {
                cmd.status = 1;
                ret(0)
            }
            "presentDrawable:"
            | "presentDrawable:atTime:"
            | "presentDrawable:afterMinimumDuration:"
                if cmd.status <= 1 =>
            {
                cmd.present = Some(a);
                ret(0)
            }
            "renderCommandEncoderWithDescriptor:" if cmd.status <= 1 && a != 0 => {
                let enc = g.objc.alloc_object("MTLRenderCommandEncoder");
                g.metal.encoders.insert(enc, id);
                let pass = g.metal.render.ui_pass(a);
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
            "blitCommandEncoder" if cmd.status <= 1 => {
                let enc = g.objc.alloc_object("MTLBlitCommandEncoder");
                g.metal.encoders.insert(enc, id);
                ret(enc)
            }
            "commit" if cmd.status == 5 => {
                cmd.work.clear();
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
                    cmd.status = 5;
                    return Some(finish(id, cmd, mem));
                }
                let mut ok = cmd.work.drain(..).all(|op| match op {
                    Blit::ClearUiDepthStencil(pass) => g.metal.textures.clear_ui_ds(pass),
                    Blit::Canvas(draw) => {
                        draw.execute(&mut g.metal.textures, &g.metal.buffers, mem)
                    }
                    Blit::Fullscreen(draw) => {
                        draw.execute(&mut g.metal.textures, &g.metal.buffers, mem)
                    }
                    Blit::Clear(tex, color) => g.metal.textures.clear(tex, color),
                    Blit::Region(copy) => copy.execute(&mut g.metal.textures).is_some(),
                    Blit::Copy(src, dst, n) => mem
                        .read_bytes(src, n)
                        .and_then(|bytes| mem.write_bytes(dst, &bytes))
                        .is_ok(),
                    Blit::Fill(dst, value, n) => mem.write_bytes(dst, &vec![value; n]).is_ok(),
                });
                if ok {
                    if let Some(drawable) = cmd.present.take() {
                        let shown = g.metal.render.present(&g.metal.textures, drawable, screen);
                        ok = shown;
                        if std::env::var_os("WINEGLASS_METAL_TRACE").is_some() {
                            eprintln!("[metal] present {drawable:#x} pixels={shown}");
                        }
                    }
                }
                cmd.status = if ok { 4 } else { 5 };
                Some(finish(id, cmd, mem))
            }
            "waitUntilCompleted" | "waitUntilScheduled" if cmd.status >= 4 => ret(0),
            "renderCommandEncoderWithDescriptor:" | "computeCommandEncoder" => {
                cmd.status = 5;
                eprintln!("[metal] unsupported encoder {sel}");
                ret(0)
            }
            _ => None,
        };
    }
    let &owner = g.metal.encoders.get(&id)?;
    if sel.starts_with("draw") {
        g.metal.commands.get_mut(&owner)?.status = 5;
        eprintln!("[metal] unsupported shader draw {sel}");
        return ret(0);
    }
    let op = match sel {
        "endEncoding" => {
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
    if let Some(op) = op.filter(|_| cmd.status <= 1) {
        cmd.work.push(op);
    } else {
        cmd.status = 5;
    }
    ret(0)
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
