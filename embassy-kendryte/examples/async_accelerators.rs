//! IRQ-driven KPU, microphone APU and FFT numerical/cancellation tests.
#![cfg_attr(target_arch = "riscv64", no_std)]
#![cfg_attr(target_arch = "riscv64", no_main)]
#[cfg(not(target_arch = "riscv64"))]
fn main() {
    panic!("build for riscv64imac-unknown-none-elf");
}
#[cfg(target_arch = "riscv64")]
#[path = "../../k210-hal/examples/support/startup.rs"]
mod startup;
#[cfg(target_arch = "riscv64")]
#[path = "../../k210-hal/examples/support/trap.rs"]
mod trap;
#[cfg(target_arch = "riscv64")]
#[unsafe(link_section = ".dma.workspace")]
static mut WORKSPACE: kendryte_k210::dma::Workspace = kendryte_k210::dma::Workspace::new();
#[cfg(target_arch = "riscv64")]
#[unsafe(link_section = ".dma.kpu")]
static mut KPU_WORKSPACE: kendryte_k210::kpu::Workspace = kendryte_k210::kpu::Workspace::new();
#[cfg(target_arch = "riscv64")]
mod hardware {
    use core::{
        fmt::Write as _,
        sync::atomic::{AtomicU32, Ordering},
    };
    use embassy_kendryte::{
        Executor,
        hal::{
            self,
            apu::{Apu, MaixDockMic},
            clock::{Clocks, Hertz},
            delay::Delay,
            dma::{AsyncDma, Dma},
            fft::{Complex, Config, Fft},
            gpio::{Output, Pin},
            interrupt::{self, Cause, Machine, Plic, Source},
            io::{Io, Pull},
            kpu::{Activation, BatchNorm, Conv2d, Kernel, Kpu, Pool, Quantization, Tensor},
            mode::Async,
            pac,
            serial::Serial,
        },
    };
    use embassy_time::{Duration, Timer, with_timeout};
    use embedded_hal::digital::{OutputPin, PinState};
    use static_cell::StaticCell;
    static CLOCKS: StaticCell<Clocks> = StaticCell::new();
    static IO: StaticCell<Io<'static>> = StaticCell::new();
    static EXECUTOR: StaticCell<Executor> = StaticCell::new();
    static BEATS: AtomicU32 = AtomicU32::new(0);
    static mut PLIC: Option<Plic> = None;
    struct Irqs;
    // SAFETY: the installed dispatcher services sources 5,25,27,28 on hart 0.
    unsafe impl interrupt::Binding<hal::dma::InterruptHandler> for Irqs {}
    unsafe impl interrupt::Binding<hal::apu::InterruptHandler> for Irqs {}
    unsafe impl interrupt::Binding<hal::kpu::InterruptHandler> for Irqs {}
    unsafe extern "C" {
        fn hal_trap_entry();
    }
    #[unsafe(no_mangle)]
    extern "C" fn hal_machine_trap(cause: usize, _: usize, _: usize) {
        match interrupt::decode_cause(cause) {
            #[cfg(feature = "dual-hart")]
            Cause::Software => embassy_kendryte::on_software_interrupt(),
            Cause::Timer => embassy_kendryte::on_timer_interrupt(),
            Cause::External => {
                let plic = unsafe { (&mut *core::ptr::addr_of_mut!(PLIC)).as_mut().unwrap() };
                while let Some(claim) = plic.claim().unwrap() {
                    match claim.source().id() {
                        5 => hal::apu::InterruptHandler::on_interrupt(),
                        25 => hal::kpu::InterruptHandler::on_interrupt(),
                        27 | 28 => hal::dma::InterruptHandler::on_interrupt(),
                        _ => panic!("unexpected PLIC source"),
                    }
                    claim.complete();
                }
            }
            _ => panic!("unexpected trap"),
        }
    }
    fn mask_sources(ids: &[u8], masked: bool) {
        critical_section::with(|_| {
            // SAFETY: interrupt masking excludes the only other accessor.
            let plic = unsafe { (&mut *core::ptr::addr_of_mut!(PLIC)).as_mut().unwrap() };
            for &id in ids {
                let src = Source::new(id).unwrap();
                if masked {
                    plic.disable(src);
                } else {
                    plic.enable(src);
                }
            }
        });
    }
    fn dma_stopped() {
        // Diagnostic read before any subsequent recovery/reset can hide failure.
        assert_eq!(unsafe { (&*pac::DMAC::ptr()).chen.read().bits() } & 3, 0);
    }
    #[embassy_kendryte::task]
    async fn heartbeat(mut led: Pin<'static, 'static, Output>) {
        loop {
            Timer::after_millis(2).await;
            let n = BEATS.fetch_add(1, Ordering::Relaxed);
            if n.is_multiple_of(250) {
                led.set_low().unwrap();
            }
            if n % 250 == 125 {
                led.set_high().unwrap();
            }
        }
    }
    async fn test_fft(
        fft: &mut Fft<'static, Async>,
        dma: &mut AsyncDma<'static>,
        uart: &mut Serial<'_, '_>,
    ) {
        let mut input = [Complex::default(); 512];
        let mut output = [Complex::default(); 512];
        let mut inverse = [Complex::default(); 512];
        for n in [64, 128, 256, 512] {
            input.fill(Complex::default());
            input[0].re = 1024;
            with_timeout(
                Duration::from_secs(1),
                fft.transform(dma, &input[..n], &mut output[..n], Config::forward()),
            )
            .await
            .unwrap()
            .unwrap();
            assert!(
                output[..n]
                    .iter()
                    .all(|v| (i32::from(v.re) - 1024).abs() <= 2 && i32::from(v.im).abs() <= 2)
            );
            fft.transform(dma, &output[..n], &mut inverse[..n], Config::inverse())
                .await
                .unwrap();
            assert!((i32::from(inverse[0].re) - 1024).abs() <= 3);
            assert!(
                inverse[1..n]
                    .iter()
                    .all(|v| i32::from(v.re).abs() <= 3 && i32::from(v.im).abs() <= 3)
            );
            for (i, v) in input[..n].iter_mut().enumerate() {
                *v = [
                    Complex::new(16, 0),
                    Complex::new(0, 16),
                    Complex::new(-16, 0),
                    Complex::new(0, -16),
                ][i % 4];
            }
            fft.transform(dma, &input[..n], &mut output[..n], Config::forward())
                .await
                .unwrap();
            let (bin, peak) = output[..n]
                .iter()
                .enumerate()
                .max_by_key(|(_, v)| i32::from(v.re).abs() + i32::from(v.im).abs())
                .unwrap();
            assert_eq!(bin, n / 4);
            assert!(
                (i32::from(peak.re) - (n * 16) as i32).abs() <= 3 && i32::from(peak.im).abs() <= 3
            );
            writeln!(uart, "PASS ASYNC FFT {n} impulse/inverse/tone\r").unwrap();
        }
        mask_sources(&[27, 28], true);
        output.fill(Complex::new(123, 456));
        assert!(
            with_timeout(
                Duration::from_millis(2),
                fft.transform(dma, &input, &mut output, Config::forward())
            )
            .await
            .is_err()
        );
        dma_stopped();
        assert!(output.iter().all(|v| *v == Complex::new(123, 456)));
        mask_sources(&[27, 28], false);
        input.fill(Complex::default());
        input[0].re = 1024;
        fft.transform(dma, &input, &mut output, Config::forward())
            .await
            .unwrap();
        assert!(output.iter().all(|v| (i32::from(v.re) - 1024).abs() <= 2));
        writeln!(
            uart,
            "PASS ASYNC FFT cancellation/recovery dma_irq={}\r",
            hal::dma::interrupt_count()
        )
        .unwrap();
    }
    async fn test_kpu(kpu: &mut Kpu<'static, Async>, uart: &mut Serial<'_, '_>) {
        let t = Tensor::new(0, 8, 8, 1).unwrap();
        let input = core::array::from_fn::<_, 64, _>(|i| (i + 1) as u8);
        let mut output = [0u8; 128];
        let bn = [BatchNorm::identity(); 2];
        let activation = Activation::relu();
        kpu.upload(t, &input).unwrap();
        for (kernel, weights) in [
            (Kernel::Pointwise, &[1][..]),
            (Kernel::Spatial3x3, &[0, 0, 0, 0, 1, 0, 0, 0, 0][..]),
        ] {
            let c = Conv2d::new(t, 0x10000, 1, kernel, Pool::None).unwrap();
            with_timeout(
                Duration::from_secs(1),
                kpu.convolve(c, weights, &bn[..1], &activation, Quantization::default()),
            )
            .await
            .unwrap()
            .unwrap();
            kpu.download(c.output(), &mut output[..64]).unwrap();
            assert_eq!(input, output[..64]);
        }
        let c = Conv2d::new(t, 0x10000, 2, Kernel::Pointwise, Pool::None).unwrap();
        kpu.convolve(c, &[2, 3], &bn, &activation, Quantization::default())
            .await
            .unwrap();
        kpu.download(c.output(), &mut output).unwrap();
        for i in 0..64 {
            assert_eq!(output[i], input[i] * 2);
            assert_eq!(output[i + 64], input[i] * 3);
        }
        let pooled = Conv2d::new(t, 0x10000, 1, Kernel::Pointwise, Pool::Max2).unwrap();
        kpu.convolve(pooled, &[1], &bn[..1], &activation, Quantization::default())
            .await
            .unwrap();
        kpu.download(pooled.output(), &mut output[..16]).unwrap();
        for y in 0..4 {
            for x in 0..4 {
                assert_eq!(output[y * 4 + x], input[(y * 2 + 1) * 8 + x * 2 + 1]);
            }
        }
        writeln!(
            uart,
            "PASS ASYNC KPU pointwise/spatial/channels/pooling irq={}\r",
            hal::kpu::interrupt_count()
        )
        .unwrap();
        mask_sources(&[25], true);
        assert!(
            with_timeout(
                Duration::from_millis(2),
                kpu.convolve(c, &[2, 3], &bn, &activation, Quantization::default())
            )
            .await
            .is_err()
        );
        assert_eq!(kpu.upload(t, &input), Err(hal::kpu::Error::Faulted));
        assert_eq!(
            kpu.download(c.output(), &mut output),
            Err(hal::kpu::Error::Faulted)
        );
        mask_sources(&[25], false);
        with_timeout(Duration::from_secs(1), kpu.finish_pending())
            .await
            .unwrap()
            .unwrap();
        kpu.download(c.output(), &mut output).unwrap();
        for i in 0..64 {
            assert_eq!(output[i], input[i] * 2);
            assert_eq!(output[i + 64], input[i] * 3);
        }
        kpu.convolve(c, &[2, 3], &bn, &activation, Quantization::default())
            .await
            .unwrap();
        assert!(hal::kpu::interrupt_count() >= 6);
        writeln!(uart, "PASS ASYNC KPU cancelled layer collection/reuse\r").unwrap();
    }
    #[embassy_kendryte::task]
    async fn run(
        peripherals: (pac::FFT, pac::APU, pac::I2S0, pac::KPU),
        clocks: &'static Clocks,
        io: &'static Io<'static>,
        mut uart: Serial<'static, 'static>,
        dma: Dma<'static, 'static>,
    ) {
        let (fft, apu, i2s, kpu) = peripherals;
        let mut dma = dma.into_async(Irqs);
        let mut fft = Fft::new(fft, clocks).into_async();
        test_fft(&mut fft, &mut dma, &mut uart).await;
        let workspace = unsafe { &mut *core::ptr::addr_of_mut!(super::KPU_WORKSPACE) };
        let mut kpu = Kpu::new(kpu, workspace, clocks, &mut Delay::new(clocks))
            .unwrap()
            .into_async(Irqs)
            .unwrap();
        test_kpu(&mut kpu, &mut uart).await;
        let _mic = MaixDockMic::new(io).unwrap();
        let mut apu = Apu::new(apu, i2s, clocks).into_async(Irqs);
        let rate = apu.configure_receiver(16000, 1).unwrap();
        apu.set_decimation(1, 1, 16).unwrap();
        let mut samples = [12345i16; 512];
        assert!(
            with_timeout(
                Duration::from_millis(2),
                apu.read_voice(&mut dma, &mut samples)
            )
            .await
            .is_err()
        );
        assert!(samples.iter().all(|&x| x == 12345));
        dma_stopped();
        assert_eq!(
            apu.read_voice(&mut dma, &mut samples).await,
            Err(hal::apu::Error::Faulted)
        );
        apu.recover(&mut dma);
        apu.start_voice(1);
        mask_sources(&[27, 28], true);
        assert!(
            with_timeout(
                Duration::from_millis(100),
                apu.read_voice(&mut dma, &mut samples)
            )
            .await
            .is_err()
        );
        dma_stopped();
        assert!(samples.iter().all(|&x| x == 12345));
        mask_sources(&[27, 28], false);
        apu.recover(&mut dma);
        apu.start_voice(1);
        let beats = BEATS.load(Ordering::Relaxed);
        for block in 0..8 {
            with_timeout(
                Duration::from_secs(1),
                apu.read_voice(&mut dma, &mut samples),
            )
            .await
            .unwrap()
            .unwrap();
            let min = *samples.iter().min().unwrap();
            let max = *samples.iter().max().unwrap();
            assert!(min != max);
            writeln!(
                uart,
                "ASYNC MIC block={block} rate={} min={min} max={max}\r",
                rate.0
            )
            .unwrap();
        }
        assert!(BEATS.load(Ordering::Relaxed) > beats);
        assert!(hal::apu::interrupt_count() > 0);
        writeln!(
            uart,
            "PASS ASYNC APU voice/cancellation/recovery apu_irq={} beats={}\r",
            hal::apu::interrupt_count(),
            BEATS.load(Ordering::Relaxed)
        )
        .unwrap();
        apu.recover(&mut dma);
        apu.start_search(1);
        let mut directions = [[0i16; 512]; 16];
        with_timeout(
            Duration::from_secs(2),
            apu.read_directions(&mut dma, &mut directions),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(directions.iter().all(|b| b.iter().any(|&x| x != 0)));
        writeln!(uart, "PASS ASYNC APU sixteen direction blocks\r").unwrap();
        apu.recover(&mut dma);
        apu.start_voice(1);
        writeln!(uart, "READY echo: async accelerators validated\r").unwrap();
        let mut input = [Complex::default(); 512];
        let mut output = [Complex::default(); 512];
        let tensor = Tensor::new(0, 8, 8, 1).unwrap();
        let expected = core::array::from_fn::<_, 64, _>(|i| (i + 1) as u8);
        kpu.upload(tensor, &expected).unwrap();
        let conv = Conv2d::new(tensor, 0x10000, 1, Kernel::Pointwise, Pool::None).unwrap();
        let bn = [BatchNorm::identity()];
        let activation = Activation::relu();
        let mut result = [0u8; 64];
        let mut frames = 0u32;
        loop {
            with_timeout(
                Duration::from_secs(1),
                apu.read_voice(&mut dma, &mut samples),
            )
            .await
            .unwrap()
            .unwrap();
            for (dst, &re) in input.iter_mut().zip(&samples) {
                *dst = Complex::new(re, 0);
            }
            let (fft_result, kpu_result) = with_timeout(
                Duration::from_secs(1),
                embassy_futures::join::join(
                    fft.transform(
                        &mut dma,
                        &input,
                        &mut output,
                        Config {
                            shift_mask: 0x1ff,
                            ..Config::forward()
                        },
                    ),
                    kpu.convolve(conv, &[1], &bn, &activation, Quantization::default()),
                ),
            )
            .await
            .unwrap();
            fft_result.unwrap();
            kpu_result.unwrap();
            kpu.download(conv.output(), &mut result).unwrap();
            assert_eq!(result, expected);
            frames += 1;
            if frames.is_multiple_of(8) {
                let bin = output[1..256]
                    .iter()
                    .enumerate()
                    .max_by_key(|(_, v)| i32::from(v.re).abs() + i32::from(v.im).abs())
                    .unwrap()
                    .0
                    + 1;
                writeln!(
                    uart,
                    "ASYNC AUDIO frame={frames} bin={bin} apu_irq={} dma_irq={} kpu_irq={} beats={}\r",
                    hal::apu::interrupt_count(),
                    hal::dma::interrupt_count(),
                    hal::kpu::interrupt_count(),
                    BEATS.load(Ordering::Relaxed)
                )
                .unwrap();
            }
            while let Ok(b) = embedded_hal_nb::serial::Read::read(&mut uart) {
                nb_write(&mut uart, b);
            }
        }
    }
    fn nb_write(uart: &mut Serial<'_, '_>, b: u8) {
        while embedded_hal_nb::serial::Write::write(uart, b).is_err() {}
    }
    #[unsafe(no_mangle)]
    extern "C" fn rust_main() -> ! {
        let p = pac::Peripherals::take().unwrap();
        // SRAM-loader test presets only, before freezing ownership. Preserve CPU.
        p.SYSCTL.pll1.modify(|r, w| unsafe {
            w.bits((r.bits() | (1 << 23) | (1 << 25) | (1 << 21)) & !(1 << 20))
        });
        p.SYSCTL.pll2.modify(|_, w| unsafe {
            w.ckin_sel()
                .bits(0)
                .bypass()
                .set_bit()
                .out_en()
                .set_bit()
                .pwrd()
                .set_bit()
                .reset()
                .clear_bit()
        });
        let clocks = CLOCKS.init(Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap());
        let io = IO.init(Io::new(p.GPIOHS, p.FPIOA, clocks));
        let mut uart =
            Serial::new::<5, 4>(p.UARTHS, io, clocks, 115200).unwrap_or_else(|_| panic!("uart"));
        writeln!(uart, "\r\nK210 ASYNC ACCELERATOR TEST\r").unwrap();
        let led = io
            .gpio::<0, 12>(Pull::Floating)
            .unwrap()
            .into_output(PinState::High);
        let workspace = unsafe { &mut *core::ptr::addr_of_mut!(super::WORKSPACE) };
        let dma = Dma::new(p.DMAC, workspace, clocks).unwrap();
        let mut plic = Plic::new(p.PLIC).unwrap();
        for id in [5, 25, 27, 28] {
            let src = Source::new(id).unwrap();
            plic.set_priority(src, 3).unwrap();
            plic.enable(src);
        }
        unsafe {
            *core::ptr::addr_of_mut!(PLIC) = Some(plic);
            embassy_kendryte::init(hal::clint::Clint::new(p.CLINT, clocks), hal_trap_entry);
            interrupt::enable(Machine::External);
            interrupt::enable_global();
        }
        EXECUTOR.init(Executor::new()).run(|s| {
            s.spawn(heartbeat(led).unwrap());
            s.spawn(run((p.FFT, p.APU, p.I2S0, p.KPU), clocks, io, uart, dma).unwrap());
        })
    }
}
