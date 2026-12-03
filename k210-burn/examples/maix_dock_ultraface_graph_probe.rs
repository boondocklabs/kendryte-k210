//! Validate the complete trained UltraFace convolution graph on the board.
#![cfg_attr(target_arch = "riscv64", no_std)]
#![cfg_attr(target_arch = "riscv64", no_main)]

#[cfg(not(target_arch = "riscv64"))]
fn main() {
    panic!("build for riscv64imac-unknown-none-elf");
}

#[cfg(target_arch = "riscv64")]
#[path = "support/heap.rs"]
mod heap;
#[cfg(target_arch = "riscv64")]
#[path = "../../k210-hal/examples/support/startup.rs"]
mod startup;

#[cfg(target_arch = "riscv64")]
#[link_section = ".dma.kpu"]
static mut KPU_WORKSPACE: kendryte_k210::kpu::Workspace = kendryte_k210::kpu::Workspace::new();
#[cfg(target_arch = "riscv64")]
static mut ARENA: [u8; k210_burn::ultraface::ARENA_BYTES] = [0; k210_burn::ultraface::ARENA_BYTES];
#[cfg(target_arch = "riscv64")]
static mut SCRATCH: [u8; k210_burn::ultraface::SCRATCH_BYTES] =
    [0; k210_burn::ultraface::SCRATCH_BYTES];

#[cfg(target_arch = "riscv64")]
fn cycles() -> u64 {
    let value;
    unsafe {
        core::arch::asm!("rdcycle {}", out(reg) value, options(nomem, nostack));
    }
    value
}

#[cfg(target_arch = "riscv64")]
#[no_mangle]
extern "C" fn rust_main() -> ! {
    heap::init();
    use core::fmt::Write;
    use kendryte_k210::{
        clock::{Clocks, Hertz},
        delay::Delay,
        io::Io,
        kpu::Kpu,
        pac,
        serial::Serial,
    };

    use k210_burn::ultraface::{Detection, Runtime};
    let p = pac::Peripherals::take().unwrap();
    let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000))
        .unwrap()
        .with_kpu_pll_390mhz()
        .unwrap();
    let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
    let mut uart =
        Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200).unwrap_or_else(|_| panic!("uart"));
    let mut delay = Delay::new(&clocks);
    let mut kpu = Kpu::new(
        p.KPU,
        unsafe { &mut *core::ptr::addr_of_mut!(KPU_WORKSPACE) },
        &clocks,
        &mut delay,
    )
    .unwrap();
    let mut runtime = Runtime::new(unsafe { &mut *core::ptr::addr_of_mut!(ARENA) }, unsafe {
        &mut *core::ptr::addr_of_mut!(SCRATCH)
    })
    .unwrap();
    runtime.input_mut().copy_from_slice(include_bytes!(
        "../models/ultraface/fixtures/ultraface_couple_rgb128.bin"
    ));
    writeln!(uart, "ULTRAFACE GRAPH START KPU={}\r", kpu.frequency().0).unwrap();
    let started = cycles();
    let mut operation_cycles = [0u64; 38];
    match runtime.invoke_timed(
        &mut k210_burn::QuantizedKpu::new(&mut kpu),
        &mut operation_cycles,
    ) {
        Ok(()) => {}
        Err(error) => {
            writeln!(uart, "ULTRAFACE GRAPH FAIL {:?}\r", error).unwrap();
            loop {
                core::hint::spin_loop();
            }
        }
    }
    let inferred = cycles();
    for (id, expected) in [
        (
            133,
            &include_bytes!("../models/ultraface/fixtures/ultraface_head_133.bin")[..],
        ),
        (
            136,
            &include_bytes!("../models/ultraface/fixtures/ultraface_head_136.bin")[..],
        ),
        (
            142,
            &include_bytes!("../models/ultraface/fixtures/ultraface_head_142.bin")[..],
        ),
        (
            148,
            &include_bytes!("../models/ultraface/fixtures/ultraface_head_148.bin")[..],
        ),
        (
            151,
            &include_bytes!("../models/ultraface/fixtures/ultraface_head_151.bin")[..],
        ),
        (
            153,
            &include_bytes!("../models/ultraface/fixtures/ultraface_head_153.bin")[..],
        ),
    ] {
        let actual = runtime.head(id).unwrap();
        let mut within = 0;
        let mut max = 0;
        for (&a, &b) in actual.iter().zip(expected) {
            let error = a.abs_diff(b);
            within += usize::from(error <= 1);
            max = max.max(error);
        }
        writeln!(
            uart,
            "ULTRAFACE HEAD {} within1={} total={} max={}\r",
            id,
            within,
            actual.len(),
            max
        )
        .unwrap();
    }
    let mut faces = [Detection::EMPTY; 32];
    let count = runtime.decode(0.5, &mut faces).unwrap();
    writeln!(
        uart,
        "ULTRAFACE GRAPH infer_us={} faces={}\r",
        (inferred - started) * 1_000_000 / u64::from(clocks.cpu().0),
        count
    )
    .unwrap();
    for _ in 0..8 {
        let mut slowest = 0usize;
        for index in 1..operation_cycles.len() {
            if operation_cycles[index] > operation_cycles[slowest] {
                slowest = index;
            }
        }
        writeln!(
            uart,
            "ULTRAFACE OP {} us={}\r",
            k210_burn::ultraface::OPERATIONS[slowest].index,
            operation_cycles[slowest] * 1_000_000 / u64::from(clocks.cpu().0)
        )
        .unwrap();
        operation_cycles[slowest] = 0;
    }
    for face in &faces[..count] {
        writeln!(
            uart,
            "ULTRAFACE BOX x={} y={} w={} h={} score={}\r",
            (face.x1 * 1000.0) as u32,
            (face.y1 * 1000.0) as u32,
            ((face.x2 - face.x1) * 1000.0) as u32,
            ((face.y2 - face.y1) * 1000.0) as u32,
            (face.score * 1000.0) as u32
        )
        .unwrap();
    }
    writeln!(uart, "ULTRAFACE GRAPH END\r").unwrap();
    loop {
        core::hint::spin_loop();
    }
}
