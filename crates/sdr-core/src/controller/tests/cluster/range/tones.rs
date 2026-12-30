//! Known-onset NFM through the real search receiver, without a radio.
use super::*;
use crate::messages::RangeTones;
use sdr_dsp::tone_detect::{CtcssReading, CtcssTone};
use sdr_transcription::TranscriptionInput;
use sdr_types::Stereo;

const CALL_READS: usize = 180;
const QUIET_READS: usize = 10;
const DEVIATION: f64 = 350.0;

fn tone(hz: f32) -> CtcssReading {
    CtcssReading::Tone(CtcssTone::from_hz(hz).expect("supported tone"))
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "bounded unit IQ and short replay"
)]
fn signal(tones: &[f64], reads: usize) -> Vec<Complex> {
    (0..(reads * READ_LEN) as u32)
        .map(|i| {
            let t = TAU * f64::from(i) / f64::from(RATE);
            let mut phase = f64::from(OFFSET) * t - DEVIATION_HZ / VOICE_HZ * (VOICE_HZ * t).cos();
            for &hz in tones {
                phase -= DEVIATION / hz * (hz * t).cos();
            }
            let (q, i) = phase.sin_cos();
            Complex::new(i as f32, q as f32) * AMPLITUDE
        })
        .collect()
}

fn push(rig: &mut Rig, iq: &[Complex]) {
    rig.state.bufs.processed[..iq.len()].copy_from_slice(iq);
    crate::controller::cluster::process(&mut rig.state, &rig.tx, iq.len());
}

fn listen(rig: &mut Rig, identify: bool) -> RangeEvents {
    rig.state.radio.set_high_pass_enabled(true);
    let (mut req, events) = request(1, pair());
    req.identify_ctcss = identify;
    rig.command(UiToDsp::StartRangeSearch(Box::new(req)));
    for _ in 0..QUIET_READS {
        push(rig, &[Complex::default(); READ_LEN]);
    }
    events
}

fn finish(rig: &mut Rig, events: &RangeEvents) -> RangeTones {
    stop(rig, 1);
    let mut starts = vec![];
    let mut ends = vec![];
    for event in events.try_iter() {
        match event.kind {
            Event::HitStarted(hit) => starts.push(hit.target),
            Event::HitEnded { target, tones, .. } => ends.push((target, tones)),
            Event::Status(_) | Event::Window { .. } | Event::Stopped => (),
            other => unreachable!("unexpected {other:?}"),
        }
    }
    assert_eq!(starts.len(), 1);
    assert_eq!(ends.len(), 1);
    assert_eq!(starts[0].frequency_hz, UPPER);
    assert_eq!(starts[0], ends[0].0);
    ends[0].1
}

#[test]
fn high_pass_does_not_hide_a_supported_tone_or_invent_one_for_a_short_call() {
    for (tones, reads, expected) in [
        (&[100.0][..], CALL_READS, tone(100.0)),
        (&[123.0], CALL_READS, tone(123.0)),
        (&[150.0], CALL_READS, tone(150.0)),
        (&[151.4], CALL_READS, tone(151.4)),
        (&[100.0, 123.0], CALL_READS, CtcssReading::Unknown),
        (&[], CALL_READS, CtcssReading::Unknown),
        (&[100.0], 80, CtcssReading::Unknown),
    ] {
        let mut rig = Rig::new(None);
        let events = listen(&mut rig, true);
        for iq in signal(tones, reads).chunks(READ_LEN) {
            push(&mut rig, iq);
        }
        let observed = events.take_progress().unwrap().tones;
        assert_eq!(observed.latest, expected, "{tones:?} {reads}");
        assert_eq!(finish(&mut rig, &events), observed);
    }
}

#[test]
fn a_reply_needs_fresh_evidence_and_conflicting_tones_remain_mixed() {
    let mut rig = Rig::new(None);
    let events = listen(&mut rig, true);
    for block in signal(&[100.0], CALL_READS).chunks(READ_LEN) {
        push(&mut rig, block);
    }
    assert_eq!(events.take_progress().unwrap().tones.latest, tone(100.0));
    for _ in 0..20 {
        push(&mut rig, &[Complex::default(); READ_LEN]);
    }
    let reply = signal(&[123.0], CALL_READS);
    for (i, block) in reply.chunks(READ_LEN).enumerate() {
        push(&mut rig, block);
        if i == 50 {
            assert_eq!(
                events.take_progress().unwrap().tones.latest,
                CtcssReading::Unknown
            );
        }
    }
    let tones = finish(&mut rig, &events);
    assert_eq!(tones.latest, tone(123.0));
    assert_eq!(tones.observed, CtcssReading::Mixed);
}

#[test]
fn an_iq_gap_and_restart_cannot_join_two_short_transmissions() {
    let iq = signal(&[100.0], 85);
    let mut rig = Rig::new(None);
    let first = listen(&mut rig, true);
    for block in iq.chunks(READ_LEN) {
        push(&mut rig, block);
    }
    let prior = first.take_progress().expect("first call");
    rig.read(Input::Gap);
    assert!(rig.state.scan.cluster.is_none());
    assert!(
        first
            .try_iter()
            .any(|event| matches!(event.kind, Event::HitEnded {
        target, tones, interrupted:true, ..
    } if target == prior.target && tones == RangeTones::default()))
    );

    let next = begin(&mut rig, 2, pair());
    for _ in 0..QUIET_READS {
        push(&mut rig, &[Complex::default(); READ_LEN]);
    }
    for block in iq.chunks(READ_LEN) {
        push(&mut rig, block);
    }
    let current = next.take_progress().expect("second call");
    assert_ne!(current.target, prior.target);
    assert_eq!(current.tones, RangeTones::default());
    stop(&mut rig, 2);
}

#[derive(PartialEq)]
enum Speech {
    Channel(Option<u64>),
    Open,
    Closed,
    Pcm(Vec<f32>),
}

#[derive(PartialEq)]
struct Playback {
    audio: Vec<Vec<Stereo>>,
    speech: Vec<Speech>,
}

fn replay(iq: &[Complex], enabled: bool) -> Playback {
    let mut rig = Rig::new(None);
    let (tx, rx) = mpsc::sync_channel(512);
    rig.command(UiToDsp::EnableTranscription(tx));
    let events = listen(&mut rig, enabled);
    let mut audio = Vec::new();
    for block in iq.chunks(READ_LEN) {
        push(&mut rig, block);
        audio.push(rig.state.bufs.audio.clone());
    }
    let expected = if enabled {
        tone(100.0)
    } else {
        CtcssReading::Unknown
    };
    assert_eq!(finish(&mut rig, &events).latest, expected);
    let speech = rx
        .try_iter()
        .map(|item| match item {
            ChannelChanged(channel) => Speech::Channel(channel.map(|c| c.frequency_hz)),
            SquelchOpened => Speech::Open,
            TranscriptionInput::SquelchClosed => Speech::Closed,
            Samples(samples) => Speech::Pcm(samples),
        })
        .collect();
    Playback { audio, speech }
}

#[test]
fn tone_identification_preserves_the_first_read_every_pcm_frame_and_transcript_order() {
    let iq = signal(&[100.0], CALL_READS);
    let control = replay(&iq, false);
    let identified = replay(&iq, true);
    assert!(control == identified);
    assert!(
        identified
            .audio
            .iter()
            .take(10)
            .flatten()
            .any(|sample| sample.l.abs() > PCM_FLOOR)
    );
    assert!(matches!(
        identified.speech.first(),
        Some(Speech::Channel(Some(UPPER)))
    ));
    assert!(
        identified
            .speech
            .iter()
            .any(|item| matches!(item, Speech::Pcm(pcm) if !pcm.is_empty()))
    );
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "release-mode CPU and first audio on a continuous verified NFM call"]
fn range_ctcss_cost() {
    use super::super::comparison::{cpu_percent, cpu_time};
    let iq = signal(&[100.0], CALL_READS);
    for i in 0..10 {
        for enabled in [i % 2 == 0, i % 2 != 0] {
            let mut rig = Rig::new(None);
            let events = listen(&mut rig, enabled);
            let mut first = None;
            let mut frames = 0;
            let start = cpu_time().expect("Linux scheduler clock");
            for (index, block) in iq.chunks(READ_LEN).enumerate() {
                push(&mut rig, block);
                frames += rig.state.bufs.audio.len();
                if first.is_none() && rig.state.bufs.audio.iter().any(|s| s.l.abs() > PCM_FLOOR) {
                    first = Some((index + 1) * 10);
                }
            }
            let cpu = cpu_time().and_then(|time| time.checked_sub(start));
            let expected = if enabled {
                tone(100.0)
            } else {
                CtcssReading::Unknown
            };
            assert_eq!(finish(&mut rig, &events).latest, expected);
            let percent = cpu_percent(cpu, f64::from(u32::try_from(CALL_READS).unwrap()) * 10.0);
            eprintln!("ctcss,{enabled},{percent},{},{frames}", first.unwrap());
        }
    }
}
