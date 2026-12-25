use super::*;
#[derive(Clone, Copy, Debug)]
pub(super) struct Attribute {
    pub slot: u64,
    pub offset: u64,
    pub format: u64,
    pub step: u64,
    pub rate: u64,
    pub stride: u64,
}
#[derive(Clone, Copy, Debug)]
pub(super) struct Pipe {
    pub vd: u64,
    pub samples: u64,
    pub topology: u64,
    pub depth: u64,
    pub stencil: u64,
    pub a2c: bool,
    pub a2one: bool,
    pub raster: bool,
    pub unsupported: bool,
}
impl Default for Pipe {
    fn default() -> Self {
        Self {
            vd: 0,
            samples: 1,
            topology: 0,
            depth: 0,
            stencil: 0,
            a2c: false,
            a2one: false,
            raster: true,
            unsupported: false,
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub(super) struct Depth {
    pub compare: u64,
    pub write: bool,
    pub front: geo::Stencil,
    pub back: geo::Stencil,
}
impl Default for Depth {
    fn default() -> Self {
        Self {
            compare: 7,
            write: false,
            front: Default::default(),
            back: Default::default(),
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub(super) struct Sampling {
    pub value: geo::Sampler,
    aniso: u64,
    normalized: bool,
    compare: u64,
    blocked: bool,
}
impl Default for Sampling {
    fn default() -> Self {
        Self {
            value: Default::default(),
            aniso: 1,
            normalized: true,
            compare: 0,
            blocked: false,
        }
    }
}
impl Sampling {
    pub fn valid(self) -> Option<geo::Sampler> {
        (self.aniso == 1 && self.normalized && self.compare == 0 && !self.blocked)
            .then_some(self.value)
    }
}
#[derive(Clone, Copy, Debug, Default)]
struct VertexDesc {
    attrs: u64,
    layouts: u64,
}
#[derive(Clone, Copy, Debug)]
enum ArrayKind {
    Attributes,
    Layouts,
}
#[derive(Clone, Copy, Debug)]
struct Layout {
    step: u64,
    rate: u64,
    stride: u64,
}
impl Default for Layout {
    fn default() -> Self {
        Self {
            step: 1,
            rate: 1,
            stride: 0,
        }
    }
}
#[derive(Clone, Debug, Default)]
pub(super) struct Properties {
    pub pipe: HashMap<u64, Pipe>,
    pub blends: HashMap<u64, geo::Blend>,
    pub sampler_desc: HashMap<u64, Sampling>,
    pub samplers: HashMap<u64, Sampling>,
    pub depths: HashMap<u64, Depth>,
    vds: HashMap<u64, VertexDesc>,
    arrays: HashMap<u64, (ArrayKind, [u64; 31])>,
    attr: HashMap<u64, [u64; 3]>,
    layout: HashMap<u64, Layout>,
    depth_desc: HashMap<u64, (Depth, [u64; 2])>,
    stencil: HashMap<u64, geo::Stencil>,
}
impl Properties {
    fn dup_vd(&mut self, src: u64, mut alloc: impl FnMut(&str) -> u64) -> u64 {
        let d = self.vds.get(&src).copied().unwrap_or_default();
        let mut target = VertexDesc::default();
        for (arr, slot, kind, arr_class, elem_class) in [
            (
                d.attrs,
                &mut target.attrs,
                ArrayKind::Attributes,
                "MTLVertexAttributeDescriptorArray",
                "MTLVertexAttributeDescriptor",
            ),
            (
                d.layouts,
                &mut target.layouts,
                ArrayKind::Layouts,
                "MTLVertexBufferLayoutDescriptorArray",
                "MTLVertexBufferLayoutDescriptor",
            ),
        ] {
            let Some((_, ids)) = self.arrays.get(&arr).copied() else {
                continue;
            };
            let mut out = [0u64; 31];
            for (i, id) in ids.into_iter().enumerate() {
                if id == 0 {
                    continue;
                }
                let elem = alloc(elem_class);
                match kind {
                    ArrayKind::Attributes => {
                        let v = self.attr.get(&id).copied().unwrap_or_default();
                        self.attr.insert(elem, v);
                    }
                    ArrayKind::Layouts => {
                        let v = self.layout.get(&id).copied().unwrap_or_default();
                        self.layout.insert(elem, v);
                    }
                }
                out[i] = elem;
            }
            *slot = alloc(arr_class);
            self.arrays.insert(*slot, (kind, out));
        }
        let result = alloc("MTLVertexDescriptor");
        self.vds.insert(result, target);
        result
    }
    pub(super) fn probe_rows(&self, id: u64) -> [(Option<[u64; 3]>, Option<[u64; 3]>); 3] {
        let d = self.vds.get(&id);
        let attrs = d.and_then(|d| self.arrays.get(&d.attrs));
        let layouts = d.and_then(|d| self.arrays.get(&d.layouts));
        std::array::from_fn(|i| {
            let a = attrs.and_then(|v| self.attr.get(&v.1[i])).copied();
            let l = a
                .and_then(|p| usize::try_from(p[2]).ok())
                .and_then(|i| layouts.and_then(|v| v.1.get(i)))
                .and_then(|id| self.layout.get(id));
            (a, l.map(|x| [x.step, x.rate, x.stride]))
        })
    }
    pub fn attributes(&self, id: u64, count: usize) -> Option<Vec<Attribute>> {
        self.attributes_selected(id, 0..count)
    }
    pub fn attributes_selected(
        &self,
        id: u64,
        indices: impl IntoIterator<Item = usize>,
    ) -> Option<Vec<Attribute>> {
        let d = self.vds.get(&id)?;
        let ids = &self.arrays.get(&d.attrs)?.1;
        let layouts = &self.arrays.get(&d.layouts)?.1;
        let mut out = Vec::new();
        for index in indices {
            let id = ids.get(index)?;
            let &[format, offset, slot] = self.attr.get(id)?;
            let l = self.layout.get(layouts.get(usize::try_from(slot).ok()?)?)?;
            let (n, w) = attr_format(format)?;
            if slot >= 31
                || l.step > 2
                || (l.step == 1 && (l.rate != 1 || l.stride == 0))
                || (l.step == 2 && l.rate == 0)
                || (l.stride != 0 && offset.checked_add((n * w) as u64)? > l.stride)
            {
                return None;
            }
            out.push(Attribute {
                slot,
                offset,
                format,
                stride: l.stride,
                rate: l.rate,
                step: l.step,
            });
        }
        Some(out)
    }
}
pub(super) fn send(g: &mut FrameworkState, sel: &str, args: [u64; 8]) -> Option<u64> {
    let [id, _, a, b, ..] = args;
    let cls = g.objc.object_class(id).unwrap_or("");
    let props = &mut g.metal.programs.ui.props;
    if Some(id) == g.metal.device {
        match sel {
            "newSamplerStateWithDescriptor:" => {
                if g.objc.object_class(a) != Some("MTLSamplerDescriptor") {
                    return Some(0);
                }
                let d = props.sampler_desc.get(&a).copied().unwrap_or_default();
                if d.valid().is_none() {
                    return Some(0);
                }
                let state = g.objc.alloc_object("MTLSamplerState");
                props.samplers.insert(state, d);
                return Some(state);
            }
            "newDepthStencilStateWithDescriptor:" => {
                if g.objc.object_class(a) != Some("MTLDepthStencilDescriptor") {
                    return Some(0);
                }
                let (mut d, fs) = props.depth_desc.get(&a).copied().unwrap_or_default();
                for (id, face) in [(fs[0], &mut d.front), (fs[1], &mut d.back)] {
                    if id != 0 {
                        if g.objc.object_class(id) != Some("MTLStencilDescriptor") {
                            return Some(0);
                        }
                        *face = props.stencil.get(&id).copied().unwrap_or_default();
                    }
                }
                let state = g.objc.alloc_object("MTLDepthStencilState");
                props.depths.insert(state, d);
                return Some(state);
            }
            _ => return None,
        }
    }
    if let Some((kind, slots)) = props.arrays.get_mut(&id) {
        return match sel {
            "objectAtIndexedSubscript:" | "objectAtIndex:" if a < 31 => {
                let i = &mut slots[a as usize];
                if *i == 0 {
                    *i = g.objc.alloc_object(match kind {
                        ArrayKind::Attributes => "MTLVertexAttributeDescriptor",
                        ArrayKind::Layouts => "MTLVertexBufferLayoutDescriptor",
                    });
                }
                Some(*i)
            }
            "setObject:atIndexedSubscript:" if b < 31 => {
                slots[b as usize] = a;
                Some(0)
            }
            _ => None,
        };
    }
    match cls {
        "MTLVertexDescriptor" => {
            if matches!(sel, "copy" | "copyWithZone:") {
                return Some(props.dup_vd(id, |c| g.objc.alloc_object(c)));
            }
            let d = props.vds.entry(id).or_default();
            if sel == "reset" {
                *d = Default::default();
                return Some(0);
            }
            let (slot, kind, cls) = match sel {
                "attributes" => (
                    &mut d.attrs,
                    ArrayKind::Attributes,
                    "MTLVertexAttributeDescriptorArray",
                ),
                "layouts" => (
                    &mut d.layouts,
                    ArrayKind::Layouts,
                    "MTLVertexBufferLayoutDescriptorArray",
                ),
                _ => return None,
            };
            if *slot == 0 {
                *slot = g.objc.alloc_object(cls);
                props.arrays.insert(*slot, (kind, [0; 31]));
            }
            return Some(*slot);
        }
        "MTLVertexAttributeDescriptor" => {
            let p = props.attr.entry(id).or_default();
            match sel {
                "setFormat:" => p[0] = a,
                "setOffset:" => p[1] = a,
                "setBufferIndex:" => p[2] = a,
                "format" => return Some(p[0]),
                "offset" => return Some(p[1]),
                "bufferIndex" => return Some(p[2]),
                _ => return None,
            }
        }
        "MTLVertexBufferLayoutDescriptor" => {
            let l = props.layout.entry(id).or_default();
            match sel {
                "setStride:" => l.stride = a,
                "setStepFunction:" => l.step = a,
                "setStepRate:" => l.rate = a,
                "stride" => return Some(l.stride),
                "stepFunction" => return Some(l.step),
                "stepRate" => return Some(l.rate),
                _ => return None,
            }
        }
        "MTLRenderPipelineDescriptor" => {
            if sel == "setVertexDescriptor:" {
                let copy = if a == 0 {
                    0
                } else {
                    if g.objc.object_class(a) != Some("MTLVertexDescriptor") {
                        return Some(0);
                    }
                    props.dup_vd(a, |c| g.objc.alloc_object(c))
                };
                props.pipe.entry(id).or_default().vd = copy;
                return Some(0);
            }
            let p = props.pipe.entry(id).or_default();
            match sel {
                "vertexDescriptor" => return Some(p.vd),
                "setSampleCount:" | "setRasterSampleCount:" => p.samples = a,
                "sampleCount" | "rasterSampleCount" => return Some(p.samples),
                "setInputPrimitiveTopology:" => p.topology = a,
                "setDepthAttachmentPixelFormat:" => p.depth = a,
                "setStencilAttachmentPixelFormat:" => p.stencil = a,
                "setAlphaToCoverageEnabled:" => p.a2c = a != 0,
                "setAlphaToOneEnabled:" => p.a2one = a != 0,
                "setRasterizationEnabled:" => p.raster = a != 0,
                "reset" => {
                    *p = Default::default();
                    return None;
                }
                s if s.starts_with("set")
                    && !matches!(
                        s,
                        "setVertexFunction:" | "setFragmentFunction:" | "setLabel:"
                    ) =>
                {
                    p.unsupported = true;
                    return None;
                }
                _ => return None,
            }
        }
        "MTLRenderPipelineColorAttachmentDescriptor" => {
            let b = props.blends.entry(id).or_default();
            match sel {
                "setSourceRGBBlendFactor:" => b.src_rgb = a,
                "setDestinationRGBBlendFactor:" => b.dst_rgb = a,
                "setRgbBlendOperation:" | "setRGBBlendOperation:" => b.rgb_op = a,
                "setSourceAlphaBlendFactor:" => b.src_alpha = a,
                "setDestinationAlphaBlendFactor:" => b.dst_alpha = a,
                "setAlphaBlendOperation:" => b.alpha_op = a,
                "sourceRGBBlendFactor" => return Some(b.src_rgb),
                "destinationRGBBlendFactor" => return Some(b.dst_rgb),
                "rgbBlendOperation" => return Some(b.rgb_op),
                "sourceAlphaBlendFactor" => return Some(b.src_alpha),
                "destinationAlphaBlendFactor" => return Some(b.dst_alpha),
                "alphaBlendOperation" => return Some(b.alpha_op),
                _ => return None,
            }
        }
        "MTLSamplerDescriptor" => {
            let s = props.sampler_desc.entry(id).or_default();
            match sel {
                "setMinFilter:" => s.value.min = a,
                "setMagFilter:" => s.value.mag = a,
                "setMipFilter:" => s.value.mip = a,
                "setSAddressMode:" => s.value.s = a,
                "setTAddressMode:" => s.value.t = a,
                "setRAddressMode:" => {}
                "setMaxAnisotropy:" => s.aniso = a,
                "setNormalizedCoordinates:" => s.normalized = a != 0,
                "setCompareFunction:" => s.compare = a,
                "setBorderColor:" => {
                    if a != 0 {
                        s.blocked = true
                    }
                }
                "setLabel:" | "setSupportArgumentBuffers:" => {}
                s2 if s2.starts_with("set") => {
                    s.blocked = true;
                    return None;
                }
                _ => return None,
            }
        }
        "MTLDepthStencilDescriptor" => {
            let copy = if matches!(sel, "setFrontFaceStencil:" | "setBackFaceStencil:") && a != 0 {
                if g.objc.object_class(a) != Some("MTLStencilDescriptor") {
                    return None;
                }
                let c = g.objc.alloc_object("MTLStencilDescriptor");
                let v = props.stencil.get(&a).copied().unwrap_or_default();
                props.stencil.insert(c, v);
                c
            } else {
                0
            };
            let (d, st) = props.depth_desc.entry(id).or_default();
            match sel {
                "setDepthCompareFunction:" => d.compare = a,
                "setDepthWriteEnabled:" => d.write = a != 0,
                "setFrontFaceStencil:" => st[0] = copy,
                "setBackFaceStencil:" => st[1] = copy,
                "frontFaceStencil" => return Some(st[0]),
                "backFaceStencil" => return Some(st[1]),
                "depthCompareFunction" => return Some(d.compare),
                "isDepthWriteEnabled" => return Some(d.write as u64),
                _ => return None,
            }
        }
        "MTLStencilDescriptor" => {
            let s = props.stencil.entry(id).or_default();
            match sel {
                "setStencilCompareFunction:" => s.compare = a,
                "setStencilFailureOperation:" => s.fail = a,
                "setDepthFailureOperation:" => s.depth_fail = a,
                "setDepthStencilPassOperation:" => s.pass = a,
                "setReadMask:" => s.read_mask = a as u32,
                "setWriteMask:" => s.write_mask = a as u32,
                _ => return None,
            }
        }
        _ => return None,
    }
    Some(0)
}
