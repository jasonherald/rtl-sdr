//! Walk real controller visits with a tunable source. Up exercises the first
//! center of each window, Down its opposite edge. Check the wrap separately.
use super::*;
use crate::messages::RangeEvent;
use sdr_scanner::range::{Direction, windows::SearchWindow};

const CHANNELS: usize = 64;
const FULL_COUNT: usize = 801;
const NARROW_HZ: u32 = 8_000;
const EARLY_MS: usize = 65;
const PARTIAL_FFT_RATE: f64 = 3_200_000.0;
const CONVERTER: u64 = 120_000_000;

#[derive(Clone, Copy, Debug)]
enum Grid {
    Single,
    Dense,
    Sparse,
    Converted,
    Full,
}

impl Grid {
    fn settings(self, direction: Direction) -> (RangeSettings, BTreeSet<u64>) {
        let (count, spacing) = match self {
            Self::Single => (1, SPACING_HZ),
            Self::Dense | Self::Converted => (CHANNELS, SPACING_HZ),
            Self::Sparse => (CHANNELS, SPARSE_HZ),
            Self::Full => (FULL_COUNT, SPACING_HZ),
        };
        let step = u64::from(spacing);
        let mut settings = RangeSettings::new(LOW_HZ, LOW_HZ + (count - 1) as u64 * step);
        settings.direction = direction;
        settings.spacing_hz = spacing;
        let mut locked = BTreeSet::new();
        if matches!(self, Self::Converted) {
            settings.bandwidth_hz = NARROW_HZ;
            locked.extend([
                LOW_HZ,
                LOW_HZ + 11 * step,
                LOW_HZ + 32 * step,
                settings.upper_hz,
            ]);
        }
        (settings, locked)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Probe {
    Quiet,
    Blip,
    Call(usize),
}

impl Probe {
    fn onset(self) -> Option<usize> {
        match self {
            Self::Quiet => None,
            Self::Blip => Some(EARLY_MS),
            Self::Call(ms) => Some(ms),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Quiet => "Quiet",
            Self::Blip => "Blip",
            Self::Call(ONSET_MS) => "Edge",
            Self::Call(_) => "Early",
        }
    }
}

struct Search {
    rig: Rig,
    clock: Arc<AtomicUsize>,
    signal: mpsc::Sender<replay::Burst>,
    plan: RangePlan,
    events: RangeEvents,
    visited: usize,
    last_hit: Option<usize>,
    scheduled: Option<usize>,
    latencies: Vec<usize>,
    pending: Option<sdr_scanner::range::sweep::Target>,
}

impl Search {
    fn new(device: SourceType, rate: f64, grid: Grid, direction: Direction) -> Self {
        let clock = Arc::new(AtomicUsize::new(0));
        let (signal, rx) = mpsc::channel();
        let mut rig = Rig::live(|source| {
            Box::new(replay::Replay::sweeping(
                rate,
                clock.clone(),
                source.tunes,
                rx,
            ))
        });
        configure(&mut rig, rate, device);
        let converted = matches!(grid, Grid::Converted);
        rig.state.converter_offset_hz = if converted { CONVERTER as f64 } else { 0.0 };
        let ratio = if converted { 2 } else { 1 };
        rig.command(UiToDsp::SetDecimation(ratio));
        assert_eq!(rig.state.frontend.decim_ratio(), ratio);
        let (settings, locked) = grid.settings(direction);
        let plan = plan(&mut rig, settings, &locked);
        let actual = plan
            .windows()
            .iter()
            .flat_map(|w| w.channels_hz().iter().copied());
        let expected = settings
            .grid()
            .unwrap()
            .centers()
            .filter(|hz| !locked.contains(hz));
        assert!(
            actual.eq(expected),
            "{device:?} {rate} {grid:?} {direction:?}"
        );
        let events = start(&mut rig, 1, settings, locked);
        Self {
            rig,
            clock,
            signal,
            plan,
            events,
            visited: 0,
            last_hit: None,
            scheduled: None,
            latencies: Vec::new(),
            pending: None,
        }
    }

    fn check_restore(&mut self) {
        assert!(self.rig.tunes.try_recv().is_err(), "extra tune");
        stop(&mut self.rig, 1);
        assert_eq!(
            self.rig.tunes.try_iter().collect::<Vec<_>>(),
            [f64::from(CENTER)]
        );
        assert!(matches!(
            self.events.try_recv().unwrap().kind,
            Event::Stopped
        ));
    }

    fn now(&self) -> usize {
        self.clock.load(Ordering::Relaxed)
    }

    fn window(&self) -> &SearchWindow {
        &self.plan.windows()[(self.visited - 1) % self.plan.windows().len()]
    }

    fn enter(&mut self, event: &RangeEvent, probe: Probe) {
        let Event::Window {
            center_hz,
            tuner_hz,
            total,
            first_hz,
            last_hz,
            ..
        } = event.kind
        else {
            unreachable!("expected window")
        };
        assert_eq!(event.visit.session, 1);
        let n = self.plan.windows().len();
        assert_eq!(
            (event.visit.serial, event.visit.window, total),
            (self.visited as u64, self.visited % n, n)
        );
        self.visited += 1;
        let w = self.window();
        assert_eq!(center_hz, w.center_hz);
        assert_eq!(
            u64::from(tuner_hz),
            center_hz + self.rig.state.converter_offset_hz as u64
        );
        assert_eq!(
            self.rig.tunes.try_recv().unwrap().to_bits(),
            (center_hz as f64).to_bits()
        );
        assert_eq!(first_hz, w.channels_hz()[0]);
        assert_eq!(Some(&last_hz), w.channels_hz().last());
        self.schedule(probe, first_hz, center_hz);
    }

    fn schedule(&mut self, probe: Probe, first_hz: u64, center_hz: u64) {
        let rate = self.rig.state.sample_rate;
        if let Some(onset) = probe.onset()
            && self.visited <= self.plan.windows().len()
        {
            let length = if probe == Probe::Blip {
                BLIP_MS
            } else {
                SHORT_MS
            };
            let start = self.now() + samples(rate, onset);
            if matches!(probe, Probe::Call(_)) {
                assert!(
                    self.scheduled.replace(start).is_none(),
                    "missed previous call"
                );
            }
            self.signal
                .send(replay::Burst {
                    modulation: replay::Modulation::Steady(VOICE_HZ),
                    hz: first_hz,
                    tone_hz: None,
                    start,
                    end: start + samples(rate, length),
                })
                .unwrap();
        } else if probe == Probe::Quiet
            && self.visited == 1
            && self.plan.eligible_count() == FULL_COUNT
        {
            // A complete call on the far endpoint finishes while we're away.
            let away = self
                .plan
                .windows()
                .last()
                .unwrap()
                .channels_hz()
                .last()
                .unwrap();
            assert!(away.abs_diff(center_hz) as f64 >= 0.5 * rate);
            self.signal
                .send(replay::Burst {
                    modulation: replay::Modulation::Steady(VOICE_HZ),
                    hz: *away,
                    tone_hz: None,
                    start: 0,
                    end: samples(rate, SHORT_MS),
                })
                .unwrap();
        }
    }

    fn step(&mut self, probe: Probe) {
        let before = self.now();
        self.rig.state.audio_frames_written = 0;
        process_iq_block(&mut self.rig.state, &self.rig.tx, &self.rig.fft);
        assert!(self.now() > before && self.rig.state.scanner_active());
        let visit = self.visited;
        while let Ok(event) = self.events.try_recv() {
            match event.kind {
                Event::Window { .. } => self.enter(&event, probe),
                Event::HitStarted(hit) => {
                    assert!(matches!(probe, Probe::Call(_)));
                    assert_eq!(hit.target.frequency_hz, self.window().channels_hz()[0]);
                    assert_eq!(hit.target.visit, event.visit);
                    assert_eq!(hit.transcript.frequency_hz, hit.target.frequency_hz);
                    assert!(hit.start_sample < hit.target.first_end_sample);
                    assert_ne!(self.last_hit.replace(self.visited), Some(self.visited));
                    assert!(self.pending.replace(hit.target).is_none());
                }
                Event::Status(_) | Event::HitEnded { .. } => (),
                other => unreachable!("unexpected event {other:?}"),
            }
        }
        // Completing a quiet dwell publishes silence and clears the PCM
        // buffer when the next window takes over within the same read.
        if self.visited != visit {
            assert!(self.rig.state.transcript_owner.is_none());
            assert!(self.pending.is_none());
        } else if matches!(probe, Probe::Quiet | Probe::Blip) {
            assert_silence(&self.rig.state);
            assert!(self.rig.state.transcript_owner.is_none());
        } else if let Some(owner) = audible_owner(&self.rig.state) {
            assert_eq!(self.last_hit, Some(self.visited));
            assert_eq!(owner, self.window().channels_hz()[0]);
            let target = self.pending.take().expect("audible once before Skip");
            let onset = self.scheduled.take().expect("scheduled call");
            self.latencies
                .push(self.now().checked_sub(onset).expect("audio preceded onset"));
            self.rig
                .command(UiToDsp::RangeSearch(Command::Skip(target)));
        }
    }
}

fn walk(device: SourceType, rate: f64, grid: Grid, direction: Direction, probe: Probe) {
    let mut search = Search::new(device, rate, grid, direction);
    let n = search.plan.windows().len();
    search.latencies.reserve(n);
    let first = search.events.try_recv().unwrap();
    search.enter(&first, probe);
    let limit = samples(rate, DURATION_MS);
    let cpu_start = cpu_time();
    let start = Instant::now();
    while search.visited <= n && (n > 1 || search.now() < limit) {
        assert!(
            search.now() < n * limit,
            "stalled on window {}",
            search.visited
        );
        search.step(probe);
    }
    let wall = start.elapsed().as_secs_f64();
    let ms = 1000.0 * search.now() as f64 / rate;
    let cpu = cpu_time()
        .zip(cpu_start)
        .and_then(|(end, start)| end.checked_sub(start));
    let cpu = cpu_percent(cpu, ms);
    assert!(search.pending.is_none());
    let expected = if matches!(probe, Probe::Call(_)) {
        n
    } else {
        0
    };
    assert_eq!(
        search.latencies.len(),
        expected,
        "{device:?} {rate} {grid:?} {direction:?} {probe:?}"
    );
    search.check_restore();
    let speed = ms / (1000.0 * wall);
    eprintln!(
        "walk,{device:?},{rate},{grid:?},{direction:?},{},{n},{ms:.3},{cpu},{speed:.2},{}",
        probe.label(),
        search.latencies.len()
    );
    if let Probe::Call(onset) = probe {
        for (visit, pairs) in search.latencies.iter().enumerate() {
            let latency = *pairs as f64 * 1000.0 / rate;
            eprintln!(
                "arrival,{device:?},{rate},{grid:?},{direction:?},{onset},{visit},{latency:.3}"
            );
        }
    }
}

#[test]
fn locked_and_converted_grid_reaches_both_sides_of_each_seam() {
    for direction in [Direction::Up, Direction::Down] {
        walk(
            SourceType::RtlSdr,
            250_000.0,
            Grid::Converted,
            direction,
            Probe::Call(ONSET_MS),
        );
    }
}

#[test]
#[ignore = "release-mode receiver windows and verified edge calls"]
fn range_sweep_matrix() {
    for (device, rate) in profiles() {
        for grid in [
            Grid::Single,
            Grid::Dense,
            Grid::Sparse,
            Grid::Converted,
            Grid::Full,
        ] {
            for direction in [Direction::Up, Direction::Down] {
                for probe in [
                    Probe::Quiet,
                    Probe::Call(ONSET_MS),
                    Probe::Call(EARLY_MS),
                    Probe::Blip,
                ] {
                    walk(device, rate, grid, direction, probe);
                }
            }
        }
    }
}

#[test]
fn early_calls_reach_both_edges_of_packed_windows_but_blips_stay_silent() {
    for direction in [Direction::Up, Direction::Down] {
        for grid in [Grid::Dense, Grid::Full] {
            for probe in [
                Probe::Call(EARLY_MS - 1),
                Probe::Call(EARLY_MS),
                Probe::Call(EARLY_MS + 1),
                Probe::Blip,
            ] {
                walk(SourceType::RtlSdr, PARTIAL_FFT_RATE, grid, direction, probe);
            }
        }
    }
}
