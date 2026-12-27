//! Shared 48 kHz intake for Earshot, Silero and streaming Sherpa. Drain queued PCM only up
//! to the next owner boundary, including when inference has fallen behind.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use crate::vad::VoiceActivityDetector;
use crate::{TranscriptOwner, TranscriptionInput, resampler};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum BatchEnd {
    SquelchClosed,
    More,
    Switch(TranscriptOwner),
    Closed,
}

pub(super) struct AudioInput<'a> {
    pub rx: &'a mpsc::Receiver<TranscriptionInput>,
    pub cancel: &'a AtomicBool,
    pub timeout: Duration,
}

impl AudioInput<'_> {
    pub(super) fn batch(&self, mono: &mut Vec<f32>, stop_on_close: bool) -> BatchEnd {
        mono.clear();
        if self.cancel.load(Ordering::Relaxed) {
            return BatchEnd::Closed;
        }
        let mut input = match self.rx.recv_timeout(self.timeout) {
            Ok(input) => input,
            Err(mpsc::RecvTimeoutError::Timeout) => return BatchEnd::More,
            Err(mpsc::RecvTimeoutError::Disconnected) => return BatchEnd::Closed,
        };
        loop {
            match input {
                TranscriptionInput::ChannelChanged(next) => return BatchEnd::Switch(next),
                TranscriptionInput::Samples(s) => {
                    resampler::downsample_stereo_to_mono_16k(&s, mono);
                }
                TranscriptionInput::SquelchClosed if stop_on_close => {
                    return BatchEnd::SquelchClosed;
                }
                TranscriptionInput::SquelchOpened | TranscriptionInput::SquelchClosed => {}
            }
            if self.cancel.load(Ordering::Relaxed) {
                mono.clear();
                return BatchEnd::Closed;
            }
            let Ok(next) = self.rx.try_recv() else {
                return BatchEnd::More;
            };
            input = next;
        }
    }

    pub(super) fn run_vad(
        &self,
        vad: &mut impl VoiceActivityDetector,
        mut mono: Vec<f32>,
        mut prepare: impl FnMut(&mut [f32]),
        mut emit: impl FnMut(Vec<f32>, &TranscriptOwner) -> bool,
    ) {
        let mut owner = None;
        loop {
            let end = self.batch(&mut mono, false);
            if !mono.is_empty() {
                prepare(&mut mono);
                vad.accept(&mono);
            }
            if !matches!(end, BatchEnd::More) {
                vad.flush();
            }
            while let Some(segment) = vad.pop_segment() {
                if !emit(segment, &owner) {
                    return;
                }
            }
            match end {
                BatchEnd::Switch(next) => {
                    vad.reset();
                    owner = next;
                }
                BatchEnd::More | BatchEnd::SquelchClosed => {}
                BatchEnd::Closed => return,
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(super) mod tests {
    use super::*;
    use crate::backend::test_channel;
    use TranscriptionInput::{ChannelChanged, Samples, SquelchClosed, SquelchOpened};

    // Hold all samples until flush, like a detector with speech in progress.
    #[derive(Default)]
    pub(in crate::backends) struct BufferedVad {
        audio: Vec<f32>,
        ready: Option<Vec<f32>>,
        resets: usize,
    }

    impl VoiceActivityDetector for BufferedVad {
        fn accept(&mut self, samples: &[f32]) {
            self.audio.extend_from_slice(samples);
        }
        fn pop_segment(&mut self) -> Option<Vec<f32>> {
            self.ready.take()
        }
        fn flush(&mut self) {
            if !self.audio.is_empty() {
                self.ready = Some(std::mem::take(&mut self.audio));
            }
        }
        fn reset(&mut self) {
            assert!(self.audio.is_empty() && self.ready.is_none());
            self.resets += 1;
        }
    }

    #[test]
    fn queued_switch_flushes_before_reset_and_keeps_quiet_visits_out_of_results() {
        let (tx, rx) = mpsc::channel();
        let a = Some(test_channel("A", 146_520_000));
        let c = Some(test_channel("C", 146_540_000));
        for input in [
            ChannelChanged(a.clone()),
            Samples(vec![0.25; 6]),
            SquelchClosed,
            SquelchOpened,
            Samples(vec![0.5; 6]),
            ChannelChanged(Some(test_channel("B", 146_530_000))),
            ChannelChanged(c.clone()),
            Samples(vec![0.75; 6]),
            ChannelChanged(None),
            Samples(vec![1.0; 6]),
        ] {
            tx.send(input).unwrap();
        }
        drop(tx);
        let mut output = Vec::new();
        let mut vad = BufferedVad::default();
        AudioInput {
            rx: &rx,
            cancel: &AtomicBool::new(false),
            timeout: Duration::from_millis(1),
        }
        .run_vad(
            &mut vad,
            Vec::new(),
            |_| {},
            |samples, owner| {
                output.push((owner.clone(), samples));
                true
            },
        );
        assert_eq!(vad.resets, 4);
        assert_eq!(
            output,
            [(a, vec![0.25, 0.5]), (c, vec![0.75]), (None, vec![1.0])]
        );
    }
}
