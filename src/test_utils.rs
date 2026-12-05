use std::default::Default;
use std::sync::atomic::{AtomicI64, Ordering};

use futures::Future;
use portable_atomic::AtomicBool;

use crate::executor::{Environment, LocalExecutor};
use crate::time::Instant;

#[derive(Debug)]
pub(crate) struct TestEnvironment {
    tick: AtomicI64,
}

impl TestEnvironment {
    pub fn new() -> Self {
        Self {
            tick: AtomicI64::new(0),
        }
    }

    pub fn current_tick(&self) -> Instant {
        Instant::new(self.tick.load(Ordering::SeqCst))
    }
}

impl Environment for TestEnvironment {
    fn wait_for_event_with_deadline(&self, _event: &AtomicBool, _tick: Option<Instant>) {
        // No-op to allow timer to tick
    }

    fn ticks(&self) -> Instant {
        Instant::new(self.tick.fetch_add(1, Ordering::SeqCst))
    }
}

pub fn block_on<T: Default>(future: impl Future<Output = T>) -> T {
    let mut ret: T = T::default();

    {
        let env = TestEnvironment::new();
        let f = core::pin::pin!(async {
            ret = future.await;
        });
        let fo = futures::task::LocalFutureObj::new(f);

        LocalExecutor::new(&env).run([fo]);
    }

    ret
}
