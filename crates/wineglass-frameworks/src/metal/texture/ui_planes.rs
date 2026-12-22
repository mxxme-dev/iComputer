use super::{Descriptor, Store};
use crate::metal::{render::UiPass, ui_geometry as geo, ui_shader as sh};

// Both aspects of the same packed attachment are being cleared. Test the actual
// bytes, not a remembered color: texture uploads and draws can change any texel.
fn clear_packed_ui(bytes: &mut [u8], format: u64, depth: f64, stencil: u8) -> bool {
    let n = match format {
        255 => 4,
        260 => 8,
        _ => return false,
    };
    if bytes.len() < n || bytes.len() % n != 0 {
        return false;
    }
    let mut pixel = [0u8; 8];
    if format == 255 {
        pixel[..4].copy_from_slice(&((depth * 16777215.).round() as u32).to_le_bytes());
        pixel[3] = stencil;
    } else {
        pixel[..4].copy_from_slice(&(depth as f32).to_le_bytes());
        pixel[4] = stencil;
        // For D32FS8 the last three bytes of *each* texel must survive.
        // A uniform old plane has uniform padding, even when it is nonzero.
        if bytes[8..] != bytes[..bytes.len() - 8] {
            for b in bytes.chunks_exact_mut(8) {
                b[..5].copy_from_slice(&pixel[..5]);
            }
            return true;
        }
        pixel[5..8].copy_from_slice(&bytes[5..8]);
    }
    let value = &pixel[..n];
    if &bytes[..n] == value && (n == 8 || bytes[n..] == bytes[..bytes.len() - n]) {
        return true;
    }
    if value.iter().all(|&b| b == value[0]) {
        bytes.fill(value[0]);
    } else {
        bytes[..n].copy_from_slice(value);
        let mut filled = n;
        while filled < bytes.len() {
            let count = filled.min(bytes.len() - filled);
            bytes.copy_within(..count, filled);
            filled += count;
        }
    }
    true
}

impl Store {
    fn plane_2d(&self, id: u64) -> Option<Descriptor> {
        let d = *self.images.get(&id)?;
        (d.kind == 2 && d.samples == 1 && d.layers == 1 && d.depth == 1).then_some(d)
    }
    fn ensure_ui_plane(&mut self, id: u64) -> Option<Descriptor> {
        let d = self.plane_2d(id)?;
        let n = usize::try_from(d.width.checked_mul(d.height)?.checked_mul(d.bpp()?)?).ok()?;
        if !self.planes.contains_key(&(id, 0, 0)) {
            let total = self.allocated.checked_add(n)?;
            if total > 256 * 1024 * 1024 {
                return None;
            }
            self.planes.insert((id, 0, 0), vec![0; n]);
            self.allocated = total;
        }
        Some(d)
    }
    pub(in crate::metal) fn clear_ui_ds(&mut self, p: UiPass) -> bool {
        if let Some(depth) = p.clear_depth {
            if !depth.is_finite() || !(0.0..=1.0).contains(&depth) {
                return false;
            }
            let Some(d) = self.ensure_ui_plane(p.depth) else {
                return false;
            };
            let bytes = self.planes.get_mut(&(p.depth, 0, 0)).unwrap();
            let stride = match d.format {
                250 => 2,
                252 | 255 => 4,
                260 => 8,
                _ => return false,
            };
            let d16 = ((depth * 65535.).round() as u16).to_le_bytes();
            let d24 = ((depth * 16777215.).round() as u32).to_le_bytes();
            let d32 = (depth as f32).to_le_bytes();
            if p.stencil == p.depth {
                if let Some(s) = p.clear_stencil {
                    if clear_packed_ui(bytes, d.format, depth, s as u8) {
                        return true;
                    }
                }
            }
            for px in bytes.chunks_exact_mut(stride) {
                match d.format {
                    250 => px.copy_from_slice(&d16),
                    255 => px[..3].copy_from_slice(&d24[..3]),
                    _ => px[..4].copy_from_slice(&d32),
                }
            }
        }
        if let Some(value) = p.clear_stencil {
            let Some(d) = self.ensure_ui_plane(p.stencil) else {
                return false;
            };
            let (n, i) = match d.format {
                253 => (1, 0),
                255 => (4, 3),
                260 => (8, 4),
                _ => return false,
            };
            for px in self
                .planes
                .get_mut(&(p.stencil, 0, 0))
                .unwrap()
                .chunks_exact_mut(n)
            {
                px[i] = value as u8
            }
        }
        true
    }
    #[allow(clippy::too_many_arguments)]
    pub(in crate::metal) fn ui_draw(
        &mut self,
        src: u64,
        p: UiPass,
        sampler: geo::Sampler,
        state: geo::Raster,
        shader: geo::FragmentOp,
        uniforms: &sh::FragUniforms,
        vertices: &[sh::Vertex],
        indices: &[u32],
    ) -> Option<()> {
        if p.color == 0 {
            if shader.textured() || p.stencil != 0 || state.write_mask != 0 {
                return None;
            }
            let desc = self.ensure_ui_plane(p.depth)?;
            if !matches!(desc.format, 250 | 252) {
                return None;
            }
            let depth = self.planes.get_mut(&(p.depth, 0, 0))?;
            let width = desc.width as usize;
            let height = desc.height as usize;
            return geo::draw(
                vertices,
                indices,
                geo::Texture {
                    format: 0,
                    mips: &[],
                },
                sampler,
                state,
                shader,
                uniforms,
                geo::Plane {
                    width,
                    height,
                    format: 0,
                    bytes: &mut [],
                },
                Some(geo::Plane {
                    width,
                    height,
                    format: desc.format,
                    bytes: depth,
                }),
                None,
            )
            .ok();
        }
        if (shader.textured() && (src == 0 || [p.color, p.depth, p.stencil].contains(&src)))
            || p.color == p.depth
            || p.color == p.stencil
        {
            return None;
        }
        let source = if shader.textured() {
            Some(self.plane_2d(src)?)
        } else {
            None
        };
        let color = self.ensure_ui_plane(p.color)?;
        let depth = if p.depth != 0 {
            Some(self.ensure_ui_plane(p.depth)?)
        } else {
            None
        };
        let stencil = if p.stencil != 0 && p.stencil != p.depth {
            Some(self.ensure_ui_plane(p.stencil)?)
        } else {
            None
        };
        // Withdraw destinations temporarily to borrow disjoint planes without cloning entire textures.
        let mut c = self.planes.remove(&(p.color, 0, 0))?;
        let mut d = depth.and_then(|desc| self.planes.remove(&(p.depth, 0, 0)).map(|v| (desc, v)));
        let mut s =
            stencil.and_then(|desc| self.planes.remove(&(p.stencil, 0, 0)).map(|v| (desc, v)));
        fn plane<'a>(desc: Descriptor, bytes: &'a mut [u8]) -> geo::Plane<'a> {
            geo::Plane {
                width: desc.width as usize,
                height: desc.height as usize,
                format: desc.format,
                bytes,
            }
        }
        let before =
            (crate::metal::ui_probe::take(5, 6) && c.len() <= 16 * 1024 * 1024).then(|| c.clone());
        let result = (|| {
            let levels = source.map_or(0, |d| if sampler.mip == 0 { 1 } else { d.levels });
            let mut mips = Vec::new();
            for level in 0..levels {
                let source = source?;
                mips.push(geo::Mip {
                    width: (source.width >> level).max(1) as usize,
                    height: (source.height >> level).max(1) as usize,
                    bytes: self.planes.get(&(src, level, 0))?.as_slice(),
                });
            }
            geo::draw(
                vertices,
                indices,
                geo::Texture {
                    format: source.map_or(0, |d| d.format),
                    mips: &mips,
                },
                sampler,
                state,
                shader,
                uniforms,
                plane(color, &mut c),
                d.as_mut().map(|(desc, v)| plane(*desc, v)),
                s.as_mut().map(|(desc, v)| plane(*desc, v)),
            )
            .map_err(|why| {
                eprintln!("[metal] canvas raster rejected: {why}");
            })
            .ok()
        })();
        if let Some(old) = before {
            let count = old
                .chunks_exact(4)
                .zip(c.chunks_exact(4))
                .filter(|(a, b)| {
                    if color.format == 92 {
                        *a != *b
                    } else {
                        a[..3] != b[..3]
                    }
                })
                .count();
            eprintln!("[ui-trace] color target tex={:#x} {}x{} format={} changed_rgb_pixels={} raster_ok={}",p.color,color.width,color.height,color.format,count,result.is_some());
        }
        self.planes.insert((p.color, 0, 0), c);
        if let Some((_, v)) = d {
            self.planes.insert((p.depth, 0, 0), v);
        }
        if let Some((_, v)) = s {
            self.planes.insert((p.stencil, 0, 0), v);
        }
        result
    }
}

#[cfg(test)]
mod packed_clear_tests {
    use super::*;

    fn reference(bytes: &mut [u8], format: u64, depth: Option<f64>, stencil: Option<u32>) {
        let n = if format == 255 { 4 } else { 8 };
        for px in bytes.chunks_exact_mut(n) {
            if let Some(d) = depth {
                if n == 4 {
                    px[..3].copy_from_slice(&((d * 16777215.).round() as u32).to_le_bytes()[..3]);
                } else {
                    px[..4].copy_from_slice(&(d as f32).to_le_bytes());
                }
            }
            if let Some(st) = stencil {
                px[if n == 4 { 3 } else { 4 }] = st as u8;
            }
        }
    }

    #[test]
    fn packed_clear_matches_each_field_and_preserves_every_padding_byte() {
        for format in [255, 260] {
            let n = if format == 255 { 4 } else { 8 };
            for count in [1, 2, 31, 621] {
                for seed in [
                    vec![0; n * count],
                    vec![0xc7; n * count],
                    (0..n * count).map(|i| (i * 13 + 19) as u8).collect(),
                ] {
                    let mut actual = seed.clone();
                    let mut expected = seed;
                    for (d, st) in [(0., 0), (0., 0), (0.25, 255), (-0.0, 7), (1., 9)] {
                        reference(&mut expected, format, Some(d), Some(st));
                        assert!(clear_packed_ui(&mut actual, format, d, st as u8));
                        assert_eq!(actual, expected);
                    }
                }
            }
        }
    }

    #[test]
    fn repeated_clears_observe_draw_writes_and_keep_partial_clears_partial() {
        let mut store = Store::default();
        for (id, format) in [(1, 255), (2, 260)] {
            let n = if format == 255 { 4 } else { 8 };
            store.images.insert(
                id,
                Descriptor {
                    width: 7,
                    height: 9,
                    format,
                    ..Default::default()
                },
            );
            assert!(store.ensure_ui_plane(id).is_some());
            let mut expected = vec![0; 7 * 9 * n];
            for (step, (d, st)) in [
                (Some(0.), Some(0)),
                (Some(0.), Some(0)),
                (None, Some(127)),
                (Some(0.375), None),
                (Some(0.375), Some(127)),
                (Some(1.), Some(511)),
            ]
            .into_iter()
            .enumerate()
            {
                if step == 1 || step == 4 {
                    let i = (step + 8) * n;
                    let raw = store.planes.get_mut(&(id, 0, 0)).unwrap();
                    for j in 0..n {
                        raw[i + j] = 0xa0 + j as u8;
                        expected[i + j] = 0xa0 + j as u8;
                    }
                }
                let p = UiPass {
                    depth: id,
                    stencil: id,
                    clear_depth: d,
                    clear_stencil: st,
                    ..Default::default()
                };
                assert!(store.clear_ui_ds(p));
                reference(&mut expected, format, d, st);
                assert_eq!(store.planes[&(id, 0, 0)], expected);
            }
        }
    }
}
