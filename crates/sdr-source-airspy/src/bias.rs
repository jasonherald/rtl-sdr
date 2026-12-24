//! Keep the bias GPIO cleanup obligation with the claimed handle, including
//! the interval between configuring the receiver and starting its RX workers.

use libairspy_rs::device::Device;
use sdr_types::SourceError;

pub(super) trait BiasDevice {
    fn bias(&self, enabled: bool) -> Result<(), String>;
    fn stop(&mut self) -> Result<(), String>;
}

impl BiasDevice for Device {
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
            needs_off: false,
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

    pub fn shutdown(mut self) -> Result<(), SourceError> {
        let power = self.power_off();
        // Always stop RX, even if the GPIO request stalled or USB disappeared.
        let rx = self
            .device
            .stop()
            .map_err(|e| SourceError::ReadFailed(format!("Airspy RX shutdown failed ({e})")));
        match (power, rx) {
            (Err(power), Err(rx)) => Err(SourceError::ReadFailed(format!("{power} {rx}"))),
            (power, rx) => power.and(rx),
        }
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
