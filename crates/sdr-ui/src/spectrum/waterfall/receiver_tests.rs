//! Exercise the same shared-buffer polling path as the GTK main loop.
use crate::spectrum::{AveragingMode, SpectrumHandle, build_spectrum_view};
use sdr_core::SharedFftBuffer;

const FIRST: u64 = 146_500_000;
const NEXT: u64 = 148_000_000;
const BINS: usize = 1024;

fn display() -> SpectrumHandle {
    let (_, view) = build_spectrum_view(std::sync::mpsc::channel().0);
    // Start both panes empty. The constructor seeds a floor-level trace.
    view.clear_displays();
    view.set_averaging_mode(AveragingMode::PeakHold);
    view.set_display_bandwidth(200_000.0);
    view
}

fn top(view: &SpectrumHandle) -> usize {
    view.waterfall_state
        .borrow()
        .as_ref()
        .expect("spectrum widget initialized")
        .renderer
        .top_row
}

fn assert_trace(view: &SpectrumHandle, expected: &[f32]) {
    let plot = view.fft_state.borrow();
    assert_eq!(
        plot.as_ref()
            .expect("spectrum widget initialized")
            .current_data,
        expected
    );
    assert_eq!(view.avg_buffer.borrow().as_slice(), expected);
}

fn poll(view: &SpectrumHandle, tag: Option<u64>, db: f32) {
    let frame = SharedFftBuffer::test_frame(&[db; BINS], tag);
    view.poll_receiver_frame(&frame);
    assert!(!frame.take_if_ready(|_| {}));
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn shared_fft_poll_rejects_crossed_tags_without_touching_either_pane() {
    let view = display();
    let initial = top(&view);
    poll(&view, Some(FIRST), -10.0);
    assert_eq!(top(&view), initial);
    assert_trace(&view, &[]);
    poll(&view, None, -25.0);
    assert_ne!(top(&view), initial);
    assert_trace(&view, &[-25.0; BINS]);

    view.enter_scanner_mode(146_000_000.0, 149_000_000.0);
    view.set_cluster_center(Some(FIRST));
    assert_trace(&view, &[]);
    poll(&view, Some(FIRST), -30.0);
    assert_trace(&view, &[-30.0; BINS]);
    let accepted = top(&view);
    for stale in [Some(NEXT), None] {
        poll(&view, stale, -5.0);
        assert_trace(&view, &[-30.0; BINS]);
        assert_eq!(top(&view), accepted);
    }
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn retune_resets_peak_hold_preserves_history_and_excludes_late_frames() {
    let view = display();
    view.enter_scanner_mode(146_000_000.0, 149_000_000.0);
    view.set_cluster_center(Some(FIRST));
    poll(&view, Some(FIRST), -20.0);
    let first = top(&view);
    let next_frame = SharedFftBuffer::test_frame(&[-60.0; BINS], Some(NEXT));
    view.set_cluster_center(Some(NEXT));
    assert_eq!(first, top(&view));
    assert_trace(&view, &[]);
    view.poll_receiver_frame(&next_frame);
    assert_trace(&view, &[-60.0; BINS]);
    let second = top(&view);
    assert_ne!(first, second);
    view.exit_scanner_mode();
    poll(&view, Some(NEXT), -10.0);
    assert_trace(&view, &[]);
    assert_eq!(second, top(&view));
    poll(&view, None, -40.0);
    assert_trace(&view, &[-40.0; BINS]);
    assert_ne!(second, top(&view));
}
