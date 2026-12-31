//! Auto-squelch counts its time in samples, so it has to know the rate of
//! the blocks that reach the IF chain, on every way that changes it (#1246).
use super::*;
use sdr_dsp::noise::NOISE_FLOOR_SETTLE_BLOCKS;

const NFM_IF_RATE_HZ: usize = 50_000;
/// Not a rate of any demodulator, so there is a resampler after the IF chain.
const INPUT_RATE_HZ: usize = 100_000;
const BLOCKS_PER_SECOND: usize = 50;
/// So low that settling reaches it, and 5 dB above that, which does not open
/// the gate.
const QUIET: f32 = 1e-5;
const HIGHER: f32 = 1.78e-5;
const RISE_DB: f32 = 5.0;

fn hear(radio: &mut RadioModule, block_len: usize, blocks: usize, amplitude: f32) -> f32 {
    let input = vec![Complex::new(amplitude, 0.0); block_len];
    let mut output = input.clone();
    for _ in 0..blocks {
        radio.if_chain_mut().process(&input, &mut output).unwrap();
    }
    radio.if_chain().squelch_diagnostic().noise_floor_db
}

/// The first full second replaces the level that settling ended with. It is
/// a second only at the right rate.
#[track_caller]
fn assert_a_second_has(radio: &mut RadioModule, rate_hz: usize) {
    const TOLERANCE_DB: f32 = 0.5;
    radio.set_auto_squelch_enabled(true);
    let block_len = rate_hz / BLOCKS_PER_SECOND;
    let settled = hear(radio, block_len, NOISE_FLOOR_SETTLE_BLOCKS as usize, QUIET);
    let before = hear(radio, block_len, BLOCKS_PER_SECOND - 5, HIGHER);
    assert_eq!(before.to_bits(), settled.to_bits(), "too early");
    let after = hear(radio, block_len, 10, HIGHER);
    assert!((after - settled - RISE_DB).abs() < TOLERANCE_DB, "{after}");
}

fn nfm() -> RadioModule {
    let mut radio = RadioModule::with_default_rate().unwrap();
    radio.set_mode(DemodMode::Nfm).unwrap();
    radio
}

#[test]
fn without_an_input_rate_the_blocks_come_at_the_if_rate_of_the_mode() {
    let mut radio = nfm();
    assert_a_second_has(&mut radio, NFM_IF_RATE_HZ);
}

#[test]
fn the_input_rate_is_the_rate_of_the_if_chain() {
    let mut radio = nfm();
    radio.set_input_sample_rate(INPUT_RATE_HZ as f64).unwrap();
    assert_a_second_has(&mut radio, INPUT_RATE_HZ);
}

#[test]
fn a_mode_change_keeps_the_input_rate() {
    let mut radio = RadioModule::with_default_rate().unwrap();
    radio.set_input_sample_rate(INPUT_RATE_HZ as f64).unwrap();
    radio.set_mode(DemodMode::Nfm).unwrap();
    assert_a_second_has(&mut radio, INPUT_RATE_HZ);
}

#[test]
fn a_mode_prepared_for_a_vfo_brings_its_rate_when_it_is_applied() {
    let mut radio = RadioModule::with_default_rate().unwrap();
    radio.set_input_sample_rate(INPUT_RATE_HZ as f64).unwrap();
    // One that is dropped changes nothing.
    drop(radio.prepare_vfo_mode(DemodMode::Nfm).unwrap());
    assert_a_second_has(&mut radio, INPUT_RATE_HZ);
    let (_, apply) = radio.prepare_vfo_mode(DemodMode::Nfm).unwrap();
    apply();
    assert_a_second_has(&mut radio, NFM_IF_RATE_HZ);
}

#[test]
fn an_input_rate_that_is_none_is_refused() {
    let mut radio = nfm();
    for hz in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert!(radio.set_input_sample_rate(hz).is_err(), "{hz}");
    }
    assert_a_second_has(&mut radio, NFM_IF_RATE_HZ);
}
