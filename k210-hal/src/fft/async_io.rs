use super::{control, pack, unpack, Complex, Config, Error, Fft};
use crate::{delay::Delay, dma::AsyncDma, mode::Async};
use core::marker::PhantomData;

impl<'c> Fft<'c> {
    /// Convert to DMA-interrupt-driven transforms. Bind the AsyncDma owner's
    /// PLIC sources 27/28; the FFT peripheral interrupt remains masked.
    pub fn into_async(self) -> Fft<'c, Async> {
        Fft {
            regs: self.regs,
            clocks: self.clocks,
            _mode: PhantomData,
        }
    }
}
impl Fft<'_, Async> {
    /// Transform 64/128/256/512 complex samples through permanent DMA staging.
    /// Caller buffers may be cached. A pending transform does not expose output
    /// until completion. Cancellation resets DMA and FFT; the next transform
    /// also quiesces a forgotten operation before touching staging memory.
    pub async fn transform(
        &mut self,
        dma: &mut AsyncDma<'_>,
        input: &[Complex],
        output: &mut [Complex],
        config: Config,
    ) -> Result<(), Error> {
        let control = control(input.len(), output.len(), config)?;
        dma.cancel();
        self.clocks.enable_fft(&mut Delay::new(self.clocks));
        for (index, pair) in input.chunks_exact(2).enumerate() {
            // SAFETY: the controller is quiescent and the static uncached
            // workspace holds all 256 packed pairs exclusively.
            unsafe {
                dma.workspace()
                    .input
                    .as_mut_ptr()
                    .add(index)
                    .cast::<u64>()
                    .write_volatile(pack(pair[0], pair[1]));
            }
        }
        unsafe {
            self.regs.interruptmask.write(|w| w.bits(1));
            self.regs.intr_clear.write(|w| w.bits(1));
            self.regs.ctrl.write(|w| w.bits(control));
        }
        crate::dma::fence();
        let guard = Reset(self);
        dma.exchange_fft(input.len() / 2)
            .await
            .map_err(Error::Dma)?;
        for (index, pair) in output.chunks_exact_mut(2).enumerate() {
            // SAFETY: RX DMA has completed and the controller is quiescent.
            let word = unsafe {
                dma.workspace()
                    .output
                    .as_ptr()
                    .add(index)
                    .cast::<u64>()
                    .read_volatile()
            };
            pair.copy_from_slice(&unpack(word));
        }
        drop(guard);
        Ok(())
    }
}
struct Reset<'a, 'c>(&'a mut Fft<'c, Async>);
impl Drop for Reset<'_, '_> {
    fn drop(&mut self) {
        // Inner DMA future's guard quiesces the controller first, including on
        // cancellation. Only a bounded 10 us hardware-reset delay blocks here.
        self.0.clocks.enable_fft(&mut Delay::new(self.0.clocks));
    }
}
