//! Async DMA AES/SHA known-answer tests and continuously measured LCD throughput.
#![cfg_attr(target_arch = "riscv64", no_std)]
#![cfg_attr(target_arch = "riscv64", no_main)]
#[cfg(not(target_arch = "riscv64"))]
fn main() {
    panic!("build for K210");
}
#[cfg(target_arch = "riscv64")]
#[path = "support/startup_wifi.rs"]
mod startup;
#[cfg(target_arch = "riscv64")]
#[path = "../../k210-hal/examples/support/trap.rs"]
mod trap;
#[cfg(target_arch = "riscv64")]
#[path = "support/crypto_vectors.rs"]
mod vectors;
#[cfg(target_arch = "riscv64")]
#[unsafe(link_section = ".dma.workspace")]
static mut WORKSPACE: kendryte_k210::dma::Workspace = kendryte_k210::dma::Workspace::new();
#[cfg(target_arch = "riscv64")]
#[unsafe(link_section = ".dma.lcd")]
static mut LCD_STAGING: kendryte_k210::lcd::FrameBuffer = kendryte_k210::lcd::FrameBuffer::uninit();
#[cfg(target_arch = "riscv64")]
mod hardware {
    use super::vectors::*;
    use core::{
        fmt::Write,
        sync::atomic::{AtomicU32, Ordering},
    };
    use embassy_kendryte::{
        Executor,
        hal::{
            self,
            aes::{Aes, CipherMode, Direction},
            clint::Clint,
            clock::{Clocks, Hertz},
            dma::Dma,
            interrupt::{self, Cause, Machine, Plic, Source},
            io::Io,
            lcd::{Canvas, Color, Lcd, MaixDockBus},
            pac,
            serial::Serial,
            sha256::Sha256,
        },
    };
    use embassy_time::{Duration, Instant, Timer, with_timeout};
    use embedded_graphics::{
        mono_font::{
            MonoTextStyle,
            ascii::{FONT_6X10, FONT_9X15, FONT_10X20},
        },
        prelude::*,
        primitives::{PrimitiveStyle, Rectangle},
        text::Text,
    };
    use static_cell::StaticCell;
    static CLOCKS: StaticCell<Clocks> = StaticCell::new();
    static IO: StaticCell<Io<'static>> = StaticCell::new();
    static EXECUTOR: StaticCell<Executor> = StaticCell::new();
    static BEATS: AtomicU32 = AtomicU32::new(0);
    static mut PLIC: Option<Plic> = None;
    struct Irqs;
    unsafe impl interrupt::Binding<hal::dma::InterruptHandler> for Irqs {}
    unsafe extern "C" {
        fn hal_trap_entry();
    }
    #[unsafe(no_mangle)]
    extern "C" fn hal_machine_trap(cause: usize, _: usize, _: usize) {
        match interrupt::decode_cause(cause) {
            #[cfg(feature = "dual-hart")]
            Cause::Software => embassy_kendryte::on_software_interrupt(),
            Cause::Timer => embassy_kendryte::on_timer_interrupt(),
            Cause::External => {
                let p = unsafe { (&mut *core::ptr::addr_of_mut!(PLIC)).as_mut().unwrap() };
                while let Some(c) = p.claim().unwrap() {
                    match c.source().id() {
                        27 | 28 => hal::dma::InterruptHandler::on_interrupt(),
                        _ => panic!("IRQ"),
                    };
                    c.complete();
                }
            }
            _ => panic!("trap"),
        }
    }
    #[embassy_kendryte::task]
    async fn heartbeat() {
        loop {
            Timer::after_millis(2).await;
            BEATS.fetch_add(1, Ordering::Relaxed);
        }
    }
    fn irq(id: u8, enabled: bool) {
        interrupt::free(|| {
            let p = unsafe { (&mut *core::ptr::addr_of_mut!(PLIC)).as_mut().unwrap() };
            if enabled {
                p.enable(Source::new(id).unwrap());
            } else {
                p.disable(Source::new(id).unwrap());
            }
        });
    }
    fn quiescent() {
        assert_eq!(unsafe { (&*pac::DMAC::ptr()).chen.read().bits() } & 3, 0);
        assert_eq!(
            unsafe { (&*pac::SHA256::ptr()).function_reg_1.read().bits() } & 1,
            0
        );
        assert_eq!(unsafe { (&*pac::AES::ptr()).en.read().bits() } & 1, 0);
        let regs = unsafe { &*pac::AES::ptr() };
        for i in 0..4 {
            assert_eq!(regs.key[i].read().bits(), 0);
            assert_eq!(regs.key_ext[i].read().bits(), 0);
            assert_eq!(regs.iv[i].read().bits(), 0);
        }
    }
    struct Line {
        bytes: [u8; 96],
        len: usize,
    }
    impl Line {
        fn new() -> Self {
            Self {
                bytes: [0; 96],
                len: 0,
            }
        }
        fn text(&self) -> &str {
            core::str::from_utf8(&self.bytes[..self.len]).unwrap()
        }
    }
    impl Write for Line {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            if self.len + s.len() > self.bytes.len() {
                return Err(core::fmt::Error);
            }
            self.bytes[self.len..self.len + s.len()].copy_from_slice(s.as_bytes());
            self.len += s.len();
            Ok(())
        }
    }
    fn text(c: &mut Canvas<'_>, s: &str, x: i32, y: i32, color: Color) {
        Text::new(s, Point::new(x, y), MonoTextStyle::new(&FONT_6X10, color))
            .draw(c)
            .unwrap();
    }
    fn metric(c: &mut Canvas<'_>, row: usize, label: &str, kib: u64) {
        let y = 139 + row as i32 * 20;
        Rectangle::new(Point::new(8, y - 15), Size::new(304, 19))
            .into_styled(PrimitiveStyle::with_fill(Color::BLACK))
            .draw(c)
            .unwrap();
        let mut l = Line::new();
        write!(
            l,
            "{} {}.{:02} MiB/s",
            label,
            kib / 1024,
            kib % 1024 * 100 / 1024
        )
        .unwrap();
        Text::new(
            l.text(),
            Point::new(8, y),
            MonoTextStyle::new(&FONT_9X15, Color::CYAN),
        )
        .draw(c)
        .unwrap();
    }
    fn rate(bytes: u64, micros: u64) -> u64 {
        bytes * 1_000_000 / (micros.max(1) * 1024)
    }
    fn echo(uart: &mut Serial<'_, '_>) {
        for _ in 0..32 {
            match embedded_hal_nb::serial::Read::read(uart) {
                Ok(b) => uart.write_all(&[b]),
                Err(_) => break,
            }
        }
    }
    #[embassy_kendryte::task]
    async fn run(
        parts: (pac::AES, pac::SHA256, pac::SPI0, pac::DVP),
        clocks: &'static Clocks,
        io: &'static Io<'static>,
        dma: Dma<'static, 'static>,
        mut uart: Serial<'static, 'static>,
    ) {
        let (aes_regs, sha_regs, spi0, dvp) = parts;
        let mut dma = dma.into_async(Irqs);
        let bus = MaixDockBus::new(spi0, dvp, io, clocks, 10_000_000).unwrap();
        let staging = unsafe { &mut *core::ptr::addr_of_mut!(super::LCD_STAGING) };
        let mut lcd = with_timeout(
            Duration::from_secs(3),
            Lcd::new_async(bus, staging, &mut dma, &mut embassy_time::Delay),
        )
        .await
        .unwrap()
        .unwrap();
        let mut pixels = [Color::BLACK; 320 * 240];
        let mut canvas = Canvas::new(&mut pixels, 320, 240).unwrap();
        Text::new(
            "ASYNC CRYPTO DMA",
            Point::new(10, 23),
            MonoTextStyle::new(&FONT_10X20, Color::CYAN),
        )
        .draw(&mut canvas)
        .unwrap();
        text(
            &mut canvas,
            "RUNNING KNOWN-ANSWER TESTS...",
            10,
            45,
            Color::WHITE,
        );
        lcd.present(&mut dma, &mut canvas).await.unwrap();
        let mut plain = [0u8; 65536];
        for (i, b) in plain.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(73).wrapping_add(19);
        }
        let mut cipher = [0u8; 65536];
        let mut decoded = [0u8; 65536];
        let mut aes = Aes::new(aes_regs, clocks);
        let mut sha = Sha256::new(sha_regs, clocks);
        assert_eq!(sha.hash(b"abc").unwrap(), ABC);
        let mut sha = sha.into_async();
        let mut block = [0; 64];
        for (mode_id, mode) in [CipherMode::Ecb, CipherMode::Cbc { iv: IV }]
            .into_iter()
            .enumerate()
        {
            for (i, key) in KEYS.iter().enumerate() {
                aes.crypt(key, mode, Direction::Encrypt, &PLAIN, &mut block)
                    .unwrap();
                assert_eq!(block, CIPHERS[mode_id * 3 + i]);
                aes.crypt(
                    key,
                    mode,
                    Direction::Decrypt,
                    &CIPHERS[mode_id * 3 + i],
                    &mut block,
                )
                .unwrap();
                assert_eq!(block, PLAIN);
            }
        }
        let mut aes = aes.into_async();
        for (mode_id, mode) in [CipherMode::Ecb, CipherMode::Cbc { iv: IV }]
            .into_iter()
            .enumerate()
        {
            for (i, key) in KEYS.iter().enumerate() {
                with_timeout(
                    Duration::from_secs(2),
                    aes.crypt(&mut dma, key, mode, Direction::Encrypt, &PLAIN, &mut block),
                )
                .await
                .unwrap()
                .unwrap();
                assert_eq!(block, CIPHERS[mode_id * 3 + i]);
                with_timeout(
                    Duration::from_secs(2),
                    aes.crypt(
                        &mut dma,
                        key,
                        mode,
                        Direction::Decrypt,
                        &CIPHERS[mode_id * 3 + i],
                        &mut block,
                    ),
                )
                .await
                .unwrap()
                .unwrap();
                assert_eq!(block, PLAIN);
                writeln!(uart, "AES{} {:?} ENC/DEC PASS\r", key.len() * 8, mode).unwrap();
            }
        }
        let start_irq = hal::dma::interrupt_count();
        for &(n, expected) in SHA_CASES {
            let before_irq = hal::dma::interrupt_count();
            let digest = with_timeout(Duration::from_secs(2), sha.hash(&mut dma, &plain[..n]))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(digest, expected);
            if n == 65536 {
                // 65,600 padded bytes: 16 full 4 KiB chunks plus one block.
                assert_eq!(hal::dma::interrupt_count() - before_irq, 17);
            }
            writeln!(uart, "SHA256 len={} PASS\r", n).unwrap();
        }
        assert_eq!(
            with_timeout(Duration::from_secs(2), sha.hash(&mut dma, b"abc"))
                .await
                .unwrap()
                .unwrap(),
            ABC
        );
        assert!(hal::dma::interrupt_count() > start_irq);
        writeln!(uart, "PASS CRYPTO SHA256 21 vectors native-DMA/blocking\r").unwrap();
        for (mode_id, mode) in [CipherMode::Ecb, CipherMode::Cbc { iv: IV }]
            .into_iter()
            .enumerate()
        {
            for (i, key) in KEYS.iter().enumerate() {
                with_timeout(
                    Duration::from_secs(2),
                    aes.crypt(&mut dma, key, mode, Direction::Encrypt, &plain, &mut cipher),
                )
                .await
                .unwrap()
                .unwrap();
                assert_eq!(
                    with_timeout(Duration::from_secs(2), sha.hash(&mut dma, &cipher))
                        .await
                        .unwrap()
                        .unwrap(),
                    LONG_CIPHER_SHA[mode_id * 3 + i]
                );
                with_timeout(
                    Duration::from_secs(2),
                    aes.crypt(
                        &mut dma,
                        key,
                        mode,
                        Direction::Decrypt,
                        &cipher,
                        &mut decoded,
                    ),
                )
                .await
                .unwrap()
                .unwrap();
                assert_eq!(decoded, plain);
            }
        }
        let mut aligned_in = [0xa5; 80];
        let mut aligned_out = [0xcc; 80];
        let mut aligned_back = [0xdd; 80];
        for src in 0..8 {
            for dst in 0..8 {
                for n in [16, 32, 48, 64] {
                    for (m, mode) in [CipherMode::Ecb, CipherMode::Cbc { iv: IV }]
                        .into_iter()
                        .enumerate()
                    {
                        for (k, key) in KEYS.iter().enumerate() {
                            aligned_in.fill(0xa5);
                            aligned_out.fill(0xcc);
                            aligned_back.fill(0xdd);
                            aligned_in[src..src + n].copy_from_slice(&PLAIN[..n]);
                            with_timeout(
                                Duration::from_secs(2),
                                aes.crypt(
                                    &mut dma,
                                    key,
                                    mode,
                                    Direction::Encrypt,
                                    &aligned_in[src..src + n],
                                    &mut aligned_out[dst..dst + n],
                                ),
                            )
                            .await
                            .unwrap()
                            .unwrap();
                            assert_eq!(&aligned_out[dst..dst + n], &CIPHERS[m * 3 + k][..n]);
                            assert!(
                                aligned_out[..dst]
                                    .iter()
                                    .chain(&aligned_out[dst + n..])
                                    .all(|&x| x == 0xcc)
                            );
                            assert!(
                                aligned_in[..src]
                                    .iter()
                                    .chain(&aligned_in[src + n..])
                                    .all(|&x| x == 0xa5)
                            );
                            with_timeout(
                                Duration::from_secs(2),
                                aes.crypt(
                                    &mut dma,
                                    key,
                                    mode,
                                    Direction::Decrypt,
                                    &aligned_out[dst..dst + n],
                                    &mut aligned_back[src..src + n],
                                ),
                            )
                            .await
                            .unwrap()
                            .unwrap();
                            assert_eq!(&aligned_back[src..src + n], &PLAIN[..n]);
                            assert!(
                                aligned_back[..src]
                                    .iter()
                                    .chain(&aligned_back[src + n..])
                                    .all(|&x| x == 0xdd)
                            );
                        }
                    }
                }
            }
        }
        for &(n, expected) in AES_PREFIX_SHA {
            for (m, mode) in [CipherMode::Ecb, CipherMode::Cbc { iv: IV }]
                .into_iter()
                .enumerate()
            {
                for (k, key) in KEYS.iter().enumerate() {
                    with_timeout(
                        Duration::from_secs(2),
                        aes.crypt(
                            &mut dma,
                            key,
                            mode,
                            Direction::Encrypt,
                            &plain[..n],
                            &mut cipher[..n],
                        ),
                    )
                    .await
                    .unwrap()
                    .unwrap();
                    assert_eq!(
                        with_timeout(Duration::from_secs(2), sha.hash(&mut dma, &cipher[..n]))
                            .await
                            .unwrap()
                            .unwrap(),
                        expected[m * 3 + k]
                    );
                    with_timeout(
                        Duration::from_secs(2),
                        aes.crypt(
                            &mut dma,
                            key,
                            mode,
                            Direction::Decrypt,
                            &cipher[..n],
                            &mut decoded[..n],
                        ),
                    )
                    .await
                    .unwrap()
                    .unwrap();
                    assert_eq!(&decoded[..n], &plain[..n]);
                }
            }
        }
        writeln!(
            uart,
            "PASS CRYPTO AES 3072 alignment/tail and 72 chunk-boundary operations\r"
        )
        .unwrap();
        let mut shifted = [0xcc; 66];
        let mut shifted_out = [0xcc; 66];
        shifted[1..65].copy_from_slice(&PLAIN);
        with_timeout(
            Duration::from_secs(2),
            aes.crypt(
                &mut dma,
                &KEY0,
                CipherMode::Ecb,
                Direction::Encrypt,
                &shifted[1..65],
                &mut shifted_out[1..65],
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(&shifted_out[1..65], &CIPHERS[0]);
        assert_eq!((shifted_out[0], shifted_out[65]), (0xcc, 0xcc));
        assert_eq!(
            with_timeout(Duration::from_secs(2), sha.hash(&mut dma, &plain[1..57]))
                .await
                .unwrap()
                .unwrap(),
            SHA_UNALIGNED
        );
        writeln!(
            uart,
            "PASS CRYPTO 64KiB multi-chunk/OpenSSL digests/unaligned guards\r"
        )
        .unwrap();
        let mut invalid = [0xcc; 16];
        assert_eq!(
            aes.crypt(
                &mut dma,
                &[0; 15],
                CipherMode::Ecb,
                Direction::Encrypt,
                &PLAIN[..16],
                &mut invalid
            )
            .await,
            Err(hal::aes::Error::InvalidKeyLength)
        );
        assert_eq!(invalid, [0xcc; 16]);
        assert_eq!(
            aes.crypt(
                &mut dma,
                &KEY0,
                CipherMode::Ecb,
                Direction::Encrypt,
                &PLAIN[..15],
                &mut invalid
            )
            .await,
            Err(hal::aes::Error::InvalidLength)
        );
        writeln!(uart, "PASS CRYPTO AES 12 vectors DMA/blocking/bounds\r").unwrap();
        // Mask completion IRQs to prove timer-driven cancellation can abort a
        // genuinely pending DMA transfer and recover without touching caller memory.

        irq(27, false);
        assert!(
            with_timeout(Duration::from_millis(5), sha.hash(&mut dma, &plain))
                .await
                .is_err()
        );
        quiescent();

        irq(27, true);
        assert_eq!(
            with_timeout(Duration::from_secs(2), sha.hash(&mut dma, b"abc"))
                .await
                .unwrap()
                .unwrap(),
            ABC
        );

        irq(28, false);
        assert!(
            with_timeout(
                Duration::from_millis(5),
                aes.crypt(
                    &mut dma,
                    &KEY0,
                    CipherMode::Ecb,
                    Direction::Encrypt,
                    &plain,
                    &mut cipher
                )
            )
            .await
            .is_err()
        );
        quiescent();

        irq(28, true);
        with_timeout(
            Duration::from_secs(2),
            aes.crypt(
                &mut dma,
                &KEY0,
                CipherMode::Ecb,
                Direction::Encrypt,
                &PLAIN,
                &mut block,
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(block, CIPHERS[0]);

        assert!(
            with_timeout(Duration::from_micros(1), sha.hash(&mut dma, &plain))
                .await
                .is_err()
        );
        quiescent();
        assert_eq!(
            with_timeout(Duration::from_secs(2), sha.hash(&mut dma, b"abc"))
                .await
                .unwrap()
                .unwrap(),
            ABC
        );

        assert!(
            with_timeout(
                Duration::from_micros(1),
                aes.crypt(
                    &mut dma,
                    &KEY0,
                    CipherMode::Ecb,
                    Direction::Encrypt,
                    &plain,
                    &mut cipher
                )
            )
            .await
            .is_err()
        );
        quiescent();
        with_timeout(
            Duration::from_secs(2),
            aes.crypt(
                &mut dma,
                &KEY0,
                CipherMode::Ecb,
                Direction::Encrypt,
                &PLAIN,
                &mut block,
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(block, CIPHERS[0]);
        writeln!(
            uart,
            "PASS CRYPTO cancellation/masked-IRQ timeout/cleanup/recovery\r"
        )
        .unwrap();
        // Cancel across DMA burst/chunk phases, then verify register cleanup
        // and an independent known-answer hash after every cancellation.
        for _ in 0..16 {
            for us in [1, 5, 20, 100, 500, 1000] {
                assert!(
                    with_timeout(Duration::from_micros(us), sha.hash(&mut dma, &plain))
                        .await
                        .is_err()
                );

                quiescent();

                assert_eq!(
                    with_timeout(Duration::from_secs(2), sha.hash(&mut dma, b"abc"))
                        .await
                        .unwrap()
                        .unwrap(),
                    ABC
                );
            }
        }
        writeln!(
            uart,
            "PASS CRYPTO native SHA 96 cancellation/recovery cycles\r"
        )
        .unwrap();
        for cycle in 0..16 {
            let k = (cycle / 2) % 3;
            let m = cycle % 2;
            let mode = if m == 0 {
                CipherMode::Ecb
            } else {
                CipherMode::Cbc { iv: IV }
            };
            let direction = if (cycle / 6) % 2 == 0 {
                Direction::Encrypt
            } else {
                Direction::Decrypt
            };
            for us in [1, 5, 20, 100, 500, 1000] {
                assert!(
                    with_timeout(
                        Duration::from_micros(us),
                        aes.crypt(&mut dma, KEYS[k], mode, direction, &plain, &mut cipher)
                    )
                    .await
                    .is_err()
                );
                quiescent();
                with_timeout(
                    Duration::from_secs(2),
                    aes.crypt(
                        &mut dma,
                        KEYS[k],
                        mode,
                        Direction::Encrypt,
                        &PLAIN,
                        &mut block,
                    ),
                )
                .await
                .unwrap()
                .unwrap();
                assert_eq!(block, CIPHERS[m * 3 + k]);
            }
        }
        writeln!(uart, "PASS CRYPTO AES 96 cancellation/recovery cycles\r").unwrap();
        let mut blocking_aes = aes.into_blocking(&mut dma);
        blocking_aes
            .crypt(
                &KEY0,
                CipherMode::Ecb,
                Direction::Encrypt,
                &PLAIN,
                &mut block,
            )
            .unwrap();
        assert_eq!(block, CIPHERS[0]);
        let mut aes = blocking_aes.into_async();
        let mut blocking_sha = sha.into_blocking(&mut dma);
        assert_eq!(blocking_sha.hash(b"abc").unwrap(), ABC);
        let mut sha = blocking_sha.into_async();
        aes.crypt(
            &mut dma,
            &KEY0,
            CipherMode::Ecb,
            Direction::Encrypt,
            &[],
            &mut [],
        )
        .await
        .unwrap();
        quiescent();
        writeln!(uart, "PASS CRYPTO Blocking/Async reuse/empty AES\r").unwrap();
        canvas.clear(Color::BLACK).unwrap();
        Text::new(
            "ASYNC CRYPTO DMA",
            Point::new(10, 23),
            MonoTextStyle::new(&FONT_10X20, Color::CYAN),
        )
        .draw(&mut canvas)
        .unwrap();
        text(
            &mut canvas,
            "SHA-256: 21/21 PASS (abc digest)",
            10,
            39,
            Color::GREEN,
        );
        text(
            &mut canvas,
            "ba7816bf8f01cfea414140de5dae2223",
            10,
            52,
            Color::WHITE,
        );
        text(
            &mut canvas,
            "b00361a396177a9cb410ff61f20015ad",
            10,
            63,
            Color::WHITE,
        );
        text(
            &mut canvas,
            "AES 128/192/256 ECB+CBC: 12/12 PASS",
            10,
            81,
            Color::GREEN,
        );
        text(
            &mut canvas,
            "ECB128: 3ad77bb40d7a3660",
            10,
            94,
            Color::WHITE,
        );
        text(
            &mut canvas,
            "        a89ecaf32466ef97",
            10,
            105,
            Color::WHITE,
        );
        for (i, label) in ["SHA-256", "AES128 ECB", "AES128 CBC", "AES256 DEC"]
            .iter()
            .enumerate()
        {
            metric(&mut canvas, i, label, 0);
        }
        text(
            &mut canvas,
            "TIMEOUT / CANCEL / RECOVERY: PASS",
            10,
            216,
            Color::GREEN,
        );
        lcd.present(&mut dma, &mut canvas).await.unwrap();
        let mut round = 0u32;
        let mut previous_round_start = None;
        loop {
            let round_start = Instant::now();
            // Start-to-start includes drawing, LCD DMA, validation and UART,
            // not just the four timed crypto sections. Keep it independent of
            // the lifetime heartbeat/IRQ counters when diagnosing slowdowns.
            let interval_us = previous_round_start.map_or(0, |previous| {
                round_start.duration_since(previous).as_micros()
            });
            previous_round_start = Some(round_start);
            round += 1;
            let before = BEATS.load(Ordering::Relaxed);
            let mut rates = [0u64; 4];
            let mut counts = [0u32; 4];
            let mut times = [0u64; 4];
            let t = Instant::now();
            while t.elapsed() < Duration::from_millis(500) {
                assert_eq!(
                    with_timeout(Duration::from_secs(2), sha.hash(&mut dma, &plain))
                        .await
                        .unwrap()
                        .unwrap(),
                    SHA_CASES.last().unwrap().1
                );
                counts[0] += 1;
            }
            times[0] = t.elapsed().as_micros();
            rates[0] = rate(u64::from(counts[0]) * 65536, times[0]);
            metric(&mut canvas, 0, "SHA-256", rates[0]);
            lcd.present(&mut dma, &mut canvas).await.unwrap();
            for (index, mode) in [CipherMode::Ecb, CipherMode::Cbc { iv: IV }]
                .into_iter()
                .enumerate()
            {
                with_timeout(
                    Duration::from_secs(2),
                    aes.crypt(
                        &mut dma,
                        &KEY0,
                        mode,
                        Direction::Encrypt,
                        &plain,
                        &mut cipher,
                    ),
                )
                .await
                .unwrap()
                .unwrap();
                let t = Instant::now();
                while t.elapsed() < Duration::from_millis(500) {
                    with_timeout(
                        Duration::from_secs(2),
                        aes.crypt(
                            &mut dma,
                            &KEY0,
                            mode,
                            Direction::Encrypt,
                            &plain,
                            &mut decoded,
                        ),
                    )
                    .await
                    .unwrap()
                    .unwrap();
                    counts[index + 1] += 1;
                }
                times[index + 1] = t.elapsed().as_micros();
                assert_eq!(decoded, cipher);
                rates[index + 1] = rate(u64::from(counts[index + 1]) * 65536, times[index + 1]);
                metric(
                    &mut canvas,
                    index + 1,
                    if index == 0 {
                        "AES128 ECB"
                    } else {
                        "AES128 CBC"
                    },
                    rates[index + 1],
                );
                lcd.present(&mut dma, &mut canvas).await.unwrap();
            }
            with_timeout(
                Duration::from_secs(2),
                aes.crypt(
                    &mut dma,
                    &KEY2,
                    CipherMode::Cbc { iv: IV },
                    Direction::Encrypt,
                    &plain,
                    &mut cipher,
                ),
            )
            .await
            .unwrap()
            .unwrap();
            let t = Instant::now();
            while t.elapsed() < Duration::from_millis(500) {
                with_timeout(
                    Duration::from_secs(2),
                    aes.crypt(
                        &mut dma,
                        &KEY2,
                        CipherMode::Cbc { iv: IV },
                        Direction::Decrypt,
                        &cipher,
                        &mut decoded,
                    ),
                )
                .await
                .unwrap()
                .unwrap();
                counts[3] += 1;
            }
            times[3] = t.elapsed().as_micros();
            assert_eq!(decoded, plain);
            rates[3] = rate(u64::from(counts[3]) * 65536, times[3]);
            metric(&mut canvas, 3, "AES256 DEC", rates[3]);
            assert!(BEATS.load(Ordering::Relaxed) > before + 100);
            Rectangle::new(Point::new(8, 219), Size::new(304, 15))
                .into_styled(PrimitiveStyle::with_fill(Color::BLACK))
                .draw(&mut canvas)
                .unwrap();
            let mut line = Line::new();
            write!(
                line,
                "Round {}  {}ms  HB {}",
                round,
                interval_us / 1000,
                BEATS.load(Ordering::Relaxed)
            )
            .unwrap();
            text(&mut canvas, line.text(), 10, 232, Color::WHITE);
            lcd.present(&mut dma, &mut canvas).await.unwrap();
            echo(&mut uart);
            writeln!(
                uart,
                "CRYPTO round={} kib_s={:?} calls={:?} us={:?} beats={} irq={} interval_us={}\r",
                round,
                rates,
                counts,
                times,
                BEATS.load(Ordering::Relaxed),
                hal::dma::interrupt_count(),
                interval_us
            )
            .unwrap();
            if round == 1 {
                writeln!(uart,"PASS CRYPTO DMA throughput/concurrent heartbeat/LCD\r\nREADY echo: async crypto benchmark running\r").unwrap();
            }
        }
    }
    #[unsafe(no_mangle)]
    extern "C" fn rust_main() -> ! {
        let p = pac::Peripherals::take().unwrap();
        let clocks = CLOCKS.init(Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap());
        let io = IO.init(Io::new(p.GPIOHS, p.FPIOA, clocks));
        let mut uart =
            Serial::new::<5, 4>(p.UARTHS, io, clocks, 115200).unwrap_or_else(|_| panic!("console"));
        writeln!(
            uart,
            "\r\nK210 ASYNC AES/SHA DMA LCD cpu={}\r",
            clocks.cpu().0
        )
        .unwrap();
        let workspace = unsafe { &mut *core::ptr::addr_of_mut!(super::WORKSPACE) };
        let dma = Dma::new(p.DMAC, workspace, clocks).unwrap();
        let mut plic = Plic::new(p.PLIC).unwrap();
        for n in [27, 28] {
            let s = Source::new(n).unwrap();
            plic.set_priority(s, 3).unwrap();
            plic.enable(s);
        }
        unsafe {
            PLIC = Some(plic);
            embassy_kendryte::init(Clint::new(p.CLINT, clocks), hal_trap_entry);
            interrupt::enable(Machine::External);
            interrupt::enable_global();
        }
        EXECUTOR.init(Executor::new()).run(|s| {
            s.spawn(heartbeat().unwrap());
            s.spawn(run((p.AES, p.SHA256, p.SPI0, p.DVP), clocks, io, dma, uart).unwrap());
        });
    }
}
