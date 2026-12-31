//! A cluster scan started while the main receiver sits in a mode without
//! squelch: its paths are NFM, so it goes by the squelch the user has on and
//! not by what gates at that moment (#1242).
use super::*;
use crate::messages::ClusterStatus;

/// A receiver in CW with one of the user's squelches on.
fn in_cw(auto: bool) -> Rig {
    let mut rig = Rig::new(None);
    rig.command(UiToDsp::SetSquelchEnabled(!auto));
    rig.command(UiToDsp::SetAutoSquelch(auto));
    rig.state.radio.set_mode(DemodMode::Cw).expect("CW");
    rig
}

#[test]
fn a_window_started_in_a_mode_without_squelch_gates_its_paths() {
    let mut rig = in_cw(false);
    let out = rig.start(false);
    rig.acquire(&out, Input::Upper, 1);
    // `start` compares the event that says whether the scan can only dwell.
    in_cw(true).start(false);
}

#[test]
fn a_panel_scan_started_in_a_mode_without_squelch_is_not_dwell_only() {
    for auto in [false, true] {
        let mut rig = in_cw(auto);
        let channels = vec![bookmark(-OFFSET), bookmark(OFFSET)];
        rig.command(UiToDsp::UpdateScannerChannels(channels));
        rig.command(UiToDsp::StartBookmarkCluster {
            source_id: rig.state.source_id,
            priority_interruption: false,
        });
        let dwell_only = rig.ui.try_iter().find_map(|event| match event {
            DspToUi::ClusterScanner(ClusterStatus::Window { dwell_only, .. }) => Some(dwell_only),
            _ => None,
        });
        assert_eq!(dwell_only, Some(false), "auto {auto}");
    }
}

#[test]
fn range_search_is_available_in_a_mode_without_squelch() {
    for auto in [false, true] {
        let mut rig = in_cw(auto);
        let (tx, rx) = mpsc::sync_channel(1);
        rig.command(UiToDsp::InspectRange(tx));
        let receiver = rx.try_recv().expect("a reply").expect("a receiver");
        assert_eq!(receiver.unavailable, None, "auto {auto}");
    }
}
