//! The diagnostic log line of the PipeWire stream: `audio stream`, with the
//! state it was in and the one it is in now. `Streaming` is the only state in
//! which the server asks for audio. An `Error` has the text of the server.

use std::fmt::Debug;

use sdr_types::diag;

/// Call from the main loop, never from the callback that hands over audio.
pub(crate) fn stream_changed(from: &impl Debug, to: &impl Debug) {
    tracing::debug!(target: diag::AUDIO, ?from, ?to, "audio stream");
}

#[cfg(test)]
mod tests {
    use super::*;
    use sdr_types::log_capture::capture;

    #[test]
    fn a_new_state_of_the_stream_has_a_line_in_the_diagnostic_log_only() {
        #[derive(Debug)]
        enum State {
            Paused,
            Streaming,
        }
        let change = || stream_changed(&State::Paused, &State::Streaming);
        let ((), lines) = capture("info,diag=debug", change);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0].field("from"), Some("Paused"));
        assert_eq!(lines[0].field("to"), Some("Streaming"));
        let ((), lines) = capture("info", change);
        assert!(lines.is_empty(), "{lines:?}");
    }
}
