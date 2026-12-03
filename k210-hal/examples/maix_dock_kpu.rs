//! Numerical KPU checks in SRAM; no model file or flash writes required.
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
#[link_section = ".dma.kpu"]
static mut WORKSPACE: kendryte_k210::kpu::Workspace = kendryte_k210::kpu::Workspace::new();
#[cfg(target_arch = "riscv64")]
#[no_mangle]
extern "C" fn rust_main() -> ! {
    use core::fmt::Write;
    use kendryte_k210::{
        clock::{Clocks, Hertz},
        delay::Delay,
        io::Io,
        kpu::{Activation, BatchNorm, Conv2d, Kernel, Kpu, Pool, Quantization, Tensor},
        pac,
        serial::Serial,
    };
    let p = pac::Peripherals::take().unwrap();
    // SRAM loader does not guarantee PLL1 is running. Use 26 MHz bypass for this
    // test only, before freezing clocks. The HAL never reprograms PLL1 itself.
    p.SYSCTL.pll1.modify(|r, w| unsafe {
        w.bits((r.bits() | (1 << 23) | (1 << 25) | (1 << 21)) & !(1 << 20))
    });
    let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap();
    let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
    let mut uart =
        Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200).unwrap_or_else(|_| panic!("uart"));
    let mut delay = Delay::new(&clocks);
    writeln!(uart, "\r\nK210 KPU TEST cpu={}\r", clocks.cpu().0).unwrap();
    // SAFETY: startup parks hart 1. Workspace is reserved uncached memory,
    // permanently handed to the accelerator; no other alias is accessed.
    let workspace = unsafe { &mut *core::ptr::addr_of_mut!(WORKSPACE) };
    let mut kpu = Kpu::new(p.KPU, workspace, &clocks, &mut delay).unwrap_or_else(|e| {
        writeln!(uart, "FAIL: KPU init {:?}\r", e).unwrap();
        panic!("KPU");
    });
    writeln!(uart, "KPU clock={}\r", kpu.frequency().0).unwrap();
    macro_rules! check_eq {
        ($a:expr,$b:expr) => {{
            let actual = &$a;
            let expected = &$b;
            if actual != expected {
                writeln!(
                    uart,
                    "FAIL: KPU mismatch line={} actual={:?} expected={:?}\r",
                    line!(),
                    actual,
                    expected
                )
                .unwrap();
                panic!("KPU numerical mismatch");
            }
        }};
    }
    let mut input = [0u8; 2048];
    let mut output = [0u8; 2048];
    for width in [8, 16, 17, 32, 33, 65] {
        let t = Tensor::new(0, width, 4, 5).unwrap();
        let n = t.elements();
        for (i, v) in input[..n].iter_mut().enumerate() {
            *v = (i.wrapping_mul(37) % 251) as u8;
        }
        kpu.upload(t, &input[..n]).unwrap();
        kpu.download(t, &mut output[..n]).unwrap();
        check_eq!(input[..n], output[..n]);
    }
    writeln!(
        uart,
        "PASS KPU tensor layout widths=8,16,17,32,33,65 channels=5\r"
    )
    .unwrap();
    let t = Tensor::new(0, 8, 8, 1).unwrap();
    for (i, v) in input[..64].iter_mut().enumerate() {
        *v = (i + 1) as u8;
    }
    kpu.upload(t, &input[..64]).unwrap();
    let bn = [BatchNorm::identity(); 2];
    let activation = Activation::relu();
    let c = Conv2d::new(t, 0x10000, 1, Kernel::Pointwise, Pool::None).unwrap();
    writeln!(uart, "KPU launching identity\r").unwrap();
    kpu.convolve(c, &[1], &bn[..1], &activation, Quantization::default())
        .unwrap_or_else(|e| {
            writeln!(uart, "FAIL: KPU identity {:?}\r", e).unwrap();
            panic!("KPU");
        });
    kpu.download(c.output(), &mut output[..64]).unwrap();
    writeln!(uart, "KPU identity first={:?}\r", &output[..16]).unwrap();
    if input[..64] != output[..64] {
        writeln!(uart, "FAIL: KPU identity mismatch\r").unwrap();
        panic!("KPU");
    }
    writeln!(uart, "PASS KPU pointwise identity 64 pixels\r").unwrap();
    let c = Conv2d::new(t, 0x10000, 2, Kernel::Pointwise, Pool::None).unwrap();
    kpu.convolve(c, &[2, 3], &bn, &activation, Quantization::default())
        .unwrap();
    kpu.download(c.output(), &mut output[..128]).unwrap();
    for i in 0..64 {
        check_eq!(output[i], input[i] * 2);
        check_eq!(output[64 + i], input[i] * 3);
    }
    writeln!(uart, "PASS KPU pointwise two-channel multiply\r").unwrap();
    let c = Conv2d::new(t, 0x10000, 1, Kernel::Spatial3x3, Pool::None).unwrap();
    kpu.convolve(
        c,
        &[0, 0, 0, 0, 1, 0, 0, 0, 0],
        &bn[..1],
        &activation,
        Quantization::default(),
    )
    .unwrap();
    kpu.download(c.output(), &mut output[..64]).unwrap();
    check_eq!(input[..64], output[..64]);
    writeln!(uart, "PASS KPU spatial 3x3 center tap\r").unwrap();
    let c = Conv2d::new(t, 0x10000, 1, Kernel::Pointwise, Pool::Max2).unwrap();
    kpu.convolve(c, &[1], &bn[..1], &activation, Quantization::default())
        .unwrap();
    kpu.download(c.output(), &mut output[..16]).unwrap();
    for y in 0..4 {
        for x in 0..4 {
            check_eq!(output[y * 4 + x], input[(y * 2 + 1) * 8 + x * 2 + 1]);
        }
    }
    writeln!(uart, "PASS KPU max-pool 2x2\r").unwrap();
    for (pool, dx) in [(Pool::SampleTopLeft2, 0), (Pool::SampleTopRight2, 1)] {
        let c = Conv2d::new(t, 0x10000, 1, Kernel::Pointwise, pool).unwrap();
        kpu.convolve(c, &[1], &bn[..1], &activation, Quantization::default())
            .unwrap();
        kpu.download(c.output(), &mut output[..16]).unwrap();
        for y in 0..4 {
            for x in 0..4 {
                check_eq!(output[y * 4 + x], input[(y * 2) * 8 + x * 2 + dx]);
            }
        }
    }
    writeln!(uart, "PASS KPU 2x2 left/right sampling\r").unwrap();
    for width in [8, 17, 33, 72] {
        writeln!(uart, "KPU testing channel packing width={}\r", width).unwrap();
        let t = Tensor::new(0, width, 4, 2).unwrap();
        let n = t.elements();
        let plane = n / 2;
        for (i, v) in input[..n].iter_mut().enumerate() {
            *v = (i % 64) as u8;
        }
        kpu.upload(t, &input[..n]).unwrap();
        let c = Conv2d::new(t, 0x10000, 2, Kernel::Pointwise, Pool::None).unwrap();
        kpu.convolve(c, &[1, 0, 0, 2], &bn, &activation, Quantization::default())
            .unwrap_or_else(|e| {
                writeln!(uart, "FAIL: KPU width={} error={:?}\r", width, e).unwrap();
                panic!("KPU");
            });
        kpu.download(c.output(), &mut output[..n]).unwrap();
        for i in 0..plane {
            check_eq!(output[i], input[i]);
            check_eq!(output[plane + i], input[plane + i] * 2);
        }
    }
    writeln!(
        uart,
        "PASS KPU convolution channel packing widths=8,17,33,72\r"
    )
    .unwrap();
    let t = Tensor::new(0, 8, 8, 1).unwrap();
    for (i, v) in input[..64].iter_mut().enumerate() {
        *v = (i % 8) as u8;
    }
    kpu.upload(t, &input[..64]).unwrap();
    let c = Conv2d::new(t, 0x10000, 1, Kernel::Spatial3x3, Pool::None).unwrap();
    kpu.convolve(c, &[1; 9], &bn[..1], &activation, Quantization::default())
        .unwrap();
    kpu.download(c.output(), &mut output[..64]).unwrap();
    for y in 0usize..8 {
        for x in 0usize..8 {
            let mut sum = 0u8;
            for yy in y.saturating_sub(1usize)..=(y + 1).min(7) {
                for xx in x.saturating_sub(1usize)..=(x + 1).min(7) {
                    sum += input[yy * 8 + xx];
                }
            }
            check_eq!(output[y * 8 + x], sum);
        }
    }
    writeln!(uart, "PASS KPU 3x3 sum and zero padding\r").unwrap();
    for i in 0..64 {
        input[64 + i] = input[i] + 1;
    }
    let t2 = Tensor::new(0, 8, 8, 2).unwrap();
    kpu.upload(t2, &input[..128]).unwrap();
    let c = Conv2d::new(t2, 0x10000, 2, Kernel::Depthwise3x3, Pool::None).unwrap();
    let mut weights = [0u8; 18];
    weights[..9].fill(1);
    weights[13] = 2;
    kpu.convolve(c, &weights, &bn, &activation, Quantization::default())
        .unwrap();
    kpu.download(c.output(), &mut output[..128]).unwrap();
    for y in 0usize..8 {
        for x in 0usize..8 {
            let mut sum = 0u8;
            for yy in y.saturating_sub(1usize)..=(y + 1).min(7) {
                for xx in x.saturating_sub(1usize)..=(x + 1).min(7) {
                    sum += input[yy * 8 + xx];
                }
            }
            check_eq!(output[y * 8 + x], sum);
            check_eq!(output[64 + y * 8 + x], input[64 + y * 8 + x] * 2);
        }
    }
    writeln!(uart, "PASS KPU depthwise 3x3 two channels\r").unwrap();
    let c = Conv2d::new(t, 0x10000, 1, Kernel::Pointwise, Pool::None).unwrap();
    let signed_bn = [BatchNorm {
        multiplier: -1,
        add: 5,
        shift: 0,
    }];
    kpu.convolve(c, &[1], &signed_bn, &activation, Quantization::default())
        .unwrap();
    kpu.download(c.output(), &mut output[..64]).unwrap();
    for i in 0..64 {
        check_eq!(output[i], 5u8.saturating_sub(input[i]));
    }
    let q = Quantization {
        arg_w: -3,
        arg_x: -1,
        arg_add: 7,
        ..Quantization::default()
    };
    kpu.convolve(c, &[2], &bn[..1], &activation, q).unwrap();
    kpu.download(c.output(), &mut output[..64]).unwrap();
    for i in 0..64 {
        check_eq!(output[i], input[i] + 1);
    }
    kpu.convolve(c, &[255], &bn[..1], &activation, Quantization::default())
        .unwrap();
    kpu.download(c.output(), &mut output[..64]).unwrap();
    for i in 0..64 {
        check_eq!(output[i], if input[i] == 0 { 0 } else { 255 });
    }
    writeln!(
        uart,
        "PASS KPU signed batchnorm quantization and activation clamp\r"
    )
    .unwrap();
    for pool in [Pool::Average2, Pool::Max4, Pool::Average4] {
        let factor = if pool == Pool::Average2 { 2 } else { 4 };
        let c = Conv2d::new(t, 0x10000, 1, Kernel::Pointwise, pool).unwrap();
        kpu.convolve(c, &[1], &bn[..1], &activation, Quantization::default())
            .unwrap();
        let n = c.output().elements();
        kpu.download(c.output(), &mut output[..n]).unwrap();
        for y in 0..8 / factor {
            for x in 0..8 / factor {
                let expected = if pool == Pool::Max4 {
                    (x * factor + factor - 1) as u8
                } else {
                    (x * factor + factor / 2) as u8
                };
                // Average pooling rounds half values up on K210.
                check_eq!(output[y * (8 / factor) + x], expected);
            }
        }
    }
    writeln!(uart, "PASS KPU average and 4x4 pooling\r").unwrap();
    let t = Tensor::new(0, 32, 32, 1).unwrap();
    kpu.upload(t, &input[..1024]).unwrap();
    let c = Conv2d::new(t, 0x10000, 2, Kernel::Spatial3x3, Pool::None).unwrap();
    kpu.set_timeout_us(1).unwrap();
    check_eq!(
        kpu.convolve(c, &[1; 18], &bn, &activation, Quantization::default()),
        Err(kendryte_k210::kpu::Error::Timeout)
    );
    check_eq!(
        kpu.download(t, &mut output[..1024]),
        Err(kendryte_k210::kpu::Error::Faulted)
    );
    check_eq!(
        kpu.upload(t, &input[..1024]),
        Err(kendryte_k210::kpu::Error::Faulted)
    );
    writeln!(
        uart,
        "PASS KPU timeout poisons driver\r\nREADY echo: KPU numerical tests complete\r"
    )
    .unwrap();
    loop {
        if let Ok(b) = embedded_hal_nb::serial::Read::read(&mut uart) {
            nb::block!(embedded_hal_nb::serial::Write::write(&mut uart, b)).unwrap();
        }
    }
}
