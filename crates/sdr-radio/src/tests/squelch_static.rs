//! Auto-squelch closes on static within seconds where a signal would have a
//! carrier, and leaves speech without one alone (#1246).
use super::*;
use sdr_dsp::noise::NOISE_FLOOR_SETTLE_BLOCKS;

const INPUT_RATE_HZ: usize = 50_000;
const BLOCKS_PER_SECOND: usize = 50;
const BLOCK_LEN: usize = INPUT_RATE_HZ / BLOCKS_PER_SECOND;
const QUIET: f32 = 1e-5;
/// 15 dB above that.
const LOUDER: f32 = 5.6e-5;
/// Longer than the three seconds of static, and far from the ten seconds
/// after which a mode without a carrier closes on anything.
const SECONDS: usize = 5;

/// Uniform noise from a fixed seed.
struct Noise(u32);

impl Noise {
    fn next(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let [a, b, ..] = self.0.to_be_bytes();
        f32::from(i16::from_be_bytes([a, b])) / 32_768.0
    }

    /// Whether the gate is open after so many blocks.
    fn play(&mut self, radio: &mut RadioModule, blocks: usize, amplitude: f32) -> bool {
        let mut input = vec![Complex::default(); BLOCK_LEN];
        let mut output = input.clone();
        for _ in 0..blocks {
            input.fill_with(|| Complex::new(self.next() * amplitude, self.next() * amplitude));
            radio.if_chain_mut().process(&input, &mut output).unwrap();
        }
        radio.if_chain().squelch_open()
    }
}

/// Whether static that gets louder at once closes the gate again.
#[track_caller]
fn closes_on_static(radio: &mut RadioModule) -> bool {
    radio.set_input_sample_rate(INPUT_RATE_HZ as f64).unwrap();
    radio.set_auto_squelch_enabled(true);
    let mut noise = Noise(0x452f_3d90);
    let settling = NOISE_FLOOR_SETTLE_BLOCKS as usize;
    assert!(!noise.play(radio, settling + 2 * BLOCKS_PER_SECOND, QUIET));
    assert!(noise.play(radio, BLOCKS_PER_SECOND, LOUDER));
    !noise.play(radio, (SECONDS - 1) * BLOCKS_PER_SECOND, LOUDER)
}

#[test]
fn only_the_modes_whose_signals_have_a_carrier_close_on_static() {
    let mut radio = RadioModule::with_default_rate().unwrap();
    assert!(closes_on_static(&mut radio), "the mode of a new module");
    for (mode, closes) in [
        (DemodMode::Usb, false),
        (DemodMode::Nfm, true),
        (DemodMode::Lsb, false),
        (DemodMode::Am, true),
        (DemodMode::Usb, false),
        (DemodMode::Wfm, true),
    ] {
        radio.set_mode(mode).unwrap();
        assert_eq!(closes_on_static(&mut radio), closes, "{mode:?}");
    }
}

#[test]
fn no_other_mode_has_a_squelch() {
    for (mode, squelch, carrier) in [
        (DemodMode::Wfm, true, true),
        (DemodMode::Nfm, true, true),
        (DemodMode::Am, true, true),
        (DemodMode::Usb, true, false),
        (DemodMode::Lsb, true, false),
        (DemodMode::Dsb, false, false),
        (DemodMode::Cw, false, false),
        (DemodMode::Raw, false, false),
        (DemodMode::Lrpt, false, false),
        (DemodMode::Wefax, false, false),
    ] {
        let demod = create_demodulator(mode).unwrap();
        let config = demod.config();
        assert_eq!(config.squelch_allowed, squelch, "{mode:?}");
        assert_eq!(config.carrier_expected, carrier, "{mode:?}");
    }
}
