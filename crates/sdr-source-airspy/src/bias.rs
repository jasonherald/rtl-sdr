//! Keep the bias GPIO cleanup obligation with the claimed handle, including
//! the interval between configuring the receiver and starting its RX workers.

use super::diagnostics::{self, End};
use libairspy_rs::device::Device;
use sdr_types::SourceError;

pub(super) trait BiasDevice {
    fn bias(&self, enabled: bool) -> Result<(), String>;
    fn stop(&mut self) -> Result<(), String>;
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

    fn bias(&self, enabled: bool) -> Result<(), String> {
        self.set_rf_bias(enabled).map_err(|e| e.to_string())
    }

    fn stop(&mut self) -> Result<(), String> {
        self.stop_rx().map_err(|e| e.to_string())
    }
}

pub(super) struct Session<D: BiasDevice> {
    pub device: D,
    pub serial: Option<u64>,
    needs_off: bool,
}

impl<D: BiasDevice> Session<D> {
    pub fn new(device: D, serial: Option<u64>) -> Self {
        Self {
            device,
            serial,
            // The board may have been left powered by a previous process.
            needs_off: true,
        }
    }

    /// Wrap the claimed handle immediately. A failed named open must never
    /// be retried through the wildcard path.
    pub fn open(
        serial: Option<u64>,
        first: impl FnOnce() -> Result<D, SourceError>,
        verified: impl FnOnce(u64) -> Result<D, SourceError>,
    ) -> Result<Self, SourceError> {
        let device = match serial {
            Some(0) => return Err(SourceError::OpenFailed("Invalid zero Airspy serial".into())),
            Some(sn) => verified(sn)?,
            None => first()?,
        };
        Ok(Self::new(device, serial))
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
                return Err(SourceError::OpenFailed(
                    self.device
                        .end()
                        .cause()
                        .unwrap_or_else(|| "Airspy RX stopped during startup".into()),
                ));
            }
            if enabled {
                self.set_bias(true)?;
                if !self.device.streaming() {
                    return Err(SourceError::OpenFailed(
                        self.device
                            .end()
                            .cause()
                            .unwrap_or_else(|| "Airspy RX stopped during bias setup".into()),
                    ));
                }
            }
            Ok(stream)
        })();
        match result {
            Ok(stream) => Ok((self, stream)),
            Err(error) => match self.shutdown() {
                Ok(()) => Err(error),
                Err(cleanup) => Err(SourceError::StartCleanupFailed {
                    start: error.to_string(),
                    cleanup: cleanup.to_string(),
                }),
            },
        }
    }

    pub fn set_bias(&mut self, enabled: bool) -> Result<(), SourceError> {
        // A failed transfer may still have changed the GPIO.
        self.needs_off = true;
        if !enabled {
            return self.power_off();
        }
        if let Err(error) = self.device.bias(true) {
            let recovery = match self.power_off() {
                Ok(()) => "bias-T switched off".to_owned(),
                Err(e) => e.to_string(),
            };
            return Err(SourceError::TuneFailed(format!(
                "Airspy bias-T enable failed ({error}), {recovery}"
            )));
        }
        Ok(())
    }

    fn power_off(&mut self) -> Result<(), SourceError> {
        if !self.needs_off {
            return Ok(());
        }
        if let Err(first) = self.device.bias(false) {
            tracing::warn!(%first, "retrying Airspy bias-T off");
            self.device.bias(false).map_err(|error| {
                SourceError::TuneFailed(format!(
                    "Airspy bias-T OFF unconfirmed after retry ({error}). Antenna power may still be on."
                ))
            })?;
        }
        self.needs_off = false;
        Ok(())
    }

    pub fn shutdown(self) -> Result<(), SourceError> {
        self.finish(false, None)
    }

    pub fn finish(
        mut self,
        report_cause: bool,
        losses: Option<&super::Counters>,
    ) -> Result<(), SourceError> {
        let power = self.power_off();
        // Always join, even when the GPIO request stalled or USB disappeared.
        let (cause, rx) = diagnostics::join(&mut self.device, losses);
        let cause = cause.filter(|_| report_cause);
        let mut issues = Vec::new();
        if let Err(error) = power {
            issues.push(error.to_string());
        }
        if let Err(error) = rx {
            issues.push(format!("Airspy RX shutdown failed ({error})"));
        }
        if issues.is_empty() {
            return cause.map_or(Ok(()), |why| Err(SourceError::RxTerminated(why)));
        }
        if let Some(why) = cause {
            issues.insert(0, why);
        }
        Err(SourceError::ReadFailed(issues.join(". ")))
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
