#![allow(clippy::unwrap_used)]
use super::*;
use crate::lrpt_viewer::{COMPOSITE_CATALOG, LrptImageView};
use sdr_lrpt::image::MCU_SIDE;

const CORRECTED: u8 = 99;
const APPENDED: u8 = 33;

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_lrpt_stale_correction_repaints_surface_and_invalidates_composite() {
    libadwaita::init().unwrap();
    let image = LrptImage::new();
    let view = LrptImageView::new(image.clone());
    let recipe = COMPOSITE_CATALOG[0];
    for id in [recipe.r_apid, recipe.g_apid, recipe.b_apid] {
        for _ in 0..MCU_SIDE {
            image.push_line(id, &[TEST_PIXEL; IMAGE_WIDTH]);
        }
    }
    view.drain_new_lines();
    assert!(view.set_composite(recipe));
    assert_eq!(view.cached_composite_min_height(), Some(MCU_SIDE));
    view.set_paused(true);
    let group = vec![CORRECTED; MCU_SIDE * IMAGE_WIDTH];
    image.correct_last_group(APID_TEST, &group);
    image.correct_last_group(APID_TEST, &group);
    assert_eq!(image.corrections(), 1);
    view.drain_new_lines();
    assert_eq!(view.cached_composite_min_height(), None);
    view.set_paused(false);
    view.drain_new_lines();
    assert_eq!(view.active_composite(), Some(recipe));
    assert_eq!(view.cached_composite_min_height(), None);
    assert!(view.set_active_apid(APID_TEST));
    let (dir, path) = crate::test_util::test_output_path("lrpt-corrected.png");
    view.export_png(&path).unwrap();
    let mut file = std::fs::File::open(path).unwrap();
    let mut png = gtk4::cairo::ImageSurface::create_from_png(&mut file).unwrap();
    assert_eq!(usize::try_from(png.height()).unwrap(), MCU_SIDE);
    assert_eq!(
        u32::from_ne_bytes(png.data().unwrap()[..4].try_into().unwrap()) & 0xff,
        u32::from(CORRECTED)
    );
    view.shutdown();
    drop(dir);
}

#[gtk4::test]
#[cfg_attr(
    not(feature = "gtk-tests"),
    ignore = "requires a GTK display and sdr-ui/gtk-tests"
)]
fn gtk_lrpt_synchronous_png_reads_corrections_before_repaint() {
    libadwaita::init().unwrap();
    let image = LrptImage::new();
    let view = LrptImageView::new(image.clone());
    let recipe = COMPOSITE_CATALOG[0];
    for id in [recipe.r_apid, recipe.g_apid, recipe.b_apid] {
        for _ in 0..MCU_SIDE {
            image.push_line(id, &[TEST_PIXEL; IMAGE_WIDTH]);
        }
    }
    view.drain_new_lines();
    assert!(view.set_composite(recipe));
    view.set_paused(true);
    for id in [recipe.r_apid, recipe.g_apid, recipe.b_apid] {
        image.correct_last_group(id, &vec![CORRECTED; MCU_SIDE * IMAGE_WIDTH]);
        for _ in 0..MCU_SIDE {
            image.push_line(id, &[APPENDED; IMAGE_WIDTH]);
        }
    }
    let (_dir, path) = crate::test_util::test_output_path("lrpt-current.png");
    view.export_png(&path).unwrap();
    assert_eq!(view.cached_composite_min_height(), None);
    let mut file = std::fs::File::open(path).unwrap();
    let mut png = gtk4::cairo::ImageSurface::create_from_png(&mut file).unwrap();
    assert_eq!(usize::try_from(png.height()).unwrap(), 2 * MCU_SIDE);
    let stride = usize::try_from(png.stride()).unwrap();
    let pixels = png.data().unwrap();
    for (row, expected) in [(0, CORRECTED), (MCU_SIDE, APPENDED)] {
        let start = row * stride;
        let pixel = u32::from_ne_bytes(pixels[start..start + 4].try_into().unwrap());
        assert_eq!(pixel & 0x00ff_ffff, 0x0001_0101 * u32::from(expected));
    }
    view.shutdown();
}
