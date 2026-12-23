//! Bounded immutable sampled resources tied to one hardware device. Identity
//! includes process-unique mutation generation and actual subresource shape.
use super::SourceStamp;
use std::sync::Arc;
const MAX_ENTRIES: usize = 64;
const MAX_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Key {
    pub stamp: SourceStamp,
    pub format: u64,
    pub size: [u32; 2],
    pub layers: u32,
    pub levels: u32,
}
struct Entry {
    key: Key,
    bytes: usize,
    texture: Arc<wgpu::Texture>,
}
/// The Vec is a small LRU, oldest first. Evicting a cache entry does not
/// invalidate textures still owned by an in-flight batch.
#[derive(Default)]
pub(super) struct Cache {
    entries: Vec<Entry>,
    used: usize,
}
impl Cache {
    pub fn clear(&mut self) {
        self.entries.clear();
        self.used = 0;
    }
    pub fn get(&mut self, key: Key) -> Option<Arc<wgpu::Texture>> {
        let i = self.entries.iter().position(|v| v.key == key)?;
        let entry = self.entries.remove(i);
        let result = entry.texture.clone();
        self.entries.push(entry);
        Some(result)
    }
    pub fn insert(&mut self, key: Key, bytes: usize, texture: Arc<wgpu::Texture>) {
        if key.stamp.id == 0 || key.stamp.generation == 0 || bytes > MAX_BYTES {
            return;
        }
        // A newer allocation/content generation retires every old shape
        // for the same guest id without mutating any referenced texture.
        self.entries.retain(|entry| {
            let drop = entry.key == key
                || (entry.key.stamp.id == key.stamp.id
                    && entry.key.stamp.generation != key.stamp.generation);
            if drop {
                self.used -= entry.bytes;
            }
            !drop
        });
        while self.entries.len() >= MAX_ENTRIES || self.used.saturating_add(bytes) > MAX_BYTES {
            self.used -= self.entries.remove(0).bytes;
        }
        self.used += bytes;
        self.entries.push(Entry {
            key,
            bytes,
            texture,
        });
    }
}
