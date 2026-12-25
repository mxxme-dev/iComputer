//! Opt-in GPU islands at a real render-encoder boundary. Only an actually
//! cleared pass can establish native D32 contents. A compatible contiguous
//! prefix may be rendered in isolated GPU attachments; its complete result is
//! materialized once before the next CPU operation/guest completion. All other
//! operations replay the original scalar order.
use super::{
    programs::ui_bridge::Draw, render::UiPass, texture::Store, Blit, GuestMemory, HashMap,
};
use std::cell::RefCell;
use std::sync::{Arc, Mutex, OnceLock};
use wineglass_graphics::{
    metal_batch as gpu,
    metal_world_gpu::{CubeLevel, ShadowDepthKey, WorldColorPacket},
    resident_present::SharedPresentGpu,
};

pub(super) fn enabled() -> bool {
    gpu::enabled()
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ClearPass {
    pub pass: UiPass,
    pub color: [u8; 4],
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::metal) struct LoadedPass {
    pub pass: UiPass,
    pub target: gpu::BatchTarget,
    pub color_generation: u64,
    pub depth_generation: u64,
}
#[derive(Clone, Copy)]
enum Initial {
    Clear(ClearPass),
    Loaded(LoadedPass),
}
impl Initial {
    fn pass(self) -> UiPass {
        match self {
            Self::Clear(c) => c.pass,
            Self::Loaded(l) => l.pass,
        }
    }
    fn is_loaded(self) -> bool {
        matches!(self, Self::Loaded(_))
    }
}
#[derive(Clone, Copy)]
pub(in crate::metal) struct CookiePlane {
    pub stamp: gpu::SourceStamp,
    pub sampler: super::ui_geometry::Sampler,
}
pub(in crate::metal) struct Candidate {
    pub cube: u64,
    pub generation: u64,
    pub sampler: super::ui_geometry::Sampler,
    pub shadow: Option<ShadowDepthKey>,
    pub main_cookie: Option<CookiePlane>,
    pub atlas_cookie: Option<CookiePlane>,
    pub packet: WorldColorPacket,
}
type Presenter = Arc<SharedPresentGpu>;
struct WorkerGpu {
    presenter: Option<Presenter>,
    context: Option<gpu::BatchContext>,
    unavailable: bool,
    successful_batches: u64,
    last_stats: Option<gpu::BatchStats>,
}
thread_local! {static GPU:RefCell<Option<WorkerGpu>>=const{RefCell::new(None)};}
pub(crate) fn set_presenter(presenter: Option<Presenter>) {
    if !enabled() {
        return;
    }
    GPU.with(|cell| {
        let mut current = cell.borrow_mut();
        if matches!((&*current,&presenter),(Some(a),Some(b)) if a.presenter.as_ref().is_some_and(|p|Arc::ptr_eq(p,b))) {
            return;
        }
        *current = presenter.map(|presenter| WorkerGpu {
            presenter: Some(presenter),
            context: None,
            unavailable: false,
            successful_batches:0,
            last_stats: None,
        });
    });
}
fn report(reason: &'static str, draws: usize, elapsed: Option<(f64, gpu::BatchStats)>) {
    static COUNTS: OnceLock<Mutex<HashMap<&'static str, (u64, u64)>>> = OnceLock::new();
    let Ok(mut counts) = COUNTS.get_or_init(Default::default).lock() else {
        return;
    };
    let (n, d) = counts.entry(reason).or_default();
    *n = n.saturating_add(1);
    *d = d.saturating_add(draws as u64);
    if matches!(*n, 1 | 64 | 512 | 4096 | 32768) {
        if let Some((ms, stats)) = elapsed {
            eprintln!("[metal:gpu-batch] dispatched=true start={reason} batches={n} draws_total={d} this_draws={draws} gpu_and_readback_ms={ms:.3} source_hits={} source_uploads={} source_upload_bytes={} source_ms={:.3} prepare_ms={:.3} render_readback_ms={:.3}",stats.source_hits,stats.source_uploads,stats.source_upload_bytes,stats.source_ms,stats.prepare_ms,stats.render_readback_ms);
        } else {
            eprintln!("[metal:gpu-batch] dispatched=false count={n} reason={reason} compatible_prefix_draws={draws}");
        }
    }
}

fn scalar(
    cmd: u64,
    op: &Blit,
    store: &mut Store,
    buffers: &HashMap<u64, (u64, u64)>,
    mem: &mut GuestMemory,
) -> Result<(), &'static str> {
    let (ok, failure) = match op {
        Blit::BeginRender(..) | Blit::EndRender(..) => (true, "render-boundary"),
        Blit::DiscardUiDepthStencil(ids) => (
            ids.iter().all(|&id| store.discard_ui_ds_plane(id)),
            "execute-depth-stencil-discard",
        ),
        Blit::ClearUiDepthStencil(pass) => {
            (store.clear_ui_ds(*pass), "execute-depth-stencil-clear")
        }
        Blit::Canvas(draw) | Blit::GpuCanvas(_, draw) => (
            draw.execute(cmd, store, buffers, mem),
            "execute-recognized-draw",
        ),
        Blit::Fullscreen(draw) => (draw.execute(store, buffers, mem), "execute-fullscreen"),
        Blit::Clear(tex, color) => (store.clear(*tex, *color), "execute-color-clear"),
        Blit::Region(copy) => (copy.execute(store).is_some(), "execute-texture-copy"),
        Blit::Copy(src, dst, n) => (
            mem.read_contiguous_bytes(*src, *n)
                .and_then(|bytes| mem.write_contiguous_bytes(*dst, &bytes))
                .is_ok(),
            "execute-buffer-copy",
        ),
        Blit::Fill(dst, value, n) => (
            mem.write_bytes(*dst, &vec![*value; *n]).is_ok(),
            "execute-buffer-fill",
        ),
    };
    if ok {
        Ok(())
    } else {
        Err(failure)
    }
}

const MAX_DRAWS: usize = 256;
// Prefix parsing is deliberately bounded by the actual encoder identity.
// No CPU write or later pass may be moved across the candidate.
fn prefix<'a>(
    work: &'a [Blit],
    encoder: u64,
    clear: ClearPass,
) -> Option<impl Iterator<Item = &'a Draw>> {
    let [first, second, rest @ ..] = work else {
        return None;
    };
    if !matches!(first,Blit::ClearUiDepthStencil(p) if *p==clear.pass)
        || !matches!(second,Blit::Clear(id,color) if *id==clear.pass.color && *color==clear.color)
    {
        return None;
    }
    if !rest
        .iter()
        .take(16384)
        .any(|op| matches!(op,Blit::EndRender(id) if *id==encoder))
    {
        return None;
    }
    Some(
        rest.iter()
            .map_while(move |op| match op {
                Blit::GpuCanvas(id, d) if *id == encoder => Some(d),
                _ => None,
            })
            .take(MAX_DRAWS),
    )
}

fn hardware_ready() -> bool {
    GPU.with(|c| c.borrow().as_ref().is_some_and(|g| !g.unavailable))
}
fn try_island(
    work: &[Blit],
    encoder: u64,
    clear: ClearPass,
    store: &mut Store,
    buffers: &HashMap<u64, (u64, u64)>,
    mem: &GuestMemory,
) -> Result<usize, &'static str> {
    if !hardware_ready() {
        return Err("no-live-hardware-device");
    }
    let target = store
        .gpu_target(clear)
        .ok_or("gpu-target-format-shape-or-budget")?;
    let docs = prefix(work, encoder, clear).ok_or("gpu-missing-clear-order")?;
    execute_candidates(docs, Initial::Clear(clear), target, store, buffers, mem)
        .map(|count| 2 + count)
}
/// Only a consecutive same-encoder run can share loaded native attachments.
fn loaded_run(work: &[Blit], encoder: u64) -> impl Iterator<Item = &Draw> {
    work.iter()
        .map_while(move |op| match op {
            Blit::GpuCanvas(id, draw) if *id == encoder && draw.gpu_static_candidate() => {
                Some(draw)
            }
            _ => None,
        })
        .take(MAX_DRAWS)
}
fn try_loaded(
    work: &[Blit],
    encoder: u64,
    pass: UiPass,
    store: &mut Store,
    buffers: &HashMap<u64, (u64, u64)>,
    mem: &GuestMemory,
) -> Result<usize, &'static str> {
    if !hardware_ready() {
        return Err("no-live-hardware-device");
    }
    let loaded = store
        .gpu_loaded_pass(pass)
        .ok_or("gpu-loaded-target-not-readable-or-uniform-stencil")?;
    execute_candidates(
        loaded_run(work, encoder),
        Initial::Loaded(loaded),
        loaded.target,
        store,
        buffers,
        mem,
    )
}
// Estimate actual covered bounding rectangles cheaply, only to avoid paying
// load/readback overhead for a handful of tiny triangles. It does not change
// geometry, clip, depth or shader execution.
fn enough_loaded_work(candidates: &[Candidate]) -> bool {
    if candidates.len() >= 8 {
        return true;
    }
    let need = if candidates.len() >= 2 { 32768 } else { 65536 };
    let mut tests = 0u64;
    for c in candidates {
        let p = &c.packet;
        let [vx, vy, vw, vh, _, _] = p.raster.viewport;
        let [sx, sy, sw, sh] = p.raster.scissor;
        let lo = [sx as f32, sy as f32];
        let hi = [(sx + sw) as f32, (sy + sh) as f32];
        for tri in p.indices.chunks_exact(3) {
            let mut min = [f32::INFINITY; 2];
            let mut max = [f32::NEG_INFINITY; 2];
            for index in tri {
                let [x, y, _, w] = p.vertices[*index as usize].position;
                if w <= 0. || !w.is_finite() {
                    return true;
                }
                let pt = [vx + (x / w + 1.) * vw * 0.5, vy + (1. - y / w) * vh * 0.5];
                for i in 0..2 {
                    let t = pt[i].clamp(lo[i], hi[i]);
                    min[i] = min[i].min(t);
                    max[i] = max[i].max(t);
                }
            }
            tests = tests.saturating_add(
                ((max[0].ceil() - min[0].floor()).max(0.) as u64)
                    .saturating_mul((max[1].ceil() - min[1].floor()).max(0.) as u64),
            );
            if tests >= need {
                return true;
            }
        }
    }
    false
}
fn execute_candidates<'a>(
    docs: impl Iterator<Item = &'a Draw>,
    initial: Initial,
    target: gpu::BatchTarget,
    store: &mut Store,
    buffers: &HashMap<u64, (u64, u64)>,
    mem: &GuestMemory,
) -> Result<usize, &'static str> {
    let pass = initial.pass();
    let mut candidates = Vec::new();
    let mut bytes = 0usize;
    let mut stop_reason = None;
    for draw in docs {
        let Some(candidate) = draw.capture_gpu(store, buffers, mem, pass, target) else {
            stop_reason = Some(draw.gpu_packet_skip_reason());
            break;
        };
        let p = &candidate.packet;
        bytes = bytes
            .saturating_add(p.vertices.len().saturating_mul(std::mem::size_of::<
                wineglass_graphics::metal_world_gpu::WorldVertex,
            >()))
            .saturating_add(p.indices.len().saturating_mul(4));
        if bytes > 16 * 1024 * 1024 {
            stop_reason = Some("gpu-prefix-vertex-budget");
            break;
        }
        candidates.push(candidate);
    }
    let count = candidates.len();
    if let Some(reason) = stop_reason {
        // Count only actually validated prefix packets, not compiled PSOs.
        // A later unsupported draw stays in the original CPU work list.
        report(reason, count, None);
    }
    if count == 0 || !initial.is_loaded() && count < 2 {
        return Err("gpu-not-enough-compatible-world-draws");
    }
    if initial.is_loaded() && !enough_loaded_work(&candidates) {
        return Err("gpu-loaded-run-too-small");
    }
    // No CPU writes occurred during preparation. Resolve each distinct immutable
    // cube from the current real CPU planes. Dedup keys include generation and
    // number of sampled levels; transient GPU cubes are never reused stale.
    let result = {
        let load = match initial {
            Initial::Clear(_) => None,
            Initial::Loaded(loaded) => Some(
                store
                    .gpu_load_bytes(loaded)
                    .ok_or("gpu-loaded-generation")?,
            ),
        };
        let mut sources = Vec::<(gpu::SourceStamp, u64, Vec<CubeLevel<'_>>)>::new();
        let mut requests = Vec::with_capacity(count);
        let mut shadows: Vec<gpu::BatchShadow<'_>> = Vec::new();
        let mut cookies: Vec<gpu::BatchCookie<'_>> = Vec::new();
        for c in &candidates {
            let stamp = gpu::SourceStamp {
                id: c.cube,
                generation: c.generation,
            };
            if store.generation(c.cube) != Some(c.generation) {
                return Err("gpu-source-generation");
            }
            let i = if let Some(i) = sources.iter().position(|(key, f, levels)| {
                *key == stamp
                    && *f == c.packet.cube_format
                    && levels.len() == c.packet.sampler.levels as usize
            }) {
                i
            } else {
                let (format, faces) = store
                    .world_cube_mips(c.cube, c.sampler)
                    .ok_or("gpu-cube-planes")?;
                if format != c.packet.cube_format || faces.len() != c.packet.sampler.levels as usize
                {
                    return Err("gpu-cube-generation");
                }
                let mut levels = Vec::with_capacity(faces.len());
                for level in &faces {
                    levels.push(CubeLevel {
                        edge: level[0].width as u32,
                        faces: level.map(|m| m.bytes),
                    });
                }
                let i = sources.len();
                sources.push((stamp, format, levels));
                i
            };
            let shadow = if let Some(key) = c.shadow {
                if store.generation(key.texture_id) != Some(key.generation) {
                    return Err("gpu-shadow-generation");
                }
                if let Some(i) = shadows.iter().position(|v| v.key == key) {
                    Some(i)
                } else {
                    let map = store
                        .world_depth_map(key.texture_id)
                        .ok_or("gpu-shadow-plane")?;
                    if map.format != key.format
                        || [map.mip.width as u32, map.mip.height as u32] != key.size
                    {
                        return Err("gpu-shadow-generation-shape");
                    }
                    let i = shadows.len();
                    shadows.push(gpu::BatchShadow {
                        key,
                        bytes: map.mip.bytes,
                    });
                    Some(i)
                }
            } else {
                None
            };
            let mut cookie_index =
                |source: Option<CookiePlane>,
                 spec: Option<wineglass_graphics::metal_world_gpu::WorldCookieTexture>|
                 -> Result<Option<usize>, &'static str> {
                    match (source, spec) {
                        (None, None) => Ok(None),
                        (Some(source), Some(spec)) => {
                            if store.generation(source.stamp.id) != Some(source.stamp.generation) {
                                return Err("gpu-cookie-generation");
                            }
                            if let Some(i) = cookies.iter().position(|v| {
                                v.stamp == source.stamp
                                    && v.format == spec.format
                                    && v.size == spec.size
                            }) {
                                return Ok(Some(i));
                            }
                            let (format, mips) = store
                                .world_cookie_mips(source.stamp.id, source.sampler)
                                .ok_or("gpu-cookie-plane")?;
                            let m = mips.first().ok_or("gpu-cookie-plane")?;
                            let size = [m.width as u32, m.height as u32];
                            if mips.len() != 1 || format != spec.format || size != spec.size {
                                return Err("gpu-cookie-shape");
                            }
                            let i = cookies.len();
                            cookies.push(gpu::BatchCookie {
                                stamp: source.stamp,
                                format,
                                size,
                                bytes: m.bytes,
                            });
                            Ok(Some(i))
                        }
                        _ => Err("gpu-cookie-binding"),
                    }
                };
            let main_cookie = cookie_index(c.main_cookie, c.packet.main_cookie)?;
            let atlas_cookie = cookie_index(c.atlas_cookie, c.packet.atlas_cookie)?;
            requests.push(gpu::BatchDraw {
                packet: &c.packet,
                cube: i,
                shadow,
                main_cookie,
                atlas_cookie,
            });
        }
        let cubes: Vec<_> = sources
            .iter()
            .map(|(stamp, format, levels)| gpu::BatchCube {
                stamp: *stamp,
                format: *format,
                levels,
            })
            .collect();
        GPU.with(|cell| {
            let mut cell = cell.borrow_mut();
            let g = cell.as_mut().ok_or("no-live-hardware-device")?;
            if g.context.is_none() {
                g.context = gpu::BatchContext::from_presenter(
                    g.presenter.as_ref().ok_or("no-live-hardware-device")?,
                );
                if g.context.is_none() {
                    g.unavailable = true;
                    return Err("gpu-world-pipeline-unavailable");
                }
            }
            g.context
                .as_mut()
                .unwrap()
                .render(target, load, &cubes, &shadows, &cookies, &requests)
        })?
    };
    let ms = result.elapsed_ms;
    let stats = result.stats;
    // GPU resource failure cannot damage the existing CPU store because target
    // textures were private. Re-publish only after complete validated readback.
    match initial {
        Initial::Clear(clear) => store.gpu_publish(clear, target, result),
        Initial::Loaded(loaded) => store.gpu_publish_loaded(loaded, result),
    }
    .ok_or("gpu-publish-budget-or-shape")?;
    GPU.with(|c| {
        if let Some(g) = c.borrow_mut().as_mut() {
            g.successful_batches = g.successful_batches.saturating_add(1);
            g.last_stats = Some(stats);
        }
    });
    report(
        if initial.is_loaded() {
            "loaded"
        } else {
            "clear"
        },
        count,
        Some((ms, stats)),
    );
    Ok(count)
}

/// Preserve the established short-circuit contract: earlier successful ops
/// remain observable, later ops do not execute after a scalar command error.
pub(super) fn execute_work(
    cmd: u64,
    work: Vec<Blit>,
    store: &mut Store,
    buffers: &HashMap<u64, (u64, u64)>,
    mem: &mut GuestMemory,
) -> Result<(), &'static str> {
    let mut at = 0;
    while at < work.len() {
        if let Blit::BeginRender(encoder, candidate) = &work[at] {
            if let Ok(clear) = candidate {
                match try_island(&work[at + 1..], *encoder, *clear, store, buffers, mem) {
                    Ok(consumed) => {
                        at += 1 + consumed;
                        continue;
                    }
                    Err(why) => report(why, 0, None),
                }
            } else if let Err(why) = candidate {
                report(why, 0, None);
            }
        }
        if let Blit::GpuCanvas(encoder, draw) = &work[at] {
            if draw.gpu_static_candidate() && hardware_ready() {
                if let Some(pass) = draw.gpu_pass() {
                    // A dynamically unsupported run replays all its original
                    // ops once; never retry the same large failed GPU setup
                    // for every small draw in the run.
                    let run = loaded_run(&work[at..], *encoder).count();
                    if run >= 2 {
                        match try_loaded(&work[at..], *encoder, pass, store, buffers, mem) {
                            Ok(consumed) => {
                                at += consumed;
                                continue;
                            }
                            Err(why) => {
                                report(why, 0, None);
                                for op in &work[at..at + run] {
                                    scalar(cmd, op, store, buffers, mem)?;
                                }
                                at += run;
                                continue;
                            }
                        }
                    }
                }
            }
        }
        scalar(cmd, &work[at], store, buffers, mem)?;
        at += 1;
    }
    Ok(())
}

#[cfg(test)]
pub(in crate::metal) struct HardwareFixtureScope(Option<WorkerGpu>);
#[cfg(test)]
impl Drop for HardwareFixtureScope {
    fn drop(&mut self) {
        GPU.with(|c| *c.borrow_mut() = self.0.take());
    }
}
#[cfg(test)]
pub(in crate::metal) fn install_hardware_fixture(
    context: gpu::BatchContext,
) -> HardwareFixtureScope {
    HardwareFixtureScope(GPU.with(|c| {
        c.borrow_mut().replace(WorkerGpu {
            presenter: None,
            context: Some(context),
            unavailable: false,
            successful_batches: 0,
            last_stats: None,
        })
    }))
}
#[cfg(test)]
pub(in crate::metal) fn fixture_successes() -> u64 {
    GPU.with(|c| c.borrow().as_ref().map_or(0, |g| g.successful_batches))
}

#[cfg(test)]
pub(in crate::metal) fn fixture_force_single_draw_buffers(value: bool) -> Option<()> {
    GPU.with(|c| {
        c.borrow_mut()
            .as_mut()?
            .context
            .as_mut()?
            .fixture_force_single_draw_buffers(value)
    })
}
#[cfg(test)]
pub(in crate::metal) fn fixture_stats() -> Option<gpu::BatchStats> {
    GPU.with(|c| c.borrow().as_ref().and_then(|g| g.last_stats))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn boundaries_and_cpu_blits_preserve_exact_scalar_order() {
        let mut store = Store::default();
        let mut mem = GuestMemory::new();
        let ptr = mem.allocate_scratch(32).unwrap();
        let list = vec![
            Blit::BeginRender(1, Err("fixture-pass")),
            Blit::Fill(ptr, 0x21, 8),
            Blit::Copy(ptr, ptr + 8, 8),
            Blit::EndRender(1),
            Blit::Fill(ptr + 16, 0x44, 8),
        ];
        assert_eq!(
            execute_work(0, list, &mut store, &Default::default(), &mut mem),
            Ok(())
        );
        assert_eq!(
            mem.read_bytes(ptr, 24).unwrap(),
            [0x21; 16].into_iter().chain([0x44; 8]).collect::<Vec<_>>()
        );
        let list = vec![
            Blit::Fill(ptr, 0x55, 8),
            Blit::BeginRender(2, Err("fixture-pass")),
            Blit::Copy(0, ptr, 8),
            Blit::EndRender(2),
            Blit::Fill(ptr + 8, 0x66, 8),
        ];
        assert_eq!(
            execute_work(0, list, &mut store, &Default::default(), &mut mem),
            Err("execute-buffer-copy")
        );
        assert_eq!(
            mem.read_bytes(ptr, 16).unwrap(),
            [0x55; 8].into_iter().chain([0x21; 8]).collect::<Vec<_>>()
        );
    }
    #[test]
    fn only_recorded_clear_pair_can_start_an_island() {
        let p = UiPass {
            color: 1,
            depth: 2,
            stencil: 2,
            clear_depth: Some(0.),
            clear_stencil: Some(9),
        };
        let c = ClearPass {
            pass: p,
            color: [0, 0, 0, 255],
        };
        let mut wrong = p;
        wrong.clear_depth = Some(1.);
        assert!(prefix(
            &[Blit::ClearUiDepthStencil(wrong), Blit::Clear(1, c.color)],
            5,
            c
        )
        .is_none());
        assert!(prefix(
            &[Blit::Clear(1, c.color), Blit::ClearUiDepthStencil(p)],
            5,
            c
        )
        .is_none());
        assert_eq!(
            prefix(
                &[
                    Blit::ClearUiDepthStencil(p),
                    Blit::Clear(1, c.color),
                    Blit::EndRender(5)
                ],
                5,
                c
            )
            .unwrap()
            .count(),
            0
        );
    }
}
