//! Per-firmware heap for Burn Flex detector-head operations.
use linked_list_allocator::LockedHeap;

const SIZE: usize = 512 * 1024;
#[repr(align(16))]
struct Memory([u8; SIZE]);
static mut MEMORY: Memory = Memory([0; SIZE]);

#[global_allocator]
static ALLOCATOR: LockedHeap = LockedHeap::empty();

pub fn init() {
    // SAFETY: startup parks hart 1; initialize once before inference begins.
    unsafe {
        ALLOCATOR
            .lock()
            .init(core::ptr::addr_of_mut!(MEMORY.0).cast::<u8>(), SIZE);
    }
}
