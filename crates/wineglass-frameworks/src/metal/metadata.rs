//! Bounded metadata for the Metal objects this backend actually exposes.
use super::{FrameworkState, GuestMemory, HashMap};

const MAX_LABELS: usize = 4096;
const MAX_GROUP_OWNERS: usize = 1024;
const MAX_GROUP_DEPTH: usize = 64;

#[derive(Clone, Debug, Default)]
struct Groups {
    labels: Vec<u64>,
    overflow: usize,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Metadata {
    labels: HashMap<u64, u64>,
    groups: HashMap<u64, Groups>,
}

impl Metadata {
    fn set_label(&mut self, object: u64, label: u64) {
        if label == 0 {
            self.labels.remove(&object);
        } else if self.labels.contains_key(&object) || self.labels.len() < MAX_LABELS {
            self.labels.insert(object, label);
        }
    }

    fn push(&mut self, object: u64, label: u64) {
        if !self.groups.contains_key(&object) && self.groups.len() >= MAX_GROUP_OWNERS {
            return;
        }
        let groups = self.groups.entry(object).or_default();
        if groups.labels.len() < MAX_GROUP_DEPTH {
            groups.labels.push(label);
        } else {
            groups.overflow = groups.overflow.saturating_add(1);
        }
    }

    fn pop(&mut self, object: u64) {
        if let Some(groups) = self.groups.get_mut(&object) {
            if groups.overflow != 0 {
                groups.overflow -= 1;
            } else {
                groups.labels.pop();
            }
            if groups.labels.is_empty() && groups.overflow == 0 {
                self.groups.remove(&object);
            }
        }
    }

    pub(super) fn close_groups(&mut self, object: u64) {
        self.groups.remove(&object);
    }
}

fn metal_object(class: &str) -> bool {
    matches!(
        class,
        "MTLDevice"
            | "MTLCommandQueue"
            | "MTLCommandBuffer"
            | "MTLRenderCommandEncoder"
            | "MTLBlitCommandEncoder"
            | "MTLBuffer"
            | "MTLTexture"
            | "MTLLibrary"
            | "MTLFunction"
            | "MTLRenderPipelineState"
            | "MTLDepthStencilState"
            | "MTLSamplerState"
    )
}

// Darwin 64-bit protocol_t: isa, name, six method/property/list pointers,
// followed by a uint32_t size. Do not treat arbitrary object pointers or
// unrecognized protocol names as a request to enable optional Metal features.
fn protocol_name(mem: &GuestMemory, object: u64) -> Option<String> {
    if object == 0 || object & 7 != 0 {
        return None;
    }
    let size = mem.read_u32(object.checked_add(64)?).ok()?;
    if !(72..=128).contains(&size) || !mem.is_mapped(object, u64::from(size)) {
        return None;
    }
    let name = mem.read_u64(object.checked_add(8)?).ok()?;
    if name == 0 {
        return None;
    }
    mem.read_cstring(name, 64).ok()
}

fn conforms(class: &str, protocol: &str) -> bool {
    if !metal_object(class) {
        return false;
    }
    class == protocol
        || protocol == "NSObject"
        || (protocol == "MTLResource" && matches!(class, "MTLBuffer" | "MTLTexture"))
        || (protocol == "MTLCommandEncoder"
            && matches!(class, "MTLRenderCommandEncoder" | "MTLBlitCommandEncoder"))
}

pub(super) fn send(
    g: &mut FrameworkState,
    sel: &str,
    args: [u64; 8],
    mem: &GuestMemory,
) -> Option<u64> {
    let [id, _, value, ..] = args;
    let class = g.objc.object_class(id)?;
    if !metal_object(class) {
        return None;
    }
    match sel {
        "conformsToProtocol:" => {
            Some(protocol_name(mem, value).is_some_and(|p| conforms(class, &p)) as u64)
        }
        // Unsupported optional APIs: explicit NO/None instead of generic stub.
        "supportsRasterizationRateMapWithLayerCount:"
        | "supportsCounterSampling:"
        | "areProgrammableSamplePositionsSupported"
        | "readWriteTextureSupport"
        | "supportsFamily:"
        | "supportsFeatureSet:"
            if Some(id) == g.metal.device =>
        {
            Some(0)
        }
        "label" => Some(g.metal.metadata.labels.get(&id).copied().unwrap_or(0)),
        "setLabel:" => {
            // Framework NSStrings and guest constant-string instances have valid
            // stable handles. The bounded metadata is not used as rendered text.
            if value == 0 || g.get_string(value).is_some() || mem.is_mapped(value, 32) {
                g.metal.metadata.set_label(id, value);
            }
            Some(0)
        }
        "pushDebugGroup:" | "popDebugGroup"
            if g.metal.commands.get(&id).is_some_and(|c| c.status <= 1)
                || g.metal.encoders.contains_key(&id) =>
        {
            if sel == "pushDebugGroup:" {
                g.metal.metadata.push(id, value);
            } else {
                g.metal.metadata.pop(id);
            }
            Some(0)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_protocols_only() {
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        mem.write_u64(0x1008, 0x1100).unwrap();
        mem.write_u32(0x1040, 96).unwrap();
        mem.write_bytes(0x1100, b"MTLRenderCommandEncoder\0")
            .unwrap();
        let name = protocol_name(&mem, 0x1000).unwrap();
        assert!(conforms("MTLRenderCommandEncoder", &name));
        assert!(!conforms("MTLBlitCommandEncoder", &name));
        assert!(conforms("MTLRenderCommandEncoder", "MTLCommandEncoder"));
        assert!(!conforms(
            "MTLRenderCommandEncoder",
            "MTLComputeCommandEncoder"
        ));
        assert!(conforms("MTLBuffer", "MTLResource"));
        assert_eq!(protocol_name(&mem, 0x1001), None);
        mem.write_u32(0x1040, 0).unwrap();
        assert_eq!(protocol_name(&mem, 0x1000), None);
    }

    #[test]
    fn buffer_initialization_reads_two_valid_adjacent_maps() {
        let mut g = FrameworkState::new();
        let device = g.objc.alloc_object("MTLDevice");
        g.metal.device = Some(device);
        let mut mem = GuestMemory::new();
        mem.map_region(0x1000, 0x1000);
        mem.map_region(0x2000, 0x1000);
        mem.write_bytes(0x1ffc, b"abcd").unwrap();
        mem.write_bytes(0x2000, b"efgh").unwrap();
        let buffer = match super::super::message(
            &mut g,
            "newBufferWithBytes:length:options:",
            [device, 0, 0x1ffc, 8, 0, 0, 0, 0],
            &mut mem,
        ) {
            Some(super::super::StubOutcome::Return(id)) => id,
            _ => panic!("expected a buffer"),
        };
        let &(ptr, len) = g.metal.buffers.get(&buffer).unwrap();
        assert_eq!(len, 8);
        assert_eq!(mem.read_bytes(ptr, 8).unwrap(), b"abcdefgh");
        assert!(matches!(
            super::super::message(
                &mut g,
                "storageMode",
                [buffer, 0, 0, 0, 0, 0, 0, 0],
                &mut mem
            ),
            Some(super::super::StubOutcome::Return(0))
        ));
        assert_eq!(
            send(
                &mut g,
                "supportsCounterSampling:",
                [device, 0, 0, 0, 0, 0, 0, 0],
                &mem
            ),
            Some(0)
        );
        assert_eq!(
            send(
                &mut g,
                "supportsFamily:",
                [device, 0, 1001, 0, 0, 0, 0, 0],
                &mem
            ),
            Some(0)
        );
        assert!(matches!(
            super::super::message(
                &mut g,
                "newBufferWithBytes:length:options:",
                [device, 0, 0x2ffc, 8, 0, 0, 0, 0],
                &mut mem
            ),
            Some(super::super::StubOutcome::Return(0))
        ));
    }

    #[test]
    fn debug_groups_bounded_and_stack_correct() {
        let mut meta = Metadata::default();
        meta.set_label(1, 10);
        assert_eq!(meta.labels[&1], 10);
        meta.set_label(1, 0);
        assert!(!meta.labels.contains_key(&1));
        for _ in 0..MAX_GROUP_DEPTH + 3 {
            meta.push(1, 10);
        }
        assert_eq!(meta.groups[&1].labels.len(), MAX_GROUP_DEPTH);
        for _ in 0..3 {
            meta.pop(1);
        }
        assert_eq!(meta.groups[&1].labels.len(), MAX_GROUP_DEPTH);
        for _ in 0..MAX_GROUP_DEPTH {
            meta.pop(1);
        }
        assert!(!meta.groups.contains_key(&1));
        meta.pop(1);
        meta.push(2, 20);
        meta.close_groups(2);
        assert!(meta.groups.is_empty());
    }
}
