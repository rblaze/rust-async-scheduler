# async-scheduler

Zero-allocation, `no_std` cooperative async coroutine scheduler designed for resource-constrained embedded systems (including ARMv6-M / Cortex-M0+ targets without atomic CAS).

## Features

- **Zero heap allocations**: Runs a fixed array of stack-pinned futures (`[Pin<&mut dyn Future<Output = ()>>; N]`).
- **Low-power hardware integration**: Pluggable [`Environment`](src/executor.rs) trait lets firmware sleep (`WFI`/`WFE`, hardware alarms, or RTOS/OS primitives) until the next deadline or wakeup event.
- **Timers & yielding**: Built-in `sleep`, `sleep_until` (drift-free periodic tasks), `now`, and `yield_once`.
- **Single-slot mailboxes**:
  - `mailbox::Mailbox<T>` for zero-lock task-to-task signaling on the same executor.
  - `sync::mailbox::Mailbox<T>` (backed by `critical-section`) for signaling from interrupt handlers (ISRs), background threads, or tasks on other executors/cores.

## Usage

```rust
use core::pin::pin;
use core::sync::atomic::Ordering;
use async_scheduler::executor::{Environment, LocalExecutor};
use async_scheduler::sync::mailbox::Mailbox;
use async_scheduler::time::{Duration, Instant};
use portable_atomic::AtomicBool;

static SENSOR_DATA: Mailbox<u16> = Mailbox::new();

#[derive(Debug)]
struct HwEnv;

impl Environment for HwEnv {
    fn wait_for_event_with_deadline(&self, event: &AtomicBool, tick: Option<Instant>) {
        // Check `event.load(Ordering::Acquire)` inside a critical section and sleep
        // until an interrupt or `tick` wakes the core.
        let _ = (event.load(Ordering::Acquire), tick);
    }

    fn ticks(&self) -> Instant {
        Instant::new(0)
    }
}

fn run_firmware(env: &HwEnv) {
    let producer = pin!(async {
        async_scheduler::sleep(Duration::new(10)).await;
        SENSOR_DATA.post(42);
    });

    let consumer = pin!(async {
        let reading = SENSOR_DATA.read().await.expect("single reader");
        assert_eq!(reading, 42);
    });

    LocalExecutor::new(env).run([producer, consumer]);
}
```

## Design Constraints

- Tasks are bound to their home `LocalExecutor` and do not migrate across executors, while `sync` primitives safely wake tasks across executors, threads, and ISRs.
- `sleep`, `sleep_until`, and `now` inspect `LocalExecutor`'s `Waker` directly and must not be polled from third-party executors or combinators that wrap `cx.waker()`.
