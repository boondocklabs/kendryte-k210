//! Compare a pretrained INT8 UltraFace stride-two depthwise layer with LiteRT.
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
#[link_section = ".dma.kpu"]
static mut WORKSPACE: kendryte_k210::kpu::Workspace = kendryte_k210::kpu::Workspace::new();
#[cfg(target_arch = "riscv64")]
static mut OUTPUT: [u8; 32 * 32 * 32] = [0; 32 * 32 * 32];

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

    let input = include_bytes!("../models/ultraface/fixtures/ultraface_op6_input.bin");
    let expected = include_bytes!("../models/ultraface/fixtures/ultraface_op6_output.bin");
    let weights = include_bytes!("../models/ultraface/fixtures/ultraface_op6_weights.bin");
    let packed_bn = include_bytes!("../models/ultraface/fixtures/ultraface_op6_batchnorm.bin");
    let p = pac::Peripherals::take().unwrap();
    let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000))
        .unwrap()
        .with_kpu_pll_390mhz()
        .unwrap();
    let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
    let mut uart = Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200)
        .unwrap_or_else(|_| panic!("UART setup failed"));
    let mut delay = Delay::new(&clocks);
    let mut kpu = Kpu::new(
        p.KPU,
        unsafe { &mut *core::ptr::addr_of_mut!(WORKSPACE) },
        &clocks,
        &mut delay,
    )
    .unwrap();
    writeln!(uart, "ULTRAFACE STRIDE START KPU={}\r", kpu.frequency().0).unwrap();
    let source = Tensor::new(0, 64, 64, 32).unwrap();
    let conv = Conv2d::new(source, 0x40000, 32, Kernel::Depthwise3x3, Pool::None).unwrap();
    let mut bn = [BatchNorm::identity(); 32];
    for (channel, item) in bn.iter_mut().enumerate() {
        let at = channel * 12;
        *item = BatchNorm {
            multiplier: i32::from_le_bytes(packed_bn[at..at + 4].try_into().unwrap()),
            add: i32::from_le_bytes(packed_bn[at + 4..at + 8].try_into().unwrap()),
            shift: packed_bn[at + 8],
        };
    }
    kpu.upload(source, input).unwrap();
    kpu.convolve(
        conv,
        weights,
        &bn,
        &Activation::requantize_i8(-128, 0, 255, 16).unwrap(),
        Quantization::from_tflite_i8(-128, 0, Kernel::Depthwise3x3),
    )
    .unwrap();
    let actual = unsafe { &mut *core::ptr::addr_of_mut!(OUTPUT) };
    kpu.download_sample_top_left2(conv.output(), actual)
        .unwrap();
    let mut exact = 0usize;
    let mut within_one = 0usize;
    let mut maximum = 0u8;
    let mut error_sum = 0usize;
    for (&value, &reference) in actual.iter().zip(expected) {
        let error = value.abs_diff(reference);
        exact += usize::from(error == 0);
        within_one += usize::from(error <= 1);
        maximum = maximum.max(error);
        error_sum += usize::from(error);
    }
    writeln!(
        uart,
        "ULTRAFACE STRIDE exact={} within_one={} max={} sum={} total={}\r",
        exact,
        within_one,
        maximum,
        error_sum,
        expected.len()
    )
    .unwrap();
    writeln!(uart, "ULTRAFACE STRIDE END\r").unwrap();
    loop {
        core::hint::spin_loop();
    }
}
