use core::future::Future;
use core::sync::atomic::AtomicBool;
use std::default::Default;
use std::sync::atomic::{AtomicI64, Ordering};

use crate::executor::{Environment, LocalExecutor};
use crate::time::Instant;

#[derive(Debug)]
pub(crate) struct TestEnvironment {
    tick: AtomicI64,
    thread: std::thread::Thread,
}

impl TestEnvironment {
    pub fn new() -> Self {
        Self {
            tick: AtomicI64::new(0),
            thread: std::thread::current(),
        }
    }

    pub fn current_tick(&self) -> Instant {
        self.ticks()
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
        Instant::new(self.tick.load(Ordering::SeqCst))
    }
}

pub fn block_on<T: Default>(future: impl Future<Output = T>) -> T {
    let mut ret: T = T::default();

    {
        let env = TestEnvironment::new();
        let f = core::pin::pin!(async {
            ret = future.await;
        });

        LocalExecutor::new(&env).run([f]);
    }

    ret
}
