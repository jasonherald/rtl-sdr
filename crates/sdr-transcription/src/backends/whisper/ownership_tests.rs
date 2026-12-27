//! Replace only speech detection and inference. Run the real Whisper
//! worker's batching, filtering, cancellation and final event path.
#![allow(clippy::unwrap_used)]

use super::*;
use crate::backend::test_channel;
use crate::backends::audio_input::tests::BufferedVad;
use TranscriptionInput::{ChannelChanged, Samples};

fn queued(
    inputs: impl IntoIterator<Item = TranscriptionInput>,
) -> mpsc::Receiver<TranscriptionInput> {
    let (tx, rx) = mpsc::channel();
    for input in inputs {
        tx.send(input).unwrap();
    }
    rx
}

#[test]
fn delayed_finals_keep_their_owner_through_a_quiet_hop_and_manual_return() {
    let a = test_channel("A", 146_520_000);
    let c = test_channel("C", 146_540_000);
    let rx = queued([
        ChannelChanged(Some(a.clone())),
        Samples(vec![0.25; 6]),
        ChannelChanged(Some(test_channel("Quiet", 146_530_000))),
        ChannelChanged(Some(c.clone())),
        Samples(vec![0.5; 6]),
        ChannelChanged(None),
        Samples(vec![0.75; 6]),
    ]);
    let input = AudioInput {
        rx: &rx,
        cancel: &AtomicBool::new(false),
        timeout: AUDIO_RECV_TIMEOUT,
    };
    let (tx, events) = mpsc::channel();
    transcribe(&input, &mut BufferedVad::default(), &tx, |mono| {
        Some(format!("speech {}", mono[0]))
    });
    drop(tx);
    // Only drain after all switches and the final disconnect flush.
    for (owner, expected) in [
        (Some(a), "speech 0.25"),
        (Some(c), "speech 0.5"),
        (None, "speech 0.75"),
    ] {
        let event = events.try_recv().unwrap();
        assert!(
            matches!(event, TranscriptionEvent::Text{channel, text, ..} if text == expected &&
            match (channel.as_ref(), owner.as_ref()) {
                (Some(actual), Some(want)) => Arc::ptr_eq(actual, want),
                (None, None) => true,
                _ => false,
            })
        );
    }
    assert!(events.try_recv().is_err());
}

#[test]
fn cancellation_during_inference_or_lost_event_receiver_stops_the_backlog() {
    for disconnect in [false, true] {
        let rx = queued([
            Samples(vec![0.25; 6]),
            ChannelChanged(Some(test_channel("B", 146_530_000))),
            Samples(vec![0.5; 6]),
        ]);
        let cancel = AtomicBool::new(false);
        let input = AudioInput {
            rx: &rx,
            cancel: &cancel,
            timeout: AUDIO_RECV_TIMEOUT,
        };
        let (tx, events) = mpsc::channel();
        let events = (!disconnect).then_some(events);
        let mut calls = 0;
        transcribe(&input, &mut BufferedVad::default(), &tx, |_| {
            calls += 1;
            cancel.store(!disconnect, Ordering::Relaxed);
            Some("already in flight".into())
        });
        assert_eq!(calls, 1);
        assert!(events.is_none_or(|rx| rx.try_recv().is_err()));
    }
}

#[test]
fn skipped_segments_do_not_transfer_ownership_to_the_next_result() {
    let c = test_channel("C", 146_540_000);
    let rx = queued([
        ChannelChanged(Some(test_channel("A", 146_520_000))),
        Samples(vec![0.25; 6]),
        ChannelChanged(None),
        Samples(vec![0.5; 6]),
        ChannelChanged(Some(c.clone())),
        Samples(vec![0.75; 6]),
    ]);
    let input = AudioInput {
        rx: &rx,
        cancel: &AtomicBool::new(false),
        timeout: AUDIO_RECV_TIMEOUT,
    };
    let (tx, events) = mpsc::channel();
    let mut results = [None, Some("[noise]".into()), Some("clear".into())].into_iter();
    transcribe(&input, &mut BufferedVad::default(), &tx, |_| {
        results.next().unwrap()
    });
    assert!(
        matches!(events.try_recv(), Ok(TranscriptionEvent::Text {channel:Some(actual), text,..}) if text == "clear" && Arc::ptr_eq(&c,&actual))
    );
    assert!(events.try_recv().is_err());
}
