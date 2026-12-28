use super::Ui;
use crate::messages::{RangePreview, RangeReceiver, UiToDsp};
use crate::state::range_search::{Edit, Selection};
use gtk4::gio;
use libadwaita::prelude::*;
use sdr_scanner::range::FrequencyGrid;
use std::sync::mpsc;
use std::time::{Duration, Instant};

type Snapshot = Result<RangeReceiver, String>;
type Planned = Result<RangePreview, String>;

/// At most one outstanding inspection per form. Editing drops the old
/// reply channels, so neither a late inspection nor a slow plan can enable
/// Start for a different range.
#[derive(Default)]
pub(super) struct Preview {
    draft: Option<(FrequencyGrid, Instant)>,
    pub(super) selection: Option<Selection>,
    next_check: Option<Instant>,
    inspection: Option<mpsc::Receiver<Snapshot>>,
    receiver: Option<RangeReceiver>,
    planning: Option<mpsc::Receiver<Planned>>,
    plan: Option<Planned>,
    reason: Option<String>,
    pub(super) last_label: Option<String>,
}

impl Preview {
    pub(super) fn changed(grid: FrequencyGrid) -> Self {
        Self {
            draft: Some((grid, Instant::now() + Duration::from_millis(180))),
            ..Self::default()
        }
    }

    fn accept(&mut self, ui: &Ui, answer: Snapshot) {
        self.reason = answer.as_ref().err().cloned();
        let receiver = answer.ok();
        if self.receiver == receiver {
            return;
        }
        self.receiver.clone_from(&receiver);
        self.planning = None;
        self.plan = None;
        let Some(selection) = self.selection.clone() else {
            return;
        };
        ui.show_grid(&selection, None);
        if let Some(receiver) = receiver {
            let (reply, rx) = mpsc::sync_channel(1);
            self.planning = Some(rx);
            // Dense plans build a real detector and FFT. Keep that work
            // off both the GTK event loop and the streaming DSP thread.
            gio::spawn_blocking(move || {
                let result = receiver.plan(selection.grid, &selection.lockouts);
                let _ = reply.try_send(result);
            });
        }
    }

    fn inspect(&mut self, ui: &Ui) {
        if !ui.state.is_running.get() {
            self.inspection = None;
            self.next_check = None;
            self.accept(ui, Err("Press Play on a local Airspy or RTL-SDR".into()));
            return;
        }
        if self.inspection.is_none() && self.next_check.is_none_or(|t| Instant::now() >= t) {
            let (tx, rx) = mpsc::sync_channel(1);
            ui.state.send_dsp(UiToDsp::InspectRange(tx));
            self.inspection = Some(rx);
            self.next_check = Some(Instant::now() + Duration::from_millis(500));
        }
        if let Some(answer) = poll(&mut self.inspection) {
            self.accept(ui, answer);
        }
        if let Some(plan) = poll(&mut self.planning) {
            if let Some(selection) = &self.selection {
                ui.show_grid(
                    selection,
                    plan.as_ref().ok().map(RangePreview::window_count),
                );
            }
            self.plan = Some(plan);
        }
    }

    fn ready(&self, ui: &Ui) -> Result<(), String> {
        if ui.state.satellite_blocks_tuning() {
            return Err("A satellite pass has the receiver".into());
        }
        if ui.state.wefax_enabled.get() {
            return Err("Stop WEFAX auto-catch first".into());
        }
        if ui.state.acars_pending.get() || ui.state.acars_enabled.get() {
            return Err("Stop ACARS first".into());
        }
        if ui.state.orbcomm_enabled.get() {
            return Err("Stop Orbcomm first".into());
        }
        if ui.state.scanner_handoff.pending() {
            return Err("Waiting for the previous scan to stop…".into());
        }
        if let Some(reason) = &self.reason {
            return Err(reason.clone());
        }
        let receiver = self.receiver.as_ref().ok_or("Checking receiver…")?;
        if !ui.state.is_running.get() || receiver.geometry.source_id != ui.state.source_id.get().0 {
            return Err("Waiting for the selected receiver…".into());
        }
        if let Some(reason) = &receiver.unavailable {
            return Err(reason.clone());
        }
        match &self.plan {
            None => Err("Planning windows…".into()),
            Some(Err(error)) => Err(error.clone()),
            Some(Ok(plan)) if plan.window_count() == 0 => Err("Unlock a frequency to start".into()),
            Some(Ok(_)) => Ok(()),
        }
    }

    pub(super) fn approved(&mut self, ui: &Ui) -> Result<(Selection, RangePreview), String> {
        self.ready(ui)?;
        let selection = self.selection.take().ok_or("Check the range settings")?;
        let plan = self.plan.take().ok_or("Planning windows…")??;
        Ok((selection, plan))
    }
}

fn poll<T>(pending: &mut Option<mpsc::Receiver<Result<T, String>>>) -> Option<Result<T, String>> {
    let result = match pending.as_ref()?.try_recv() {
        Ok(value) => value,
        Err(mpsc::TryRecvError::Empty) => return None,
        Err(mpsc::TryRecvError::Disconnected) => Err("Receiver preview unavailable".into()),
    };
    *pending = None;
    Some(result)
}

impl Ui {
    pub(super) fn preview_tick(&self) {
        let mut view = self.preview.borrow_mut();
        if let Some((grid, due)) = view.draft {
            if Instant::now() < due {
                return;
            }
            view.draft = None;
            let result = self
                .state
                .range_search
                .apply(Edit::Select(grid), |selection| {
                    self.show_grid(&selection, None);
                    self.show_exclusions(&selection);
                    view.selection = Some(selection);
                });
            if let Err(error) = result {
                self.switch(false, false, &error.to_string());
                self.rows.preview.set_subtitle(&error.to_string());
                return;
            }
        }
        let Some(s) = &view.selection else { return };
        let ready = if s.lockouts.len() == s.grid.count() as usize {
            Err("All locked · unlock a frequency to start".into())
        } else {
            view.inspect(self);
            view.ready(self)
        };
        let enabled = ready.is_ok();
        let label = ready.err().unwrap_or_else(|| "Start search · F8".into());
        if view.last_label.as_ref() != Some(&label) {
            self.switch(false, enabled, &label);
            view.last_label = Some(label);
        }
    }
}
