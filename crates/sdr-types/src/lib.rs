//! Foundation types, errors, and constants for sdr-rs.

mod complex;
mod constants;
mod enums;
mod error;
pub mod range;
mod rtl_tcp_connection_state;
mod satellite_overrides;
mod stereo;

pub use complex::Complex;
pub use constants::*;
pub use enums::{DemodMode, Protocol, SampleFormat};
pub use error::{
    ConfigError, DspError, GainState, OutOfTunerRange, PipelineError, PowerState, RtlsdrError,
    SinkError, SourceError,
};
pub use rtl_tcp_connection_state::RtlTcpConnectionState;
pub use satellite_overrides::SatelliteOverrides;
pub use stereo::Stereo;
