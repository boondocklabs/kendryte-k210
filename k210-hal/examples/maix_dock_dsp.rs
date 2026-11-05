//! SRAM hardware tests for standalone FFT and APU configuration.
#![cfg_attr(target_arch = "riscv64", no_std)]
#![cfg_attr(target_arch = "riscv64", no_main)]
#[cfg(not(target_arch = "riscv64"))]
fn main() {
    panic!("build for riscv64imac-unknown-none-elf");
}
#[cfg(target_arch = "riscv64")]
#[path = "support/startup.rs"]
mod startup;
#[cfg(target_arch = "riscv64")]
#[link_section = ".dma"]
static mut WORKSPACE: kendryte_k210::dma::Workspace = kendryte_k210::dma::Workspace::new();
#[cfg(target_arch = "riscv64")]
#[no_mangle]
extern "C" fn rust_main() -> ! {
    use core::fmt::Write;
    use kendryte_k210::{
        apu::{Apu, MaixDockMic, Status},
        clock::{Clocks, Hertz},
        dma::Dma,
        fft::{Complex, Config, Fft},
        io::Io,
        pac,
        serial::Serial,
    };
    let p = pac::Peripherals::take().unwrap();
    // Board example owns all I2S peripherals. Feed PLL2 directly from the
    // oscillator, without changing the CPU/PLL0 or waiting for PLL lock.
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
    let clocks =
        Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap_or_else(|_| panic!("clocks"));
    let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
    let mut uart =
        Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200).unwrap_or_else(|_| panic!("uart"));
    writeln!(uart, "\r\nK210 DSP TEST cpu={}\r", clocks.cpu().0).unwrap();
    // SAFETY: this is the only reference; .dma is reserved, uncached, NOLOAD RAM.
    let workspace = unsafe { &mut *core::ptr::addr_of_mut!(WORKSPACE) };
    let mut dma = Dma::new(p.DMAC, workspace, &clocks).unwrap();
    let mut fft = Fft::new(p.FFT, &clocks);
    let mut input = [Complex::default(); 512];
    let mut output = [Complex::default(); 512];
    let mut inverse = [Complex::default(); 512];
    for n in [64, 128, 256, 512] {
        input.fill(Complex::default());
        input[0] = Complex::new(1024, 0);
        fft.transform(&mut dma, &input[..n], &mut output[..n], Config::forward())
            .unwrap();
        writeln!(
            uart,
            "FFT n={} first={:?} last={:?}\r",
            n,
            output[0],
            output[n - 1]
        )
        .unwrap();
        assert!(output[..n]
            .iter()
            .all(|v| (i32::from(v.re) - 1024).abs() <= 2 && v.im.abs() <= 2));
        fft.transform(&mut dma, &output[..n], &mut inverse[..n], Config::inverse())
            .unwrap();
        assert!((i32::from(inverse[0].re) - 1024).abs() <= 3);
        assert!(inverse[1..n]
            .iter()
            .all(|v| v.re.abs() <= 3 && v.im.abs() <= 3));
        writeln!(uart, "PASS FFT {}-point impulse and inverse\r", n).unwrap();
        for (i, sample) in input[..n].iter_mut().enumerate() {
            *sample = match i % 4 {
                0 => Complex::new(16, 0),
                1 => Complex::new(0, 16),
                2 => Complex::new(-16, 0),
                _ => Complex::new(0, -16),
            };
        }
        fft.transform(&mut dma, &input[..n], &mut output[..n], Config::forward())
            .unwrap();
        let (bin, peak) = output[..n]
            .iter()
            .enumerate()
            .max_by_key(|(_, c)| i32::from(c.re).abs() + i32::from(c.im).abs())
            .unwrap();
        writeln!(uart, "FFT tone n={} peak={} value={:?}\r", n, bin, peak).unwrap();
        assert_eq!(bin, n / 4);
        assert!((i32::from(peak.re) - (n * 16) as i32).abs() <= 3);
        assert!(i32::from(peak.im).abs() <= 3);
    }
    let mut apu = Apu::new(p.APU, p.I2S0, &clocks);
    apu.set_gain(768).unwrap();
    apu.select_direction(7).unwrap();
    apu.set_decimation(2, 3, 16).unwrap();
    apu.set_delays(7, [0, 1, 2, 3, 4, 5, 6, 63]).unwrap();
    assert_eq!(apu.channel_config() & 0x7fff00, (768 << 12) | (7 << 8));
    assert_eq!(apu.decimation_config(), 0x1021);
    assert_eq!(apu.delay_config(7).unwrap(), [0x03020100, 0x3f060504]);
    apu.set_fft(Some(0x1ff)).unwrap();
    assert_ne!(apu.channel_config() & (1 << 24), 0);
    apu.set_fft(None).unwrap();
    assert_eq!(apu.channel_config() & (1 << 24), 0);
    apu.stop();
    writeln!(
        uart,
        "PASS APU gain, direction, delays, decimation and internal FFT selection\r"
    )
    .unwrap();
    let _mic = MaixDockMic::new(&io).unwrap();
    let rate = apu.configure_receiver(16_000, 1).unwrap();
    apu.set_decimation(1, 1, 16).unwrap();
    apu.set_gain(1024).unwrap();
    apu.reset_paths();
    apu.clear_ready(Status {
        directions_ready: true,
        voice_ready: true,
    });
    let mut samples = [0i16; 512];
    dma.set_timeout_us(500_000).unwrap();
    apu.start_voice(1);
    for block in 0..3 {
        apu.read_voice(&mut dma, &mut samples).unwrap();
        let min = *samples.iter().min().unwrap();
        let max = *samples.iter().max().unwrap();
        writeln!(
            uart,
            "APU microphone block={} rate={} min={} max={}\r",
            block, rate.0, min, max
        )
        .unwrap();
    }
    apu.stop();
    for (i, &sample) in samples.iter().enumerate() {
        input[i] = Complex::new(sample, 0);
    }
    fft.transform(
        &mut dma,
        &input,
        &mut output,
        Config {
            shift_mask: 0x1ff,
            ..Config::forward()
        },
    )
    .unwrap();
    writeln!(
        uart,
        "PASS APU microphone capture and 512-point audio FFT\r"
    )
    .unwrap();
    apu.reset_paths();
    apu.clear_ready(Status {
        directions_ready: true,
        voice_ready: true,
    });
    apu.start_search(1);
    let mut directions = [[0i16; 512]; 16];
    apu.read_directions(&mut dma, &mut directions).unwrap();
    apu.stop();
    writeln!(
        uart,
        "PASS APU sixteen direction sample blocks first={} last={}\r",
        directions[0][0], directions[15][511]
    )
    .unwrap();
    writeln!(uart, "READY echo: DSP test complete\r").unwrap();
    loop {
        if let Ok(b) = embedded_hal_nb::serial::Read::read(&mut uart) {
            nb::block!(embedded_hal_nb::serial::Write::write(&mut uart, b)).unwrap();
        }
    }
}
