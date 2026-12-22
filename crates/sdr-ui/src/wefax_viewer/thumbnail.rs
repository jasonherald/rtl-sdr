//! Box-filter the incoming scan lines incrementally. Keep a single row
//! of partial sums so a new line never requires re-reading earlier rows.

use super::WefaxSnapshot;
use gtk4::{gdk, gdk_pixbuf, glib};

#[derive(Default)]
pub(crate) struct Thumbnail {
    width: usize,
    step: usize,
    lines: usize,
    sums: Vec<u64>,
    rgb: Vec<u8>,
}

impl Thumbnail {
    pub(crate) fn new(width: u32, max_width: usize) -> Self {
        let width = width as usize;
        let step = width.div_ceil(max_width.max(1)).max(1);
        Self {
            width,
            step,
            sums: vec![0; width.div_ceil(step)],
            ..Self::default()
        }
    }

    pub(crate) fn append(&mut self, rows: &WefaxSnapshot) {
        if self.width == 0 || self.width != rows.width as usize {
            return;
        }
        for row in rows.pixels.chunks_exact(self.width) {
            let count = self.lines % self.step + 1;
            if count == 1 {
                self.sums.fill(0);
                self.rgb.resize(self.rgb.len() + 3 * self.sums.len(), 0);
            }
            let start = self.rgb.len() - 3 * self.sums.len();
            let (pixels, _) = self.rgb[start..].as_chunks_mut::<3>();
            for ((sum, block), pixel) in self.sums.iter_mut().zip(row.chunks(self.step)).zip(pixels)
            {
                *sum += block.iter().copied().map(u64::from).sum::<u64>();
                let average = *sum / (block.len() * count) as u64;
                pixel.fill(u8::try_from(average).unwrap_or(u8::MAX));
            }
            self.lines += 1;
        }
    }

    pub(crate) fn dimensions(&self) -> (usize, usize) {
        (self.width, self.lines)
    }

    /// Keep the natural widget size small even for long, narrow charts.
    pub(crate) fn texture(&self, max_height: i32) -> Option<gdk::Texture> {
        if self.rgb.is_empty() {
            return None;
        }
        let width = i32::try_from(self.sums.len()).ok()?;
        let height = i32::try_from(self.lines.div_ceil(self.step)).ok()?;
        let pixbuf = gdk_pixbuf::Pixbuf::from_bytes(
            &glib::Bytes::from(&self.rgb),
            gdk_pixbuf::Colorspace::Rgb,
            false,
            8,
            width,
            height,
            width.checked_mul(3)?,
        );
        let scaled = if height > max_height {
            let target = (width * max_height / height).max(1);
            pixbuf.scale_simple(target, max_height, gdk_pixbuf::InterpType::Bilinear)?
        } else {
            pixbuf
        };
        Some(gdk::Texture::for_pixbuf(&scaled))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_and_mismatched_widths_leave_the_thumbnail_empty() {
        let line = WefaxSnapshot {
            width: 2,
            height: 1,
            pixels: vec![10, 20],
        };
        for width in [0, 3] {
            let mut thumb = Thumbnail::new(width, 2);
            thumb.append(&line);
            assert_eq!(thumb.dimensions().1, 0);
            assert!(thumb.texture(2).is_none());
        }
    }

    #[gtk4::test]
    #[cfg_attr(
        not(feature = "gtk-tests"),
        ignore = "requires a GTK display and sdr-ui/gtk-tests"
    )]
    fn tall_chart_texture_is_bounded_without_losing_source_dimensions() {
        use gtk4::prelude::TextureExt;
        let mut thumb = Thumbnail::new(4, 4);
        thumb.append(&WefaxSnapshot {
            width: 4,
            height: 16,
            pixels: vec![100; 64],
        });
        let scaled = thumb.texture(8).expect("scaled chart");
        assert_eq!((scaled.width(), scaled.height()), (2, 8));
        let narrow = thumb.texture(2).expect("at least one pixel wide");
        assert_eq!((narrow.width(), narrow.height()), (1, 2));
        assert_eq!(thumb.dimensions(), (4, 16));
    }

    #[test]
    fn partial_blocks_match_a_single_pass_including_the_right_edge() {
        let mut thumb = Thumbnail::new(3, 2);
        let line = |v: &[u8]| WefaxSnapshot {
            width: 3,
            height: 1,
            pixels: v.to_vec(),
        };
        thumb.append(&line(&[0, 100, 240]));
        assert_eq!(thumb.rgb, [50, 50, 50, 240, 240, 240]);
        thumb.append(&line(&[100, 200, 0]));
        thumb.append(&line(&[2, 4, 6]));
        assert_eq!(thumb.rgb, [100, 100, 100, 120, 120, 120, 3, 3, 3, 6, 6, 6]);
        let mut whole = Thumbnail::new(3, 2);
        whole.append(&WefaxSnapshot {
            width: 3,
            height: 3,
            pixels: vec![0, 100, 240, 100, 200, 0, 2, 4, 6],
        });
        assert_eq!(thumb.rgb, whole.rgb);
    }
}
