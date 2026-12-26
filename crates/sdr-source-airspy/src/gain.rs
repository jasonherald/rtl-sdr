//! A preset is several USB writes. Any prefix can have reached the board
//! when the driver returns an error, including a failed mode change.

use super::bias::{BiasDevice, Session};
use super::{Device, FIRST_TIME_LINEARITY_STEP, SourceError};

pub(super) trait GainDevice {
    fn linearity(&self, step: u8) -> Result<(), String>;
    fn enable_lna_agc(&self) -> Result<(), String>;
    fn enable_mixer_agc(&self) -> Result<(), String>;
}

impl GainDevice for Device {
    fn linearity(&self, step: u8) -> Result<(), String> {
        self.set_linearity_gain(step)
            .map_err(|e| format!("linearity step {step}: {e}"))
    }

    fn enable_lna_agc(&self) -> Result<(), String> {
        self.set_lna_agc(true).map_err(|e| format!("LNA AGC: {e}"))
    }

    fn enable_mixer_agc(&self) -> Result<(), String> {
        self.set_mixer_agc(true)
            .map_err(|e| format!("mixer AGC: {e}"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Profile {
    pub step: u8,
    pub manual: bool,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            step: FIRST_TIME_LINEARITY_STEP,
            manual: true,
        }
    }
}

impl Profile {
    /// Only a fully configured and streaming session may be committed
    /// by the source. Session owns power and RX cleanup on every error.
    pub fn start_session<D: GainDevice + BiasDevice, R>(
        self,
        session: Session<D>,
        bias: bool,
        configure: impl FnOnce(&mut D) -> Result<u32, SourceError>,
        start_rx: impl FnOnce(&mut D, u32) -> Result<R, SourceError>,
    ) -> Result<(Session<D>, R), SourceError> {
        session.start(
            bias,
            |device| {
                let rate = configure(device)?;
                self.program(device).map_err(|error| {
                    SourceError::OpenFailed(format!("Airspy gain setup failed: {error}"))
                })?;
                Ok(rate)
            },
            start_rx,
        )
    }

    fn program(self, device: &impl GainDevice) -> Result<(), String> {
        // Even in automatic mode the VGA is manual. Rebuild its baseline
        // along with both stage gains before enabling the two AGCs.
        device.linearity(self.step)?;
        if !self.manual {
            device.enable_lna_agc()?;
            device.enable_mixer_agc()?;
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct GainState {
    pub preference: Profile,
    /// Only populated for a live session with a known complete setting.
    pub confirmed: Option<Profile>,
}

impl GainState {
    pub fn update(
        &mut self,
        device: Option<&impl GainDevice>,
        request: Profile,
    ) -> Result<(), SourceError> {
        let Some(device) = device else {
            self.preference = request;
            return Ok(());
        };
        let previous = self.confirmed.ok_or(SourceError::NotRunning)?;
        if request == previous {
            return Ok(());
        }
        if let Err(change) = request.program(device) {
            if let Err(restore) = previous.program(device) {
                self.confirmed = None;
                return Err(SourceError::GainRestoreFailed { change, restore });
            }
            return Err(SourceError::InvalidParameter(format!(
                "{change}. Previous Airspy gain restored"
            )));
        }
        self.preference = request;
        self.confirmed = Some(request);
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;
