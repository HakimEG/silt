//! The screen's geometry and pixels: Quartz speaks in points from the main
//! display's top-left corner, its captures in pixels, and a Retina display
//! has two or more pixels to the point.

use silt_computer::host::Stacked;
use silt_computer::{Display, OsPoint, OsRect, Size};

/// A display from its bounds in global points and its mode's size in
/// pixels.
pub fn display(bounds: OsRect, pixels: Size) -> Display {
    let scale = if bounds.width > 0.0 { f64::from(pixels.width) / bounds.width } else { 1.0 };
    Display { physical: pixels, origin: OsPoint { x: bounds.x, y: bounds.y }, scale }
}

/// A window's bounds in the capture's pixels, from its bounds in global
/// points, as [`silt_computer::host::black_out`] takes them.
pub fn in_pixels(bounds: OsRect, display: &Display) -> OsRect {
    OsRect {
        x: (bounds.x - display.origin.x) * display.scale,
        y: (bounds.y - display.origin.y) * display.scale,
        width: bounds.width * display.scale,
        height: bounds.height * display.scale,
    }
}

/// A window stack in points as one in the capture's pixels.
pub fn stack_in_pixels(stack: &[Stacked], display: &Display) -> Vec<Stacked> {
    stack.iter().map(|window| Stacked { app: window.app.clone(), bounds: in_pixels(window.bounds, display) }).collect()
}

/// Rows of 32-bit BGRA, each `stride` bytes, as RGBA with no padding.
/// `None` when the buffer is shorter than its size says.
pub fn bgra_to_rgba(bgra: &[u8], size: Size, stride: usize) -> Option<Vec<u8>> {
    let (width, height) = (size.width as usize, size.height as usize);
    if stride < width * 4 || bgra.len() < stride * height.saturating_sub(1) + width * 4 {
        return None;
    }
    let mut rgba = Vec::with_capacity(width * height * 4);
    for row in 0..height {
        let pixels = &bgra[row * stride..row * stride + width * 4];
        for [b, g, r, _] in pixels.as_chunks::<4>().0 {
            rgba.extend_from_slice(&[*r, *g, *b, u8::MAX]);
        }
    }
    Some(rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retina_display_has_two_pixels_to_the_point() {
        let retina = display(OsRect { x: 0.0, y: 0.0, width: 1512.0, height: 982.0 }, Size::new(3024, 1964));
        assert!((retina.scale - 2.0).abs() < f64::EPSILON);
        let window = OsRect { x: 100.0, y: 50.5, width: 300.0, height: 200.0 };
        assert_eq!(in_pixels(window, &retina), OsRect { x: 200.0, y: 101.0, width: 600.0, height: 400.0 });
        let second = display(OsRect { x: -1920.0, y: 0.0, width: 1920.0, height: 1080.0 }, Size::new(1920, 1080));
        let there = OsRect { x: -1900.0, y: 10.0, width: 10.0, height: 10.0 };
        assert_eq!(in_pixels(there, &second).x, 20.0, "from the display's own corner");
    }

    #[test]
    fn bgra_rows_become_rgba_without_their_padding() {
        let stride = 12;
        let mut bgra = vec![0u8; stride * 2];
        bgra[..8].copy_from_slice(&[1, 2, 3, 0, 4, 5, 6, 0]);
        bgra[12..20].copy_from_slice(&[7, 8, 9, 0, 10, 11, 12, 0]);
        let rgba = bgra_to_rgba(&bgra, Size::new(2, 2), stride).expect("fits");
        assert_eq!(rgba, [3, 2, 1, 255, 6, 5, 4, 255, 9, 8, 7, 255, 12, 11, 10, 255]);
        assert_eq!(bgra_to_rgba(&bgra[..19], Size::new(2, 2), stride), None);
        assert_eq!(bgra_to_rgba(&bgra, Size::new(4, 2), stride), None, "a row wider than its stride");
    }
}
