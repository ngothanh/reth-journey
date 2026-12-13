//! Small building blocks shared by `concurrent` and `reclaim`.
//!
//! The same split as crossbeam: `crossbeam-utils` holds `CachePadded` and
//! `Backoff`, and both `crossbeam-epoch` and `crossbeam-queue` depend on it.
//! Here `concurrent` depends on `reclaim`, so anything both of them need has to
//! live below both, in this crate.
//!
//! The rule (2026-11-15): anything that needs no memory reclamation lives here, so
//! `reclaim` can use it. That is why `Parker` and the bounded MPMC ring moved here from
//! `concurrent`, and why `EventCount` and the bounded channel will be built here.

mod backoff;
mod cache_padded;
mod mpmc;
mod parker;
pub mod sync;

pub use backoff::Backoff;
pub use cache_padded::CachePadded;
pub use mpmc::MpmcRing;
pub use parker::{Parker, Unparker};
