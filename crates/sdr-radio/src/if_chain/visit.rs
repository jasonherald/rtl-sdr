//! The visits of a scan that remembers how loud its channels are. See
//! [`PowerSquelch::begin_visit`](sdr_dsp::noise::PowerSquelch::begin_visit).
use super::IfChain;
use sdr_dsp::noise::ChannelLevel;
use std::time::Duration;

impl IfChain {
    /// Start on another channel, whose level is `known`, or settle. Nothing
    /// is learned from the samples of the first `stale`. Does nothing while
    /// auto-squelch is off.
    pub fn begin_visit(&mut self, known: Option<&ChannelLevel>, stale: Duration) {
        self.squelch.begin_visit(known, stale);
    }

    /// End the visit. Returns what is known of its channel, for the next one.
    pub fn end_visit(&mut self) -> Option<ChannelLevel> {
        self.squelch.end_visit()
    }

    pub(crate) fn nb_level(&self) -> f32 {
        self.nb.level()
    }
}
