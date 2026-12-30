//! A preset is several USB writes. Any prefix can have reached the board
//! when the driver returns an error, including a failed mode change.

use super::bias::{BiasDevice, Session};
use super::failure::{Failure, plain};
use super::{Device, FIRST_TIME_LINEARITY_STEP, SourceError};
use libairspy_rs::Error;

pub(super) trait GainDevice {
    fn linearity(&self, step: u8) -> Result<(), Error>;
    fn enable_lna_agc(&self) -> Result<(), Error>;
    fn enable_mixer_agc(&self) -> Result<(), Error>;
}

impl GainDevice for Device {
    fn linearity(&self, step: u8) -> Result<(), Error> {
        self.set_linearity_gain(step)
    }

    fn enable_lna_agc(&self) -> Result<(), Error> {
        self.set_lna_agc(true)
    }

    fn enable_mixer_agc(&self) -> Result<(), Error> {
        self.set_mixer_agc(true)
    }
}

/// The request of a preset that failed, with the driver's error. Its
/// `Display` names the request and says why in plain words.
#[derive(Debug, thiserror::Error)]
pub(super) enum ProgramError {
    #[error("linearity step {step}: {}", plain(.error))]
    Linearity { step: u8, error: Error },
    #[error("LNA AGC: {}", plain(.0))]
    LnaAgc(Error),
    #[error("mixer AGC: {}", plain(.0))]
    MixerAgc(Error),
}

impl ProgramError {
    pub fn driver_error(&self) -> &Error {
        match self {
            Self::Linearity { error, .. } | Self::LnaAgc(error) | Self::MixerAgc(error) => error,
        }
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
                self.program(device).map_err(Failure::GainSetup)?;
                Ok(rate)
            },
            start_rx,
        )
    }

    fn program(self, device: &impl GainDevice) -> Result<(), ProgramError> {
        // Even in automatic mode the VGA is manual. Rebuild its baseline
        // along with both stage gains before enabling the two AGCs.
        let step = self.step;
        device
            .linearity(step)
            .map_err(|error| ProgramError::Linearity { step, error })?;
        if !self.manual {
            device.enable_lna_agc().map_err(ProgramError::LnaAgc)?;
            device.enable_mixer_agc().map_err(ProgramError::MixerAgc)?;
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
            let restore = previous.program(device);
            if restore.is_err() {
                self.confirmed = None;
            }
            return Err(Failure::Gain { change, restore }.into());
        }
        self.preference = request;
        self.confirmed = Some(request);
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;
