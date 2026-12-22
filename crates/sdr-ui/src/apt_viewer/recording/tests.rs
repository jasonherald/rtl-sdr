#![allow(clippy::unwrap_used)]

use super::*;

fn line(value: u8) -> AptLine {
    let mut row = AptLine {
        sync_quality: 1.0,
        ..AptLine::default()
    };
    row.pixels.fill(value);
    row
}

fn failed() -> Result<(), ViewerError> {
    Err(ViewerError::InvalidBuffer("test failure".into()))
}

#[test]
fn apt_recording_caps_lines_and_isolates_overlapping_exports() {
    let recording = AptRecording::default();
    let row = line(17);
    recording.start(false);
    for _ in 0..=MAX_LINES {
        recording.push_line(&row);
    }
    let first = recording.finish("chart.png".into()).unwrap();
    assert_eq!(first.image.len(), MAX_LINES);
    assert!(recording.finish("chart.png".into()).is_none());
    // Reusing the exact same identifiers must not give an earlier callback
    // ownership of the new pass or its window.
    recording.start(false);
    recording.push_line(&line(55));
    let second = recording.finish("chart.png".into()).unwrap();
    assert_eq!(second.image.len(), 1);
    assert_eq!(second.image.lines()[0].pixels[0], 55);
    assert!(!recording.complete(first, Ok(())).retire);
    assert!(recording.in_progress());
    assert!(recording.complete(second, Ok(())).retire);
    assert!(!recording.in_progress());
}

#[test]
fn apt_recording_guards_an_older_save_that_finishes_last() {
    let recording = AptRecording::default();
    recording.start(false);
    recording.push_line(&line(9));
    let first = recording.finish("chart.png".into()).unwrap();
    recording.start(false);
    recording.push_line(&line(99));
    let second = recording.finish("chart.png".into()).unwrap();
    assert!(recording.complete(second, Ok(())).retire);
    assert!(recording.in_progress());
    assert!(!recording.complete(first, Ok(())).retire);
    assert!(!recording.in_progress());
}

#[test]
fn apt_recording_worker_panic_preserves_a_retryable_image() {
    let recording = AptRecording::default();
    recording.start(true);
    recording.push_line(&line(37));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("retry.png");
    let export = recording.finish(path.clone()).unwrap();
    let error = crate::apt_viewer::png_worker_result(Err(Box::new("worker failed")));
    assert!(matches!(error, Err(ViewerError::InvalidBuffer(_))));
    assert!(!recording.complete(export, error).retire);
    assert!(recording.in_progress());
    let retry = recording.retry_next().unwrap();
    crate::apt_viewer::render_and_save_apt_png(
        &retry.image,
        &retry.path,
        BrightnessMode::default(),
        retry.rotate_180,
    )
    .unwrap();
    assert!(!recording.complete(retry, Ok(())).retire);
    assert!(!recording.in_progress());
    crate::test_util::assert_png_file(&path);
}

#[test]
fn apt_recording_empty_pass_has_nothing_to_retry() {
    let recording = AptRecording::default();
    recording.start(false);
    let export = recording.finish("empty.png".into()).unwrap();
    assert!(!recording.complete(export, failed()).retire);
    assert!(!recording.in_progress());
    assert!(recording.retry_next().is_none());
}

#[test]
fn apt_recording_retries_each_failed_pass_with_its_own_destination() {
    let recording = AptRecording::default();
    recording.start(false);
    recording.push_line(&line(12));
    let first = recording.finish("one.png".into()).unwrap();
    recording.start(true);
    recording.push_line(&line(25));
    let second = recording.finish("two.png".into()).unwrap();
    assert!(!recording.complete(second, failed()).retire);
    assert!(!recording.complete(first, failed()).retire);
    let retry = recording.retry_next().unwrap();
    assert_eq!(retry.path, PathBuf::from("two.png"));
    assert!(retry.rotate_180);
    assert_eq!(retry.image.lines()[0].pixels[0], 25);
    assert!(!recording.complete(retry, Ok(())).retire);
    assert!(recording.in_progress());
    let retry = recording.retry_next().unwrap();
    assert_eq!(retry.path, PathBuf::from("one.png"));
    assert!(!retry.rotate_180);
    assert_eq!(retry.image.lines()[0].pixels[0], 12);
    assert!(!recording.complete(retry, Ok(())).retire);
    assert!(!recording.in_progress());
    assert!(recording.retry_next().is_none());
}

#[test]
fn apt_recording_evicts_only_the_oldest_queued_failure_and_warns() {
    let recording = AptRecording::default();
    for i in 0..=MAX_FAILED_EXPORTS {
        recording.start(false);
        recording.push_line(&line(10));
        let export = recording.finish(format!("pass-{i}.png").into()).unwrap();
        let outcome = recording.complete(export, failed());
        assert!(outcome.message.contains("Retry PNG"));
        assert_eq!(
            outcome.message.contains("Discarded pass-0.png"),
            i == MAX_FAILED_EXPORTS
        );
    }
    for i in 1..=MAX_FAILED_EXPORTS {
        let retry = recording.retry_next().unwrap();
        assert_eq!(retry.path, PathBuf::from(format!("pass-{i}.png")));
        assert!(!recording.complete(retry, Ok(())).retire);
    }
    assert!(!recording.in_progress());
}

#[test]
fn apt_recording_older_failure_does_not_change_later_save_outcomes() {
    let recording = AptRecording::default();
    recording.start(false);
    recording.push_line(&line(9));
    let first = recording.finish("one.png".into()).unwrap();
    recording.complete(first, failed());

    recording.start(false);
    let empty = recording.finish("empty.png".into()).unwrap();
    let outcome = recording.complete(empty, failed());
    assert!(!outcome.retire);
    assert!(!outcome.message.contains("Retry PNG"));

    recording.start(false);
    recording.push_line(&line(17));
    let next = recording.finish("next.png".into()).unwrap();
    let outcome = recording.complete(next, Ok(()));
    assert!(outcome.retire);
    assert!(outcome.message.contains("next.png"));
    assert!(recording.in_progress());
    let retry = recording.retry_next().unwrap();
    assert_eq!(retry.path, PathBuf::from("one.png"));
    assert!(!recording.complete(retry, Ok(())).retire);
    assert!(!recording.in_progress());
}
