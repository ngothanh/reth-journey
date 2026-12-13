use crate::trigger::Round;
use crate::{Guard, Reclaimer, Retirable, Root, RoundReport};

pub struct Leak {}

pub struct LeakGuard {}

impl Leak {
    pub fn new() -> Self {
        Self {}
    }
}

impl Default for Leak {
    fn default() -> Self {
        Self::new()
    }
}

impl Guard for LeakGuard {
    fn try_protect<T>(&mut self, addr: *mut T, _root: &Root<T>) -> Result<*mut T, *mut T> {
        Ok(addr)
    }
}

unsafe impl Reclaimer for Leak {
    type Guard = LeakGuard;

    fn guard(&self) -> Self::Guard {
        LeakGuard {}
    }

    unsafe fn retire<T: Retirable>(&self, obj: *mut T) -> Option<Round> {
        let _ = obj;
        None
    }

    fn config(&self) -> &crate::ReclaimConfig {
        &crate::ReclaimConfig::DEFAULT // Leak starts no round: no setting changes anything
    }

    fn tick(&self) -> Option<Round> {
        None
    }

    fn run_round(&self, _round: Round) -> RoundReport {
        unreachable!()
    }

    fn abandon_round(&self, _round: Round) {
        unreachable!()
    }

    fn take_round_now(&self) -> Option<Round> {
        None
    }

    fn rounds_in_progress(&self) -> usize {
        0
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;
    use crate::RetireLink;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// Plays the role of a segment. `drops` counts how many times a node was
    /// really dropped, so a test can see whether the scheme freed it.
    struct Node {
        link: RetireLink,
        drops: Arc<AtomicUsize>,
    }

    impl Drop for Node {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::Relaxed);
        }
    }

    unsafe impl Retirable for Node {
        fn retire_link(&self) -> &RetireLink {
            &self.link
        }

        unsafe fn reclaim(ptr: *mut Self) {
            // SAFETY: the node was made with `Box::new`, and the caller promises
            // nobody holds it any more.
            unsafe { drop(Box::from_raw(ptr)) };
        }
    }

    #[test]
    fn a_retired_object_is_never_reclaimed() {
        let drops = Arc::new(AtomicUsize::new(0));
        let mut nodes = Vec::new();

        {
            let leak = Leak::new();
            for _ in 0..3 {
                let node = Box::into_raw(Box::new(Node {
                    link: RetireLink::new(),
                    drops: Arc::clone(&drops),
                }));
                nodes.push(node);
                // SAFETY: the node is in no root, it is retired once, and the
                // scheme never touches it again — `Leak` keeps no pile.
                unsafe { leak.retire(node) };
            }
        } // the scheme goes away here

        // Not while the scheme lived, and not when it went away either.
        assert_eq!(drops.load(Ordering::Relaxed), 0);

        // The leak IS the behavior under test. Free the nodes by hand so Miri's leak check
        // stays on for the whole crate instead of being switched off for this one feature.
        for node in nodes {
            // SAFETY: `Leak` never freed or kept these; the test still owns them.
            unsafe { drop(Box::from_raw(node)) };
        }
        assert_eq!(drops.load(Ordering::Relaxed), 3);
    }
}
