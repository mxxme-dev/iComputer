use super::{Descriptor, Store};
use crate::metal::ui_probe::execute::Trace;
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
    /// Borrow every actual cube mip face from the texture store. No missing
    /// face can silently become a white/black reflection probe.
    #[allow(dead_code)]
    pub(in crate::metal) fn world_cube_mips(
        &self,
        id: u64,
        sampler: geo::Sampler,
    ) -> Option<(u64, Vec<[geo::Mip<'_>; 6]>)> {
        let d = *self.images.get(&id)?;
        if d.kind != 5 || d.width != d.height || d.depth != 1 || d.layers != 1 || d.samples != 1 {
            return None;
        }
        let mut mips = Vec::new();
        let levels = if sampler.mip == 0 { 1 } else { d.levels };
        for level in 0..levels {
            let mut faces = Vec::with_capacity(6);
            for face in 0..6 {
                let m = geo::Mip {
                    width: (d.width >> level).max(1) as usize,
                    height: (d.height >> level).max(1) as usize,
                    bytes: self.planes.get(&(id, level, face))?.as_slice(),
                };
                faces.push(m);
            }
            mips.push(faces.try_into().ok()?);
        }
        let cube = geo::world_samples::Cube {
            format: d.format,
            faces: &mips,
        };
        cube.valid(sampler).then_some((d.format, mips))
    }
    #[allow(dead_code)]
    pub(in crate::metal) fn world_depth_map(
        &self,
        id: u64,
    ) -> Option<geo::world_samples::DepthMap<'_>> {
        let d = self.plane_2d(id)?;
        let map = geo::world_samples::DepthMap {
            format: d.format,
            mip: geo::Mip {
                width: d.width as usize,
                height: d.height as usize,
                bytes: self.planes.get(&(id, 0, 0))?.as_slice(),
            },
        };
        map.valid().then_some(map)
    }
    #[allow(dead_code)]
    pub(in crate::metal) fn world_cookie_mips(
        &self,
        id: u64,
        sampler: geo::Sampler,
    ) -> Option<(u64, Vec<geo::Mip<'_>>)> {
        let d = self.plane_2d(id)?;
        let levels = if sampler.mip == 0 { 1 } else { d.levels };
        let mips = (0..levels)
            .map(|level| {
                Some(geo::Mip {
                    width: (d.width >> level).max(1) as usize,
                    height: (d.height >> level).max(1) as usize,
                    bytes: self.planes.get(&(id, level, 0))?.as_slice(),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        geo::world_samples::valid_cookie(
            geo::Texture {
                format: d.format,
                mips: &mips,
            },
            sampler,
        )
        .then_some((d.format, mips))
    }
    fn plane_2d(&self, id: u64) -> Option<Descriptor> {
        let d = *self.images.get(&id)?;
        (d.kind == 2 && d.samples == 1 && d.layers == 1 && d.depth == 1).then_some(d)
    }
    fn ensure_ui_plane(&mut self, id: u64) -> Option<Descriptor> {
        self.ensure_ui_plane_checked(id).ok()
    }
    fn ensure_ui_plane_checked(&mut self, id: u64) -> Result<Descriptor, &'static str> {
        let raw = self.images.get(&id).ok_or("missing-texture")?;
        let d = self.plane_2d(id).ok_or("not-single-sample-2d")?;
        let bpp = raw.bpp().ok_or("unsupported-pixel-format")?;
        let n = d
            .width
            .checked_mul(d.height)
            .and_then(|v| v.checked_mul(bpp))
            .and_then(|v| usize::try_from(v).ok())
            .ok_or("plane-size-overflow")?;
        if n == 0 {
            return Err("empty-plane");
        }
        if let Some(bytes) = self.planes.get(&(id, 0, 0)) {
            if bytes.len() != n {
                return Err("plane-size-mismatch");
            }
        } else {
            let total = self.allocated.checked_add(n).ok_or("allocation-overflow")?;
            if total > 256 * 1024 * 1024 {
                return Err("texture-budget-exhausted");
            }
            self.planes.insert((id, 0, 0), vec![0; n]);
            self.allocated = total;
            self.changed(id);
        }
        Ok(d)
    }
    fn ds_clear_failure(&self, p: UiPass, id: u64, reason: &'static str) -> bool {
        let descriptor = self.images.get(&id);
        let shape = descriptor.map_or(0, |d| {
            d.format ^ d.kind.rotate_left(17) ^ d.samples.rotate_left(31)
        });
        if crate::metal::ui_probe::failure("clear-ds", reason, shape) {
            let requested =
                descriptor.and_then(|d| d.width.checked_mul(d.height)?.checked_mul(d.bpp()?));
            eprintln!("[metal:depth-stencil-clear-failed] reason={reason} id={id:#x} descriptor={descriptor:?} depth={:#x} stencil={:#x} clear_depth={:?} clear_stencil={:?} allocated={} requested={requested:?} budget={} planes={} images={}", p.depth,p.stencil,p.clear_depth,p.clear_stencil,self.allocated,256*1024*1024,self.planes.len(),self.images.len());
        }
        false
    }
    pub(in crate::metal) fn transient_ds_target(&self, id: u64) -> bool {
        self.plane_2d(id).is_some_and(|d| {
            matches!(d.format, 250 | 252 | 253 | 255 | 260)
                && (d.usage == 4 || ((d.options >> 4) & 15) == 3)
        })
    }
    pub(in crate::metal) fn allocation_summary(&self) -> (usize, usize, usize) {
        (self.allocated, self.planes.len(), self.images.len())
    }
    /// A valid pass ended with the attachment(s) explicitly marked DontCare.
    /// Drop only undefined level-zero depth/stencil contents, preserve the object,
    /// descriptor, and other subresources. A later clear allocates a fresh plane.
    pub(in crate::metal) fn discard_ui_ds_plane(&mut self, id: u64) -> bool {
        if id == 0 {
            return true;
        }
        if !self.transient_ds_target(id) {
            return false;
        }
        let key = (id, 0, 0);
        let Some(bytes) = self.planes.get(&key) else {
            return true;
        };
        let Some(total) = self.allocated.checked_sub(bytes.len()) else {
            return false;
        };
        self.planes.remove(&key);
        self.allocated = total;
        self.changed(id);
        true
    }
    pub(in crate::metal) fn clear_ui_ds(&mut self, p: UiPass) -> bool {
        if let Some(depth) = p.clear_depth {
            if !depth.is_finite() || !(0.0..=1.0).contains(&depth) {
                return self.ds_clear_failure(p, p.depth, "depth-clear-value-range");
            }
            let d = match self.ensure_ui_plane_checked(p.depth) {
                Ok(d) => d,
                Err(why) => return self.ds_clear_failure(p, p.depth, why),
            };
            self.changed(p.depth);
            let bytes = self.planes.get_mut(&(p.depth, 0, 0)).unwrap();
            let stride = match d.format {
                250 => 2,
                252 | 255 => 4,
                260 => 8,
                _ => return self.ds_clear_failure(p, p.depth, "unsupported-depth-format"),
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
            let d = match self.ensure_ui_plane_checked(p.stencil) {
                Ok(d) => d,
                Err(why) => return self.ds_clear_failure(p, p.stencil, why),
            };
            self.changed(p.stencil);
            let (n, i) = match d.format {
                253 => (1, 0),
                255 => (4, 3),
                260 => (8, 4),
                _ => return self.ds_clear_failure(p, p.stencil, "unsupported-stencil-format"),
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
    pub(in crate::metal) fn world_draw(
        &mut self,
        cube_id: u64,
        shadow_id: u64,
        cookie_id: u64,
        atlas_id: u64,
        cube_sampler: geo::Sampler,
        cookie_sampler: Option<geo::Sampler>,
        base_id: u64,
        base_sampler: Option<geo::Sampler>,
        p: UiPass,
        state: geo::Raster,
        shader: geo::FragmentOp,
        uniforms: &sh::FragUniforms,
        material: &crate::metal::programs::world_graph::Material,
        vertices: &[sh::Vertex],
        indices: &[u32],
        trace: &Trace,
    ) -> Option<()> {
        if !shader.world() || p.color == 0 || [p.depth, p.stencil].contains(&p.color) {
            return None;
        }
        let requires_shadow = material.requires_shadow_map(vertices);
        if material.needs_shadow() {
            material.report_shadow_binding(self.world_depth_map(shadow_id).is_some(), vertices);
        }
        let targets = [p.color, p.depth, p.stencil];
        if cube_id == 0
            || targets.contains(&cube_id)
            || requires_shadow && (shadow_id == 0 || targets.contains(&shadow_id))
        {
            return None;
        }
        if material.diffuse_map()
            && (base_id == 0 || targets.contains(&base_id) || base_sampler.is_none())
        {
            return None;
        }
        if material.needs_cookie()
            && (cookie_id == 0 || targets.contains(&cookie_id) || cookie_sampler.is_none())
        {
            return None;
        }
        if material.needs_atlas() && (atlas_id == 0 || targets.contains(&atlas_id)) {
            return None;
        }
        let color = trace.texture(self.ensure_ui_plane(p.color), "color-target", None)?;
        let depth = if p.depth != 0 {
            Some(trace.texture(self.ensure_ui_plane(p.depth), "depth-target", None)?)
        } else {
            None
        };
        let stencil = if p.stencil != 0 && p.stencil != p.depth {
            Some(trace.texture(self.ensure_ui_plane(p.stencil), "stencil-target", None)?)
        } else {
            None
        };
        self.changed(p.color);
        self.changed(p.depth);
        self.changed(p.stencil);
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
        let result = (|| {
            let cube = if !material.simple() {
                Some(trace.texture(
                    self.world_cube_mips(cube_id, cube_sampler),
                    "cube-map",
                    None,
                )?)
            } else {
                None
            };
            let base = if material.simple() {
                Some((
                    trace.texture(
                        self.world_cookie_mips(cube_id, cube_sampler),
                        "base-map",
                        None,
                    )?,
                    cube_sampler,
                ))
            } else if material.diffuse_map() {
                let s = base_sampler?;
                Some((
                    trace.texture(self.world_cookie_mips(base_id, s), "base-map", None)?,
                    s,
                ))
            } else {
                None
            };
            let depth = if requires_shadow {
                Some(trace.texture(self.world_depth_map(shadow_id), "shadow-map", None)?)
            } else {
                None
            };
            let cookie = if material.needs_cookie() {
                Some(trace.texture(
                    self.world_cookie_mips(cookie_id, cookie_sampler?),
                    "cookie-map",
                    None,
                )?)
            } else {
                None
            };
            let atlas = if material.needs_atlas() {
                Some(trace.texture(
                    self.world_cookie_mips(atlas_id, geo::Sampler::default()),
                    "cookie-atlas",
                    None,
                )?)
            } else {
                None
            };
            let resources = crate::metal::programs::world_graph::Resources {
                cube: cube
                    .as_ref()
                    .map(|(f, faces)| geo::world_samples::Cube { format: *f, faces }),
                base: base
                    .as_ref()
                    .map(|((f, mips), sampler)| (geo::Texture { format: *f, mips }, *sampler)),
                cube_sampler,
                shadow: depth,
                cookie: cookie.as_ref().map(|(f, m)| {
                    (
                        geo::Texture {
                            format: *f,
                            mips: m,
                        },
                        cookie_sampler.unwrap(),
                    )
                }),
                atlas: atlas.as_ref().map(|(f, m)| geo::Texture {
                    format: *f,
                    mips: m,
                }),
            };
            geo::draw_world(
                vertices,
                indices,
                material,
                &resources,
                state,
                shader,
                uniforms,
                plane(color, &mut c),
                d.as_mut().map(|(desc, v)| plane(*desc, v)),
                s.as_mut().map(|(desc, v)| plane(*desc, v)),
            )
            .inspect_err(|&why| trace.raster(why))
            .ok()
        })();
        self.planes.insert((p.color, 0, 0), c);
        if let Some((_, v)) = d {
            self.planes.insert((p.depth, 0, 0), v);
        }
        if let Some((_, v)) = s {
            self.planes.insert((p.stencil, 0, 0), v);
        }
        result
    }
    #[allow(clippy::too_many_arguments)]
    pub(in crate::metal) fn ui_draw(
        &mut self,
        src: u64,
        second: Option<(u64, geo::Sampler)>,
        third: Option<(u64, geo::Sampler)>,
        p: UiPass,
        sampler: geo::Sampler,
        state: geo::Raster,
        shader: geo::FragmentOp,
        uniforms: &sh::FragUniforms,
        vertices: &[sh::Vertex],
        indices: &[u32],
        trace: &Trace,
    ) -> Option<()> {
        if shader.two_textures() != second.is_some() || shader.three_textures() != third.is_some() {
            return None;
        }
        if p.color == 0 {
            if shader.textured() || p.stencil != 0 || state.write_mask != 0 {
                return None;
            }
            let desc = trace.texture(self.ensure_ui_plane(p.depth), "depth-target", None)?;
            if !matches!(desc.format, 250 | 252) {
                return None;
            }
            self.changed(p.depth);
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
            .inspect_err(|&why| trace.raster(why))
            .ok();
        }
        if (shader.textured() && (src == 0 || [p.color, p.depth, p.stencil].contains(&src)))
            || p.color == p.depth
            || p.color == p.stencil
        {
            return None;
        }
        let source3 = if let Some((id, smp)) = third {
            if id == 0 || [p.color, p.depth, p.stencil].contains(&id) {
                return None;
            }
            Some((
                id,
                smp,
                trace.texture(self.plane_2d(id), "sample2-description", None)?,
            ))
        } else {
            None
        };
        let source2 = if let Some((id, smp)) = second {
            if id == 0 || [p.color, p.depth, p.stencil].contains(&id) {
                return None;
            }
            Some((
                id,
                smp,
                trace.texture(self.plane_2d(id), "sample1-description", None)?,
            ))
        } else {
            None
        };
        let source = if shader.textured() {
            Some(trace.texture(self.plane_2d(src), "sample0-description", None)?)
        } else {
            None
        };
        let color = trace.texture(self.ensure_ui_plane(p.color), "color-target", None)?;
        let depth = if p.depth != 0 {
            Some(trace.texture(self.ensure_ui_plane(p.depth), "depth-target", None)?)
        } else {
            None
        };
        let stencil = if p.stencil != 0 && p.stencil != p.depth {
            Some(trace.texture(self.ensure_ui_plane(p.stencil), "stencil-target", None)?)
        } else {
            None
        };
        // Withdraw destinations temporarily to borrow disjoint planes without cloning entire textures.
        self.changed(p.color);
        self.changed(p.depth);
        self.changed(p.stencil);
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
                    bytes: trace
                        .texture(
                            self.planes.get(&(src, level, 0)),
                            "sample0-mip",
                            Some(level as u64),
                        )?
                        .as_slice(),
                });
            }
            let mut mips2 = Vec::new();
            if let Some((id, smp, desc)) = source2 {
                let levels = if smp.mip == 0 { 1 } else { desc.levels };
                for level in 0..levels {
                    mips2.push(geo::Mip {
                        width: (desc.width >> level).max(1) as usize,
                        height: (desc.height >> level).max(1) as usize,
                        bytes: trace
                            .texture(
                                self.planes.get(&(id, level, 0)),
                                "sample1-mip",
                                Some(level as u64),
                            )?
                            .as_slice(),
                    });
                }
            }
            let second = source2.map(|(_, smp, desc)| {
                (
                    geo::Texture {
                        format: desc.format,
                        mips: &mips2,
                    },
                    smp,
                )
            });
            let mut mips3 = Vec::new();
            if let Some((id, smp, desc)) = source3 {
                let levels = if smp.mip == 0 { 1 } else { desc.levels };
                for level in 0..levels {
                    mips3.push(geo::Mip {
                        width: (desc.width >> level).max(1) as usize,
                        height: (desc.height >> level).max(1) as usize,
                        bytes: trace
                            .texture(
                                self.planes.get(&(id, level, 0)),
                                "sample2-mip",
                                Some(level as u64),
                            )?
                            .as_slice(),
                    });
                }
            }
            let third = source3.map(|(_, smp, desc)| {
                (
                    geo::Texture {
                        format: desc.format,
                        mips: &mips3,
                    },
                    smp,
                )
            });
            geo::draw_three(
                vertices,
                indices,
                geo::Texture {
                    format: source.map_or(0, |d| d.format),
                    mips: &mips,
                },
                sampler,
                second,
                third,
                state,
                shader,
                uniforms,
                plane(color, &mut c),
                d.as_mut().map(|(desc, v)| plane(*desc, v)),
                s.as_mut().map(|(desc, v)| plane(*desc, v)),
            )
            .map_err(|why| {
                trace.raster(why);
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
    fn actual_cube_faces_mips_depth_and_cookie_store_views_are_bounded() {
        let mut st = Store::default();
        st.images.insert(
            7,
            Descriptor {
                kind: 5,
                width: 2,
                height: 2,
                levels: 2,
                ..Default::default()
            },
        );
        let s = geo::Sampler {
            mip: 1,
            ..Default::default()
        };
        for l in 0..2 {
            for face in 0..6 {
                let len = if l == 0 { 16 } else { 4 };
                st.planes
                    .insert((7, l, face), vec![((l + 1) * 32 + face) as u8; len]);
            }
        }
        let (f, levels) = st.world_cube_mips(7, s).unwrap();
        let cube = geo::world_samples::Cube {
            format: f,
            faces: &levels,
        };
        assert_eq!(
            cube.sample_level(s, [0., 0., -1.], 6.),
            Some([69. / 255.; 4])
        );
        st.planes.remove(&(7, 1, 5));
        assert!(st.world_cube_mips(7, s).is_none());
        assert!(st.world_cube_mips(7, geo::Sampler::default()).is_some());
        st.drawable(8, 2, 1, 250);
        st.planes.insert((8, 0, 0), vec![0, 0, 255, 255]);
        assert_eq!(
            st.world_depth_map(8).unwrap().compare_ge([0.5, 0.5], 0.5),
            Some(0.5)
        );
        assert!(st.world_cookie_mips(8, s).is_none());
        st.drawable(9, 1, 1, 70);
        assert!(st.world_cookie_mips(9, s).is_none());
        assert!(st.clear(9, [42, 64, 128, 192]));
        assert!(st.world_cookie_mips(9, s).is_some());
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
    fn discard_dontcare_plane_keeps_descriptor_and_restores_exact_budget() {
        let mut store = Store::default();
        for (id, format) in [(1, 252), (2, 260)] {
            store.images.insert(
                id,
                Descriptor {
                    width: 4,
                    height: 4,
                    format,
                    usage: 4,
                    ..Default::default()
                },
            );
        }
        // Account for other existing planes without allocating 256MiB in this fixture.
        store.allocated = 256 * 1024 * 1024 - 64;
        let pass = UiPass {
            depth: 1,
            clear_depth: Some(0.5),
            ..Default::default()
        };
        assert!(store.clear_ui_ds(pass));
        assert_eq!(store.allocated, 256 * 1024 * 1024);
        let blocked = UiPass {
            depth: 2,
            stencil: 2,
            clear_depth: Some(0.25),
            clear_stencil: Some(3),
            ..Default::default()
        };
        assert!(!store.clear_ui_ds(blocked));
        let gen = store.generation(1);
        assert!(store.discard_ui_ds_plane(1));
        assert_eq!(store.allocated, 256 * 1024 * 1024 - 64);
        assert_ne!(store.generation(1), gen);
        assert_eq!(store.images[&1].format, 252);
        assert!(!store.planes.contains_key(&(1, 0, 0)));
        assert!(store.discard_ui_ds_plane(1));
        assert_eq!(store.allocated, 256 * 1024 * 1024 - 64);
        assert!(store.clear_ui_ds(pass));
        assert_eq!(store.allocated, 256 * 1024 * 1024);
        // Explicit shader-read usage makes this target non-transient; keep contents
        // conservatively even if another render pass specifies DontCare.
        store.images.get_mut(&1).unwrap().usage = 5;
        assert!(!store.discard_ui_ds_plane(1));
        assert_eq!(store.allocated, 256 * 1024 * 1024);
        assert!(store.planes.contains_key(&(1, 0, 0)));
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
