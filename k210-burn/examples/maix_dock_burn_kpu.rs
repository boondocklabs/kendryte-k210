//! Burn Flex and KPU routing example for the Maix Dock.
#![cfg_attr(target_arch = "riscv64", no_std)]
#![cfg_attr(target_arch = "riscv64", no_main)]

#[cfg(target_arch = "riscv64")]
extern crate alloc;

// One inference only: a bump allocator keeps this example self-contained.
#[cfg(target_arch = "riscv64")]
mod heap {
    use core::alloc::{GlobalAlloc, Layout};
    use core::ptr::null_mut;
    use core::sync::atomic::{AtomicUsize, Ordering};

    const CAPACITY: usize = 512 * 1024;
    static mut MEMORY: [u8; CAPACITY] = [0; CAPACITY];
    static NEXT: AtomicUsize = AtomicUsize::new(0);

    pub struct Bump;

    unsafe impl GlobalAlloc for Bump {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let base = core::ptr::addr_of_mut!(MEMORY) as usize;
            let mut next = NEXT.load(Ordering::Relaxed);
            loop {
                let aligned = match base
                    .checked_add(next)
                    .and_then(|p| p.checked_add(layout.align() - 1))
                {
                    Some(p) => p & !(layout.align() - 1),
                    None => return null_mut(),
                };
                let end = match aligned
                    .checked_sub(base)
                    .and_then(|p| p.checked_add(layout.size()))
                {
                    Some(p) if p <= CAPACITY => p,
                    _ => return null_mut(),
                };
                match NEXT.compare_exchange_weak(next, end, Ordering::Relaxed, Ordering::Relaxed) {
                    Ok(_) => return aligned as *mut u8,
                    Err(current) => next = current,
                }
            }
        }

        unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {}
    }

    #[global_allocator]
    static ALLOCATOR: Bump = Bump;
}

#[cfg(not(target_arch = "riscv64"))]
fn main() {
    panic!("build for riscv64imac-unknown-none-elf");
}

#[cfg(target_arch = "riscv64")]
#[path = "../../k210-hal/examples/support/startup.rs"]
mod startup;

#[cfg(target_arch = "riscv64")]
#[link_section = ".dma.kpu"]
static mut KPU_WORKSPACE: kendryte_k210::kpu::Workspace = kendryte_k210::kpu::Workspace::new();

#[cfg(target_arch = "riscv64")]
#[no_mangle]
extern "C" fn rust_main() -> ! {
    use burn::tensor::{ops::ConvOptions, Device, Tensor, TensorData};
    use core::fmt::Write;
    use kendryte_k210::{
        clock::{Clocks, Hertz},
        delay::Delay,
        io::Io,
        kpu::Kpu,
        pac,
        serial::Serial,
    };

    use k210_burn::{Route, Router};
    let p = pac::Peripherals::take().unwrap();
    p.SYSCTL.pll1.modify(|r, w| unsafe {
        w.bits((r.bits() | (1 << 23) | (1 << 25) | (1 << 21)) & !(1 << 20))
    });
    let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap();
    let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
    let mut uart = Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200)
        .unwrap_or_else(|_| panic!("UART initialization"));
    let mut delay = Delay::new(&clocks);
    writeln!(uart, "\r\nBURN FLEX + KPU TEST\r").unwrap();
    let workspace = unsafe { &mut *core::ptr::addr_of_mut!(KPU_WORKSPACE) };
    let mut kpu = Kpu::new(p.KPU, workspace, &clocks, &mut delay).unwrap();

    let device = Device::flex();
    let input = Tensor::<4>::from_data(
        TensorData::new(
            (1..=64).map(|v| v as f32).collect::<alloc::vec::Vec<_>>(),
            [1, 1, 8, 8],
        ),
        &device,
    );
    let weight =
        Tensor::<4>::from_data(TensorData::new(alloc::vec![2.0f32], [1, 1, 1, 1]), &device);
    let options = ConvOptions::new([1, 1], [0, 0], [1, 1], 1);
    let mut router = Router::new(&mut kpu);
    let (result, route) = router
        .conv2d(input.clone(), weight, None, options.clone())
        .unwrap();
    assert_eq!(route, Route::Kpu);
    writeln!(uart, "PASS Burn Conv2d routed to KPU\r").unwrap();
    let result = result + 1.0;
    let result = result.into_data().try_to_vec::<f32>().unwrap();
    assert_eq!(result.len(), 64);
    for (i, value) in result.iter().enumerate() {
        assert_eq!(*value, ((i + 1) * 2 + 1) as f32);
    }
    writeln!(uart, "PASS Burn Flex CPU add after KPU convolution\r").unwrap();

    let center_tap = Tensor::<4>::from_data(
        TensorData::new(
            alloc::vec![0.0f32, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0],
            [1, 1, 3, 3],
        ),
        &device,
    );
    let same_padding = ConvOptions::new([1, 1], [1, 1], [1, 1], 1);
    let (spatial, route) = router
        .conv2d(input.clone(), center_tap, None, same_padding)
        .unwrap();
    assert_eq!(route, Route::Kpu);
    let spatial = spatial.into_data().try_to_vec::<f32>().unwrap();
    assert_eq!(spatial.len(), 64);
    for (i, value) in spatial.iter().enumerate() {
        assert_eq!(*value, (i + 1) as f32);
    }
    writeln!(uart, "PASS Burn 3x3 Conv2d routed to KPU\r").unwrap();

    let fractional_weight =
        Tensor::<4>::from_data(TensorData::new(alloc::vec![0.5f32], [1, 1, 1, 1]), &device);
    let (fallback, route) = router
        .conv2d(input, fractional_weight, None, options)
        .unwrap();
    assert_eq!(route, Route::Flex);
    let fallback = fallback.into_data().try_to_vec::<f32>().unwrap();
    assert_eq!(fallback.len(), 64);
    for (i, value) in fallback.iter().enumerate() {
        assert_eq!(*value, (i + 1) as f32 * 0.5);
    }
    writeln!(uart, "PASS Burn Conv2d routed to Flex\r").unwrap();
    loop {
        core::hint::spin_loop();
    }
}
