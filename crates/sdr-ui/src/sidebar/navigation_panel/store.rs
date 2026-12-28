//! One live list for the panel, scanner and import dialog.
use super::bookmarks::{Bookmark, bookmarks_path, load_bookmarks_at, save_bookmarks_at};
use crate::viewer::plain_toast;
use gtk4::glib;
use libadwaita as adw;
use std::{
    cell::{Ref, RefCell, RefMut},
    io,
    path::PathBuf,
    rc::Rc,
};

pub struct BookmarkStore {
    // Even if access is restored later, a session that failed to load
    // the original entries has no safe destination for its edits.
    destination: io::Result<PathBuf>,
    items: RefCell<Vec<Bookmark>>,
    overlay: glib::WeakRef<adw::ToastOverlay>,
    notice: glib::WeakRef<adw::Toast>,
}

impl BookmarkStore {
    #[must_use]
    pub fn open_default() -> Rc<Self> {
        Self::open(bookmarks_path())
    }

    pub(crate) fn open(path: PathBuf) -> Rc<Self> {
        let (items, destination) = match load_bookmarks_at(&path) {
            Ok(items) => (items, Ok(path)),
            Err(error) => {
                tracing::warn!(%error, ?path, "cannot load bookmarks, disabling saves");
                let message = format!(
                    "Could not load bookmarks. Changes last only for this session. Fix the file and restart. {error}"
                );
                (Vec::new(), Err(io::Error::new(error.kind(), message)))
            }
        };
        Rc::new(Self {
            items: RefCell::new(items),
            destination,
            overlay: glib::WeakRef::new(),
            notice: glib::WeakRef::new(),
        })
    }

    pub fn borrow(&self) -> Ref<'_, Vec<Bookmark>> {
        self.items.borrow()
    }

    pub fn borrow_mut(&self) -> RefMut<'_, Vec<Bookmark>> {
        self.items.borrow_mut()
    }

    pub(crate) fn connect_overlay(self: &Rc<Self>, overlay: &adw::ToastOverlay) {
        self.overlay.set(Some(overlay));
        if let Err(error) = &self.destination {
            self.warn(&error.to_string());
        }
    }

    fn write(&self, items: &[Bookmark]) -> io::Result<()> {
        let path = self
            .destination
            .as_ref()
            .map_err(|error| io::Error::new(error.kind(), error.to_string()))?;
        save_bookmarks_at(path, items)
    }

    /// Interactive edits remain in effect for this session on failure.
    /// Retry always saves the latest list, including subsequent edits.
    pub(crate) fn save_edits(self: &Rc<Self>) -> bool {
        let result = self.write(&self.borrow());
        let Err(error) = result else {
            self.dismiss_notice();
            return true;
        };
        tracing::warn!(%error, "failed to save bookmarks");
        self.warn(&format!("Unsaved bookmark changes. {error}"));
        false
    }

    fn warn(self: &Rc<Self>, message: &str) {
        self.dismiss_notice();
        let Some(overlay) = self.overlay.upgrade() else {
            return;
        };
        let toast = plain_toast(message);
        toast.set_timeout(0);
        if self.destination.is_ok() {
            toast.set_button_label(Some("Retry save"));
            let weak = Rc::downgrade(self);
            toast.connect_button_clicked(move |_| {
                if let Some(store) = weak.upgrade() {
                    store.save_edits();
                }
            });
        }
        self.notice.set(Some(&toast));
        overlay.add_toast(toast);
    }

    /// The import dialog owns its pending selection until the write succeeds.
    /// Roll back only this batch, preserving any earlier unsaved edits.
    pub(crate) fn append_saved(&self, additions: Vec<Bookmark>) -> io::Result<()> {
        let mut items = self.borrow_mut();
        let prior = items.len();
        items.extend(additions);
        if let Err(error) = self.write(&items) {
            items.truncate(prior);
            return Err(error);
        }
        drop(items);
        self.dismiss_notice();
        Ok(())
    }

    fn dismiss_notice(&self) {
        if let Some(toast) = self.notice.upgrade() {
            self.notice.set(None);
            toast.dismiss();
        }
    }
}

#[cfg(test)]
mod tests;
