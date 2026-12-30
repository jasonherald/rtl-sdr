/// Errors from DSP operations.
#[derive(Debug, thiserror::Error)]
pub enum DspError {
    #[error("invalid parameter: {0}")]
    InvalidParameter(String),
    #[error("buffer too small: need {need}, got {got}")]
    BufferTooSmall { need: usize, got: usize },
    /// GPU-backed DSP path failed to initialise or run. Covers "no
    /// compatible adapter", "device request failed", "shader
    /// compile rejected by driver", and mid-transform mapping
    /// failures. Carries a human-readable message so the caller
    /// can log it or fall back to a CPU engine.
    #[error("gpu unavailable: {0}")]
    GpuUnavailable(String),
}

/// Errors from pipeline/streaming operations.
#[derive(Debug, thiserror::Error)]
pub enum PipelineError {
    #[error("stream stopped")]
    StreamStopped,
    #[error("block not running")]
    BlockNotRunning,
    #[error("source error: {0}")]
    Source(#[from] SourceError),
    #[error("sink error: {0}")]
    Sink(#[from] SinkError),
}

/// A tune that a receiver refused because it cannot reach the frequency.
///
/// The receiver tunes to the display frequency plus the converter offset,
/// rounded to the nearest hertz, and `range` limits that sum.
#[derive(Debug, Clone, PartialEq)]
pub struct OutOfTunerRange {
    /// The receiver's name, as `Source::name` gives it.
    pub receiver: &'static str,
    /// The frequency that was asked for, in Hz.
    pub display_hz: f64,
    /// The converter offset that is added to it, in Hz.
    pub converter_offset_hz: f64,
    /// The frequencies the receiver can tune, in Hz. The end is not one of them.
    pub range: std::ops::Range<u32>,
}

const HZ_PER_KHZ: f64 = 1_000.0;
const HZ_PER_MHZ: f64 = 1_000_000.0;
/// Decimals of a megahertz that show a whole number of kilohertz.
const KHZ_DECIMALS: usize = 3;
/// Decimals of a megahertz that show every hertz.
const HZ_DECIMALS: usize = 6;

/// A whole number of hertz, written in megahertz.
///
/// It is written to the kilohertz, and to the hertz where it is not a
/// whole number of kilohertz: at three decimals, 23.999999 MHz would read
/// as "24.000 MHz is below the 24 MHz limit". `{:+}` writes the sign.
struct Megahertz(f64);

impl std::fmt::Display for Megahertz {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let decimals = if self.0 % HZ_PER_KHZ == 0.0 {
            KHZ_DECIMALS
        } else {
            HZ_DECIMALS
        };
        let mhz = self.0 / HZ_PER_MHZ;
        if f.sign_plus() {
            write!(f, "{mhz:+.decimals$}")
        } else {
            write!(f, "{mhz:.decimals$}")
        }
    }
}

impl std::fmt::Display for OutOfTunerRange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let receiver = self.receiver;
        // Whole hertz, as the receiver would get them.
        let display = Megahertz(self.display_hz.round());
        let offset = Megahertz(self.converter_offset_hz.round());
        let hardware = Megahertz((self.display_hz + self.converter_offset_hz).round());
        let below = hardware.0 < f64::from(self.range.start);
        let (side, limit) = if below {
            ("below", self.range.start)
        } else {
            ("at or above", self.range.end)
        };
        let limit = f64::from(limit) / HZ_PER_MHZ;
        if offset.0 != 0.0 {
            return write!(
                f,
                "{display} MHz with converter offset {offset:+} MHz is \
                 {hardware} MHz at the {receiver}, {side} its {limit} MHz limit."
            );
        }
        // An offset that rounds to no hertz is not shown, but it can still
        // move the sum by a hertz, so the sum is the frequency to show.
        write!(
            f,
            "{hardware} MHz is {side} this {receiver}'s {limit} MHz limit."
        )?;
        if below {
            write!(
                f,
                " Enter the Upconverter Offset if an upconverter is fitted."
            )?;
        }
        Ok(())
    }
}

/// What is known about antenna power after a bias-T request failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerState {
    /// A request to switch power off was acknowledged after the failure.
    Off,
    /// No request confirmed the state. Power may still be on.
    Unknown,
}

/// What is known about the receiver's gain after a gain change failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GainState {
    /// The receiver acknowledged the previous gain after the failure.
    Restored,
    /// No request confirmed the gain. A part of the change may be in force.
    Unknown,
}

/// What the text of a failed tune and of a failed rate change begins with.
/// [`SourceError::TuneRestoreFailed`] carries one of the two.
const TUNE_FAILED: &str = "tune failed: ";
const RATE_FAILED: &str = "sample rate change failed: ";

/// Errors from source modules.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    /// RX failed before a requested stop, but release was confirmed.
    #[error("{0}")]
    RxTerminated(String),
    #[error("device not found: {0}")]
    DeviceNotFound(String),
    #[error("device open failed: {0}")]
    OpenFailed(String),
    /// Failed startup and a separate failure while releasing the device.
    /// Both are only the cause ([`Self::cause`]).
    #[error("start failed: {start}. Receiver cleanup failed. {cleanup}")]
    StartCleanupFailed { start: String, cleanup: String },
    #[error("{TUNE_FAILED}{0}")]
    TuneFailed(String),
    /// A bias-T request failed. `cause` is the receiver's own account of
    /// the failure and is the whole text. `state` is for the code that
    /// shows the switch: it must not show power as off unless it is.
    #[error("{cause}")]
    AntennaPower { state: PowerState, cause: String },
    /// The frequency is outside the receiver's tuning range. Nothing was
    /// sent to the receiver. A running receiver keeps its tune and its
    /// stream, and a receiver that was starting stays closed.
    #[error("{0}")]
    OutOfTunerRange(OutOfTunerRange),
    /// A tune or a change of the sample rate failed, and the previous
    /// setting is not in force again. The hardware may no longer be at the
    /// displayed frequency or rate. `tune` is the whole text of the failed
    /// change, so it names which of the two it was. `restore` is only the
    /// cause ([`Self::cause`]).
    #[error("{tune}. The previous setting could not be restored ({restore})")]
    TuneRestoreFailed { tune: String, restore: String },
    /// A multi-stage gain write and its rollback both failed. Reopen before RX.
    #[error("Gain update failed ({change}). Restoring the previous gain also failed ({restore})")]
    GainRestoreFailed { change: String, restore: String },
    /// The receiver did not take a gain or a gain mode. `state` is for the
    /// code that shows the gain: only `Restored` leaves the shown one true.
    #[error("gain change failed: {cause}")]
    Gain { state: GainState, cause: String },
    /// The receiver did not take a sample rate, and the source still
    /// reports the one it had. An adapter that undoes the change (Airspy)
    /// has put that rate back, or it answers [`Self::TuneRestoreFailed`].
    /// The RTL-SDR undoes nothing: after a write that failed half way, the
    /// rate of the hardware is not known.
    #[error("{RATE_FAILED}{cause}")]
    SampleRate { cause: String },
    /// The request itself was refused as invalid. A receiver that failed
    /// to carry out a valid one has a variant of its own.
    #[error("invalid parameter: {0}")]
    InvalidParameter(String),
    #[error("not running")]
    NotRunning,
    #[error("already running")]
    AlreadyRunning,
    #[error("read failed: {0}")]
    ReadFailed(String),
    /// The receiver is no longer connected, so its stream is gone and no
    /// request reaches it. Nothing is known about antenna power: a board
    /// that still has power from elsewhere keeps its GPIO state. `cause`
    /// is what the adapter saw.
    #[error("connection to the receiver lost: {cause}")]
    Disconnected { cause: String },
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    /// Wire-protocol-level failure from a network source — e.g. a stream
    /// that was supposed to speak `rtl_tcp` but didn't return the expected
    /// 12-byte `RTL0` header. Distinct from `Io` so UI can surface
    /// "not an `rtl_tcp` server" rather than a generic socket error.
    ///
    /// Treated as **terminal** by the `rtl_tcp` client's connection manager:
    /// the backoff loop exits and the state transitions to
    /// `ConnectionState::Failed`. Use this for errors that won't be fixed
    /// by retrying and that don't have a dedicated variant below (bad
    /// server, wrong protocol version, unexpected handshake status codes
    /// like `Status::ListenerCapReached`, LZ4 mid-stream decode failure).
    ///
    /// **Not** for role-denial errors (pre-#396 those folded in here with
    /// a `"not an rtl_tcp server: ..."` or similar reason string — now
    /// routed to [`Self::ControllerBusy`] / [`Self::AuthRequired`] /
    /// [`Self::AuthFailed`] so the connection manager can publish a
    /// distinct [`crate::RtlTcpConnectionState`] variant and the UI
    /// can offer a specific recovery action instead of a generic
    /// "Failed — \<reason\>" toast).
    #[error("protocol error: {0}")]
    Protocol(String),
    /// Transient, retryable failure from a network source. Used for
    /// conditions the connection manager expects to resolve without
    /// user action — currently none of the `rtl_tcp` extended
    /// handshake status codes. The backoff loop keeps retrying on
    /// the normal schedule rather than transitioning to a terminal
    /// state.
    ///
    /// **Not** for `Status::ControllerBusy`: pre-#396 this variant
    /// wrapped busy rejections with silent auto-retry, which hid the
    /// decision point (Take control? / Connect as Listener? / give
    /// up?) from the user. Per #396, `ControllerBusy` now routes to
    /// the dedicated [`Self::ControllerBusy`] variant (terminal,
    /// no auto-retry) so the UI can surface the choice explicitly
    /// via a toast.
    #[error("temporarily unavailable: {0}")]
    TemporarilyUnavailable(String),

    /// Server denied the connect with `Status::ControllerBusy`
    /// (#392) and the user needs to explicitly decide what to
    /// do next — either connect as Listener, force a takeover,
    /// or give up. Treated as terminal by the connection
    /// manager (no auto-retry) per #396; the UI surfaces
    /// the choice via a toast with "Take control" / "Connect
    /// as Listener" action buttons. Distinct from
    /// [`Self::TemporarilyUnavailable`] (which auto-retries)
    /// because a user-facing decision is needed. Per #396.
    #[error("controller slot is occupied")]
    ControllerBusy,

    /// Server requires a pre-shared key (#394) and the client
    /// didn't send one. Terminal from the connection manager's
    /// perspective (no auto-retry); the UI re-prompts for a
    /// key and triggers a fresh connect. Distinct from
    /// [`Self::Protocol`] (which is where this folded pre-#396,
    /// as `"protocol error: server requires auth"`) so the UI
    /// can reveal / focus the Server-key entry row instead of
    /// showing a generic failure toast. Per #396.
    #[error("server requires an authentication key")]
    AuthRequired,

    /// Server required a key and the client's attempt was
    /// rejected (`Status::AuthFailed`). Terminal from the
    /// connection manager's perspective; the UI re-prompts
    /// with "Key rejected" copy. Distinct from
    /// [`Self::AuthRequired`] (which means the client never
    /// sent a key) so the toast can tell "never tried" vs
    /// "wrong key" apart. Per #396.
    #[error("authentication key rejected")]
    AuthFailed,
}

impl SourceError {
    /// What went wrong, without the words for what failed. For a text that
    /// has named that already. A failed release is not in it: that is a
    /// failure of its own.
    #[must_use]
    pub fn cause(&self) -> String {
        match self {
            Self::OpenFailed(cause)
            | Self::TuneFailed(cause)
            | Self::InvalidParameter(cause)
            | Self::ReadFailed(cause)
            | Self::Protocol(cause)
            | Self::SampleRate { cause }
            | Self::Gain { cause, .. }
            | Self::Disconnected { cause } => cause.clone(),
            Self::Io(error) => error.to_string(),
            // Either names a device or a server, and is no cause alone.
            Self::DeviceNotFound(what) => format!("{what}: device not found"),
            Self::TemporarilyUnavailable(what) => format!("{what}: temporarily unavailable"),
            Self::StartCleanupFailed { start, .. } => start.clone(),
            Self::TuneRestoreFailed { .. } => {
                let text = self.to_string();
                let mut named = [TUNE_FAILED, RATE_FAILED].into_iter();
                let cause = named.find_map(|name| text.strip_prefix(name));
                cause.unwrap_or(&text).to_owned()
            }
            other => other.to_string(),
        }
    }
}

/// Errors from sink modules.
#[derive(Debug, thiserror::Error)]
pub enum SinkError {
    #[error("device not found: {0}")]
    DeviceNotFound(String),
    #[error("device open failed: {0}")]
    OpenFailed(String),
    #[error("invalid parameter: {0}")]
    InvalidParameter(String),
    #[error("not running")]
    NotRunning,
    #[error("already running")]
    AlreadyRunning,
    #[error("channel disconnected")]
    Disconnected,
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

/// Errors from configuration.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON parse error: {0}")]
    Json(String),
    #[error("missing key: {0}")]
    MissingKey(String),
}

/// Errors from RTL-SDR USB operations.
#[derive(Debug, thiserror::Error)]
pub enum RtlsdrError {
    #[error("device not found")]
    DeviceNotFound,
    #[error("USB error: {0}")]
    Usb(String),
    #[error("tuner error: {0}")]
    Tuner(String),
    #[error("invalid sample rate: {0}")]
    InvalidSampleRate(u32),
    #[error("device busy")]
    DeviceBusy,
    #[error("timeout")]
    Timeout,
}

#[cfg(test)]
mod tests {
    use super::*;

    const AIRSPY: std::ops::Range<u32> = 24_000_000..1_900_000_000;

    fn refusal(display_hz: f64, converter_offset_hz: f64) -> String {
        SourceError::OutOfTunerRange(OutOfTunerRange {
            receiver: "Airspy",
            display_hz,
            converter_offset_hz,
            range: AIRSPY,
        })
        .to_string()
    }

    /// The receiver's account is the whole text. A second prefix such
    /// as "tune failed" would name the wrong operation.
    #[test]
    fn an_antenna_power_failure_reads_as_the_receivers_account_alone() {
        for state in [PowerState::Off, PowerState::Unknown] {
            let error = SourceError::AntennaPower {
                state,
                cause: "bias-T could not be enabled (endpoint stalled)".to_owned(),
            };
            assert_eq!(
                error.to_string(),
                "bias-T could not be enabled (endpoint stalled)"
            );
        }
    }

    #[test]
    fn a_lost_connection_reads_with_one_prefix_and_its_cause() {
        let error = SourceError::Disconnected {
            cause: "device lost".to_owned(),
        };
        assert_eq!(
            error.to_string(),
            "connection to the receiver lost: device lost"
        );
    }

    #[test]
    fn a_failed_gain_or_rate_change_reads_with_one_prefix_and_its_cause() {
        for state in [GainState::Restored, GainState::Unknown] {
            let cause = "linearity step 3: endpoint stalled".to_owned();
            let error = SourceError::Gain { state, cause };
            assert_eq!(
                error.to_string(),
                "gain change failed: linearity step 3: endpoint stalled"
            );
        }
        let error = SourceError::SampleRate {
            cause: "10.0 Msps: endpoint stalled".to_owned(),
        };
        assert_eq!(
            error.to_string(),
            "sample rate change failed: 10.0 Msps: endpoint stalled"
        );
    }

    /// The text of a refused request as a driver gives it.
    const DRIVER_TEXT: &str = "endpoint stalled";

    #[test]
    fn a_cause_is_the_text_without_the_words_for_what_failed() {
        let cause = || DRIVER_TEXT.to_owned();
        for error in [
            SourceError::OpenFailed(cause()),
            SourceError::TuneFailed(cause()),
            SourceError::InvalidParameter(cause()),
            SourceError::Protocol(cause()),
            SourceError::Io(std::io::Error::other(DRIVER_TEXT)),
            SourceError::ReadFailed(cause()),
            SourceError::SampleRate { cause: cause() },
            SourceError::Gain {
                state: GainState::Unknown,
                cause: cause(),
            },
            SourceError::Disconnected { cause: cause() },
        ] {
            assert_ne!(
                error.to_string(),
                DRIVER_TEXT,
                "{error:?} names what failed"
            );
            assert_eq!(error.cause(), DRIVER_TEXT);
        }
        // An error that names no failed request is its own cause.
        assert_eq!(SourceError::NotRunning.cause(), "not running");
    }

    /// The causes that are more than the text of the variant.
    #[test]
    fn the_cause_keeps_what_the_error_is_about() {
        let restore = || "2.5 Msps: gone".to_owned();
        let not_restored = ". The previous setting could not be restored (2.5 Msps: gone)";
        let change = || "refused".to_owned();
        for changed in [
            SourceError::TuneFailed(change()),
            SourceError::SampleRate { cause: change() },
        ] {
            let error = SourceError::TuneRestoreFailed {
                tune: changed.to_string(),
                restore: restore(),
            };
            assert_eq!(error.to_string(), format!("{changed}{not_restored}"));
            assert_eq!(error.cause(), format!("refused{not_restored}"));
        }
        let start = SourceError::StartCleanupFailed {
            start: change(),
            cleanup: "gone".into(),
        };
        assert_eq!(
            start.to_string(),
            "start failed: refused. Receiver cleanup failed. gone"
        );
        assert_eq!(start.cause(), "refused");
        let error = SourceError::DeviceNotFound("index 0".into());
        assert_eq!(error.cause(), "index 0: device not found");
        let error = SourceError::TemporarilyUnavailable("host".into());
        assert_eq!(error.cause(), "host: temporarily unavailable");
    }

    #[test]
    fn a_frequency_below_the_range_names_the_limit_and_the_remedy() {
        assert_eq!(
            refusal(8_080_000.0, 0.0),
            "8.080 MHz is below this Airspy's 24 MHz limit. \
             Enter the Upconverter Offset if an upconverter is fitted."
        );
    }

    #[test]
    fn a_frequency_at_the_end_of_the_range_names_the_upper_limit() {
        assert_eq!(
            refusal(1_900_000_000.0, 0.0),
            "1900.000 MHz is at or above this Airspy's 1900 MHz limit."
        );
    }

    #[test]
    fn a_converter_offset_is_shown_with_the_frequency_it_gives_the_receiver() {
        assert_eq!(
            refusal(100_000_000.0, -90_000_000.0),
            "100.000 MHz with converter offset -90.000 MHz is 10.000 MHz at the Airspy, \
             below its 24 MHz limit."
        );
        assert_eq!(
            refusal(1_850_000_000.0, 120_000_000.0),
            "1850.000 MHz with converter offset +120.000 MHz is 1970.000 MHz at the Airspy, \
             at or above its 1900 MHz limit."
        );
    }

    #[test]
    fn a_frequency_that_is_not_whole_kilohertz_is_shown_to_the_hertz() {
        assert_eq!(
            refusal(23_999_999.0, 0.0),
            "23.999999 MHz is below this Airspy's 24 MHz limit. \
             Enter the Upconverter Offset if an upconverter is fitted."
        );
        assert_eq!(
            refusal(143_999_999.0, -120_000_000.0),
            "143.999999 MHz with converter offset -120.000 MHz is 23.999999 MHz at the Airspy, \
             below its 24 MHz limit."
        );
    }

    #[test]
    fn a_fraction_of_a_hertz_is_shown_as_the_hertz_the_receiver_would_get() {
        assert_eq!(
            refusal(1_899_999_999.6, 0.0),
            "1900.000 MHz is at or above this Airspy's 1900 MHz limit."
        );
        assert_eq!(
            refusal(23_999_999.4, 0.0),
            "23.999999 MHz is below this Airspy's 24 MHz limit. \
             Enter the Upconverter Offset if an upconverter is fitted."
        );
        assert_eq!(
            refusal(1_779_999_999.6, 120_000_000.0),
            "1780.000 MHz with converter offset +120.000 MHz is 1900.000 MHz at the Airspy, \
             at or above its 1900 MHz limit."
        );
        // An offset of under half a hertz is no offset.
        assert_eq!(
            refusal(8_080_000.0, 0.4),
            "8.080 MHz is below this Airspy's 24 MHz limit. \
             Enter the Upconverter Offset if an upconverter is fitted."
        );
    }

    #[test]
    fn an_offset_too_small_to_show_still_counts_in_the_frequency_shown() {
        // 23,999,999.6 Hz alone would round up to the limit and be tuned.
        assert_eq!(
            refusal(23_999_999.6, -0.2),
            "23.999999 MHz is below this Airspy's 24 MHz limit. \
             Enter the Upconverter Offset if an upconverter is fitted."
        );
    }
}
