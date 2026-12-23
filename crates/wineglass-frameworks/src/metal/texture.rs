//! Software texture storage for ordinary uncompressed Metal surfaces.
mod gpu_store;
mod ui_planes;
use super::{FrameworkState, GuestMemory, HashMap};

#[derive(Clone, Debug, Default)]
pub(super) struct Store {
    descriptors: HashMap<u64, Descriptor>,
    images: HashMap<u64, Descriptor>,
    planes: HashMap<(u64, u64, u64), Vec<u8>>,
    allocated: usize,
    generations: HashMap<u64, u64>,
}

#[derive(Clone, Copy, Debug)]
struct Descriptor {
    format: u64,
    kind: u64,
    width: u64,
    height: u64,
    depth: u64,
    layers: u64,
    levels: u64,
    samples: u64,
    usage: u64,
    options: u64,
}

impl Default for Descriptor {
    fn default() -> Self {
        Self {
            format: 70,
            kind: 2,
            width: 1,
            height: 1,
            depth: 1,
            layers: 1,
            levels: 1,
            samples: 1,
            usage: 0,
            options: 0,
        }
    }
}
impl Descriptor {
    fn bpp(self) -> Option<u64> {
        Some(match self.format {
            1 | 10..=14 | 253 => 1,
            20 | 22..=25 | 30..=34 | 250 => 2,
            53..=55 | 60 | 62..=65 | 70..=74 | 80 | 81 | 90..=94 | 252 | 255 => 4,
            103..=105 | 110 | 112..=115 | 260 => 8,
            123..=125 => 16,
            _ => return None,
        })
    }
    fn valid(self) -> bool {
        self.bpp().is_some()
            && self.samples == 1
            && (1..=16384).contains(&self.width)
            && (1..=16384).contains(&self.height)
            && (1..=2048).contains(&self.layers)
            && match self.kind {
                7 => self.layers == 1 && (1..=2048).contains(&self.depth),
                2 | 3 | 5 | 6 => self.depth == 1,
                _ => false,
            }
            && self.levels > 0
            && self.levels <= u64::from(self.width.max(self.height).max(self.depth).ilog2() + 1)
    }
}

pub(crate) fn descriptor_2d(g: &mut FrameworkState, args: [u64; 8]) -> u64 {
    let [_, _, format, width, height, mip, ..] = args;
    let levels = if mip != 0 {
        u64::from(width.max(height).max(1).ilog2() + 1)
    } else {
        1
    };
    let id = g.objc.alloc_object("MTLTextureDescriptor");
    g.metal.textures.descriptors.insert(
        id,
        Descriptor {
            format,
            width,
            height,
            levels,
            ..Default::default()
        },
    );
    id
}

pub(super) fn send(
    g: &mut FrameworkState,
    sel: &str,
    args: [u64; 8],
    mem: &mut GuestMemory,
) -> Option<u64> {
    let [id, _, a, b, c, d, e, f] = args;
    let store = &mut g.metal.textures;
    if Some(id) == g.metal.device && sel == "newTextureWithDescriptor:" {
        let desc = store.descriptors.get(&a).copied().unwrap_or_default();
        if !store.descriptors.contains_key(&a) || !desc.valid() {
            if std::env::var_os("WINEGLASS_TRACE_METAL").is_some() {
                eprintln!("[metal] unsupported texture {desc:?}");
            }
            return Some(0);
        }
        let tex = g.objc.alloc_object("MTLTexture");
        store.images.insert(tex, desc);
        store.changed(tex);
        return Some(tex);
    }
    let is_descriptor = g.objc.object_class(id) == Some("MTLTextureDescriptor");
    if is_descriptor {
        let desc = store.descriptors.entry(id).or_default();
        match sel {
            "setPixelFormat:" => desc.format = a,
            "setWidth:" => desc.width = a,
            "setHeight:" => desc.height = a,
            "setTextureType:" => desc.kind = a,
            "setDepth:" => desc.depth = a,
            "setArrayLength:" => desc.layers = a,
            "setSampleCount:" => desc.samples = a,
            "setMipmapLevelCount:" => desc.levels = a,
            "setUsage:" => desc.usage = a,
            "setResourceOptions:" => desc.options = a,
            "setStorageMode:" => desc.options = (desc.options & !0xf0) | ((a & 15) << 4),
            "copy" | "copyWithZone:" => {
                let copy = *desc;
                let new_id = g.objc.alloc_object("MTLTextureDescriptor");
                store.descriptors.insert(new_id, copy);
                return Some(new_id);
            }
            _ => return property(*desc, sel),
        };
        return Some(0);
    }
    let desc = *store.images.get(&id)?;
    if sel == "isFramebufferOnly" {
        return Some(0); // Software planes remain CPU-readable.
    }
    if let Some(value) = property(desc, sel) {
        return Some(value);
    }
    Some(match sel {
        "device" => g.metal.device?,
        "replaceRegion:mipmapLevel:withBytes:bytesPerRow:"
        | "replaceRegion:mipmapLevel:slice:withBytes:bytesPerRow:bytesPerImage:"
        | "getBytes:bytesPerRow:fromRegion:mipmapLevel:"
        | "getBytes:bytesPerRow:bytesPerImage:fromRegion:mipmapLevel:slice:" => {
            let (region, level, slice, ptr, stride, image_stride) = match sel {
                "replaceRegion:mipmapLevel:withBytes:bytesPerRow:" => (a, b, 0, c, d, 0),
                "getBytes:bytesPerRow:fromRegion:mipmapLevel:" => (c, d, 0, a, b, 0),
                "getBytes:bytesPerRow:bytesPerImage:fromRegion:mipmapLevel:slice:" => {
                    (d, e, f, a, b, c)
                }
                _ => (a, b, c, d, e, f),
            };
            // AArch64 passes MTLRegion (six NSUInteger fields) indirectly.
            let field = |offset| mem.read_u64(region.checked_add(offset)?).ok();
            let (x, y, z, w, h, depth) = (
                field(0)?,
                field(8)?,
                field(16)?,
                field(24)?,
                field(32)?,
                field(40)?,
            );
            let faces = if matches!(desc.kind, 5 | 6) { 6 } else { 1 };
            if level >= desc.levels
                || slice >= faces * desc.layers
                || depth == 0
                || z.checked_add(depth)? > (desc.depth >> level).max(1)
                || w == 0
                || h == 0
            {
                return None;
            }
            let width = (desc.width >> level).max(1);
            let height = (desc.height >> level).max(1);
            if x.checked_add(w)? > width || y.checked_add(h)? > height {
                return None;
            }
            let bpp = desc.bpp()?;
            let n = w * bpp;
            let extent = (h - 1).checked_mul(stride)?.checked_add(n)?;
            if stride < n
                || (depth > 1 && image_stride < extent)
                || !mem.is_mapped(
                    ptr,
                    (depth - 1).checked_mul(image_stride)?.checked_add(extent)?,
                )
            {
                return None;
            }
            let len = (width * height * bpp) as usize;
            if sel.starts_with("replaceRegion:") {
                store.changed(id);
            }
            for plane_idx in 0..depth {
                let key = (
                    id,
                    level,
                    if desc.kind == 7 { z + plane_idx } else { slice },
                );
                if !store.planes.contains_key(&key) {
                    if store.allocated.checked_add(len)? > 256 * 1024 * 1024 {
                        return None;
                    }
                    store.planes.insert(key, vec![0; len]);
                    store.allocated += len;
                    store.changed(id);
                }
                let plane = store.planes.get_mut(&key)?;
                for row in 0..h {
                    let start = (((y + row) * width + x) * bpp) as usize;
                    let span = &mut plane[start..start + n as usize];
                    let addr = ptr.checked_add(plane_idx * image_stride + row * stride)?;
                    if sel.starts_with("getBytes:") {
                        mem.write_bytes(addr, span).ok()?;
                    } else {
                        span.copy_from_slice(&mem.read_bytes(addr, span.len()).ok()?);
                    }
                }
            }
            0
        }
        _ => return None,
    })
}

fn property(desc: Descriptor, sel: &str) -> Option<u64> {
    Some(match sel {
        "width" => desc.width,
        "height" => desc.height,
        "depth" => desc.depth,
        "pixelFormat" => desc.format,
        "textureType" => desc.kind,
        "sampleCount" => desc.samples,
        "arrayLength" => desc.layers,
        "mipmapLevelCount" => desc.levels,
        "usage" => desc.usage,
        "resourceOptions" => desc.options,
        "storageMode" => (desc.options >> 4) & 15,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn volume_respects_image_stride_and_depth_bounds() {
        let mut g = FrameworkState::new();
        let device = g.objc.alloc_object("MTLDevice");
        g.metal.device = Some(device);
        let mut mem = GuestMemory::new();
        let r = mem.allocate_scratch(128).unwrap();
        for (i, v) in [0, 0, 1, 1, 1, 2].into_iter().enumerate() {
            mem.write_u64(r + i as u64 * 8, v).unwrap();
        }
        let desc = descriptor_2d(&mut g, [0, 0, 70, 1, 1, 0, 0, 0]);
        send(
            &mut g,
            "setTextureType:",
            [desc, 0, 7, 0, 0, 0, 0, 0],
            &mut mem,
        );
        send(&mut g, "setDepth:", [desc, 0, 3, 0, 0, 0, 0, 0], &mut mem);
        let tex = send(
            &mut g,
            "newTextureWithDescriptor:",
            [device, 0, desc, 0, 0, 0, 0, 0],
            &mut mem,
        )
        .unwrap();
        mem.write_u32(r + 48, 3).unwrap();
        mem.write_u32(r + 64, 7).unwrap();
        let write = "replaceRegion:mipmapLevel:slice:withBytes:bytesPerRow:bytesPerImage:";
        let read = "getBytes:bytesPerRow:bytesPerImage:fromRegion:mipmapLevel:slice:";
        assert_eq!(
            send(&mut g, write, [tex, 0, r, 0, 0, r + 48, 4, 16], &mut mem),
            Some(0)
        );
        assert_eq!(
            send(&mut g, read, [tex, 0, r + 80, 4, 8, r, 0, 0], &mut mem),
            Some(0)
        );
        assert_eq!(mem.read_u32(r + 80).unwrap(), 3);
        assert_eq!(mem.read_u32(r + 88).unwrap(), 7);
        mem.write_u64(r + 16, 2).unwrap();
        assert_eq!(
            send(&mut g, read, [tex, 0, r + 80, 4, 8, r, 0, 0], &mut mem),
            None
        );
    }

    #[test]
    fn texture_copy_and_strided_region_round_trip() {
        let mut g = FrameworkState::new();
        let device = g.objc.alloc_object("MTLDevice");
        g.metal.device = Some(device);
        let mut mem = GuestMemory::new();
        let region = mem.allocate_scratch(128).unwrap();
        for (i, v) in [1, 1, 0, 2, 2, 1].into_iter().enumerate() {
            mem.write_u64(region + i as u64 * 8, v).unwrap();
        }
        let src = region + 48;
        let dst = region + 80;
        mem.write_bytes(src, &[42; 20]).unwrap();
        mem.write_bytes(dst, &[99; 20]).unwrap();
        let desc = descriptor_2d(&mut g, [0, 0, 70, 4, 4, 1, 0, 0]);
        let mut call =
            |id, sel: &str, a, b, c, d| send(&mut g, sel, [id, 0, a, b, c, d, 0, 0], &mut mem);
        let copy = call(desc, "copyWithZone:", 0, 0, 0, 0).unwrap();
        call(desc, "setWidth:", 0, 0, 0, 0);
        assert_eq!(
            call(device, "newTextureWithDescriptor:", desc, 0, 0, 0),
            Some(0)
        );
        let tex = call(device, "newTextureWithDescriptor:", copy, 0, 0, 0).unwrap();
        assert_eq!(call(tex, "mipmapLevelCount", 0, 0, 0, 0), Some(3));
        assert_eq!(
            call(
                tex,
                "replaceRegion:mipmapLevel:withBytes:bytesPerRow:",
                region,
                0,
                src,
                12
            ),
            Some(0)
        );
        assert_eq!(
            call(
                tex,
                "getBytes:bytesPerRow:fromRegion:mipmapLevel:",
                dst,
                12,
                region,
                1
            ),
            None
        );
        assert_eq!(
            call(
                tex,
                "getBytes:bytesPerRow:fromRegion:mipmapLevel:",
                dst,
                12,
                region,
                0
            ),
            Some(0)
        );
        assert_eq!(
            mem.read_bytes(dst, 20).unwrap(),
            [[42; 8].as_slice(), &[99; 4], &[42; 8]].concat()
        );
    }
}
impl Store {
    pub(super) fn summary(&self, id: u64) -> Option<(u64, u64, u64, bool)> {
        let d = self.images.get(&id)?;
        Some((
            d.width,
            d.height,
            d.format,
            self.planes.contains_key(&(id, 0, 0)),
        ))
    }
    pub(super) fn format(&self, id: u64) -> Option<u64> {
        Some(self.images.get(&id)?.format)
    }
    pub(super) fn drawable(&mut self, tex: u64, width: u64, height: u64, format: u64) {
        self.changed(tex);
        self.images.insert(
            tex,
            Descriptor {
                width,
                height,
                format,
                usage: 4,
                ..Default::default()
            },
        );
    }
    pub(super) fn clear(&mut self, id: u64, mut color: [u8; 4]) -> bool {
        let Some(desc) = self.images.get(&id).copied() else {
            return false;
        };
        if !matches!(desc.format, 70 | 71 | 80 | 81 | 92) {
            return false;
        }
        let len = (desc.width * desc.height * 4) as usize;
        let key = (id, 0, 0);
        if !self.planes.contains_key(&key) {
            if self.allocated + len > 256 * 1024 * 1024 {
                return false;
            }
            self.planes.insert(key, vec![0; len]);
            self.allocated += len;
        }
        if desc.format == 92 {
            color = pack_float_rgb(color);
        } else if desc.format >= 80 {
            color.swap(0, 2);
        }
        self.changed(id);
        let data = self.planes.get_mut(&key).unwrap();
        data[..4].copy_from_slice(&color);
        let mut filled = 4;
        while filled < data.len() {
            let n = filled.min(data.len() - filled);
            data.copy_within(0..n, filled);
            filled += n;
        }
        true
    }
    pub(super) fn rgba(&self, id: u64) -> Option<([usize; 2], Vec<u8>)> {
        self.rgba_level(id, 0)
    }
    fn rgba_level(&self, id: u64, level: u64) -> Option<([usize; 2], Vec<u8>)> {
        let desc = self.images.get(&id)?;
        if !matches!(desc.format, 70 | 71 | 80 | 81 | 92) {
            return None;
        }
        let mut data = self.planes.get(&(id, level, 0))?.clone();
        if desc.format == 92 {
            for px in data.chunks_exact_mut(4) {
                let value = u32::from_le_bytes(px.try_into().unwrap());
                px.copy_from_slice(&unpack_float_rgb(value));
            }
        } else if desc.format >= 80 {
            for px in data.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
        }
        Some((
            [
                ((desc.width >> level).max(1)) as usize,
                ((desc.height >> level).max(1)) as usize,
            ],
            data,
        ))
    }
}
impl Store {
    #[cfg(test)]
    pub(super) fn fullscreen(&mut self, src: u64, dst: u64, scale: [f32; 4], gamma: bool) -> bool {
        self.draw_fullscreen(src, dst, scale, gamma, 0., Default::default())
    }
    pub(super) fn draw_fullscreen(
        &mut self,
        src: u64,
        dst: u64,
        scale: [f32; 4],
        gamma: bool,
        mip: f32,
        raster: super::programs::Raster,
    ) -> bool {
        let Some(s) = self.images.get(&src).copied() else {
            return false;
        };
        let Some(d) = self.images.get(&dst).copied() else {
            return false;
        };
        if !matches!(d.format, 70 | 71 | 80 | 81 | 92)
            || !matches!(s.format, 70 | 71 | 80 | 81 | 92)
            || !mip.is_finite()
            || !scale.iter().all(|v| v.is_finite())
        {
            return false;
        }
        let level = if raster.sampler.mip_nearest {
            (mip.round().max(0.) as u64).min(s.levels - 1)
        } else {
            0
        };
        let (w, h) = (d.width as usize, d.height as usize);
        let [vx, vy, vw, vh] = raster.viewport.unwrap_or([0., 0., w as f64, h as f64]);
        if ![vx, vy, vw, vh].iter().all(|v| v.is_finite()) || vw < 0. || vh < 0. {
            return false;
        }
        let [sx, sy, sw, sh] = raster.scissor.unwrap_or([0, 0, d.width, d.height]);
        // Coverage is tested at pixel centers, not pixel origins. The UV mapping still
        // uses the original viewport when a scissor clips one side of the triangle.
        let edge = |v: f64, limit: usize| (v - 0.5).ceil().clamp(0., limit as f64) as usize;
        let x0 = edge(vx, w).max(sx.min(d.width) as usize);
        let x1 = edge(vx + vw, w).min(sx.saturating_add(sw).min(d.width) as usize);
        let y0 = edge(vy, h).max(sy.min(d.height) as usize);
        let y1 = edge(vy + vh, h).min(sy.saturating_add(sh).min(d.height) as usize);
        if x1 <= x0 || y1 <= y0 || raster.mask == 0 {
            return true;
        }
        let whole = x0 == 0 && y0 == 0 && x1 == w && y1 == h && raster.mask == 15;
        let encode = |c: u8| {
            let v = c as f32 / 255.;
            ((if v <= 0.0031308 {
                12.92 * v
            } else {
                1.055 * v.powf(1. / 2.4) - 0.055
            }) * 255.)
                .round() as u8
        };
        // Most splash frames consist entirely of one packed HDR clear. This check is
        // also valid for cropped UVs, but never when some destination pixels/channels survive.
        if whole && s.format == 92 {
            if let Some(data) = self.planes.get(&(src, level, 0)) {
                if data.len() >= 4 && data[4..] == data[..data.len() - 4] {
                    let mut color =
                        unpack_float_rgb(u32::from_le_bytes(data[..4].try_into().unwrap()));
                    if gamma {
                        for c in &mut color[..3] {
                            *c = encode(*c)
                        }
                    }
                    return self.clear(dst, color);
                }
            }
        }
        let Some(([tw, th], pixels)) = self.rgba_level(src, level) else {
            return false;
        };
        // A draw updates, rather than clears, its destination. Allocate lazily only
        // for an uninitialized plane. Keep channels excluded by writeMask unchanged.
        if !self.planes.contains_key(&(dst, 0, 0)) && !self.clear(dst, [0; 4]) {
            return false;
        }
        self.changed(dst);
        let plane = self.planes.get_mut(&(dst, 0, 0)).unwrap();
        let axis = |i: usize, origin: f64, extent: f64, dim: usize, factor: f32, bias: f32| {
            let uv = ((i as f64 + 0.5 - origin) / extent) as f32;
            let scaled = (uv * factor + bias) * dim as f32;
            if !raster.sampler.linear {
                let nearest = scaled.floor().clamp(0., (dim - 1) as f32) as usize;
                return (nearest, nearest, 0.);
            }
            let coord = (scaled - 0.5).clamp(0., (dim - 1) as f32);
            let lo = coord as usize;
            (lo, (lo + 1).min(dim - 1), coord - lo as f32)
        };
        let xs: Vec<_> = (x0..x1)
            .map(|x| axis(x, vx, vw, tw, scale[0], scale[2]))
            .collect();
        let lut: [u8; 256] = std::array::from_fn(|i| if gamma { encode(i as u8) } else { i as u8 });
        // A 1:1 full-plane blit (including Unity's vertical flip) can copy
        // byte texels instead of doing four bilinear blends per pixel. Verify
        // the actual floating-point coordinate calculation first: at most
        // 1/2048 of a neighboring texel on either axis contributes less than
        // 0.25 of an 8-bit channel, so the existing round() yields exactly
        // the selected byte. All other footprints use the original sampler.
        let aligns = |(lo, hi, f): (usize, usize, f32), expected: usize| {
            (lo == expected && f <= 1. / 2048.) || (hi == expected && f >= 1. - 1. / 2048.)
        };
        let flip = scale[1] == -1. && scale[3] == 1.;
        if whole
            && d.format != 92
            && w == tw
            && h == th
            && scale[0] == 1.
            && scale[2] == 0.
            && (flip || (scale[1] == 1. && scale[3] == 0.))
            && xs.iter().copied().enumerate().all(|(i, v)| aligns(v, i))
            && (0..h).all(|y| {
                aligns(
                    axis(y, vy, vh, th, scale[1], scale[3]),
                    if flip { h - 1 - y } else { y },
                )
            })
        {
            let stride = w * 4;
            for (y, out) in plane.chunks_exact_mut(stride).enumerate() {
                let sy = if flip { h - 1 - y } else { y };
                let input = &pixels[sy * stride..(sy + 1) * stride];
                if !gamma && d.format < 80 {
                    out.copy_from_slice(input);
                } else {
                    for (dst, src) in out.chunks_exact_mut(4).zip(input.chunks_exact(4)) {
                        let (r, g, b) = (
                            lut[src[0] as usize],
                            lut[src[1] as usize],
                            lut[src[2] as usize],
                        );
                        let px = if d.format >= 80 {
                            [b, g, r, src[3]]
                        } else {
                            [r, g, b, src[3]]
                        };
                        dst.copy_from_slice(&px);
                    }
                }
            }
            return true;
        }
        let rgb_bits = (if raster.mask & 8 != 0 { 0x7ffu32 } else { 0 })
            | (if raster.mask & 4 != 0 { 0x7ff << 11 } else { 0 })
            | (if raster.mask & 2 != 0 { 0x3ff << 22 } else { 0 });
        for y in y0..y1 {
            let (top, bottom, fy) = axis(y, vy, vh, th, scale[1], scale[3]);
            for (off, &(l, r, fx)) in xs.iter().enumerate() {
                let at = (y * w + x0 + off) * 4;
                let mut rgba = [0u8; 4];
                for c in 0..4 {
                    let row = |y: usize| {
                        let a = pixels[(y * tw + l) * 4 + c] as f32;
                        let b = pixels[(y * tw + r) * 4 + c] as f32;
                        a + (b - a) * fx
                    };
                    let value = if raster.sampler.linear {
                        let a = row(top);
                        (a + (row(bottom) - a) * fy).round() as u8
                    } else {
                        pixels[(top * tw + l) * 4 + c]
                    };
                    rgba[c] = if c < 3 { lut[value as usize] } else { value };
                }
                if d.format == 92 {
                    let new = u32::from_le_bytes(pack_float_rgb(rgba));
                    let old = u32::from_le_bytes(plane[at..at + 4].try_into().unwrap());
                    plane[at..at + 4]
                        .copy_from_slice(&((new & rgb_bits) | (old & !rgb_bits)).to_le_bytes());
                } else {
                    for (c, value) in rgba.into_iter().enumerate() {
                        if raster.mask & (8 >> c) != 0 {
                            let channel = if d.format >= 80 && c % 2 == 0 {
                                2 - c
                            } else {
                                c
                            };
                            plane[at + channel] = value;
                        }
                    }
                }
            }
        }
        true
    }
}
// MTLPixelFormatRG11B10Float: unsigned exponents, no alpha channel.
fn pack_float_rgb(color: [u8; 4]) -> [u8; 4] {
    fn channel(c: u8, m: u32) -> u32 {
        if c == 0 {
            return 0;
        }
        let bits = (c as f32 / 255.).to_bits();
        let exp = (bits >> 23) - 112;
        let frac = bits & 0x7fffff;
        (exp << m) + ((frac + ((1 << (22 - m)) - 1) + ((frac >> (23 - m)) & 1)) >> (23 - m))
    }
    (channel(color[0], 6) | (channel(color[1], 6) << 11) | (channel(color[2], 5) << 22))
        .to_le_bytes()
}
fn unpack_float_rgb(v: u32) -> [u8; 4] {
    fn channel(v: u32, m: u32) -> u8 {
        let exp = (v >> m) & 31;
        let frac = v & ((1 << m) - 1);
        if exp == 0 {
            return 0;
        }
        if exp == 31 && frac != 0 {
            return 0;
        }
        (f32::from_bits(((exp + 112) << 23) | (frac << (23 - m))) * 255.).round() as u8
    }
    [channel(v, 6), channel(v >> 11, 6), channel(v >> 22, 5), 255]
}
#[test]
fn packed_float_rgb_present() {
    assert_eq!(u32::from_le_bytes(pack_float_rgb([255, 0, 0, 0])), 0x3c0);
    assert_eq!(
        unpack_float_rgb((0x1e0 << 22) | (0x380 << 11)),
        [0, 128, 255, 255]
    );
    let mut store = Store::default();
    store.drawable(1, 390, 844, 92);
    store.drawable(2, 390, 844, 80);
    assert!(store.clear(1, [255, 0, 0, 0]));
    assert!(store.fullscreen(1, 2, [1., -1., 0., 1.], false));
    assert_eq!(store.rgba(2).unwrap().1, [255, 0, 0, 255].repeat(390 * 844));
}

#[cfg(test)]
#[test]
fn fullscreen_point_and_linear_have_distinct_footprints() {
    use super::programs::{BlitSampler, Raster};
    let mut store = Store::default();
    store.drawable(1, 2, 1, 70);
    store.drawable(2, 4, 1, 70);
    assert!(store.clear(1, [0; 4]));
    store.planes.get_mut(&(1, 0, 0)).unwrap()[4..8].fill(255);
    for (linear, expected) in [(false, [0, 0, 255, 255]), (true, [0, 64, 191, 255])] {
        let raster = Raster {
            sampler: BlitSampler {
                linear,
                mip_nearest: false,
            },
            ..Default::default()
        };
        assert!(store.draw_fullscreen(1, 2, [1., 1., 0., 0.], false, 0., raster));
        let out: Vec<_> = store.planes[&(2, 0, 0)]
            .chunks_exact(4)
            .map(|p| p[0])
            .collect();
        assert_eq!(out.as_slice(), expected);
    }
}
#[cfg(test)]
#[test]
fn full_plane_centered_blit_matches_bilinear_reference() {
    use super::programs::Raster;
    const W: usize = 390;
    const H: usize = 844;
    // High-contrast nonuniform source exercises every color and alpha value.
    let input: Vec<u8> = (0..W * H)
        .flat_map(|i| {
            let v = if (i + i / W) % 2 == 0 { 0 } else { 255 };
            [v, (i * 13) as u8, (!v), (i * 17) as u8]
        })
        .collect();
    let mut store = Store::default();
    for (id, format) in [(1, 70), (2, 80), (3, 80), (4, 70), (5, 70), (6, 92)] {
        store.drawable(id, W as u64, H as u64, format);
        assert!(store.clear(id, [0; 4]));
    }
    store
        .planes
        .get_mut(&(1, 0, 0))
        .unwrap()
        .copy_from_slice(&input);
    for (px, rgba) in store
        .planes
        .get_mut(&(6, 0, 0))
        .unwrap()
        .chunks_exact_mut(4)
        .zip(input.chunks_exact(4))
    {
        px.copy_from_slice(&pack_float_rgb(rgba.try_into().unwrap()));
    }
    for source in [1, 6] {
        for (fast, reference) in [(2, 3), (4, 5)] {
            for scale in [[1., 1., 0., 0.], [1., -1., 0., 1.]] {
                for gamma in [false, true] {
                    assert!(store.draw_fullscreen(
                        source,
                        fast,
                        scale,
                        gamma,
                        0.,
                        Raster::default()
                    ));
                    // Split RGB and alpha so the old per-pixel sampler runs
                    // twice without the whole-plane fast-path guard.
                    for mask in [14, 1] {
                        assert!(store.draw_fullscreen(
                            source,
                            reference,
                            scale,
                            gamma,
                            0.,
                            Raster {
                                mask,
                                ..Default::default()
                            }
                        ));
                    }
                    assert_eq!(
                        store.planes[&(fast, 0, 0)],
                        store.planes[&(reference, 0, 0)],
                        "source {source}, dst {fast}, scale {scale:?}, gamma {gamma}"
                    );
                }
            }
        }
    }
}
#[cfg(test)]
#[test]
#[ignore = "isolated fullscreen blit timing; run explicitly"]
fn full_plane_blit_benchmark() {
    use super::programs::Raster;
    use std::{hint::black_box, time::Instant};
    let (w, h) = (390, 844);
    let mut store = Store::default();
    store.drawable(1, w, h, 92);
    store.drawable(2, w, h, 80);
    assert!(store.clear(1, [0; 4]));
    assert!(store.clear(2, [0; 4]));
    for (i, px) in store
        .planes
        .get_mut(&(1, 0, 0))
        .unwrap()
        .chunks_exact_mut(4)
        .enumerate()
    {
        px.copy_from_slice(&pack_float_rgb([
            (i * 3) as u8,
            (i * 17) as u8,
            (i * 13) as u8,
            255,
        ]));
    }
    let mut samples = [Vec::new(), Vec::new()];
    for n in 0..=12 {
        for k in 0..2 {
            let which = (n + k) % 2;
            // Old path still calculates all four interpolated bytes; RGB-only
            // mask makes it ineligible for the direct path, without extra work.
            let mask = if which == 0 { 14 } else { 15 };
            let t = Instant::now();
            assert!(store.draw_fullscreen(
                1,
                2,
                [1., -1., 0., 1.],
                true,
                0.,
                Raster {
                    mask,
                    ..Default::default()
                }
            ));
            black_box(&store.planes[&(2, 0, 0)]);
            if n > 0 {
                samples[which].push(t.elapsed().as_secs_f64() * 1000.);
            }
        }
    }
    for (name, sample) in ["bilinear_rgb_only", "direct_rgba"]
        .into_iter()
        .zip(&mut samples)
    {
        sample.sort_by(f64::total_cmp);
        println!(
            "fullscreen-blit {name} median_ms={:.3} samples={sample:?}",
            sample[sample.len() / 2]
        );
    }
}
/// Snapshot indirect MTLOrigin and MTLSize arguments at encoding, then read
/// the actual pixels at execution so earlier writes in this command are visible.
#[derive(Clone, Debug)]
pub(super) struct RegionCopy {
    src: (u64, u64, u64),
    dst: (u64, u64, u64),
    from: [u64; 3],
    to: [u64; 3],
    size: [u64; 3],
}

impl RegionCopy {
    pub(super) fn decode(args: [u64; 8], sp: u64, mem: &GuestMemory) -> Option<Self> {
        let [_, _, src, slice, level, origin, size, dst] = args;
        let triple = |p: u64| -> Option<[u64; 3]> {
            if p == 0 {
                return None;
            }
            Some([
                mem.read_u64(p).ok()?,
                mem.read_u64(p.checked_add(8)?).ok()?,
                mem.read_u64(p.checked_add(16)?).ok()?,
            ])
        };
        let [ds, dl, to] = triple(sp)?;
        Some(Self {
            src: (src, level, slice),
            dst: (dst, dl, ds),
            from: triple(origin)?,
            to: triple(to)?,
            size: triple(size)?,
        })
    }

    pub(super) fn execute(&self, store: &mut Store) -> Option<()> {
        let [w, h, depth] = self.size;
        if w == 0 || h == 0 || depth != 1 {
            return None;
        }
        let layout = |(id, level, slice): (u64, u64, u64), [x, y, z]: [u64; 3]| {
            let d = *store.images.get(&id)?;
            let faces = if matches!(d.kind, 5 | 6) { 6 } else { 1 };
            if z != 0
                || d.kind == 7
                || slice >= faces * d.layers
                || level >= d.levels
                || level >= 64
            {
                return None;
            }
            let width = (d.width >> level).max(1);
            let height = (d.height >> level).max(1);
            if x.checked_add(w)? > width || y.checked_add(h)? > height {
                return None;
            }
            let bpp = d.bpp()?;
            let stride = width.checked_mul(bpp)?;
            let len = usize::try_from(stride.checked_mul(height)?).ok()?;
            Some((
                d.format,
                (y * stride + x * bpp) as usize,
                stride as usize,
                len,
                (w * bpp) as usize,
            ))
        };
        let (sf, a, ss, sl, row) = layout(self.src, self.from)?;
        let (df, b, ds, dl, _) = layout(self.dst, self.to)?;
        if sf != df || store.planes.get(&self.src)?.len() != sl {
            return None;
        }
        if self.src == self.dst {
            let [x, y, _] = self.from;
            let [u, v, _] = self.to;
            if x.abs_diff(u) < w && y.abs_diff(v) < h {
                return None;
            }
            store.changed(self.src.0);
            let plane = store.planes.get_mut(&self.src)?;
            for i in 0..h as usize {
                let start = a + i * ss;
                plane.copy_within(start..start + row, b + i * ds);
            }
            return Some(());
        }
        store.changed(self.dst.0);
        if !store.planes.contains_key(&self.dst) {
            let total = store.allocated.checked_add(dl)?;
            if total > 256 * 1024 * 1024 {
                return None;
            }
            store.planes.insert(self.dst, vec![0; dl]);
            store.allocated = total;
        }
        let [Some(src), Some(dst)] = store.planes.get_disjoint_mut([&self.src, &self.dst]) else {
            return None;
        };
        if dst.len() != dl {
            return None;
        }
        for i in 0..h as usize {
            let start = a + i * ss;
            let out = b + i * ds;
            dst[out..out + row].copy_from_slice(&src[start..start + row]);
        }
        Some(())
    }
}

#[cfg(test)]
#[test]
fn copy_region_captures_indirect_arguments_and_reads_late_pixels() {
    let mut store = Store::default();
    store.drawable(1, 3, 2, 70);
    store.drawable(2, 4, 3, 70);
    let mut mem = GuestMemory::new();
    mem.map_region(0x1000, 0x1000);
    for (p, value) in [
        (0x1000, 1),
        (0x1020, 2),
        (0x1028, 2),
        (0x1030, 1),
        (0x1040, 2),
        (0x1048, 1),
        (0x1070, 0x1040),
    ] {
        mem.write_u64(p, value).unwrap();
    }
    let mut copy = RegionCopy::decode([3, 0, 1, 0, 0, 0x1000, 0x1020, 2], 0x1060, &mem).unwrap();
    mem.write_u64(0x1040, 99).unwrap();
    assert!(store.clear(1, [1, 2, 3, 4]));
    copy.execute(&mut store).unwrap();
    let mut expected = vec![0; 48];
    expected[24..32].copy_from_slice(&[1, 2, 3, 4].repeat(2));
    expected[40..48].copy_from_slice(&[1, 2, 3, 4].repeat(2));
    assert_eq!(store.planes[&(2, 0, 0)], expected);
    copy.to[0] = u64::MAX;
    assert!(copy.execute(&mut store).is_none());
    assert_eq!(store.planes[&(2, 0, 0)], expected);
}
