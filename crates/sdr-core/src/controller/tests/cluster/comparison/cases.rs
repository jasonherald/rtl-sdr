//! The signals and receivers that are compared.
use super::*;

fn compare(device: SourceType, rate: f64, scene: Scene) {
    for mode in [Mode::Sequential, Mode::Cluster] {
        let m = run(rate, device, mode, scene);
        eprintln!("{}", measurement_row(&m, rate, device, mode, scene));
        check(&m, rate, mode, scene);
        if scene == Scene::Short && mode == Mode::Cluster {
            eprintln!("short,{device:?},{rate},{}", m.active_frames);
            // A short tail alone is insufficient. Require at least 40 ms
            // of above-floor stereo output at 48 kHz.
            assert!(m.active_frames >= MIN_SHORT_FRAMES, "{rate} {m:?}");
        }
    }
}

#[test]
fn both_paths_reach_the_later_bookmark_without_the_display() {
    compare(SourceType::RtlSdr, RTL_RATE, Scene::Call);
    compare(SourceType::Airspy, AIRSPY_RATE, Scene::Third);
}

#[test]
fn cluster_replay_covers_short_overlapping_and_rejected_signals() {
    compare(SourceType::Airspy, AIRSPY_RATE, Scene::Short);
    for scene in [
        Scene::Short,
        Scene::Blip,
        Scene::Overlap,
        Scene::WrongTone,
        Scene::Noise,
        Scene::Neighbor,
    ] {
        let m = run(RTL_RATE, SourceType::RtlSdr, Mode::Cluster, scene);
        check(&m, RTL_RATE, Mode::Cluster, scene);
    }
}

#[test]
#[ignore = "opt-in release-mode comparison across local receiver rates"]
fn rate_matrix() {
    eprintln!(
        "\nkind,device,rate_hz,mode,scene,tunes,dsp_cpu_percent,realtime_x,first_audio_ms,owner_hz"
    );
    for (device, rates) in [
        (SourceType::RtlSdr, sdr_source_rtlsdr::SAMPLE_RATES),
        (SourceType::Airspy, sdr_source_airspy::DEFAULT_SAMPLE_RATES),
    ] {
        for &rate in rates {
            for scene in [
                Scene::Call,
                Scene::Third,
                Scene::Short,
                Scene::Blip,
                Scene::Overlap,
                Scene::WrongTone,
                Scene::Noise,
                Scene::Neighbor,
            ] {
                compare(device, rate, scene);
            }
        }
    }
}

/// Scaling experiment. Keep decimation at one, the same caller and one
/// verified tune. Only the number of watched channels changes.
#[test]
#[ignore = "opt-in release-mode channel scaling comparison"]
fn channel_scaling() {
    for &rate in sdr_source_airspy::DEFAULT_SAMPLE_RATES {
        for count in [2, 8, 32, 64] {
            for scene in [Scene::Wide(count), grid::dense(count)] {
                let m = run(rate, SourceType::Airspy, Mode::Cluster, scene);
                eprintln!(
                    "\n{}",
                    measurement_row(&m, rate, SourceType::Airspy, Mode::Cluster, scene)
                );
                check(&m, rate, Mode::Cluster, scene);
            }
        }
    }
}

#[test]
fn wide_scan_uses_one_window_and_the_correct_off_center_owner() {
    let scene = Scene::Wide(8);
    let result = run(AIRSPY_RATE, SourceType::Airspy, Mode::Cluster, scene);
    check(&result, AIRSPY_RATE, Mode::Cluster, scene);
}

#[test]
fn no_audio_and_unavailable_cpu_have_distinct_columns() {
    let mut result = Measurement {
        cpu: None,
        wall: Duration::from_millis(260),
        pairs: samples(RTL_RATE, DURATION_MS),
        tunes: 1,
        first: None,
        active_frames: 0,
    };
    let row = |m: &Measurement| {
        measurement_row(m, RTL_RATE, SourceType::RtlSdr, Mode::Cluster, Scene::Short)
    };
    assert_eq!(
        row(&result),
        "scan,RtlSdr,2400000,Cluster,Short,1,n/a,2.00,none,"
    );
    result.cpu = Some(Duration::from_millis(130));
    result.first = Some((
        samples(RTL_RATE, ONSET_MS + 40),
        bookmark(STEP).key.frequency_hz,
    ));
    check(&result, RTL_RATE, Mode::Cluster, Scene::Short);
    assert_eq!(
        row(&result),
        "scan,RtlSdr,2400000,Cluster,Short,1,25.00,2.00,40.00,146012500"
    );
}
