//! Frequency summaries live outside the search controls so Clear and
//! sorting remain available while the receiver owns the grid.
use super::adw;
use adw::prelude::*;

#[derive(Clone)]
pub(crate) struct HistoryRows {
    pub group: adw::PreferencesGroup,
    pub sort: adw::ComboRow,
    pub list: gtk4::ListBox,
    pub details: adw::ActionRow,
    pub clear: gtk4::Button,
}

impl HistoryRows {
    pub(super) fn new() -> Self {
        let group = adw::PreferencesGroup::builder()
            .title("Discoveries")
            .visible(false)
            .build();
        let sort = adw::ComboRow::builder()
            .title("Sort by")
            .use_subtitle(true)
            .model(&gtk4::StringList::new(&[
                "Last heard",
                "Frequency",
                "Most calls",
            ]))
            .build();
        let list = gtk4::ListBox::builder()
            .selection_mode(gtk4::SelectionMode::Single)
            .build();
        list.update_property(&[gtk4::accessible::Property::Label("Discovered frequencies")]);
        list.add_css_class("boxed-list");
        let scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(260)
            .margin_top(6)
            .child(&list)
            .build();
        let details = adw::ActionRow::builder()
            .title("Selected result")
            .use_markup(false)
            .subtitle_lines(0)
            .visible(false)
            .build();
        let clear = gtk4::Button::with_label("Clear history");
        clear.set_tooltip_text(Some(
            "Forget discoveries without changing reception or lockouts",
        ));
        clear.set_margin_top(6);
        group.add(&sort);
        group.add(&details);
        group.add(&scroll);
        group.add(&clear);
        Self {
            group,
            sort,
            list,
            details,
            clear,
        }
    }
}
