use super::*;
use crate::pass_log::tests::{arm, read};
use crate::sidebar::satellites_recorder::PassOutput;
use sdr_radio::sstv_image::CompletedSstvImage;

#[test]
fn pass_log_sstv_counts_current_images_only_and_excludes_retry_batches() {
    glib::MainContext::new()
        .with_thread_default(|| {
            let root = tempfile::tempdir().unwrap();
            let (tx, _rx) = std::sync::mpsc::channel();
            let config = sdr_config::ConfigManager::in_memory(&serde_json::json!({}));
            let state = AppState::new_shared(tx, std::sync::Arc::new(config));
            let run = |dir: &std::path::Path, count| {
                arm(&state.pass_log, PassOutput::SstvDir(dir.to_owned()), None);
                state
                    .sstv_recording_pass
                    .replace(Some((25_544, jiff::Timestamp::now())));
                on_save_sstv_pass(&state, &glib::WeakRef::new(), dir.to_owned());
                read(&state.pass_log, root.path(), count)
            };
            let blocked = root.path().join("blocked");
            std::fs::write(&blocked, [0]).unwrap();
            state
                .sstv_completed_images
                .borrow()
                .borrow_mut()
                .push(CompletedSstvImage::for_save(1, 1, vec![[55; 3]]));
            let first = run(&blocked, 1);
            assert!(first.contains("SSTV — armed, 1 frame decoded, PNG save failed"));
            assert_eq!(state.sstv_pending_export.borrow().len(), 1);
            std::fs::remove_file(&blocked).unwrap();
            let silent = root.path().join("silent");
            let second = run(&silent, 2);
            assert!(second.ends_with("SSTV — armed, 0 frames decoded, no PNGs saved\n"));
            assert!(!silent.exists());
            assert!(blocked.join("img0.png").is_file());
            assert!(!state.is_recording());
            state
                .sstv_completed_images
                .borrow()
                .borrow_mut()
                .push(CompletedSstvImage::for_save(1, 1, vec![[77; 3]]));
            let third = run(&root.path().join("received"), 3);
            assert!(third.ends_with("SSTV — armed, 1 frame decoded, 1 PNG saved\n"));
        })
        .unwrap();
}

fn frame(value: u8) -> CompletedSstvImage {
    CompletedSstvImage::for_save(1, 1, vec![[value; 3]])
}

fn state_with_pass(dir: &std::path::Path) -> Rc<AppState> {
    let (tx, _rx) = std::sync::mpsc::channel();
    let config = sdr_config::ConfigManager::in_memory(&serde_json::json!({}));
    let state = AppState::new_shared(tx, std::sync::Arc::new(config));
    arm(&state.pass_log, PassOutput::SstvDir(dir.to_owned()), None);
    state
        .sstv_recording_pass
        .replace(Some((25_544, jiff::Timestamp::UNIX_EPOCH)));
    state
        .sstv_completed_images
        .borrow()
        .borrow_mut()
        .push(frame(10));
    state
}

#[test]
fn pass_log_keeps_late_sstv_frames_with_failed_or_panicked_prefix() {
    glib::MainContext::new()
        .with_thread_default(|| {
            for panic in [false, true] {
                let root = tempfile::tempdir().unwrap();
                let dir = root.path().join("pass");
                let state = state_with_pass(&dir);
                let frames = Rc::clone(&state.sstv_completed_images.borrow());
                let first = frames.take();
                let export = SstvExport {
                    frames: Rc::clone(&frames),
                    pass: *state.sstv_recording_pass.borrow(),
                    window: None,
                    attempt: state.pass_log.take(),
                    count: first.len(),
                };
                frames.borrow_mut().push(frame(20));
                let outcome = if panic {
                    sstv_panic_outcome(&"simulated", vec![], first, &dir)
                } else {
                    std::fs::write(&dir, b"occupied").unwrap();
                    let result = save_sstv_batches(vec![], first, dir.clone());
                    std::fs::remove_file(&dir).unwrap();
                    result
                };
                export.complete(&state, &glib::WeakRef::new(), outcome, dir.clone());
                let text = read(&state.pass_log, root.path(), 1);
                assert!(text.contains("2 frames decoded, PNG save failed"));
                assert!(state.sstv_recording_pass.borrow().is_none());
                assert!(
                    state.is_recording(),
                    "unsaved frames still need quit protection"
                );
                state.sstv_completed_images.replace(Rc::default());
                let batches = state.sstv_pending_export.take();
                assert_eq!(batches.len(), 2);
                assert_eq!(batches[1].start_index, 1);
                assert_eq!(batches[1].images[0].pixels, [[20; 3]]);
                let retried = save_sstv_batches(batches, vec![], root.path().join("next"));
                assert!(retried.retained.is_empty());
                assert!(!state.is_recording());
                assert!(dir.join("img0.png").is_file());
                assert!(dir.join("img1.png").is_file());
            }
        })
        .unwrap();
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_pass_log_sstv_closes_only_unchanged_viewer_without_late_frames() {
    adw::init().unwrap();
    for (late, new_pass) in [(false, false), (true, false), (false, true), (true, true)] {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("pass");
        let state = state_with_pass(&dir);
        let window = adw::Window::new();
        window.set_hide_on_close(true);
        window.present();
        state.sstv_viewer_window.replace(Some(window.downgrade()));
        on_save_sstv_pass(&state, &glib::WeakRef::new(), dir.clone());
        if late {
            state
                .sstv_completed_images
                .borrow()
                .borrow_mut()
                .push(frame(20));
        }
        let next = (25_544, jiff::Timestamp::now());
        if new_pass {
            state.sstv_completed_images.replace(Rc::default());
            state.sstv_recording_pass.replace(Some(next));
        }
        let text = read(&state.pass_log, root.path(), 1);
        let expected = if late {
            "2 frames decoded, 1 PNG saved"
        } else {
            "1 frame decoded, 1 PNG saved"
        };
        assert!(text.contains(expected), "{text}");
        assert_eq!(window.is_visible(), late || new_pass);
        assert_eq!(
            *state.sstv_recording_pass.borrow(),
            new_pass.then_some(next)
        );
        assert_eq!(state.sstv_pending_export.borrow().len(), usize::from(late));
        assert!(state.sstv_completed_images.borrow().borrow().is_empty());
        window.destroy();
    }
}
