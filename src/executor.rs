use core::cell::Cell;
use core::mem::ManuallyDrop;
use core::sync::atomic::Ordering;
use core::task::{Context, Poll, Waker};

use critical_section::Mutex;
use futures::FutureExt;
use futures::task::LocalFutureObj;
use portable_atomic::AtomicBool;

use crate::time::Instant;
use crate::waker::WakerInfo;

/// Hardware or OS abstraction providing timekeeping and low-power waiting for a [`LocalExecutor`].
///
/// Typically instantiated once per executor (e.g., one per core or OS/RTOS thread).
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
    fn wait_for_event_with_deadline(&self, event: &AtomicBool, tick: Option<Instant>);

    /// Wakes the execution context currently blocked in
    /// [`Environment::wait_for_event_with_deadline`].
    ///
    /// Called after the executor's wakeup `event` flag has been set to `true`. Implementations
    /// must be safe to call from any thread, core, or interrupt handler, including inside a
    /// [`critical_section`].
    ///
    /// The default implementation is a no-op, which suffices on single-core bare-metal MCUs where
    /// wakeups only originate from same-core hardware interrupts (whose exit wakes `WFI`
    /// automatically). Multi-core (`SEV` / inter-core interrupt), RTOS, and OS-thread
    /// environments must override this method.
    fn notify(&self) {}

    /// Gets current monotonic tick count.
    fn ticks(&self) -> Instant;
}

pub(crate) trait Executor: core::fmt::Debug {
    /// Returns current time
    fn current_time(&self) -> Instant;
    /// Run task at specified time
    fn wakeup_task_at(&self, task_index: usize, time: Instant) -> Poll<()>;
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

#[derive(Debug)]
pub struct LocalExecutor<'a, const N: usize> {
    env: &'a dyn Environment,
    runnable: [AtomicBool; N],
    deadlines: [Mutex<Cell<Option<Instant>>>; N],
    wakeup_event: AtomicBool,
    waker_count: Mutex<Cell<WakerCount>>,
}

impl<'a, const N: usize> LocalExecutor<'a, N> {
    pub fn new(env: &'a dyn Environment) -> Self {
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

    // Run all futures to completion.
    pub fn run(self, mut futures: [LocalFutureObj<'_, ()>; N]) {
        let exec_ptr: *const (dyn Executor + '_) = &self;
        let wakers: [WakerInfo<'_>; N] =
            core::array::from_fn(|index| WakerInfo::new(index, exec_ptr));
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
        futures: &mut [LocalFutureObj<'_, ()>; N],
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
                    future,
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
        future: &mut LocalFutureObj<'_, ()>,
        is_finished: &mut bool,
    ) -> RunResult {
        if *is_finished {
            return RunResult::NoMoreTasks;
        }

        let now = self.env.ticks();
        let was_runnable = self.runnable[task_index].load(Ordering::SeqCst);
        let deadline_reached = critical_section::with(|cs| {
            self.deadlines[task_index]
                .borrow(cs)
                .get()
                .is_some_and(|expected_tick| expected_tick <= now)
        });

        if was_runnable || deadline_reached {
            let waker = ManuallyDrop::new(unsafe { Waker::from_raw(waker_info.to_raw_waker()) });
            let mut context = Context::from_waker(&waker);

            // Clear runnable state and previous deadline so sleep and yield futures can set new ones.
            self.runnable[task_index].store(false, Ordering::SeqCst);
            critical_section::with(|cs| {
                self.deadlines[task_index].borrow(cs).set(None);
            });

            if future.poll_unpin(&mut context).is_ready() {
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
}

impl<const N: usize> Executor for LocalExecutor<'_, N> {
    fn current_time(&self) -> Instant {
        self.env.ticks()
    }

    fn wakeup_task_at(&self, task_index: usize, time: Instant) -> Poll<()> {
        debug_assert!(task_index < N);

        if self.env.ticks() >= time {
            Poll::Ready(())
        } else {
            critical_section::with(|cs| {
                let deadline = self.deadlines[task_index].borrow(cs);
                match deadline.get() {
                    Some(existing) if existing <= time => {}
                    _ => deadline.set(Some(time)),
                }
            });

            Poll::Pending
        }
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
    use futures::task::LocalFutureObj;

    async fn add(a: i32, b: i32) -> i32 {
        a + b
    }

    async fn side_effect_add(a: i32, b: i32, ret: &mut i32) {
        *ret = add(a, b).await;
    }

    #[test]
    fn test_spawn() {
        let mut v = 0;
        {
            let env = TestEnvironment::new();
            let mut f = pin!(side_effect_add(1, 2, &mut v));
            let fo = LocalFutureObj::new(&mut f);

            LocalExecutor::new(&env).run([fo]);
        }
        // Check that task was actually run
        assert_eq!(v, 3);
    }

    #[test]
    fn waking_finished_task_is_harmless() {
        let env = TestEnvironment::new();
        let saved_waker: Cell<Option<Waker>> = Cell::new(None);
        let mut second_task_done = false;

        {
            let mut f1 = pin!(core::future::poll_fn(|cx| {
                saved_waker.set(Some(cx.waker().clone()));
                Poll::Ready(())
            }));
            let mut f2 = pin!(async {
                crate::yield_once().await;
                if let Some(waker) = saved_waker.take() {
                    waker.wake_by_ref();
                    waker.wake();
                }
                second_task_done = true;
            });

            LocalExecutor::new(&env)
                .run([LocalFutureObj::new(&mut f1), LocalFutureObj::new(&mut f2)]);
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
            let mut f = pin!(core::future::poll_fn(|cx| {
                tx.send(cx.waker().clone()).expect("failed to send waker");
                Poll::Ready(())
            }));

            LocalExecutor::new(&env).run([LocalFutureObj::new(&mut f)]);
            assert!(woke.load(Ordering::SeqCst));
        });
    }

    #[derive(Debug)]
    struct ThreadParkEnv {
        thread: std::thread::Thread,
    }

    impl ThreadParkEnv {
        fn for_current_thread() -> Self {
            Self {
                thread: std::thread::current(),
            }
        }
    }

    impl Environment for ThreadParkEnv {
        fn wait_for_event_with_deadline(&self, event: &AtomicBool, tick: Option<Instant>) {
            let start = std::time::Instant::now();
            while !event.load(Ordering::SeqCst) {
                if tick.is_some_and(|deadline| self.ticks() >= deadline) {
                    return;
                }
                std::thread::park_timeout(std::time::Duration::from_secs(2));
                assert!(
                    start.elapsed() < std::time::Duration::from_secs(2),
                    "timed out waiting for cross-executor notify()"
                );
            }
        }

        fn notify(&self) {
            self.thread.unpark();
        }

        fn ticks(&self) -> Instant {
            Instant::new(0)
        }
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
                let env_a = ThreadParkEnv::for_current_thread();
                let mut f_a = pin!(async {
                    for i in 0..50_u32 {
                        mbox_ab_ref.post(i);
                        let reply = mbox_ba_ref.read().await.expect("executor A read failed");
                        assert_eq!(reply, i + 1);
                    }
                });

                LocalExecutor::new(&env_a).run([LocalFutureObj::new(&mut f_a)]);
            });

            s.spawn(move || {
                let env_b = ThreadParkEnv::for_current_thread();
                let mut f_b = pin!(async {
                    for i in 0..50_u32 {
                        let msg = mbox_ab_ref.read().await.expect("executor B read failed");
                        assert_eq!(msg, i);
                        mbox_ba_ref.post(msg + 1);
                    }
                });

                LocalExecutor::new(&env_b).run([LocalFutureObj::new(&mut f_b)]);
            });
        });
    }
}
