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
    job.prepare().unwrap();
    let blocked = job.dir.join("apid65.png");
    let previous = job.dir.join("apid64.png");
    std::fs::create_dir(&blocked).unwrap();
    assert!(job.write().is_err());
    assert_eq!(job.missing, [Output::Channel(65)]);
    crate::test_util::assert_png_file(&previous);
    let saved = fs::metadata(&previous).unwrap();
    std::fs::remove_dir(&blocked).unwrap();
    std::fs::write(&blocked, b"restored file").unwrap();
    assert!(job.write().is_err());
    assert_eq!(std::fs::read(&blocked).unwrap(), b"restored file");
    std::fs::remove_file(&blocked).unwrap();
    job.write().unwrap();
    assert_eq!(job.count(), 0);
    crate::test_util::assert_png_file(&blocked);
    assert!(unchanged(&previous, &saved));
    assert_eq!(std::fs::read_dir(&job.dir).unwrap().count(), 4);
}

fn interrupted(pass: &Path) -> Job {
    let mut job = full_pass(pass.to_owned());
    job.prepare().unwrap();
    let blocked = pass.join("apid65.png");
    fs::create_dir(&blocked).unwrap();
    assert!(job.write().is_err());
    fs::remove_dir(&blocked).unwrap();
    assert_eq!(job.missing, [Output::Channel(65)]);
    job
}

fn retry_complete(mut job: Job, expected: &Path) {
    job.write().unwrap();
    assert_eq!(job.dir, expected);
    assert_eq!(job.count(), 0);
    assert_eq!(job.saved.len(), 4);
    for (file, _) in &job.saved {
        crate::test_util::assert_png_file(&expected.join(file.filename()));
    }
}

#[test]
fn lrpt_retry_restores_all_outputs_after_directory_removal() {
    let dir = tempfile::tempdir().unwrap();
    let pass = dir.path().join("pass");
    let job = interrupted(&pass);
    fs::remove_dir_all(&pass).unwrap();
    retry_complete(job, &pass);
}

#[test]
fn lrpt_retry_leaves_replacement_folder_or_modified_channel_alone() {
    for replace_dir in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let pass = dir.path().join("pass");
        let job = interrupted(&pass);
        if replace_dir {
            fs::rename(&pass, dir.path().join("moved")).unwrap();
            fs::create_dir(&pass).unwrap();
        }
        let other = pass.join("apid64.png");
        fs::write(&other, b"other capture").unwrap();
        retry_complete(job, &dir.path().join("pass-2"));
        assert_eq!(fs::read(other).unwrap(), b"other capture");
        assert!(!pass.join("apid65.png").exists());
    }
}

#[test]
fn lrpt_retry_after_renderer_panic_keeps_publication_progress() {
    let dir = tempfile::tempdir().unwrap();
    let pass = dir.path().join("pass");
    let mut job = full_pass(pass.clone());
    let result = job.write_with(|file, image, folder| {
        assert_ne!(file, Output::Channel(65), "simulate failed render");
        file.write(image, folder)
    });
    assert!(result.unwrap_err().contains("panicked"));
    assert_eq!(job.missing, [Output::Channel(65)]);
    let previous = pass.join("apid64.png");
    let saved = fs::metadata(&previous).unwrap();
    retry_complete(job, &pass);
    assert!(unchanged(&previous, &saved));
}

#[test]
fn lrpt_retry_recovers_when_published_metadata_is_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let pass = dir.path().join("pass");
    let mut job = full_pass(pass.clone());
    let result = job.write_with(|file, image, folder| {
        let published = file.write(image, folder)?;
        if file == Output::Channel(65) {
            return Ok(None);
        }
        Ok(published)
    });
    assert!(result.is_err());
    assert_eq!(job.count(), 4);
    let published = pass.join("apid65.png");
    let saved = fs::metadata(&published).unwrap();
    retry_complete(job, &dir.path().join("pass-2"));
    assert!(unchanged(&published, &saved));
}

#[test]
fn lrpt_retry_reserves_sibling_when_a_file_replaces_the_directory() {
    let dir = tempfile::tempdir().unwrap();
    let pass = dir.path().join("pass");
    let job = interrupted(&pass);
    fs::rename(&pass, dir.path().join("moved")).unwrap();
    fs::write(&pass, b"unrelated file").unwrap();
    retry_complete(job, &dir.path().join("pass-2"));
    assert_eq!(fs::read(&pass).unwrap(), b"unrelated file");
}

#[test]
fn lrpt_retry_cannot_publish_into_a_directory_replaced_during_write() {
    let dir = tempfile::tempdir().unwrap();
    let pass = dir.path().join("pass");
    let mut job = interrupted(&pass);
    let moved = dir.path().join("moved");
    let result = job.write_with(|file, image, folder| {
        fs::rename(&pass, &moved).unwrap();
        fs::create_dir(&pass).unwrap();
        file.write(image, folder)
    });
    assert!(result.is_err());
    assert_eq!(fs::read_dir(&pass).unwrap().count(), 0);
    crate::test_util::assert_png_file(&moved.join("apid65.png"));
    retry_complete(job, &dir.path().join("pass-2"));
}

#[test]
fn lrpt_reservation_pins_the_directory_before_exposing_the_pass_name() {
    let root = tempfile::tempdir().unwrap();
    let pass = root.path().join("pass");
    let mut job = full_pass(pass.clone());
    job.prepare().unwrap();
    let moved = root.path().join("moved");
    fs::rename(&pass, &moved).unwrap();
    fs::create_dir(&pass).unwrap();
    let pinned = job.reserved.as_ref().unwrap();
    assert!(same_object(
        &pinned.handle.metadata().unwrap(),
        &fs::metadata(&moved).unwrap()
    ));
    assert!(!job.intact());
    retry_complete(job, &root.path().join("pass-2"));
    assert_eq!(fs::read_dir(&pass).unwrap().count(), 0);
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 3);
}

#[test]
fn lrpt_staging_stays_in_private_pass_directory_and_cleans_up_failed_writes() {
    let root = tempfile::tempdir().unwrap();
    let parent = root.path().join("recordings");
    let pass = parent.join("pass");
    let mut job = interrupted(&pass);
    assert_eq!(fs::metadata(&pass).unwrap().permissions().mode() & 0o077, 0);
    let unrelated = pass.join(".apid65.png.0.part");
    fs::write(&unrelated, b"existing").unwrap();
    let moved = root.path().join("moved");
    let result = job.write_with(|file, image, folder| {
        fs::rename(&parent, &moved).unwrap();
        let saved = file.write(image, folder);
        fs::rename(&moved, &parent).unwrap();
        saved
    });
    result.unwrap();
    crate::test_util::assert_png_file(&pass.join("apid65.png"));
    assert_eq!(fs::read(unrelated).unwrap(), b"existing");
    assert_eq!(fs::read_dir(pass).unwrap().count(), 5);
}

#[test]
fn lrpt_unsupported_rename_keeps_unique_pass_and_publishes_png_without_clobbering() {
    use rustix::io::Errno;

    let root = tempfile::tempdir().unwrap();
    let previous = root.path().join("pass");
    let channel = Output::Channel(64);
    let name = channel.filename();
    fs::create_dir(&previous).unwrap();
    fs::write(previous.join(&name), b"previous pass").unwrap();
    let dir = reserve_with(&previous, |_, _| Err(Errno::INVAL)).unwrap();
    assert_ne!(dir.path, previous);
    assert_eq!(dir.path.parent(), Some(root.path()));
    let mut stage = StagedPng::create(&dir.handle, &name).unwrap();
    let image = full_pass(previous.clone()).image;
    channel
        .render(&image)
        .unwrap()
        .write_to_png(&mut stage.file)
        .unwrap();
    stage.finish_publish(&name, Err(Errno::INVAL)).unwrap();
    let metadata = stage.file.metadata().unwrap();
    drop(stage);
    let output = dir.path.join(&name);
    crate::test_util::assert_png_file(&output);
    let mut second = StagedPng::create(&dir.handle, &name).unwrap();
    let error = second.finish_publish(&name, Err(Errno::INVAL)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    drop(second);
    assert!(unchanged(&output, &metadata));
    assert_eq!(fs::read_dir(dir.path).unwrap().count(), 1);
    assert_eq!(fs::read(previous.join(name)).unwrap(), b"previous pass");
}

#[test]
fn lrpt_rename_permission_errors_do_not_use_the_fallback() {
    use rustix::io::Errno;

    let root = tempfile::tempdir().unwrap();
    let pass = root.path().join("pass");
    let error = reserve_with(&pass, |_, _| Err(Errno::ACCESS))
        .err()
        .unwrap();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    let dir = reserve(&pass).unwrap();
    let name = Output::Channel(64).filename();
    let mut stage = StagedPng::create(&dir.handle, &name).unwrap();
    let error = stage.finish_publish(&name, Err(Errno::ACCESS)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    drop(stage);
    assert_eq!(fs::read_dir(&pass).unwrap().count(), 0);
}
