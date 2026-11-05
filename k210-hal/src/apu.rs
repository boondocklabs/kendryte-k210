//! I2S0 audio processing unit: beamforming delays, FIR filters, gain, decimation,
//! optional internal FFT, and DMA reads of voice/direction sample blocks.
//!
//! The input is the I2S0 receiver. This driver owns I2S0 to prevent conflicting
//! reconfiguration; use `configure_receiver()` or `i2s0_mut()` before starting.
//! A single microphone can exercise audio processing; directional beamforming
//! requires an actual microphone array and appropriate per-direction delays.
use crate::{
    clock::{ClockError, Clocks, Hertz},
    dma::{self, Dma},
    io::{Io, PinError, Route},
    mode::{Blocking, Mode},
    pac,
};

pub const BLOCK_SAMPLES: usize = 512;
pub const DIRECTIONS: usize = 16;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Clock(ClockError),
    InvalidChannels,
    InvalidDirection,
    InvalidDelay,
    InvalidGain,
    InvalidDecimation,
    InvalidSampleShift,
    InvalidFftShift,
    Dma(dma::Error),
    /// A cancelled/failed read needs explicit recovery before another read.
    Faulted,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    DirectionPre,
    DirectionPost,
    VoicePre,
    VoicePost,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    pub directions_ready: bool,
    pub voice_ready: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Saturation {
    pub saturated: u16,
    pub total: u16,
}

/// Owns the APU and its I2S0 host. No pin routes or microphone clocks are
/// implicitly changed. Blocking mode polls readiness/DMA; Async mode awaits
/// I2S0/APU readiness and system DMA completion interrupts.
pub struct Apu<'c, M: Mode = Blocking> {
    _mode: core::marker::PhantomData<M>,
    #[cfg(feature = "async")]
    async_pending: bool,
    regs: pac::APU,
    i2s: pac::I2S0,
    _clocks: &'c Clocks,
}
impl<'c> Apu<'c> {
    pub fn new(regs: pac::APU, i2s: pac::I2S0, clocks: &'c Clocks) -> Self {
        clocks.enable_apu();
        let mut apu = Self {
            _mode: core::marker::PhantomData,
            #[cfg(feature = "async")]
            async_pending: false,
            regs,
            i2s,
            _clocks: clocks,
        };
        apu.stop();
        apu.reset_paths();
        // SAFETY: mask both APU interrupts and clear only defined W1C ready flags.
        unsafe {
            apu.regs.int_mask.write(|w| w.bits(3));
            apu.regs.int_stat.write(|w| w.bits(3));
        }
        apu.set_gain(1024).unwrap();
        apu.set_decimation(1, 1, 0).unwrap();
        apu.set_fft(None).unwrap();
        let mut taps = [0; 17];
        taps[8] = i16::MAX;
        for filter in [
            Filter::DirectionPre,
            Filter::DirectionPost,
            Filter::VoicePre,
            Filter::VoicePost,
        ] {
            apu.set_filter(filter, &taps);
        }
        for direction in 0..16 {
            apu.set_delays(direction, [0; 8]).unwrap();
        }
        apu
    }
}
impl<M: Mode> Apu<'_, M> {
    /// Configure a standard-I2S, 32-bit stereo receiver. Pair mask bits 0..3
    /// select RX0..RX3. Returns the actual rounded sample rate; PLL2 must be
    /// active (or explicitly bypassed by startup). Pin routing is separate.
    pub fn configure_receiver(&mut self, sample_rate: u32, pairs: u8) -> Result<Hertz, Error> {
        if pairs == 0 || pairs > 15 {
            return Err(Error::InvalidChannels);
        }
        self.stop();
        let actual = self
            ._clocks
            .configure_i2s0(sample_rate)
            .map_err(Error::Clock)?;
        let i = &self.i2s;
        // SAFETY: owned host, defined fields only; interrupt delivery remains masked.
        unsafe {
            i.irer.write(|w| w.bits(0));
            i.iter.write(|w| w.bits(0));
            i.cer.write(|w| w.bits(0));
            for (index, ch) in i.channel.iter().enumerate() {
                ch.rer.write(|w| w.bits(0));
                ch.ter.write(|w| w.bits(0));
                ch.imr.write(|w| w.bits(0x33));
                ch.rff.write(|w| w.bits(1));
                ch.rcr.write(|w| w.bits(5));
                ch.rfcr.write(|w| w.bits(0));
                let _ = ch.ror.read();
                ch.rer
                    .write(|w| w.bits(u32::from(pairs & (1 << index) != 0)));
            }
            i.rxffr.write(|w| w.bits(1));
            i.ccr
                .write(|w| w.bits((2 << 3) | (1 << 5) | (1 << 9) | (1 << 11)));
            i.ier.write(|w| w.bits(1));
            i.irer.write(|w| w.bits(1));
            i.cer.write(|w| w.bits(1));
        }
        dma::fence();
        Ok(actual)
    }

    /// Access the owned host to configure word width, channels and serial clocks.
    /// Stop the processing paths before changing the I2S receiver configuration.
    pub fn i2s0_mut(&mut self) -> &mut pac::I2S0 {
        &mut self.i2s
    }
    /// Unsigned Q1.10 gain, 0..2047; 1024 is unity.
    pub fn set_gain(&mut self, gain: u16) -> Result<(), Error> {
        if gain > 2047 {
            return Err(Error::InvalidGain);
        }
        self.channel_write(1 << 30, u32::from(gain) << 12);
        Ok(())
    }
    /// Per-microphone sample delays for one of the sixteen search directions.
    /// Each delay is 0..63. Rejects all invalid values before any MMIO write.
    pub fn set_delays(&mut self, direction: u8, delays: [u8; 8]) -> Result<(), Error> {
        let words = delay_words(direction, delays)?;
        for (i, word) in words.into_iter().enumerate() {
            // SAFETY: validated direction and six-bit delay fields.
            self.regs.dir_bidx[usize::from(direction) * 2 + i].write(|w| unsafe { w.bits(word) });
        }
        Ok(())
    }
    /// Seventeen signed 16-bit FIR coefficients, in hardware tap order. The
    /// final register has only one tap; its reserved upper half is written zero.
    pub fn set_filter(&mut self, filter: Filter, taps: &[i16; 17]) {
        let words = fir_words(taps);
        // PAC coefficient register types differ, so select the bank inside the loop.
        for (i, word) in words.into_iter().enumerate() {
            // SAFETY: exactly nine registers per bank, reserved last half kept zero.
            unsafe {
                match filter {
                    Filter::DirectionPre => self.regs.pre_fir0_coef[i].write(|w| w.bits(word)),
                    Filter::DirectionPost => self.regs.post_fir0_coef[i].write(|w| w.bits(word)),
                    Filter::VoicePre => self.regs.pre_fir1_coef[i].write(|w| w.bits(word)),
                    Filter::VoicePost => self.regs.post_fir1_coef[i].write(|w| w.bits(word)),
                }
            }
        }
    }
    /// Integer decimation factors 1..16 and precision reduction of 0..16 bits.
    pub fn set_decimation(
        &mut self,
        direction: u8,
        voice: u8,
        sample_shift: u8,
    ) -> Result<(), Error> {
        let bits = decimation_bits(direction, voice, sample_shift)?;
        self.regs.dwsz_cfg.write(|w| unsafe { w.bits(bits) });
        Ok(())
    }
    /// Enable the APU's own FFT and select FFT-derived output, or return to raw
    /// audio. This is independent of the standalone FFT accelerator.
    pub fn set_fft(&mut self, shift_mask: Option<u16>) -> Result<(), Error> {
        if shift_mask.is_some_and(|s| s > 0x1ff) {
            return Err(Error::InvalidFftShift);
        }
        let bits = shift_mask.map_or(0, |s| u32::from(s) | (1 << 12));
        self.regs.fft_cfg.write(|w| unsafe { w.bits(bits) });
        self.channel_write(1 << 31, if shift_mask.is_some() { 1 << 24 } else { 0 });
        Ok(())
    }
    pub fn select_direction(&mut self, direction: u8) -> Result<(), Error> {
        if direction >= 16 {
            return Err(Error::InvalidDirection);
        }
        self.channel_write(1 << 29, u32::from(direction) << 8);
        self.control_write(1 << 12, 1 << 6);
        Ok(())
    }
    /// Arm one or more microphone channels; bit 0/1 is I2S RX0 left/right,
    /// bit 2/3 is RX1 left/right, and so on. Zero disables all channels.
    pub fn set_channels(&mut self, mask: u8) {
        self.channel_write(1 << 28, u32::from(mask));
    }
    pub fn start_search(&mut self, channels: u8) {
        self.set_channels(channels);
        self.control_write(1 << 8, 1);
    }
    pub fn start_voice(&mut self, channels: u8) {
        self.set_channels(channels);
        self.control_write(1 << 10, 1 << 4);
    }
    pub fn stop(&mut self) {
        self.control_write((1 << 8) | (1 << 10), 0);
        self.set_channels(0);
    }
    pub fn reset_paths(&mut self) {
        self.control_write((1 << 9) | (1 << 11), (1 << 1) | (1 << 5));
    }
    pub fn status(&self) -> Status {
        let b = self.regs.int_stat.read().bits();
        Status {
            directions_ready: b & 1 != 0,
            voice_ready: b & 2 != 0,
        }
    }
    pub fn clear_ready(&mut self, status: Status) {
        let bits = u32::from(status.directions_ready) | (u32::from(status.voice_ready) << 1);
        // SAFETY: W1C flags are written directly, never read-modify-written.
        self.regs.int_stat.write(|w| unsafe { w.bits(bits) });
    }
    pub fn set_saturation_limits(&mut self, lower: i16, upper: i16) {
        let bits = u32::from(upper as u16) | (u32::from(lower as u16) << 16);
        self.regs.sat_limits.write(|w| unsafe { w.bits(bits) });
    }
    pub fn saturation(&self) -> Saturation {
        let bits = self.regs.sat_counter.read().bits();
        Saturation {
            saturated: (bits >> 16) as u16,
            total: bits as u16,
        }
    }
    pub fn clear_saturation(&mut self) {
        self.regs.sat_counter.write(|w| unsafe { w.bits(1 << 31) });
    }
    /// Read-only configuration snapshots, useful for diagnostics.
    pub fn channel_config(&self) -> u32 {
        self.regs.ch_cfg.read().bits()
    }
    pub fn decimation_config(&self) -> u32 {
        self.regs.dwsz_cfg.read().bits()
    }
    pub fn delay_config(&self, direction: u8) -> Result<[u32; 2], Error> {
        if direction >= 16 {
            return Err(Error::InvalidDirection);
        }
        let index = usize::from(direction) * 2;
        Ok([
            self.regs.dir_bidx[index].read().bits(),
            self.regs.dir_bidx[index + 1].read().bits(),
        ])
    }
    fn channel_write(&self, we: u32, value: u32) {
        // SAFETY: only the selected field is written; unrelated write-enables are zero.
        self.regs.ch_cfg.write(|w| unsafe { w.bits(we | value) });
    }
    fn control_write(&self, we: u32, value: u32) {
        self.regs.ctl.write(|w| unsafe { w.bits(we | value) });
        dma::fence();
    }
}
impl Apu<'_> {
    /// Wait for and read exactly one 512-sample voice block. On a DMA error,
    /// stop/reset the paths before starting a fresh capture.
    pub fn read_voice(
        &mut self,
        dma: &mut Dma<'_, '_>,
        output: &mut [i16; BLOCK_SAMPLES],
    ) -> Result<(), Error> {
        dma.wait_ready(|| self.status().voice_ready)
            .map_err(Error::Dma)?;
        dma.read_apu(true, BLOCK_SAMPLES / 2).map_err(Error::Dma)?;
        copy_samples(dma.workspace, output);
        self.clear_ready(Status {
            directions_ready: false,
            voice_ready: true,
        });
        Ok(())
    }
    /// Read all sixteen direction-search blocks in hardware direction order.
    /// An error may leave completed blocks in output; stop/reset before retrying.
    pub fn read_directions(
        &mut self,
        dma: &mut Dma<'_, '_>,
        output: &mut [[i16; BLOCK_SAMPLES]; DIRECTIONS],
    ) -> Result<(), Error> {
        dma.wait_ready(|| self.status().directions_ready)
            .map_err(Error::Dma)?;
        for block in output {
            dma.read_apu(false, BLOCK_SAMPLES / 2).map_err(Error::Dma)?;
            copy_samples(dma.workspace, block);
        }
        self.clear_ready(Status {
            directions_ready: true,
            voice_ready: false,
        });
        Ok(())
    }
}
impl<M: Mode> Drop for Apu<'_, M> {
    fn drop(&mut self) {
        #[cfg(feature = "async")]
        if M::ASYNC {
            async_io::shutdown();
        }
        self.stop();
        self.reset_paths();
    }
}
/// Routes the Dock's onboard microphone: IO20=data, IO30=WS, IO32=BCLK.
/// Keep this guard alive while capturing; dropping it disconnects the routes.
pub struct MaixDockMic<'a, 'c> {
    _data: Route<'a, 'c>,
    _ws: Route<'a, 'c>,
    _bclk: Route<'a, 'c>,
}
impl<'a, 'c> MaixDockMic<'a, 'c> {
    pub fn new(io: &'a Io<'c>) -> Result<Self, PinError> {
        let data = io.route_input(20, 90)?;
        let ws = io.route(30, 89)?;
        let bclk = io.route(32, 88)?;
        Ok(Self {
            _data: data,
            _ws: ws,
            _bclk: bclk,
        })
    }
}

fn copy_samples(workspace: &dma::Workspace, output: &mut [i16; BLOCK_SAMPLES]) {
    for (i, pair) in output.chunks_exact_mut(2).enumerate() {
        // SAFETY: completed 32-bit DMA wrote these words into exclusive uncached scratch.
        let word =
            unsafe { core::ptr::read_volatile(workspace.output.as_ptr().cast::<u32>().add(i)) };
        pair[0] = word as i16;
        pair[1] = (word >> 16) as i16;
    }
}
fn delay_words(direction: u8, delays: [u8; 8]) -> Result<[u32; 2], Error> {
    if direction >= 16 {
        return Err(Error::InvalidDirection);
    }
    if delays.iter().any(|&v| v > 63) {
        return Err(Error::InvalidDelay);
    }
    let mut words = [0; 2];
    for (i, v) in delays.into_iter().enumerate() {
        words[i / 4] |= u32::from(v) << ((i % 4) * 8);
    }
    Ok(words)
}
fn fir_words(taps: &[i16; 17]) -> [u32; 9] {
    let mut words = [0; 9];
    for (i, &v) in taps.iter().enumerate() {
        words[i / 2] |= u32::from(v as u16) << ((i % 2) * 16);
    }
    words
}
fn decimation_bits(direction: u8, voice: u8, shift: u8) -> Result<u32, Error> {
    if !(1..=16).contains(&direction) || !(1..=16).contains(&voice) {
        return Err(Error::InvalidDecimation);
    }
    if shift > 16 {
        return Err(Error::InvalidSampleShift);
    }
    Ok(u32::from(direction - 1) | (u32::from(voice - 1) << 4) | (u32::from(shift) << 8))
}
#[cfg(feature = "async")]
#[path = "apu/async_io.rs"]
mod async_io;
#[cfg(feature = "async")]
pub use async_io::{interrupt_count, InterruptHandler};
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn delay_packing_preserves_reserved_bits() {
        assert_eq!(
            delay_words(15, [0, 1, 2, 63, 4, 5, 6, 7]),
            Ok([0x3f020100, 0x07060504])
        );
        assert_eq!(delay_words(16, [0; 8]), Err(Error::InvalidDirection));
        assert_eq!(delay_words(0, [64; 8]), Err(Error::InvalidDelay));
    }
    #[test]
    fn signed_fir_and_odd_final_tap() {
        let mut taps = [0; 17];
        taps[0] = -1;
        taps[1] = -32768;
        taps[16] = 32767;
        let words = fir_words(&taps);
        assert_eq!(words[0], 0x8000ffff);
        assert_eq!(words[8], 0x7fff);
    }
    #[test]
    fn decimation_boundaries() {
        assert_eq!(decimation_bits(1, 16, 16), Ok(0x10f0));
        assert_eq!(decimation_bits(0, 1, 0), Err(Error::InvalidDecimation));
        assert_eq!(decimation_bits(1, 17, 0), Err(Error::InvalidDecimation));
        assert_eq!(decimation_bits(1, 1, 17), Err(Error::InvalidSampleShift));
    }
}
