//! `RadioReference` browse dialog — zip code search, frequency list, and import.

mod frequency_list;
mod import;

use std::cell::RefCell;
use std::rc::Rc;

use crate::preferences::accounts_page::load_rr_credentials;
use crate::sidebar::navigation_panel::BookmarkStore;
use crate::ui_helpers::show_status;
use frequency_list::FrequencyRow;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use sdr_radioreference::{RrFrequency, SoapError};

/// Dialog content width in pixels.
const DIALOG_WIDTH: i32 = 700;
/// Dialog content height in pixels.
const DIALOG_HEIGHT: i32 = 600;

/// Show the `RadioReference` browse dialog.
///
/// `on_import` is called (on the GTK main thread) after bookmarks are saved,
/// so the caller can rebuild the bookmark list in the sidebar.
pub fn show_browse_dialog<F: Fn() + 'static>(
    parent: &impl IsA<gtk4::Widget>,
    bookmarks: Rc<BookmarkStore>,
    on_import: F,
) {
    let (dialog, _) = build_dialog(bookmarks, on_import);
    dialog.present(Some(parent));
}

fn build_dialog(
    bookmarks: Rc<BookmarkStore>,
    on_import: impl Fn() + 'static,
) -> (adw::Dialog, Rc<Browser>) {
    let (dialog, content) = dialog_shell();
    let (zip, search) = add_search(&content);
    let browser = Browser::new(&content, bookmarks);
    browser.connect_filters();
    browser.connect_import(&dialog, on_import);
    Rc::clone(&browser).connect_search(&zip, &search);
    (dialog, browser)
}

fn dialog_shell() -> (adw::Dialog, gtk4::Box) {
    let content = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(12)
        .margin_start(16)
        .margin_end(16)
        .margin_top(12)
        .margin_bottom(12)
        .build();

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&content));

    let dialog = adw::Dialog::builder()
        .title("RadioReference")
        .content_width(DIALOG_WIDTH)
        .content_height(DIALOG_HEIGHT)
        .build();
    dialog.set_child(Some(&toolbar));

    (dialog, content)
}

fn add_search(content: &gtk4::Box) -> (adw::EntryRow, gtk4::Button) {
    let search_group = adw::PreferencesGroup::builder()
        .title("Search")
        .description("Enter a US ZIP code to find local frequencies (US only)")
        .build();

    let zip_entry = adw::EntryRow::builder().title("ZIP Code").build();

    let search_button = gtk4::Button::builder()
        .label("Search")
        .valign(gtk4::Align::Center)
        .css_classes(["suggested-action"])
        .build();
    zip_entry.add_suffix(&search_button);

    search_group.add(&zip_entry);
    content.append(&search_group);

    (zip_entry, search_button)
}

fn add_status(content: &gtk4::Box) -> (gtk4::Spinner, gtk4::Label) {
    let status_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(8)
        .margin_start(4)
        .margin_top(4)
        .build();

    let spinner = gtk4::Spinner::builder().visible(false).build();

    let status_label = gtk4::Label::builder()
        .halign(gtk4::Align::Start)
        .hexpand(true)
        .wrap(true)
        .visible(false)
        .build();

    status_box.append(&spinner);
    status_box.append(&status_label);
    content.append(&status_box);

    (spinner, status_label)
}

struct Filter {
    model: gtk4::StringList,
    dropdown: gtk4::DropDown,
}

impl Filter {
    fn new(list: &gtk4::ListBox, title: &str) -> Self {
        let model = gtk4::StringList::new(&["All"]);
        let dropdown = gtk4::DropDown::builder()
            .model(&model)
            .valign(gtk4::Align::Center)
            .build();
        let row = adw::ActionRow::builder()
            .title(title)
            .activatable(false)
            .build();
        row.add_suffix(&dropdown);
        list.append(&row);
        Self { model, dropdown }
    }

    fn selected(&self) -> String {
        self.model
            .string(self.dropdown.selected())
            .map_or_else(|| "All".to_string(), |s| s.to_string())
    }
}

struct Browser {
    bookmarks: Rc<BookmarkStore>,
    spinner: gtk4::Spinner,
    status: gtk4::Label,
    results_box: gtk4::Box,
    category: Filter,
    agency: Filter,
    freq_list: gtk4::ListBox,
    import_button: gtk4::Button,
    rows: RefCell<Vec<Rc<RefCell<FrequencyRow>>>>,
}

impl Browser {
    fn new(content: &gtk4::Box, bookmarks: Rc<BookmarkStore>) -> Rc<Self> {
        let (spinner, status) = add_status(content);
        let results_box = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(8)
            .visible(false)
            .vexpand(true)
            .build();

        let filter_list = gtk4::ListBox::builder()
            .selection_mode(gtk4::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        let category = Filter::new(&filter_list, "Category");
        let agency = Filter::new(&filter_list, "Agency");
        results_box.append(&filter_list);

        // Scrollable frequency list
        let freq_list = gtk4::ListBox::builder()
            .selection_mode(gtk4::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();

        let freq_scroll = gtk4::ScrolledWindow::builder()
            .child(&freq_list)
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .vexpand(true)
            .build();
        results_box.append(&freq_scroll);

        // Import button
        let import_button = gtk4::Button::builder()
            .label("Import Selected")
            .css_classes(["suggested-action"])
            .sensitive(false)
            .build();
        results_box.append(&import_button);

        content.append(&results_box);

        Rc::new(Self {
            bookmarks,
            spinner,
            status,
            results_box,
            category,
            agency,
            freq_list,
            import_button,
            rows: RefCell::default(),
        })
    }

    // The search button owns the browser. The ZIP entry contains that
    // button, so keep only a weak reference to the entry in the handler.
    fn connect_search(self: Rc<Self>, zip: &adw::EntryRow, search: &gtk4::Button) {
        let entry = zip.downgrade();
        search.connect_clicked(move |button| {
            if let Some(zip) = entry.upgrade() {
                self.search(button, zip.text().trim().to_owned());
            }
        });
    }

    fn search(self: &Rc<Self>, button: &gtk4::Button, zip: String) {
        if zip.len() != 5 || !zip.chars().all(|c| c.is_ascii_digit()) {
            show_status(&self.status, "Please enter a valid 5-digit ZIP code", false);
            return;
        }
        let Some((username, password)) = load_rr_credentials() else {
            show_status(
                &self.status,
                "No RadioReference credentials — configure them in Preferences → Accounts",
                false,
            );
            return;
        };
        self.spinner.set_visible(true);
        self.spinner.start();
        self.status.set_visible(false);
        button.set_sensitive(false);
        self.results_box.set_visible(false);

        let button = button.downgrade();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || lookup(&username, &password, &zip))
                .await
                .unwrap_or_else(|_| Err(SoapError::Fault("background task panicked".into())));
            if let (Some(browser), Some(button)) = (weak.upgrade(), button.upgrade()) {
                browser.spinner.stop();
                browser.spinner.set_visible(false);
                button.set_sensitive(true);
                browser.show_results(result);
            }
        });
    }

    fn show_results(&self, result: Result<(String, Vec<RrFrequency>), SoapError>) {
        match result {
            Ok((location, frequencies)) => {
                let msg = format!("{location} — {} frequencies", frequencies.len());
                show_status(&self.status, &msg, true);
                let rows = frequency_list::populate_frequencies(
                    &self.freq_list,
                    &frequencies,
                    &self.bookmarks.borrow(),
                    &self.import_button,
                    &self.category.model,
                    &self.agency.model,
                );
                self.rows.replace(rows);
                self.apply_filters();
                self.results_box.set_visible(true);
            }
            Err(error) => {
                tracing::warn!(%error, "RadioReference search failed");
                show_status(&self.status, &error.to_string(), false);
            }
        }
    }

    fn apply_filters(&self) {
        frequency_list::apply_filters(
            &self.freq_list,
            &self.rows.borrow(),
            &self.category.selected(),
            &self.agency.selected(),
        );
    }

    fn connect_filters(self: &Rc<Self>) {
        for filter in [&self.category, &self.agency] {
            let weak = Rc::downgrade(self);
            filter.dropdown.connect_selected_notify(move |_| {
                if let Some(browser) = weak.upgrade() {
                    browser.apply_filters();
                }
            });
        }
    }

    fn connect_import(self: &Rc<Self>, dialog: &adw::Dialog, on_import: impl Fn() + 'static) {
        let weak = Rc::downgrade(self);
        let dialog = dialog.downgrade();
        self.import_button.connect_clicked(move |_| {
            let Some(browser) = weak.upgrade() else {
                return;
            };
            if import::save_selection(&browser.rows.borrow(), &browser.bookmarks, &browser.status) {
                on_import();
                if let Some(dialog) = dialog.upgrade() {
                    dialog.close();
                }
            }
        });
    }
}

fn lookup(
    username: &str,
    password: &str,
    zip: &str,
) -> Result<(String, Vec<RrFrequency>), SoapError> {
    let client = sdr_radioreference::RrClient::new(username, password)?;
    let info = client.get_zip_info(zip)?;
    let (county, frequencies) = client.get_county_frequencies(info.county_id)?;
    let location = if county.is_empty() {
        info.city
    } else {
        format!("{}, {county}", info.city)
    };
    Ok((location, frequencies))
}

#[cfg(test)]
mod tests;
