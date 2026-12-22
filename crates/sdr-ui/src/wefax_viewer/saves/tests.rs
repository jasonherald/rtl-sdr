use super::*;
use gtk4::cairo;
use sdr_dsp::wefax::{PIXELS_PER_LINE, WefaxDecoder, WefaxLine};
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

fn replay_png(mut decoder: WefaxDecoder, audio: &[f32], block: usize, rows: u32) -> Vec<u8> {
    let mut chart = WefaxSnapshot {
        width: u32::try_from(PIXELS_PER_LINE).unwrap(),
        height: 0,
        pixels: Vec::new(),
    };
    let mut lines = vec![WefaxLine::default(); 4];
    for samples in audio.chunks(block) {
        let count = decoder.process(samples, &mut lines).unwrap();
        for line in &lines[..count] {
            chart.pixels.extend_from_slice(&line.pixels);
            chart.height += 1;
        }
    }
    assert_eq!(chart.height, rows);
    let dir = tempfile::tempdir().unwrap();
    let published = save_chart(&dir.path().join("replay.png"), &chart).unwrap();
    published.verified_png().unwrap()
}

#[test]
fn wefax_airspy_nmf_replay_exports_the_same_png_across_block_sizes() {
    // This 12-second excerpt from Boston starts mid-chart, without phasing.
    let mut wav =
        hound::WavReader::open("../sdr-dsp/tests/data/wefax_nmf_present_12k.wav").unwrap();
    let audio = wav.samples::<f32>().collect::<Result<Vec<_>, _>>().unwrap();
    let render = |block| {
        let decoder = WefaxDecoder::new_free_running(wav.spec().sample_rate);
        replay_png(decoder, &audio, block, 24)
    };
    assert!(render(8192) == render(997));
}

#[test]
fn wefax_synced_surface_replay_exports_the_same_png_across_block_sizes() {
    // The WAV header overstates the size. Read all complete samples in
    // this fixture and fail on any earlier truncation.
    const COMPLETE_SAMPLES: usize = 5_201_865;
    let mut wav =
        hound::WavReader::open("../sdr-dsp/tests/data/wefax_surface_48hr_11025hz.wav").unwrap();
    let audio: Vec<_> = wav
        .samples::<i16>()
        .take(COMPLETE_SAMPLES)
        .map(|s| f32::from(s.unwrap()) / 32_768.0)
        .collect();
    assert_eq!(audio.len(), COMPLETE_SAMPLES);
    let render = |block| {
        let decoder = WefaxDecoder::new(wav.spec().sample_rate).unwrap();
        replay_png(decoder, &audio, block, 893)
    };
    assert!(render(8192) == render(997));
}

#[test]
fn concurrent_charts_preserve_existing_files_and_each_others_pixels() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("wefax-2026-12-19-180002.png");
    fs::write(&base, b"previous chart").unwrap();
    let barrier = Barrier::new(4);
    let mut results = std::thread::scope(|scope| {
        let workers: Vec<_> = [12, 45, 78, 111]
            .into_iter()
            .map(|value| {
                let (base, barrier) = (&base, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    (save_chart(base, &chart(value)).unwrap(), value)
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|w| w.join().unwrap())
            .collect::<Vec<_>>()
    });
    results.sort_by_key(|(published, _)| published.sequence);
    assert!(
        results
            .windows(2)
            .all(|pair| pair[0].0.sequence < pair[1].0.sequence)
    );
    assert_eq!(fs::read(&base).unwrap(), b"previous chart");
    for (suffix, (published, value)) in (1..).zip(results) {
        assert_eq!(
            published.path,
            dir.path()
                .join(format!("wefax-2026-12-19-180002-{suffix}.png"))
        );
        assert_eq!(read_pixel(&published.path), value);
    }
}

#[test]
fn wefax_history_orders_late_thumbnails_by_publication() {
    let dir = tempfile::tempdir().unwrap();
    let saves = ChartSaves::default();
    let mut publications = (0..7)
        .map(|value| {
            let path = dir.path().join(format!("{value}.png"));
            Some(save_chart(&path, &chart(value)).unwrap())
        })
        .collect::<Vec<_>>();
    // #4 goes between visible entries, #6 evicts #1, then #0 is too old.
    for index in [1, 3, 5, 2, 4, 6, 0] {
        saves.record(SavedCapture {
            published: publications[index].take().unwrap(),
            thumb: Thumbnail::default(),
        });
    }
    assert_eq!(saves.history().n_items(), MAX_RECENT);
    for (index, expected) in (0..MAX_RECENT).zip([6, 5, 4, 3, 2]) {
        let item = saves.history().item(index).unwrap();
        let capture = SavedCapture::from_item(&item).unwrap();
        assert_eq!(
            capture.published.path,
            dir.path().join(format!("{expected}.png"))
        );
    }
}

#[test]
fn wefax_history_rejects_a_reused_path_and_in_place_changes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chart.png");
    let first = save_chart(&path, &chart(10)).unwrap();
    assert_eq!(
        first.clone().verified_png().unwrap(),
        fs::read(&path).unwrap()
    );
    // Keep the old file on disk so the two inodes are guaranteed distinct,
    // even on filesystems with coarse timestamps and immediate inode reuse.
    fs::rename(&path, dir.path().join("moved.png")).unwrap();
    let second = save_chart(&path, &chart(20)).unwrap();
    assert!(matches!(first.verified_png(), Err(OpenChartError::Changed)));
    assert_eq!(
        second.clone().verified_png().unwrap(),
        fs::read(&path).unwrap()
    );
    fs::write(&path, b"edited").unwrap();
    assert!(matches!(
        second.verified_png(),
        Err(OpenChartError::Changed)
    ));
}

#[test]
fn wefax_history_rejects_a_fifo_without_waiting_for_a_writer() {
    use std::sync::mpsc;
    const OPEN_TIMEOUT: Duration = Duration::from_secs(5);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chart.png");
    let saved = save_chart(&path, &chart(42)).unwrap();
    fs::rename(&path, dir.path().join("moved.png")).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    let (tx, rx) = mpsc::channel();
    let worker = std::thread::spawn(move || tx.send(saved.verified_png()));
    let result = rx.recv_timeout(OPEN_TIMEOUT);
    // Release a regressed blocking open so a failure cannot hang the suite.
    let _release = result
        .is_err()
        .then(|| File::options().read(true).write(true).open(&path).unwrap());
    worker.join().unwrap().unwrap();
    assert!(matches!(result, Ok(Err(OpenChartError::Changed))));
}

#[test]
fn wefax_history_rejects_a_link_back_to_the_original_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chart.png");
    let saved = save_chart(&path, &chart(42)).unwrap();
    let moved = dir.path().join("moved.png");
    fs::rename(&path, &moved).unwrap();
    std::os::unix::fs::symlink(moved, path).unwrap();
    assert!(
        matches!(saved.verified_png(), Err(OpenChartError::Read(e)) if e.raw_os_error() == Some(libc::ELOOP))
    );
}

#[test]
fn wefax_digest_counts_only_bytes_accepted_by_the_writer() {
    use std::io::Write;

    let mut output = [0; 3];
    let mut writer = PngWriter::new(&mut output[..]);
    assert_eq!(writer.write(&[1, 2, 3, 4]).unwrap(), 3);
    writer.flush().unwrap();
    let digest = writer.digest().unwrap();
    let mut expected = glib::Checksum::new(glib::ChecksumType::Sha256).unwrap();
    expected.update(&output);
    assert_eq!(digest, expected.digest());
}

#[test]
fn wefax_history_checks_contents_even_if_length_and_mtime_are_preserved() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chart.png");
    let saved = save_chart(&path, &chart(42)).unwrap();
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    let mut bytes = fs::read(&path).unwrap();
    bytes[0] ^= 1;
    fs::write(&path, bytes).unwrap();
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
    assert!(matches!(saved.verified_png(), Err(OpenChartError::Changed)));
}

#[test]
fn wefax_history_distinguishes_missing_files_and_unavailable_verification() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chart.png");
    let mut saved = save_chart(&path, &chart(25)).unwrap();
    let mut no_digest = saved.clone();
    no_digest.digest = None;
    assert!(matches!(
        no_digest.verified_png(),
        Err(OpenChartError::Unverified)
    ));
    let missing = saved.clone();
    saved.original = None;
    assert!(matches!(
        saved.verified_png(),
        Err(OpenChartError::Unverified)
    ));
    dir.close().unwrap();
    assert!(
        matches!(missing.verified_png(), Err(OpenChartError::Read(e)) if e.kind() == ErrorKind::NotFound)
    );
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
    assert_eq!(save_chart(&base, &chart(55)).unwrap().path, base);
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
        assert_eq!(save_chart(&base, &chart(71)).unwrap().path, base);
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
                saves.save_at(path, chart(123).into(), move |result| {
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
