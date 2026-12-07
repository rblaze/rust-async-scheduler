#![deny(unsafe_code)]

use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};

use crate::time::{Duration, Instant};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum SleepState {
    Duration(Duration),
    Deadline(Instant),
}

/// Future returned by [`crate::sleep`] and [`crate::sleep_until`].
///
/// See those functions for examples.
///
/// Must be polled directly on a [`crate::executor::LocalExecutor`] without wrapping `cx.waker()`.
/// Because deadlines are stored per-task on the executor and cleared before each poll, any custom
/// parent `Future` must re-poll a pending `Sleep` whenever the parent task is polled.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use = "futures do nothing unless polled"]
pub struct Sleep {
    state: SleepState,
}

impl Sleep {
    pub(crate) const fn after(duration: Duration) -> Self {
        Self {
            state: SleepState::Duration(duration),
        }
    }

    pub(crate) const fn until(deadline: Instant) -> Self {
        Self {
            state: SleepState::Deadline(deadline),
        }
    }
}

impl Future for Sleep {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = Pin::into_inner(self);
        let info = crate::waker::from_waker(cx.waker());
        let executor = info.executor();

        match this.state {
            SleepState::Duration(duration) => {
                let (deadline, poll) = executor.wakeup_task_after(info.task_index(), duration);
                this.state = SleepState::Deadline(deadline);
                poll
            }
            SleepState::Deadline(deadline) => executor.wakeup_task_at(info.task_index(), deadline),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::pin::pin;

    use crate::executor::{Environment, LocalExecutor};
    use crate::test_utils::TestEnvironment;
    use crate::time::{Duration, Instant};

    #[test]
    fn sleep_and_wake() {
        let env = TestEnvironment::new();
        let f = pin!(async {
            let mut start_tick = Instant::new(0);

            for _ in 0..10 {
                crate::sleep(Duration::new(10)).await;

                let now = env.ticks();
                assert_eq!(now - start_tick, Duration::new(10));
                start_tick = now;
            }
        });

        LocalExecutor::new(&env).run([f]);
    }

    #[test]
    fn sleep_saturates_extreme_durations() {
        crate::test_utils::block_on(async {
            // Advance past tick 0 so `now + Duration::MAX` would overflow without saturation.
            crate::sleep(Duration::new(5)).await;
            crate::sleep(Duration::MIN).await;

            let mut max_sleep = pin!(crate::sleep(Duration::MAX));
            assert_eq!(
                futures::poll!(max_sleep.as_mut()),
                core::task::Poll::Pending
            );
            // `wakeup_task_after` reports `Pending` for any positive duration, so only a re-poll
            // (checking the stored deadline against `now`) distinguishes a saturated deadline
            // from one that wrapped into the past.
            assert_eq!(
                futures::poll!(max_sleep.as_mut()),
                core::task::Poll::Pending
            );
        });
    }

    #[test]
    fn sleep_until_deadline() {
        let env = TestEnvironment::new();
        let f = pin!(async {
            let mut deadline = crate::now().await;
            assert_eq!(crate::now().await, deadline);

            for _ in 0..10 {
                deadline += Duration::new(10);
                crate::sleep_until(deadline).await;
                assert_eq!(env.ticks(), deadline);
            }

            // A deadline in the past resolves immediately on first poll.
            let mut past = pin!(crate::sleep_until(Instant::new(0)));
            assert_eq!(futures::poll!(past.as_mut()), core::task::Poll::Ready(()));
        });

        LocalExecutor::new(&env).run([f]);
    }

    #[test]
    fn multi_task_deadlines_wake_in_order() {
        let env = TestEnvironment::new();
        let mut wake_ticks = [Instant::MIN; 2];
        let [t0, t1] = &mut wake_ticks;

        {
            let f0 = pin!(async {
                crate::sleep(Duration::new(15)).await;
                *t0 = crate::now().await;
            });
            let f1 = pin!(async {
                crate::sleep(Duration::new(5)).await;
                *t1 = crate::now().await;
            });

            LocalExecutor::new(&env).run([f0, f1]);
        }

        assert_eq!(wake_ticks, [Instant::new(15), Instant::new(5)]);
    }

    #[test]
    fn joined_sleeps_in_one_task_wake_at_each_deadline() {
        let env = TestEnvironment::new();
        let mut long_woke = Instant::MIN;
        let mut short_woke = Instant::MIN;

        {
            let f = pin!(async {
                futures::join!(
                    async {
                        crate::sleep(Duration::new(10)).await;
                        long_woke = crate::now().await;
                    },
                    async {
                        crate::sleep(Duration::new(5)).await;
                        short_woke = crate::now().await;
                    },
                );
            });

            LocalExecutor::new(&env).run([f]);
        }

        assert_eq!(short_woke, Instant::new(5));
        assert_eq!(long_woke, Instant::new(10));
    }
}
