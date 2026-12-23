mod ui_pass;
use super::{FrameworkState, GuestMemory, HashMap, StubOutcome};
use std::sync::Arc;
pub(super) use ui_pass::UiPass;
use wineglass_graphics::{
    scene::{Draw, Texture, Vertex},
    Rect, SceneNode,
};

#[derive(Clone, Debug, Default)]
pub(crate) struct Render {
    passes: HashMap<u64, Pass>,
    arrays: HashMap<u64, [u64; 8]>,
    attachments: HashMap<u64, Attachment>,
    drawables: HashMap<u64, (u64, u64)>,
    reusable: HashMap<(u64, u64, u64, u64), Vec<u64>>,
    abandoned: std::collections::HashSet<u64>,
    presents: u64,
    pub(crate) front: Option<SceneNode>,
}
#[derive(Clone, Copy, Debug, Default)]
struct Pass {
    colors: u64,
    depth: u64,
    stencil: u64,
}
#[derive(Clone, Copy, Debug)]
struct Attachment {
    texture: u64,
    resolve: u64,
    load: u64,
    store: u64,
    level: u64,
    slice: u64,
    plane: u64,
    color: [u64; 4],
    depth: u64,
    stencil: u64,
}
impl Default for Attachment {
    fn default() -> Self {
        Self {
            texture: 0,
            resolve: 0,
            load: 0,
            store: 0,
            level: 0,
            slice: 0,
            plane: 0,
            color: [0; 4],
            depth: 1f64.to_bits(),
            stencil: 0,
        }
    }
}
impl Render {
    pub(super) fn destination(&self, id: u64) -> u64 {
        self.passes
            .get(&id)
            .and_then(|pass| self.arrays.get(&pass.colors))
            .and_then(|array| self.attachments.get(&array[0]))
            .map_or(0, |attr| attr.texture)
    }
    pub(crate) fn clears(&self, id: u64) -> Vec<(u64, [u8; 4])> {
        let Some(pass) = self.passes.get(&id) else {
            return vec![];
        };
        let Some(array) = self.arrays.get(&pass.colors) else {
            return vec![];
        };
        array
            .iter()
            .filter_map(|v| self.attachments.get(v))
            .filter(|a| a.texture != 0 && a.load == 2 && a.level == 0 && a.slice == 0)
            .map(|a| {
                (
                    a.texture,
                    a.color
                        .map(|x| (f64::from_bits(x).clamp(0., 1.) * 255.).round() as u8),
                )
            })
            .collect()
    }
    pub(super) fn present(
        &mut self,
        store: &super::texture::Store,
        drawable: u64,
        screen: (f32, f32),
    ) -> bool {
        let Some(&(id, _layer)) = self.drawables.get(&drawable) else {
            return false;
        };
        let Some((size, rgba)) = store.rgba(id) else {
            return false;
        };
        super::ui_probe::presented(drawable, id, size, &rgba);
        self.presents = self.presents.saturating_add(1);
        if super::ui_probe::enabled() && (self.presents == 1 || self.presents % 64 == 0) {
            let stride = (rgba.len() / 64).max(1);
            let token = rgba
                .iter()
                .step_by(stride)
                .take(64)
                .fold(0xcbf29ce484222325u64, |h, b| {
                    (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
                });
            eprintln!("[metal:present-progress] count={} drawable={drawable:#x} texture={id:#x} generation={:?} sample_hash={token:016x} size={size:?} allocated_planes_images={:?}",self.presents,store.generation(id),store.allocation_summary());
        }
        self.recycle_drawable(store, drawable);
        let (width, height) = screen;
        let vertices = [[0., 0.], [1., 0.], [1., 1.], [0., 0.], [1., 1.], [0., 1.]]
            .map(|uv| Vertex {
                pos: uv,
                uv,
                color: [255; 4],
            })
            .to_vec();
        let draw = Draw {
            vertices,
            texture: Some(Arc::new(Texture { size, rgba })),
            resident: None,
            sampler: None,
            additive: false,
        };
        self.front = Some(SceneNode::Surface {
            frame: Rect {
                x: 0.,
                y: 0.,
                width,
                height,
            },
            clear: [0., 0., 0., 1.],
            draws: Arc::new(vec![draw]),
        });
        true
    }
    fn recycle_drawable(&mut self, store: &super::texture::Store, drawable: u64) {
        let Some(&(texture, layer)) = self.drawables.get(&drawable) else {
            return;
        };
        let Some((w, h, format, _)) = store.summary(texture) else {
            return;
        };
        self.abandoned.remove(&drawable);
        let pool = self.reusable.entry((layer, w, h, format)).or_default();
        if !pool.contains(&drawable) {
            pool.push(drawable);
        }
    }
    /// A failed synchronous command explicitly scheduled this drawable for
    /// presentation, but never produced a new front. Delay its recycling until
    /// there are no other live host work/encoder references.
    pub(super) fn abandon_drawable(&mut self, drawable: u64) {
        if self.drawables.contains_key(&drawable) {
            self.abandoned.insert(drawable);
        }
    }
    pub(super) fn has_abandoned_drawables(&self) -> bool {
        !self.abandoned.is_empty()
    }
    pub(super) fn recycle_abandoned(&mut self, store: &super::texture::Store) {
        for drawable in std::mem::take(&mut self.abandoned) {
            self.recycle_drawable(store, drawable);
        }
    }
}
pub(crate) fn drawable(g: &mut FrameworkState, layer: u64, w: u64, h: u64, format: u64) -> u64 {
    if !(1..=4096).contains(&w) || !(1..=4096).contains(&h) || !matches!(format, 70 | 71 | 80 | 81)
    {
        return 0;
    }
    if let Some(id) = g
        .metal
        .render
        .reusable
        .get_mut(&(layer, w, h, format))
        .and_then(Vec::pop)
    {
        return id;
    }
    let id = g.objc.alloc_object("CAMetalDrawable");
    let tex = g.objc.alloc_object("MTLTexture");
    g.metal.textures.drawable(tex, w, h, format);
    g.metal.render.drawables.insert(id, (tex, layer));
    id
}
pub(crate) fn send(
    g: &mut FrameworkState,
    sel: &str,
    args: [u64; 8],
    fp: [u64; 8],
    _mem: &mut GuestMemory,
) -> Option<StubOutcome> {
    if let Some(result) = super::programs::ui_bridge::fp(g, sel, args, fp) {
        return Some(result);
    }
    let [id, _, a, b, ..] = args;
    let ret = |v| Some(StubOutcome::Return(v));
    let cls = g.objc.object_class(id)?;
    let screen = g.screen();
    let r = &mut g.metal.render;
    if let Some(&(tex, layer)) = r.drawables.get(&id) {
        return match sel {
            "texture" => ret(tex),
            "layer" => ret(layer),
            "drawableID" => ret(id),
            "present" => {
                r.present(&g.metal.textures, id, screen);
                ret(0)
            }
            _ => None,
        };
    }
    if cls == "MTLRenderPassDescriptor" {
        let pass = r.passes.entry(id).or_default();
        return match sel {
            "colorAttachments" => {
                if pass.colors == 0 {
                    pass.colors = g
                        .objc
                        .alloc_object("MTLRenderPassColorAttachmentDescriptorArray");
                    r.arrays.insert(pass.colors, [0; 8]);
                }
                ret(pass.colors)
            }
            "depthAttachment" | "stencilAttachment" => {
                let (slot, kind) = if sel == "depthAttachment" {
                    (&mut pass.depth, "MTLRenderPassDepthAttachmentDescriptor")
                } else {
                    (
                        &mut pass.stencil,
                        "MTLRenderPassStencilAttachmentDescriptor",
                    )
                };
                if *slot == 0 {
                    *slot = g.objc.alloc_object(kind);
                }
                ret(*slot)
            }
            "setDepthAttachment:" => {
                pass.depth = a;
                ret(0)
            }
            "setStencilAttachment:" => {
                pass.stencil = a;
                ret(0)
            }
            "copy" | "copyWithZone:" => {
                let mut copy = *pass;
                let mut duplicate = |value: u64, kind: &str| {
                    if value == 0 {
                        return 0;
                    }
                    let obj = g.objc.alloc_object(kind);
                    let attr = r.attachments.get(&value).copied().unwrap_or_default();
                    r.attachments.insert(obj, attr);
                    obj
                };
                copy.depth = duplicate(copy.depth, "MTLRenderPassDepthAttachmentDescriptor");
                copy.stencil = duplicate(copy.stencil, "MTLRenderPassStencilAttachmentDescriptor");
                let colors = r
                    .arrays
                    .get(&copy.colors)
                    .copied()
                    .unwrap_or_default()
                    .map(|v| duplicate(v, "MTLRenderPassColorAttachmentDescriptor"));
                copy.colors = g
                    .objc
                    .alloc_object("MTLRenderPassColorAttachmentDescriptorArray");
                r.arrays.insert(copy.colors, colors);
                let obj = g.objc.alloc_object("MTLRenderPassDescriptor");
                r.passes.insert(obj, copy);
                ret(obj)
            }
            _ => None,
        };
    }
    if let Some(array) = r.arrays.get_mut(&id) {
        return match sel {
            "objectAtIndexedSubscript:" | "objectAtIndex:" if a < 8 => {
                let slot = &mut array[a as usize];
                if *slot == 0 {
                    *slot = g
                        .objc
                        .alloc_object("MTLRenderPassColorAttachmentDescriptor");
                }
                ret(*slot)
            }
            "setObject:atIndexedSubscript:" if b < 8 => {
                array[b as usize] = a;
                ret(0)
            }
            _ => None,
        };
    }
    if !matches!(
        cls,
        "MTLRenderPassColorAttachmentDescriptor"
            | "MTLRenderPassDepthAttachmentDescriptor"
            | "MTLRenderPassStencilAttachmentDescriptor"
    ) {
        return None;
    }
    let attr = r.attachments.entry(id).or_default();
    match sel {
        "texture" => return ret(attr.texture),
        "setTexture:" => attr.texture = a,
        "resolveTexture" => return ret(attr.resolve),
        "setResolveTexture:" => attr.resolve = a,
        "loadAction" => return ret(attr.load),
        "setLoadAction:" => attr.load = a,
        "storeAction" => return ret(attr.store),
        "setStoreAction:" => attr.store = a,
        "level" => return ret(attr.level),
        "setLevel:" => attr.level = a,
        "slice" => return ret(attr.slice),
        "setSlice:" => attr.slice = a,
        "depthPlane" => return ret(attr.plane),
        "setDepthPlane:" => attr.plane = a,
        "clearColor" => return Some(StubOutcome::ReturnRect(attr.color)),
        "setClearColor:" => attr.color.copy_from_slice(&fp[..4]),
        "clearDepth" => return Some(StubOutcome::ReturnFloat(attr.depth)),
        "setClearDepth:" => attr.depth = fp[0],
        "clearStencil" => return ret(attr.stencil),
        "setClearStencil:" => attr.stencil = a,
        _ => return None,
    }
    ret(0)
}

#[cfg(test)]
mod tests {
    use super::super::{message, Command};
    use super::*;
    #[test]
    fn unavailable_drawable_fails_the_command_instead_of_reporting_a_new_frame() {
        let mut g = FrameworkState::new();
        let mut mem = GuestMemory::new();
        g.metal.device = Some(g.objc.alloc_object("MTLDevice"));
        let cmd = g.objc.alloc_object("MTLCommandBuffer");
        g.metal.commands.insert(cmd, Command::default());
        let args = [cmd, 0, 0x1234, 0, 0, 0, 0, 0];
        message(&mut g, "presentDrawable:", args, &mut mem).unwrap();
        message(&mut g, "commit", args, &mut mem).unwrap();
        assert_eq!(g.metal.commands[&cmd].status, 5);
        assert!(g.metal.render.front.is_none());
    }

    #[test]
    fn copied_attachment_keeps_its_clear_and_present_waits_for_commit() {
        let mut g = FrameworkState::new();
        let mut mem = GuestMemory::new();
        g.metal.device = Some(g.objc.alloc_object("MTLDevice"));
        let drawable = drawable(&mut g, 1, 3, 2, 80);
        let tex = g.metal.render.drawables[&drawable].0;
        let pass = g.objc.alloc_object("MTLRenderPassDescriptor");
        let mut call = |obj, sel: &str, value| {
            let args = [obj, 0, value, 0, 0, 0, 0, 0];
            let fp = [1.0, 0.5, 0.0, 1.0, 0., 0., 0., 0.].map(f64::to_bits);
            let Some(StubOutcome::Return(v)) = send(&mut g, sel, args, fp, &mut mem) else {
                panic!("{sel}")
            };
            v
        };
        let colors = call(pass, "colorAttachments", 0);
        let attachment = call(colors, "objectAtIndexedSubscript:", 0);
        call(attachment, "setTexture:", tex);
        call(attachment, "setLoadAction:", 2);
        call(attachment, "setClearColor:", 0);
        let copy = call(pass, "copy", 0);
        call(attachment, "setTexture:", 0);
        let cmd = g.objc.alloc_object("MTLCommandBuffer");
        g.metal.commands.insert(cmd, Command::default());
        let mut submit = |obj, sel: &str, arg| {
            let Some(StubOutcome::Return(v)) =
                message(&mut g, sel, [obj, 0, arg, 0, 0, 0, 0, 0], &mut mem)
            else {
                panic!("{sel}")
            };
            v
        };
        let enc = submit(cmd, "renderCommandEncoderWithDescriptor:", copy);
        submit(enc, "endEncoding", 0);
        submit(cmd, "presentDrawable:", drawable);
        assert!(g.metal.render.front.is_none());
        message(&mut g, "commit", [cmd, 0, 0, 0, 0, 0, 0, 0], &mut mem).unwrap();
        let Some(SceneNode::Surface { draws, .. }) = g.metal.render.front else {
            panic!("no frame")
        };
        assert_eq!(draws[0].vertices[2].pos, [1., 1.]);
        let pixels = draws[0].cpu_texture().unwrap();
        assert_eq!(pixels.size, [3, 2]);
        assert_eq!(pixels.rgba, [255, 128, 0, 255].repeat(6));
    }
    #[test]
    fn completion_survives_stack_reuse() {
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        mem.write_u64(0x1010, 0x1234).unwrap();
        mem.write_u64(0x1018, 0x1100).unwrap();
        mem.write_u64(0x1108, 40).unwrap();
        mem.write_u64(0x1020, 93).unwrap();
        let cb = super::super::Completion::snapshot(&mem, 0x1000).unwrap();
        mem.write_u64(0x1020, 17).unwrap();
        assert_eq!(cb.invoke, 0x1234);
        assert_eq!(&cb.bytes[32..], &93u64.to_le_bytes());
        mem.write_u64(0x1108, u64::MAX).unwrap();
        assert!(super::super::Completion::snapshot(&mem, 0x1000).is_none());
    }
}
