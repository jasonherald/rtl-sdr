use super::*;
use hound::{WavSpec, WavWriter};

const SAMPLE_RATE: u16 = 48_000;

fn spec(channels: u16) -> WavSpec {
    WavSpec {
        channels,
        sample_rate: u32::from(SAMPLE_RATE),
        bits_per_sample: 32,
        sample_format: SampleFormat::Float,
    }
}

#[test]
fn stereo_wav_detects_a_robot36_header_in_the_right_channel() {
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("header.wav");
    let mut writer = WavWriter::create(&wav, spec(2)).unwrap();
    // Two leaders, break, start, VIS 0x08 (LSB first), even parity, stop.
    let header = [(300, 1900_u16), (10, 1200), (300, 1900)];
    let bits = [1200, 1300, 1300, 1300, 1100, 1300, 1300, 1300, 1100, 1200];
    let tones = [(100, 0)]
        .into_iter()
        .chain(header)
        .chain(bits.map(|f| (30, f)))
        .chain([(400, 1500)]);
    let mut phase = 0.0_f32;
    for (ms, hz) in tones {
        for _ in 0..ms * u32::from(SAMPLE_RATE) / 1_000 {
            writer.write_sample(0.0_f32).unwrap();
            writer.write_sample(phase.sin()).unwrap();
            phase = (phase + std::f32::consts::TAU * f32::from(hz) / f32::from(SAMPLE_RATE))
                % std::f32::consts::TAU;
        }
    }
    writer.finalize().unwrap();
    let (_, counts) = decode(&wav, &dir.path().join("header"), None).unwrap();
    assert_eq!((counts.vis, counts.complete), (1, 0));
    assert_eq!(counts.lines, counts.partial_lines);
}

fn line() -> SstvEvent {
    SstvEvent::LineDecoded {
        mode: SstvMode::Robot12Bw,
        line_index: 0,
        pixels: vec![[12, 34, 56]; 320],
    }
}

fn completion(quality: f32) -> SstvEvent {
    SstvEvent::ImageComplete {
        image: slowrx::SstvImage::new(SstvMode::Robot12Bw, 320, 120),
        sync_quality: slowrx::SyncQuality::new(quality),
        partial: false,
    }
}

#[test]
fn eof_saves_only_received_rows_at_display_height_and_never_replaces_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("images");
    let mut replay = Replay::new(u32::from(SAMPLE_RATE), None, &out).unwrap();
    replay.event(line()).unwrap();
    replay.finish_partial().unwrap();
    assert_eq!(replay.counts.partial_lines, 1);
    let path = out.join("000-partial.png");
    let img = image::open(&path).unwrap().into_rgb8();
    assert_eq!(img.dimensions(), (320, 2));
    assert!(img.pixels().all(|p| p.0 == [12, 34, 56]));
    std::fs::write(&path, b"keep this").unwrap();
    let mut again = Replay::new(u32::from(SAMPLE_RATE), None, &out).unwrap();
    again.event(line()).unwrap();
    assert!(again.finish_partial().is_err());
    assert_eq!(std::fs::read(path).unwrap(), b"keep this");
}

#[test]
fn counts_sync_recovery_and_rejected_noise_separately_from_completed_frames() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("images");
    let mut replay = Replay::new(u32::from(SAMPLE_RATE), Some(SstvMode::Robot12Bw), &out).unwrap();
    replay
        .event(SstvEvent::SyncStart {
            mode: SstvMode::Robot12Bw,
            sample_offset: 0,
        })
        .unwrap();
    replay.event(line()).unwrap();
    replay.event(completion(0.0)).unwrap();
    replay.finish_partial().unwrap();
    assert_eq!(replay.counts.rejected, 1);
    assert_eq!(replay.counts.sync, 1);
    assert_eq!(replay.counts.partial_lines, 0);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    for line_index in 0..120 {
        replay
            .event(SstvEvent::LineDecoded {
                mode: SstvMode::Robot12Bw,
                line_index,
                pixels: vec![[99; 3]; 320],
            })
            .unwrap();
    }
    replay.event(completion(0.9)).unwrap();
    assert_eq!(replay.counts.complete, 1);
    let image = image::open(out.join("000-complete.png"))
        .unwrap()
        .into_rgb8();
    assert_eq!(image.dimensions(), (320, 240));
    assert_eq!(image.get_pixel(319, 239).0, [99; 3]);
}

#[test]
fn silence_and_bad_samples_do_not_create_output() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("images");
    let wav = dir.path().join("audio.wav");
    for (channels, sample) in [(1, 0.0_f32), (1, f32::NAN), (3, 0.0)] {
        let mut writer = WavWriter::create(&wav, spec(channels)).unwrap();
        for _ in 0..channels {
            writer.write_sample(sample).unwrap();
        }
        writer.finalize().unwrap();
        assert_eq!(
            decode(&wav, &out, None).is_ok(),
            channels == 1 && sample.is_finite()
        );
        assert!(!out.exists());
    }
}

#[test]
fn cli_requires_input_and_rejects_unknown_options() {
    for args in [
        vec!["replay"],
        vec!["replay", "out"],
        vec!["replay", "--force", "out", "a.wav"],
    ] {
        assert!(command().try_get_matches_from(args).is_err());
    }
    let args = command()
        .try_get_matches_from(["replay", "--robot36", "out", "a.wav", "b.wav"])
        .unwrap();
    assert!(args.get_flag("robot36"));
    assert_eq!(args.get_many::<PathBuf>("WAV").unwrap().len(), 2);
}

#[test]
fn batch_rejects_duplicate_stems_and_existing_folders_before_writing() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("out");
    let inputs = [PathBuf::from("a/pass.wav"), PathBuf::from("b/pass.wav")];
    assert!(plan_inputs(&root, &inputs).is_err());
    assert!(!root.exists());

    let unique = [PathBuf::from("a/pass.wav"), PathBuf::from("b/next.wav")];
    let plan = plan_inputs(&root, &unique).unwrap();
    assert_eq!(plan[0].1, root.join("pass"));
    assert_eq!(plan[1].1, root.join("next"));
    std::fs::create_dir_all(root.join("next")).unwrap();
    assert!(plan_inputs(&root, &unique).is_err());
    assert!(!root.join("pass").exists());
}

#[cfg(unix)]
#[test]
fn cli_preserves_non_utf8_paths() {
    use std::os::unix::ffi::OsStrExt;
    let input = std::ffi::OsStr::from_bytes(b"pass-\xff.wav");
    let args = command()
        .try_get_matches_from([std::ffi::OsStr::new("replay"), "out".as_ref(), input])
        .unwrap();
    assert_eq!(args.get_one::<PathBuf>("WAV").unwrap(), Path::new(input));
}
