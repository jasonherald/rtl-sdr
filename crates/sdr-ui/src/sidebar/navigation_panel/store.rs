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
    path: PathBuf,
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
        Rc::new(Self {
            items: RefCell::new(load_bookmarks_at(&path)),
            path,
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

    pub(crate) fn connect_overlay(&self, overlay: &adw::ToastOverlay) {
        self.overlay.set(Some(overlay));
    }

    /// Interactive edits remain in effect for this session on failure.
    /// Retry always saves the latest list, including subsequent edits.
    pub(crate) fn save_edits(self: &Rc<Self>) -> bool {
        let result = save_bookmarks_at(&self.path, &self.borrow());
        self.dismiss_notice();
        let Err(error) = result else {
            return true;
        };
        tracing::warn!(%error, path = ?self.path, "failed to save bookmarks");
        if let Some(overlay) = self.overlay.upgrade() {
            let toast = plain_toast(&format!("Unsaved bookmark changes. {error}"));
            toast.set_timeout(0);
            toast.set_button_label(Some("Retry save"));
            let weak = Rc::downgrade(self);
            toast.connect_button_clicked(move |_| {
                if let Some(store) = weak.upgrade() {
                    store.save_edits();
                }
            });
            self.notice.set(Some(&toast));
            overlay.add_toast(toast);
        }
        false
    }

    /// The import dialog owns its pending selection until the write succeeds.
    /// Roll back only this batch, preserving any earlier unsaved edits.
    pub(crate) fn append_saved(&self, additions: Vec<Bookmark>) -> io::Result<()> {
        let mut items = self.borrow_mut();
        let prior = items.len();
        items.extend(additions);
        if let Err(error) = save_bookmarks_at(&self.path, &items) {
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
