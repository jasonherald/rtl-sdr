//! A Range Search that does not start.
use super::*;
use crate::messages::RangeRequest;

fn refused(rig: &mut Rig, request: RangeRequest) -> Vec<String> {
    let lines = logged(|| rig.command(UiToDsp::StartRangeSearch(Box::new(request))));
    assert!(rig.state.scan.cluster.is_none());
    whole(&lines)
}

#[test]
fn a_search_that_is_refused_says_why() {
    type Refuse = fn(&mut Rig, &mut RangeRequest);
    let refusals: [(Refuse, _); 12] = [
        (|rig, _| rig.state.running = false, "rate_unverified"),
        (|rig, _| rig.state.source = None, "no_receiver"),
        (
            |rig, _| rig.state.source_type = SourceType::Network,
            "source_unverified",
        ),
        (
            |rig, _| {
                rig.state.source_type = SourceType::RtlSdr;
                rig.state.rtl.direct_sampling_mode = 1;
            },
            "direct_sampling",
        ),
        (|rig, _| rig.state.orbcomm.enabled = true, "receiver_busy"),
        (
            |rig, _| rig.command(UiToDsp::SetFmIfNrEnabled(true)),
            "noise_reduction",
        ),
        (
            |rig, _| rig.state.radio.set_squelch_enabled(false),
            "squelch_off",
        ),
        (|_, request| request.center_hz += 1, "receiver_changed"),
        (|_, request| request.source_id.0 += 1, "receiver_changed"),
        (
            |_, request| {
                request.locked.insert(1);
            },
            "plan_rejected",
        ),
        (
            |rig, _| rig.state.scan.last_range_session = Some(1),
            "request_expired",
        ),
        (
            |rig, _| rig.state.converter_offset_hz = 0.25,
            "plan_rejected",
        ),
    ];
    for (refuse, reason) in refusals {
        let mut rig = rig();
        let (mut request, _events) = range::request(1, pair());
        refuse(&mut rig, &mut request);
        let expected = format!("scan not started scan=range_search reason={reason}");
        assert_eq!(refused(&mut rig, request), [expected]);
    }
}

#[test]
fn a_tuner_without_limits_or_with_a_gap_says_so() {
    const GAP: &[std::ops::RangeInclusive<u32>] =
        &[100_000_000..=146_400_000, 147_500_000..=160_000_000];
    for (bands, reason) in [(&[][..], "tuner_limits"), (GAP, "plan_rejected")] {
        let mut rig = on_block_clock(Rig::live(|mut receiver| {
            receiver.bands = bands;
            Box::new(receiver)
        }));
        let (request, _events) = range::request(1, wide());
        let expected = format!("scan not started scan=range_search reason={reason}");
        assert_eq!(refused(&mut rig, request), [expected]);
    }
}

#[test]
fn a_search_with_every_frequency_locked_out_has_nothing_to_scan() {
    let mut rig = rig();
    let (mut request, _events) = range::request(1, pair());
    request.locked.extend([LOW_HZ, HIGH_HZ]);
    assert_eq!(
        refused(&mut rig, request),
        ["nothing to scan scan=range_search reason=enabled channels=2 locked_out=2"]
    );
}

#[test]
fn a_search_whose_first_window_fails_has_not_started() {
    let error = SourceError::TuneFailed("PLL unlocked".into());
    let mut rig = on_block_clock(Rig::new(Some(error)));
    let (request, _events) = range::request(1, pair());
    assert_eq!(
        refused(&mut rig, request),
        [format!(
            "hop failed scan=range_search center_hz={FIRST_CENTER} reason=rejected"
        )]
    );
}

#[test]
fn a_panel_that_is_gone_before_the_start_gets_no_search() {
    let mut rig = rig();
    let (request, events) = range::request(1, pair());
    drop(events);
    assert_eq!(
        refused(&mut rig, request),
        ["scan not started scan=range_search reason=client_gone"]
    );
}
