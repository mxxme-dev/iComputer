//! Error metadata for a single already-executing draw, never buffer/texture contents.
use std::cell::Cell;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::metal) enum Detail {
    None,
    Read {
        slot: Option<u64>,
        offset: u64,
        bytes: usize,
        available: Option<u64>,
    },
    Texture {
        binding: &'static str,
        mip: Option<u64>,
    },
    UniformField {
        slot: u8,
        byte: usize,
        field: &'static str,
        rule: &'static str,
    },
    Vertex {
        index: u64,
        instance: u64,
        rule: &'static str,
    },
    Index {
        element: usize,
        index: u64,
        base: i64,
    },
    Raster(&'static str),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::metal) struct Fault {
    pub phase: &'static str,
    pub detail: Detail,
}
pub(in crate::metal) struct Trace(Option<Cell<Fault>>);
impl Trace {
    pub(in crate::metal) fn new(on: bool) -> Self {
        Self(on.then(|| {
            Cell::new(Fault {
                phase: "render-pass",
                detail: Detail::None,
            })
        }))
    }
    pub(in crate::metal) fn fault(&self) -> Option<Fault> {
        self.0.as_ref().map(Cell::get)
    }
    pub(in crate::metal) fn phase(&self, p: &'static str) {
        if let Some(c) = &self.0 {
            c.set(Fault {
                phase: p,
                detail: Detail::None,
            });
        }
    }
    pub(in crate::metal) fn observe<T>(
        &self,
        v: Option<T>,
        phase: &'static str,
        detail: impl FnOnce() -> Detail,
    ) -> Option<T> {
        if v.is_none() {
            if let Some(c) = &self.0 {
                c.set(Fault {
                    phase,
                    detail: detail(),
                });
            }
        }
        v
    }
    pub(in crate::metal) fn texture<T>(
        &self,
        v: Option<T>,
        binding: &'static str,
        mip: Option<u64>,
    ) -> Option<T> {
        self.observe(v, "texture-resource", || Detail::Texture { binding, mip })
    }
    pub(in crate::metal) fn uniform(
        &self,
        phase: &'static str,
        slot: u8,
        byte: usize,
        field: &'static str,
        rule: &'static str,
    ) {
        if let Some(c) = &self.0 {
            c.set(Fault {
                phase,
                detail: Detail::UniformField {
                    slot,
                    byte,
                    field,
                    rule,
                },
            });
        }
    }
    pub(in crate::metal) fn raster(&self, why: &'static str) {
        if let Some(c) = &self.0 {
            c.set(Fault {
                phase: "raster",
                detail: Detail::Raster(why),
            });
        }
    }
}
