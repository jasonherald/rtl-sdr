//! Exercise the same shared-buffer polling path as the GTK main loop.
use crate::messages::SourceSelectionId;
use crate::spectrum::{AveragingMode, SpectrumHandle, build_spectrum_view};
use sdr_core::{SharedFftBuffer, fft_buffer::FftGeometry};

const SOURCE: SourceSelectionId = SourceSelectionId(2);

#[allow(clippy::cast_precision_loss)]
fn frame(tag: Option<u64>, db: f32) -> SharedFftBuffer {
    SharedFftBuffer::test_frame(
        &[db; BINS],
        FftGeometry {
            source_id: SOURCE,
            center_hz: tag.unwrap_or(FIRST) as f64,
            span_hz: 200_000.0,
            cluster_center_hz: tag,
            ..FftGeometry::default()
        },
    )
}

const FIRST: u64 = 146_500_000;
const NEXT: u64 = 148_000_000;
const BINS: usize = 1024;

fn display() -> SpectrumHandle {
    let (_, view) = build_spectrum_view(std::sync::mpsc::channel().0);
    // Start both panes empty. The constructor seeds a floor-level trace.
    view.clear_displays();
    view.set_averaging_mode(AveragingMode::PeakHold);
    view.set_display_bandwidth(200_000.0);
    view.set_center_frequency(146_500_000.0);
    view
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn first_row_uses_the_initial_display_axis_without_a_tune_notification() {
    let (_, view) = build_spectrum_view(std::sync::mpsc::channel().0);
    view.push_fft_data(&[-30.0; BINS]);
    let state = view.waterfall_state.borrow();
    let waterfall = &state.as_ref().expect("waterfall initialized").renderer;
    assert_eq!(
        waterfall.row_centers[waterfall.top_row].to_bits(),
        view.center_frequency().to_bits()
    );
    assert_eq!(
        waterfall.span_hz.to_bits(),
        view.full_bandwidth.get().to_bits()
    );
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
    let frame = frame(tag, db);
    view.poll_receiver_frame(&frame, SOURCE);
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
    let next_frame = frame(Some(NEXT), -60.0);
    view.set_cluster_center(Some(NEXT));
    assert_eq!(first, top(&view));
    assert_trace(&view, &[]);
    view.poll_receiver_frame(&next_frame, SOURCE);
    assert_trace(&view, &[-60.0; BINS]);
    let second = top(&view);
    assert_ne!(first, second);
    view.exit_scanner_mode();
    let after_exit = top(&view);
    poll(&view, Some(NEXT), -10.0);
    assert_trace(&view, &[]);
    assert_eq!(after_exit, top(&view));
    poll(&view, None, -40.0);
    assert_trace(&view, &[-40.0; BINS]);
    assert_ne!(after_exit, top(&view));
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn span_change_discards_waterfall_history_and_averages() {
    let view = display();
    poll(&view, None, -30.0);
    assert_ne!(top(&view), 0);
    view.set_display_bandwidth(800_000.0);
    poll(&view, None, -10.0); // queued at the old rate
    assert_eq!(top(&view), 0);
    assert_trace(&view, &[]);
    assert!(
        view.waterfall_state
            .borrow()
            .as_ref()
            .expect("waterfall initialized")
            .renderer
            .pixel_buf
            .iter()
            .all(|&byte| byte == 0)
    );
    view.push_fft_data(&[-65.0; BINS]);
    assert_trace(&view, &[-65.0; BINS]);
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn retune_restarts_hold_and_average_traces() {
    for mode in [
        AveragingMode::PeakHold,
        AveragingMode::MinHold,
        AveragingMode::RunningAvg,
    ] {
        let view = display();
        view.set_averaging_mode(mode);
        poll(&view, None, -30.0);
        let before = top(&view);
        view.set_center_frequency(146_550_000.0);
        poll(&view, None, -10.0); // late old-center frame
        assert_eq!(top(&view), before);
        assert_trace(&view, &[]);
        let level = if mode == AveragingMode::MinHold {
            -10.0
        } else {
            -60.0
        };
        view.push_fft_data(&[level; BINS]);
        assert_trace(&view, &[level; BINS]);
    }
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn unchanged_geometry_keeps_history() {
    let view = display();
    poll(&view, None, -30.0);
    let before = top(&view);
    view.vfo_state.borrow_mut().display_start_hz = -50_000.0;
    view.set_center_frequency(146_500_000.0);
    view.set_display_bandwidth(200_000.0);
    view.poll_receiver_frame(&frame(None, -5.0), SourceSelectionId(3));
    assert_eq!(top(&view), before);
    assert_trace(&view, &[-30.0; BINS]);
    assert_eq!(
        view.vfo_state.borrow().display_start_hz.to_bits(),
        (-50_000.0f64).to_bits()
    );
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn sequential_hops_keep_locked_rows_but_reset_hold_and_ignore_late_frames() {
    let view = display();
    view.enter_scanner_mode(146_000_000.0, 149_000_000.0);
    view.set_scanner_active_channel(146_500_000.0, 12_500.0);
    poll(&view, None, -20.0);
    let row = || {
        view.waterfall_state
            .borrow()
            .as_ref()
            .expect("waterfall initialized")
            .renderer
            .linearized_pixel_buf()[..BINS * 4]
            .to_vec()
    };
    let before = row();
    assert!(before.iter().any(|&value| value != 0));
    view.set_scanner_active_channel(148_000_000.0, 12_500.0);
    view.set_center_frequency(148_000_000.0);
    poll(&view, None, -10.0);
    assert_trace(&view, &[]);
    assert_eq!(row(), before);
    view.set_display_bandwidth(800_000.0);
    assert_eq!(row(), before);
    view.enter_scanner_mode(140_000_000.0, 150_000_000.0);
    assert_eq!(top(&view), 0);
}

#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn converter_change_discards_old_rows_and_rejects_queued_frames() {
    let view = display();
    poll(&view, None, -20.0);
    let before = top(&view);
    assert_ne!(before, 0);
    // A refused edit echoes the unchanged mapping.
    view.set_converter_offset(0.0);
    assert_eq!(top(&view), before);
    assert_trace(&view, &[-20.0; BINS]);
    view.set_converter_offset(120_000_000.0);
    poll(&view, None, -10.0);
    assert_eq!(top(&view), 0);
    assert_trace(&view, &[]);
    let converted = SharedFftBuffer::test_frame(
        &[-55.0; BINS],
        FftGeometry {
            source_id: SOURCE,
            center_hz: 146_500_000.0,
            span_hz: 200_000.0,
            converter_offset_hz: 120_000_000.0,
            ..FftGeometry::default()
        },
    );
    view.poll_receiver_frame(&converted, SOURCE);
    assert_ne!(top(&view), 0);
    assert_trace(&view, &[-55.0; BINS]);
}

/// Rows from before an Invert IQ change have their signals on the other
/// side of the centre, and so has a frame still queued from then (#1070).
#[gtk4::test]
#[cfg_attr(not(feature = "gtk-tests"), ignore = "requires GTK display")]
fn inversion_change_discards_old_rows_and_rejects_queued_frames() {
    let view = display();
    poll(&view, None, -20.0);
    let before = top(&view);
    assert_ne!(before, 0);
    // The setting replayed at startup echoes the unchanged state.
    view.set_iq_inversion(false);
    assert_eq!(top(&view), before);
    assert_trace(&view, &[-20.0; BINS]);
    view.set_iq_inversion(true);
    assert_eq!(top(&view), 0);
    assert_trace(&view, &[]);
    poll(&view, None, -10.0);
    assert_eq!(top(&view), 0);
    assert_trace(&view, &[]);
    let inverted = SharedFftBuffer::test_frame(
        &[-55.0; BINS],
        FftGeometry {
            source_id: SOURCE,
            center_hz: 146_500_000.0,
            span_hz: 200_000.0,
            iq_inverted: true,
            ..FftGeometry::default()
        },
    );
    view.poll_receiver_frame(&inverted, SOURCE);
    assert_ne!(top(&view), 0);
    assert_trace(&view, &[-55.0; BINS]);
}
