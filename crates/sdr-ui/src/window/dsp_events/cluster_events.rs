//! Cluster status never changes the parked manual dial, VFO or demodulator.
use super::{DspEventCtx, sidebar};
use crate::messages::ClusterStatus;
use crate::sidebar::navigation_panel::format_frequency;
use crate::state::ScannerTarget;
use crate::window::scanner::clear_scanner_active_channel_ui;
use gtk4::prelude::*;
use libadwaita::prelude::*;

pub(super) fn handle(ctx: &DspEventCtx, event: ClusterStatus) {
    let panel = &ctx.scanner_panel;
    if !panel.master_switch.is_active() {
        return;
    }
    match event {
        ClusterStatus::Window {
            index,
            total,
            center_hz,
            dwell_only,
        } => {
            clear_owner(ctx);
            ctx.spectrum_handle.set_cluster_center(Some(center_hz));
            let center = format_frequency(center_hz);
            panel
                .window_row
                .set_subtitle(&format!("{} of {total} · {center}", index + 1));
            panel.window_row.set_visible(true);
            panel.state_row.set_subtitle(if dwell_only {
                "Dwell only · enable squelch to hear calls"
            } else {
                "Monitoring…"
            });
        }
        ClusterStatus::Owner(Some((key, bandwidth))) => show_owner(ctx, key, bandwidth),
        ClusterStatus::Owner(None) => {
            clear_owner(ctx);
            panel.state_row.set_subtitle("Monitoring…");
        }
        ClusterStatus::Sequential(reason) => {
            ctx.spectrum_handle.set_cluster_center(None);
            clear_owner(ctx);
            panel
                .window_row
                .set_subtitle(&format!("Using Sequential · {reason}"));
            panel.window_row.set_visible(true);
        }
        ClusterStatus::Stopped => panel.master_switch.set_active(false),
        ClusterStatus::Failed(reason) => {
            panel.master_switch.set_active(false);
            panel
                .window_row
                .set_subtitle(&format!("Cluster scan stopped · {reason}"));
            panel.window_row.set_visible(true);
        }
    }
}

fn clear_owner(ctx: &DspEventCtx) {
    clear_scanner_active_channel_ui(&ctx.scanner_panel, &ctx.state);
    ctx.spectrum_handle.clear_scanner_active_channel();
}

#[allow(
    clippy::cast_precision_loss,
    reason = "display frequencies are validated integer Hz"
)]
fn show_owner(ctx: &DspEventCtx, key: sdr_scanner::ChannelKey, bandwidth: f64) {
    let panel = &ctx.scanner_panel;
    let freq = sidebar::navigation_panel::format_frequency(key.frequency_hz);
    panel
        .active_channel_row
        .set_subtitle(&format!("{} — {freq}", key.name));
    panel.state_row.set_subtitle("Confirmed channel");
    ctx.spectrum_handle
        .set_scanner_active_channel(key.frequency_hz as f64, bandwidth);
    ctx.state
        .scanner_target
        .replace(Some(ScannerTarget::Tuned(key)));
    panel.lockout_row.set_visible(true);
}
