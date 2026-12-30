//! Manual, Linux-only receive check. No device access during unattended tests.
use super::*;
use crate::messages::ClusterStatus;
use std::process::Command;

mod search;

const OBSERVE: Duration = Duration::from_millis(2500);
const WARMUP_MS: usize = 300;
const WARMUP_LIMIT: Duration = Duration::from_secs(5);
const DISTANT_HZ: i32 = 4_000_000;
const USB_ID: &str = "1d50:60a1";

fn usb_node(list: &str, id: &str) -> Option<String> {
    let mut lines = list.lines();
    let mut row = lines.next()?.split_whitespace();
    if lines.next().is_some() || row.next()? != "Bus" {
        return None;
    }
    let bus = row.next()?;
    if row.next()? != "Device" {
        return None;
    }
    let device = row.next()?.strip_suffix(':')?;
    if ![bus, device]
        .iter()
        .all(|s| s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit()))
        || row.next()? != "ID"
        || row.next()? != id
    {
        return None;
    }
    Some(format!("/dev/bus/usb/{bus}/{device}"))
}

fn no_users(command: &str, args: &[&str]) -> bool {
    Command::new(command)
        .args(args)
        .output()
        .is_ok_and(|result| {
            result.status.code() == Some(1) && result.stderr.is_empty() && result.stdout.is_empty()
        })
}

fn idle_receiver(id: &str) -> bool {
    let Ok(devices) = Command::new("lsusb").args(["-d", id]).output() else {
        return false;
    };
    let Some(node) = usb_node(&String::from_utf8_lossy(&devices.stdout), id) else {
        return false;
    };
    devices.status.success()
        && std::path::Path::new(&node).exists()
        && no_users("pgrep", &["-x", "sdr"])
        && no_users("fuser", &["-s", &node])
}

#[test]
fn requires_one_unambiguous_airspy_usb_node() {
    let one = "Bus 001 Device 008: ID 1d50:60a1 Airspy\n";
    assert_eq!(
        usb_node(one, USB_ID).as_deref(),
        Some("/dev/bus/usb/001/008")
    );
    assert!(usb_node("", USB_ID).is_none());
    assert!(usb_node(&one.repeat(2), USB_ID).is_none());
    assert!(usb_node(&one.replace("008", "../"), USB_ID).is_none());
    assert!(usb_node(one, "0bda:2838").is_none());
}

// Explicitly release even on an assertion failure. The regular exit also
// checks the loss report after the driver worker has joined.
struct Receiver(Rig);

impl Drop for Receiver {
    fn drop(&mut self) {
        if let Some(mut source) = self.0.state.source.take() {
            let _ = source.set_bias_tee(false);
            let _ = source.stop();
        }
    }
}

fn read(rig: &mut Rig) -> u64 {
    // Keep the periodic diagnostics from clearing this individual read.
    rig.state.diag.log_at = Instant::now();
    rig.state.diag.iq_samples_read = 0;
    process_iq_block(&mut rig.state, &rig.tx, &rig.fft);
    assert!(rig.state.running, "receiver stream stopped");
    rig.state.diag.iq_samples_read
}

fn warm_up(rig: &mut Rig) -> Result<(), SourceError> {
    let source = rig.state.source.as_mut().ok_or(SourceError::NotRunning)?;
    source.set_bias_tee(false)?;
    source.tune_now(f64::from(CENTER))?;
    rig.state.center_freq = f64::from(CENTER);
    rig.state.frontend.reset_stream();
    let mut warm = 0;
    let start = Instant::now();
    while warm < samples(rig.state.sample_rate, WARMUP_MS) as u64 {
        assert!(start.elapsed() < WARMUP_LIMIT, "receiver warm-up timed out");
        warm += read(rig);
    }
    rig.ui.try_iter().for_each(drop);
    Ok(())
}

fn confirmed_visit(event: &DspToUi, mode: Mode, wide: bool) -> bool {
    match event {
        DspToUi::ClusterScanner(ClusterStatus::Window {
            total, dwell_only, ..
        }) => {
            assert_eq!(mode, Mode::Cluster);
            assert!(*dwell_only);
            assert_eq!(*total, if wide { 2 } else { 1 });
            true
        }
        DspToUi::ScannerActiveChannelChanged { key: Some(_), .. } => {
            assert_eq!(mode, Mode::Sequential);
            true
        }
        DspToUi::ScannerRetuneFailed(_)
        | DspToUi::ScannerTuneLost(_)
        | DspToUi::ClusterScanner(ClusterStatus::Failed(_) | ClusterStatus::Sequential(_)) => {
            unreachable!("scanner rejected a visit or fell back")
        }
        _ => false,
    }
}

fn losses(rig: &Rig) -> IqLossSnapshot {
    rig.state
        .source
        .as_ref()
        .and_then(|s| s.iq_loss())
        .expect("Airspy loss counters")
}

fn observe(rig: &mut Rig, mode: Mode, wide: bool) -> Result<(), SourceError> {
    rig.state.radio.set_squelch_enabled(false);
    rig.state.radio.set_auto_squelch_enabled(false);
    let mut channels = channels_for(Scene::Call);
    if wide {
        channels.push(bookmark(DISTANT_HZ));
    }
    warm_up(rig)?;
    let initial = losses(rig).total();
    let rate = rig.state.sample_rate;
    let mut visits = 0;
    let mut count = 0;
    let cpu = cpu_time().expect("Linux scheduler counters");
    let wall = Instant::now();
    start_scan(rig, mode, channels);
    while wall.elapsed() < OBSERVE {
        count += read(rig);
        for event in rig.ui.try_iter() {
            visits += usize::from(confirmed_visit(&event, mode, wide));
        }
        assert!(rig.state.scanner_active(), "scan stopped early");
    }
    let dt = wall.elapsed().as_secs_f64();
    let elapsed = cpu_time()
        .and_then(|end| end.checked_sub(cpu))
        .expect("monotonic CPU time");
    let after = losses(rig).total();
    let delivered = 100.0 * count as f64 / rate / dt;
    let cpu_pct = elapsed.as_secs_f64() * 100.0 / dt;
    eprintln!(
        "rate={rate} mode={mode:?} wide={wide} wall_s={dt:.4} cpu_pct={cpu_pct:.2} pairs={count} input_pct={delivered:.2} visits={visits} before={initial:?} after={after:?}"
    );
    rig.command(UiToDsp::SetScannerEnabled(false));
    assert!(count > 0 && visits > 0, "no scan data");
    Ok(())
}

#[test]
#[ignore = "manual Airspy comparison, requires SDR_COMPARE_AIRSPY=1 and one idle receiver"]
fn airspy_dwell() -> Result<(), SourceError> {
    if std::env::var("SDR_COMPARE_AIRSPY").as_deref() != Ok("1") {
        eprintln!("Skipped live check. Set SDR_COMPARE_AIRSPY=1 to opt in.");
        return Ok(());
    }
    assert!(
        idle_receiver(USB_ID),
        "No verified idle Airspy. Skipping device access."
    );
    let mut receiver = Receiver(Rig::new(None));
    let rig = &mut receiver.0;
    rig.state.source = Some(Box::new(sdr_source_airspy::AirspySource::new()));
    let source = rig.state.source.as_mut().ok_or(SourceError::NotRunning)?;
    source.set_bias_tee(false)?;
    source.set_sample_rate(AIRSPY_RATE)?;
    source.tune(f64::from(CENTER))?;
    source.start()?;
    source.set_bias_tee(false)?;
    let rates = source.sample_rates().to_vec();
    assert_ne!(rates, [] as [f64; 0]);
    for rate in rates {
        let s = rig.state.source.as_mut().ok_or(SourceError::NotRunning)?;
        s.set_bias_tee(false)?;
        if rate.to_bits() != s.sample_rate().to_bits() {
            s.set_sample_rate(rate)?;
        }
        assert_eq!(s.sample_rate().to_bits(), rate.to_bits());
        configure(rig, rate, SourceType::Airspy);
        for (mode, wide) in [
            (Mode::Sequential, false),
            (Mode::Cluster, false),
            (Mode::Cluster, true),
            (Mode::Sequential, true),
        ] {
            observe(rig, mode, wide)?;
        }
    }
    let s = rig.state.source.as_mut().ok_or(SourceError::NotRunning)?;
    s.set_bias_tee(false)?;
    s.tune_now(f64::from(CENTER))?;
    s.stop()?;
    eprintln!("after stop {:?}", losses(rig).total());
    rig.state.source = None;
    Ok(())
}
