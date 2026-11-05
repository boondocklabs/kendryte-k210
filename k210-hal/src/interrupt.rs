//! Machine interrupt controls and the K210 PLIC. No global callback registry.
//! Applications own trap entry/dispatch and must synchronize shared ISR state.
use crate::pac;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source(u8);
impl Source {
    pub const fn new(id: u8) -> Result<Self, Error> {
        if id >= 1 && id <= 65 {
            Ok(Self(id))
        } else {
            Err(Error::Source)
        }
    }
    pub const fn id(self) -> u8 {
        self.0
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Source,
    Priority,
    Hart,
    UnexpectedClaim(u32),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Machine {
    Software = 3,
    Timer = 7,
    External = 11,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    Software,
    Timer,
    External,
    OtherInterrupt(usize),
    Exception(usize),
}
pub fn decode_cause(raw: usize) -> Cause {
    let interrupt = 1usize << (usize::BITS - 1);
    if raw & interrupt == 0 {
        return Cause::Exception(raw);
    }
    match raw & !interrupt {
        3 => Cause::Software,
        7 => Cause::Timer,
        11 => Cause::External,
        n => Cause::OtherInterrupt(n),
    }
}
/// Returns the executing hart. Host builds are for type/numerical tests only.
pub fn hart() -> usize {
    #[cfg(target_arch = "riscv64")]
    {
        let value;
        unsafe {
            core::arch::asm!("csrr {}, mhartid",out(reg)value,options(nomem,nostack));
        }
        value
    }
    #[cfg(not(target_arch = "riscv64"))]
    {
        0
    }
}
/// Mask local machine interrupts while running a closure, restoring prior MIE.
/// This is not a multicore lock, and does not permit aliasing ISR-owned data.
pub fn free<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            if self.0 {
                #[cfg(target_arch = "riscv64")]
                unsafe {
                    core::arch::asm!("csrsi mstatus, 8", options(nostack));
                }
            }
        }
    }
    let previous: usize;
    #[cfg(target_arch = "riscv64")]
    unsafe {
        core::arch::asm!("csrrci {}, mstatus, 8",out(reg)previous,options(nostack));
    }
    #[cfg(not(target_arch = "riscv64"))]
    {
        previous = 0usize;
    }
    let _restore = Restore(previous & 8 != 0);
    f()
}
/// Install a direct-mode trap entry for the current hart, with interrupts masked.
/// # Safety
/// Entry must be four-byte aligned, preserve interrupted state, dispatch/acknowledge enabled sources,
/// handle exceptions without blindly retrying them, and return using mret.
/// Shared ISR state must be initialized and remain valid before enabling MIE.
pub unsafe fn set_vector(entry: unsafe extern "C" fn()) {
    assert_eq!(entry as usize & 3, 0, "direct trap alignment");
    #[cfg(target_arch = "riscv64")]
    unsafe {
        core::arch::asm!("csrw mtvec, {}",in(reg)entry as usize,options(nostack));
    }
    #[cfg(not(target_arch = "riscv64"))]
    let _ = entry;
}
/// Enable a local machine interrupt class.
/// # Safety
/// A valid trap entry and synchronized, initialized handler state must exist.
pub unsafe fn enable(kind: Machine) {
    #[cfg(target_arch = "riscv64")]
    unsafe {
        core::arch::asm!("csrs mie, {}",in(reg)1usize << kind as usize,options(nostack));
    }
    #[cfg(not(target_arch = "riscv64"))]
    let _ = kind;
}
pub fn disable(kind: Machine) {
    #[cfg(target_arch = "riscv64")]
    unsafe {
        core::arch::asm!("csrc mie, {}",in(reg)1usize << kind as usize,options(nostack));
    }
    #[cfg(not(target_arch = "riscv64"))]
    let _ = kind;
}
/// Enable local global machine interrupt delivery.
/// # Safety
/// Every enabled source must have a valid handler and synchronized state. Do
/// not hold references that its handler could alias. Nesting is not automatic.
pub unsafe fn enable_global() {
    #[cfg(target_arch = "riscv64")]
    unsafe {
        core::arch::asm!("csrsi mstatus, 8", options(nostack));
    }
}
pub fn disable_global() {
    #[cfg(target_arch = "riscv64")]
    unsafe {
        core::arch::asm!("csrci mstatus, 8", options(nostack));
    }
}

/// Exclusive PLIC owner, restricted to hart 0. Construct before releasing hart 1;
/// keep external interrupt delivery disabled on hart 1.
/// Construction masks both contexts and resets priorities/thresholds. Enabling
/// PLIC sources does not enable CPU interrupt delivery or install a trap entry.
pub struct Plic {
    regs: pac::PLIC,
    _hart0: core::marker::PhantomData<*mut ()>,
}
impl Plic {
    pub fn new(regs: pac::PLIC) -> Result<Self, Error> {
        if hart() != 0 {
            return Err(Error::Hart);
        }
        for target in 0..2 {
            for i in 0..3 {
                unsafe {
                    regs.target_enables[target].enable[i].write(|w| w.bits(0));
                }
            }
        }
        for i in 1..=65 {
            unsafe {
                regs.priority[i].write(|w| w.bits(0));
            }
        }
        for target in 0..2 {
            unsafe {
                regs.targets[target].threshold.write(|w| w.bits(0));
            }
        }
        Ok(Self {
            regs,
            _hart0: core::marker::PhantomData,
        })
    }
    pub fn set_priority(&mut self, source: Source, priority: u8) -> Result<(), Error> {
        if priority > 7 {
            return Err(Error::Priority);
        }
        unsafe {
            self.regs.priority[source.0 as usize].write(|w| w.bits(u32::from(priority)));
        }
        Ok(())
    }
    pub fn set_threshold(&mut self, threshold: u8) -> Result<(), Error> {
        if threshold > 7 {
            return Err(Error::Priority);
        }
        unsafe {
            self.regs.targets[0]
                .threshold
                .write(|w| w.bits(u32::from(threshold)));
        }
        Ok(())
    }
    pub fn enable(&mut self, source: Source) {
        let (word, bit) = location(source);
        unsafe {
            self.regs.target_enables[0].enable[word].modify(|r, w| w.bits(r.bits() | bit));
        }
    }
    pub fn disable(&mut self, source: Source) {
        let (word, bit) = location(source);
        unsafe {
            self.regs.target_enables[0].enable[word].modify(|r, w| w.bits(r.bits() & !bit));
        }
    }
    pub fn is_pending(&self, source: Source) -> bool {
        let (word, bit) = location(source);
        self.regs.pending[word].read().bits() & bit != 0
    }
    /// Claim the highest-priority eligible source. Clear the peripheral's status
    /// before dropping/completing the claim; completion is automatic on drop.
    pub fn claim(&mut self) -> Result<Option<Claim<'_>>, Error> {
        let id = self.regs.targets[0].claim.read().bits();
        if id == 0 {
            return Ok(None);
        }
        if !(1..=65).contains(&id) {
            unsafe {
                self.regs.targets[0].claim.write(|w| w.bits(id));
            }
            return Err(Error::UnexpectedClaim(id));
        }
        Ok(Some(Claim {
            plic: self,
            source: Source(id as u8),
        }))
    }
}
impl Drop for Plic {
    fn drop(&mut self) {
        disable(Machine::External);
        for i in 0..3 {
            unsafe {
                self.regs.target_enables[0].enable[i].write(|w| w.bits(0));
            }
        }
    }
}
pub struct Claim<'a> {
    plic: &'a mut Plic,
    source: Source,
}
impl Claim<'_> {
    pub fn source(&self) -> Source {
        self.source
    }
    pub fn complete(self) {
        drop(self);
    }
}
impl Drop for Claim<'_> {
    fn drop(&mut self) {
        crate::dma::fence();
        unsafe {
            self.plic.regs.targets[0]
                .claim
                .write(|w| w.bits(u32::from(self.source.0)));
        }
    }
}
fn location(source: Source) -> (usize, u32) {
    (source.0 as usize / 32, 1u32 << (source.0 % 32))
}

/// Type-level proof that an application routes an interrupt to handler `H`.
///
/// Drivers consume this token when entering interrupt-driven mode. It does not
/// install a trap vector, unmask an interrupt class, or configure the PLIC.
///
/// # Safety
/// An implementation must ensure the application's non-nesting trap dispatcher
/// calls `H` for its hardware source, then completes the PLIC claim, for the
/// entire lifetime of the driver. Handler state and the trap vector must be
/// installed before allowing delivery of that source. The application's unsafe runtime
/// setup remains responsible for preserving interrupted register state.
#[cfg(feature = "async")]
pub unsafe trait Binding<H> {}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_boundaries_and_mcause_are_not_pac_enum_discriminants() {
        assert!(Source::new(0).is_err());
        assert!(Source::new(66).is_err());
        assert_eq!(location(Source::new(32).unwrap()), (1, 1));
        assert_eq!(location(Source::new(65).unwrap()), (2, 2));
        let high = 1usize << (usize::BITS - 1);
        assert_eq!(decode_cause(high | 11), Cause::External);
        assert_eq!(decode_cause(high | 7), Cause::Timer);
        assert_eq!(decode_cause(high | 3), Cause::Software);
        assert_eq!(decode_cause(2), Cause::Exception(2));
        assert_eq!(decode_cause(high | 9), Cause::OtherInterrupt(9));
    }
}
