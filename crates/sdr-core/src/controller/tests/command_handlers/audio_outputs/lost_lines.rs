//! The log lines of the audio path: what the taps got and lost, who took the
//! audio from the transcription, and a sink that refuses blocks.
use super::super::wideband_taps::counted_lines::{logging, period};
use super::*;
use crate::controller::activity_log::{Log, Part, Totals, sound};
use crate::controller::tests::source_lines::{assert_fields, clock, lines, only, wait};
use sdr_sink_audio::Losses;
use sdr_types::log_capture::capture;
use tracing::Level;

const AUDIO: &str = "audio summary";

/// Something that ends the sink.
type End = fn(&mut DspState, &mpsc::Sender<DspToUi>);

#[test]
fn the_taps_say_what_they_took_and_what_they_had_no_room_for() {
    let (mut state, tx, _rx) = logging();
    let (tap, _speech) = mpsc::sync_channel(1);
    handle_command(&mut state, &tx, UiToDsp::EnableAudioTap(tap));
    let (tap, _worker) = mpsc::sync_channel(2);
    handle_command(&mut state, &tx, UiToDsp::EnableTranscription(tap));
    let early = lines(AUDIO, || {
        for _ in 0..4 {
            read_block(&mut state, &tx);
        }
    });
    assert!(early.is_empty(), "{early:?}");
    let line = only(period(&mut state, &tx, AUDIO));
    assert_eq!(
        (line.level, line.target.as_str()),
        (Level::DEBUG, "diag::audio")
    );
    assert_fields(
        &line,
        &[
            ("transcript_blocks", Some("2")),
            ("transcript_dropped", Some("2")),
            ("tap_blocks", Some("1")),
            ("tap_dropped", Some("3")),
            ("silence_samples", Some("0")),
            ("silence_gaps", Some("0")),
        ],
    );
}

/// A boundary that finds no room keeps the audio after it out as well.
#[test]
fn a_block_behind_a_boundary_without_room_counts_as_dropped() {
    let (mut state, _tx, _rx) = logging();
    let (tap, _worker) = mpsc::sync_channel(0);
    state.transcription.tx = Some(tap);
    state.transcription.boundary_pending = true;
    state.bufs.audio = vec![Stereo::default()];
    transcription::send_block(&mut state, true, 1);
    transcription::send_cluster(&mut state, true, &[Stereo::default()]);
    transcription::send_cluster(&mut state, false, &[Stereo::default()]);
    assert_eq!(state.transcription.blocks_dropped, 2);
}

/// While the scanner is muted, and after a tune that failed, no audio is
/// meant for the transcription. A queue without room loses none of it.
#[test]
fn a_block_that_would_not_be_sent_is_not_dropped() {
    for (muted, retune_failed, dropped) in [(true, false, 0), (false, true, 0), (false, false, 1)] {
        let (mut state, _tx, _rx) = logging();
        let (tap, _worker) = mpsc::sync_channel(0);
        state.transcription.tx = Some(tap);
        state.transcription.boundary_pending = true;
        state.scan.muted = muted;
        state.scan.retune_failed = retune_failed;
        state.bufs.audio = vec![Stereo::default()];
        transcription::send_block(&mut state, true, 1);
        assert_eq!(state.transcription.blocks_dropped, dropped);
    }
}

/// It is sent as before, and has nothing that could be lost.
#[test]
fn a_block_without_samples_is_not_counted() {
    for (room, pending) in [(1, false), (0, false), (0, true)] {
        let (mut state, _tx, _rx) = logging();
        let (tap, _worker) = mpsc::sync_channel(room);
        state.transcription.tx = Some(tap);
        state.transcription.squelch_was_open = true;
        state.transcription.boundary_pending = pending;
        transcription::send_block(&mut state, true, 0);
        transcription::send_cluster(&mut state, true, &[]);
        let counts = (
            state.transcription.blocks_sent,
            state.transcription.blocks_dropped,
        );
        assert_eq!(counts, (0, 0), "room {room}, boundary {pending}");
    }
}

/// Each counter of the audio path in its own field, and those of the sink
/// from zero once it has ended.
#[test]
fn every_counter_of_the_audio_is_told_as_what_it_is() {
    let (mut state, _tx, _rx) = logging();
    let losses = Losses {
        overrun_samples: 71,
        silence_samples: 72,
        silence_gaps: 73,
    };
    (
        state.transcription.blocks_sent,
        state.transcription.blocks_dropped,
    ) = (74, 75);
    (state.audio_tap.blocks_sent, state.audio_tap.blocks_dropped) = (76, 77);
    let counts = sound(losses, &state.transcription, &state.audio_tap);
    assert_eq!(counts, [71, 72, 73, 74, 75, 76, 77]);

    let mut log = Log::new();
    let now = Totals {
        audio: counts,
        ..Totals::default()
    };
    let mut told = || {
        let line = only(lines(AUDIO, || {
            log.report(Part::Audio, &now, clock(), None);
        }));
        log.forget(Part::Audio);
        [
            "overrun_samples",
            "silence_samples",
            "silence_gaps",
            "tap_dropped",
        ]
        .map(|name| line.field(name).map(str::to_owned).unwrap())
    };
    assert_eq!(told(), ["71", "72", "73", "77"]);
    assert_eq!(told(), ["71", "72", "73", "0"]);
}

#[test]
fn the_engine_says_why_it_took_the_audio_from_the_transcription() {
    let dir = tempfile::tempdir().unwrap();
    let mode = UiToDsp::SetDemodMode(sdr_types::DemodMode::Am);
    for (command, reason) in [
        (UiToDsp::Stop, "source_stopped"),
        (mode, "mode_changed"),
        (
            UiToDsp::StartAudioRecording(dir.path().join("a.wav")),
            "recording",
        ),
        (
            UiToDsp::StartIqRecording(dir.path().join("iq.wav")),
            "recording",
        ),
    ] {
        let (mut state, tx, _rx) = logging();
        let (tap, _worker) = mpsc::sync_channel(2);
        handle_command(&mut state, &tx, UiToDsp::EnableTranscription(tap));
        let line = only(lines("transcription stopped", || {
            handle_command(&mut state, &tx, command);
        }));
        assert_eq!(line.field("reason"), Some(reason));
        assert!(state.transcription.tx.is_none());
    }
}

/// Every block can fail. The line comes once a second.
#[test]
fn a_sink_that_refuses_blocks_says_so_at_a_limit() {
    let (mut state, tx, _rx) = logging();
    let error = sdr_types::SinkError::InvalidParameter("test".into());
    let mut fail = || {
        lines("audio write failed", || {
            audio::handle_sink_error(&mut state, &tx, &error);
        })
    };
    let first = only(fail());
    assert!(first.field("cause").unwrap().contains("test"), "{first:?}");
    let second = fail();
    assert!(second.is_empty(), "{second:?}");
    wait(Duration::from_secs(1));
    assert_eq!(only(fail()).field("suppressed"), Some("1"));
}

/// The switch of the log file can be off in between for a day.
#[test]
fn refused_blocks_from_before_a_pause_of_the_log_are_not_told() {
    let (mut state, tx, _rx) = logging();
    let error = sdr_types::SinkError::InvalidParameter("test".into());
    let fail = |state: &mut DspState| {
        lines("audio write failed", || {
            audio::handle_sink_error(state, &tx, &error);
        })
    };
    assert_eq!(fail(&mut state).len() + fail(&mut state).len(), 1);
    capture("info", || read_block(&mut state, &tx));
    wait(Duration::from_secs(1));
    assert_eq!(only(fail(&mut state)).field("suppressed"), Some("0"));
}

/// The counts of a sink end with it.
#[test]
fn the_end_of_a_sink_tells_the_rest_and_why() {
    let died = |state: &mut DspState, tx: &mpsc::Sender<DspToUi>| {
        audio::handle_sink_error(state, tx, &sdr_types::SinkError::NotRunning);
    };
    let stop = |state: &mut DspState, tx: &mpsc::Sender<DspToUi>| {
        handle_command(state, tx, UiToDsp::Stop);
    };
    let swap = |state: &mut DspState, tx: &mpsc::Sender<DspToUi>| {
        state.running = false;
        let network = AudioSinkType::Network;
        handle_command(state, tx, UiToDsp::SetAudioSinkType(network));
    };
    let endpoint = |state: &mut DspState, tx: &mpsc::Sender<DspToUi>| {
        (state.running, state.sink.kind) = (false, AudioSinkType::Network);
        let config = UiToDsp::SetNetworkSinkConfig {
            hostname: "127.0.0.1".into(),
            port: 0,
            protocol: sdr_types::Protocol::Udp,
        };
        handle_command(state, tx, config);
    };
    // The sink has not started, so no audio server is asked for the device.
    let device = |state: &mut DspState, tx: &mpsc::Sender<DspToUi>| {
        handle_command(state, tx, UiToDsp::SetAudioDevice("test".into()));
    };
    let ends: [(End, &str); 5] = [
        (died, "sink_failed"),
        (stop, "sink_stopped"),
        (swap, "sink_changed"),
        (endpoint, "sink_changed"),
        (device, "sink_changed"),
    ];
    for (end, reason) in ends {
        let (mut state, tx, _rx) = logging();
        state.transcription.blocks_dropped = 3;
        let line = only(lines(AUDIO, || end(&mut state, &tx)));
        let expected = [("transcript_dropped", Some("3")), ("reason", Some(reason))];
        assert_fields(&line, &expected);
    }
}

/// The network sink has no device, and plays on.
#[test]
fn a_device_that_the_sink_in_use_does_not_have_ends_nothing() {
    let (mut state, tx, _rx) = logging();
    state.sink.kind = AudioSinkType::Network;
    state.transcription.blocks_dropped = 3;
    let all = lines(AUDIO, || {
        handle_command(&mut state, &tx, UiToDsp::SetAudioDevice("test".into()));
    });
    assert!(all.is_empty(), "{all:?}");
}
