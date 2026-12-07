//! Single-slot, thread- and interrupt-safe asynchronous mailbox.

#![deny(unsafe_code)]

use core::fmt::Debug;
use core::future::Future;
use core::task::{Context, Poll};
use critical_section::Mutex;

pub use crate::mailbox::Error;
use crate::mailbox::ReadState;

/// A thread- and interrupt-safe (`Sync` where `T: Send`), single-value asynchronous mailbox.
///
/// Synchronized via [`critical_section`], allowing producers in interrupt handlers (ISRs),
/// other threads, or other executors to call [`Mailbox::post`] while a task awaits
/// [`Mailbox::read`].
///
/// Like [`crate::mailbox::Mailbox`], this mailbox stores only the latest value (returning any
/// overwritten value from [`Mailbox::post`]) and supports at most one concurrent waiter.
///
/// # Examples
///
/// ```
/// use async_scheduler::sync::mailbox::Mailbox;
///
/// static MAILBOX: Mailbox<u32> = Mailbox::new();
///
/// assert_eq!(MAILBOX.try_read(), Ok(None));
/// assert_eq!(MAILBOX.post(1), None);
/// assert_eq!(MAILBOX.post(2), Some(1));
/// assert_eq!(MAILBOX.try_read(), Ok(Some(2)));
/// ```
pub struct Mailbox<T> {
    inner: Mutex<crate::mailbox::Mailbox<T>>,
}

impl<T> Debug for Mailbox<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let (has_value, has_reader) =
            critical_section::with(|cs| self.inner.borrow(cs).debug_state());
        f.debug_struct("sync::Mailbox")
            .field("has_value", &has_value)
            .field("has_reader", &has_reader)
            .finish_non_exhaustive()
    }
}

impl<T> Default for Mailbox<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Mailbox<T> {
    /// Creates an empty mailbox.
    pub const fn new() -> Self {
        Self {
            inner: Mutex::new(crate::mailbox::Mailbox::new()),
        }
    }

    /// Stores `value` in the mailbox and wakes any waiting reader.
    ///
    /// If the mailbox already contained an unread value, it is replaced and returned. The
    /// reader's [`core::task::Waker`] is invoked outside the critical section.
    pub fn post(&self, value: T) -> Option<T> {
        let (old_value, waker) =
            critical_section::with(|cs| self.inner.borrow(cs).post_inner(value));

        if let Some(waker) = waker {
            waker.wake();
        }

        old_value
    }

    /// Waits for a value to be posted, removes it from the mailbox, and returns it.
    ///
    /// If a value is already present when polled, it is returned immediately. Dropping the
    /// returned future before completion cancels the wait without consuming any value.
    ///
    /// # Errors
    ///
    /// The returned future resolves to [`Error::AlreadyWaiting`] if another reader is already
    /// waiting on this mailbox.
    ///
    /// # Examples
    ///
    /// ```
    /// use core::pin::pin;
    /// use async_scheduler::executor::LocalExecutor;
    /// use async_scheduler::sync::mailbox::Mailbox;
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
    /// // Typically written by an interrupt handler or another core.
    /// static SAMPLES: Mailbox<u16> = Mailbox::new();
    ///
    /// let env = SimEnv::default();
    /// let mut got = 0;
    /// {
    ///     let consumer = pin!(async { got = SAMPLES.read().await.expect("single reader") });
    ///     let simulated_isr = pin!(async {
    ///         async_scheduler::sleep(Duration::new(5)).await;
    ///         SAMPLES.post(512);
    ///     });
    ///     LocalExecutor::new(&env).run([consumer, simulated_isr]);
    /// }
    /// assert_eq!(got, 512);
    /// ```
    pub const fn read(&self) -> Read<'_, T> {
        Read {
            mailbox: self,
            state: ReadState::Initial,
        }
    }

    /// Attempts to take a value from the mailbox without waiting.
    ///
    /// Returns `Ok(None)` if the mailbox is currently empty.
    ///
    /// # Errors
    ///
    /// Returns [`Error::AlreadyWaiting`] if a reader is currently waiting on this mailbox.
    pub fn try_read(&self) -> Result<Option<T>, Error> {
        critical_section::with(|cs| self.inner.borrow(cs).try_read())
    }
}

/// Future returned by [`Mailbox::read`].
///
/// See [`Mailbox::read`] for an example.
///
/// # Panics
///
/// Panics if polled again after it has returned [`Poll::Ready`].
#[must_use = "futures do nothing unless polled"]
pub struct Read<'a, T> {
    mailbox: &'a Mailbox<T>,
    state: ReadState,
}

impl<T> Debug for Read<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("sync::Read")
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl<T> Future for Read<'_, T> {
    type Output = Result<T, Error>;

    fn poll(mut self: core::pin::Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        let (poll, prev_waker) = critical_section::with(|cs| {
            this.mailbox.inner.borrow(cs).poll_read(&mut this.state, cx)
        });
        drop(prev_waker);
        poll
    }
}

impl<T> Drop for Read<'_, T> {
    fn drop(&mut self) {
        if self.state == ReadState::Waiting {
            let prev_waker =
                critical_section::with(|cs| self.mailbox.inner.borrow(cs).cancel_read());
            drop(prev_waker);
        }
    }
}

#[cfg(test)]
mod tests {
    use core::pin::pin;

    use futures::join;

    use super::*;
    use crate::executor::LocalExecutor;
    use crate::test_utils::{TestEnvironment, block_on};

    async fn post_and_read<T, U>(mbox1: &Mailbox<T>, value: T, mbox2: &Mailbox<U>) -> U {
        mbox1.post(value);
        mbox2.read().await.expect("mailbox read failed")
    }

    async fn read_and_post<T, U>(mbox1: &Mailbox<T>, mbox2: &Mailbox<U>, value: U) -> T {
        let t = mbox1.read().await.expect("mailbox read failed");
        mbox2.post(value);

        t
    }

    #[test]
    fn try_read() {
        let mbox1 = Mailbox::<i32>::new();

        assert_eq!(mbox1.try_read(), Ok(None));
        mbox1.post(42);
        assert_eq!(mbox1.try_read(), Ok(Some(42)));
    }

    #[test]
    fn multi_post() {
        let mbox1 = Mailbox::<i32>::new();
        let mbox2 = Mailbox::<&'static str>::new();

        let t = block_on(async {
            let mut v = 0;
            for i in 0..10 {
                (_, v) = join!(
                    post_and_read(&mbox1, i, &mbox2),
                    read_and_post(&mbox1, &mbox2, "hello")
                );
            }
            v
        });

        assert_eq!(t, 9);
    }

    #[test]
    fn post_from_other_task() {
        let mut t = "";
        let mut u = 0;

        {
            let mbox1 = Mailbox::<i32>::new();
            let mbox2 = Mailbox::<&'static str>::new();

            let f1 = pin!(async {
                u = read_and_post(&mbox1, &mbox2, "hello").await;
            });

            let f2 = pin!(async {
                t = post_and_read(&mbox1, 42, &mbox2).await;
            });

            let env = TestEnvironment::new();
            LocalExecutor::new(&env).run([f1, f2]);
        }

        assert_eq!(t, "hello");
        assert_eq!(u, 42);
    }

    #[test]
    fn double_read_returns_error() {
        let mbox = Mailbox::<i32>::new();

        let (t, u, w) = block_on(async {
            join!(
                async { mbox.read().await },
                async { mbox.read().await },
                async { mbox.post(42) }
            )
        });

        assert_eq!(t, Ok(42));
        assert_eq!(u, Err(Error::AlreadyWaiting));
        assert_eq!(w, None);
    }

    #[test]
    fn post_keeps_reader_lock_until_polled() {
        let mbox = Mailbox::<i32>::new();

        block_on(async {
            let mut r1 = pin!(mbox.read());
            assert_eq!(futures::poll!(r1.as_mut()), Poll::Pending);

            assert_eq!(mbox.post(42), None);

            assert_eq!(mbox.try_read(), Err(Error::AlreadyWaiting));
            assert_eq!(mbox.read().await, Err(Error::AlreadyWaiting));

            assert_eq!(r1.await, Ok(42));
            assert_eq!(mbox.try_read(), Ok(None));
        });
    }

    #[test]
    fn cancel_read_releases_lock_and_keeps_value() {
        let mbox = Mailbox::<i32>::new();

        block_on(async {
            {
                let mut r1 = pin!(mbox.read());
                assert_eq!(futures::poll!(r1.as_mut()), Poll::Pending);
                assert_eq!(mbox.post(99), None);
            }

            assert_eq!(mbox.try_read(), Ok(Some(99)));
        });
    }

    #[test]
    #[should_panic(expected = "polled after completion")]
    fn read_repoll_after_completion_panics() {
        let mbox = Mailbox::<i32>::new();

        block_on(async {
            mbox.post(1);
            let mut r = pin!(mbox.read());
            assert_eq!(futures::poll!(r.as_mut()), Poll::Ready(Ok(1)));
            let _ = futures::poll!(r.as_mut());
        });
    }
}
