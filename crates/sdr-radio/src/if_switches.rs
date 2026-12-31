//! What the caller last set the IF chain's switches to, kept apart from what
//! the current mode lets through.
use crate::demod::DemodConfig;
use crate::if_chain::IfChain;

/// The caller's last setting of each IF switch that not every mode allows.
/// The IF chain gets `setting && allowed` on every mode change, so a switch
/// comes back by itself after a mode that does not allow it (#1240, #1242).
/// The setters of the squelches and the FM IF noise reduction apply the same
/// rule, so those never act in such a mode. The noise blanker's setter does
/// not (#1243).
#[derive(Default)]
pub(crate) struct IfSwitches {
    pub(crate) squelch: SquelchSwitches,
    pub(crate) nb: bool,
    pub(crate) fm_if_nr: bool,
}

#[derive(Default)]
pub(crate) struct SquelchSwitches {
    pub(crate) manual: bool,
    pub(crate) auto: bool,
}

impl IfSwitches {
    pub(crate) fn apply(&self, cfg: &DemodConfig, if_chain: &mut IfChain) {
        if_chain.set_squelch_enabled(self.squelch.manual && cfg.squelch_allowed);
        let auto = self.squelch.auto && cfg.squelch_allowed;
        // Switching auto-squelch on restarts its calibration, even when it
        // is on already. While it stays allowed, it runs on.
        if if_chain.auto_squelch_enabled() != auto {
            if_chain.set_auto_squelch_enabled(auto);
        }
        if_chain.set_nb_enabled(self.nb && cfg.nb_allowed);
        if_chain.set_fm_if_nr_enabled(self.fm_if_nr && cfg.fm_if_nr_allowed);
    }
}
