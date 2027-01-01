//! What the gates of the selected path say about its channel.

use super::Member;
use sdr_dsp::voice_squelch::VoiceSquelchMode;
use sdr_radio::RadioModule;
use sdr_radio::af_chain::CtcssMode;
use sdr_types::DemodMode;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Carrier {
    Disabled,
    Calibrating,
    Closed,
    Open,
}

/// Gate levels sampled after processing fresh IQ on the selected path.
/// The private fields prevent substituting detector power for IF squelch.
#[derive(Clone, Copy)]
pub struct GateReport {
    pub(super) index: usize,
    pub(super) carrier: Carrier,
    pub(super) ctcss: CtcssMode,
    pub(super) voice: VoiceSquelchMode,
    pub(super) audio_open: bool,
    pub(super) tone_pending: bool,
}

impl GateReport {
    /// Use the live IF and AF chains. An absent voice override inherits
    /// the device gate, whereas an absent CTCSS tone explicitly means off.
    pub fn from_radio(index: usize, radio: &RadioModule) -> Self {
        let if_chain = radio.if_chain();
        let carrier = if !if_chain.squelch_active() {
            Carrier::Disabled
        } else if !if_chain.squelch_ready() {
            Carrier::Calibrating
        } else if if_chain.squelch_open() {
            Carrier::Open
        } else {
            Carrier::Closed
        };
        let af = radio.af_chain();
        let ctcss = af.ctcss_mode();
        let tone_pending = ctcss != CtcssMode::Off && !af.ctcss_sustained();
        Self {
            index,
            carrier,
            ctcss,
            voice: af.voice_squelch_mode(),
            tone_pending,
            audio_open: radio.current_mode() == DemodMode::Nfm
                && !tone_pending
                && af.voice_squelch_open(),
        }
    }

    #[cfg(test)]
    pub(crate) fn test_nfm(index: usize, open: bool) -> Self {
        Self {
            index,
            carrier: if open { Carrier::Open } else { Carrier::Closed },
            ctcss: CtcssMode::Off,
            voice: VoiceSquelchMode::Off,
            audio_open: true,
            tone_pending: false,
        }
    }

    pub(super) fn confirms(&self, member: &Member) -> bool {
        self.matches_carrier(member) && self.audio_open
    }

    pub(super) fn matches_carrier(&self, member: &Member) -> bool {
        self.carrier == Carrier::Open && self.ctcss == member.ctcss && member.voice == self.voice
    }

    pub(super) fn pending_reply(&self, member: &Member, carrier_ended: bool) -> bool {
        if !self.matches_carrier(member) {
            return false;
        }
        // Losing voice while the transmitter stays keyed starts a normal
        // hang. Only a measured IF closure resets the voice detector.
        if self.voice.is_active() {
            carrier_ended && !self.audio_open
        } else {
            self.tone_pending
        }
    }
}
