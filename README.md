# async-scheduler

Zero-allocation, `no_std` cooperative async coroutine scheduler designed for resource-constrained embedded systems (including ARMv6-M / Cortex-M0+ targets without atomic CAS).

## Features

- **Zero heap allocations**: Runs a fixed array of stack-pinned futures (`[Pin<&mut dyn Future<Output = ()>>; N]`).
- **Low-power hardware integration**: Pluggable `executor::Environment` trait lets firmware sleep (`WFI`/`WFE`, hardware alarms, or RTOS/OS primitives) until the next deadline or wakeup event.
- **Timers & yielding**: Built-in `sleep`, `sleep_until` (drift-free periodic tasks), `now`, and `yield_once`.
- **Single-slot mailboxes**:
  - `mailbox::Mailbox<T>` for zero-lock task-to-task signaling on the same executor.
  - `sync::mailbox::Mailbox<T>` (backed by `critical-section`) for signaling from interrupt handlers (ISRs), background threads, or tasks on other executors/cores.

## Usage

`async-scheduler` uses [`critical-section`](https://crates.io/crates/critical-section) so it runs on targets without atomic compare-and-swap (such as ARMv6-M). Downstream binary crates and test binaries must enable a `critical-section` implementation for their target — for example, `cortex-m` with `features = ["critical-section-single-core"]` (or your HAL's provider) on bare metal, or `critical-section = { version = "1", features = ["std"] }` on `std`.

```rust
use core::pin::pin;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use async_scheduler::executor::{Environment, LocalExecutor};
use async_scheduler::sync::mailbox::Mailbox;
use async_scheduler::time::{Duration, Instant};

static SENSOR_DATA: Mailbox<u16> = Mailbox::new();

#[derive(Debug)]
struct SimEnv {
    ticks: AtomicU32,
}

impl Environment for SimEnv {
    fn wait_for_event_with_deadline(&self, event: &AtomicBool, tick: Option<Instant>) {
        // On bare-metal Cortex-M, check `event.load(Ordering::Acquire)` inside
        // `critical_section::with`, program the hardware timer for `tick`, and call `wfi()`.
        if !event.load(Ordering::Acquire)
            && let Some(deadline) = tick
        {
            self.ticks.store(deadline.ticks() as u32, Ordering::Relaxed);
        }
    }

    fn ticks(&self) -> Instant {
        Instant::new(i64::from(self.ticks.load(Ordering::Relaxed)))
    }
}

let env = SimEnv {
    ticks: AtomicU32::new(0),
};
let producer = pin!(async {
    async_scheduler::sleep(Duration::new(10)).await;
    SENSOR_DATA.post(42);
});
let consumer = pin!(async {
    let reading = SENSOR_DATA.read().await.expect("single reader");
    assert_eq!(reading, 42);
});

LocalExecutor::new(&env).run([producer, consumer]);
```

## Design Constraints

- Tasks are bound to their home `LocalExecutor` and do not migrate across executors, while `sync` primitives safely wake tasks across executors, threads, and ISRs.
- `sleep`, `sleep_until`, and `now` inspect `LocalExecutor`'s `Waker` directly and must not be polled from third-party executors or combinators that wrap `cx.waker()`.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or <http://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <http://opensource.org/licenses/MIT>)

at your option.

### Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
