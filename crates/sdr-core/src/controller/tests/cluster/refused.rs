//! What the screen shows when a receiver refuses the hop of a cluster scan or
//! a Range Search.
use super::range::{begin, wide};
use super::*;
use crate::messages::RangeEventKind;

pub(in crate::controller::tests) fn channel() -> ScannerChannel {
    bookmark(OFFSET)
}

/// Hops to a second window outside the capture, until the scan ends.
fn hop(rig: &mut Rig) {
    for _ in 0..2 * MAX_PROBE_READS {
        if rig.state.scan.cluster.is_some() {
            rig.read(Input::Quiet);
        }
    }
    assert!(rig.state.scan.cluster.is_none(), "the hop was not refused");
}

fn cluster_scan(rig: &mut Rig, error: SourceError) -> Vec<String> {
    const FAR_HZ: i32 = 4_000_000;
    let channels = vec![bookmark(OFFSET), bookmark(FAR_HZ)];
    rig.command(UiToDsp::UpdateScannerChannels(channels));
    rig.command(UiToDsp::StartBookmarkCluster {
        source_id: rig.state.source_id,
        priority_interruption: false,
    });
    rig.reject.send(error).expect("a live receiver");
    hop(rig);
    Vec::new()
}

/// The panel has a line of its own for the end of a search.
fn range_search(rig: &mut Rig, error: SourceError) -> Vec<String> {
    let events = begin(rig, 1, wide());
    rig.reject.send(error).expect("a live receiver");
    hop(rig);
    let ends = events.try_iter().filter_map(|event| match event.kind {
        RangeEventKind::Failed(reason) => Some(format!("Search failed · {reason}")),
        _ => None,
    });
    ends.collect()
}

/// Every text after a hop of each scan that `kind` refuses with `make`.
pub(in crate::controller::tests) fn hops(
    kind: SourceType,
    make: fn() -> SourceError,
) -> Vec<String> {
    let scans = [cluster_scan, range_search];
    let texts = scans.into_iter().flat_map(|scan| {
        let mut rig = match kind {
            SourceType::Airspy => Rig::new(None),
            _ => rtl::rig(None, false),
        };
        let mut texts = scan(&mut rig, make());
        texts.extend(rig.texts().into_iter().map(|(_, text)| text));
        texts
    });
    texts.collect()
}
