//! Hardware abstraction for the Kendryte K210.
//!
//! This crate provides GPIOHS, FPIOA routing, polling UARTs, ESP8285 Wi-Fi, clock discovery,
//! PLIC/CLINT interrupts, hardware timers, machine-cycle delays, the Maix Dock ST7789 LCD and GC0328 camera, APU audio processing, and
//! DMA-backed FFT/IFFT and 8-bit KPU convolution. It requires an application-provided machine-mode
//! runtime that parks the second hart. See the repository README for setup.
#![no_std]
#![doc = include_str!("../README.md")]
#![deny(unsafe_op_in_unsafe_fn)]

pub use k210_pac as pac;
pub mod aes;
pub mod apu;
pub mod camera;
pub mod clint;
pub mod clock;
pub mod delay;
pub mod dma;
pub mod fft;
pub mod flash;
pub mod gpio;
pub mod i2c;
pub mod interrupt;
pub mod io;
pub mod kmodel;
pub mod kpu;
pub mod lcd;
pub mod mmc;
pub mod mode;
pub mod pwm;
pub mod rtc;
pub mod serial;
pub mod sha256;
pub mod spi;
pub mod timer;
pub mod uart;
pub mod watchdog;
pub mod wifi;
pub mod yolo;
