//! Single-threaded cooperative task executor and hardware environment trait.

use core::cell::Cell;
use core::future::Future;
use core::mem::ManuallyDrop;
use core::pin::Pin;
use core::sync::atomic::{AtomicBool, Ordering};
use core::task::{Context, Poll, Waker};

use critical_section::Mutex;

use crate::time::{Duration, Instant};
use crate::waker::WakerInfo;

/// Hardware or OS abstraction providing timekeeping and low-power waiting for a [`LocalExecutor`].
///
/// Typically instantiated once per executor (e.g., one per core or OS/RTOS thread).
///
/// See [`Environment::wait_for_event_with_deadline`] for a bare-metal Cortex-M sketch.
///
/// # Examples
///
/// A host-side simulation environment that jumps the clock forward instead of sleeping (useful
/// for tests):
///
/// ```
/// use core::pin::pin;
/// use core::sync::atomic::{AtomicBool, AtomicI64, Ordering};
/// use async_scheduler::executor::{Environment, LocalExecutor};
/// use async_scheduler::time::{Duration, Instant};
///
/// /// Simulated clock: instead of sleeping, jumps straight to the requested deadline.
/// #[derive(Debug, Default)]
/// struct SimEnv(AtomicI64);
///
/// impl Environment for SimEnv {
///     fn wait_for_event_with_deadline(&self, event: &AtomicBool, tick: Option<Instant>) {
///         if !event.load(Ordering::Acquire) && let Some(deadline) = tick {
///             self.0.fetch_max(deadline.ticks(), Ordering::Relaxed);
///         }
///     }
///
///     fn ticks(&self) -> Instant {
///         Instant::new(self.0.load(Ordering::Relaxed))
///     }
/// }
///
/// let env = SimEnv::default();
/// let task = pin!(async_scheduler::sleep(Duration::new(50)));
/// LocalExecutor::new(&env).run([task]);
/// assert_eq!(env.ticks(), Instant::new(50));
/// ```
pub trait Environment: Sync + core::fmt::Debug {
    /// Blocks until `event` is `true` or `tick` is reached.
    ///
    /// # Contract
    ///
    /// This wait is **level-triggered**: implementations must atomically check `event` (using at
    /// least [`Ordering::Acquire`]) and current time before sleeping, returning **immediately** if
    /// `event` is already `true` or if `tick` is `Some(deadline)` with `self.ticks() >= deadline`.
    ///
    /// Spurious early returns are permitted at the cost of an extra poll pass.
    ///
    /// # Cortex-M Example (`WFI`)
    ///
    /// On single-core ARM Cortex-M, mask interrupts via [`critical_section::with`] before checking
    /// `event` so an ISR wakeup arriving right before `WFI` cannot be missed (a pending interrupt
    /// wakes `WFI` even while `PRIMASK` is set, and runs immediately once the critical section
    /// exits):
    ///
    /// ```rust,ignore
    /// fn wait_for_event_with_deadline(&self, event: &AtomicBool, tick: Option<Instant>) {
    ///     critical_section::with(|cs| {
    ///         if !event.load(Ordering::Acquire) {
    ///             if self.program_alarm(cs, tick).is_pending() {
    ///                 cortex_m::asm::wfi();
    ///             }
    ///         }
    ///     });
    /// }
    /// ```
    fn wait_for_event_with_deadline(&self, event: &AtomicBool, tick: Option<Instant>);

    /// Wakes the execution context currently blocked in
    /// [`Environment::wait_for_event_with_deadline`].
    ///
    /// Called after the executor's wakeup `event` flag has been set to `true`. Implementations
    /// must be safe to call from any thread, core, or interrupt handler, including inside a
    /// [`critical_section`].
    ///
    /// # Performance
    ///
    /// `notify` is invoked on **every** task wakeup — including same-executor wakeups such as
    /// [`crate::yield_once`] and [`crate::mailbox::Mailbox::post`] while the executor is already
    /// awake — so implementations should be cheap, lock-free, and non-blocking (e.g., an empty
    /// no-op, a single `SEV` instruction, a hardware doorbell write, or an atomic thread unpark).
    ///
    /// The default implementation is a no-op, which suffices on single-core bare-metal MCUs where
    /// wakeups only originate from same-core hardware interrupts (whose exit wakes `WFI`
    /// automatically). Multi-core (`SEV` / inter-core interrupt), RTOS, and OS-thread
    /// environments must override this method.
    fn notify(&self) {}

    /// Gets current monotonic tick count.
    ///
    /// Returned values **must be monotonically non-decreasing**. When backed by a 16-bit or 32-bit
    /// hardware counter that wraps, extend it to 64 bits by tracking rollover cycles (for example,
    /// in a `critical_section::Mutex<Cell<u32>>` incremented by the timer's overflow interrupt and
    /// read consistently alongside the counter register).
    ///
    /// Queried by [`crate::now`], when arming or checking [`crate::sleep`] /
    /// [`crate::sleep_until`], and once per sleeping task on each poll pass; the scheduler itself
    /// does not call `ticks` for tasks that are not awaiting a timer.
    fn ticks(&self) -> Instant;
}

pub(crate) trait Executor: Sync + core::fmt::Debug {
    /// Returns current time
    fn current_time(&self) -> Instant;
    /// Run task at specified time
    fn wakeup_task_at(&self, task_index: usize, time: Instant) -> Poll<()>;
    /// Run task after specified duration, returning the computed deadline
    fn wakeup_task_after(&self, task_index: usize, duration: Duration) -> (Instant, Poll<()>);
    /// Mark task as ready to run
    fn set_task_runnable(&self, task_index: usize);
    /// Increments active cloned waker count
    fn on_waker_clone(&self);
    /// Decrements active cloned waker count
    fn on_waker_drop(&self);
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum RunResult {
    /// Run next iteration immediately
    RunAgain,
    /// Wait for wakeup event or specified time
    WaitForTick(Instant),
    /// No active timeouts, wait for wakeup event
    WaitForEvent,
    /// No pending tasks left
    NoMoreTasks,
}

#[derive(Debug, Clone, Copy)]
struct WakerCount {
    active: usize,
    shutting_down: bool,
}

// Guards against stack unwinding (`panic = "unwind"` on hosted targets) popping `wakers` and
// `LocalExecutor` while cloned `Waker`s still point to them. If `run()` unwinds with `active > 0`,
// the failed assertion triggers a double-panic process abort (`no_std`-compatible).
//
// Zero-cost on embedded `panic = "abort"` targets: the compiler emits no unwind landing pads, and
// on the normal return path `armed` is cleared to `false` before drop.
struct UnwindGuard<'a> {
    waker_count: &'a Mutex<Cell<WakerCount>>,
    armed: bool,
}

impl Drop for UnwindGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let active = critical_section::with(|cs| self.waker_count.borrow(cs).get().active);
            assert_eq!(
                active, 0,
                "LocalExecutor::run unwound while {active} cloned Waker(s) were still active"
            );
        }
    }
}

/// Fixed-capacity, zero-allocation executor that drives `N` local futures to completion.
///
/// # Examples
///
/// ```
/// use core::pin::pin;
/// use core::sync::atomic::{AtomicBool, Ordering};
/// use async_scheduler::executor::{Environment, LocalExecutor};
/// use async_scheduler::time::Instant;
///
/// #[derive(Debug)]
/// struct DummyEnv;
///
/// impl Environment for DummyEnv {
///     fn wait_for_event_with_deadline(&self, event: &AtomicBool, _tick: Option<Instant>) {
///         let _ = event.load(Ordering::Acquire);
///     }
///
///     fn ticks(&self) -> Instant {
///         Instant::new(0)
///     }
/// }
///
/// let env = DummyEnv;
/// let mut out = 0;
/// {
///     let task = pin!(async {
///         async_scheduler::yield_once().await;
///         out = 42;
///     });
///     LocalExecutor::new(&env).run([task]);
/// }
/// assert_eq!(out, 42);
/// ```
#[derive(Debug)]
pub struct LocalExecutor<'a, const N: usize, E: Environment + ?Sized + 'a = dyn Environment + 'a> {
    env: &'a E,
    runnable: [AtomicBool; N],
    deadlines: [Mutex<Cell<Option<Instant>>>; N],
    wakeup_event: AtomicBool,
    waker_count: Mutex<Cell<WakerCount>>,
}

impl<'a, const N: usize, E: Environment + ?Sized> LocalExecutor<'a, N, E> {
    /// Creates a new executor backed by `env`.
    pub const fn new(env: &'a E) -> Self {
        Self {
            env,
            runnable: [const { AtomicBool::new(true) }; N],
            deadlines: [const { Mutex::new(Cell::new(None)) }; N],
            wakeup_event: AtomicBool::new(false),
            waker_count: Mutex::new(Cell::new(WakerCount {
                active: 0,
                shutting_down: false,
            })),
        }
    }

    /// Runs all `futures` to completion, sleeping via [`Environment::wait_for_event_with_deadline`]
    /// whenever no task is immediately runnable.
    ///
    /// # Blocking
    ///
    /// After all `futures` finish, `run` waits until any cloned [`Waker`]s (for example, an
    /// in-flight waker being woken by another thread in [`crate::sync::mailbox::Mailbox::post`])
    /// have been woken or dropped before returning. If user code retains an undropped `Waker`
    /// clone indefinitely past task completion (such as inside a completed future's own state, a
    /// `static`/`Cell`, or [`core::mem::forget`]), `run` will block forever rather than returning
    /// with dangling stack pointers.
    ///
    /// # `Waker` Critical Sections
    ///
    /// To support targets without atomic compare-and-swap (such as ARMv6-M / Cortex-M0+), cloning
    /// or dropping an executor [`Waker`] (including consuming one via [`Waker::wake`]) briefly
    /// enters [`critical_section::with`] to update the active-waker count. Polling tasks that do
    /// not clone `cx.waker()` (such as [`crate::yield_once`], [`crate::sleep`],
    /// [`crate::sleep_until`], [`crate::now`], or an immediately ready mailbox read) does not
    /// enter this critical section.
    ///
    /// # Unwinding (`panic = "unwind"`)
    ///
    /// On hosted targets compiled with `panic = "unwind"`, if a task or [`Environment`] method
    /// panics while no cloned `Waker`s are active, `run` unwinds normally. If any cloned `Waker`s
    /// are still active during stack unwinding (for example, held by a sibling task's future or
    /// another thread), `run` asserts and aborts the process (via panic-during-unwind) so no
    /// surviving `Waker` can dereference popped stack memory. Bare-metal `panic = "abort"` targets
    /// are unaffected and incur zero overhead.
    pub fn run(self, mut futures: [Pin<&mut dyn Future<Output = ()>>; N]) {
        let exec_ptr: *const (dyn Executor + '_) = &self;
        let wakers: [WakerInfo<'_>; N] =
            core::array::from_fn(|index| WakerInfo::new(index, exec_ptr));
        // Declared after `wakers` so it drops first on stack unwinding.
        let mut unwind_guard = UnwindGuard {
            waker_count: &self.waker_count,
            armed: true,
        };
        let mut finished = [false; N];

        loop {
            match self.run_once(&wakers, &mut futures, &mut finished) {
                RunResult::RunAgain => {}
                RunResult::WaitForTick(tick) => self
                    .env
                    .wait_for_event_with_deadline(&self.wakeup_event, Some(tick)),
                RunResult::WaitForEvent => self
                    .env
                    .wait_for_event_with_deadline(&self.wakeup_event, None),
                RunResult::NoMoreTasks => break,
            }
        }

        // Wait for any in-flight cloned wakers on other threads/contexts to finish
        // before `wakers` and `self` are dropped from the stack.
        self.wait_for_outstanding_wakers();
        unwind_guard.armed = false;
    }

    fn wait_for_outstanding_wakers(&self) {
        let immediate_done = critical_section::with(|cs| {
            let mut count = self.waker_count.borrow(cs).get();
            count.shutting_down = true;
            self.waker_count.borrow(cs).set(count);
            if count.active == 0 {
                true
            } else {
                self.wakeup_event.store(false, Ordering::SeqCst);
                false
            }
        });

        if immediate_done {
            return;
        }

        loop {
            self.env
                .wait_for_event_with_deadline(&self.wakeup_event, None);

            let done = critical_section::with(|cs| {
                if self.waker_count.borrow(cs).get().active == 0 {
                    true
                } else {
                    self.wakeup_event.store(false, Ordering::SeqCst);
                    false
                }
            });

            if done {
                break;
            }
        }
    }

    // Polls all tasks once
    fn run_once(
        &self,
        wakers: &[WakerInfo<'_>; N],
        futures: &mut [Pin<&mut dyn Future<Output = ()>>; N],
        finished: &mut [bool; N],
    ) -> RunResult {
        // Clear wakeup flag, it already activated this loop.
        self.wakeup_event.store(false, Ordering::SeqCst);

        futures
            .iter_mut()
            .enumerate()
            .map(|(task_index, future)| {
                self.run_task(
                    task_index,
                    &wakers[task_index],
                    future.as_mut(),
                    &mut finished[task_index],
                )
            })
            .min()
            .unwrap_or(RunResult::NoMoreTasks)
    }

    fn run_task(
        &self,
        task_index: usize,
        waker_info: &WakerInfo<'_>,
        future: Pin<&mut dyn Future<Output = ()>>,
        is_finished: &mut bool,
    ) -> RunResult {
        if *is_finished {
            return RunResult::NoMoreTasks;
        }

        let was_runnable = self.runnable[task_index].load(Ordering::SeqCst);
        let should_poll = if was_runnable {
            true
        } else if let Some(expected_tick) =
            critical_section::with(|cs| self.deadlines[task_index].borrow(cs).get())
        {
            expected_tick <= self.env.ticks()
        } else {
            false
        };

        if should_poll {
            // SAFETY: `to_raw_waker` pairs `waker_info` with the matching `WAKER_VTABLE`, and
            // `waker_info` (borrowed from `run`'s stack frame) outlives this `poll` call. The
            // waker is uncounted, so `ManuallyDrop` must skip its drop to keep the active-waker
            // count balanced; clones made from it during `poll` are counted normally.
            let waker = ManuallyDrop::new(unsafe { Waker::from_raw(waker_info.to_raw_waker()) });
            let mut context = Context::from_waker(&waker);

            // Clear runnable state and previous deadline so sleep and yield futures can set new ones.
            self.runnable[task_index].store(false, Ordering::SeqCst);
            critical_section::with(|cs| {
                self.deadlines[task_index].borrow(cs).set(None);
            });

            if future.poll(&mut context).is_ready() {
                *is_finished = true;
                return RunResult::NoMoreTasks;
            }
        }

        if self.runnable[task_index].load(Ordering::SeqCst) {
            RunResult::RunAgain
        } else if let Some(tick) =
            critical_section::with(|cs| self.deadlines[task_index].borrow(cs).get())
        {
            RunResult::WaitForTick(tick)
        } else {
            RunResult::WaitForEvent
        }
    }

    fn register_deadline(&self, task_index: usize, time: Instant) {
        critical_section::with(|cs| {
            let deadline = self.deadlines[task_index].borrow(cs);
            match deadline.get() {
                Some(existing) if existing <= time => {}
                _ => deadline.set(Some(time)),
            }
        });
    }
}

impl<const N: usize, E: Environment + ?Sized> Executor for LocalExecutor<'_, N, E> {
    fn current_time(&self) -> Instant {
        self.env.ticks()
    }

    fn wakeup_task_at(&self, task_index: usize, time: Instant) -> Poll<()> {
        debug_assert!(task_index < N);

        if self.env.ticks() >= time {
            Poll::Ready(())
        } else {
            self.register_deadline(task_index, time);
            Poll::Pending
        }
    }

    fn wakeup_task_after(&self, task_index: usize, duration: Duration) -> (Instant, Poll<()>) {
        debug_assert!(task_index < N);

        if duration <= Duration::ZERO {
            return (Instant::MIN, Poll::Ready(()));
        }

        let time = self.env.ticks().saturating_add(duration);
        self.register_deadline(task_index, time);
        (time, Poll::Pending)
    }

    fn set_task_runnable(&self, task_index: usize) {
        debug_assert!(task_index < N);
        self.runnable[task_index].store(true, Ordering::SeqCst);
        self.wakeup_event.store(true, Ordering::SeqCst);
        self.env.notify();
    }

    fn on_waker_clone(&self) {
        critical_section::with(|cs| {
            let mut count = self.waker_count.borrow(cs).get();
            count.active = count
                .active
                .checked_add(1)
                .expect("waker reference count overflow");
            self.waker_count.borrow(cs).set(count);
        });
    }

    fn on_waker_drop(&self) {
        critical_section::with(|cs| {
            let mut count = self.waker_count.borrow(cs).get();
            count.active = count
                .active
                .checked_sub(1)
                .expect("waker reference count underflow");
            self.waker_count.borrow(cs).set(count);
            if count.active == 0 && count.shutting_down {
                self.wakeup_event.store(true, Ordering::SeqCst);
                self.env.notify();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use core::pin::pin;

    use crate::test_utils::TestEnvironment;

    use super::*;

    #[test]
    fn runs_with_non_static_dyn_environment() {
        // Non-`'static` environment: borrows a `TestEnvironment` from the enclosing scope.
        #[derive(Debug)]
        struct BorrowedEnv<'t>(&'t TestEnvironment);

        impl Environment for BorrowedEnv<'_> {
            fn wait_for_event_with_deadline(&self, event: &AtomicBool, tick: Option<Instant>) {
                self.0.wait_for_event_with_deadline(event, tick);
            }

            fn notify(&self) {
                self.0.notify();
            }

            fn ticks(&self) -> Instant {
                self.0.ticks()
            }
        }

        // Must compile: the default `E` is `dyn Environment + 'a`, not `dyn Environment + 'static`.
        fn dyn_executor<'a>(env: &'a dyn Environment) -> LocalExecutor<'a, 1> {
            LocalExecutor::new(env)
        }

        let inner = TestEnvironment::new();
        let env = BorrowedEnv(&inner);
        let mut done = false;
        {
            let f = pin!(async { done = true });
            dyn_executor(&env).run([f]);
        }

        assert!(done);
    }

    #[test]
    fn waking_finished_task_is_harmless() {
        let env = TestEnvironment::new();
        let saved_waker: Cell<Option<Waker>> = Cell::new(None);
        let mut second_task_done = false;

        {
            let f1 = pin!(core::future::poll_fn(|cx| {
                saved_waker.set(Some(cx.waker().clone()));
                Poll::Ready(())
            }));
            let f2 = pin!(async {
                crate::yield_once().await;
                if let Some(waker) = saved_waker.take() {
                    waker.wake_by_ref();
                    waker.wake();
                }
                second_task_done = true;
            });

            LocalExecutor::new(&env).run([f1, f2]);
        }

        assert!(second_task_done);
    }

    #[test]
    fn in_flight_waker_from_other_thread_waits_before_drop() {
        let (tx, rx) = std::sync::mpsc::channel::<Waker>();
        let woke = AtomicBool::new(false);

        std::thread::scope(|s| {
            let woke_ref = &woke;
            s.spawn(move || {
                let waker = rx.recv().expect("failed to receive waker");
                std::thread::sleep(std::time::Duration::from_millis(10));
                woke_ref.store(true, Ordering::SeqCst);
                waker.wake();
            });

            let env = TestEnvironment::new();
            let f = pin!(core::future::poll_fn(|cx| {
                tx.send(cx.waker().clone()).expect("failed to send waker");
                Poll::Ready(())
            }));

            LocalExecutor::new(&env).run([f]);
            assert!(woke.load(Ordering::SeqCst));
        });
    }

    #[test]
    fn in_flight_waker_dropped_without_wake_waits_before_drop() {
        let (tx, rx) = std::sync::mpsc::channel::<Waker>();
        let dropped = AtomicBool::new(false);

        std::thread::scope(|s| {
            let dropped_ref = &dropped;
            s.spawn(move || {
                let waker = rx.recv().expect("failed to receive waker");
                std::thread::sleep(std::time::Duration::from_millis(10));
                dropped_ref.store(true, Ordering::SeqCst);
                drop(waker);
            });

            let env = TestEnvironment::new();
            let f = pin!(core::future::poll_fn(|cx| {
                tx.send(cx.waker().clone()).expect("failed to send waker");
                Poll::Ready(())
            }));

            LocalExecutor::new(&env).run([f]);
            assert!(dropped.load(Ordering::SeqCst));
        });
    }

    #[test]
    fn multi_executor_mailbox_ping_pong() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<LocalExecutor<'_, 2>>();

        let mbox_ab = crate::sync::mailbox::Mailbox::<u32>::new();
        let mbox_ba = crate::sync::mailbox::Mailbox::<u32>::new();

        std::thread::scope(|s| {
            let mbox_ab_ref = &mbox_ab;
            let mbox_ba_ref = &mbox_ba;

            s.spawn(move || {
                let env_a = TestEnvironment::new();
                let f_a = pin!(async {
                    for i in 0..50_u32 {
                        mbox_ab_ref.post(i);
                        let reply = mbox_ba_ref.read().await.expect("executor A read failed");
                        assert_eq!(reply, i + 1);
                    }
                });

                LocalExecutor::new(&env_a).run([f_a]);
            });

            s.spawn(move || {
                let env_b = TestEnvironment::new();
                let f_b = pin!(async {
                    for i in 0..50_u32 {
                        let msg = mbox_ab_ref.read().await.expect("executor B read failed");
                        assert_eq!(msg, i);
                        mbox_ba_ref.post(msg + 1);
                    }
                });

                LocalExecutor::new(&env_b).run([f_b]);
            });
        });
    }

    #[test]
    fn non_timer_tasks_never_query_ticks() {
        let env = TestEnvironment::new();
        let mbox = crate::mailbox::Mailbox::<u32>::new();

        {
            let f1 = pin!(async {
                crate::yield_once().await;
                mbox.post(7);
            });
            let f2 = pin!(async {
                let v = mbox.read().await.expect("read failed");
                assert_eq!(v, 7);
            });

            LocalExecutor::new(&env).run([f1, f2]);
        }

        assert_eq!(env.ticks_calls(), 0);
    }

    #[test]
    fn sleeping_tasks_query_ticks_per_task() {
        let env = TestEnvironment::new();

        // 3 concurrent sleepers waking at tick 10:
        // - Pass 1 (initial): each `sleep(10)` reads `ticks()` once (3 calls).
        // - Pass 2 (after `WaitForTick(10)`): each sleeping task checks `expected_tick <= ticks()`
        //   (3 calls) plus 1 `wakeup_task_at` check per waking sleeper (3 calls) = 9 total.
        {
            let s1 = pin!(crate::sleep(Duration::new(10)));
            let s2 = pin!(crate::sleep(Duration::new(10)));
            let s3 = pin!(crate::sleep(Duration::new(10)));
            LocalExecutor::new(&env).run([s1, s2, s3]);
        }

        assert_eq!(env.ticks_calls(), 9);
    }

    #[test]
    fn unwind_without_cloned_wakers_propagates_cleanly() {
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let env = TestEnvironment::new();
            let f = pin!(async {
                crate::yield_once().await;
                panic!("boom");
            });
            LocalExecutor::new(&env).run([f]);
        }));

        assert!(res.is_err());
    }

    #[test]
    #[should_panic(
        expected = "LocalExecutor::run unwound while 1 cloned Waker(s) were still active"
    )]
    fn unwind_guard_panics_when_armed_with_active_wakers() {
        let count = Mutex::new(Cell::new(WakerCount {
            active: 1,
            shutting_down: false,
        }));
        let _guard = UnwindGuard {
            waker_count: &count,
            armed: true,
        };
    }
}
