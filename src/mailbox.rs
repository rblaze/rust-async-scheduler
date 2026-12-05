#![deny(unsafe_code)]

use core::cell::Cell;
use core::fmt::Debug;
use core::future::Future;
use core::task::{Context, Poll, Waker};

use thiserror::Error;

/// Thread-unsafe mailbox, storing a single value and allowing to wait for it.
pub struct Mailbox<T> {
    value: Cell<Option<T>>,
    waker: Cell<Option<Waker>>,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Error)]
pub enum Error {
    /// Someone already waiting for this mailbox.
    /// It doesn't support multiple waiters.
    #[error("mailbox already awaited")]
    AlreadyWaiting,
}

impl<T: Debug + Copy> Debug for Mailbox<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Mailbox")
            .field("value", &self.value)
            .finish_non_exhaustive()
    }
}

impl<T> Default for Mailbox<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Copy> Mailbox<T> {
    pub(crate) fn get_value(&self) -> Option<T> {
        self.value.get()
    }
}

impl<T> Mailbox<T> {
    /// Creates empty mailbox.
    pub const fn new() -> Self {
        Self {
            value: Cell::new(None),
            waker: Cell::new(None),
        }
    }

    pub(crate) fn post_inner(&self, value: T) -> (Option<T>, Option<Waker>) {
        (self.value.replace(Some(value)), self.waker.take())
    }

    pub(crate) fn check_not_waiting(&self) -> Result<(), Error> {
        let waker = self.waker.take();
        if let Some(waker) = waker {
            // Mailbox busy.
            // Restore waker and return error.
            self.waker.set(Some(waker));
            return Err(Error::AlreadyWaiting);
        }

        Ok(())
    }

    pub(crate) fn poll_read(&self, cx: &mut Context<'_>) -> (Poll<T>, Option<Waker>) {
        match self.value.take() {
            Some(value) => (Poll::Ready(value), None),
            None => {
                let prev_waker = self.waker.replace(Some(cx.waker().clone()));
                (Poll::Pending, prev_waker)
            }
        }
    }

    pub(crate) fn cancel_read(&self) -> Option<Waker> {
        self.waker.take()
    }

    /// Puts value into mailbox, returning previous value.
    pub fn post(&self, value: T) -> Option<T> {
        let (old_value, waker) = self.post_inner(value);

        if let Some(waker) = waker {
            waker.wake();
        }

        old_value
    }

    /// Waits for value to be posted and returns it.
    pub async fn read(&self) -> Result<T, Error> {
        self.check_not_waiting()?;

        let fut = MailboxFuture { mailbox: self };

        Ok(fut.await)
    }

    /// Reads the value from the mailbox without waiting.
    /// If there is no posted value, returns None.
    pub fn try_read(&self) -> Result<Option<T>, Error> {
        self.check_not_waiting()?;

        Ok(self.value.take())
    }
}

struct MailboxFuture<'a, T> {
    mailbox: &'a Mailbox<T>,
}

impl<T> Future for MailboxFuture<'_, T> {
    type Output = T;

    fn poll(self: core::pin::Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let (poll, _prev_waker) = self.mailbox.poll_read(cx);
        poll
    }
}

impl<T> Drop for MailboxFuture<'_, T> {
    fn drop(&mut self) {
        let _prev_waker = self.mailbox.cancel_read();
    }
}

#[cfg(test)]
mod tests {
    use core::pin::pin;

    use futures::join;
    use futures::task::LocalFutureObj;

    use super::*;
    use crate::executor::LocalExecutor;
    use crate::test_utils::{TestEnvironment, block_on};

    async fn post_and_read<T, U>(mbox1: &Mailbox<T>, value: T, mbox2: &Mailbox<U>) -> U {
        mbox1.post(value);
        mbox2.read().await.unwrap()
    }

    async fn read_and_post<T, U>(mbox1: &Mailbox<T>, mbox2: &Mailbox<U>, value: U) -> T {
        let t = mbox1.read().await.unwrap();
        mbox2.post(value);

        t
    }

    #[test]
    fn post_from_coroutine() {
        let mbox1 = Mailbox::<i32>::new();
        let mbox2 = Mailbox::<&'static str>::new();

        let (t, u) = block_on(async {
            join!(
                post_and_read(&mbox1, 42, &mbox2),
                read_and_post(&mbox1, &mbox2, "hello")
            )
        });

        assert_eq!(t, "hello");
        assert_eq!(u, 42);
    }

    #[test]
    fn try_read() {
        let mbox1 = Mailbox::<i32>::new();

        let (before, after) = block_on(async {
            let before = mbox1.try_read().unwrap();
            mbox1.post(42);
            let after = mbox1.try_read().unwrap();

            (before, after)
        });

        assert_eq!(before, None);
        assert_eq!(after, Some(42));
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

            let mut f1 = pin!(async {
                u = read_and_post(&mbox1, &mbox2, "hello").await;
            });
            let fo1 = LocalFutureObj::new(&mut f1);

            let mut f2 = pin!(async {
                t = post_and_read(&mbox1, 42, &mbox2).await;
            });
            let fo2 = LocalFutureObj::new(&mut f2);

            let env = TestEnvironment::new();
            LocalExecutor::new(&env).run([fo1, fo2]);
        }

        assert_eq!(t, "hello");
        assert_eq!(u, 42);
    }

    #[test]
    fn double_read_returns_error() {
        let mbox = Mailbox::<i32>::new();

        let (t, u, w) = block_on(async {
            Some(join!(
                async { mbox.read().await },
                async { mbox.read().await },
                async { mbox.post(42) }
            ))
        })
        .expect("coroutine returned None");

        assert_eq!(t, Ok(42));
        assert_eq!(u, Err(Error::AlreadyWaiting));
        assert_eq!(w, None);
    }
}
