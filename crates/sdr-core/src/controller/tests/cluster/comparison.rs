//! Compare the actual bookmark controller paths, including frontend,
//! squelch and the final speaker mute. No receiver or sound device required.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "bounded sample counts, normalized IQ and benchmark output"
)]
use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

mod replay;

const STEP: i32 = 12_500;
// For three contiguous allocations, park in the gap between passbands
// so DC is clear even at 50 kHz post-decimation.
const GAP: i32 = -STEP / 2;
const DENSE_BW: f64 = 12_000.0;
const ONSET_MS: usize = 80;
const SHORT_END_MS: usize = 150;
const DURATION_MS: usize = 520;
const AIRSPY_RATE: f64 = 2_500_000.0;
const RTL_RATE: f64 = 2_400_000.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scene {
    Call,
    Third,
    Wide(u16),
    Short,
    Noise,
    WrongTone,
    Neighbor,
    Overlap,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Sequential,
    Cluster,
}

fn samples(rate: f64, ms: usize) -> usize {
    (rate * ms as f64 / 1000.0).round() as usize
}

fn configure(rig: &mut Rig, rate: f64, device: SourceType) {
    let state = &mut rig.state;
    state.sample_rate = rate;
    state.source_type = device;
    state.vfo_offset = 0.0;
    let ratio = auto_decimation_ratio(rate, state.radio.demod_config().if_sample_rate);
    state.frontend =
        IqFrontend::new(rate, ratio, DEFAULT_FFT_SIZE, FftWindow::Nuttall, true).unwrap();
    rebuild_vfo(state).unwrap();
    rig.command(UiToDsp::SetFftEnabled(false));
}

fn start_scan(rig: &mut Rig, mode: Mode, scene: Scene) {
    let mut channels = vec![bookmark(-STEP), bookmark(STEP)];
    if scene == Scene::Third {
        channels.insert(1, bookmark(0));
        for channel in &mut channels {
            channel.bandwidth = DENSE_BW;
        }
    }
    if let Scene::Wide(count) = scene {
        // Hold the same RF span and shared transform at every channel count.
        // Odd multiples keep DC between the middle two 25 kHz allocations.
        let n = i32::from(count);
        channels = (0..n).map(|i| bookmark((2 * i + 1 - n) * STEP)).collect();
    }
    if scene == Scene::WrongTone {
        channels[1].ctcss = Some(sdr_radio::af_chain::CtcssMode::Tone(123.0));
    }
    rig.command(UiToDsp::UpdateScannerChannels(channels));
    rig.command(match mode {
        Mode::Sequential => UiToDsp::SetScannerEnabled(true),
        Mode::Cluster => UiToDsp::StartBookmarkCluster {
            source_id: rig.state.source_id,
            priority_interruption: false,
        },
    });
    assert_eq!(rig.state.cluster.is_some(), mode == Mode::Cluster);
    assert_eq!(rig.state.scanner.is_enabled(), mode == Mode::Sequential);
}

// Linux scheduler time charged to this DSP test thread, excluding sleeps.
// Missing counters on another platform must not be reported as zero CPU.
fn cpu_time() -> Option<Duration> {
    let stat = std::fs::read_to_string("/proc/thread-self/schedstat").ok()?;
    Some(Duration::from_nanos(
        stat.split_whitespace().next()?.parse().ok()?,
    ))
}

#[derive(Debug)]
struct Measurement {
    cpu: Option<Duration>,
    wall: Duration,
    pairs: usize,
    tunes: usize,
    first: Option<(usize, u64)>,
}

// Capture the first audible block, not an RF nomination or a successful tune.
// The timestamp is when the block is ready for the sink (end of the read).
fn audible_owner(state: &DspState) -> Option<u64> {
    let frames = state.audio_frames_written as usize;
    if !state.audio_buf[..frames]
        .iter()
        .any(|s| s.l.abs().max(s.r.abs()) > PCM_FLOOR)
    {
        return None;
    }
    Some(
        state
            .transcript_owner
            .as_ref()
            .expect("audible channel")
            .frequency_hz,
    )
}

fn run(rate: f64, device: SourceType, mode: Mode, scene: Scene) -> Measurement {
    let cursor = Arc::new(AtomicUsize::new(0));
    let mut rig =
        Rig::live(|rx| Box::new(replay::Replay::new(rate, scene, cursor.clone(), rx.tunes)));
    configure(&mut rig, rate, device);
    if scene == Scene::Third {
        rig.state.center_freq = f64::from(CENTER.strict_add_signed(GAP));
    }
    if matches!(scene, Scene::Wide(_)) {
        rig.command(UiToDsp::SetDecimation(1));
        assert_eq!(rig.state.frontend.decim_ratio(), 1);
    }
    let mut first = None;
    let mut pairs = 0;
    let cpu_start = cpu_time();
    let started = Instant::now();
    start_scan(&mut rig, mode, scene);
    while pairs < samples(rate, DURATION_MS) {
        // Counters normally reset on a diagnostic timer. Use only the
        // number of frames written by this read, even on slow CI hosts.
        rig.state.audio_frames_written = 0;
        process_iq_block(&mut rig.state, &rig.tx, &rig.fft);
        let next = cursor.load(Ordering::Relaxed);
        assert!(
            next > pairs && rig.state.scanner_active(),
            "stalled {device:?} {rate} {mode:?}"
        );
        pairs = next;
        if first.is_none() {
            first = audible_owner(&rig.state).map(|hz| (pairs, hz));
        }
    }
    let wall = started.elapsed();
    let cpu = cpu_time()
        .zip(cpu_start)
        .and_then(|(end, start)| end.checked_sub(start));
    let tunes = rig.tunes.try_iter().count();
    assert_eq!(pairs, samples(rate, DURATION_MS));
    assert!(!rig.fft.take_if_ready(|_| {}));
    rig.command(UiToDsp::SetScannerEnabled(false));
    Measurement {
        cpu,
        wall,
        pairs,
        tunes,
        first,
    }
}

fn report(m: &Measurement, rate: f64, device: SourceType, mode: Mode, scene: Scene) {
    let ms = m.pairs as f64 * 1000.0 / rate;
    let cpu = m.cpu.map_or_else(
        || "n/a".into(),
        |d| format!("{:.2}", d.as_secs_f64() * 100_000.0 / ms),
    );
    let latency = m.first.map_or_else(
        || "none,".into(),
        |(at, owner)| format!("{:.2},{owner}", at as f64 * 1000.0 / rate - ONSET_MS as f64),
    );
    eprintln!(
        "\nscan,{device:?},{rate},{mode:?},{scene:?},{},{cpu},{:.2},{latency}",
        m.tunes,
        ms / m.wall.as_secs_f64() / 1000.0
    );
}

fn check(m: &Measurement, rate: f64, mode: Mode, scene: Scene) {
    if mode == Mode::Cluster {
        assert_eq!(m.tunes, 1, "unexpected retune in a single window");
    } else if matches!(scene, Scene::Call | Scene::Third) {
        assert_eq!(m.tunes, if scene == Scene::Third { 3 } else { 2 });
    }
    let expected = match scene {
        Scene::Call | Scene::Third | Scene::Wide(_) => Some(STEP),
        Scene::Overlap => Some(-STEP),
        // Track short-call misses without mandating a miss. A future
        // faster confirmation still has to select the correct caller.
        Scene::Short => m.first.map(|_| STEP),
        Scene::WrongTone | Scene::Noise | Scene::Neighbor => None,
    };
    assert_eq!(
        m.first.map(|(_, owner)| owner),
        expected.map(|offset| bookmark(offset).key.frequency_hz),
        "{mode:?} {scene:?} at {rate}"
    );
    if let Some((at, _)) = m.first {
        assert!(at > samples(rate, ONSET_MS));
    }
}

fn compare(device: SourceType, rate: f64, scene: Scene) {
    for mode in [Mode::Sequential, Mode::Cluster] {
        let m = run(rate, device, mode, scene);
        report(&m, rate, device, mode, scene);
        check(&m, rate, mode, scene);
    }
}

#[test]
fn both_paths_reach_the_later_bookmark_without_the_display() {
    compare(SourceType::RtlSdr, RTL_RATE, Scene::Call);
    compare(SourceType::Airspy, AIRSPY_RATE, Scene::Third);
}

#[test]
fn cluster_replay_covers_short_overlapping_and_rejected_signals() {
    for scene in [
        Scene::Short,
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
            let scene = Scene::Wide(count);
            let m = run(rate, SourceType::Airspy, Mode::Cluster, scene);
            report(&m, rate, SourceType::Airspy, Mode::Cluster, scene);
            check(&m, rate, Mode::Cluster, scene);
        }
    }
}
