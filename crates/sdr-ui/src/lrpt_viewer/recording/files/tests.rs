#![allow(clippy::unwrap_used)]
use super::*;

fn full_pass(dir: PathBuf) -> Job {
    let live = LrptImage::new();
    for (id, pixel) in [(64, 73), (65, 128), (66, 201)] {
        live.push_line(id, &[pixel; IMAGE_WIDTH]);
    }
    let stopped = live.take_for_export().unwrap();
    live.push_line(68, &[99; IMAGE_WIDTH]);
    Job::new(dir, stopped, true, sdr_sat::METEOR_M2_3_NORAD_ID)
}

#[test]
fn lrpt_stopped_pass_keeps_original_channels_and_composite_without_overwriting() {
    let dir = tempfile::tempdir().unwrap();
    let previous = dir.path().join("pass");
    std::fs::create_dir(&previous).unwrap();
    let original = previous.join("apid64.png");
    std::fs::write(&original, b"previous capture").unwrap();
    let mut job = full_pass(previous);
    job.write().unwrap();
    assert_eq!(std::fs::read(original).unwrap(), b"previous capture");
    assert_eq!(job.dir, dir.path().join("pass-2"));
    for name in [
        "apid64.png",
        "apid65.png",
        "apid66.png",
        "composite-Natural-colour-(123).png",
    ] {
        crate::test_util::assert_png_file(&job.dir.join(name));
    }
    assert!(!job.dir.join("apid68.png").exists());
    assert_eq!(job.count(), 0);
}

#[test]
fn lrpt_retry_keeps_only_failed_outputs_and_protects_restored_files() {
    let dir = tempfile::tempdir().unwrap();
    let mut job = full_pass(dir.path().join("pass"));
    std::fs::create_dir(&job.dir).unwrap();
    job.reserved = true;
    let blocked = job.dir.join("apid65.png");
    let previous = job.dir.join("apid64.png");
    std::fs::create_dir(&blocked).unwrap();
    assert!(job.write().is_err());
    assert_eq!(job.missing, [Output::Channel(65)]);
    crate::test_util::assert_png_file(&previous);
    std::fs::write(&previous, b"preserve this file").unwrap();
    std::fs::remove_dir(&blocked).unwrap();
    std::fs::write(&blocked, b"restored file").unwrap();
    assert!(job.write().is_err());
    assert_eq!(std::fs::read(&blocked).unwrap(), b"restored file");
    std::fs::remove_file(&blocked).unwrap();
    job.write().unwrap();
    assert_eq!(job.count(), 0);
    crate::test_util::assert_png_file(&blocked);
    assert_eq!(std::fs::read(previous).unwrap(), b"preserve this file");
    assert_eq!(std::fs::read_dir(&job.dir).unwrap().count(), 4);
}
