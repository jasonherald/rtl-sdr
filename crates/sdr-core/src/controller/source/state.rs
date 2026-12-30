//! Settings that the engine keeps between sources: they are chosen while
//! any source is selected and applied when a source of their kind is opened.

use sdr_dsp::channel::RxVfo;
use sdr_pipeline::iq_frontend::FftWindow;
use sdr_types::{Complex, RtlTcpConnectionState};

use crate::controller::{DEFAULT_FFT_RATE, DEFAULT_SAMPLE_RATE, unit_scan};

/// IQ conditioning that the user chose, applied again to every rebuilt front end.
pub(in crate::controller) struct Conditioning {
    pub(in crate::controller) dc_blocking: bool,
    /// IQ-imbalance correction engaged (independent of `conditioning.dc_blocking`; #692).
    pub(in crate::controller) iq_correction: bool,
    pub(in crate::controller) invert_iq: bool,
}

impl Conditioning {
    /// The state of a new engine.
    pub(in crate::controller) fn new() -> Self {
        Self {
            dc_blocking: true,
            iq_correction: false,
            invert_iq: false,
        }
    }
}

/// FFT settings that the user chose, applied again to every rebuilt front end.
pub(in crate::controller) struct Fft {
    pub(in crate::controller) window_fn: FftWindow,
    pub(in crate::controller) rate: f64,
    /// Master FFT compute gate. Mirrors `IqFrontend::fft_enabled` and
    /// is reapplied to any newly-built frontend so a frontend rebuild
    /// (e.g. on source switch / decimation change) doesn't silently
    /// resume the waterfall when the user had it toggled off. Driven
    /// by `UiToDsp::SetFftEnabled` (#646 / #647).
    pub(in crate::controller) enabled: bool,
}

impl Fft {
    /// The state of a new engine.
    pub(in crate::controller) fn new() -> Self {
        Self {
            window_fn: FftWindow::Nuttall,
            rate: DEFAULT_FFT_RATE,
            // Default-on so existing setup paths that don't explicitly
            // toggle the gate keep historical behavior. UI is the only
            // caller that turns this off (Display sidebar toggle for
            // #646; window-minimize handler for #647).
            enabled: true,
        }
    }
}

/// The sample rate of the next open, and the rate chosen for each kind of receiver.
pub(in crate::controller) struct Rates {
    /// Rate used on the next open, including any temporary geometry lock.
    pub(in crate::controller) configured: f64,
    /// Keep preferences on the controller thread so a quick switch away
    /// and back observes the last accepted edit even before GTK handles it.
    pub(in crate::controller) airspy_hz: Option<f64>,
    pub(in crate::controller) rtl_hz: f64,
}

impl Rates {
    /// The state of a new engine.
    pub(in crate::controller) fn new() -> Self {
        Self {
            configured: DEFAULT_SAMPLE_RATE,
            airspy_hz: None,
            rtl_hz: DEFAULT_SAMPLE_RATE,
        }
    }
}

/// Default host of the network IQ source.
const DEFAULT_NETWORK_SOURCE_HOST: &str = "127.0.0.1";

/// Default port of the network IQ source. The default of the network audio
/// sink, [`crate::DEFAULT_NETWORK_SINK_PORT`], mirrors it.
const DEFAULT_NETWORK_SOURCE_PORT: u16 = 1234;

/// Address of the network IQ source.
pub(in crate::controller) struct Network {
    pub(in crate::controller) host: String,
    pub(in crate::controller) port: u16,
    pub(in crate::controller) protocol: sdr_types::Protocol,
}

impl Network {
    /// The state of a new engine.
    pub(in crate::controller) fn new() -> Self {
        Self {
            host: DEFAULT_NETWORK_SOURCE_HOST.to_string(),
            port: DEFAULT_NETWORK_SOURCE_PORT,
            protocol: sdr_types::Protocol::TcpClient,
        }
    }
}

/// The `rtl_tcp` client: what it asks of the server, and its last reported connection state.
pub(in crate::controller) struct RtlTcp {
    /// Role the `rtl_tcp` client requests in its `ClientHello`.
    /// Default `Role::Control` matches the pre-#392 single-
    /// client flow every legacy client assumes; UI flips this
    /// to `Role::Listen` when the user picks the Listen option
    /// in the connection-role combo row. Per #396.
    pub(in crate::controller) requested_role: sdr_server_rtltcp::extension::Role,
    /// Pre-shared key (#394) to send eagerly on `rtl_tcp`
    /// connect. `None` disables the auth gate; `Some(bytes)`
    /// activates the eager-auth path. Per #396.
    pub(in crate::controller) auth_key: Option<Vec<u8>>,
    /// Last emitted `rtl_tcp` connection state. Edge-filters the
    /// `DspToUi::RtlTcpConnectionState` emissions so we don't
    /// flood the channel at poll cadence when the state is static
    /// (Connected for a long session, Retrying between attempts,
    /// etc.). Initialized to `Disconnected` — matches the initial
    /// UI render and the state of a freshly-constructed
    /// `RtlTcpSource` before its first `start()`.
    pub(in crate::controller) last_state: RtlTcpConnectionState,
    /// Next wall-clock deadline for polling the active source's
    /// connection state. We poll at ~2 Hz (500 ms) rather than on
    /// every IQ block because the underlying state is a
    /// `Mutex<ConnectionState>` lock — cheap but not free, and the
    /// UI cadence doesn't need sub-second resolution to render the
    /// "Connecting… / Connected / Retrying in N s" text.
    pub(in crate::controller) poll_at: std::time::Instant,
}

impl RtlTcp {
    /// The state of a new engine.
    pub(in crate::controller) fn new() -> Self {
        Self {
            requested_role: sdr_server_rtltcp::extension::Role::Control,
            auth_key: None,
            last_state: RtlTcpConnectionState::Disconnected,
            poll_at: std::time::Instant::now(),
        }
    }
}

/// The file playback source: its path and whether it loops.
pub(in crate::controller) struct File {
    pub(in crate::controller) path: std::path::PathBuf,
    /// Loop-on-EOF flag for the file playback source. Default
    /// `false` (stop at EOF). Updated by `UiToDsp::SetFileLooping`
    /// and applied both to the currently-running source (if any)
    /// and to the newly-opened source when the source is rebuilt
    /// from a path or source-type change. Per issue #236.
    pub(in crate::controller) looping: bool,
}

impl File {
    /// The state of a new engine.
    pub(in crate::controller) fn new() -> Self {
        Self {
            path: std::path::PathBuf::new(),
            looping: false,
        }
    }
}

/// Settings of an RTL-SDR, replayed to the source on every open.
pub(in crate::controller) struct Rtl {
    /// RTL-SDR direct-sampling mode (0 = disabled, 1 = I, 2 = Q).
    pub(in crate::controller) direct_sampling_mode: i32,
    /// RTL-SDR tuner offset-tuning toggle (E4000-only, harmless
    /// no-op on other tuners). Per issue `#551`.
    pub(in crate::controller) offset_tuning_enabled: bool,
    /// RTL2832U digital AGC (separate from the tuner AGC tracked
    /// by `rtl.tuner_agc_auto`). Per issue `#551`.
    pub(in crate::controller) agc_enabled: bool,
    /// Tuner gain mode — `true` = automatic (AGC), `false` =
    /// manual (caller-supplied gain). Per issue `#551`.
    pub(in crate::controller) tuner_agc_auto: bool,
    /// Manual tuner gain in tenths of a dB (librtlsdr units).
    /// Only meaningful when `rtl.tuner_agc_auto` is `false` — applied
    /// unconditionally on replay because librtlsdr ignores it
    /// while AGC is on. Per issue `#551`.
    pub(in crate::controller) tuner_gain_tenths_db: i32,
    /// Manual gain index for `UiToDsp::SetGainByIndex` (FFI-side
    /// alternative to `rtl.tuner_gain_tenths_db`). `None` until the
    /// caller has explicitly chosen one — replay skipped while
    /// `None`. Per issue `#551`.
    pub(in crate::controller) tuner_gain_index: Option<u32>,
    /// Clock PPM correction. Per issue `#551`.
    pub(in crate::controller) ppm_correction: i32,
}

impl Rtl {
    /// The state of a new engine.
    pub(in crate::controller) fn new() -> Self {
        Self {
            direct_sampling_mode: 0,
            offset_tuning_enabled: false,
            agc_enabled: false,
            tuner_agc_auto: false,
            tuner_gain_tenths_db: 0,
            tuner_gain_index: None,
            ppm_correction: 0,
        }
    }
}

/// The channel being received: its VFO, where it sits in the span, and its bandwidth.
pub(in crate::controller) struct Channel {
    /// Current channel bandwidth (persisted so VFO rebuilds use it, not mode default).
    pub(in crate::controller) bandwidth: f64,
    /// Frequency translation, resampling and the channel filter.
    pub(in crate::controller) vfo: Option<RxVfo>,
    pub(in crate::controller) vfo_buf: Vec<Complex>,
    pub(in crate::controller) vfo_offset: f64,
}

impl Channel {
    /// The state of a new engine, with the bandwidth of its demodulator.
    pub(in crate::controller) fn new(bandwidth: f64) -> Self {
        Self {
            bandwidth,
            vfo: None,
            vfo_buf: Vec::new(),
            vfo_offset: 0.0,
        }
    }
}

/// The Airspy units that are connected, and the one to open next.
pub(in crate::controller) struct Airspy {
    /// Lists the connected Airspy units on a thread of its own.
    pub(in crate::controller) unit_scan: unit_scan::UnitScan,
    /// Selection for the next Airspy open.
    pub(in crate::controller) unit: crate::messages::AirspyUnit,
}

impl Airspy {
    /// The state of a new engine.
    pub(in crate::controller) fn new() -> Self {
        Self {
            unit_scan: unit_scan::UnitScan::unavailable(),
            unit: crate::messages::AirspyUnit::default(),
        }
    }
}
