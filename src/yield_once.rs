use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};

/// Future returned by [`crate::yield_once`].
///
/// See [`crate::yield_once`] for an example.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use = "futures do nothing unless polled"]
pub struct Yield {
    ready: bool,
}

impl Yield {
    pub(crate) const fn new() -> Self {
        Self { ready: false }
    }
}

impl Future for Yield {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.ready {
            Poll::Ready(())
        } else {
            Pin::into_inner(self).ready = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

#[cfg(test)]
mod tests {
    use core::cell::RefCell;
    use core::pin::pin;

    use crate::executor::LocalExecutor;
    use crate::test_utils::TestEnvironment;

    #[test]
    fn yield_interleaves_tasks() {
        let env = TestEnvironment::new();
        let log = RefCell::new(Vec::new());

        {
            let task = |id: usize| {
                let log = &log;
                async move {
                    for step in 0..3 {
                        log.borrow_mut().push((id, step));
                        crate::yield_once().await;
                    }
                }
            };
            let f0 = pin!(task(0));
            let f1 = pin!(task(1));

            LocalExecutor::new(&env).run([f0, f1]);
        }

        assert_eq!(
            log.into_inner(),
            [(0, 0), (1, 0), (0, 1), (1, 1), (0, 2), (1, 2)]
        );
    }
}
