//! The voice squelch that the user selects stays in force on a manual
//! channel, in a cluster scan and through a Range Search.
use super::*;
use crate::messages::ClusterStatus;
use sdr_dsp::voice_squelch::VoiceSquelchMode::{self, Off, Snr, Syllabic};

/// Neither passes the steady 1 kHz of `Input::Upper` as speech: it has no
/// syllables, and its level is no 90 dB above the rest of the audio.
const CHOICES: [VoiceSquelchMode; 2] = [Syllabic { threshold: 0.15 }, Snr { threshold_db: 90.0 }];
/// Ten seconds, longer than any verification of a carrier.
const LONG_READS: usize = 1_000;

fn assert_selected(rig: &Rig, choice: VoiceSquelchMode) {
    assert_eq!(rig.state.radio.voice_squelch_mode(), choice);
    assert_eq!(rig.state.radio.af_chain().voice_squelch_mode(), choice);
}

fn owners(rig: &Rig) -> usize {
    rig.ui
        .try_iter()
        .filter(|event| {
            matches!(
                event,
                DspToUi::ClusterScanner(ClusterStatus::Owner(Some(_)))
            )
        })
        .count()
}

#[test]
fn a_selected_voice_squelch_stays_on_a_manual_channel() {
    for auto in [false, true] {
        for choice in CHOICES {
            let mut rig = Rig::new(None);
            rig.command(UiToDsp::SetAutoSquelch(auto));
            rig.command(UiToDsp::SetVoiceSquelchMode(choice));
            for input in [Input::Upper, Input::Quiet, Input::Lower] {
                for _ in 0..LONG_READS / 4 {
                    rig.read(input);
                }
                assert_selected(&rig, choice);
            }
        }
    }
}

#[test]
fn a_voice_squelch_selected_in_a_cluster_scan_gates_it_and_stays() {
    for neighbour in [None, Some(Off)] {
        for choice in CHOICES {
            let mut rig = Rig::new(None);
            let mut lower = bookmark(-OFFSET);
            lower.voice_squelch = neighbour;
            rig.command(UiToDsp::UpdateScannerChannels(vec![
                lower,
                bookmark(OFFSET),
            ]));
            rig.command(UiToDsp::StartBookmarkCluster {
                source_id: rig.state.source_id,
                priority_interruption: false,
            });
            for _ in 0..MAX_PROBE_READS {
                rig.read(Input::Upper);
            }
            assert_eq!(owners(&rig), 1, "a carrier is enough without the squelch");

            rig.command(UiToDsp::SetVoiceSquelchMode(choice));
            assert!(rig.state.scan.cluster.is_some(), "the scan goes on");
            for _ in 0..LONG_READS {
                rig.read(Input::Upper);
            }
            assert_eq!(owners(&rig), 0, "{choice:?} gates the restarted scan");
            assert_selected(&rig, choice);
            rig.command(UiToDsp::SetScannerEnabled(false));
            assert_selected(&rig, choice);
        }
    }
}

#[test]
fn a_voice_squelch_selected_in_a_range_search_stays_after_it() {
    for choice in CHOICES {
        let mut rig = Rig::new(None);
        let _events = range::start(&mut rig, range::wide());
        rig.command(UiToDsp::SetVoiceSquelchMode(choice));
        assert!(rig.state.scan.cluster.is_none(), "the edit ends the search");
        assert_selected(&rig, choice);
        let _events = range::begin(&mut rig, 2, range::wide());
        assert!(rig.state.scan.cluster.is_some());
        for _ in 0..LONG_READS {
            rig.read(Input::Quiet);
        }
        assert_selected(&rig, choice);
        rig.command(UiToDsp::SetScannerEnabled(false));
        assert_selected(&rig, choice);
    }
}
