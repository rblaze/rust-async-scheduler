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
//!
//! # `critical-section` Setup
//!
//! Downstream binary crates and test binaries must link a [`critical_section`] implementation for
//! their target — for example, `cortex-m` with `features = ["critical-section-single-core"]` (or a
//! HAL-provided implementation) on bare metal, or
//! `critical-section = { version = "1", features = ["std"] }` in `std` binaries and host tests.
//!
//! # Example
//!
//! ```
//! use core::pin::pin;
//! use core::sync::atomic::{AtomicBool, AtomicI64, Ordering};
//!
//! use async_scheduler::executor::{Environment, LocalExecutor};
//! use async_scheduler::mailbox::Mailbox;
//! use async_scheduler::time::{Duration, Instant};
//!
//! /// Simulated clock: instead of sleeping, jumps straight to the requested deadline.
//! #[derive(Debug, Default)]
//! struct SimEnv(AtomicI64);
//!
//! impl Environment for SimEnv {
//!     fn wait_for_event_with_deadline(&self, event: &AtomicBool, tick: Option<Instant>) {
//!         if !event.load(Ordering::Acquire) && let Some(deadline) = tick {
//!             self.0.fetch_max(deadline.ticks(), Ordering::Relaxed);
//!         }
//!     }
//!
//!     fn ticks(&self) -> Instant {
//!         Instant::new(self.0.load(Ordering::Relaxed))
//!     }
//! }
//!
//! let env = SimEnv::default();
//! let readings = Mailbox::new();
//! let mut received = [0_u16; 3];
//!
//! {
//!     // Drift-free periodic producer: wakes every 10 ticks.
//!     let producer = pin!(async {
//!         let mut deadline = async_scheduler::now().await;
//!         for sample in 1..=3_u16 {
//!             deadline += Duration::new(10);
//!             async_scheduler::sleep_until(deadline).await;
//!             readings.post(sample * 100);
//!         }
//!     });
//!
//!     let consumer = pin!(async {
//!         for slot in &mut received {
//!             *slot = readings.read().await.expect("single reader");
//!         }
//!     });
//!
//!     LocalExecutor::new(&env).run([producer, consumer]);
//! }
//!
//! assert_eq!(received, [100, 200, 300]);
//! assert_eq!(env.ticks(), Instant::new(30));
//! ```

#![cfg_attr(not(test), no_std)]
#![warn(missing_docs)]
#![warn(missing_debug_implementations)]
#![warn(unreachable_pub)]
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
pub use time::Now;
pub use yield_once::Yield;

/// Yields execution of the current task until the next executor pass.
///
/// Other runnable tasks are polled before the yielding task resumes.
///
/// # Examples
///
/// ```
/// use core::cell::RefCell;
/// use core::pin::pin;
/// use async_scheduler::executor::LocalExecutor;
/// # #[derive(Debug, Default)]
/// # struct SimEnv(core::sync::atomic::AtomicI64);
/// # impl async_scheduler::executor::Environment for SimEnv {
/// #     fn wait_for_event_with_deadline(
/// #         &self,
/// #         event: &core::sync::atomic::AtomicBool,
/// #         tick: Option<async_scheduler::time::Instant>,
/// #     ) {
/// #         use core::sync::atomic::Ordering;
/// #         if !event.load(Ordering::Acquire) && let Some(deadline) = tick {
/// #             self.0.fetch_max(deadline.ticks(), Ordering::Relaxed);
/// #         }
/// #     }
/// #     fn ticks(&self) -> async_scheduler::time::Instant {
/// #         async_scheduler::time::Instant::new(self.0.load(core::sync::atomic::Ordering::Relaxed))
/// #     }
/// # }
///
/// let env = SimEnv::default();
/// let log = RefCell::new(Vec::new());
/// {
///     let a = pin!(async {
///         log.borrow_mut().push("a1");
///         async_scheduler::yield_once().await;
///         log.borrow_mut().push("a2");
///     });
///     let b = pin!(async {
///         log.borrow_mut().push("b1");
///     });
///     LocalExecutor::new(&env).run([a, b]);
/// }
/// assert_eq!(log.into_inner(), ["a1", "b1", "a2"]);
/// ```
pub const fn yield_once() -> Yield {
    Yield::new()
}

/// Pauses execution of the current task for `duration`.
///
/// The deadline is computed on first poll using saturating tick addition. Durations less than or
/// equal to [`time::Duration::ZERO`] resolve immediately.
///
/// # Examples
///
/// ```
/// use core::pin::pin;
/// use async_scheduler::executor::LocalExecutor;
/// use async_scheduler::time::{Duration, Instant};
/// # #[derive(Debug, Default)]
/// # struct SimEnv(core::sync::atomic::AtomicI64);
/// # impl async_scheduler::executor::Environment for SimEnv {
/// #     fn wait_for_event_with_deadline(
/// #         &self,
/// #         event: &core::sync::atomic::AtomicBool,
/// #         tick: Option<async_scheduler::time::Instant>,
/// #     ) {
/// #         use core::sync::atomic::Ordering;
/// #         if !event.load(Ordering::Acquire) && let Some(deadline) = tick {
/// #             self.0.fetch_max(deadline.ticks(), Ordering::Relaxed);
/// #         }
/// #     }
/// #     fn ticks(&self) -> async_scheduler::time::Instant {
/// #         async_scheduler::time::Instant::new(self.0.load(core::sync::atomic::Ordering::Relaxed))
/// #     }
/// # }
///
/// let env = SimEnv::default();
/// let task = pin!(async {
///     async_scheduler::sleep(Duration::new(100)).await;
///     assert_eq!(async_scheduler::now().await, Instant::new(100));
/// });
/// LocalExecutor::new(&env).run([task]);
/// ```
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
/// # Examples
///
/// ```
/// use core::pin::pin;
/// use async_scheduler::executor::LocalExecutor;
/// use async_scheduler::time::{Duration, Instant};
/// # #[derive(Debug, Default)]
/// # struct SimEnv(core::sync::atomic::AtomicI64);
/// # impl async_scheduler::executor::Environment for SimEnv {
/// #     fn wait_for_event_with_deadline(
/// #         &self,
/// #         event: &core::sync::atomic::AtomicBool,
/// #         tick: Option<async_scheduler::time::Instant>,
/// #     ) {
/// #         use core::sync::atomic::Ordering;
/// #         if !event.load(Ordering::Acquire) && let Some(deadline) = tick {
/// #             self.0.fetch_max(deadline.ticks(), Ordering::Relaxed);
/// #         }
/// #     }
/// #     fn ticks(&self) -> async_scheduler::time::Instant {
/// #         async_scheduler::time::Instant::new(self.0.load(core::sync::atomic::Ordering::Relaxed))
/// #     }
/// # }
///
/// let env = SimEnv::default();
/// let task = pin!(async {
///     // Periodic loop without drift: each deadline derives from the previous one,
///     // not from when the task happened to resume.
///     let mut deadline = async_scheduler::now().await;
///     for _ in 0..3 {
///         deadline += Duration::new(10);
///         async_scheduler::sleep_until(deadline).await;
///     }
///     assert_eq!(async_scheduler::now().await, Instant::new(30));
/// });
/// LocalExecutor::new(&env).run([task]);
/// ```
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
/// # Examples
///
/// ```
/// use core::pin::pin;
/// use async_scheduler::executor::LocalExecutor;
/// use async_scheduler::time::Duration;
/// # #[derive(Debug, Default)]
/// # struct SimEnv(core::sync::atomic::AtomicI64);
/// # impl async_scheduler::executor::Environment for SimEnv {
/// #     fn wait_for_event_with_deadline(
/// #         &self,
/// #         event: &core::sync::atomic::AtomicBool,
/// #         tick: Option<async_scheduler::time::Instant>,
/// #     ) {
/// #         use core::sync::atomic::Ordering;
/// #         if !event.load(Ordering::Acquire) && let Some(deadline) = tick {
/// #             self.0.fetch_max(deadline.ticks(), Ordering::Relaxed);
/// #         }
/// #     }
/// #     fn ticks(&self) -> async_scheduler::time::Instant {
/// #         async_scheduler::time::Instant::new(self.0.load(core::sync::atomic::Ordering::Relaxed))
/// #     }
/// # }
///
/// let env = SimEnv::default();
/// let task = pin!(async {
///     let start = async_scheduler::now().await;
///     async_scheduler::sleep(Duration::new(25)).await;
///     assert_eq!(async_scheduler::now().await - start, Duration::new(25));
/// });
/// LocalExecutor::new(&env).run([task]);
/// ```
///
/// # Panics
///
/// Panics when polled outside [`executor::LocalExecutor`] or through a combinator that wraps
/// `cx.waker()`.
pub const fn now() -> Now {
    Now::new()
}

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;

#[cfg(test)]
mod test_utils;

#[cfg(test)]
mod auto_trait_tests {
    use core::cell::Cell;
    use std::rc::Rc;

    use crate::executor::LocalExecutor;
    use crate::test_utils::TestEnvironment;
    use crate::time::{Duration, Instant};
    use crate::{Now, Sleep, Yield};

    fn assert_send<T: Send>() {}
    fn assert_sync<T: Sync>() {}
    fn assert_unpin<T: Unpin>() {}
    fn assert_send_sync_unpin<T: Send + Sync + Unpin>() {}

    #[test]
    fn public_types_implement_expected_auto_traits() {
        assert_send_sync_unpin::<Instant>();
        assert_send_sync_unpin::<Duration>();
        assert_send_sync_unpin::<Sleep>();
        assert_send_sync_unpin::<Yield>();
        assert_send_sync_unpin::<Now>();
        assert_send_sync_unpin::<crate::mailbox::Error>();
        assert_send_sync_unpin::<crate::sync::mailbox::Error>();
        assert_send_sync_unpin::<LocalExecutor<'_, 2>>();
        assert_send_sync_unpin::<LocalExecutor<'_, 2, TestEnvironment>>();

        // `Cell<u32>` is `Send + !Sync`, verifying `sync::mailbox` only requires `T: Send`.
        assert_send_sync_unpin::<crate::sync::mailbox::Mailbox<Cell<u32>>>();
        assert_send_sync_unpin::<crate::sync::mailbox::Read<'_, Cell<u32>>>();
        assert_unpin::<crate::sync::mailbox::Mailbox<Rc<u32>>>();
        assert_unpin::<crate::sync::mailbox::Read<'_, Rc<u32>>>();

        // Thread-local `mailbox::Mailbox<T>` is `Send` when `T: Send`, and always `Unpin`.
        assert_send::<crate::mailbox::Mailbox<Cell<u32>>>();
        assert_unpin::<crate::mailbox::Mailbox<Rc<u32>>>();
        assert_unpin::<crate::mailbox::Read<'_, Rc<u32>>>();

        // Sanity-check `assert_sync` helper stays exercised.
        assert_sync::<crate::sync::mailbox::Mailbox<u32>>();
    }
}
