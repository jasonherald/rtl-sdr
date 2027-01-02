//! Compare the actual scanner controller paths, including frontend,
//! squelch and the final speaker mute. Only the separate live check opens USB.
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

mod auto_squelch;
mod ctcss;
mod full_span;
mod grid;
#[cfg(target_os = "linux")]
mod live;
mod manual;
mod range;
mod replay;
mod voice;

const AWAY: i32 = 1_000_000;

const STEP: i32 = 12_500;
// For three contiguous allocations, park in the gap between passbands
// so DC is clear even at 50 kHz post-decimation.
const GAP: i32 = -STEP / 2;
const DENSE_BW: f64 = 12_000.0;
const ONSET_MS: usize = 80;
const SHORT_MS: usize = 70;
const BLIP_MS: usize = 30;
const MIN_SHORT_FRAMES: usize = 4 * AUDIO_READ_FRAMES; // 40 ms at 48 kHz
const DURATION_MS: usize = 520;
const AIRSPY_RATE: f64 = 2_500_000.0;
const RTL_RATE: f64 = 2_400_000.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scene {
    Call,
    Third,
    Wide(u16),
    Grid(grid::Signal),
    Short,
    Blip,
    Noise,
    WrongTone,
    Neighbor,
    Dc,
    Between,
    Weak,
    Overlap,
}
impl Scene {
    fn expects_silence(self) -> bool {
        match self {
            Self::Call | Self::Third | Self::Wide(_) | Self::Short | Self::Overlap => false,
            Self::Grid(signal) => signal.expected().is_none(),
            Self::Blip
            | Self::Noise
            | Self::WrongTone
            | Self::Neighbor
            | Self::Weak
            | Self::Dc
            | Self::Between => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Sequential,
    Cluster,
    Range,
}

fn samples(rate: f64, ms: usize) -> usize {
    (rate * ms as f64 / 1000.0).round() as usize
}

fn configure(rig: &mut Rig, rate: f64, device: SourceType) {
    let state = &mut rig.state;
    state.sample_rate = rate;
    state.source_type = device;
    state.channel.vfo_offset = 0.0;
    let ratio = auto_decimation_ratio(rate, state.radio.demod_config().if_sample_rate);
    state.frontend = IqFrontend::new(rate, ratio, DEFAULT_FFT_SIZE, FftWindow::Nuttall, true)
        .expect("valid comparison frontend geometry");
    rebuild_vfo(state).expect("configure NFM at the requested input rate");
    rig.command(UiToDsp::SetFftEnabled(false));
}

fn receiver_at(rate: f64) -> (Rig, Arc<AtomicUsize>, mpsc::Sender<replay::Burst>) {
    receiver_with_noise(rate, 0.0)
}

fn receiver_with_noise(
    rate: f64,
    noise: f32,
) -> (Rig, Arc<AtomicUsize>, mpsc::Sender<replay::Burst>) {
    let cursor = Arc::new(AtomicUsize::new(0));
    let (signal, rx) = mpsc::channel();
    let rig = Rig::live(|source| {
        Box::new(replay::Replay::sweeping(
            rate,
            cursor.clone(),
            source,
            rx,
            noise,
        ))
    });
    (rig, cursor, signal)
}

fn read_block(rig: &mut Rig) {
    rig.state.diag.audio_frames_written = 0;
    process_iq_block(&mut rig.state, &rig.tx, &rig.fft);
}

fn channels_for(scene: Scene) -> Vec<ScannerChannel> {
    if let Scene::Grid(signal) = scene {
        return signal.channels();
    }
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
    channels
}

fn start_windows(rig: &mut Rig, mode: Mode, channel: ScannerChannel) {
    start_scan(
        rig,
        mode,
        vec![
            channel,
            bookmark(-OFFSET),
            bookmark(AWAY - OFFSET),
            bookmark(AWAY + OFFSET),
        ],
    );
}

fn start_scan(rig: &mut Rig, mode: Mode, channels: Vec<ScannerChannel>) {
    rig.command(UiToDsp::UpdateScannerChannels(channels));
    rig.command(match mode {
        Mode::Range => unreachable!("Range Search uses a grid"),
        Mode::Sequential => UiToDsp::SetScannerEnabled(true),
        Mode::Cluster => UiToDsp::StartBookmarkCluster {
            source_id: rig.state.source_id,
            priority_interruption: false,
        },
    });
    assert_eq!(rig.state.scan.cluster.is_some(), mode == Mode::Cluster);
    assert_eq!(
        rig.state.scan.scanner.is_enabled(),
        mode == Mode::Sequential
    );
}

// Linux scheduler time charged to this DSP test thread, excluding sleeps.
// Missing counters on another platform must not be reported as zero CPU.
pub(super) fn cpu_time() -> Option<Duration> {
    let stat = std::fs::read_to_string("/proc/thread-self/schedstat").ok()?;
    Some(Duration::from_nanos(
        stat.split_whitespace().next()?.parse().ok()?,
    ))
}

#[derive(Debug, Default)]
struct Measurement {
    cpu: Option<Duration>,
    wall: Duration,
    pairs: usize,
    tunes: usize,
    first: Option<(usize, u64)>,
    active_frames: usize,
}

// Check the final PCM directly, including sub-threshold samples and both
// channels. A missing discovery or transcript owner cannot prove silence.
fn assert_silence(state: &DspState) {
    let written = &state.bufs.audio[..state.diag.audio_frames_written as usize];
    assert!(
        written.iter().all(|s| *s == sdr_types::Stereo::default()),
        "unexpected nonzero PCM in a negative control"
    );
}

// Capture the first audible block, not an RF nomination or a successful tune.
// The timestamp is when the block is ready for the sink (end of the read).
fn audible_owner(state: &DspState) -> Option<u64> {
    let frames = state.diag.audio_frames_written as usize;
    if !state.bufs.audio[..frames]
        .iter()
        .any(|s| s.l.abs().max(s.r.abs()) > PCM_FLOOR)
    {
        return None;
    }
    Some(
        state
            .transcription
            .owner
            .as_ref()
            .expect("audible channel")
            .frequency_hz,
    )
}

fn prepare_at(
    rate: f64,
    device: SourceType,
    scene: Scene,
    onset: usize,
) -> (Rig, Arc<AtomicUsize>) {
    let cursor = Arc::new(AtomicUsize::new(0));
    let mut rig = Rig::live(|rx| {
        Box::new(replay::Replay::at(
            rate,
            scene,
            cursor.clone(),
            rx.tunes,
            onset,
        ))
    });
    configure(&mut rig, rate, device);
    if scene == Scene::Third {
        rig.state.center_freq = f64::from(CENTER.strict_add_signed(GAP));
    }
    if matches!(scene, Scene::Wide(_) | Scene::Grid(_)) {
        rig.command(UiToDsp::SetDecimation(1));
        assert_eq!(rig.state.frontend.decim_ratio(), 1);
    }
    (rig, cursor)
}

fn run(rate: f64, device: SourceType, mode: Mode, scene: Scene) -> Measurement {
    trial(rate, device, mode, scene, ONSET_MS, false)
}

fn trial(
    rate: f64,
    device: SourceType,
    mode: Mode,
    scene: Scene,
    onset: usize,
    visible: bool,
) -> Measurement {
    let (mut rig, cursor) = prepare_at(rate, device, scene, onset);
    rig.command(UiToDsp::SetFftEnabled(visible));
    let cpu_start = cpu_time();
    let started = Instant::now();
    let events = if mode == Mode::Range {
        Some(range::start_pair(&mut rig))
    } else {
        start_scan(&mut rig, mode, channels_for(scene));
        None
    };
    let mut result = capture(&mut rig, &cursor, rate, scene, mode);
    result.wall = started.elapsed();
    result.cpu = cpu_time()
        .zip(cpu_start)
        .and_then(|(end, start)| end.checked_sub(start));
    result.tunes = rig.tunes.try_iter().count();
    assert_eq!(rig.fft.take_if_ready(|_| {}), visible);
    if let Some(events) = events {
        range::finish_pair(&mut rig, &events, result.first.map(|(_, hz)| hz));
    } else {
        rig.command(UiToDsp::SetScannerEnabled(false));
    }
    result
}

fn capture(
    rig: &mut Rig,
    cursor: &AtomicUsize,
    rate: f64,
    scene: Scene,
    mode: Mode,
) -> Measurement {
    let mut result = Measurement::default();
    while result.pairs < samples(rate, DURATION_MS) {
        // Counters normally reset on a diagnostic timer. Use only frames
        // written by this read, even on slow CI hosts.
        rig.state.diag.audio_frames_written = 0;
        process_iq_block(&mut rig.state, &rig.tx, &rig.fft);
        let next = cursor.load(Ordering::Relaxed);
        assert!(
            next > result.pairs && rig.state.scanner_active(),
            "stalled {rate} {mode:?} {scene:?}"
        );
        result.pairs = next;
        if let Scene::Grid(signal) = scene {
            signal.check_owner(&rig.state);
        }
        if scene.expects_silence() {
            assert_silence(&rig.state);
        } else if scene == Scene::Short {
            let n = rig.state.diag.audio_frames_written as usize;
            result.active_frames += rig.state.bufs.audio[..n]
                .iter()
                .filter(|s| s.l.abs().max(s.r.abs()) > PCM_FLOOR)
                .count();
        }
        if (result.first.is_none() || mode == Mode::Range)
            && let Some(hz) = audible_owner(&rig.state)
        {
            let first = result.first.get_or_insert((next, hz));
            assert_eq!(first.1, hz, "owner changed while playing {scene:?}");
        }
    }
    assert_eq!(result.pairs, samples(rate, DURATION_MS));
    result
}

pub(super) fn cpu_percent(cpu: Option<Duration>, ms: f64) -> String {
    cpu.map_or_else(
        || "n/a".into(),
        |d| format!("{:.2}", d.as_secs_f64() * 100_000.0 / ms),
    )
}

fn measurement_row(
    m: &Measurement,
    rate: f64,
    device: SourceType,
    mode: Mode,
    scene: Scene,
) -> String {
    let ms = m.pairs as f64 * 1000.0 / rate;
    let cpu = cpu_percent(m.cpu, ms);
    let latency = m.first.map_or_else(
        || "none,".into(),
        |(at, owner)| format!("{:.2},{owner}", at as f64 * 1000.0 / rate - ONSET_MS as f64),
    );
    let scenario = match scene {
        Scene::Grid(signal) => signal.label(),
        _ => format!("{scene:?}"),
    };
    format!(
        "scan,{device:?},{rate},{mode:?},{scenario},{},{cpu},{:.2},{latency}",
        m.tunes,
        ms / m.wall.as_secs_f64() / 1000.0
    )
}

fn check(m: &Measurement, rate: f64, mode: Mode, scene: Scene) {
    if mode == Mode::Cluster {
        assert_eq!(m.tunes, 1, "unexpected retune in a single window");
    } else if matches!(scene, Scene::Call | Scene::Third) {
        assert_eq!(m.tunes, if scene == Scene::Third { 3 } else { 2 });
    }
    let expected = match scene {
        Scene::Call | Scene::Third | Scene::Wide(_) => Some(STEP),
        Scene::Grid(signal) => signal.expected(),
        Scene::Overlap => Some(-STEP),
        Scene::Short if mode == Mode::Cluster => Some(STEP),
        Scene::Short => m.first.map(|_| STEP),
        Scene::Blip
        | Scene::WrongTone
        | Scene::Noise
        | Scene::Neighbor
        | Scene::Weak
        | Scene::Dc
        | Scene::Between => None,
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
