//! Raw `Waker` plumbing for [`crate::executor::LocalExecutor`].
//!
//! # Lifetime invariant
//!
//! Every executor `Waker` carries a pointer to a [`WakerInfo`] stored in the stack frame of
//! `LocalExecutor::run`, which in turn points to the `LocalExecutor` itself. Both stay alive for
//! as long as any such `Waker` exists:
//!
//! - The uncounted `Waker` that `run_task` passes to `poll` lives only for the duration of that
//!   `poll` call; safe code can only extend it by cloning, which goes through the vtable.
//! - Every clone increments the executor's active-waker count (and every drop or `wake`
//!   decrements it). `run` does not return until the count reaches zero, and `UnwindGuard`
//!   aborts the process if `run` unwinds while the count is non-zero.

use core::task::{RawWaker, RawWakerVTable, Waker};

use crate::executor::Executor;

#[derive(Debug)]
pub(crate) struct WakerInfo<'e> {
    task_index: usize,
    executor: *const (dyn Executor + 'e),
}

impl<'e> WakerInfo<'e> {
    pub(crate) fn new(task_index: usize, executor: *const (dyn Executor + 'e)) -> Self {
        Self {
            task_index,
            executor,
        }
    }

    pub(crate) const fn to_raw_waker(&self) -> RawWaker {
        let ptr = core::ptr::from_ref(self).cast::<()>();
        RawWaker::new(ptr, &WAKER_VTABLE)
    }

    pub(crate) fn executor(&self) -> &(dyn Executor + 'e) {
        // SAFETY: `executor` is set by `LocalExecutor::run` to point at itself, and the executor
        // outlives every reachable `WakerInfo` (see the module-level lifetime invariant). It is
        // only ever accessed through shared references, and `Executor: Sync`.
        unsafe { self.executor.as_ref().expect("executor is null") }
    }

    pub(crate) fn task_index(&self) -> usize {
        self.task_index
    }

    fn clone_waker(&self) -> RawWaker {
        self.executor().on_waker_clone();
        self.to_raw_waker()
    }

    fn wake_and_drop(&self) {
        let executor = self.executor();
        executor.set_task_runnable(self.task_index);
        executor.on_waker_drop();
    }

    fn wake_task(&self) {
        self.executor().set_task_runnable(self.task_index);
    }

    fn drop_waker(&self) {
        self.executor().on_waker_drop();
    }
}

/// Recovers the [`WakerInfo`] behind a raw waker data pointer.
///
/// # Safety
///
/// `ptr` must be the data pointer of a [`RawWaker`] created by [`WakerInfo::to_raw_waker`], and
/// the pointed-to `WakerInfo` must still be alive for `'a`.
unsafe fn waker_info<'a>(ptr: *const ()) -> &'a WakerInfo<'a> {
    debug_assert!(!ptr.is_null());
    // SAFETY: guaranteed by the caller; `WakerInfo` is never mutated after construction.
    unsafe { &*ptr.cast::<WakerInfo<'a>>() }
}

pub(crate) fn from_waker<'a>(waker: &'a Waker) -> &'a WakerInfo<'a> {
    assert!(
        core::ptr::eq(waker.vtable(), &raw const WAKER_VTABLE),
        "async-scheduler future polled with foreign or wrapped Waker"
    );

    // SAFETY: the vtable check above proves `waker` was created by `WakerInfo::to_raw_waker` (the
    // vtable is a `static` with a unique address and is only used there), and the borrowed
    // `waker` keeps its `WakerInfo` alive for `'a` per the module-level lifetime invariant.
    unsafe { waker_info(waker.data()) }
}

// SAFETY (all four entries): `WAKER_VTABLE` is only attached to data pointers produced by
// `WakerInfo::to_raw_waker`, and the module-level lifetime invariant keeps that `WakerInfo` alive
// for as long as any `Waker` using this vtable exists, satisfying `waker_info`'s contract.
static WAKER_VTABLE: RawWakerVTable = RawWakerVTable::new(
    // clone()
    // SAFETY: see the comment on `WAKER_VTABLE`.
    |ptr| unsafe { waker_info(ptr) }.clone_waker(),
    // wake()
    // SAFETY: see the comment on `WAKER_VTABLE`.
    |ptr| unsafe { waker_info(ptr) }.wake_and_drop(),
    // wake_by_ref()
    // SAFETY: see the comment on `WAKER_VTABLE`.
    |ptr| unsafe { waker_info(ptr) }.wake_task(),
    // drop()
    // SAFETY: see the comment on `WAKER_VTABLE`.
    |ptr| unsafe { waker_info(ptr) }.drop_waker(),
);

#[cfg(test)]
mod tests {
    use core::future::Future;
    use core::pin::pin;
    use core::task::{Context, Waker};
    use std::sync::Arc;
    use std::task::Wake;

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
        struct Foreign;

        #[expect(
            clippy::manual_noop_waker,
            reason = "need a foreign waker with a real (non-null) data pointer, unlike Waker::noop()"
        )]
        impl Wake for Foreign {
            fn wake(self: Arc<Self>) {}
        }

        let waker = Waker::from(Arc::new(Foreign));
        let mut cx = Context::from_waker(&waker);

        let fut = pin!(crate::sleep(Duration::new(10)));
        let _ = fut.poll(&mut cx);
    }
}
