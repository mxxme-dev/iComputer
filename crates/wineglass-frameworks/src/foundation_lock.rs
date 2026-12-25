//! Foundation NSLock uses the guest scheduler's real non-recursive lock.
//! No blocking host mutex and no inferred owner from a host thread or SP.
use crate::{FrameworkState, GuestMemory, StubOutcome};
use std::collections::HashMap;
use wineglass_runtime::stubs::FoundationLockOp;
const MAX_LOCKS: usize = 1024;
#[derive(Clone, Debug, Default)]
pub(super) struct State(HashMap<u64, u64>);

pub(super) fn initialize(state: &mut State, object: u64, mem: &mut GuestMemory) -> Option<u64> {
    if let Some(&word) = state.0.get(&object) {
        return mem.is_mapped(word, 4).then_some(word);
    }
    if object == 0 || state.0.len() >= MAX_LOCKS {
        return None;
    }
    let word = mem.allocate_scratch(4)?;
    if mem.write_u32(word, 0).is_err() {
        mem.release_scratch(word);
        return None;
    }
    state.0.insert(object, word);
    Some(word)
}
pub(super) fn message(
    g: &mut FrameworkState,
    receiver: u64,
    sel: &str,
    mem: &mut GuestMemory,
) -> Option<StubOutcome> {
    if g.objc.object_class(receiver) != Some("NSLock") {
        return None;
    }
    let op = match sel {
        "init" => {
            return Some(
                if initialize(&mut g.foundation_locks, receiver, mem).is_some() {
                    StubOutcome::Return(receiver)
                } else {
                    StubOutcome::Exit(134)
                },
            )
        }
        "lock" => FoundationLockOp::Lock,
        "tryLock" => FoundationLockOp::TryLock,
        "unlock" => FoundationLockOp::Unlock,
        _ => return None,
    };
    let Some(address) = g
        .foundation_locks
        .0
        .get(&receiver)
        .copied()
        .filter(|&p| mem.is_mapped(p, 4))
    else {
        eprintln!("[wineglass] NSLock used without initialized guest lock");
        return Some(StubOutcome::Exit(134));
    };
    Some(StubOutcome::FoundationLock {
        address,
        operation: op,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn object_lock_words_are_distinct_and_init_does_not_clear_owned_word() {
        let mut m = GuestMemory::new();
        let mut g = FrameworkState::new();
        let first = g.objc.alloc_object("NSLock");
        let second = g.objc.alloc_object("NSLock");
        assert_eq!(
            message(&mut g, first, "init", &mut m),
            Some(StubOutcome::Return(first))
        );
        assert_eq!(
            message(&mut g, second, "init", &mut m),
            Some(StubOutcome::Return(second))
        );
        let a = g.foundation_locks.0[&first];
        let b = g.foundation_locks.0[&second];
        assert_ne!(a, b);
        assert_eq!(m.read_u32(a).unwrap(), 0);
        m.write_u32(a, 2).unwrap();
        assert_eq!(
            message(&mut g, first, "init", &mut m),
            Some(StubOutcome::Return(first))
        );
        assert_eq!(m.read_u32(a).unwrap(), 2);
        assert_eq!(
            message(&mut g, first, "tryLock", &mut m),
            Some(StubOutcome::FoundationLock {
                address: a,
                operation: FoundationLockOp::TryLock
            })
        );
        assert_eq!(
            message(&mut g, second, "lock", &mut m),
            Some(StubOutcome::FoundationLock {
                address: b,
                operation: FoundationLockOp::Lock
            })
        );
        assert_eq!(
            message(&mut g, first, "unlock", &mut m),
            Some(StubOutcome::FoundationLock {
                address: a,
                operation: FoundationLockOp::Unlock
            })
        );
        let uninit = g.objc.alloc_object("NSLock");
        assert_eq!(
            message(&mut g, uninit, "lock", &mut m),
            Some(StubOutcome::Exit(134))
        );
    }
}
