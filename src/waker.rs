use core::task::{RawWaker, RawWakerVTable, Waker};

use crate::executor::Executor;

#[derive(Debug)]
pub(crate) struct WakerInfo {
    task_index: usize,
    executor: *const dyn Executor,
}

impl WakerInfo {
    pub fn new(task_index: usize, executor: *const dyn Executor) -> Self {
        Self {
            task_index,
            executor,
        }
    }

    pub const fn to_raw_waker(&self) -> RawWaker {
        let ptr = core::ptr::from_ref(self).cast::<()>();
        RawWaker::new(ptr, &WAKER_VTABLE)
    }

    pub fn executor(&self) -> &dyn Executor {
        unsafe { self.executor.as_ref().expect("executor is null") }
    }

    pub fn task_index(&self) -> usize {
        self.task_index
    }

    fn wake_task(&self) {
        self.executor().set_task_runnable(self.task_index);
    }
}

pub(crate) fn from_waker(waker: &Waker) -> &WakerInfo {
    assert!(
        core::ptr::eq(waker.vtable(), &WAKER_VTABLE),
        "async-scheduler future polled with foreign or wrapped Waker"
    );

    unsafe {
        waker
            .data()
            .cast::<WakerInfo>()
            .as_ref()
            .expect("waker has null data pointer")
    }
}

static WAKER_VTABLE: RawWakerVTable = RawWakerVTable::new(
    // clone()
    |ptr| RawWaker::new(ptr, &WAKER_VTABLE),
    // wake()
    |ptr| unsafe {
        debug_assert!(!ptr.is_null());
        let waker = &*ptr.cast::<WakerInfo>();

        waker.wake_task();
    },
    // wake_by_ref()
    |ptr| unsafe {
        debug_assert!(!ptr.is_null());
        let waker = &*ptr.cast::<WakerInfo>();

        waker.wake_task();
    },
    // drop()
    |_| {},
);

#[cfg(test)]
mod tests {
    use core::future::Future;
    use core::pin::pin;
    use core::task::{Context, RawWaker, RawWakerVTable, Waker};

    use crate::time::Duration;

    #[test]
    #[should_panic(expected = "foreign or wrapped Waker")]
    fn foreign_noop_waker_panics_on_now() {
        let mut cx = Context::from_waker(Waker::noop());
        let fut = pin!(crate::now());
        let _ = fut.poll(&mut cx);
    }

    #[test]
    #[should_panic(expected = "foreign or wrapped Waker")]
    fn foreign_non_null_waker_panics_on_sleep() {
        static FOREIGN_VTABLE: RawWakerVTable = RawWakerVTable::new(
            |ptr| RawWaker::new(ptr, &FOREIGN_VTABLE),
            |_| {},
            |_| {},
            |_| {},
        );

        let dummy_data: usize = 0xDEAD_BEEF;
        let raw = RawWaker::new(
            core::ptr::from_ref(&dummy_data).cast::<()>(),
            &FOREIGN_VTABLE,
        );
        let waker = unsafe { Waker::from_raw(raw) };
        let mut cx = Context::from_waker(&waker);

        let fut = pin!(crate::sleep(Duration::new(10)));
        let _ = fut.poll(&mut cx);
    }
}
