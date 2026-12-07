use core::future::Future;
use core::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

use crate::executor::{Environment, LocalExecutor};
use crate::time::Instant;

#[derive(Debug)]
pub(crate) struct TestEnvironment {
    tick: AtomicI64,
    ticks_calls: AtomicUsize,
    thread: std::thread::Thread,
}

impl TestEnvironment {
    pub(crate) fn new() -> Self {
        Self {
            tick: AtomicI64::new(0),
            ticks_calls: AtomicUsize::new(0),
            thread: std::thread::current(),
        }
    }

    /// Number of [`Environment::ticks`] calls made so far.
    pub(crate) fn ticks_calls(&self) -> usize {
        self.ticks_calls.load(Ordering::SeqCst)
    }
}

impl Environment for TestEnvironment {
    fn wait_for_event_with_deadline(&self, event: &AtomicBool, tick: Option<Instant>) {
        if event.load(Ordering::SeqCst) {
            return;
        }

        if let Some(deadline) = tick {
            self.tick.fetch_max(deadline.ticks(), Ordering::SeqCst);
            return;
        }

        let start = std::time::Instant::now();
        while !event.load(Ordering::SeqCst) {
            std::thread::park_timeout(std::time::Duration::from_secs(2));
            assert!(
                start.elapsed() < std::time::Duration::from_secs(2),
                "deadlock: timed out waiting for wakeup event"
            );
        }
    }

    fn notify(&self) {
        self.thread.unpark();
    }

    fn ticks(&self) -> Instant {
        self.ticks_calls.fetch_add(1, Ordering::SeqCst);
        Instant::new(self.tick.load(Ordering::SeqCst))
    }
}

pub(crate) fn block_on<T>(future: impl Future<Output = T>) -> T {
    let mut ret = None;

    {
        let env = TestEnvironment::new();
        let f = core::pin::pin!(async {
            ret = Some(future.await);
        });

        LocalExecutor::new(&env).run([f]);
    }

    ret.expect("future did not complete")
}
