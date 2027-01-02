//! A bookmark scan takes the receiver's full rate, and gives the manual
//! channel its decimation back.
//!
//! The ratio is always 1, for any list and any rate. That gives the widest
//! windows, so a list needs few of them. It is also cheaper than a small
//! ratio: the first filter of a decimation runs at the full rate, over the
//! whole capture, and costs more than it saves the detector. Only a ratio as
//! high as the one for NFM is cheaper, and its windows hold one channel or
//! two. Numbers: `crates/sdr-scanner/tests/cluster_cost.rs`.
//!
//! The manual channel's filter stays as it is during the scan, built for the
//! decimation that comes back. Nothing feeds it until then.

use crate::controller::source::PriorDecimation;
use crate::controller::{DspState, DspToUi, mpsc, rebuild_vfo_echoing};

const RATIO: u32 = 1;

/// The decimation that the scan gives back when it ends. Range Search works
/// with the one it finds, and has none.
pub(super) type Parked = Option<PriorDecimation>;

/// Call once the first window is tuned, as a scan that cannot start must
/// leave the front end alone.
pub(super) fn take(state: &mut DspState, tx: &mpsc::Sender<DspToUi>) -> Result<Parked, String> {
    let prior = PriorDecimation {
        ratio: state.frontend.decim_ratio(),
        of_rate_hz: state.sample_rate,
    };
    apply(state, tx, RATIO)?;
    Ok(Some(prior))
}

/// Call before the receiver is tuned back, which can end the source, and
/// before the command that ends the scan is carried out.
pub(super) fn give_back(state: &mut DspState, tx: &mpsc::Sender<DspToUi>, parked: Parked) {
    let Some(prior) = parked else {
        return;
    };
    let ratio = back_at(state, prior);
    let changed = apply(state, tx, ratio);
    let mut rebuilt = Ok(());
    let filter_rate = prior.of_rate_hz / f64::from(prior.ratio);
    if state.frontend.effective_sample_rate().to_bits() != filter_rate.to_bits() {
        rebuilt = rebuild_vfo_echoing(state, tx);
    }
    for error in [changed, rebuilt].into_iter().filter_map(Result::err) {
        tracing::warn!(ratio, error, "decimation after a cluster scan failed");
        let _ = tx.send(DspToUi::Error(format!("Decimation failed: {error}")));
    }
}

/// The decimation of the manual channel, also while a scan has parked it.
pub(super) fn of_manual_channel(state: &DspState) -> u32 {
    let parked = state.scan.cluster.as_ref().and_then(|scan| scan.parked);
    parked.map_or(state.frontend.decim_ratio(), |prior| back_at(state, prior))
}

fn back_at(state: &DspState, prior: PriorDecimation) -> u32 {
    let if_rate_hz = state.radio.demod_config().if_sample_rate;
    prior.restored_at(state.sample_rate, if_rate_hz)
}

/// The UI hears of the new rate, as after a scanner hop to another mode. The
/// span of the spectrum is that of the raw rate, and does not change.
fn apply(state: &mut DspState, tx: &mpsc::Sender<DspToUi>, ratio: u32) -> Result<(), String> {
    if ratio == state.frontend.decim_ratio() {
        return Ok(());
    }
    let applied = state.frontend.set_decimation(ratio);
    applied.map_err(|error| error.to_string())?;
    let rate = state.frontend.effective_sample_rate();
    let _ = tx.send(DspToUi::SampleRateChanged(rate));
    Ok(())
}
