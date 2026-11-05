//! Driver operating modes. Async support is additive to the blocking API.
mod sealed {
    pub trait Sealed {}
}
/// Sealed operating mode for HAL drivers.
pub trait Mode: sealed::Sealed {
    /// Implementation detail used to release mode-specific resources.
    #[doc(hidden)]
    const ASYNC: bool;
}
/// Polling/blocking mode, used by default.
pub struct Blocking;
impl sealed::Sealed for Blocking {}
impl Mode for Blocking {
    const ASYNC: bool = false;
}
/// Asynchronous mode, available with the `async` feature. Drivers use IRQ/DMA
/// completion where available, or bounded cooperative polling for FIFO-only blocks.
#[cfg(feature = "async")]
pub struct Async;
#[cfg(feature = "async")]
impl sealed::Sealed for Async {}
#[cfg(feature = "async")]
impl Mode for Async {
    const ASYNC: bool = true;
}
