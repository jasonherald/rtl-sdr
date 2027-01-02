use super::*;
use sdr_dsp::noise::{NOISE_FLOOR_SETTLE_BLOCKS, PowerSquelch, SampleRate};
use sdr_types::Complex;
use std::time::Duration;

const VHF_HZ: u64 = 146_000_000;
const BLOCK: usize = 480; // 10 ms

fn at(frequency_hz: u64) -> LevelKey {
    LevelKey::new(frequency_hz, DemodMode::Nfm, 12_500.0)
}

/// What a visit says of a channel at `db`, which is on static if `rose`.
fn heard(db: f32, rose: bool) -> ChannelLevel {
    const STATIC_BLOCKS: u32 = 400;
    let rate = SampleRate::new(48_000.0).expect("a valid rate");
    let mut gate = PowerSquelch::new(0.0, rate);
    gate.set_carrier_expected(true);
    gate.set_auto_squelch(true);
    gate.begin_visit(None, Duration::ZERO);
    let mut seed = 1_u32;
    let mut play = |blocks: u32, db: f32| {
        for _ in 0..blocks {
            let mut block = [Complex::default(); BLOCK];
            for sample in &mut block {
                let mut part = || {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    f32::from((seed >> 16).to_le_bytes()[0]) / 128.0 - 1.0
                };
                *sample = Complex::new(part(), part()) * 10_f32.powf(db / 20.0);
            }
            let input = block;
            gate.process(&input, &mut block).expect("equal lengths");
        }
    };
    play(NOISE_FLOOR_SETTLE_BLOCKS + 1, db);
    if rose {
        play(STATIC_BLOCKS, db + 20.0);
    }
    let level = gate.end_visit().expect("it has settled");
    assert_eq!(level.background_rose(), rose);
    level
}

#[test]
fn a_channel_starts_from_its_own_level_and_no_other() {
    let mut table = QuietLevels::default();
    table.remember(at(VHF_HZ), heard(-60.0, false));
    table.remember(at(VHF_HZ + 25_000), heard(-70.0, false));
    let level = |key| table.get(&key).map(ChannelLevel::level_db);
    let (first, second) = (level(at(VHF_HZ)), level(at(VHF_HZ + 25_000)));
    assert!(first > second && second.is_some());
    for other in [
        at(VHF_HZ + 12_500),
        LevelKey::new(VHF_HZ, DemodMode::Am, 12_500.0),
        LevelKey::new(VHF_HZ, DemodMode::Nfm, 25_000.0),
    ] {
        assert!(level(other).is_none(), "{other:?}");
    }
}

#[test]
fn a_louder_background_forgets_the_others_once_for_each_channel_in_turn() {
    let mut table = QuietLevels::default();
    let [a, b, c] = [0, 1, 2].map(|n| at(VHF_HZ + n * 25_000));
    let (quiet, rose) = (heard(-60.0, false), heard(-60.0, true));
    let fill = |table: &mut QuietLevels| {
        for key in [a, b, c] {
            table.remember(key, quiet.clone());
        }
    };
    for (key, left, why) in [
        (a, 1, "the first"),
        (a, 3, "the same again"),
        (b, 1, "another"),
        (a, 1, "no longer the last"),
    ] {
        fill(&mut table);
        table.remember(key, rose.clone());
        assert_eq!(table.len(), left, "{why}");
        assert!(table.get(&key).is_some(), "{why}");
    }
    // A new setting starts from nothing.
    table.clear();
    fill(&mut table);
    table.remember(a, rose);
    assert_eq!(table.len(), 1);
}

/// A channel that only hisses now and then is quiet again in between.
#[test]
fn a_second_rise_that_the_same_channel_finds_forgets_the_others_too() {
    let mut table = QuietLevels::default();
    let [a, b] = [at(VHF_HZ), at(VHF_HZ + 25_000)];
    for (before_db, left) in [(-60.0, 1), (-40.0, 1), (-35.0, 2)] {
        table.remember(a, heard(before_db, false));
        table.remember(b, heard(before_db, false));
        table.remember(a, heard(before_db, true));
        assert_eq!(table.len(), left, "{before_db}");
    }
}

#[test]
fn the_table_is_bounded_and_drops_the_channel_visited_longest_ago() {
    let mut table = QuietLevels::default();
    let level = heard(-60.0, false);
    let channel = |n: usize| at(VHF_HZ + n as u64 * 12_500);
    for n in 0..MAX_CHANNELS {
        table.remember(channel(n), level.clone());
    }
    table.remember(channel(0), level.clone());
    table.remember(channel(MAX_CHANNELS), level);
    assert_eq!(table.len(), MAX_CHANNELS);
    let known = |n| table.get(&channel(n)).is_some();
    assert!(known(0) && !known(1) && known(2) && known(MAX_CHANNELS));
    table.clear();
    assert!(table.is_empty());
}

const LOOK: Duration = Duration::from_millis(40);

#[test]
fn a_full_table_keeps_the_channels_that_it_measures() {
    let mut table = QuietLevels::default();
    let channel = |n: usize| at(VHF_HZ + 12_500 * u64::try_from(n).expect("a small number"));
    for _ in 0..3 {
        for n in 0..=MAX_CHANNELS {
            table.observe(channel(n), -60.0, LOOK);
        }
    }
    assert_eq!(table.len(), MAX_CHANNELS);
    assert!(table.get(&channel(MAX_CHANNELS)).is_none());
    for n in [0, MAX_CHANNELS - 1] {
        assert!(table.get(&channel(n)).is_some_and(ChannelLevel::is_known));
    }
}
