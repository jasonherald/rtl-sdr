//! Keep a GTK row bound to one displayed frequency. Changing the sort
//! reorders those same widgets, including the current selection and focus.
use super::{Ui, mhz};
use crate::sidebar::{navigation_panel::demod_mode_to_string, scanner_panel::history::HistoryRows};
use crate::state::range_search::history::{History, LIMIT, Sort, Station, Summary};
use libadwaita::{self as adw, prelude::*};
use sdr_dsp::tone_detect::CtcssReading;
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap},
    rc::Rc,
    time::{Duration, Instant, SystemTime},
};

const REFRESH: Duration = Duration::from_millis(200);

struct Item {
    widget: adw::ActionRow,
    summary: Summary,
}

pub(super) struct View {
    rows: HistoryRows,
    items: RefCell<BTreeMap<u64, Item>>,
    ranks: RefCell<HashMap<gtk4::ListBoxRow, (usize, Station)>>,
    updating: Cell<bool>,
    revision: Cell<Option<u64>>,
    session: Cell<Option<u64>>,
    next: Cell<Option<Instant>>,
}

impl View {
    pub(super) fn new(rows: HistoryRows) -> Self {
        Self {
            rows,
            items: RefCell::default(),
            ranks: RefCell::default(),
            updating: Cell::default(),
            revision: Cell::default(),
            session: Cell::default(),
            next: Cell::default(),
        }
    }

    fn sync_list(&self, ui: &Rc<Ui>, summaries: &[Summary], selected: Option<Station>) {
        let list = &self.rows.list;
        let mut old = self.items.take();
        let mut next = BTreeMap::new();
        let mut reorder = false;
        for (index, &summary) in summaries.iter().enumerate() {
            let station = summary.station;
            let hz = station.frequency_hz;
            let item = if let Some(mut item) = old.remove(&hz) {
                if item.summary != summary {
                    item.widget.set_subtitle(&subtitle(summary));
                    item.summary = summary;
                }
                item
            } else {
                Item {
                    widget: make_row(ui, summary),
                    summary,
                }
            };
            let key = item.widget.clone().upcast::<gtk4::ListBoxRow>();
            let rank = (index, station);
            let previous = self.ranks.borrow_mut().insert(key, rank);
            reorder |= previous != Some(rank);
            if previous.is_none() {
                list.append(&item.widget);
            }
            next.insert(hz, item);
        }
        for item in old.into_values() {
            list.remove(&item.widget);
            self.ranks
                .borrow_mut()
                .remove(item.widget.upcast_ref::<gtk4::ListBoxRow>());
        }
        if reorder {
            list.invalidate_sort();
        }
        if let Some(item) = selected.and_then(|s| next.get(&s.frequency_hz)) {
            if !item.widget.is_selected() {
                list.select_row(Some(&item.widget));
            }
        } else {
            list.unselect_all();
        }
        self.items.replace(next);
    }

    fn render(&self, ui: &Rc<Ui>, history: &History, live: bool, force: bool) {
        let now = Instant::now();
        // A confirmed new search must retire the old selectable rows immediately.
        let same_session = self.session.replace(history.session()) == history.session();
        if !force
            && same_session
            && (self.revision.get() == Some(history.revision)
                || (live
                    && !self.items.borrow().is_empty()
                    && self.next.get().is_some_and(|due| now < due)))
        {
            return;
        }
        self.revision.set(Some(history.revision));
        self.next.set(Some(now + REFRESH));
        self.updating.set(true);
        let rows = history.rows();
        self.rows
            .group
            .set_visible(ui.selected() && (!rows.is_empty() || history.incomplete));
        self.rows
            .group
            .set_description(Some(&description(history, rows.len())));
        self.rows.sort.set_selected(match history.sort {
            Sort::Recent => 0,
            Sort::Frequency => 1,
            Sort::Calls => 2,
        });
        self.sync_list(ui, &rows, history.selected);
        self.details(history.selected_row());
        self.updating.set(false);
    }

    fn details(&self, summary: Option<Summary>) {
        let row = &self.rows.details;
        row.set_visible(summary.is_some());
        if let Some(hit) = summary {
            let s = hit.station;
            row.set_subtitle(&format!(
                "{} MHz · {} · {:.3} kHz\nFirst {}\nLast {}",
                mhz(s.frequency_hz),
                demod_mode_to_string(s.mode),
                f64::from(s.bandwidth_hz) / 1000.0,
                local(hit.first, "%Y-%m-%d %H:%M:%S"),
                local(hit.last, "%Y-%m-%d %H:%M:%S")
            ));
        }
    }
}

fn description(history: &History, count: usize) -> String {
    let unit = if count == 1 {
        "frequency"
    } else {
        "frequencies"
    };
    let mut text = format!("{count} {unit} · limit {LIMIT}\nSelect a result for local times.");
    if history.evicted {
        text.push_str("\nOlder frequencies dropped at the limit.");
    }
    if history.incomplete {
        text.push_str("\nIncomplete history · reception or updates interrupted.");
    }
    text
}

fn local(time: SystemTime, format: &str) -> String {
    jiff::Timestamp::try_from(time).map_or_else(
        |_| "unavailable".into(),
        |t| {
            t.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime(format)
                .to_string()
        },
    )
}

pub(super) fn tone_label(reading: CtcssReading) -> String {
    match reading {
        CtcssReading::Unknown => "CTCSS unknown".into(),
        CtcssReading::Tone(tone) => format!("CTCSS {:.1} Hz", tone.hz()),
        CtcssReading::Mixed => "Multiple CTCSS tones".into(),
    }
}

fn subtitle(hit: Summary) -> String {
    let calls = if hit.calls == 1 { "call" } else { "calls" };
    let peak = hit.peak_if_dbfs.map_or_else(
        || "Peak IF unavailable".into(),
        |value| format!("Peak IF {value:.1} dBFS"),
    );
    let interrupted = if hit.interrupted {
        " · interrupted"
    } else {
        ""
    };
    format!(
        "{} {calls} · {:.3} s active{interrupted}\n{peak} · {}\nLast heard {}",
        hit.calls,
        hit.active.as_secs_f64(),
        tone_label(hit.tone()),
        local(hit.last, "%H:%M:%S")
    )
}

fn make_row(ui: &Rc<Ui>, summary: Summary) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(format!("{} MHz", mhz(summary.station.frequency_hz)))
        .subtitle(subtitle(summary))
        .subtitle_lines(0)
        .use_markup(false)
        .selectable(true)
        .activatable(true)
        .build();
    let label = format!("Bookmark {} MHz", mhz(summary.station.frequency_hz));
    let button = gtk4::Button::builder()
        .icon_name("bookmark-new-symbolic")
        .tooltip_text(&label)
        .valign(gtk4::Align::Center)
        .css_classes(["flat"])
        .build();
    button.update_property(&[gtk4::accessible::Property::Label(&label)]);
    let weak = Rc::downgrade(ui);
    let key = row.upcast_ref::<gtk4::ListBoxRow>().downgrade();
    button.connect_clicked(move |_| {
        if let (Some(ui), Some(key)) = (weak.upgrade(), key.upgrade()) {
            // Paint is throttled. Drain updates and read the current result,
            // including conflicting tones learned since the last repaint.
            ui.receive();
            let station = ui.history.ranks.borrow().get(&key).map(|(_, s)| *s);
            if let Some(station) = station {
                let reading = ui
                    .state
                    .range_search
                    .history
                    .borrow()
                    .summary(station)
                    .map(Summary::tone);
                if let Some(reading) = reading {
                    ui.bookmark(station, reading);
                }
            }
        }
    });
    row.add_suffix(&button);
    row
}

impl Ui {
    pub(super) fn bind_history(self: &Rc<Self>) {
        let rows = &self.history.rows;
        let weak = Rc::downgrade(self);
        rows.list.set_sort_func(move |a, b| {
            let Some(ui) = weak.upgrade() else {
                return gtk4::Ordering::Equal;
            };
            let ranks = ui.history.ranks.borrow();
            let rank = |row: &gtk4::ListBoxRow| ranks.get(row).map(|(i, _)| *i);
            rank(a).cmp(&rank(b)).into()
        });
        let weak = Rc::downgrade(self);
        rows.list.connect_row_selected(move |_, row| {
            if let Some(ui) = weak
                .upgrade()
                .filter(|ui| ui.selected() && !ui.history.updating.get())
            {
                let station = row.and_then(|r| ui.history.ranks.borrow().get(r).map(|(_, s)| *s));
                let mut history = ui.state.range_search.history.borrow_mut();
                history.selected = station;
                ui.history.details(history.selected_row());
            }
        });
        let weak = Rc::downgrade(self);
        rows.sort.connect_selected_notify(move |sort| {
            if let Some(ui) = weak
                .upgrade()
                .filter(|ui| ui.selected() && !ui.history.updating.get())
            {
                ui.state.range_search.history.borrow_mut().sort = match sort.selected() {
                    1 => Sort::Frequency,
                    2 => Sort::Calls,
                    _ => Sort::Recent,
                };
                ui.render_history(true);
            }
        });
        let weak = Rc::downgrade(self);
        rows.clear.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade().filter(|ui| ui.selected()) {
                // One batch covers the full queue. Apply pending starts to the
                // live controls and remember their IDs before clearing rows.
                ui.receive();
                ui.state.range_search.history.borrow_mut().clear();
                ui.render_history(true);
                if let Some(live) = ui.state.range_search.live.borrow().as_ref() {
                    ui.show_live(live);
                }
            }
        });
    }

    pub(super) fn render_history(self: &Rc<Self>, force: bool) {
        let range = &self.state.range_search;
        self.history.render(
            self,
            &range.history.borrow(),
            range.live.borrow().is_some(),
            force,
        );
    }
}
