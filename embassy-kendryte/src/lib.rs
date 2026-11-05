#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]
#![doc = include_str!("../README.md")]

/// Embassy's architecture-independent executor primitives.
pub use embassy_executor::raw;
/// Embassy task declaration macro and task spawning handles.
pub use embassy_executor::{SendSpawner, Spawner, task};
/// The K210 HAL used by this runtime integration.
pub use kendryte_k210 as hal;

#[cfg(all(
    any(feature = "single-hart", feature = "dual-hart"),
    target_arch = "riscv64"
))]
#[cfg_attr(feature = "dual-hart", path = "runtime_dual.rs")]
mod runtime;
#[cfg(all(
    any(feature = "single-hart", feature = "dual-hart"),
    target_arch = "riscv64"
))]
mod time_driver;
#[cfg(any(
    test,
    all(
        any(feature = "single-hart", feature = "dual-hart"),
        target_arch = "riscv64"
    )
))]
mod time_math;

#[cfg(all(
    any(feature = "single-hart", feature = "dual-hart"),
    target_arch = "riscv64"
))]
pub use runtime::{Executor, idle_count};
#[cfg(all(
    any(feature = "single-hart", feature = "dual-hart"),
    target_arch = "riscv64"
))]
pub use time_driver::{init, on_timer_interrupt, timer_interrupt_count};

#[cfg(all(feature = "dual-hart", target_arch = "riscv64"))]
mod multicore;
#[cfg(all(feature = "dual-hart", target_arch = "riscv64"))]
pub use multicore::{Stack, init_secondary, start_core1};
#[cfg(all(feature = "dual-hart", target_arch = "riscv64"))]
pub use runtime::{idle_count_for, on_software_interrupt, software_interrupt_count};
