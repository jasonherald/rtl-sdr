use super::*;
use gtk4::cairo;
use std::cell::RefCell;
use std::fs;
use std::sync::Barrier;
use std::time::{Duration, Instant};

fn chart(value: u8) -> WefaxSnapshot {
    WefaxSnapshot {
        width: 2,
        height: 1,
        pixels: vec![value, value],
    }
}

fn read_pixel(path: &Path) -> u8 {
    let mut file = File::open(path).unwrap();
    let mut surface = cairo::ImageSurface::create_from_png(&mut file).unwrap();
    assert_eq!((surface.width(), surface.height()), (2, 1));
    surface.data().unwrap()[0]
}

#[test]
fn concurrent_charts_preserve_existing_files_and_each_others_pixels() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("wefax-2026-12-19-180002.png");
    fs::write(&base, b"previous chart").unwrap();
    let barrier = Barrier::new(4);
    let paths = std::thread::scope(|scope| {
        let workers: Vec<_> = [12, 45, 78, 111]
            .into_iter()
            .map(|value| {
                let (base, barrier) = (&base, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    let path = save_chart(base, &chart(value)).unwrap();
                    (path, value)
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|w| w.join().unwrap())
            .collect::<Vec<_>>()
    });
    for (path, value) in paths {
        assert_eq!(read_pixel(&path), value);
    }
    assert_eq!(fs::read(&base).unwrap(), b"previous chart");
    for suffix in 1..=4 {
        assert!(
            dir.path()
                .join(format!("wefax-2026-12-19-180002-{suffix}.png"))
                .is_file()
        );
    }
}

#[test]
fn invalid_chart_leaves_no_partial_export_and_the_name_can_be_reused() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("charts/wefax.png");
    let mut bad = chart(12);
    bad.pixels.push(91);
    assert!(matches!(
        save_chart(&base, &bad),
        Err(ViewerError::InvalidBuffer(_))
    ));
    assert!(!base.exists());
    assert_eq!(save_chart(&base, &chart(55)).unwrap(), base);
    assert_eq!(read_pixel(&base), 55);
}

#[test]
fn failed_encoder_leaves_a_concurrent_success_and_no_partial_file() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("wefax.png");
    let result = save_png(&base, |file| {
        file.write_all(b"partial").unwrap();
        assert!(!base.exists(), "the incomplete chart must remain private");
        assert_eq!(save_chart(&base, &chart(71)).unwrap(), base);
        Err(ViewerError::InvalidBuffer(
            "simulated encoder failure".into(),
        ))
    });
    assert!(matches!(result, Err(ViewerError::InvalidBuffer(_))));
    assert_eq!(read_pixel(&base), 71);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn save_propagates_directory_and_publish_errors() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file");
    fs::write(&file, b"original").unwrap();
    assert!(matches!(
        save_chart(&file.join("wefax.png"), &chart(15)),
        Err(ViewerError::Io {
            op: "create_dir_all",
            ..
        })
    ));
    #[cfg(unix)]
    assert!(matches!(
        save_chart(&dir.path().join("invalid\0.png"), &chart(15)),
        Err(ViewerError::Io {
            op: "publish chart",
            ..
        })
    ));
    assert_eq!(fs::read(&file).unwrap(), b"original");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn simultaneous_worker_results_release_the_quit_guard_even_on_error() {
    let context = glib::MainContext::new();
    context
        .with_thread_default(|| {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().join("wefax.png");
            fs::write(&base, b"previous chart").unwrap();
            let saves = ChartSaves::default();
            let results = Rc::new(RefCell::new(Vec::new()));
            for path in [base.clone(), base.join("invalid.png")] {
                let results = Rc::clone(&results);
                let active = saves.clone();
                saves.save_at(path, chart(123), move |result| {
                    results.borrow_mut().push((active.in_progress(), result));
                });
            }
            assert!(saves.in_progress());
            let deadline = Instant::now() + Duration::from_secs(5);
            while saves.in_progress() {
                assert!(Instant::now() < deadline, "WEFAX export did not complete");
                if !context.iteration(false) {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            let results = results.borrow();
            assert!(matches!(results.as_slice(), [(true, _), (false, _)]));
            let paths: Vec<_> = results
                .iter()
                .filter_map(|(_, r)| r.as_ref().ok())
                .collect();
            assert_eq!(paths, [&dir.path().join("wefax-1.png")]);
            assert_eq!(read_pixel(paths[0]), 123);
            assert_eq!(fs::read(base).unwrap(), b"previous chart");
        })
        .unwrap();
}
