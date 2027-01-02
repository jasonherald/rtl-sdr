//! The summaries of the decoders, from blocks through
//! the real controller. Counts that need a real signal are set by hand.
use super::*;
use crate::controller::activity_log::{Log, Part, Totals, frames, messages, packets};
use crate::controller::tests::source_lines::{assert_fields, clock, lines, only, wait};
use sdr_orbcomm::demod::{RRC_ALPHA, RRC_SPAN_SYMBOLS, rrc_taps};
use sdr_orbcomm::packet::{PacketType, fletcher16_check_bytes};
use sdr_radio::lrpt_decoder::FecStats;
use sdr_types::diag::HEALTH_SUMMARY_INTERVAL;
use sdr_types::log_capture::{LogLine, capture};
use tracing::Level;

const DECODER: &str = "decoder summary";
const ORBCOMM_BAND_CENTER_HZ: f64 = 137_500_000.0;
/// The rate of the Orbcomm signal, and what one of its 4800 bits has of it.
const RATE_HZ: f64 = 96_000.0;
const SAMPLES_PER_BIT: usize = 20;

/// A receiver whose first period has begun.
pub(in crate::controller::tests) fn logging()
-> (DspState, mpsc::Sender<DspToUi>, mpsc::Receiver<DspToUi>) {
    let (mut state, tx, rx) = playing();
    state.clock = clock;
    state.sink.offline = true;
    capture("info,diag=debug", || read_block(&mut state, &tx));
    (state, tx, rx)
}

/// The lines of a block at the end of the period.
pub(in crate::controller::tests) fn period(
    state: &mut DspState,
    tx: &mpsc::Sender<DspToUi>,
    message: &str,
) -> Vec<LogLine> {
    wait(HEALTH_SUMMARY_INTERVAL);
    lines(message, || read_block(state, tx))
}

#[test]
fn a_summary_has_only_what_is_new_and_a_quiet_period_has_none() {
    let (mut state, tx, _rx) = logging();
    state.sstv.pass_stats.vis_count = 1;
    state.sstv.pass_stats.lines_decoded = 30;
    let early = lines(DECODER, || read_block(&mut state, &tx));
    assert!(early.is_empty(), "{early:?}");
    let line = only(period(&mut state, &tx, DECODER));
    assert_eq!(line.level, Level::DEBUG);
    assert_eq!(line.target, "diag::decode");
    assert_fields(
        &line,
        &[
            ("decoder", Some("sstv")),
            ("period_ms", Some("5000")),
            ("headers", Some("1")),
            ("lines", Some("30")),
            ("images", Some("0")),
            ("reason", None),
        ],
    );
    let quiet = period(&mut state, &tx, DECODER);
    assert!(quiet.is_empty(), "{quiet:?}");
    state.sstv.pass_stats.lines_decoded = 42;
    let line = only(period(&mut state, &tx, DECODER));
    assert_fields(&line, &[("headers", Some("0")), ("lines", Some("12"))]);
}

#[test]
fn no_summary_is_written_or_timed_while_nobody_listens() {
    let (mut state, tx, _rx) = playing();
    state.clock = clock;
    // The second time, a period had begun before the log was switched off.
    for _ in 0..2 {
        let ((), quiet) = capture("info", || {
            for _ in 0..3 {
                state.wefax.lines += 1;
                read_block(&mut state, &tx);
                wait(HEALTH_SUMMARY_INTERVAL);
            }
        });
        assert!(quiet.iter().all(|line| !line.target.starts_with("diag")));
        // The first block that is logged begins the period, and what came
        // before it is not told.
        let first = lines(DECODER, || read_block(&mut state, &tx));
        assert!(first.is_empty(), "{first:?}");
        state.wefax.lines += 2;
        let line = only(period(&mut state, &tx, DECODER));
        assert_eq!(line.field("lines"), Some("2"));
    }
}

/// The log is off at the end of one pass and on again before the next block.
#[test]
fn a_pass_that_ends_unseen_is_not_taken_from_the_next_one() {
    let (mut state, tx, _rx) = logging();
    state.sstv.pass_stats.lines_decoded = 200;
    assert_eq!(period(&mut state, &tx, DECODER).len(), 1);
    handle_command(&mut state, &tx, UiToDsp::ResetImagingDecoders);
    state.sstv.pass_stats.lines_decoded = 3;
    let line = only(period(&mut state, &tx, DECODER));
    assert_eq!(line.field("lines"), Some("3"));
}

/// The counts of a decoder that began in the middle of a period do not claim
/// the time of the one before it.
#[test]
fn a_decoder_that_begins_again_is_timed_from_there() {
    const BEFORE: Duration = Duration::from_secs(2);
    let (mut state, tx, _rx) = logging();
    wait(BEFORE);
    let end = lines(DECODER, || {
        handle_command(&mut state, &tx, UiToDsp::ResetImagingDecoders);
    });
    assert!(end.is_empty(), "{end:?}");
    state.wefax.lines += 4;
    wait(HEALTH_SUMMARY_INTERVAL.saturating_sub(BEFORE));
    let line = only(lines(DECODER, || read_block(&mut state, &tx)));
    assert_fields(&line, &[("period_ms", Some("3000")), ("lines", Some("4"))]);
    state.wefax.lines += 4;
    let line = only(period(&mut state, &tx, DECODER));
    assert_eq!(line.field("period_ms"), Some("5000"));
}

/// Nothing was seen of what a decoder counted before the log was on.
#[test]
fn an_end_before_the_first_block_has_no_summary() {
    let (mut state, tx, _rx) = playing();
    state.wefax.lines = 9;
    let all = lines(DECODER, || {
        handle_command(&mut state, &tx, UiToDsp::ResetImagingDecoders);
    });
    assert!(all.is_empty(), "{all:?}");
}

/// Each counter of the engine in its own field: no two of them are equal.
#[test]
fn every_counter_is_told_as_what_it_is() {
    let (mut state, tx, _rx) = logging();
    state.apt.clear_lines = 31;
    state.sstv.pass_stats = SstvPassStats {
        vis_count: 51,
        vis_fallback_count: 52,
        sync_start_count: 53,
        lines_decoded: 54,
        image_complete_count: 55,
        noise_images_dropped: 56,
    };
    (state.wefax.lines, state.wefax.charts) = (61, 62);
    let [apt, sstv, wefax] = period(&mut state, &tx, DECODER).try_into().unwrap();
    assert_fields(&apt, &[("clear_lines", Some("31"))]);
    assert_fields(
        &sstv,
        &[
            ("headers", Some("51")),
            ("fallback_starts", Some("52")),
            ("sync_starts", Some("53")),
            ("lines", Some("54")),
            ("images", Some("55")),
            ("noise_images", Some("56")),
        ],
    );
    assert_fields(&wefax, &[("lines", Some("61")), ("charts", Some("62"))]);
    let fec = FecStats {
        cadus_decoded: 42,
        cadus_failed: 43,
        rotation_locks: 44,
        rotation_rehunts: 45,
        sync_timeouts: 46,
    };
    assert_eq!(frames(41, &fec), [41, 42, 43, 44, 45, 46]);
}

/// Each count in its own field: no two of them are equal.
#[test]
fn every_count_has_its_field() {
    let totals = Totals {
        acars: [11, 12],
        orbcomm: [21, 22, 23],
        apt: [31],
        lrpt: [41, 42, 43, 44, 45, 46],
        sstv: [51, 52, 53, 54, 55, 56],
        wefax: [61, 62],
        audio: [71, 72, 73, 74, 75, 76, 77],
    };
    let cases: [(Part, &str); 7] = [
        (Part::Acars, "messages outputs_dropped"),
        (Part::Orbcomm, "packets repaired checksum_failed"),
        (Part::Apt, "clear_lines"),
        (
            Part::Lrpt,
            "lines frames_decoded frames_failed rotation_locks rotation_rehunts sync_timeouts",
        ),
        (
            Part::Sstv,
            "headers fallback_starts sync_starts lines images noise_images",
        ),
        (Part::Wefax, "lines charts"),
        (
            Part::Audio,
            "overrun_samples silence_samples silence_gaps transcript_blocks transcript_dropped tap_blocks \
             tap_dropped",
        ),
    ];
    for (tens, (part, names)) in (1_u32..).zip(cases) {
        let line = only(lines("", || {
            Log::new().report(part, &totals, clock(), None);
        }));
        for (ones, name) in (1..).zip(names.split_whitespace()) {
            let value = (10 * tens + ones).to_string();
            assert_eq!(line.field(name), Some(value.as_str()), "{name} in {line:?}");
        }
    }
}

#[test]
fn an_orbcomm_bank_that_is_built_again_says_what_the_old_one_was_for() {
    let (mut state, tx, _rx) = logging();
    state.center_freq = ORBCOMM_BAND_CENTER_HZ;
    handle_command(&mut state, &tx, UiToDsp::SetOrbcommEnabled(true));
    read_block(&mut state, &tx);
    let built = lines("Orbcomm geometry changed", || {
        state.center_freq += 1_000.0;
        read_block(&mut state, &tx);
    });
    assert_fields(
        &only(built),
        &[
            ("from_center_hz", Some("137500000")),
            ("center_hz", Some("137501000")),
        ],
    );
}

/// Sync packets of a satellite on the middle of a span of `RATE_HZ`.
fn orbcomm_signal() -> Vec<Complex> {
    const PACKETS: usize = 25;
    let mut packet = vec![PacketType::Sync.header_byte(), 1, 2, 3, 4, 5, 6, 7, 8, 9];
    let (first, second) = fletcher16_check_bytes(&packet);
    packet.extend([first, second]);
    let pulse = rrc_taps(RRC_ALPHA, SAMPLES_PER_BIT, RRC_SPAN_SYMBOLS);
    let bits = PACKETS * packet.len() * 8;
    let mut signal = vec![Complex::default(); bits * SAMPLES_PER_BIT + pulse.len()];
    let mut symbol = Complex::new(1.0, 0.0);
    for bit in 0..bits {
        let one = packet[bit / 8 % packet.len()] >> (bit % 8) & 1 == 1;
        symbol = symbol * Complex::new(0.0, if one { 1.0 } else { -1.0 });
        for (out, &tap) in signal[bit * SAMPLES_PER_BIT..].iter_mut().zip(&pulse) {
            *out += symbol * tap;
        }
    }
    signal
}

/// A bank that has decoded packets gives way to one for another center.
#[test]
fn a_bank_that_is_built_again_first_tells_what_the_old_one_counted() {
    let (mut state, tx, _rx) = logging();
    handle_command(&mut state, &tx, UiToDsp::SetOrbcommEnabled(true));
    let center_hz = sdr_orbcomm::ORBCOMM_CHANNELS_HZ[2];
    let mut bank = sdr_orbcomm::ChannelBank::new(RATE_HZ, center_hz, &[center_hz]).unwrap();
    bank.process(&orbcomm_signal(), &mut Vec::new());
    let [good, _, _] = packets(&bank.stats());
    assert!(good > 4, "{good}");
    state.orbcomm.bank = Some(bank);
    state.orbcomm.geometry = Some((RATE_HZ, center_hz));
    let line = only(lines(DECODER, || read_block(&mut state, &tx)));
    assert_fields(
        &line,
        &[
            ("decoder", Some("orbcomm")),
            ("packets", Some(&good.to_string())),
            ("reason", Some("retuned")),
        ],
    );
}

#[test]
fn a_bank_is_counted_over_all_its_channels() {
    let bank =
        sdr_acars::ChannelBank::new(ACARS_SOURCE_RATE_HZ, ACARS_CENTER_HZ, &US_SIX_CHANNELS_HZ);
    let mut channels = bank.unwrap().channels().to_vec();
    channels[0].msg_count = 2;
    channels[3].msg_count = 5;
    assert_eq!(messages(&channels), 7);
    let channel = |packets_ok, repaired, checksum_fail| sdr_orbcomm::ChannelStats {
        freq_hz: ORBCOMM_BAND_CENTER_HZ,
        in_span: true,
        packets_ok,
        checksum_fail,
        repaired,
    };
    assert_eq!(packets(&[channel(5, 1, 2), channel(10, 3, 4)]), [15, 4, 6]);
}

/// Chart lines that came after the last summary are not lost at the stop.
#[test]
fn the_end_of_a_session_or_a_pass_tells_the_rest() {
    for (command, reason) in [
        (UiToDsp::Stop, "source_stopped"),
        (UiToDsp::ResetImagingDecoders, "between_passes"),
    ] {
        let (mut state, tx, _rx) = logging();
        wait(Duration::from_secs(2));
        state.wefax.lines += 7;
        state.wefax.charts += 1;
        let line = only(lines(DECODER, || handle_command(&mut state, &tx, command)));
        assert_fields(
            &line,
            &[
                ("decoder", Some("wefax")),
                ("period_ms", Some("2000")),
                ("lines", Some("7")),
                ("charts", Some("1")),
                ("reason", Some(reason)),
            ],
        );
    }
}

/// The counters of a pass start at zero. What the next one counts is new,
/// even if it is less.
#[test]
fn a_pass_is_counted_from_zero() {
    let (mut state, tx, _rx) = logging();
    state.sstv.pass_stats.lines_decoded = 200;
    let ended = only(lines(DECODER, || {
        handle_command(&mut state, &tx, UiToDsp::ResetImagingDecoders);
    }));
    assert_eq!(ended.field("lines"), Some("200"));
    state.sstv.pass_stats.lines_decoded = 3;
    assert_eq!(
        only(period(&mut state, &tx, DECODER)).field("lines"),
        Some("3")
    );
}

#[test]
fn lrpt_lines_are_counted_and_a_new_decoder_ends_the_count() {
    /// One group of image lines.
    const MCU_SIDE: usize = 8;
    let image = sdr_radio::lrpt_image::LrptImage::new();
    let other = LrptDownlink::new(sdr_dsp::lrpt::LrptMode::Qpsk, false);
    let pass = UiToDsp::BeginLrptPass {
        image: image.clone(),
        from_wefax: false,
    };
    for (command, reason) in [
        (UiToDsp::SetLrptDownlink(other), "downlink_changed"),
        (pass, "pass_begun"),
    ] {
        let (mut state, tx, _rx) = logging();
        let mut decoder = LrptDecoder::new(image.clone(), state.lrpt.downlink).unwrap();
        let group = [[200_u8; MCU_SIDE]; MCU_SIDE];
        decoder.assembler_mut().place_mcu(64, 0, 0, &group);
        decoder.flush_pending_lines();
        state.lrpt.decoder = Some(decoder);
        let line = only(lines(DECODER, || handle_command(&mut state, &tx, command)));
        let count = MCU_SIDE.to_string();
        assert_fields(
            &line,
            &[
                ("decoder", Some("lrpt")),
                ("lines", Some(&count)),
                ("reason", Some(reason)),
            ],
        );
    }
}

/// A weather picture through the demodulator: each line begins with the
/// seven pulses of its sync.
#[test]
fn a_clear_weather_picture_is_counted_and_silence_is_not() {
    use std::f32::consts::TAU;
    const RATE_HZ: f32 = 50_000.0;
    const SAMPLES: usize = 200_000;
    const LINE_PIXELS: u16 = 2_080;
    /// Of 4160 pixels a second, in parts of a pixel.
    const STEP: u16 = 52;
    const STEPS_PER_PIXEL: u16 = 625;
    /// Of a subcarrier at 2400 Hz, in parts of a turn.
    const TURN: u16 = 6;
    const TURNS: u16 = 125;
    const DEVIATION_HZ: f32 = 4_000.0;
    let (mut state, tx, _rx) = logging();
    handle_command(
        &mut state,
        &tx,
        UiToDsp::SetDemodMode(sdr_types::DemodMode::Nfm),
    );
    let rate_hz = state.radio.demod_config().if_sample_rate;
    assert_eq!(rate_hz.to_bits(), f64::from(RATE_HZ).to_bits());
    let mut feed = |level: fn(u16) -> f32| {
        let (mut pixel, mut part, mut turn, mut phase) = (0, 0, 0, 0.0_f32);
        let iq: Vec<Complex> = std::iter::repeat_with(|| {
            part += STEP;
            pixel = (pixel + part / STEPS_PER_PIXEL) % LINE_PIXELS;
            part %= STEPS_PER_PIXEL;
            turn = (turn + TURN) % TURNS;
            let signal = level(pixel) * (TAU * f32::from(turn) / f32::from(TURNS)).sin();
            phase = (phase + TAU * DEVIATION_HZ * signal / RATE_HZ) % TAU;
            Complex::new(phase.cos(), phase.sin())
        })
        .take(SAMPLES)
        .collect();
        for block in iq.chunks(4_096) {
            let room = state.radio.max_output_samples(block.len());
            state.bufs.audio.resize(room, Stereo::default());
            let count = state.radio.process(block, &mut state.bufs.audio).unwrap();
            apt_decode_tap(&mut state, &tx, count);
        }
        state.apt.clear_lines
    };
    assert_eq!(feed(|_| 0.0), 0);
    let clear = feed(|pixel| match pixel {
        4..32 if pixel % 4 < 2 => 0.9,
        0..39 => 0.1,
        _ => 0.5,
    });
    assert!((4..=8).contains(&clear), "{clear}");
}

#[test]
fn a_wefax_state_and_its_signal_are_told_when_they_change() {
    let (mut state, tx, _rx) = logging();
    handle_command(
        &mut state,
        &tx,
        UiToDsp::SetDemodMode(sdr_types::DemodMode::Wefax),
    );
    let all = capture("info,diag=debug", || {
        read_block(&mut state, &tx);
        read_block(&mut state, &tx);
    })
    .1;
    let of = |message: &str| {
        only(
            all.iter()
                .filter(|l| l.message == message)
                .cloned()
                .collect(),
        )
    };
    let changed = of("WEFAX decoder state changed");
    assert_eq!(changed.target, "diag::decode");
    assert_fields(&changed, &[("to", Some("Idle"))]);
    assert_fields(&of("WEFAX signal"), &[("present", Some("false"))]);
}
