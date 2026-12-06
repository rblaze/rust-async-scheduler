#![cfg_attr(not(test), no_std)]
#![deny(clippy::unwrap_used)]
#![deny(clippy::unwrap_in_result)]

pub mod executor;
pub mod mailbox;
mod sleep;
pub mod sync;
pub mod time;
mod waker;
mod yield_once;

pub use sleep::Sleep;
pub use time::CurrentTime;
pub use yield_once::Yield;

// Implementation constraints:
// * tasks are bound to their home executor when `run` is called and can't migrate to other executors
// * multiple executors (across cores, threads, or interrupt priorities) can communicate via `sync` primitives
// * task-bound futures (`sleep`, `sleep_until`, `now`) must not be polled from third-party executors (such as tokio)
// * number of tasks per executor is small and scanning the entire list on each iteration is okay

/// Reschedules current task for the next executor run.
pub const fn yield_once() -> Yield {
    Yield::new()
}

/// Returns awaitable that pauses execution for `duration`.
pub const fn sleep(duration: time::Duration) -> Sleep {
    Sleep::after(duration)
}

/// Returns awaitable that pauses execution until `deadline` is reached.
///
/// Resolves immediately if `deadline` is already in the past.
pub const fn sleep_until(deadline: time::Instant) -> Sleep {
    Sleep::until(deadline)
}

/// Returns current time as provided by environment.
pub const fn now() -> CurrentTime {
    CurrentTime::new()
}

#[cfg(test)]
mod test_utils;
