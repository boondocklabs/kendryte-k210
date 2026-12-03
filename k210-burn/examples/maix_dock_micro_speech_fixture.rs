//! Check the hardware FFT frontend against upstream 30 ms audio fixtures.
#![no_std]
#![no_main]
#[path = "support/heap.rs"]
mod heap;
#[path = "../../k210-hal/examples/support/startup.rs"]
mod startup;
use core::fmt::Write;
use k210_burn::micro_speech::{best_label, frontend::Frontend, infer, Scratch, INPUT_LEN};
use kendryte_k210::{
    clock::{Clocks, Hertz},
    dma::Dma,
    fft::{Complex, Config, Fft},
    io::Io,
    pac,
    serial::Serial,
};
#[link_section = ".dma"]
static mut WORKSPACE: kendryte_k210::dma::Workspace = kendryte_k210::dma::Workspace::new();
const YES: &[u8; 1004] = include_bytes!("../models/micro-speech/yes_30ms.wav");
const NO: &[u8; 1004] = include_bytes!("../models/micro-speech/no_30ms.wav");
const YES_EXPECTED: [i8; 40] = [
    124, 105, 126, 103, 125, 101, 123, 100, 116, 98, 115, 97, 113, 90, 91, 82, 104, 96, 117, 97,
    121, 103, 126, 101, 125, 104, 126, 104, 125, 101, 116, 90, 81, 74, 80, 71, 83, 76, 82, 71,
];
const NO_EXPECTED: [i8; 40] = [
    126, 103, 124, 102, 124, 102, 123, 100, 118, 97, 118, 100, 118, 98, 121, 100, 121, 98, 117, 91,
    96, 74, 54, 87, 100, 87, 109, 92, 91, 80, 64, 55, 83, 74, 74, 78, 114, 95, 101, 81,
];
const YES_1S: &[u8; 32044] = include_bytes!("../models/micro-speech/yes_1000ms.wav");
const NO_1S: &[u8; 32044] = include_bytes!("../models/micro-speech/no_1000ms.wav");
const SILENCE_1S: &[u8; 32044] = include_bytes!("../models/micro-speech/silence_1000ms.wav");
const NOISE_1S: &[u8; 32044] = include_bytes!("../models/micro-speech/noise_1000ms.wav");

fn features_for_1s(fft: &mut Fft<'_>, dma: &mut Dma<'_, '_>, wav: &[u8; 32044]) -> [i8; INPUT_LEN] {
    let mut frontend = Frontend::new();
    let mut features = [0i8; INPUT_LEN];
    let mut pcm = [0i16; 480];
    let mut prepared = [0i16; 512];
    let mut input = [Complex::default(); 512];
    let mut output = [Complex::default(); 512];
    let mut spectrum = [(0i16, 0i16); 257];
    for frame in 0..49 {
        for (i, sample) in pcm.iter_mut().enumerate() {
            let pos = 44 + (frame * 320 + i) * 2;
            *sample = i16::from_le_bytes([wav[pos], wav[pos + 1]]);
        }
        let shift = Frontend::prepare(&pcm, &mut prepared);
        for i in 0..512 {
            input[i] = Complex::new(prepared[i], 0);
        }
        fft.transform(
            dma,
            &input,
            &mut output,
            Config {
                shift_mask: 0x1ff,
                ..Config::forward()
            },
        )
        .unwrap();
        for i in 0..257 {
            spectrum[i] = (output[i].re, output[i].im);
        }
        features[frame * 40..frame * 40 + 40]
            .copy_from_slice(&frontend.transform(&spectrum, shift));
    }
    features
}

#[no_mangle]
extern "C" fn rust_main() -> ! {
    heap::init();
    let p = pac::Peripherals::take().unwrap();
    let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap();
    let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
    let mut uart =
        Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200).unwrap_or_else(|_| panic!("uart"));
    let workspace = unsafe { &mut *core::ptr::addr_of_mut!(WORKSPACE) };
    let mut dma = Dma::new(p.DMAC, workspace, &clocks).unwrap();
    let mut fft = Fft::new(p.FFT, &clocks);
    for (label, wav, expected) in [("yes", YES, &YES_EXPECTED), ("no", NO, &NO_EXPECTED)] {
        let mut pcm = [0i16; 480];
        for i in 0..480 {
            pcm[i] = i16::from_le_bytes([wav[44 + i * 2], wav[45 + i * 2]]);
        }
        let mut prepared = [0i16; 512];
        let shift = Frontend::prepare(&pcm, &mut prepared);
        let mut input = [Complex::default(); 512];
        let mut output = [Complex::default(); 512];
        for i in 0..512 {
            input[i] = Complex::new(prepared[i], 0);
        }
        fft.transform(
            &mut dma,
            &input,
            &mut output,
            Config {
                shift_mask: 0x1ff,
                ..Config::forward()
            },
        )
        .unwrap();
        let mut spectrum = [(0i16, 0i16); 257];
        for i in 0..257 {
            spectrum[i] = (output[i].re, output[i].im);
        }
        let actual = Frontend::new().transform(&spectrum, shift);
        let mut max_error = 0i16;
        for i in 0..40 {
            max_error = max_error.max((i16::from(actual[i]) - i16::from(expected[i])).abs());
        }
        writeln!(
            uart,
            "FEATURE_FIXTURE {} shift={} max_error={} values={:?}\r",
            label, shift, max_error, actual
        )
        .unwrap();
    }
    let mut scratch = Scratch::new();
    for (label, wav) in [
        ("yes", YES_1S),
        ("no", NO_1S),
        ("silence", SILENCE_1S),
        ("noise", NOISE_1S),
    ] {
        let features = features_for_1s(&mut fft, &mut dma, wav);
        let scores = infer(&features, &mut scratch);
        let (prediction, score) = best_label(&scores);
        writeln!(
            uart,
            "MODEL_FIXTURE {} prediction={} score={} all={:?}\r",
            label, prediction, score, scores
        )
        .unwrap();
    }
    writeln!(uart, "READY feature fixture complete\r").unwrap();
    loop {
        core::hint::spin_loop();
    }
}
