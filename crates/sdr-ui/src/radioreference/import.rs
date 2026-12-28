//! Save into the same list the operator is editing.
use super::frequency_list::{FrequencyRow, is_already_bookmarked};
use crate::sidebar::navigation_panel::{
    Bookmark, BookmarkStore, format_frequency, parse_demod_mode,
};
use crate::ui_helpers::show_status;
use std::{cell::RefCell, rc::Rc};

fn to_bookmark(row: &FrequencyRow) -> Bookmark {
    let freq = &row.freq;
    let mapped = sdr_radioreference::mode_map::map_rr_mode(&freq.mode);
    let name = if !freq.alpha_tag.is_empty() {
        format!("{} - {}", freq.alpha_tag, freq.description)
    } else if freq.description.trim().is_empty() {
        format_frequency(freq.freq_hz)
    } else {
        freq.description.clone()
    };
    let mut bookmark = Bookmark::new(
        &name,
        freq.freq_hz,
        parse_demod_mode(mapped.demod_mode),
        mapped.bandwidth,
    );
    bookmark.rr_category = (!row.category.is_empty()).then(|| row.category.clone());
    bookmark.rr_import_id = Some(freq.id.clone());
    bookmark
}

/// Only a committed import should close the dialog and notify the scanner.
pub(super) fn save_selection(
    rows: &[Rc<RefCell<FrequencyRow>>],
    store: &BookmarkStore,
    status: &gtk4::Label,
) -> bool {
    let existing = store.borrow();
    let additions: Vec<_> = rows
        .iter()
        .filter_map(|row| {
            let row = row.borrow();
            (row.selected
                && !row.already_bookmarked
                && !is_already_bookmarked(&row.freq, &existing))
            .then(|| to_bookmark(&row))
        })
        .collect();
    drop(existing);
    let count = additions.len();
    if count == 0 {
        show_status(status, "Select a new frequency to import.", false);
        return false;
    }
    if let Err(error) = store.append_saved(additions) {
        tracing::warn!(%error, "RadioReference bookmark import failed");
        show_status(
            status,
            &format!("Import failed. {error}. Try again."),
            false,
        );
        return false;
    }
    tracing::info!(count, "imported RadioReference frequencies as bookmarks");
    true
}

#[cfg(test)]
mod tests;
