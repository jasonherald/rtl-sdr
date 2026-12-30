//! A reply starts 250 ms after the previous transmission. Only 70 ms
//! remain in the 300 ms hang once the real IF closing delay is included.
use super::*;
use TranscriptionInput::{ChannelChanged, Samples, SquelchClosed, SquelchOpened};

const GAP_READS: usize = 25;
const IN_BAND: Modulation = Steady(VOICE_HZ);

fn call(voice: VoiceSquelchMode, tone: bool) -> (Visit, usize) {
    let (device, setting, audio) = if voice == SYLLABIC {
        (Off, Some(voice), Syllables)
    } else {
        (voice, None, IN_BAND)
    };
    let mut scan = Visit::with_hang(Mode::Cluster, device, setting, tone, 300);
    let end = if tone { 170 } else { 50 };
    scan.send(audio, tone.then_some(118.8), START, end);
    for _ in 0..end {
        read_block(&mut scan.rig);
    }
    let hz = bookmark(OFFSET).key.frequency_hz;
    assert_eq!(audible_owner(&scan.rig.state), Some(hz));
    let mut events = scan.transcript.try_iter();
    assert!(matches!(events.next(), Some(ChannelChanged(Some(key))) if key.frequency_hz == hz));
    assert!(matches!(events.next(), Some(SquelchOpened)));
    assert!(matches!(events.next(), Some(Samples(_))));
    assert!(events.all(|event| matches!(event, Samples(_))));
    (scan, end)
}

fn reply(voice: VoiceSquelchMode, audio: Modulation, tone: Option<f64>, length: usize) -> Visit {
    let (mut scan, end) = call(voice, tone.is_some());
    for _ in 0..GAP_READS {
        read_block(&mut scan.rig);
    }
    // The first call can have an audio tail before the IF gate closes.
    // Expect one close and no subsequent PCM or change of owner.
    let mut events = scan
        .transcript
        .try_iter()
        .skip_while(|e| matches!(e, Samples(_)));
    assert!(matches!(events.next(), Some(SquelchClosed)));
    assert!(events.next().is_none());
    assert_silence(&scan.rig.state);
    let start = end + GAP_READS;
    scan.send(audio, tone, start, start + length);
    scan
}

fn wait_muted(scan: &mut Visit, reads: usize) {
    let center = scan.rig.state.center_freq.to_bits();
    let owner = scan
        .rig
        .state
        .transcription
        .owner
        .clone()
        .expect("first call");
    for read in 1..=reads {
        read_block(&mut scan.rig);
        let state = &scan.rig.state;
        assert_eq!(
            state.center_freq.to_bits(),
            center,
            "retuned at read {read}"
        );
        assert!(Arc::ptr_eq(
            state.transcription.owner.as_ref().expect("owner"),
            &owner
        ));
        assert_silence(state);
        assert!(
            scan.transcript.try_iter().next().is_none(),
            "early event at read {read}"
        );
    }
}

fn expect_audio(mut scan: Visit, first: usize) {
    wait_muted(&mut scan, first - 1);
    read_block(&mut scan.rig);
    assert_eq!(
        audible_owner(&scan.rig.state),
        Some(bookmark(OFFSET).key.frequency_hz)
    );
    let mut events = scan.transcript.try_iter();
    assert!(matches!(events.next(), Some(SquelchOpened)));
    assert!(matches!(events.next(), Some(Samples(pcm)) if pcm.iter().any(|&s| s != 0.0)));
    assert!(events.next().is_none());
}

fn expect_departure(mut scan: Visit, departure: usize) {
    let center = scan.rig.state.center_freq.to_bits();
    wait_muted(&mut scan, departure - 1);
    read_block(&mut scan.rig);
    assert_ne!(scan.rig.state.center_freq.to_bits(), center);
    assert_silence(&scan.rig.state);
    let mut events = scan.transcript.try_iter();
    assert!(matches!(events.next(), Some(ChannelChanged(None))));
    assert!(events.next().is_none());
}

#[test]
fn a_reply_keeps_the_bookmark_until_its_own_voice_opens() {
    // One 100 ms voice decision and one verified audio block.
    expect_audio(reply(SNR, IN_BAND, None, 115), 11);
    expect_audio(reply(SYLLABIC, Syllables, None, 115), 11);
    expect_audio(reply(Off, IN_BAND, None, 115), 2);
}

#[test]
fn a_pause_before_speaking_does_not_shorten_a_two_second_hang() {
    for (mode, first) in [(Mode::Sequential, 10), (Mode::Cluster, 11)] {
        let mut scan = Visit::with_hang(mode, SNR, None, false, 2_000);
        scan.send(IN_BAND, None, START, 50);
        for _ in 0..75 {
            read_block(&mut scan.rig);
        }
        let mut events = scan.transcript.try_iter();
        assert!(events.any(|e| matches!(e, SquelchOpened)));
        assert!(events.any(|e| matches!(e, SquelchClosed)));
        // Sequential sends the previous call's Auto Break tail until
        // the new carrier arrives. Neither path can send the reply yet.
        for tail in events {
            assert_eq!(mode, Mode::Sequential);
            assert!(matches!(tail, Samples(_)));
        }
        // The reply carrier is present for 500 ms before voice begins.
        // Its 350 ms allowance has elapsed but the normal hang has not.
        scan.send(OUTSIDE, None, 75, 125);
        wait_muted(&mut scan, 50);
        scan.send(IN_BAND, None, 125, 200);
        assert_eq!(scan.first_audio(15), first, "{mode:?}");
    }
}

#[test]
fn rejected_and_interrupted_replies_do_not_reopen_the_transcript() {
    // First IF report at 10 ms plus one 350 ms voice check.
    expect_departure(reply(SNR, OUTSIDE, None, 115), 36);
    expect_departure(reply(SYLLABIC, IN_BAND, None, 115), 36);
    // A 60 ms burst drops out during verification. Leave on IF closure.
    expect_departure(reply(SNR, IN_BAND, None, 6), 8);
}

#[test]
fn a_reply_requires_both_fresh_tone_and_voice_within_one_tone_budget() {
    expect_audio(reply(SNR, IN_BAND, Some(118.8), 190), 121);
    expect_departure(reply(SNR, IN_BAND, Some(123.0), 190), 174);
    expect_departure(reply(SNR, OUTSIDE, Some(118.8), 190), 174);
}

#[test]
fn losing_voice_on_the_same_carrier_does_not_extend_hang() {
    let (mut scan, end) = call(SNR, false);
    scan.send(OUTSIDE, None, end, end + 150);
    let closed = (1..=60).find(|_| {
        read_block(&mut scan.rig);
        scan.transcript
            .try_iter()
            .any(|e| matches!(e, SquelchClosed))
    });
    assert_eq!(closed, Some(50), "500 ms voice hold");
    assert_silence(&scan.rig.state);
    expect_departure(scan, 30);
}
