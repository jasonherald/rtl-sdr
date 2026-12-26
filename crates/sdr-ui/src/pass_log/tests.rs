use super::*;
use crate::sidebar::satellites_recorder::{default_tune, synthetic_meteor_m2_3, test_time};
use std::time::{Duration, Instant};

pub(crate) fn arm(log: &PassLog, output: PassOutput, audio_path: Option<PathBuf>) {
    let now = test_time();
    let mut pass = synthetic_meteor_m2_3(now, 0, 600, 44.0);
    match output {
        PassOutput::AptPng(_) => pass.satellite = "NOAA 19".into(),
        PassOutput::SstvDir(_) => pass.satellite = "ISS (ZARYA)".into(),
        PassOutput::LrptDir(_) => {}
    }
    log.arm(&State::BeforePass {
        pass,
        tuned_at: now,
        saved_tune: default_tune(),
        output,
        audio_path,
    });
}

pub(crate) fn read(log: &PassLog, root: &Path, count: usize) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    let ctx = glib::MainContext::ref_thread_default();
    loop {
        if !log.in_progress()
            && let Ok(s) = fs::read_to_string(root.join("pass-log.txt"))
            && s.lines().count() >= count
        {
            assert_eq!(s.lines().count(), count);
            return s;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the pass log"
        );
        if !ctx.iteration(false) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[test]
fn pass_log_separates_overlapping_saves_and_unconfirmed_audio() {
    glib::MainContext::new().with_thread_default(|| {
        let log = PassLog::default();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let audio = root.join("attempt.wav");
        fs::write(&audio, [0; 256]).unwrap();
        let output = PassOutput::SstvDir(root.join("pass"));
        arm(&log, output.clone(), Some(audio.clone()));
        log.audio_requested(&audio);
        let earlier = log.take().unwrap();
        assert!(log.in_progress(), "PNG export still pending");
        arm(&log, output, Some(root.join("next.wav")));
        log.audio_requested(&root.join("next.wav"));
        log.audio_started(&root.join("wrong.wav"));
        log.interrupt();
        log.take().unwrap().finish(2, 1, true);
        assert!(log.in_progress());
        earlier.finish(0, 0, false);
        log.audio_started(&audio);
        assert!(log.take().is_none());
        let text = read(&log, root, 2);
        assert!(text.contains("2024-06-15 18:00:00Z ISS (ZARYA) 44° SSTV"));
        assert!(text.contains("armed, 0 frames decoded, no PNGs saved, WAV 256 bytes"));
        assert!(text.contains("interrupted, 2 frames decoded, PNG save failed (1 confirmed), WAV start unconfirmed"));
    }).unwrap();
}

#[test]
fn pass_log_creates_parent_appends_single_lines_and_rejects_symlinks() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("new/pass-log.txt");
    append(&path, "one\nline").unwrap();
    append(&path, "second").unwrap();
    let alias = tmp.path().join("link");
    std::os::unix::fs::symlink(&path, &alias).unwrap();
    assert!(append(&alias, "wrong destination").is_err());
    assert!(append(tmp.path(), "directory").is_err());
    assert!(append(&path.join("nested"), "invalid parent").is_err());
    assert!(tmp.path().is_dir());
    assert_eq!(fs::read_to_string(path).unwrap(), "one line\nsecond\n");
}

#[test]
fn pass_log_write_error_releases_the_quit_guard() {
    glib::MainContext::new()
        .with_thread_default(|| {
            let log = PassLog::default();
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let file = root.join("regular-file");
            fs::write(&file, "keep").unwrap();
            arm(&log, PassOutput::AptPng(file.join("image.png")), None);
            log.abort("cancelled");
            arm(&log, PassOutput::AptPng(root.join("image.png")), None);
            log.abort("rejected");
            log.abort("duplicate");
            assert!(read(&log, root, 1).ends_with("APT — aborted, rejected\n"));
            assert_eq!(fs::read_to_string(file).unwrap(), "keep");
        })
        .unwrap();
}

pub(crate) fn redirect(log: &PassLog, root: &Path) {
    log.active.borrow_mut().as_mut().expect("armed pass").log = root.join("pass-log.txt");
}
