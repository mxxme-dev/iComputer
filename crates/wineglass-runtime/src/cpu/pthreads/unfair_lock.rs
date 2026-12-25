//! Guest-local, non-recursive unfair locks. The opaque Darwin lock word is
//! zero while unlocked and holds a nonzero guest token while owned. Never
//! use host thread IDs, host mutexes, or perform a host-blocking wait.

use super::{Machine, Wait};
use crate::cpu::ExecError;
use std::collections::BTreeMap;

#[derive(Clone, Copy)]
struct OwnedLock {
    owner: Option<u64>,
    word: u32,
}

pub(super) struct UnfairLocks {
    by_address: BTreeMap<u64, OwnedLock>,
    next_word: u32,
}

impl Default for UnfairLocks {
    fn default() -> Self {
        Self {
            by_address: BTreeMap::new(),
            next_word: 2,
        }
    }
}

impl UnfairLocks {
    fn take_word(&mut self) -> u32 {
        let word = self.next_word;
        self.next_word = self.next_word.wrapping_add(2).max(2);
        word
    }

    pub(super) fn retire_owner(&mut self, id: u64) {
        // Unfair locks are not robust mutexes. Leaving them locked is safer
        // than inventing a successful unlock or letting a reused ID inherit it.
        for lock in self.by_address.values_mut() {
            if lock.owner == Some(id) {
                lock.owner = None;
            }
        }
    }
}

impl Machine {
    pub(super) fn unfair_lock_call(&mut self, op: &str, address: u64) -> Result<u64, ExecError> {
        if address == 0 || address % 4 != 0 || !self.memory.is_mapped(address, 4) {
            return Err(ExecError::Pthread("invalid os_unfair_lock address"));
        }
        let nslock_try = op == "wineglass_nslock_trylock";
        let op = match op {
            "wineglass_nslock_lock" => "os_unfair_lock_lock",
            "wineglass_nslock_trylock" => "os_unfair_lock_trylock",
            "wineglass_nslock_unlock" => "os_unfair_lock_unlock",
            _ => op,
        };
        let word = self.memory.read_u32(address)?;
        let active = self.threads.active;
        let owned = self.threads.unfair_locks.by_address.get(&address).copied();
        if owned.map_or(word != 0, |lock| lock.word != word) {
            return Err(ExecError::Pthread(
                "os_unfair_lock word disagrees with guest ownership",
            ));
        }
        match (op, owned) {
            ("os_unfair_lock_lock" | "os_unfair_lock_trylock", None) => {
                let word = self.threads.unfair_locks.take_word();
                self.memory.write_u32(address, word)?;
                self.threads.unfair_locks.by_address.insert(
                    address,
                    OwnedLock {
                        owner: Some(active),
                        word,
                    },
                );
                Ok(u64::from(op == "os_unfair_lock_trylock"))
            }
            ("os_unfair_lock_lock" | "os_unfair_lock_trylock", Some(lock)) => {
                if lock.owner == Some(active) {
                    if nslock_try {
                        return Ok(0);
                    }
                    return Err(ExecError::Pthread("recursive os_unfair_lock acquisition"));
                }
                if op == "os_unfair_lock_trylock" {
                    return Ok(0);
                }
                if lock.owner.is_none() {
                    return Err(ExecError::Pthread("os_unfair_lock owner has exited"));
                }
                self.threads.park(Wait::UnfairLock(address));
                Ok(0)
            }
            ("os_unfair_lock_unlock", Some(lock)) if lock.owner == Some(active) => {
                if let Some(index) = self
                    .threads
                    .blocked
                    .iter()
                    .position(|&(_, wait)| matches!(wait, Wait::UnfairLock(a) if a == address))
                {
                    // Validate/write the new owner word before removing the waiter.
                    let id = self.threads.blocked[index].0;
                    let word = self.threads.unfair_locks.take_word();
                    self.memory.write_u32(address, word)?;
                    self.threads.unfair_locks.by_address.insert(
                        address,
                        OwnedLock {
                            owner: Some(id),
                            word,
                        },
                    );
                    self.threads.blocked.remove(index).unwrap();
                    self.threads.resume(id, None);
                } else {
                    self.memory.write_u32(address, 0)?;
                    self.threads.unfair_locks.by_address.remove(&address);
                }
                Ok(0)
            }
            ("os_unfair_lock_unlock", _) => {
                Err(ExecError::Pthread("os_unfair_lock unlock by non-owner"))
            }
            _ => Err(ExecError::Pthread("invalid os_unfair_lock operation")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cpu::CpuState, memory::GuestMemory, stubs::StubRegistry};

    fn fixture() -> Machine {
        let mut memory = GuestMemory::new();
        memory.map_region(0x1000, 0x1000);
        Machine::new(
            CpuState::new(0x1000, 0),
            memory,
            StubRegistry::with_builtins(),
            vec![],
        )
    }

    #[test]
    fn unfair_lock_word_and_contention_are_guest_local() {
        let mut m = fixture();
        let address = 0x1100;
        m.memory.write_u32(address + 4, 0xdead_beef).unwrap();
        m.threads.active = 2;
        assert_eq!(
            m.unfair_lock_call("os_unfair_lock_trylock", address)
                .unwrap(),
            1
        );
        let first = m.memory.read_u32(address).unwrap();
        assert_ne!(first, 0);
        assert!(m.unfair_lock_call("os_unfair_lock_lock", address).is_err());
        assert!(m
            .unfair_lock_call("os_unfair_lock_trylock", address)
            .is_err());
        m.threads.active = 1;
        assert_eq!(
            m.unfair_lock_call("os_unfair_lock_trylock", address)
                .unwrap(),
            0
        );
        assert!(m
            .unfair_lock_call("os_unfair_lock_unlock", address)
            .is_err());
        assert_eq!(
            m.unfair_lock_call("os_unfair_lock_lock", address).unwrap(),
            0
        );
        assert!(m.threads.main_waiting());
        assert_eq!(m.memory.read_u32(address).unwrap(), first);
        m.threads.active = 2;
        assert_eq!(
            m.unfair_lock_call("os_unfair_lock_unlock", address)
                .unwrap(),
            0
        );
        assert!(!m.threads.main_waiting());
        let second = m.memory.read_u32(address).unwrap();
        assert_ne!(second, 0);
        assert_ne!(second, first);
        m.threads.active = 1;
        assert_eq!(
            m.unfair_lock_call("os_unfair_lock_unlock", address)
                .unwrap(),
            0
        );
        assert_eq!(m.memory.read_u32(address).unwrap(), 0);
        assert_eq!(m.memory.read_u32(address + 4).unwrap(), 0xdead_beef);
    }

    #[test]
    fn foundation_nslock_nonrecursive_trylock_and_scheduler_handoff() {
        let mut m = fixture();
        let address = 0x1100;
        m.threads.active = 2;
        assert_eq!(
            m.unfair_lock_call("wineglass_nslock_trylock", address)
                .unwrap(),
            1
        );
        assert_eq!(
            m.unfair_lock_call("wineglass_nslock_trylock", address)
                .unwrap(),
            0
        );
        assert!(m
            .unfair_lock_call("wineglass_nslock_lock", address)
            .is_err());
        m.threads.active = 1;
        assert_eq!(
            m.unfair_lock_call("wineglass_nslock_trylock", address)
                .unwrap(),
            0
        );
        assert!(m
            .unfair_lock_call("wineglass_nslock_unlock", address)
            .is_err());
        assert_eq!(
            m.unfair_lock_call("wineglass_nslock_lock", address)
                .unwrap(),
            0
        );
        assert!(m.threads.main_waiting());
        m.threads.active = 2;
        m.unfair_lock_call("wineglass_nslock_unlock", address)
            .unwrap();
        assert!(!m.threads.main_waiting());
        assert!(m
            .unfair_lock_call("wineglass_nslock_unlock", address)
            .is_err());
        m.threads.active = 1;
        m.unfair_lock_call("wineglass_nslock_unlock", address)
            .unwrap();
        assert_eq!(m.memory.read_u32(address).unwrap(), 0);
    }

    #[test]
    fn unfair_lock_rejects_bad_words_and_retired_owners() {
        let mut m = fixture();
        let address = 0x1100;
        assert!(m.unfair_lock_call("os_unfair_lock_lock", 0).is_err());
        assert!(m
            .unfair_lock_call("os_unfair_lock_lock", address + 1)
            .is_err());
        assert!(m.unfair_lock_call("os_unfair_lock_lock", 0x3000).is_err());
        m.memory.write_u32(address, 0xdead_beef).unwrap();
        assert!(m.unfair_lock_call("os_unfair_lock_lock", address).is_err());
        m.memory.write_u32(address, 0).unwrap();
        m.threads.active = 2;
        assert_eq!(
            m.unfair_lock_call("os_unfair_lock_lock", address).unwrap(),
            0
        );
        m.threads.retire_thread_identity(2);
        assert!(m
            .unfair_lock_call("os_unfair_lock_unlock", address)
            .is_err());
        assert!(m.unfair_lock_call("os_unfair_lock_lock", address).is_err());
        assert_ne!(m.memory.read_u32(address).unwrap(), 0);
    }
}
