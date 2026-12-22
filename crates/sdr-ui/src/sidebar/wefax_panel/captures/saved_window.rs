//! Show a saved PNG separately from the live WEFAX decoder. The worker
//! reads, checks and decodes a single snapshot before GTK presents it.

use crate::wefax_viewer::{OpenChartError, PublishedChart};
use gtk4::{gdk, gio, glib};
use libadwaita as adw;
use libadwaita::prelude::*;

const WINDOW_WIDTH: i32 = 900;
const WINDOW_HEIGHT: i32 = 700;

pub(super) async fn open(
    published: PublishedChart,
    parent: Option<&gtk4::Window>,
) -> Result<(), OpenChartError> {
    let title = published
        .path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let texture = gio::spawn_blocking(move || {
        let png = glib::Bytes::from_owned(published.verified_png()?);
        gdk::Texture::from_bytes(&png).map_err(OpenChartError::Decode)
    })
    .await
    .map_err(|_| OpenChartError::Worker)??;
    if let Some(parent) = parent
        && parent.is_mapped()
    {
        let window = build(&title, &texture, parent);
        window.present();
    }
    Ok(())
}

pub(super) fn build(title: &str, texture: &gdk::Texture, parent: &gtk4::Window) -> adw::Window {
    let picture = gtk4::Picture::builder()
        .paintable(texture)
        .content_fit(gtk4::ContentFit::ScaleDown)
        .can_shrink(true)
        .alternative_text(title)
        .build();
    let scrolled = gtk4::ScrolledWindow::builder()
        .child(&picture)
        .hexpand(true)
        .vexpand(true)
        .build();
    let actual = gtk4::ToggleButton::with_label("Actual size");
    actual
        .bind_property("active", &picture, "can-shrink")
        .invert_boolean()
        .sync_create()
        .build();
    let header = adw::HeaderBar::new();
    header.pack_start(&actual);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&scrolled));
    let window = adw::Window::builder()
        .title(title)
        .transient_for(parent)
        .destroy_with_parent(true)
        .default_width(WINDOW_WIDTH)
        .default_height(WINDOW_HEIGHT)
        .content(&toolbar)
        .build();
    window.set_application(parent.application().as_ref());
    window
}
