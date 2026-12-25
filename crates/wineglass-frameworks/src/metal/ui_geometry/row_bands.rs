//! Opt-in parallel execution of a single draw. Each worker walks triangles in
//! their original order and owns private rows; derivatives and coverage retain
//! absolute framebuffer coordinates. No GPU work, guest callbacks or resources
//! are reordered across draw calls.
use super::{Plane, ResultT, Tri};
use rayon::prelude::*;
use std::sync::OnceLock;
const MIN_TESTS: usize = 32 * 1024;
const MAX_STAGED: usize = 32 * 1024 * 1024;
fn requested(s: Option<&str>) -> usize {
    match s {
        Some("2") => 2,
        Some("3") => 3,
        Some("4") => 4,
        _ => 1,
    }
}
fn threads() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        let n = requested(
            std::env::var("WINEGLASS_METAL_RASTER_THREADS")
                .ok()
                .as_deref(),
        );
        if n > 1 {
            n.min(std::thread::available_parallelism().map_or(1, |v| v.get()))
        } else {
            1
        }
    })
}
fn pool(n: usize) -> Option<&'static rayon::ThreadPool> {
    static POOL: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(n)
            .thread_name(|i| format!("wineglass-metal-rows-{i}"))
            .build()
            .ok()
    })
    .as_ref()
}
struct Rows {
    format: u64,
    width: usize,
    height: usize,
    bytes: Vec<u8>,
}
impl Rows {
    fn copy(p: &Plane<'_>, lo: usize, hi: usize) -> Option<Self> {
        let row = p.bytes.len().checked_div(p.height)?;
        let slice = p.bytes.get(lo.checked_mul(row)?..hi.checked_mul(row)?)?;
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(slice.len()).ok()?;
        bytes.extend_from_slice(slice);
        Some(Self {
            format: p.format,
            width: p.width,
            height: hi - lo,
            bytes,
        })
    }
    fn view(&mut self) -> Plane<'_> {
        Plane {
            format: self.format,
            width: self.width,
            height: self.height,
            bytes: &mut self.bytes,
        }
    }
    fn publish(&self, p: &mut Plane<'_>, lo: usize) {
        let start = lo * (p.bytes.len() / p.height);
        p.bytes[start..start + self.bytes.len()].copy_from_slice(&self.bytes);
    }
}
struct Work {
    lo: usize,
    hi: usize,
    color: Rows,
    depth: Option<Rows>,
    stencil: Option<Rows>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Plan {
    lo: usize,
    hi: usize,
    bands: usize,
    tests: usize,
}
fn plan(
    n: usize,
    bounds: impl Iterator<Item = [usize; 4]>,
    h: usize,
    total_bytes: usize,
) -> Option<Plan> {
    if n < 2 || h == 0 || total_bytes % h != 0 {
        return None;
    }
    let mut lo = h;
    let mut hi = 0;
    let mut tests = 0usize;
    for [x0, y0, x1, y1] in bounds {
        tests = tests.checked_add(x1.checked_sub(x0)?.checked_mul(y1.checked_sub(y0)?)?)?;
        lo = lo.min(y0);
        hi = hi.max(y1);
    }
    let rows = hi.checked_sub(lo)?;
    if tests < MIN_TESTS || rows < 32 || hi > h {
        return None;
    }
    // Many small triangles can touch a few columns of a very wide attachment.
    // Avoid staging empty columns/rows when there is too little work to pay for it.
    let bytes = (total_bytes / h).checked_mul(rows)?;
    if bytes > MAX_STAGED || bytes > tests.saturating_mul(32) {
        return None;
    }
    let bands = n.min(4).min(rows / 16).min(tests / (MIN_TESTS / 2));
    (bands >= 2).then_some(Plan {
        lo,
        hi,
        bands,
        tests,
    })
}
fn staged<F>(
    pool: &rayon::ThreadPool,
    p: Plan,
    color: &mut Plane<'_>,
    depth: &mut Option<Plane<'_>>,
    stencil: &mut Option<Plane<'_>>,
    draw: &F,
) -> bool
where
    F: Fn(usize, usize, Plane<'_>, Option<Plane<'_>>, Option<Plane<'_>>) -> ResultT<()> + Sync,
{
    let list = (|| -> Option<Vec<Work>> {
        (0..p.bands)
            .map(|i| {
                let lo = p.lo + (p.hi - p.lo) * i / p.bands;
                let hi = p.lo + (p.hi - p.lo) * (i + 1) / p.bands;
                Some(Work {
                    lo,
                    hi,
                    color: Rows::copy(color, lo, hi)?,
                    depth: match depth.as_ref() {
                        Some(v) => Some(Rows::copy(v, lo, hi)?),
                        None => None,
                    },
                    stencil: match stencil.as_ref() {
                        Some(v) => Some(Rows::copy(v, lo, hi)?),
                        None => None,
                    },
                })
            })
            .collect()
    })();
    let Some(mut rows) = list else {
        return false;
    };
    let success = pool.install(|| {
        rows.par_iter_mut()
            .map(|w| {
                draw(
                    w.lo,
                    w.hi,
                    w.color.view(),
                    w.depth.as_mut().map(Rows::view),
                    w.stencil.as_mut().map(Rows::view),
                )
                .is_ok()
            })
            .reduce(|| true, |a, b| a && b)
    });
    if success {
        for w in &rows {
            w.color.publish(color, w.lo);
            if let (Some(a), Some(b)) = (&w.depth, depth.as_mut()) {
                a.publish(b, w.lo);
            }
            if let (Some(a), Some(b)) = (&w.stencil, stencil.as_mut()) {
                a.publish(b, w.lo);
            }
        }
    }
    success
}
fn report(p: Plan, replay: bool) {
    if !crate::metal::ui_probe::enabled() {
        return;
    }
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    static OK: AtomicU32 = AtomicU32::new(0);
    static FAIL: AtomicU32 = AtomicU32::new(0);
    let count = if replay { &FAIL } else { &OK }
        .fetch_add(1, Relaxed)
        .wrapping_add(1);
    if matches!(count, 1 | 64 | 512 | 4096 | 32768) {
        eprintln!("[metal:raster-bands] count={count} workers={} active_rows={} bbox_tests={} scalar_replay={replay}",p.bands,p.hi-p.lo,p.tests);
    }
}
pub(super) fn raster<F>(
    tris: &[Tri],
    mut color: Plane<'_>,
    mut depth: Option<Plane<'_>>,
    mut stencil: Option<Plane<'_>>,
    draw: &F,
) -> ResultT<()>
where
    F: Fn(usize, usize, Plane<'_>, Option<Plane<'_>>, Option<Plane<'_>>) -> ResultT<()> + Sync,
{
    let h = color.height;
    let n = threads();
    if n > 1 {
        let total = color
            .bytes
            .len()
            .saturating_add(depth.as_ref().map_or(0, |p| p.bytes.len()))
            .saturating_add(stencil.as_ref().map_or(0, |p| p.bytes.len()));
        if let Some(p) = plan(n, tris.iter().map(|t| t.bounds), h, total) {
            if let Some(pool) = pool(n) {
                let ok = staged(pool, p, &mut color, &mut depth, &mut stencil, draw);
                report(p, !ok);
                if ok {
                    return Ok(());
                }
            }
        }
    }
    // A real fragment error may leave the preceding primitive/pixel writes
    // visible. Staged output was not published. Replay the original global
    // primitive/row/pixel order to reproduce exactly those writes and error.
    draw(0, h, color, depth, stencil)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn opt_in_threshold_budget_and_sparse_geometry_stay_scalar() {
        for value in [
            None,
            Some(""),
            Some("1"),
            Some("16"),
            Some("0"),
            Some("true"),
        ] {
            assert_eq!(requested(value), 1);
        }
        assert_eq!(requested(Some("4")), 4);
        assert!(plan(4, [[0, 0, 13, 16]].into_iter(), 422, 195 * 422 * 12).is_none());
        assert!(plan(4, [[0, 0, 128, 256]].into_iter(), 4096, 4096 * 4096 * 12).is_none());
        assert!(plan(4, [[0, 0, 4096, 4096]].into_iter(), 4096, 4096 * 4096 * 12).is_none());
        assert_eq!(
            plan(4, [[0, 0, 195, 422]; 2].into_iter(), 422, 195 * 422 * 12)
                .unwrap()
                .bands,
            4
        );
    }
    fn plane(f: u64, w: usize, h: usize, b: &mut [u8]) -> Plane<'_> {
        Plane {
            format: f,
            width: w,
            height: h,
            bytes: b,
        }
    }
    #[test]
    fn failed_worker_discards_staging_and_replays_scalar_partial_writes() {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(3)
            .build()
            .unwrap();
        let seed: Vec<u8> = (0..36).map(|i| (i as u8).wrapping_mul(17)).collect();
        let mut seq = seed.clone();
        let mut par = seed.clone();
        let job = |lo: usize,
                   hi: usize,
                   c: Plane<'_>,
                   _: Option<Plane<'_>>,
                   _: Option<Plane<'_>>|
         -> ResultT<()> {
            for y in lo..hi {
                if y == 5 {
                    return Err("synthetic-fragment-error");
                }
                c.bytes[(y - lo) * 4..(y - lo + 1) * 4].fill((71 + y) as u8);
            }
            Ok(())
        };
        let p = Plan {
            lo: 1,
            hi: 9,
            bands: 3,
            tests: 0,
        };
        assert!(!staged(
            &pool,
            p,
            &mut plane(70, 1, 9, &mut par),
            &mut None,
            &mut None,
            &job
        ));
        assert_eq!(par, seed);
        let a = job(0, 9, plane(70, 1, 9, &mut seq), None, None);
        let b = job(0, 9, plane(70, 1, 9, &mut par), None, None);
        assert_eq!(a, b);
        assert_eq!(a, Err("synthetic-fragment-error"));
        assert_eq!(seq, par);
        assert_eq!(par[16], 75);
        assert_ne!(par[20], 76);
    }
    #[test]
    fn actual_clipped_overlapping_geometry_preserves_blend_depth_and_stencil() {
        use super::super::{
            prepare, raster_rows, FragmentOp, Mip, Raster, Sampler, Stencil, Texture,
        };
        use crate::metal::ui_shader::{FragUniforms, Vertex};
        // Odd global row 5 and 3-way split leave 2x2 quad parity untouched.
        let (w, h) = (47usize, 59usize);
        let v: [Vertex; 4] = std::array::from_fn(|i| {
            let x = (i & 1) as f32;
            let y = (i >> 1) as f32;
            let q = 1. + x * 0.25 + y * 0.125;
            Vertex {
                pos: [
                    (x * 2. - 1.) * q * 1.25,
                    (1. - 2. * y) * q * 1.2,
                    (0.2 + 0.5 * y + 0.2 * x) * q,
                    q,
                ],
                color: [0.3 + 0.5 * x, 0.2 + 0.5 * y, 0.9 - 0.8 * x, 0.2 + 0.65 * x],
                uv: [x, y],
                uv2: [y, x],
                mask: [0.; 4],
                extra: 0.,
                aux: [0.; 6],
                field: [0.; 4],
            }
        });
        let mut r = Raster {
            depth_write: true,
            depth_compare: 6,
            scissor: Some([3, 5, 39, 45]),
            ..Default::default()
        };
        r.blend.enabled = true;
        r.blend.src_rgb = 1;
        r.blend.dst_rgb = 5;
        r.blend.src_alpha = 1;
        r.blend.dst_alpha = 5;
        r.front_stencil = Stencil {
            compare: 7,
            pass: 3,
            depth_fail: 7,
            ..Default::default()
        };
        r.back_stencil = r.front_stencil;
        let tris = prepare(&v, &[0, 1, 2, 2, 1, 3, 0, 2, 3], r, w, h, 260).unwrap();
        let source: Vec<u8> = (0..8 * 8 * 4)
            .map(|i| ((i * 73 + 19) % 256) as u8)
            .collect();
        let ms = [Mip {
            width: 8,
            height: 8,
            bytes: &source,
        }];
        let t = Texture {
            format: 71,
            mips: &ms,
        };
        let samp = Sampler {
            min: 1,
            mag: 1,
            ..Default::default()
        };
        let u = FragUniforms {
            add: [0.; 4],
            clip: [-100., -100., 100., 100.],
            outline: [0.; 4],
            lighting: None,
            sdf: None,
        };
        let job =
            |lo: usize, hi: usize, c: Plane<'_>, d: Option<Plane<'_>>, s: Option<Plane<'_>>| {
                raster_rows(
                    &tris,
                    [w, h],
                    t,
                    samp,
                    None,
                    None,
                    None,
                    r,
                    FragmentOp::Splash,
                    &u,
                    [lo, hi],
                    c,
                    d,
                    s,
                )
            };
        let seed: Vec<u8> = (0..w * h)
            .flat_map(|i| [(i % 249) as u8, 17, 92, 193])
            .collect();
        let z: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                let [a, b, c, d] = ((i % 19) as f32 / 28.).to_le_bytes();
                [a, b, c, d, (i % 13) as u8, 0xa1, 0xb2, 0xc3]
            })
            .collect();
        let mut c0 = seed.clone();
        let mut c1 = seed.clone();
        let mut d0 = z.clone();
        let mut d1 = z.clone();
        job(
            0,
            h,
            plane(81, w, h, &mut c0),
            Some(plane(260, w, h, &mut d0)),
            None,
        )
        .unwrap();
        let p = Plan {
            lo: 5,
            hi: 50,
            bands: 3,
            tests: 0,
        };
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(3)
            .build()
            .unwrap();
        assert!(staged(
            &pool,
            p,
            &mut plane(81, w, h, &mut c1),
            &mut Some(plane(260, w, h, &mut d1)),
            &mut None,
            &job
        ));
        assert_ne!(c0, seed);
        assert_ne!(d0, z);
        assert_eq!(c0, c1);
        assert_eq!(d0, d1);
    }
}
