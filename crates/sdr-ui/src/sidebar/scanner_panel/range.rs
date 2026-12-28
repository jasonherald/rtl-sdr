//! Exact decimal entries keep the operator's grid in integer Hz.

use super::{adw, timing_rows};
use adw::prelude::*;

#[derive(Clone)]
pub(crate) struct RangeRows {
    pub grid: adw::PreferencesGroup,
    pub lower: adw::EntryRow,
    pub upper: adw::EntryRow,
    pub spacing: adw::EntryRow,
    pub bandwidth: adw::EntryRow,
    pub direction: adw::ComboRow,
    pub preview: adw::ActionRow,
    pub cancel: gtk4::Button,
    pub timing: adw::PreferencesGroup,
    pub dwell: adw::SpinRow,
    pub hang: adw::SpinRow,
    pub exclusions: adw::PreferencesGroup,
    pub locked: adw::ComboRow,
    pub unlock: gtk4::Button,
    pub clear: gtk4::Button,
    pub actions: gtk4::Box,
}

fn decimal(title: &str) -> adw::EntryRow {
    adw::EntryRow::builder()
        .title(title)
        .input_purpose(gtk4::InputPurpose::Number)
        .build()
}

fn exclusions() -> (
    adw::PreferencesGroup,
    adw::ComboRow,
    gtk4::Button,
    gtk4::Button,
) {
    let group = adw::PreferencesGroup::builder()
        .title("Locked frequencies")
        .visible(false)
        .build();
    let locked = adw::ComboRow::builder()
        .title("Frequency")
        .use_subtitle(true)
        .build();
    let unlock = gtk4::Button::with_label("Unlock");
    let clear = gtk4::Button::with_label("Clear all…");
    clear.set_tooltip_text(Some("Remove every lockout on this grid"));
    let buttons = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    buttons.set_homogeneous(true);
    buttons.set_margin_top(6);
    buttons.append(&unlock);
    buttons.append(&clear);
    group.add(&locked);
    group.add(&buttons);
    (group, locked, unlock, clear)
}

fn range_timing() -> (adw::PreferencesGroup, adw::SpinRow, adw::SpinRow) {
    let (timing, dwell, hang) = timing_rows();
    timing.set_visible(false);
    timing.set_description(Some("NFM search timing in milliseconds"));
    dwell.set_title("Window dwell");
    dwell.set_subtitle("ms while searching");
    hang.set_title("Reply delay");
    hang.set_subtitle("ms after a call goes quiet");
    (timing, dwell, hang)
}

impl RangeRows {
    pub(super) fn new() -> Self {
        let grid = adw::PreferencesGroup::builder()
            .title("NFM range")
            .visible(false)
            .build();
        let lower = decimal("Lower limit (MHz)");
        let upper = decimal("Upper limit (MHz)");
        let spacing = decimal("Spacing (kHz)");
        let bandwidth = decimal("Filter width (kHz)");
        let direction = adw::ComboRow::builder()
            .title("Direction")
            .model(&gtk4::StringList::new(&["Up", "Down"]))
            .build();
        let preview = adw::ActionRow::builder()
            .title("Preview")
            .use_markup(false)
            .subtitle_lines(0)
            .build();
        for entry in [&lower, &upper, &spacing, &bandwidth] {
            grid.add(entry);
        }
        grid.add(&direction);
        grid.add(&preview);
        let cancel = gtk4::Button::with_label("Cancel selected range");
        cancel.set_visible(false);
        cancel.set_margin_top(6);
        grid.add(&cancel);
        let (timing, dwell, hang) = range_timing();
        let (exclusions, locked, unlock, clear) = exclusions();
        let actions = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        actions.add_css_class("linked");
        actions.set_margin_top(6);
        actions.set_visible(false);
        Self {
            grid,
            lower,
            upper,
            spacing,
            bandwidth,
            direction,
            preview,
            cancel,
            timing,
            dwell,
            hang,
            exclusions,
            locked,
            unlock,
            clear,
            actions,
        }
    }
}
