//! Screenshots: cropped and downscaled from a capture, encoded as PNG
//! (lossless, as flat UI and small text need), and hashed to tell whether
//! the screen changed.

use std::fmt;

use crate::computer::Capture;
use crate::frame::{PhysicalRect, Size};

/// A PNG the model is shown.
#[derive(Clone, PartialEq, Eq)]
pub struct Shot {
    pub size: Size,
    pub png: Vec<u8>,
}

impl fmt::Debug for Shot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Shot").field("size", &self.size).field("bytes", &self.png.len()).finish()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ImageError {
    #[error("a {width}x{height} capture holds {bytes} bytes, not 4 a pixel")]
    Size { width: u32, height: u32, bytes: usize },
    #[error("encoding the PNG: {0}")]
    Png(#[from] png::EncodingError),
}

fn check(capture: &Capture) -> Result<(), ImageError> {
    let want = capture.size.width as usize * capture.size.height as usize * 4;
    if capture.rgba.len() == want && want > 0 {
        Ok(())
    } else {
        Err(ImageError::Size { width: capture.size.width, height: capture.size.height, bytes: capture.rgba.len() })
    }
}

/// `region` of `capture`, averaged down to `out`: each output pixel is the
/// mean of the source pixels it covers, which keeps thin lines and text
/// legible where sampling would drop them.
pub fn resample(capture: &Capture, region: PhysicalRect, out: Size) -> Result<Vec<u8>, ImageError> {
    check(capture)?;
    let stride = capture.size.width as usize * 4;
    if region.width == out.width && region.height == out.height {
        let (x, w) = (region.x as usize * 4, region.width as usize * 4);
        return Ok((region.y..region.y + region.height)
            .flat_map(|y| {
                let row = y as usize * stride + x;
                &capture.rgba[row..row + w]
            })
            .copied()
            .collect());
    }
    let sx = f64::from(region.width) / f64::from(out.width);
    let sy = f64::from(region.height) / f64::from(out.height);
    let columns: Vec<(usize, usize)> = (0..out.width)
        .map(|ox| {
            let (x0, x1) = span(ox, sx, region.x, region.width);
            (x0 as usize * 4, x1 as usize * 4)
        })
        .collect();
    let mut rgba = Vec::with_capacity(out.width as usize * out.height as usize * 4);
    let mut sums = vec![[0u32; 4]; columns.len()];
    for oy in 0..out.height {
        let (y0, y1) = span(oy, sy, region.y, region.height);
        sums.iter_mut().for_each(|s| *s = [0; 4]);
        for y in y0..y1 {
            let row = &capture.rgba[y as usize * stride..(y as usize + 1) * stride];
            for (sum, &(x0, x1)) in sums.iter_mut().zip(&columns) {
                for px in row[x0..x1].as_chunks::<4>().0 {
                    for c in 0..4 {
                        sum[c] += u32::from(px[c]);
                    }
                }
            }
        }
        let rows = y1 - y0;
        for (sum, &(x0, x1)) in sums.iter().zip(&columns) {
            let n = rows * u32::try_from((x1 - x0) / 4).unwrap_or(1);
            rgba.extend(sum.map(|s| u8::try_from((s + n / 2) / n).unwrap_or(u8::MAX)));
        }
    }
    Ok(rgba)
}

/// The source pixels output pixel `o` covers along one axis: at least one.
#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "within the region, which is far below u32::MAX")]
fn span(o: u32, scale: f64, start: u32, len: u32) -> (u32, u32) {
    let a = ((f64::from(o) * scale).floor() as u32).min(len - 1);
    let b = ((f64::from(o + 1) * scale).ceil() as u32).clamp(a + 1, len);
    (start + a, start + b)
}

/// `region` of `capture` at `out`, as a PNG.
pub fn shot(capture: &Capture, region: PhysicalRect, out: Size) -> Result<Shot, ImageError> {
    let rgba = resample(capture, region, out)?;
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, out.width, out.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    // Screenshots are small and flat; speed matters more than bytes here.
    encoder.set_compression(png::Compression::Fast);
    encoder.write_header()?.write_image_data(&rgba)?;
    Ok(Shot { size: out, png })
}

pub fn whole(capture: &Capture) -> PhysicalRect {
    PhysicalRect { x: 0, y: 0, width: capture.size.width, height: capture.size.height }
}

/// A 64-bit difference hash: the capture averaged to 9x8 grey, one bit a
/// pixel for whether it's brighter than its right neighbour. Cheap, and
/// blind to the small changes a blinking caret or a clock makes.
/// Samples a cell of [`DHash`] takes along each axis.
const SAMPLES: u32 = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DHash(pub u64);

impl DHash {
    pub fn of(capture: &Capture) -> Result<Self, ImageError> {
        check(capture)?;
        let (w, h) = (capture.size.width, capture.size.height);
        let mut luma = [0u64; 72];
        for (i, cell) in luma.iter_mut().enumerate() {
            let (cx, cy) = (u32::try_from(i % 9).unwrap_or(0), u32::try_from(i / 9).unwrap_or(0));
            let (x0, x1) = (cx * w / 9, ((cx + 1) * w / 9).max(cx * w / 9 + 1).min(w));
            let (y0, y1) = (cy * h / 8, ((cy + 1) * h / 8).max(cy * h / 8 + 1).min(h));
            // A sparse grid of each cell is enough to tell screens apart,
            // and keeps settling cheap on large displays.
            let (sx, sy) = (((x1 - x0) / SAMPLES).max(1), ((y1 - y0) / SAMPLES).max(1));
            let (mut sum, mut n) = (0u64, 0u64);
            for y in (y0..y1).step_by(sy as usize) {
                for x in (x0..x1).step_by(sx as usize) {
                    let p = (y as usize * w as usize + x as usize) * 4;
                    let px = &capture.rgba[p..p + 3];
                    sum += 299 * u64::from(px[0]) + 587 * u64::from(px[1]) + 114 * u64::from(px[2]);
                    n += 1;
                }
            }
            *cell = sum / n.max(1);
        }
        let mut bits = 0u64;
        for row in luma.as_chunks::<9>().0 {
            for pair in row.windows(2) {
                bits = bits << 1 | u64::from(pair[0] > pair[1]);
            }
        }
        Ok(Self(bits))
    }

    pub const fn distance(self, other: DHash) -> u32 {
        (self.0 ^ other.0).count_ones()
    }

    /// Whether the two are the same screen, give or take `tolerance` bits.
    pub const fn same(self, other: DHash, tolerance: u32) -> bool {
        self.distance(other) <= tolerance
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A capture whose every pixel is `f(x, y)`.
    pub(crate) fn capture(size: Size, f: impl Fn(u32, u32) -> [u8; 4]) -> Capture {
        let mut rgba = Vec::new();
        for y in 0..size.height {
            for x in 0..size.width {
                rgba.extend(f(x, y));
            }
        }
        Capture { size, rgba }
    }

    #[test]
    fn resample_averages() {
        let c = capture(Size::new(4, 2), |x, _| if x % 2 == 0 { [0; 4] } else { [255; 4] });
        let out = resample(&c, whole(&c), Size::new(2, 1)).unwrap();
        assert_eq!(out, vec![128, 128, 128, 128, 128, 128, 128, 128]);
        let crop = PhysicalRect { x: 1, y: 0, width: 1, height: 2 };
        assert_eq!(resample(&c, crop, Size::new(1, 1)).unwrap(), vec![255; 4]);
    }

    #[test]
    fn png_round_trip() {
        let c = capture(Size::new(30, 20), |x, y| [x as u8, y as u8, 7, 255]);
        let s = shot(&c, whole(&c), Size::new(15, 10)).unwrap();
        assert_eq!(&s.png[1..4], b"PNG");
        let decoder = png::Decoder::new(std::io::Cursor::new(&s.png));
        let reader = decoder.read_info().unwrap();
        assert_eq!((reader.info().width, reader.info().height), (15, 10));
    }

    #[test]
    fn bad_capture() {
        let c = Capture { size: Size::new(2, 2), rgba: vec![0; 15] };
        assert!(matches!(shot(&c, whole(&c), Size::new(1, 1)), Err(ImageError::Size { .. })));
    }

    #[test]
    fn dhash_sees_changes_but_not_specks() {
        let size = Size::new(180, 160);
        let gradient = capture(size, |x, _| [(x % 256) as u8; 4]);
        let speck = capture(size, |x, y| if (x, y) == (90, 80) { [0; 4] } else { [(x % 256) as u8; 4] });
        let dialog =
            capture(size, |x, y| if (40..140).contains(&x) && (40..120).contains(&y) { [255; 4] } else { [(x % 256) as u8; 4] });
        let a = DHash::of(&gradient).unwrap();
        assert!(a.same(DHash::of(&speck).unwrap(), 2));
        assert!(!a.same(DHash::of(&dialog).unwrap(), 2));
    }
}
