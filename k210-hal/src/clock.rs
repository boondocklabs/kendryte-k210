//! Discover boot clocks, with optional pre-driver KPU PLL1 initialization.
use crate::pac;

/// Frequency in hertz.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hertz(pub u32);

/// A frozen clock configuration. Retains SYSCTL ownership to prevent safe
/// reconfiguration while timing-dependent drivers exist.
pub struct Clocks {
    _sysctl: pac::SYSCTL,
    cpu: Hertz,
    oscillator: Hertz,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockError {
    ZeroOscillator,
    InactivePll,
    FrequencyOverflow,
    InvalidAudioClock,
    UnsupportedOscillator,
    PllInUse,
    PllLockTimeout,
}

impl Clocks {
    /// Read the active CPU clock and enable the APB0/FPIOA clock gates.
    /// `oscillator` is normally `Hertz(26_000_000)` on K210 boards.
    pub fn from_boot(sysctl: pac::SYSCTL, oscillator: Hertz) -> Result<Self, ClockError> {
        let cpu = decode_cpu(
            oscillator.0,
            sysctl.pll0.read().bits(),
            sysctl.clk_sel0.read().bits(),
        )?;
        sysctl.clk_en_cent.modify(|_, w| w.apb0_clk_en().set_bit());
        sysctl.clk_en_peri.modify(|_, w| w.fpioa_clk_en().set_bit());
        Ok(Self {
            _sysctl: sysctl,
            cpu: Hertz(cpu),
            oscillator,
        })
    }

    /// Configure PLL1/AI for 390 MHz using Kendryte's 26 MHz crystal preset.
    /// Consumes the clock owner, so call before constructing any HAL drivers.
    /// CPU, PLL0, camera and LCD clocks are unchanged. Refuses a live PLL2
    /// sourced from PLL1, since changing it would disturb audio clocks.
    /// PLL lock has a 10 ms deadline; failure leaves AI gated and PLL1 bypassed.
    pub fn with_kpu_pll_390mhz(self) -> Result<Self, ClockError> {
        if self.oscillator.0 != 26_000_000 {
            return Err(ClockError::UnsupportedOscillator);
        }
        let s = &self._sysctl;
        let pll2 = s.pll2.read().bits();
        if (pll2 >> 26) & 3 == 2
            && pll2 & (1 << 23) == 0
            && pll2 & (1 << 21) != 0
            && pll2 & (1 << 25) != 0
        {
            return Err(ClockError::PllInUse);
        }
        s.clk_en_peri.modify(|_, w| w.ai_clk_en().clear_bit());
        // SAFETY: exclusive clock owner with no live driver borrows; AI gated.
        // NR=1, NF=60, OD=4, BWADJ=59: 26 MHz * 60 / 4 = 390 MHz.
        unsafe {
            s.pll1
                .modify(|r, w| w.bits(r.bits() & !((1 << 25) | (1 << 21))));
            s.pll1.modify(|r, w| {
                w.bits((r.bits() & !0x000f_ffff) | (59 << 4) | (3 << 10) | (59 << 14))
            });
            s.pll1
                .modify(|r, w| w.bits((r.bits() & !((1 << 23) | (1 << 20))) | (1 << 21)));
        }
        let wait_us = |us: u64| {
            let start = crate::delay::cycle_count();
            let duration = (u64::from(self.cpu.0) * us).div_ceil(1_000_000);
            while crate::delay::cycle_count().wrapping_sub(start) < duration {
                core::hint::spin_loop();
            }
        };
        wait_us(1);
        unsafe {
            s.pll1.modify(|r, w| w.bits(r.bits() | (1 << 20)));
        }
        wait_us(1);
        unsafe {
            s.pll1.modify(|r, w| w.bits(r.bits() & !(1 << 20)));
        }
        let start = crate::delay::cycle_count();
        while s.pll_lock.read().bits() & (1 << 8) == 0 {
            // PLL1 slip-clear field; preserve PLL0/2 settings.
            unsafe {
                s.pll_lock.modify(|r, w| w.bits(r.bits() | (1 << 10)));
            }
            if crate::delay::cycle_count().wrapping_sub(start) >= u64::from(self.cpu.0) / 100 {
                unsafe {
                    s.pll1
                        .modify(|r, w| w.bits((r.bits() | (1 << 23) | (1 << 25)) & !(1 << 21)));
                }
                return Err(ClockError::PllLockTimeout);
            }
        }
        unsafe {
            s.pll1.modify(|r, w| w.bits(r.bits() | (1 << 25)));
            s.clk_th0.modify(|_, w| w.ai_gclk().bits(0));
        }
        Ok(self)
    }

    // SPI0 has its own PLL0-derived divider. This does not change CPU timing.
    pub(crate) fn lcd_source(&self) -> Result<u32, ClockError> {
        let pll = self._sysctl.pll0.read().bits();
        let frequency = decode_pll(self.oscillator.0, pll)? / 2;
        u32::try_from(frequency).map_err(|_| ClockError::FrequencyOverflow)
    }

    pub(crate) fn enable_lcd(&self) {
        let s = &self._sysctl;
        s.clk_en_cent.modify(|_, w| w.apb2_clk_en().set_bit());
        s.clk_en_peri.modify(|_, w| w.spi0_clk_en().set_bit());
        // SAFETY: documented SPI0 threshold field; zero selects PLL0 / 2.
        s.clk_th1.modify(|_, w| unsafe { w.spi0_clk().bits(0) });
        s.peri_reset.modify(|_, w| w.spi0_reset().clear_bit());
        s.misc.modify(|_, w| w.spi_dvp_data_enable().set_bit());
        // Maix Dock's LCD and fixed DVP/SPI0 data bus use 1.8 V banks 6/7.
        s.power_sel
            .modify(|_, w| w.power_mode_sel6().set_bit().power_mode_sel7().set_bit());
    }

    pub(crate) fn enable_camera(
        &self,
        delay: &mut impl embedded_hal::delay::DelayNs,
    ) -> Result<(u32, u32), ClockError> {
        let s = &self._sysctl;
        let apb1 = self.cpu.0 / (u32::from(s.clk_sel0.read().apb1_clk_sel().bits()) + 1);
        let i2c = self.lcd_source()? / 4;
        s.clk_en_cent.modify(|_, w| w.apb1_clk_en().set_bit());
        s.clk_en_peri
            .modify(|_, w| w.dvp_clk_en().set_bit().i2c2_clk_en().set_bit());
        // SAFETY: dedicated I2C2 clock divider; keep all other peripheral dividers.
        s.clk_th5.modify(|_, w| unsafe { w.i2c2_clk().bits(3) });
        s.peri_reset.modify(|_, w| w.dvp_reset().set_bit());
        delay.delay_us(10);
        s.peri_reset.modify(|_, w| w.dvp_reset().clear_bit());
        s.misc.modify(|_, w| w.spi_dvp_data_enable().set_bit());
        s.power_sel
            .modify(|_, w| w.power_mode_sel6().set_bit().power_mode_sel7().set_bit());
        Ok((apb1, i2c))
    }

    pub(crate) fn enable_kpu(
        &self,
        delay: &mut impl embedded_hal::delay::DelayNs,
    ) -> Result<Hertz, ClockError> {
        let source = decode_pll(self.oscillator.0, self._sysctl.pll1.read().bits())?;
        let divisor = u64::from(self._sysctl.clk_th0.read().ai_gclk().bits()) + 1;
        let hz = u32::try_from(source / divisor).map_err(|_| ClockError::FrequencyOverflow)?;
        self._sysctl
            .clk_en_peri
            .modify(|_, w| w.ai_clk_en().set_bit());
        self._sysctl
            .peri_reset
            .modify(|_, w| w.ai_reset().set_bit());
        delay.delay_us(10);
        self._sysctl
            .peri_reset
            .modify(|_, w| w.ai_reset().clear_bit());
        Ok(Hertz(hz))
    }

    pub(crate) fn enable_fft(&self, delay: &mut impl embedded_hal::delay::DelayNs) {
        self._sysctl
            .clk_en_peri
            .modify(|_, w| w.fft_clk_en().set_bit());
        self._sysctl
            .peri_reset
            .modify(|_, w| w.fft_reset().set_bit());
        delay.delay_us(10);
        self._sysctl
            .peri_reset
            .modify(|_, w| w.fft_reset().clear_bit());
    }

    pub(crate) fn enable_dma(&self) {
        self._sysctl
            .clk_en_peri
            .modify(|_, w| w.dma_clk_en().set_bit());
    }
    pub(crate) fn dma_requests(&self, tx: u8, rx: u8) {
        // SAFETY: dedicated DMA channels 0/1, six-bit request selector fields.
        self._sysctl.dma_sel0.modify(|r, w| unsafe {
            w.bits((r.bits() & !0xfff) | u32::from(tx) | (u32::from(rx) << 6))
        });
    }
    pub(crate) fn enable_apu(&self) {
        self._sysctl
            .clk_en_cent
            .modify(|_, w| w.apb0_clk_en().set_bit());
        self._sysctl
            .clk_en_peri
            .modify(|_, w| w.i2s0_clk_en().set_bit());
    }

    pub(crate) fn configure_i2s0(&self, sample_rate: u32) -> Result<Hertz, ClockError> {
        let pll2 = self._sysctl.pll2.read().bits();
        let input = match (pll2 >> 26) & 3 {
            0 => u64::from(self.oscillator.0),
            1 => decode_pll(self.oscillator.0, self._sysctl.pll0.read().bits())?,
            2 => decode_pll(self.oscillator.0, self._sysctl.pll1.read().bits())?,
            _ => return Err(ClockError::InvalidAudioClock),
        };
        let input = u32::try_from(input).map_err(|_| ClockError::FrequencyOverflow)?;
        let source =
            u32::try_from(decode_pll(input, pll2)?).map_err(|_| ClockError::FrequencyOverflow)?;
        let divider = i2s_divider(source, sample_rate).ok_or(ClockError::InvalidAudioClock)?;
        // SAFETY: I2S0 bit-clock divider; thirty-two-bit stereo slots use 64 clocks/frame.
        self._sysctl
            .clk_th3
            .modify(|_, w| unsafe { w.i2s0_clk().bits((divider - 1) as u16) });
        self._sysctl
            .peri
            .modify(|_, w| w.i2s0_clk_bypass().clear_bit());
        Ok(Hertz(source / (divider * 128)))
    }

    pub(crate) fn enable_spi0_dvp_registers(&self) {
        crate::interrupt::free(|| {
            self._sysctl
                .clk_en_cent
                .modify(|_, w| w.apb1_clk_en().set_bit());
            self._sysctl
                .clk_en_peri
                .modify(|_, w| w.dvp_clk_en().set_bit());
        });
    }

    pub(crate) fn enable_spi(&self, index: u8) -> Result<u32, ClockError> {
        let source = self.lcd_source()?;
        let s = &self._sysctl;
        crate::interrupt::free(|| unsafe {
            if index == 0 {
                s.clk_en_cent.modify(|_, w| w.apb2_clk_en().set_bit());
                s.misc.modify(|_, w| w.spi_dvp_data_enable().clear_bit());
                s.peri.modify(|_, w| w.spi0_clk_bypass().clear_bit());
            } else {
                s.clk_en_cent.modify(|_, w| w.apb0_clk_en().set_bit());
                s.peri.modify(|_, w| w.spi1_clk_bypass().clear_bit());
            }
            s.clk_en_peri
                .modify(|r, w| w.bits(r.bits() | (1 << (6 + index))));
            s.clk_th1
                .modify(|r, w| w.bits(r.bits() & !(255 << (8 * index))));
            s.peri_reset
                .modify(|r, w| w.bits(r.bits() & !(1 << (6 + index))));
        });
        Ok(source)
    }
    pub(crate) fn enable_flash(&self) -> Result<u32, ClockError> {
        let pll = decode_pll(self.oscillator.0, self._sysctl.pll0.read().bits())?;
        let source = u32::try_from(pll / 2).map_err(|_| ClockError::FrequencyOverflow)?;
        crate::interrupt::free(|| unsafe {
            let s = &self._sysctl;
            s.clk_sel0.modify(|_, w| w.spi3_clk_sel().set_bit());
            s.clk_en_peri.modify(|_, w| w.spi3_clk_en().set_bit());
            s.clk_th1.modify(|r, w| w.bits(r.bits() & !(255 << 24)));
            s.peri_reset.modify(|_, w| w.spi3_reset().clear_bit());
        });
        Ok(source)
    }
    pub(crate) fn enable_i2c(&self, index: u8) -> Result<u32, ClockError> {
        let source = self.lcd_source()? / 4;
        let s = &self._sysctl;
        crate::interrupt::free(|| unsafe {
            s.clk_en_cent.modify(|_, w| w.apb0_clk_en().set_bit());
            s.clk_en_peri
                .modify(|r, w| w.bits(r.bits() | (1 << (13 + index))));
            s.clk_th5
                .modify(|r, w| w.bits((r.bits() & !(255 << (8 * index))) | (3 << (8 * index))));
            s.peri_reset
                .modify(|r, w| w.bits(r.bits() & !(1 << (13 + index))));
        });
        Ok(source)
    }

    pub(crate) fn enable_uart(&self, index: u8) -> Hertz {
        let s = &self._sysctl;
        crate::interrupt::free(|| unsafe {
            s.clk_en_cent.modify(|_, w| w.apb0_clk_en().set_bit());
            s.clk_en_peri
                .modify(|r, w| w.bits(r.bits() | (1 << (16 + index))));
            s.peri_reset
                .modify(|r, w| w.bits(r.bits() | (1 << (16 + index))));
            let start = crate::delay::cycle_count();
            while crate::delay::cycle_count().wrapping_sub(start) < u64::from(self.cpu.0) / 100_000
            {
            }
            s.peri_reset
                .modify(|r, w| w.bits(r.bits() & !(1 << (16 + index))));
        });
        Hertz(self.cpu.0 / (u32::from(s.clk_sel0.read().apb0_clk_sel().bits()) + 1))
    }

    pub(crate) fn enable_timer(&self, index: u8) -> Hertz {
        let s = &self._sysctl;
        // SAFETY: sealed timer instances supply only 0..2. Choose crystal/2,
        // clear this bank's divider and enable its APB0/peripheral clock.
        unsafe {
            s.clk_sel0
                .modify(|r, w| w.bits(r.bits() & !(1 << (13 + index))));
            s.clk_th2
                .modify(|r, w| w.bits(r.bits() & !(255 << (8 * index))));
            s.clk_en_peri
                .modify(|r, w| w.bits(r.bits() | (1 << (21 + index))));
        }
        s.clk_en_cent.modify(|_, w| w.apb0_clk_en().set_bit());
        Hertz(self.oscillator.0 / 2)
    }

    pub fn reset_cause(&self) -> crate::watchdog::ResetCause {
        crate::watchdog::ResetCause::from_bits(self._sysctl.reset_status.read().bits())
    }
    pub(crate) fn reset_watchdog(&self, index: u8) {
        crate::interrupt::free(|| unsafe {
            let mask = 1u32 << (24 + index);
            self._sysctl
                .peri_reset
                .modify(|r, w| w.bits(r.bits() | mask));
            let start = crate::delay::cycle_count();
            while crate::delay::cycle_count().wrapping_sub(start) < u64::from(self.cpu.0) / 100_000
            {
                core::hint::spin_loop();
            }
            self._sysctl
                .peri_reset
                .modify(|r, w| w.bits(r.bits() & !mask));
        });
    }
    pub(crate) fn enable_watchdog(&self, index: u8) -> Hertz {
        crate::interrupt::free(|| unsafe {
            self._sysctl
                .clk_en_cent
                .modify(|_, w| w.apb1_clk_en().set_bit());
            self._sysctl
                .clk_en_peri
                .modify(|r, w| w.bits(r.bits() | (1 << (24 + index))));
            self._sysctl
                .clk_th6
                .modify(|r, w| w.bits(r.bits() & !(255 << (8 * index))));
        });
        self.reset_watchdog(index);
        Hertz(self.oscillator.0 / 2)
    }
    pub(crate) fn enable_rtc(&self) -> Hertz {
        crate::interrupt::free(|| {
            self._sysctl
                .clk_en_cent
                .modify(|_, w| w.apb1_clk_en().set_bit());
            self._sysctl
                .clk_en_peri
                .modify(|_, w| w.rtc_clk_en().set_bit());
        });
        self.oscillator
    }

    pub(crate) fn reset_crypto(&self, aes: bool) {
        crate::interrupt::free(|| {
            self._sysctl.clk_en_cent.modify(|_, w| {
                if aes {
                    w.apb1_clk_en().set_bit()
                } else {
                    w.apb0_clk_en().set_bit()
                }
            });
            let mask = if aes { 1u32 << 19 } else { 1u32 << 26 };
            unsafe {
                self._sysctl
                    .clk_en_peri
                    .modify(|r, w| w.bits(r.bits() | mask));
                self._sysctl
                    .peri_reset
                    .modify(|r, w| w.bits(r.bits() | mask));
            }
            crate::dma::fence();
            let start = crate::delay::cycle_count();
            while crate::delay::cycle_count().wrapping_sub(start)
                < u64::from(self.cpu.0).div_ceil(100_000)
            {
                core::hint::spin_loop();
            }
            unsafe {
                self._sysctl
                    .peri_reset
                    .modify(|r, w| w.bits(r.bits() & !mask));
            }
            crate::dma::fence();
        });
    }

    pub fn cpu(&self) -> Hertz {
        self.cpu
    }
}

fn decode_cpu(osc: u32, pll: u32, sel: u32) -> Result<u32, ClockError> {
    if osc == 0 {
        return Err(ClockError::ZeroOscillator);
    }
    if sel & 1 == 0 {
        return Ok(osc);
    }
    let source = decode_pll(osc, pll)?;
    let cpu = source / (2u64 << ((sel >> 1) & 3));
    u32::try_from(cpu).map_err(|_| ClockError::FrequencyOverflow)
}

fn decode_pll(osc: u32, pll: u32) -> Result<u64, ClockError> {
    if osc == 0 {
        return Err(ClockError::ZeroOscillator);
    }
    let source = if pll & (1 << 23) != 0 {
        u64::from(osc)
    } else {
        // PWRD is an active-high power enable, despite its register name.
        if pll & (1 << 21) == 0 || pll & (1 << 25) == 0 || pll & (1 << 20) != 0 {
            return Err(ClockError::InactivePll);
        }
        let nr = u64::from((pll & 15) + 1);
        let nf = u64::from(((pll >> 4) & 63) + 1);
        let od = u64::from(((pll >> 10) & 15) + 1);
        u64::from(osc) * nf / (nr * od)
    };
    Ok(source)
}

fn i2s_divider(source: u32, rate: u32) -> Option<u32> {
    if source == 0 || rate == 0 {
        return None;
    }
    let denominator = u64::from(rate) * 128;
    let divider = (u64::from(source) + denominator / 2) / denominator;
    if !(1..=65536).contains(&divider) {
        return None;
    }
    Some(divider as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn audio_clock_rounding_and_limits() {
        assert_eq!(i2s_divider(26_000_000, 16_000), Some(13));
        assert_eq!(i2s_divider(26_000_000, 0), None);
        assert_eq!(i2s_divider(0, 16_000), None);
        assert_eq!(i2s_divider(26_000_000, u32::MAX), None);
    }
    #[test]
    fn maix_dock_live_clock_snapshot() {
        // Captured through MaixPy on the attached Maix Dock, 2026-10-24.
        assert_eq!(
            decode_cpu(26_000_000, 0x026f_47d0, 0x0000_f249),
            Ok(403_000_000)
        );
    }
    #[test]
    fn boot_clock_sources_and_dividers() {
        assert_eq!(decode_cpu(26_000_000, 0, 0), Ok(26_000_000));
        let pll = (1 << 21) | (1 << 25) | (59 << 4); // 1.56 GHz
        for div in 0..4 {
            assert_eq!(
                decode_cpu(26_000_000, pll, 1 | (div << 1)),
                Ok(1_560_000_000 / (2 << div))
            );
        }
        assert_eq!(decode_cpu(26_000_000, 1 << 23, 1), Ok(13_000_000));
        assert_eq!(decode_cpu(0, 0, 0), Err(ClockError::ZeroOscillator));
        assert_eq!(decode_cpu(26_000_000, 0, 1), Err(ClockError::InactivePll));
    }
}
