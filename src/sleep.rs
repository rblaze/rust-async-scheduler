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
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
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

        let wake_at_tick = match this.state {
            SleepState::Duration(duration) => {
                let deadline = executor.current_time().saturating_add(duration);
                this.state = SleepState::Deadline(deadline);
                deadline
            }
            SleepState::Deadline(deadline) => deadline,
        };

        executor.wakeup_task_at(info.task_index(), wake_at_tick)
    }
}

#[cfg(test)]
mod tests {
    use std::pin::pin;

    use futures::task::LocalFutureObj;

    use crate::executor::LocalExecutor;
    use crate::test_utils::TestEnvironment;
    use crate::time::{Duration, Instant};

    #[test]
    fn sleep_and_wake() {
        let env = TestEnvironment::new();
        let mut f = pin!(async {
            let mut start_tick = Instant::new(0);

            for _ in 0..10 {
                crate::sleep(Duration::new(10)).await;

                let now = env.current_tick();
                println!("sleep enter {}, exit {}", start_tick, now);
                assert!(now - start_tick >= Duration::new(10));
                start_tick = now;
            }
        });

        let fo = LocalFutureObj::new(&mut f);

        LocalExecutor::new(&env).run([fo]);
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
        });
    }

    #[test]
    fn sleep_until_deadline() {
        let env = TestEnvironment::new();
        let mut f = pin!(async {
            let mut deadline = crate::now().await;

            for _ in 0..10 {
                deadline = deadline + Duration::new(10);
                crate::sleep_until(deadline).await;
                assert!(env.current_tick() >= deadline);
            }

            // A deadline in the past resolves immediately on first poll.
            let mut past = pin!(crate::sleep_until(Instant::new(0)));
            assert_eq!(futures::poll!(past.as_mut()), core::task::Poll::Ready(()));
        });

        LocalExecutor::new(&env).run([LocalFutureObj::new(&mut f)]);
    }
}
