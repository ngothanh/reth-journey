//! The loom shim, shared by every crate above this one.
//!
//! Under `--cfg loom` each item here comes from `loom`, so a model explores every
//! interleaving of the code built on it; otherwise from `core`/`std`. A single std
//! atomic that slips past this module makes loom blind to that access, so production
//! code in `reclaim` and `concurrent` imports its atomics, cells, `Arc`, thread handles
//! and `thread_local!` from here and nowhere else.
//!
//! Two deliberate exceptions live at their use sites, not here:
//! - a `static` cannot hold a loom atomic (`loom::sync::atomic::AtomicU64::new` is not
//!   `const`): a global counter keeps `std::sync::atomic` (`reclaim`'s `NEXT_ID`);
//! - a lock whose guard hands out `&T` beyond any closure cannot use loom's cell
//!   (`concurrent::rw_lock` keeps `core::cell::UnsafeCell` and lets Miri check the data).
//!
//! `UnsafeCell` here is the `with` / `with_mut` shape on both builds, so code reads the
//! same either way; under loom every such access is a checked memory operation.

#[cfg(not(loom))]
pub use core::sync::atomic::{
    AtomicBool, AtomicIsize, AtomicPtr, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering,
};
#[cfg(loom)]
pub use loom::sync::atomic::{
    AtomicBool, AtomicIsize, AtomicPtr, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering,
};

#[cfg(not(loom))]
pub use std::sync::Arc;
#[cfg(loom)]
pub use loom::sync::Arc;

#[cfg(not(loom))]
pub use std::thread_local;
#[cfg(loom)]
pub use loom::thread_local;

/// The current thread and its handle, for a waiter that parks and is unparked. Under loom
/// these are loom's, so a model can explore the handoff — with one caveat recorded in
/// `reclaim`'s journal (entry 48): loom's `unpark` orders memory into the target even when
/// it is not parked, which is stronger than std's documented rule.
#[cfg(not(loom))]
pub use std::thread::{current, Thread};
#[cfg(loom)]
pub use loom::thread::{current, Thread};

#[cfg(loom)]
pub use loom::cell::UnsafeCell;

/// `core::cell::UnsafeCell` behind loom's `with` / `with_mut` shape, so the same call
/// reads correctly on both builds.
#[cfg(not(loom))]
#[derive(Debug, Default)]
pub struct UnsafeCell<T>(core::cell::UnsafeCell<T>);

#[cfg(not(loom))]
impl<T> UnsafeCell<T> {
    pub const fn new(value: T) -> Self {
        Self(core::cell::UnsafeCell::new(value))
    }

    /// Runs `f` on a shared pointer to the value.
    pub fn with<R>(&self, f: impl FnOnce(*const T) -> R) -> R {
        f(self.0.get())
    }

    /// Runs `f` on a mutable pointer to the value.
    pub fn with_mut<R>(&self, f: impl FnOnce(*mut T) -> R) -> R {
        f(self.0.get())
    }
}
