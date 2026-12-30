//! Keep the bias GPIO cleanup obligation with the claimed handle, including
//! the interval between configuring the receiver and starting its RX workers.

use super::Halt;
use super::diagnostics::{self, End};
use super::failure::{Failure, Unreleased, unplugged};
use libairspy_rs::{Error, device::Device};
use sdr_types::SourceError;
use std::num::NonZeroU64;
use std::sync::OnceLock;

/// The driver's errors cross this seam as they are. Whoever reports one
/// decides what it means and how it reads.
pub(super) trait BiasDevice {
    fn bias(&self, enabled: bool) -> Result<(), Error>;
    fn stop(&mut self) -> Result<(), Error>;
    fn streaming(&self) -> bool;
    fn end(&self) -> End {
        End::default()
    }
}

impl BiasDevice for Device {
    fn end(&self) -> End {
        self.rx_termination().map_or_else(End::default, Into::into)
    }
    fn streaming(&self) -> bool {
        self.is_streaming()
    }

    fn bias(&self, enabled: bool) -> Result<(), Error> {
        self.set_rf_bias(enabled)
    }

    fn stop(&mut self) -> Result<(), Error> {
        self.stop_rx()
    }
}

pub(super) struct Session<D: BiasDevice> {
    pub device: D,
    /// The selected unit, or `None` for the first available one.
    pub serial: Option<NonZeroU64>,
    needs_off: bool,
}

impl<D: BiasDevice> Session<D> {
    pub fn new(device: D, serial: Option<NonZeroU64>) -> Self {
        Self {
            device,
            serial,
            // The board may have been left powered by a previous process.
            needs_off: true,
        }
    }

    /// Wrap the claimed handle immediately. The opener is asked once, for
    /// exactly this selection: a failed named open must never be retried
    /// as first available.
    pub fn open(
        serial: Option<NonZeroU64>,
        open: impl FnOnce(Option<NonZeroU64>) -> Result<D, SourceError>,
    ) -> Result<Self, SourceError> {
        Ok(Self::new(open(serial)?, serial))
    }

    /// Program tune and gain in standby. Confirm OFF before starting
    /// the workers and never send ON if the stream failed to start.
    pub fn start<R>(
        mut self,
        enabled: bool,
        configure: impl FnOnce(&mut D) -> Result<u32, SourceError>,
        start_rx: impl FnOnce(&mut D, u32) -> Result<R, SourceError>,
    ) -> Result<(Self, R), SourceError> {
        let result = (|| {
            let rate = configure(&mut self.device)?;
            self.set_bias(false)?;
            let stream = start_rx(&mut self.device, rate)?;
            if !self.device.streaming() {
                return Err(self.ended("Airspy RX stopped during startup"));
            }
            if enabled {
                self.set_bias(true)?;
                if !self.device.streaming() {
                    return Err(self.ended("Airspy RX stopped during bias setup"));
                }
            }
            Ok(stream)
        })();
        match result {
            Ok(stream) => Ok((self, stream)),
            Err(error) => match self.shutdown() {
                Ok(()) => Err(error),
                // One failure, not a failed start and a failed cleanup.
                Err(gone @ SourceError::Disconnected { .. }) => Err(gone),
                Err(cleanup) => Err(SourceError::StartCleanupFailed {
                    start: error.to_string(),
                    cleanup: cleanup.to_string(),
                }),
            },
        }
    }

    /// The error of a start whose reception ended before it was complete.
    fn ended(&self, unreported: &str) -> SourceError {
        let end = self.device.end();
        let why = end.cause().unwrap_or_else(|| unreported.to_owned());
        end.error(why, SourceError::OpenFailed)
    }

    pub fn set_bias(&mut self, enabled: bool) -> Result<(), SourceError> {
        // A failed transfer may still have changed the GPIO.
        self.needs_off = true;
        if !enabled {
            return self
                .power_off()
                .map_err(|error| Failure::PowerOff(error).into());
        }
        if let Err(error) = self.device.bias(true) {
            let off = self.power_off();
            return Err(Failure::PowerOn { error, off }.into());
        }
        Ok(())
    }

    /// Switch antenna power off, and once more if that fails. The error is
    /// that of the second request: power is then unconfirmed.
    fn power_off(&mut self) -> Result<(), Error> {
        if !self.needs_off {
            return Ok(());
        }
        if let Err(first) = self.device.bias(false) {
            tracing::warn!(%first, "retrying Airspy bias-T off");
            self.device.bias(false)?;
        }
        self.needs_off = false;
        Ok(())
    }

    pub fn shutdown(self) -> Result<(), SourceError> {
        self.finish(false, None, None)
    }

    /// Release the receiver. `halt` is where the callback of the run
    /// records why it stopped it.
    pub fn finish(
        mut self,
        report_cause: bool,
        halt: Option<&OnceLock<Halt>>,
        losses: Option<&super::Counters>,
    ) -> Result<(), SourceError> {
        let power = self.power_off();
        // Always join, even when the GPIO request stalled or USB disappeared.
        let (cause, rx) = diagnostics::join(&mut self.device, losses, halt);
        let cause = cause.filter(|_| report_cause);
        let gone = self.device.end().unplugged()
            || power.as_ref().is_err_and(unplugged)
            || rx.as_ref().is_err_and(|failed| failed.unplugged);
        let unreleased = Unreleased::of(power, rx.map_err(|failed| failed.report));
        let failure = match (unreleased, cause) {
            (None, None) => return Ok(()),
            (unreleased, cause) if gone => Failure::Unplugged { cause, unreleased },
            (None, Some(why)) => Failure::Ended(why),
            (Some(unreleased), cause) => Failure::Release { cause, unreleased },
        };
        Err(failure.into())
    }
}

impl<D: BiasDevice> Drop for Session<D> {
    fn drop(&mut self) {
        // Device::drop subsequently stops RX and releases the interface.
        if let Err(error) = self.power_off() {
            tracing::error!(%error, "releasing Airspy with unknown antenna power");
        }
    }
}
