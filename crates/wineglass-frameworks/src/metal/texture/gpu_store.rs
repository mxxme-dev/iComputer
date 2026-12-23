//! CPU-side boundary of isolated GPU islands. Texture mutations are stamped
//! with a process-unique generation (including conservatively failed attempts).
//! This prevents stale sampled GPU mirrors across islands or distinct Stores.
//! CPU remains authoritative for all guest render attachments.
use super::{Descriptor, Store};
use crate::metal::{
    gpu_batch::{ClearPass, LoadedPass},
    render::UiPass,
};
use wineglass_graphics::{
    metal_batch::{BatchLoad, BatchOutput, BatchTarget},
    metal_world_gpu::ShadowDepthKey,
};
impl Store {
    #[cfg(test)]
    pub(in crate::metal) fn test_raw_plane(&self, id: u64) -> Option<&[u8]> {
        Some(self.planes.get(&(id, 0, 0))?.as_slice())
    }
    pub(in crate::metal) fn generation(&self, id: u64) -> Option<u64> {
        self.generations.get(&id).copied()
    }
    pub(super) fn changed(&mut self, id: u64) {
        if id == 0 || (!cfg!(test) && !crate::metal::gpu_batch::enabled()) {
            return;
        }
        // A per-Store serial is unsafe for a shared GPU device when another
        // FrameworkState (or a mutated clone) has the same guest object id.
        // Never wrap: exhaustion disables caching of the affected object.
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut serial = NEXT.load(Relaxed);
        loop {
            let Some(next) = serial.checked_add(1) else {
                self.generations.remove(&id);
                return;
            };
            match NEXT.compare_exchange_weak(serial, next, Relaxed, Relaxed) {
                Ok(_) => {
                    self.generations.insert(id, serial);
                    return;
                }
                Err(observed) => serial = observed,
            }
        }
    }
    fn batch_plane(&self, id: u64) -> Option<Descriptor> {
        let d = *self.images.get(&id)?;
        (d.kind == 2 && d.samples == 1 && d.layers == 1 && d.depth == 1 && d.levels >= 1)
            .then_some(d)
    }
    fn batch_lengths(&self, pass: UiPass, target: BatchTarget) -> Option<(usize, usize, usize)> {
        let px = usize::try_from(u64::from(target.size[0]) * u64::from(target.size[1])).ok()?;
        let c = px.checked_mul(4)?;
        let d = px.checked_mul(if target.depth == 260 { 8 } else { 4 })?;
        let ck = (pass.color, 0, 0);
        let dk = (pass.depth, 0, 0);
        let mut extra = 0usize;
        for (key, n) in [(ck, c), (dk, d)] {
            if let Some(v) = self.planes.get(&key) {
                if v.len() != n {
                    return None;
                }
            } else {
                extra = extra.checked_add(n)?;
            }
        }
        let total = self.allocated.checked_add(extra)?;
        if total > 256 * 1024 * 1024
            && crate::metal::ui_probe::failure(
                "gpu-target",
                "texture-budget-exhausted",
                target.depth,
            )
        {
            eprintln!("[metal:gpu-target-budget] allocated={} extra={} total={} budget={} color={:#x} depth={:#x} size={:?} depth_format={}", self.allocated,extra,total,256*1024*1024,pass.color,pass.depth,target.size,target.depth);
        }
        (total <= 256 * 1024 * 1024).then_some((c, d, total))
    }
    fn batch_targets(&self, p: UiPass) -> Option<(Descriptor, Descriptor)> {
        let c = self.batch_plane(p.color)?;
        let d = self.batch_plane(p.depth)?;
        if p.color == 0
            || p.depth == 0
            || p.color == p.depth
            || c.width != d.width
            || c.height != d.height
            || !(1..=4096).contains(&c.width)
            || !(1..=4096).contains(&c.height)
            || c.width * c.height > 4 * 1024 * 1024
            || !matches!(c.format, 70 | 71 | 80 | 81 | 92)
        {
            return None;
        }
        if !(d.format == 252 && p.stencil == 0 || d.format == 260 && p.stencil == p.depth) {
            return None;
        }
        Some((c, d))
    }
    pub(in crate::metal) fn gpu_target(&self, clear: ClearPass) -> Option<BatchTarget> {
        let p = clear.pass;
        let (c, d) = self.batch_targets(p)?;
        let stencil = match d.format {
            252 if p.stencil == 0 && p.clear_stencil.is_none() => None,
            260 if p.stencil == p.depth => Some(p.clear_stencil? as u8),
            _ => return None,
        };
        let z = p.clear_depth?;
        if !(0. ..=1.).contains(&z) {
            return None;
        }
        let target = BatchTarget {
            size: [c.width as u32, c.height as u32],
            color: c.format,
            depth: d.format,
            clear_color: clear.color,
            clear_depth: z as f32,
            clear_stencil: stencil,
        };
        self.batch_lengths(p, target)?;
        Some(target)
    }
    pub(in crate::metal) fn gpu_publish(
        &mut self,
        clear: ClearPass,
        target: BatchTarget,
        output: BatchOutput,
    ) -> Option<()> {
        // Recheck descriptors/budget and all lengths before touching the old CPU planes.
        let now = self.gpu_target(clear)?;
        if now.size != target.size
            || now.color != target.color
            || now.depth != target.depth
            || now.clear_depth.to_bits() != target.clear_depth.to_bits()
            || now.clear_color != target.clear_color
            || now.clear_stencil != target.clear_stencil
        {
            return None;
        }
        self.publish_gpu_planes(clear.pass, target, output)
    }
    /// At a CPU boundary these are the actual authoritative, already
    /// initialized attachment bytes, not a reconstruction from descriptor
    /// clear values. Require uniform stencil for this initial loaded path.
    pub(in crate::metal) fn gpu_loaded_pass(&self, pass: UiPass) -> Option<LoadedPass> {
        let (c, d) = self.batch_targets(pass)?;
        let color = self.planes.get(&(pass.color, 0, 0))?;
        let depth = self.planes.get(&(pass.depth, 0, 0))?;
        let (pixels, dbpp) = (
            usize::try_from(c.width * c.height).ok()?,
            if d.format == 260 { 8 } else { 4 },
        );
        if color.len() != pixels.checked_mul(4)? || depth.len() != pixels.checked_mul(dbpp)? {
            return None;
        }
        // The costly full-plane validation is deferred until the eligible
        // draw run has passed the GPU work-size threshold.
        let stencil = if dbpp == 8 {
            Some(*depth.get(4)?)
        } else {
            None
        };
        // Color/depth clear fields are ignored by native Load; uniform
        // stencil is reestablished explicitly after exact depth restore.
        let target = BatchTarget {
            size: [c.width as u32, c.height as u32],
            color: c.format,
            depth: d.format,
            clear_color: [0; 4],
            clear_depth: 0.,
            clear_stencil: stencil,
        };
        Some(LoadedPass {
            pass,
            target,
            color_generation: self.generation(pass.color)?,
            depth_generation: self.generation(pass.depth)?,
        })
    }
    pub(in crate::metal) fn gpu_load_bytes(&self, loaded: LoadedPass) -> Option<BatchLoad<'_>> {
        let p = loaded.pass;
        if self.generation(p.color) != Some(loaded.color_generation)
            || self.generation(p.depth) != Some(loaded.depth_generation)
        {
            return None;
        }
        let depth = self.planes.get(&(p.depth, 0, 0))?.as_slice();
        let dbpp = if loaded.target.depth == 260 { 8 } else { 4 };
        if depth.chunks_exact(dbpp).any(|p| {
            !(0.0..=1.0).contains(&f32::from_le_bytes(p[..4].try_into().unwrap()))
                || dbpp == 8 && Some(p[4]) != loaded.target.clear_stencil
        }) {
            return None;
        }
        Some(BatchLoad {
            color: self.planes.get(&(p.color, 0, 0))?.as_slice(),
            depth,
            depth_key: ShadowDepthKey {
                texture_id: p.depth,
                generation: loaded.depth_generation,
                format: loaded.target.depth,
                size: loaded.target.size,
            },
        })
    }
    pub(in crate::metal) fn gpu_publish_loaded(
        &mut self,
        loaded: LoadedPass,
        output: BatchOutput,
    ) -> Option<()> {
        if self.generation(loaded.pass.color) != Some(loaded.color_generation)
            || self.generation(loaded.pass.depth) != Some(loaded.depth_generation)
        {
            return None;
        }
        // No CPU writes can interleave while the isolated GPU batch is in
        // flight. The generation checks enforce that even on future changes.
        self.publish_gpu_planes(loaded.pass, loaded.target, output)
    }
    fn publish_gpu_planes(
        &mut self,
        pass: UiPass,
        target: BatchTarget,
        output: BatchOutput,
    ) -> Option<()> {
        let (cl, dl, total) = self.batch_lengths(pass, target)?;
        if output.color.len() != cl
            || output.depth.len() != cl
            || output
                .depth
                .chunks_exact(4)
                .any(|p| !(0. ..=1.).contains(&f32::from_le_bytes(p.try_into().unwrap())))
        {
            return None;
        }
        let ck = (pass.color, 0, 0);
        let dk = (pass.depth, 0, 0);
        let depth = if target.depth == 260 {
            let stencil = output.stencil?;
            if stencil.len() != cl / 4 || stencil.iter().any(|&v| Some(v) != target.clear_stencil) {
                return None;
            }
            let mut packed = Vec::new();
            packed.try_reserve_exact(dl).ok()?;
            if let Some(old) = self.planes.get(&dk) {
                packed.extend_from_slice(old);
            } else {
                packed.resize(dl, 0);
            }
            // Preserve Metal's software padding bytes; copy real native depth
            // and independently read back the unchanged stencil aspect.
            for ((p, z), st) in packed
                .chunks_exact_mut(8)
                .zip(output.depth.chunks_exact(4))
                .zip(stencil)
            {
                p[..4].copy_from_slice(z);
                p[4] = st;
            }
            packed
        } else {
            if output.stencil.is_some() {
                return None;
            }
            output.depth
        };
        let missing = usize::from(!self.planes.contains_key(&ck))
            + usize::from(!self.planes.contains_key(&dk));
        self.planes.try_reserve(missing).ok()?;
        self.planes.insert(ck, output.color);
        self.planes.insert(dk, depth);
        self.allocated = total;
        self.changed(pass.color);
        self.changed(pass.depth);
        Some(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::metal::render::UiPass;
    #[test]
    fn process_unique_generation_prevents_reused_id_or_mutated_clone_collisions() {
        let mut a = Store::default();
        let mut b = Store::default();
        a.changed(1);
        b.changed(1);
        assert_ne!(a.generation(1), b.generation(1));
        let mut clone = a.clone();
        assert_eq!(a.generation(1), clone.generation(1)); // same actual content
        a.changed(1);
        clone.changed(1);
        assert_ne!(a.generation(1), clone.generation(1));
        assert_ne!(b.generation(1), clone.generation(1));
    }
    #[test]
    fn loaded_snapshot_validates_actual_uniform_stencil_and_stamp() {
        let mut s = Store::default();
        for (id, f) in [(1, 80), (2, 260)] {
            s.images.insert(
                id,
                Descriptor {
                    width: 2,
                    height: 1,
                    format: f,
                    ..Default::default()
                },
            );
            s.changed(id);
        }
        let pass = UiPass {
            color: 1,
            depth: 2,
            stencil: 2,
            clear_depth: None,
            clear_stencil: None,
        };
        assert!(s.gpu_loaded_pass(pass).is_none());
        s.planes.insert((1, 0, 0), vec![3; 8]);
        s.planes.insert(
            (2, 0, 0),
            [0, 0, 0, 0, 4, 9, 10, 11, 0, 0, 0, 0, 5, 12, 13, 14].to_vec(),
        );
        let bad = s.gpu_loaded_pass(pass).unwrap();
        assert!(s.gpu_load_bytes(bad).is_none());
        s.planes.get_mut(&(2, 0, 0)).unwrap()[12] = 4;
        s.changed(2);
        let valid = s.gpu_loaded_pass(pass).unwrap();
        assert!(s.gpu_load_bytes(valid).is_some());
        s.changed(1);
        assert!(s.gpu_load_bytes(valid).is_none());
    }
    #[test]
    fn packed_result_publishes_actual_aspects_preserves_padding_and_rejects_bad_readback() {
        let mut s = Store::default();
        for (id, f) in [(1, 80), (2, 260)] {
            s.images.insert(
                id,
                Descriptor {
                    width: 2,
                    height: 1,
                    format: f,
                    ..Default::default()
                },
            );
            s.changed(id);
        }
        let mut d = Vec::new();
        for pad in [[1, 2, 3], [8, 9, 10]] {
            d.extend_from_slice(&0.25f32.to_le_bytes());
            d.push(3);
            d.extend_from_slice(&pad);
        }
        s.allocated = d.len();
        s.planes.insert((2, 0, 0), d.clone());
        let p = ClearPass {
            pass: UiPass {
                color: 1,
                depth: 2,
                stencil: 2,
                clear_depth: Some(0.),
                clear_stencil: Some(9),
            },
            color: [1, 2, 3, 255],
        };
        let target = s.gpu_target(p).unwrap();
        let mk = |stencil| BatchOutput {
            color: vec![0xa0; 8],
            depth: [0.5f32, 0.75]
                .into_iter()
                .flat_map(f32::to_le_bytes)
                .collect(),
            stencil: Some(stencil),
            elapsed_ms: 0.,
            stats: Default::default(),
        };
        let stamp = s.generation(2);
        assert!(s.gpu_publish(p, target, mk(vec![9, 8])).is_none());
        assert_eq!(s.generation(2), stamp);
        assert_eq!(s.planes[&(2, 0, 0)], d);
        assert!(s.gpu_publish(p, target, mk(vec![9, 9])).is_some());
        assert!(s.generation(2) > stamp);
        assert_eq!(s.allocated, 24);
        assert_eq!(s.planes[&(1, 0, 0)], vec![0xa0; 8]);
        let raw = &s.planes[&(2, 0, 0)];
        assert_eq!(f32::from_le_bytes(raw[..4].try_into().unwrap()), 0.5);
        assert_eq!(&raw[4..8], &[9, 1, 2, 3]);
        assert_eq!(f32::from_le_bytes(raw[8..12].try_into().unwrap()), 0.75);
        assert_eq!(&raw[12..], &[9, 8, 9, 10]);
    }
}
