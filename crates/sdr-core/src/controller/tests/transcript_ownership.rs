use super::*;
use sdr_scanner::ChannelKey;
use sdr_transcription::TranscriptionInput::{
    ChannelChanged, Samples, SquelchClosed, SquelchOpened,
};
use std::sync::Arc;
use transcription::{send_block, set_owner};

fn channel(name: &str) -> ChannelKey {
    ChannelKey {
        name: name.into(),
        frequency_hz: 146_520_000,
    }
}

fn receiver(tx: &mpsc::Sender<DspToUi>) -> DspState {
    let mut state = DspState::new(tx.clone()).unwrap();
    state.radio.set_mode(sdr_types::DemodMode::Nfm).unwrap();
    state.bufs.audio = vec![Stereo { l: 0.25, r: 0.5 }];
    state
}

#[test]
fn full_tap_retries_latest_visit_before_its_edge_and_samples() {
    let (tx, _ui) = mpsc::channel();
    let mut state = receiver(&tx);
    let (tap, worker) = mpsc::sync_channel(1);
    handle_command(&mut state, &tx, UiToDsp::EnableTranscription(tap));
    set_owner(&mut state, Some(&channel("A")));
    let first = state.transcription.owner.clone().unwrap();
    // A's boundary occupies the only slot while the scanner hops twice.
    set_owner(&mut state, Some(&channel("B")));
    send_block(&mut state, true, 1);
    set_owner(&mut state, Some(&channel("A")));
    send_block(&mut state, true, 1);
    assert!(matches!(worker.try_recv(), Ok(ChannelChanged(Some(a))) if Arc::ptr_eq(&a, &first)));

    send_block(&mut state, true, 1);
    assert!(
        matches!(worker.try_recv(), Ok(ChannelChanged(Some(revisit)))
        if revisit.name == "A" && !Arc::ptr_eq(&first, &revisit))
    );
    send_block(&mut state, true, 1);
    assert!(matches!(worker.try_recv(), Ok(SquelchOpened)));
    set_owner(&mut state, Some(&channel("A")));
    send_block(&mut state, true, 1);
    assert!(matches!(worker.try_recv(), Ok(Samples(pcm)) if pcm == [0.25, 0.5]));
    drop(worker);
    set_owner(&mut state, None);
    assert!(state.transcription.tx.is_none());
    assert!(!state.transcription.boundary_pending);
}

#[test]
fn attaching_mid_call_preserves_owner_and_manual_reception_clears_it() {
    let (tx, _ui) = mpsc::channel();
    let mut state = receiver(&tx);
    set_owner(&mut state, Some(&channel("A")));
    let a = state.transcription.owner.clone().unwrap();
    let (tap, worker) = mpsc::sync_channel(12);
    handle_command(&mut state, &tx, UiToDsp::EnableTranscription(tap));
    send_block(&mut state, true, 1);
    assert!(matches!(worker.try_recv(), Ok(ChannelChanged(Some(old))) if Arc::ptr_eq(&a, &old)));
    assert!(matches!(worker.try_recv(), Ok(SquelchOpened)));
    assert!(matches!(worker.try_recv(), Ok(Samples(pcm)) if pcm == [0.25, 0.5]));
    state.scan.muted = true;
    send_block(&mut state, true, 1);
    assert!(matches!(worker.try_recv(), Ok(SquelchClosed)));
    assert!(worker.try_recv().is_err());
    state.scan.muted = false;
    scanner::emit_scanner_active_channel(&mut state, &tx, None);
    send_block(&mut state, true, 1);
    assert!(matches!(worker.try_recv(), Ok(ChannelChanged(None))));
    assert!(matches!(worker.try_recv(), Ok(SquelchOpened)));
    assert!(matches!(worker.try_recv(), Ok(Samples(pcm)) if pcm == [0.25, 0.5]));
}

#[test]
fn scanner_omits_settle_and_idle_audio_but_preserves_the_same_channel_tail() {
    use sdr_scanner::{SETTLE_MS, ScannerEvent, ScannerState};
    let (tx, _ui) = mpsc::channel();
    let mut state = receiver(&tx);
    let (tap, worker) = mpsc::sync_channel(16);
    handle_command(&mut state, &tx, UiToDsp::EnableTranscription(tap));
    let channels = ["A", "B"].map(|name| sdr_scanner::ScannerChannel {
        key: channel(name),
        demod_mode: sdr_types::DemodMode::Nfm,
        bandwidth: 12_500.0,
        ctcss: None,
        voice_squelch: None,
        priority: 0,
        dwell_ms: 500,
        hang_ms: 250,
    });
    handle_command(
        &mut state,
        &tx,
        UiToDsp::UpdateScannerChannels(channels.to_vec()),
    );
    handle_command(&mut state, &tx, UiToDsp::SetScannerEnabled(true));
    assert!(matches!(worker.try_recv(), Ok(ChannelChanged(Some(a))) if a.name == "A"));
    send_block(&mut state, true, 1);
    let cmds = state.scan.scanner.handle_event(ScannerEvent::SampleTick {
        samples_consumed: SETTLE_MS,
        sample_rate_hz: std::num::NonZeroU32::new(1_000).unwrap(),
    });
    apply_scanner_commands(&mut state, &tx, cmds);
    send_block(&mut state, false, 1);
    assert_eq!(state.scan.scanner.state(), ScannerState::Dwelling);
    assert!(worker.try_recv().is_err());
    scanner::deliver_carrier(&mut state, &tx, true);
    send_block(&mut state, true, 1);
    scanner::deliver_carrier(&mut state, &tx, false);
    send_block(&mut state, false, 1);
    assert_eq!(state.scan.scanner.state(), ScannerState::Hanging);
    assert!(matches!(worker.try_recv(), Ok(SquelchOpened)));
    assert!(matches!(worker.try_recv(), Ok(Samples(_))));
    assert!(matches!(worker.try_recv(), Ok(SquelchClosed)));
    assert!(matches!(worker.try_recv(), Ok(Samples(pcm)) if pcm == [0.25, 0.5]));
    handle_command(&mut state, &tx, UiToDsp::SetScannerEnabled(false));
    assert!(matches!(worker.try_recv(), Ok(ChannelChanged(None))));
}

#[test]
fn the_log_gives_the_frequency_of_an_unknown_channel_and_not_its_name() {
    let (tx, _ui) = mpsc::channel();
    let mut state = receiver(&tx);
    let unknown = Some(channel("Made up"));
    let ((), lines) = sdr_types::log_capture::capture("warn", || {
        scanner::emit_scanner_active_channel(&mut state, &tx, unknown);
    });
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0].field("freq_hz"), Some("146520000"));
    assert!(!format!("{lines:?}").contains("Made up"), "{lines:?}");
}
