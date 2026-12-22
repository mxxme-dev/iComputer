use super::{Attachment, Render};
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::metal) struct UiPass {
    pub(in crate::metal) color: u64,
    pub(in crate::metal) depth: u64,
    pub(in crate::metal) stencil: u64,
    pub(in crate::metal) clear_depth: Option<f64>,
    pub(in crate::metal) clear_stencil: Option<u32>,
}
impl Render {
    pub(in crate::metal) fn ui_pass(&self, id: u64) -> Option<UiPass> {
        let p = self.passes.get(&id)?;
        let array = if p.colors == 0 {
            &[0; 8]
        } else {
            self.arrays.get(&p.colors)?
        };
        let get = |id: u64| self.attachments.get(&id).copied().unwrap_or_default();
        let valid = |a: Attachment| {
            a.level == 0
                && a.slice == 0
                && a.plane == 0
                && a.resolve == 0
                && a.load <= 2
                && a.store <= 1
        };
        let c = get(array[0]);
        let d = get(p.depth);
        let s = get(p.stencil);
        if array[1..].iter().any(|id| get(*id).texture != 0)
            || (c.texture == 0 && (d.texture == 0 || s.texture != 0))
            || (c.texture != 0 && (!valid(c) || c.store != 1))
            || (d.texture != 0 && !valid(d))
            || (s.texture != 0 && !valid(s))
        {
            return None;
        }
        Some(UiPass {
            color: c.texture,
            depth: d.texture,
            stencil: s.texture,
            clear_depth: (d.texture != 0 && d.load == 2).then_some(f64::from_bits(d.depth)),
            clear_stencil: (s.texture != 0 && s.load == 2).then_some(s.stencil as u32),
        })
    }
}
