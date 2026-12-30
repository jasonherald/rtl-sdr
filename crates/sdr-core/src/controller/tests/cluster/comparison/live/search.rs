//! Explicitly opt in for one idle local receiver. Never persist or play samples.
use super::*;
use crate::messages::RangeEventKind as Event;
use sdr_scanner::range::windows::RangePlan;
use std::collections::BTreeSet;

const SWEEPS: usize = 3;
const QUIET_GATE_DB: f32 = -1.0;
const STARTUP_ALLOWANCE_SECS: u64 = 30;
const VISIT_ALLOWANCE_SECS: u64 = 2;

fn idle(device: SourceType) -> bool {
    match device {
        SourceType::Airspy => idle_receiver(USB_ID),
        // Only accept a single enumerated tuner and a known, idle USB node.
        SourceType::RtlSdr => {
            librtlsdr_rs::get_device_count() == 1
                && ["0bda:2838", "0bda:2832"].into_iter().any(idle_receiver)
        }
        _ => false,
    }
}

fn snapshot(rig: &Rig) -> Option<sdr_pipeline::source_manager::IqLoss> {
    rig.state
        .source
        .as_ref()?
        .iq_loss()
        .map(IqLossSnapshot::total)
}

fn open(device: SourceType, rate: f64) -> Result<Receiver, SourceError> {
    let mut receiver = Receiver(Rig::new(None));
    let rig = &mut receiver.0;
    let mut source: Box<dyn Source> = match device {
        SourceType::Airspy => Box::new(sdr_source_airspy::AirspySource::new()),
        SourceType::RtlSdr => Box::new(sdr_source_rtlsdr::RtlSdrSource::new(0)),
        _ => unreachable!("only local devices"),
    };
    source.set_bias_tee(false)?;
    source.set_sample_rate(rate)?;
    source.tune(f64::from(CENTER))?;
    rig.state.source = Some(source);
    let input = rig.state.source.as_mut().expect("installed source");
    input.start()?;
    input.set_bias_tee(false)?;
    Ok(receiver)
}

// The initial request selects the nearest firmware rate. Measure that
// actual rate first and require an exact match on every subsequent open.
fn measurement_rates(actual: f64, supported: &[f64]) -> Vec<f64> {
    assert!(supported.contains(&actual));
    let mut rates = vec![actual];
    for &rate in supported {
        assert!(rate.is_finite() && rate > 0.0);
        if !rates.contains(&rate) {
            rates.push(rate);
        }
    }
    rates
}

#[test]
fn airspy_rate_discovery_accepts_a_different_initial_rate() {
    // The receiver selects the rate of its table that is nearest to the
    // request. For `AIRSPY_RATE` and this table that is 3 MS/s.
    const SELECTED: f64 = 3_000_000.0;
    let table = [6_000_000.0, SELECTED, 6_000_000.0];
    assert_eq!(measurement_rates(SELECTED, &table), [SELECTED, 6_000_000.0]);
    let standard = sdr_source_airspy::DEFAULT_SAMPLE_RATES;
    assert_eq!(measurement_rates(AIRSPY_RATE, standard), standard);
}

fn prepare(rig: &mut Rig, device: SourceType, rate: f64) -> Result<(), SourceError> {
    let actual = rig.state.source.as_ref().unwrap().sample_rate();
    assert_eq!(actual.to_bits(), rate.to_bits());
    configure(rig, actual, device);
    rig.command(UiToDsp::SetDecimation(1));
    assert_eq!(rig.state.frontend.decim_ratio(), 1);
    // Exercise the live detector and gates without parking on a local call.
    rig.state.radio.set_squelch(QUIET_GATE_DB);
    warm_up(rig)
}

struct Timing {
    visits: usize,
    settled: usize,
    last_read: Instant,
    gap_start: Instant,
    previous: Instant,
    pairs: u64,
}

impl Timing {
    fn new(start: Instant) -> Self {
        Self {
            visits: 0,
            settled: 0,
            previous: start,
            last_read: start,
            gap_start: start,
            pairs: 0,
        }
    }

    fn observe(&mut self, event: Event, plan: &RangePlan, now: Instant) {
        let n = plan.windows().len();
        match event {
            Event::Window {
                center_hz,
                tuner_hz,
                total,
                ..
            } => {
                let expected = &plan.windows()[self.visits % n];
                assert_eq!(
                    (center_hz, tuner_hz, total),
                    (expected.center_hz, expected.tuner_hz, n)
                );
                assert_eq!(self.visits, self.settled);
                if self.visits > 0 && self.visits.is_multiple_of(n) {
                    eprintln!(
                        "sweep_ms,{:.3}",
                        (now - self.previous).as_secs_f64() * 1000.0
                    );
                }
                if self.visits.is_multiple_of(n) {
                    self.previous = now;
                }
                // Retuning happens inside the read which completes a dwell.
                // Include that read through the first settled status.
                self.gap_start = self.last_read;
                self.visits += 1;
            }
            Event::Status(status) if self.settled < self.visits => {
                assert_eq!(status.visit.window, self.settled % n);
                let gap = (now - self.gap_start).as_secs_f64() * 1000.0;
                eprintln!("gap_ms,{},{gap:.3}", self.settled);
                self.settled += 1;
            }
            Event::Status(_) => (),
            Event::Failed(error) | Event::Rejected(error) => unreachable!("{error}"),
            _ => unreachable!("interrupted quiet sweep"),
        }
    }
}

fn observe_search(rig: &mut Rig) {
    let settings = range::example();
    let plan = range::plan(rig, settings, &BTreeSet::new());
    let windows = plan.windows().len();
    assert!(windows > 1);
    let rate = rig.state.sample_rate;
    let before = snapshot(rig);
    eprintln!(
        "hardware,{:?},{rate},{windows},{before:?}",
        rig.state.source_type
    );
    let cpu = cpu_time().expect("Linux scheduler counters");
    let start = Instant::now();
    let mut timing = Timing::new(start);
    let events = range::start(rig, 1, settings, BTreeSet::new());
    // At 250 kS/s, just draining one RTL bulk read takes over 500 ms.
    let limit = Duration::from_secs(
        STARTUP_ALLOWANCE_SECS + VISIT_ALLOWANCE_SECS * (SWEEPS * windows) as u64,
    );
    while timing.visits <= SWEEPS * windows {
        let now = Instant::now();
        assert!(now - start < limit, "sweep timed out");
        for event in events.try_iter() {
            timing.observe(event.kind, &plan, now);
        }
        if timing.visits > SWEEPS * windows {
            break;
        }
        assert!(rig.state.scanner_active());
        rig.ui.try_iter().for_each(drop);
        timing.last_read = Instant::now();
        timing.pairs += read(rig);
    }
    let wall = start.elapsed().as_secs_f64();
    let cpu = cpu_time()
        .unwrap()
        .checked_sub(cpu)
        .expect("CPU clock")
        .as_secs_f64()
        * 100.0
        / wall;
    let input = 100.0 * timing.pairs as f64 / rate / wall;
    assert!(timing.pairs > 0);
    restore(rig, &events, wall, cpu, input);
}

fn restore(rig: &mut Rig, events: &crate::messages::RangeEvents, wall: f64, cpu: f64, input: f64) {
    let stop = Instant::now();
    range::stop(rig, 1);
    let restore = stop.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(rig.state.center_freq.to_bits(), f64::from(CENTER).to_bits());
    assert!(matches!(events.try_recv().unwrap().kind, Event::Stopped));
    eprintln!(
        "observed,{wall:.4},{cpu:.2},{input:.2},{restore:.3},{:?}",
        snapshot(rig)
    );
}

#[test]
#[ignore = "manual receive-only Range Search, requires SDR_RANGE_RECEIVER and an idle USB node"]
fn hardware_sweeps() -> Result<(), SourceError> {
    let (device, first) = match std::env::var("SDR_RANGE_RECEIVER").as_deref() {
        Ok("airspy") => (SourceType::Airspy, AIRSPY_RATE),
        Ok("rtl") => (SourceType::RtlSdr, RTL_RATE),
        _ => {
            eprintln!("Skipped live check. Select airspy or rtl with SDR_RANGE_RECEIVER.");
            return Ok(());
        }
    };
    let mut rates = vec![first];
    let mut index = 0;
    while let Some(&rate) = rates.get(index) {
        assert!(
            idle(device),
            "No verified idle receiver. Skipping device access."
        );
        let mut receiver = open(device, rate)?;
        let rig = &mut receiver.0;
        if index == 0 {
            let source = rig.state.source.as_ref().unwrap();
            rates = measurement_rates(source.sample_rate(), source.sample_rates());
        }
        prepare(rig, device, rates[index])?;
        observe_search(rig);
        let source = rig.state.source.as_mut().unwrap();
        source.set_bias_tee(false)?;
        source.stop()?;
        eprintln!("after_stop,{:?}", snapshot(rig));
        rig.state.source = None;
        index += 1;
    }
    Ok(())
}
