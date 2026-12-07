//! Zero-allocation, `no_std` cooperative coroutine scheduler for embedded systems.
//!
//! `async-scheduler` runs a fixed set of stack-pinned futures on a [`executor::LocalExecutor`],
//! delegating timekeeping and low-power idle waiting to a user-provided [`executor::Environment`].
//!
//! # Execution Model & Constraints
//!
//! - Tasks are bound to their home [`executor::LocalExecutor`] when [`executor::LocalExecutor::run`]
//!   is called and never migrate between executors.
//! - Multiple executors (across cores, threads, or interrupt priorities) as well as hardware
//!   interrupt handlers can communicate and wake tasks via [`sync`] primitives such as
//!   [`sync::mailbox::Mailbox`].
//! - Task-bound futures ([`sleep`], [`sleep_until`], [`now`]) inspect the executor's `Waker`
//!   directly; polling them from third-party executors or combinators that wrap `cx.waker()` will
//!   panic.
//! - Timer deadlines are stored per-task on the executor and cleared before each poll, so any
//!   custom `Future` polling [`Sleep`] must re-poll pending [`Sleep`] children whenever the parent
//!   task is polled (standard `async`/`await`, `futures::join!`, and `futures::select!` satisfy
//!   this automatically).
//! - Cloning or dropping a task's [`core::task::Waker`] briefly enters [`critical_section::with`]
//!   (avoiding atomic CAS instructions on ARMv6-M targets); uncloned task polls (`yield_once`,
//!   `sleep`, `sleep_until`, `now`) do not clone or drop a `Waker`.

#![cfg_attr(not(test), no_std)]
#![warn(missing_docs)]
#![deny(clippy::unwrap_used)]
#![deny(clippy::unwrap_in_result)]
#![deny(clippy::undocumented_unsafe_blocks)]

pub mod executor;
pub mod mailbox;
mod sleep;
pub mod sync;
pub mod time;
mod waker;
mod yield_once;

pub use sleep::Sleep;
pub use time::CurrentTime;
pub use yield_once::Yield;

/// Yields execution of the current task until the next executor pass.
pub const fn yield_once() -> Yield {
    Yield::new()
}

/// Pauses execution of the current task for `duration`.
///
/// The deadline is computed on first poll using saturating tick addition. Durations less than or
/// equal to [`time::Duration::ZERO`] resolve immediately.
///
/// # Panics
///
/// Panics when polled outside [`executor::LocalExecutor`] or through a combinator that wraps
/// `cx.waker()`.
pub const fn sleep(duration: time::Duration) -> Sleep {
    Sleep::after(duration)
}

/// Pauses execution of the current task until `deadline` is reached.
///
/// Resolves immediately if `deadline` has already passed.
///
/// # Panics
///
/// Panics when polled outside [`executor::LocalExecutor`] or through a combinator that wraps
/// `cx.waker()`.
pub const fn sleep_until(deadline: time::Instant) -> Sleep {
    Sleep::until(deadline)
}

/// Returns the current [`time::Instant`] provided by the executor's [`executor::Environment`].
///
/// # Panics
///
/// Panics when polled outside [`executor::LocalExecutor`] or through a combinator that wraps
/// `cx.waker()`.
pub const fn now() -> CurrentTime {
    CurrentTime::new()
}

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;

#[cfg(test)]
mod test_utils;
