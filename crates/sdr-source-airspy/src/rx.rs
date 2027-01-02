//! One RX run owns one queue. Stop and join the old workers before
//! changing a tune or rate, keeping the verified USB handle claimed.

use super::{
    BLOCK_CHANNEL_BOUND, Counters, Halt, PendingBlock, bias::BiasDevice, bridge_transfer,
    convert_samples, diagnostics::End, failure::Failure,
};
use libairspy_rs::{Device, Error, conversion::Samples, stream::MAX_RX_BACKLOG_BLOCKS};
use sdr_types::{Complex, SourceError};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;

/// The firmware's 32 KiB ADC buffer fits in one unpacked transfer.
const BOARD_BLOCKS: usize = 1;
/// Match `airspy_rx`'s 10 ms minimum in delivered IQ pairs. Use the applied
/// firmware rate, never elapsed host time or the user's requested rate.
const INTERVALS_PER_SECOND: u32 = 100;

/// What a change sends to the receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Setting {
    /// The tuner frequency in hertz.
    Frequency(u32),
    /// An entry of the receiver's own rate table.
    RateIndex(u32),
}

/// One change to a receiver whose RX is stopped for it: what is sent, and
/// the value that the user reads for it.
#[derive(Debug, Clone, Copy)]
pub(super) enum Request {
    /// A tune, or a change of the converter offset.
    Frequency {
        /// What the tuner is set to.
        tuner_hz: u32,
        /// The same frequency on display. Under a converter offset it is
        /// not the tuner's.
        display_hz: f64,
    },
    /// A change of the sample rate.
    Rate {
        /// The entry of the receiver's own rate table.
        index: u32,
        /// The rate of that entry, in samples per second.
        hz: f64,
    },
}

impl Request {
    /// What the receiver is sent. Two requests that send the same are one
    /// request, whatever the user reads: display frequencies that round to
    /// the same hertz are one tuner frequency.
    pub fn setting(self) -> Setting {
        match self {
            Self::Frequency { tuner_hz, .. } => Setting::Frequency(tuner_hz),
            Self::Rate { index, .. } => Setting::RateIndex(index),
        }
    }
}

pub(super) trait Receiver: BiasDevice {
    fn run(
        &mut self,
        callback: impl FnMut(&Samples<'_>, u64) -> bool + Send + 'static,
    ) -> Result<(), Error>;
    /// Tune the receiver. Its sample rate stays as it is.
    fn set_frequency(&mut self, hz: u32) -> Result<(), Error>;
    /// Select an entry of the receiver's rate table. Returns the sample
    /// rate that the entry puts in force.
    fn select_rate(&mut self, index: u32) -> Result<u32, Error>;
}

impl Receiver for Device {
    fn run(
        &mut self,
        mut callback: impl FnMut(&Samples<'_>, u64) -> bool + Send + 'static,
    ) -> Result<(), Error> {
        self.start_rx(move |transfer| callback(&transfer.samples, transfer.dropped_samples))
    }

    fn set_frequency(&mut self, hz: u32) -> Result<(), Error> {
        self.set_freq(hz)
    }

    fn select_rate(&mut self, index: u32) -> Result<u32, Error> {
        self.select_samplerate(index)
    }
}

struct Settling {
    blocks: usize,
    pairs: usize,
}

impl Settling {
    fn accept(&mut self, samples: &Samples<'_>) -> bool {
        let Samples::Float32(block) = samples else {
            // The bridge halts the run on any other sample type.
            return true;
        };
        if self.blocks > 0 {
            self.blocks -= 1;
            return false;
        }
        if self.pairs > 0 {
            self.pairs = self.pairs.saturating_sub(block.len() / 2);
            return false;
        }
        true
    }
}

pub(super) struct Stream {
    rate: u32,
    blocks: mpsc::Receiver<PendingBlock>,
    /// Loss counted before the samples of the last nonempty read. A new run
    /// and a bias edit drop unread blocks, and move this to the loss counted
    /// so far.
    read_loss: super::IqLoss,
    current: Option<PendingBlock>,
    gate: Arc<Mutex<Option<Settling>>>,
    /// Why the callback of this run stopped it, once it has.
    halt: Arc<OnceLock<Halt>>,
    losses: Arc<Counters>,
    reported: bool,
}

impl Stream {
    /// Callbacks may run before `start_rx` returns. Remain closed until all
    /// setup, including any requested antenna power, has succeeded.
    pub fn start(device: &mut impl Receiver, rate: u32) -> Result<Self, SourceError> {
        Self::start_run(device, rate, Arc::default())
    }

    fn start_run(
        device: &mut impl Receiver,
        rate: u32,
        losses: Arc<Counters>,
    ) -> Result<Self, SourceError> {
        let (tx, blocks) = mpsc::sync_channel(BLOCK_CHANNEL_BOUND);
        let gate = Arc::new(Mutex::new(None::<Settling>));
        let halt = Arc::new(OnceLock::new());
        let callback_gate = Arc::clone(&gate);
        let callback_halt = Arc::clone(&halt);
        let dropped = Arc::clone(&losses);
        let started = device.run(move |samples, lost| {
            dropped.reported(lost);
            // Never wait for the DSP thread. Holding the guard through the
            // nonblocking send prevents a late enqueue across a bias edit.
            let Ok(mut guard) = callback_gate.try_lock() else {
                return true;
            };
            if !guard.as_mut().is_some_and(|s| s.accept(samples)) {
                return true;
            }
            match bridge_transfer(&tx, samples, lost, &dropped) {
                Ok(()) => true,
                Err(why) => {
                    // The driver does not call again after a `false`, so
                    // this is the only record of the run.
                    let _ = callback_halt.set(why);
                    false
                }
            }
        });
        started.map_err(Failure::Start)?;
        // The first block of this run is stamped with the session's total,
        // not with zero. Start there, so that only loss after this point
        // moves the marker. The gate is still closed: no block is stamped
        // before the caller opens it.
        let read_loss = losses.snapshot().live;
        Ok(Self {
            rate,
            blocks,
            current: None,
            read_loss,
            gate,
            halt,
            losses,
            reported: false,
        })
    }

    /// No lock is held while issuing USB commands or joining workers.
    pub fn pause(&mut self) {
        *self
            .gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.current = None;
        self.blocks.try_iter().for_each(drop);
        // What the dropped blocks lost stays counted. Move the marker past
        // it, as a new run does. The closed gate keeps the total still.
        self.read_loss = self.losses.snapshot().live;
    }

    /// Loss counted before the samples of the last nonempty read.
    pub fn read_loss(&self) -> super::IqLoss {
        self.read_loss
    }

    /// The loss counters of this run's session. The source keeps them
    /// when the stream has ended.
    pub fn losses(&self) -> &Arc<Counters> {
        &self.losses
    }

    /// Whether a read has already told the reader why RX ended.
    pub fn reported(&self) -> bool {
        self.reported
    }

    /// Why the callback of this run stopped it, if it has.
    pub fn halt(&self) -> Option<Halt> {
        self.halt.get().copied()
    }

    /// Where the callback of this run records why it stopped it. The
    /// callback can still run until the run is joined, so a join reads the
    /// record itself, afterwards.
    pub fn halt_record(&self) -> &OnceLock<Halt> {
        &self.halt
    }

    /// The driver's report of how this run ended, with what only the run
    /// knows. The callback records its halt before the driver records the
    /// stop, so the driver's report is read first.
    fn end(&self, device: &impl BiasDevice) -> End {
        let end = device.end();
        End {
            halt: self.halt(),
            ..end
        }
    }

    pub fn resume(&self, bias_changed: bool) {
        // Only changes made with RX already running can have old requests
        // outstanding in the host. A fresh run has a new USB transfer pool.
        let blocks = BOARD_BLOCKS
            + if bias_changed {
                MAX_RX_BACKLOG_BLOCKS
            } else {
                0
            };
        let pairs = self.rate.div_ceil(INTERVALS_PER_SECOND) as usize;
        *self
            .gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Settling { blocks, pairs });
    }

    pub fn read_run(
        &mut self,
        device: &impl BiasDevice,
        output: &mut [Complex],
        max_wait: Duration,
    ) -> Result<usize, SourceError> {
        if output.is_empty() {
            return Ok(0);
        }
        if let Some(count) = self.read(output, max_wait)
            && (count != 0 || device.streaming())
        {
            return Ok(count);
        }
        let end = self.end(device);
        let why = end
            .cause()
            .unwrap_or_else(|| "Airspy RX stopped without a termination report".to_owned());
        self.reported = true;
        Err(end.error(why, SourceError::ReadFailed))
    }

    /// Some(0) means temporarily empty. None means inspect the driver report.
    fn read(&mut self, output: &mut [Complex], max_wait: Duration) -> Option<usize> {
        if self.halt().is_some() {
            return None;
        }
        if self.current.is_none() {
            match self.blocks.recv_timeout(max_wait) {
                Ok(block) => {
                    self.read_loss = block.lost;
                    self.current = Some(block);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => return Some(0),
                Err(mpsc::RecvTimeoutError::Disconnected) => return None,
            }
        }
        let Some(block) = self.current.as_mut() else {
            return Some(0);
        };
        let count = convert_samples(&block.samples[block.consumed..], output);
        block.consumed += count * 2;
        if block.samples.len() - block.consumed < 2 {
            self.current = None;
        }
        Some(count)
    }

    fn restart(
        device: &mut impl Receiver,
        request: Request,
        rate: u32,
        losses: &Arc<Counters>,
    ) -> Result<Self, SourceError> {
        let applied = match request.setting() {
            // Only a rate change gives the stream another rate.
            Setting::Frequency(hz) => device.set_frequency(hz).map(|()| rate),
            Setting::RateIndex(index) => device.select_rate(index),
        }
        .map_err(|error| Failure::Refused { request, error })?;
        let stream = Self::start_run(device, applied, Arc::clone(losses))?;
        if !device.streaming() {
            let end = device.end();
            let why = end
                .cause()
                .unwrap_or_else(|| "Airspy RX ended during restart".into());
            return Err(end.error(why, SourceError::ReadFailed));
        }
        stream.resume(false);
        Ok(stream)
    }

    /// A failed USB write may still have changed the device. Reapply the
    /// previous setting in standby and use a fresh queue even on rollback.
    pub fn change(
        slot: &mut Option<Self>,
        device: &mut impl Receiver,
        previous: Request,
        requested: Request,
    ) -> Result<u32, SourceError> {
        let stream = slot.as_ref().ok_or(SourceError::NotRunning)?;
        let rate = stream.rate;
        if previous.setting() == requested.setting() {
            // A queued command can beat read() to observing worker exit.
            if !device.streaming() || stream.halt().is_some() {
                let end = stream.end(device);
                *slot = None;
                return Err(end.cause().map_or(SourceError::NotRunning, |why| {
                    end.error(why, |why| {
                        not_restored(why, requested, "RX is no longer running".into())
                    })
                }));
            }
            return Ok(rate);
        }
        Self::change_fresh(slot, device, previous, requested)
    }

    /// Force a new callback generation even when the tune is unchanged.
    pub fn change_fresh(
        slot: &mut Option<Self>,
        device: &mut impl Receiver,
        previous: Request,
        requested: Request,
    ) -> Result<u32, SourceError> {
        let stream = slot.as_ref().ok_or(SourceError::NotRunning)?;
        let rate = stream.rate;
        let losses = Arc::clone(&stream.losses);
        let stopped = super::diagnostics::pause(device, &losses, Some(stream.halt_record()));
        // Retire the partial block and every queued or racing callback.
        *slot = None;
        stopped.map_err(|failed| {
            if failed.unplugged {
                return failed.into();
            }
            not_restored("Could not pause Airspy RX".into(), requested, failed.report)
        })?;
        match Self::restart(device, requested, rate, &losses) {
            Ok(stream) => {
                let applied = stream.rate;
                *slot = Some(stream);
                Ok(applied)
            }
            Err(error) => {
                let why = error.cause();
                // start_rx may have failed after the control succeeded.
                let restored = super::diagnostics::join(device, Some(&losses), None)
                    .1
                    .map_err(SourceError::from)
                    .and_then(|()| Self::restart(device, previous, rate, &losses))
                    .map_err(|restore| match restore {
                        gone @ SourceError::Disconnected { .. } => gone,
                        restore => not_restored(why.clone(), requested, restore.cause()),
                    })?;
                *slot = Some(restored);
                log_restored(previous, requested);
                // The receiver took the previous setting and plays, so it
                // is open and connected, whatever the failed request said.
                Err(refused(why, requested))
            }
        }
    }
}

/// The stream was stopped for a change that failed, and plays again as
/// before. The error says nothing of that second start.
fn log_restored(previous: Request, requested: Request) {
    let value = |request| match request {
        Request::Frequency { tuner_hz, .. } => ("tuner_hz", f64::from(tuner_hz)),
        Request::Rate { hz, .. } => ("sample_rate_hz", hz),
    };
    let (setting, requested) = value(requested);
    let (_, in_force) = value(previous);
    tracing::debug!(
        target: sdr_types::diag::SOURCE,
        setting,
        requested,
        in_force,
        "previous setting restored"
    );
}

/// A failed change, named after the setting that was asked for, whichever
/// step of it failed.
fn refused(cause: String, requested: Request) -> SourceError {
    match requested {
        Request::Frequency { .. } => SourceError::TuneFailed(cause),
        Request::Rate { .. } => SourceError::SampleRate { cause },
    }
}

/// A failed change that has left no stream at the previous setting.
fn not_restored(cause: String, requested: Request, restore: String) -> SourceError {
    let tune = refused(cause, requested).to_string();
    SourceError::TuneRestoreFailed { tune, restore }
}

#[cfg(test)]
mod tests;
