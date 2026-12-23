use super::{Attachment, Render};
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::metal) struct UiPass {
    pub(in crate::metal) color: u64,
    pub(in crate::metal) depth: u64,
    pub(in crate::metal) stencil: u64,
    pub(in crate::metal) clear_depth: Option<f64>,
    pub(in crate::metal) clear_stencil: Option<u32>,
}
impl Render {
    #[cfg(test)]
    pub(in crate::metal) fn ui_pass(&self, id: u64) -> Option<UiPass> {
        self.checked_ui_pass(id).ok()
    }
    pub(in crate::metal) fn checked_ui_pass(&self, id: u64) -> Result<UiPass, &'static str> {
        let p = self
            .passes
            .get(&id)
            .ok_or("unknown-render-pass-descriptor")?;
        let array = if p.colors == 0 {
            &[0; 8]
        } else {
            self.arrays
                .get(&p.colors)
                .ok_or("unknown-color-attachments-array")?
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
        if array[1..].iter().any(|id| get(*id).texture != 0) {
            return Err("multiple-color-attachments");
        }
        if c.texture == 0 && d.texture == 0 {
            return Err("missing-color-and-depth");
        }
        if c.texture == 0 && s.texture != 0 {
            return Err("depth-only-pass-with-stencil");
        }
        if c.texture != 0 && !valid(c) {
            return Err("color-subresource-resolve-or-action");
        }
        if c.texture != 0 && c.store != 1 {
            return Err("color-not-stored");
        }
        if d.texture != 0 && !valid(d) {
            return Err("depth-subresource-resolve-or-action");
        }
        if s.texture != 0 && !valid(s) {
            return Err("stencil-subresource-resolve-or-action");
        }
        Ok(UiPass {
            color: c.texture,
            depth: d.texture,
            stencil: s.texture,
            clear_depth: (d.texture != 0 && d.load == 2).then_some(f64::from_bits(d.depth)),
            clear_stencil: (s.texture != 0 && s.load == 2).then_some(s.stencil as u32),
        })
    }
    /// Capture the explicit Metal DontCare store actions at encoder creation.
    /// Never discard an aspect of a packed depth/stencil plane if the other
    /// aspect is stored or absent: its defined bytes must survive.
    pub(in crate::metal) fn discard_after_pass(
        &self,
        id: u64,
        store: &crate::metal::texture::Store,
    ) -> [u64; 2] {
        let Ok(pass) = self.checked_ui_pass(id) else {
            return [0; 2];
        };
        let Some(desc) = self.passes.get(&id) else {
            return [0; 2];
        };
        let d = self
            .attachments
            .get(&desc.depth)
            .copied()
            .unwrap_or_default();
        let s = self
            .attachments
            .get(&desc.stencil)
            .copied()
            .unwrap_or_default();
        if pass.depth != 0 && pass.depth == pass.stencil && pass.depth != pass.color {
            return if d.store == 0
                && s.store == 0
                && store.transient_ds_target(pass.depth)
                && matches!(store.format(pass.depth), Some(255 | 260))
            {
                [pass.depth, 0]
            } else {
                [0; 2]
            };
        }
        [
            if pass.depth != 0
                && pass.depth != pass.color
                && d.store == 0
                && store.transient_ds_target(pass.depth)
                && matches!(store.format(pass.depth), Some(250 | 252))
            {
                pass.depth
            } else {
                0
            },
            if pass.stencil != 0
                && pass.stencil != pass.color
                && s.store == 0
                && store.transient_ds_target(pass.stencil)
                && store.format(pass.stencil) == Some(253)
            {
                pass.stencil
            } else {
                0
            },
        ]
    }
    /// Initial GPU islands can start only with explicit full native clears and
    /// stored single-sample color + depth (optionally same packed stencil).
    pub(in crate::metal) fn gpu_clear_pass(
        &self,
        id: u64,
    ) -> Result<crate::metal::gpu_batch::ClearPass, &'static str> {
        let pass = self.checked_ui_pass(id)?;
        let p = self.passes.get(&id).ok_or("gpu-pass-descriptor")?;
        let c = self
            .attachments
            .get(&self.arrays.get(&p.colors).ok_or("gpu-pass-color-array")?[0])
            .ok_or("gpu-pass-color")?;
        let d = self.attachments.get(&p.depth).ok_or("gpu-pass-depth")?;
        if c.load != 2 {
            return Err("gpu-pass-color-not-cleared");
        }
        if c.store != 1 {
            return Err("gpu-pass-color-not-stored");
        }
        if d.load != 2 {
            return Err("gpu-pass-depth-not-cleared");
        }
        // The modeled CPU renderer keeps attachment contents for a
        // DontCare store as well. Storing the private native depth before the
        // next CPU dependency preserves that behavior; Metal does not require
        // discarding DontCare contents.
        if pass.depth == 0 {
            return Err("gpu-pass-depth-missing");
        }
        if pass.stencil != 0 {
            let s = self.attachments.get(&p.stencil).ok_or("gpu-pass-stencil")?;
            if s.texture != d.texture {
                return Err("gpu-pass-separate-stencil");
            }
            if s.load != 2 {
                return Err("gpu-pass-stencil-not-cleared");
            }
        }
        if !c
            .color
            .iter()
            .all(|v| (0.0..=1.0).contains(&f64::from_bits(*v)))
        {
            return Err("gpu-pass-clear-color-range");
        }
        let clears = self.clears(id);
        if clears.len() != 1 || clears[0].0 != pass.color {
            return Err("gpu-pass-clear-color-coverage");
        }
        Ok(crate::metal::gpu_batch::ClearPass {
            pass,
            color: clears[0].1,
        })
    }
    pub(in crate::metal) fn debug_attachments(
        &self,
        id: u64,
        store: &crate::metal::texture::Store,
    ) -> Vec<[u64; 9]> {
        // Slots 0..7 are color, then depth and stencil. Never inspect image contents.
        let Some(p) = self.passes.get(&id) else {
            return vec![];
        };
        let empty = [0; 8];
        let cs = self.arrays.get(&p.colors).unwrap_or(&empty);
        cs.iter()
            .copied()
            .chain([p.depth, p.stencil])
            .enumerate()
            .filter_map(|(slot, id)| {
                let a = self.attachments.get(&id)?;
                Some([
                    slot as u64,
                    a.texture,
                    store.format(a.texture).unwrap_or(0),
                    a.resolve,
                    a.load,
                    a.store,
                    a.level,
                    a.slice,
                    a.plane,
                ])
            })
            .collect()
    }
}

#[cfg(test)]
mod reject_tests {
    use super::super::Pass;
    use super::*;
    #[test]
    fn positional_pass_errors_preserve_existing_acceptance() {
        let mut r = Render::default();
        assert_eq!(
            r.checked_ui_pass(1).unwrap_err(),
            "unknown-render-pass-descriptor"
        );
        r.passes.insert(
            1,
            Pass {
                colors: 2,
                depth: 0,
                stencil: 0,
            },
        );
        assert_eq!(
            r.checked_ui_pass(1).unwrap_err(),
            "unknown-color-attachments-array"
        );
        r.arrays.insert(2, [3, 0, 0, 0, 0, 0, 0, 0]);
        let mut a = Attachment {
            texture: 7,
            store: 1,
            ..Default::default()
        };
        r.attachments.insert(3, a);
        assert_eq!(r.ui_pass(1).unwrap().color, 7);
        a.resolve = 9;
        r.attachments.insert(3, a);
        assert_eq!(
            r.checked_ui_pass(1).unwrap_err(),
            "color-subresource-resolve-or-action"
        );
        a.resolve = 0;
        a.store = 0;
        r.attachments.insert(3, a);
        assert_eq!(r.checked_ui_pass(1).unwrap_err(), "color-not-stored");
    }
    #[test]
    fn discard_only_explicitly_undefined_complete_depth_stencil_planes() {
        let mut r = Render::default();
        let mut st = crate::metal::texture::Store::default();
        st.drawable(7, 4, 4, 260);
        st.drawable(8, 4, 4, 252);
        st.drawable(9, 4, 4, 253);
        r.passes.insert(
            1,
            Pass {
                colors: 2,
                depth: 4,
                stencil: 5,
            },
        );
        r.arrays.insert(2, [3, 0, 0, 0, 0, 0, 0, 0]);
        r.attachments.insert(
            3,
            Attachment {
                texture: 6,
                store: 1,
                ..Default::default()
            },
        );
        r.attachments.insert(
            4,
            Attachment {
                texture: 7,
                store: 0,
                ..Default::default()
            },
        );
        r.attachments.insert(
            5,
            Attachment {
                texture: 7,
                store: 1,
                ..Default::default()
            },
        );
        assert_eq!(r.discard_after_pass(1, &st), [0, 0]);
        r.attachments.get_mut(&5).unwrap().store = 0;
        assert_eq!(r.discard_after_pass(1, &st), [7, 0]);
        r.attachments.get_mut(&5).unwrap().texture = 0;
        assert_eq!(r.discard_after_pass(1, &st), [0, 0]); // packed stencil absent: cannot discard both.
        r.attachments.get_mut(&4).unwrap().texture = 8;
        r.attachments.get_mut(&5).unwrap().texture = 9;
        assert_eq!(r.discard_after_pass(1, &st), [8, 9]);
        r.attachments.get_mut(&4).unwrap().store = 1;
        assert_eq!(r.discard_after_pass(1, &st), [0, 9]);
    }
}
