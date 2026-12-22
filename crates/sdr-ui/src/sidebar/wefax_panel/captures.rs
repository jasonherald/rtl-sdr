//! A separate live reader keeps the sidebar independent of viewer pause,
//! close and export. Only saved paths and small textures survive a retune.

use super::{Rc, WefaxPanelHandles};
use crate::wefax_viewer::{ChartSaves, Thumbnail};
use gtk4::{gdk, gio, glib};
use libadwaita as adw;
use libadwaita::prelude::*;
use sdr_radio::wefax_image::{WefaxCursor, WefaxImageHandle};
use std::cell::RefCell;
use std::path::Path;

const MAX_RECENT: i32 = 5;
const LIVE_PICTURE_HEIGHT: i32 = 120;
const LIVE_THUMBNAIL_MAX_WIDTH: usize = 256;
const LIVE_THUMBNAIL_MAX_HEIGHT: i32 = 144;
const HISTORY_THUMBNAIL_MAX_HEIGHT: i32 = 48;
const HISTORY_ICON_SIZE: i32 = 40;

/// Put the local time and collision suffix first so two saves in the
/// same second remain distinguishable in the narrow sidebar.
fn capture_labels(name: &str, dimensions: (usize, usize)) -> (String, String) {
    let (width, height) = dimensions;
    let size = format!("{width} × {height}");
    if let Some((stamp, suffix)) = name
        .strip_prefix("wefax-")
        .and_then(|s| s.strip_suffix(".png"))
        .and_then(|s| s.split_at_checked(17))
        && let Ok(time) = jiff::civil::DateTime::strptime("%Y-%m-%d-%H%M%S", stamp)
    {
        return (
            format!("{}{suffix}", time.strftime("%H:%M:%S")),
            format!("{} · {size}", time.date()),
        );
    }
    (name.to_owned(), size)
}

impl WefaxPanelHandles {
    pub(crate) fn connect_history(
        self: &Rc<Self>,
        saves: &ChartSaves,
        overlay: &adw::ToastOverlay,
    ) {
        let weak = Rc::downgrade(self);
        let overlay = overlay.downgrade();
        saves.connect_saved(move |sequence, path, thumbnail| {
            if let Some(handles) = weak.upgrade() {
                handles.captures.record(sequence, path, thumbnail, &overlay);
            }
        });
    }
}

pub(crate) struct Captures {
    live: adw::PreferencesGroup,
    picture: gtk4::Picture,
    progress: gtk4::Label,
    cursor: RefCell<WefaxCursor>,
    thumbnail: RefCell<Thumbnail>,
    recent: adw::PreferencesGroup,
    rows: gtk4::ListBox,
    publications: RefCell<Vec<u64>>,
}

impl Captures {
    pub(super) fn build(page: &adw::PreferencesPage) -> Self {
        let progress = gtk4::Label::builder().css_classes(["dim-label"]).build();
        let live = adw::PreferencesGroup::builder()
            .title("Live chart")
            .header_suffix(&progress)
            .visible(false)
            .build();
        let picture = gtk4::Picture::builder()
            .height_request(LIVE_PICTURE_HEIGHT)
            .content_fit(gtk4::ContentFit::Contain)
            .can_shrink(true)
            .build();
        let open = gtk4::Button::builder()
            .child(&picture)
            .action_name("app.wefax-open")
            .tooltip_text("Open the live WEFAX chart (Ctrl+Shift+F)")
            .build();
        open.update_property(&[gtk4::accessible::Property::Label(
            "Open the live WEFAX chart",
        )]);
        live.add(&open);
        page.add(&live);

        let recent = adw::PreferencesGroup::builder()
            .title("Recent captures")
            .visible(false)
            .build();
        let rows = gtk4::ListBox::builder()
            .selection_mode(gtk4::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        recent.add(&rows);
        page.add(&recent);
        Self {
            live,
            picture,
            progress,
            cursor: RefCell::default(),
            thumbnail: RefCell::default(),
            recent,
            rows,
            publications: RefCell::default(),
        }
    }

    pub(crate) fn refresh(&self, image: &WefaxImageHandle) {
        let Some((first, rows)) = image.rows_since(&mut self.cursor.borrow_mut()) else {
            if self.live.get_visible() && image.is_empty() {
                self.live.set_visible(false);
                self.picture.set_paintable(gdk::Paintable::NONE);
                self.thumbnail.replace(Thumbnail::default());
            }
            return;
        };
        let mut thumb = self.thumbnail.borrow_mut();
        if first == 0 {
            *thumb = Thumbnail::new(rows.width, LIVE_THUMBNAIL_MAX_WIDTH);
        }
        thumb.append(&rows);
        let (_, lines) = thumb.dimensions();
        let texture = thumb.texture(LIVE_THUMBNAIL_MAX_HEIGHT);
        drop(thumb);
        let unit = if lines == 1 { "line" } else { "lines" };
        self.progress.set_label(&format!("{lines} {unit}"));
        self.picture.set_paintable(texture.as_ref());
        self.live.set_visible(texture.is_some());
    }

    // A slow thumbnail may arrive after several newer PNGs. Keep the
    // sequence of each visible row in descending publication order.
    fn insert_publication(&self, sequence: u64) -> Option<i32> {
        let mut entries = self.publications.borrow_mut();
        let index = entries.partition_point(|&other| other > sequence);
        let position = i32::try_from(index).ok()?;
        if position >= MAX_RECENT {
            return None;
        }
        entries.insert(index, sequence);
        entries.truncate(MAX_RECENT as usize);
        Some(position)
    }

    fn record(
        &self,
        sequence: u64,
        path: &Path,
        thumb: &Thumbnail,
        overlay: &glib::WeakRef<adw::ToastOverlay>,
    ) {
        let Some(position) = self.insert_publication(sequence) else {
            return;
        };
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let (title, subtitle) = capture_labels(&name, thumb.dimensions());
        let row = adw::ActionRow::builder()
            .title(title)
            .use_markup(false)
            .title_lines(2)
            .subtitle(subtitle)
            .activatable(true)
            .tooltip_text(path.to_string_lossy())
            .build();
        if let Some(texture) = thumb.texture(HISTORY_THUMBNAIL_MAX_HEIGHT) {
            let icon = gtk4::Image::from_paintable(Some(&texture));
            icon.set_pixel_size(HISTORY_ICON_SIZE);
            row.add_prefix(&icon);
        }
        row.add_suffix(&gtk4::Image::from_icon_name("document-open-symbolic"));
        let file = gio::File::for_path(path);
        let overlay = overlay.clone();
        row.connect_activated(move |row| {
            let file = file.clone();
            let overlay = overlay.clone();
            let parent = row.root().and_downcast::<gtk4::Window>();
            glib::spawn_future_local(async move {
                if let Err(error) = open_chart(&file, parent.as_ref()).await
                    && let Some(overlay) = overlay.upgrade()
                {
                    overlay.add_toast(crate::viewer::plain_toast(&format!(
                        "Could not open chart. {error}"
                    )));
                }
            });
        });
        self.rows.insert(&row, position);
        if let Some(oldest) = self.rows.row_at_index(MAX_RECENT) {
            self.rows.remove(&oldest);
        }
        self.recent.set_visible(true);
    }
}

async fn open_chart(file: &gio::File, parent: Option<&gtk4::Window>) -> Result<(), glib::Error> {
    // Launchers can report success as soon as they start an external
    // viewer, even if the user has since moved or deleted the PNG.
    file.query_info_future(
        gio::FILE_ATTRIBUTE_STANDARD_TYPE,
        gio::FileQueryInfoFlags::NONE,
        glib::Priority::DEFAULT,
    )
    .await?;
    gtk4::FileLauncher::new(Some(file))
        .launch_future(parent)
        .await
}

#[cfg(test)]
mod tests;
