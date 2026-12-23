//! Start the scheduled save before the recorder queues its decoder reset.
use super::recorder::RecorderDeps;
use sdr_radio::lrpt_image::LrptImage;

pub(in crate::window) fn on_save_lrpt_pass(
    deps: &RecorderDeps,
    dir: std::path::PathBuf,
    stopped_image: Option<LrptImage>,
) {
    crate::lrpt_viewer::recording::finish(
        &deps.state,
        dir,
        deps.auto_record_composites_switch.is_active(),
        &deps.toast_overlay,
        stopped_image,
    );
}
