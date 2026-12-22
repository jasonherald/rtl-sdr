//! Report disk errors independently of receiver ownership. The toast
//! keeps the decoded pixels available for retry after a retune.

use super::{adw, glib, plain_toast};
use crate::wefax_viewer::ChartSaves;
use std::sync::Arc;

pub(in crate::window) type Outcome = Result<std::path::PathBuf, crate::viewer::ViewerError>;
pub(in crate::window) type Chart = Arc<sdr_radio::wefax_image::WefaxSnapshot>;

pub(super) fn report(
    overlay: &glib::WeakRef<adw::ToastOverlay>,
    saves: &ChartSaves,
    chart: Chart,
    result: Outcome,
) {
    match result {
        Ok(path) => {
            tracing::info!(
                ?path,
                width = chart.width,
                height = chart.height,
                "WEFAX chart auto-saved"
            );
        }
        Err(error) => {
            tracing::warn!(%error, "WEFAX auto-save failed");
            if let Some(display) = overlay.upgrade() {
                let toast = retry_toast(overlay, saves, chart);
                saves.replace_retry(&toast);
                display.add_toast(toast);
            }
        }
    }
}

fn retry_toast(
    overlay: &glib::WeakRef<adw::ToastOverlay>,
    saves: &ChartSaves,
    chart: Chart,
) -> adw::Toast {
    let toast = plain_toast("WEFAX chart decoded but not saved. Check the output folder.");
    toast.set_button_label(Some("Retry save"));
    toast.set_timeout(0);
    let overlay = overlay.clone();
    let saves = saves.clone();
    let pending = std::cell::RefCell::new(Some(chart));
    toast.connect_button_clicked(move |_| {
        let Some(chart) = pending.take() else {
            return;
        };
        let overlay = overlay.clone();
        let retry = saves.clone();
        saves.save(Arc::clone(&chart), move |result| {
            if result.is_ok()
                && let Some(display) = overlay.upgrade()
            {
                display.add_toast(plain_toast("WEFAX chart saved"));
            }
            report(&overlay, &retry, chart, result);
        });
    });
    toast
}
