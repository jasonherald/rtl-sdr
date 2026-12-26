//! Shared errors for the live image viewers and PNG export paths.
//! Rendering and APT image processing use Cairo. Raw LRPT and SSTV
//! buffers use the checked PNG encoder from `sdr_lrpt`.
//!
//! ## How to construct a Cairo error
//!
//! Cairo's `cairo::Error` is the common case — many ops can
//! return it (`paint`, `save`, `restore`, `set_source_surface`,
//! `fill`, `ImageSurface::create`, `Context::new`, …).
//! Identify the failing op as a `&'static str` so the
//! `Display` output points the reader at the call site:
//!
//! ```ignore
//! cr.paint().map_err(|e| ViewerError::Cairo {
//!     op: "background paint",
//!     source: e,
//! })?;
//! ```

use sdr_lrpt::image::{PngExportError, PngImage};
use std::path::{Path, PathBuf};

use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;

/// Errors returned by the image viewers' renderer
/// and PNG-export paths. Constructed at the failing call site
/// so the `Display` output identifies which step failed.
///
/// Marked `#[non_exhaustive]` because the module docs explicitly
/// say new variants land here as either viewer needs them — a
/// future addition would otherwise break exhaustive matches in
/// downstream callers. Per CR on PR #550.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ViewerError {
    /// A Cairo drawing or surface operation failed. `op` names
    /// the failing call (`"paint"`, `"save"`, `"restore"`,
    /// `"set_source_surface"`, `"fill"`, `"export surface"`,
    /// `"export context"`, etc.) so callers and the user-facing
    /// toast can both show the failure site without parsing
    /// stringly-typed messages.
    #[error("Cairo {op} failed: {source}")]
    Cairo {
        /// Identifier of the failing Cairo operation.
        op: &'static str,
        /// Underlying Cairo error.
        #[source]
        source: cairo::Error,
    },

    /// PNG encoder failure — Cairo's [`cairo::IoError`] from
    /// `surface.write_to_png(...)`. Distinct from
    /// [`Self::Io`] because Cairo's PNG IO has its own error
    /// type that wraps both Cairo state errors and `std::io`
    /// errors internally.
    #[error("PNG encoder failed: {0}")]
    PngEncode(#[from] cairo::IoError),

    /// Raw image encoding failed, including writing the final PNG bytes.
    #[error("PNG encoder failed: {0}")]
    ImageEncode(#[source] PngExportError),

    /// Filesystem operation failed — `std::fs::File::create`
    /// or `std::fs::create_dir_all`. `op` identifies which.
    /// Includes the failing path so the user-facing toast can
    /// show what the export was targeting.
    #[error("filesystem {op} failed for {path:?}: {source}")]
    Io {
        /// Identifier of the failing filesystem operation
        /// (`"create_dir_all"`, `"file create"`, ...).
        op: &'static str,
        /// Path the failing operation was acting on.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Cairo refused to lend the surface's backing data
    /// (`ImageSurface::data()` returned `BorrowError`). Rare
    /// in practice — usually means another borrow is live;
    /// reported separately so the failure mode is greppable.
    #[error("Cairo surface-data lock failed: {0}")]
    SurfaceDataLock(#[from] cairo::BorrowError),

    /// Surface stride couldn't be converted to `usize`. Cairo
    /// returns an `i32` stride; structurally it should always
    /// be non-negative for ARGB32 surfaces but the conversion
    /// is fallible so we surface the failure rather than
    /// `as`-cast.
    #[error("invalid surface stride: {0}")]
    InvalidStride(#[from] std::num::TryFromIntError),

    /// Caller-supplied pixel buffer doesn't match the declared
    /// `width × height`. Carries a description rather than the
    /// raw mismatched lengths because the formatting varies by
    /// caller (greyscale tiles, ARGB32 surfaces, etc.).
    #[error("invalid pixel buffer: {0}")]
    InvalidBuffer(String),

    /// Export requested but the renderer has no active channel
    /// selected (e.g. the LRPT viewer dropdown hasn't picked
    /// one yet). Distinct from [`Self::EmptyChannel`] —
    /// nothing to even point at.
    #[error("no active channel selected for export")]
    NoActiveChannel,

    /// Active channel exists but has no decoded scan lines
    /// yet. `apid` is `Some` for LRPT (per-APID error message),
    /// `None` for APT (single-image protocol). The custom
    /// `Display` formatting elides the parenthetical when
    /// `apid` is `None`.
    #[error(
        "active channel has no data to export{}",
        apid.map_or_default(|a| format!(" (APID {a})"))
    )]
    EmptyChannel {
        /// CCSDS APID (the per-channel identifier) for LRPT
        /// exports; `None` for APT (single-image protocol with
        /// no APID concept).
        apid: Option<u16>,
    },

    /// Composite mode is active but the cached composite
    /// surface isn't built — one or more source APIDs are
    /// missing or empty, or the last build failed. Distinct
    /// from [`Self::EmptyChannel`] so the toast can name the
    /// recipe rather than an APID. Per CR round 4 on PR #575:
    /// previously the renderer/export silently fell back to the
    /// per-APID surface here, but the dropdown still says
    /// "Composite — ..." — that's misleading. Surfacing the
    /// pending state explicitly keeps the UI honest.
    #[error("composite \"{recipe_name}\" has no data to export yet")]
    EmptyComposite {
        /// Display name of the active composite recipe
        /// (e.g. "Natural colour (123)"). `&'static str`
        /// because all current recipes come from the static
        /// `COMPOSITE_CATALOG`.
        recipe_name: &'static str,
    },

    /// Export dimension exceeds the PNG or Cairo limit.
    /// `dim` identifies which axis (`"width"`, `"height"`,
    /// `"width × height"` for the multiply-overflow case).
    #[error("export dimension {dim} = {value} exceeds i32::MAX")]
    DimensionTooLarge {
        /// Axis identifier.
        dim: &'static str,
        /// The over-large value.
        value: usize,
    },

    /// Caller passed a zero-sized export (width or height = 0).
    /// Reported separately because Cairo's zero-size error is
    /// distinct from a generic `InvalidBuffer` mismatch and is
    /// easy to match on for the "nothing to export yet" UX.
    #[error("export size is zero (width × height = 0)")]
    ZeroSized,
}

impl From<PngExportError> for ViewerError {
    fn from(error: PngExportError) -> Self {
        match error {
            PngExportError::EmptyChannel => Self::EmptyChannel { apid: None },
            PngExportError::ZeroSized => Self::ZeroSized,
            PngExportError::DimensionTooLarge { dim, value } => {
                Self::DimensionTooLarge { dim, value }
            }
            PngExportError::BufferSizeMismatch => Self::InvalidBuffer(error.to_string()),
            PngExportError::Save(_) | PngExportError::CompositeUnavailable => {
                Self::ImageEncode(error)
            }
        }
    }
}

/// The input has passed shape checks before we can truncate a destination.
pub(crate) fn save_png(path: &Path, image: &PngImage<'_>) -> Result<(), ViewerError> {
    image.write_to(create_png(path)?)?;
    Ok(())
}

/// Both raw pixel exports and cached Cairo surfaces support a fresh directory.
pub(crate) fn create_png(path: &Path) -> Result<std::fs::File, ViewerError> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|source| ViewerError::Io {
            op: "create_dir_all",
            path: parent.to_path_buf(),
            source,
        })?;
    }
    std::fs::File::create(path).map_err(|source| ViewerError::Io {
        op: "file create",
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn empty_channel_with_apid_renders_apid_in_message() {
        let err = ViewerError::EmptyChannel { apid: Some(64) };
        let msg = format!("{err}");
        assert!(msg.contains("APID 64"), "got {msg}");
        assert!(msg.contains("no data to export"), "got {msg}");
    }

    #[test]
    fn empty_channel_without_apid_skips_parenthetical() {
        let err = ViewerError::EmptyChannel { apid: None };
        let msg = format!("{err}");
        assert!(!msg.contains("APID"), "got {msg}");
        assert!(msg.contains("no data to export"), "got {msg}");
    }

    #[test]
    fn cairo_error_display_includes_op_identifier() {
        // Pins the user-facing `Display` contract — the `op`
        // identifier must surface in the `#[error(...)]` string
        // so toasts and log lines name the failing call site.
        // `Debug` is too lenient (always prints field names
        // verbatim) and would mask a future `#[error(...)]`
        // regression. Per CR on PR #550.
        let msg = format!(
            "{}",
            ViewerError::Cairo {
                op: "test paint",
                source: cairo::Error::NoMemory,
            }
        );
        assert!(msg.contains("test paint"), "got {msg}");
    }

    #[test]
    fn no_active_channel_message_is_stable() {
        let err = ViewerError::NoActiveChannel;
        assert_eq!(format!("{err}"), "no active channel selected for export");
    }

    #[test]
    fn dimension_too_large_includes_axis_and_value() {
        let err = ViewerError::DimensionTooLarge {
            dim: "width",
            value: 3_000_000_000,
        };
        let msg = format!("{err}");
        assert!(msg.contains("width"));
        assert!(msg.contains("3000000000"));
    }
}

/// Escape a toast title for `adw::Toast`, whose titles are Pango
/// markup: an unescaped `<` or `&` in a DSP error or a file name made
/// the toast blank with a GTK warning (#771).
pub fn toast_title(text: &str) -> String {
    glib::markup_escape_text(text).to_string()
}

/// A plain-text toast. Every toast built from runtime text goes through
/// here so the escaping can't be forgotten at a call site.
pub fn plain_toast(text: &str) -> adw::Toast {
    adw::Toast::new(&toast_title(text))
}

/// Show `toast` on a viewer window whose content is an `adw::ToastOverlay`.
///
/// The overlay was installed with `adw::Window::set_content`, so it is
/// `content()`; `gtk::Window::child()` returns libadwaita's internal
/// wrapper and the downcast silently failed — no toast ever showed (#765).
pub fn show_toast_in(window: &adw::Window, toast: adw::Toast) {
    use adw::prelude::AdwWindowExt;
    if let Some(overlay) = window
        .content()
        .and_then(|c| c.downcast::<adw::ToastOverlay>().ok())
    {
        overlay.add_toast(toast);
    } else {
        tracing::warn!("viewer toast dropped: window content is not a ToastOverlay");
    }
}

#[cfg(test)]
mod toast_title_tests {
    use super::toast_title;

    /// #771 — `adw::Toast` titles are Pango markup; an unescaped `<` or
    /// `&` in a DSP error or a file name produced a blank toast and a
    /// GTK warning.
    #[test]
    fn toast_title_escapes_markup() {
        let title = toast_title("IQ record failed: <disk full> & more");
        assert_eq!(title, "IQ record failed: &lt;disk full&gt; &amp; more");
    }

    /// The viewers' export toasts interpolate a file path — `&` in a
    /// home-directory segment must survive as text.
    #[test]
    fn toast_title_escapes_a_path_with_an_ampersand() {
        assert_eq!(
            toast_title("Saved /home/r&d/sdr-recordings/apt.png"),
            "Saved /home/r&amp;d/sdr-recordings/apt.png"
        );
    }

    #[test]
    fn toast_title_passes_plain_text_through() {
        assert_eq!(
            toast_title("Audio recording saved"),
            "Audio recording saved"
        );
    }
}
