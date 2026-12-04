//! The coordinate pipeline: from what a model says to where the OS puts the
//! pointer, and back. Each space has a type of its own so a point can't be
//! handed to the wrong stage.
//!
//! 1. The display is captured at its physical size, with its origin and DPI
//!    scale recorded ([`Display`]).
//! 2. It's downscaled to the model's canvas, never up ([`Frame::canvas`]).
//! 3. The model's grid (pixels, or a normalized grid) maps to the image it
//!    was shown, and a zoomed image's offset maps that back to the canvas
//!    ([`View`]).
//! 4. The canvas scales to physical pixels, then to the OS's units: logical
//!    points where the scale isn't 1 ([`Frame::to_os`]).

use serde::{Deserialize, Serialize};

/// The largest screenshot a model is shown by default (ADR 0161): below
/// every provider's limits, and half Claude's tokens against 1080p.
pub const DEFAULT_CANVAS: Size = Size { width: 1280, height: 800 };

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

impl Size {
    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }

    /// The largest size with this one's aspect that fits in `max`, never
    /// larger than this one.
    pub fn fit(self, max: Size) -> Size {
        if self.width <= max.width && self.height <= max.height {
            return self;
        }
        let ratio = f64::min(f64::from(max.width) / f64::from(self.width), f64::from(max.height) / f64::from(self.height));
        Size { width: scaled(self.width, ratio).clamp(1, max.width), height: scaled(self.height, ratio).clamp(1, max.height) }
    }

    fn contains(self, x: f64, y: f64) -> bool {
        (0.0..f64::from(self.width)).contains(&x) && (0.0..f64::from(self.height)).contains(&y)
    }
}

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "sizes are small and positive")]
fn scaled(n: u32, ratio: f64) -> u32 {
    (f64::from(n) * ratio).round() as u32
}

/// A pixel of the canvas: the full screenshot the model is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Point {
    pub x: u32,
    pub y: u32,
}

impl Point {
    pub const fn new(x: u32, y: u32) -> Self {
        Self { x, y }
    }

    pub fn distance(self, other: Point) -> f64 {
        (f64::from(self.x) - f64::from(other.x)).hypot(f64::from(self.y) - f64::from(other.y))
    }
}

/// A rectangle of canvas pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self { x, y, width, height }
    }

    pub const fn size(self) -> Size {
        Size::new(self.width, self.height)
    }
}

/// A point in the OS's input units: physical pixels on X11 and on Windows
/// with PerMonitorV2, logical points on macOS. Fractional where the scale
/// makes it so; the backend rounds as its API needs.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct OsPoint {
    pub x: f64,
    pub y: f64,
}

/// A rectangle of the display's physical pixels, as a capture holds them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhysicalRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// One display as its backend reports it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Display {
    /// Its size in physical pixels, as captured.
    pub physical: Size,
    /// Its top-left corner in OS units, for a display that isn't the first.
    pub origin: OsPoint,
    /// Physical pixels per OS unit: 1, or 1.5 or 2 on a scaled display
    /// whose OS speaks in logical points.
    pub scale: f64,
}

/// The coordinates a model speaks in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Grid {
    /// Pixels of the image it was shown.
    Pixels,
    /// `0..n` across each axis of the image, whatever its size: Gemini's
    /// and Qwen3-VL's 1000.
    Normalized(u32),
}

/// What the model's coordinates refer to: the full canvas, or a zoomed
/// image of part of it, as models that answer in the pixels of the last
/// image do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum View {
    #[default]
    Full,
    Zoom {
        /// The part of the canvas the image shows.
        region: Rect,
        /// The zoomed image's size.
        image: Size,
    },
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum FrameError {
    #[error("coordinate [{x}, {y}] is outside the {width}x{height} screenshot")]
    Outside { x: f64, y: f64, width: u32, height: u32 },
    #[error("coordinate [{x}, {y}] is off the 0-{last} grid")]
    OffGrid { x: f64, y: f64, last: u32 },
    #[error("region [{0}, {1}, {2}, {3}] is empty or outside the screenshot")]
    Region(f64, f64, f64, f64),
}

/// One display as a model sees it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    display: Display,
    canvas: Size,
    grid: Grid,
}

impl Frame {
    /// The frame of `display` for a model speaking `grid`, shown at most
    /// `max_canvas`.
    pub fn new(display: Display, max_canvas: Size, grid: Grid) -> Self {
        Self { display, canvas: display.physical.fit(max_canvas), grid }
    }

    pub const fn canvas(&self) -> Size {
        self.canvas
    }

    pub const fn grid(&self) -> Grid {
        self.grid
    }

    pub const fn display(&self) -> Display {
        self.display
    }

    /// The canvas pixel the model means by `(x, y)` in `view`. A normalized
    /// grid clamps to its last cell, since its documented range and its
    /// divisor disagree by one; pixels outside the image are an error, as
    /// they are natively.
    pub fn to_canvas(&self, x: f64, y: f64, view: View) -> Result<Point, FrameError> {
        let image = match view {
            View::Full => self.canvas,
            View::Zoom { image, .. } => image,
        };
        let (ix, iy) = match self.grid {
            Grid::Pixels => {
                if !image.contains(x, y) {
                    return Err(FrameError::Outside { x, y, width: image.width, height: image.height });
                }
                (x, y)
            }
            Grid::Normalized(n) => {
                if !(x.is_finite() && y.is_finite()) || x < 0.0 || y < 0.0 {
                    return Err(FrameError::OffGrid { x, y, last: n - 1 });
                }
                let n = f64::from(n);
                (x.min(n - 1.0) / n * f64::from(image.width), y.min(n - 1.0) / n * f64::from(image.height))
            }
        };
        let (cx, cy) = match view {
            View::Full => (ix, iy),
            View::Zoom { region, image } => (
                f64::from(region.x) + ix * f64::from(region.width) / f64::from(image.width),
                f64::from(region.y) + iy * f64::from(region.height) / f64::from(image.height),
            ),
        };
        Ok(self.clamp(cx, cy))
    }

    /// A rectangle the model gives as two corners, in `view`.
    pub fn region_to_canvas(&self, [x0, y0, x1, y1]: [f64; 4], view: View) -> Result<Rect, FrameError> {
        let wrong = || FrameError::Region(x0, y0, x1, y1);
        if x1 <= x0 || y1 <= y0 {
            return Err(wrong());
        }
        let a = self.to_canvas(x0, y0, view).map_err(|_| wrong())?;
        // The far corner is exclusive, so it may sit on the image's edge.
        let b = self.to_canvas((x1 - 1.0).max(x0), (y1 - 1.0).max(y0), view).map_err(|_| wrong())?;
        Ok(Rect::new(a.x, a.y, b.x - a.x + 1, b.y - a.y + 1))
    }

    /// Where the model's `p` is, in the model's grid for `view`: for
    /// answers such as the cursor's position.
    pub fn from_canvas(&self, p: Point, view: View) -> Option<(u32, u32)> {
        let (ix, iy, image) = match view {
            View::Full => (f64::from(p.x), f64::from(p.y), self.canvas),
            View::Zoom { region, image } => {
                if p.x < region.x || p.y < region.y || p.x >= region.x + region.width || p.y >= region.y + region.height {
                    return None;
                }
                (
                    f64::from(p.x - region.x) * f64::from(image.width) / f64::from(region.width),
                    f64::from(p.y - region.y) * f64::from(image.height) / f64::from(region.height),
                    image,
                )
            }
        };
        let (gx, gy) = match self.grid {
            Grid::Pixels => (ix, iy),
            Grid::Normalized(n) => (ix * f64::from(n) / f64::from(image.width), iy * f64::from(n) / f64::from(image.height)),
        };
        Some((floor(gx), floor(gy)))
    }

    /// The OS point at the centre of canvas pixel `p`.
    pub fn to_os(&self, p: Point) -> OsPoint {
        let (sx, sy) = self.ratio();
        let d = self.display;
        OsPoint { x: d.origin.x + (f64::from(p.x) + 0.5) * sx / d.scale, y: d.origin.y + (f64::from(p.y) + 0.5) * sy / d.scale }
    }

    /// The canvas pixel holding OS point `p`.
    pub fn from_os(&self, p: OsPoint) -> Point {
        let (sx, sy) = self.ratio();
        let d = self.display;
        self.clamp((p.x - d.origin.x) * d.scale / sx, (p.y - d.origin.y) * d.scale / sy)
    }

    /// The physical pixels canvas rectangle `r` covers, for a zoom that
    /// crops the capture at its full resolution.
    pub fn to_physical(&self, r: Rect) -> PhysicalRect {
        let (sx, sy) = self.ratio();
        let p = self.display.physical;
        let x0 = floor(f64::from(r.x) * sx).min(p.width - 1);
        let y0 = floor(f64::from(r.y) * sy).min(p.height - 1);
        let x1 = ceil(f64::from(r.x + r.width) * sx).clamp(x0 + 1, p.width);
        let y1 = ceil(f64::from(r.y + r.height) * sy).clamp(y0 + 1, p.height);
        PhysicalRect { x: x0, y: y0, width: x1 - x0, height: y1 - y0 }
    }

    /// Physical pixels per canvas pixel, on each axis.
    fn ratio(&self) -> (f64, f64) {
        (
            f64::from(self.display.physical.width) / f64::from(self.canvas.width),
            f64::from(self.display.physical.height) / f64::from(self.canvas.height),
        )
    }

    fn clamp(&self, x: f64, y: f64) -> Point {
        Point::new(floor(x).min(self.canvas.width - 1), floor(y).min(self.canvas.height - 1))
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped at zero, and screens are far below u32::MAX"
)]
fn floor(v: f64) -> u32 {
    v.max(0.0).floor() as u32
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped at zero, and screens are far below u32::MAX"
)]
fn ceil(v: f64) -> u32 {
    v.max(0.0).ceil() as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(width: u32, height: u32, scale: f64) -> Display {
        Display { physical: Size::new(width, height), origin: OsPoint { x: 0.0, y: 0.0 }, scale }
    }

    #[test]
    fn canvas_fits_without_upscaling() {
        assert_eq!(Size::new(2560, 1600).fit(DEFAULT_CANVAS), DEFAULT_CANVAS);
        assert_eq!(Size::new(1920, 1080).fit(DEFAULT_CANVAS), Size::new(1280, 720));
        assert_eq!(Size::new(1024, 768).fit(DEFAULT_CANVAS), Size::new(1024, 768));
        assert_eq!(Size::new(2880, 1800).fit(DEFAULT_CANVAS), DEFAULT_CANVAS);
    }

    /// A 1280x800 logical desktop at each scale: the canvas is the same,
    /// and canvas pixels land on the same logical point whatever the
    /// physical density.
    #[test]
    fn scales_one_one_and_a_half_and_two() {
        for scale in [1.0, 1.5, 2.0] {
            let d = display(scaled(1280, scale), scaled(800, scale), scale);
            let f = Frame::new(d, DEFAULT_CANVAS, Grid::Pixels);
            assert_eq!(f.canvas(), DEFAULT_CANVAS, "scale {scale}");
            let p = f.to_canvas(640.0, 400.0, View::Full).unwrap();
            assert_eq!(p, Point::new(640, 400));
            let os = f.to_os(p);
            assert!((os.x - 640.5).abs() < 1e-9 && (os.y - 400.5).abs() < 1e-9, "{scale}: {os:?}");
            assert_eq!(f.from_os(os), p, "scale {scale}");
            assert_eq!(f.to_os(Point::new(0, 0)), OsPoint { x: 0.5, y: 0.5 });
        }
    }

    /// The OS speaks physical pixels (scale 1) on a dense display bigger
    /// than the canvas: each canvas pixel spans more than one.
    #[test]
    fn downscaled_physical_display() {
        let f = Frame::new(display(2560, 1600, 1.0), DEFAULT_CANVAS, Grid::Pixels);
        assert_eq!(f.to_os(Point::new(100, 50)), OsPoint { x: 201.0, y: 101.0 });
        assert_eq!(f.from_os(OsPoint { x: 201.0, y: 101.0 }), Point::new(100, 50));
        let f = Frame::new(display(1920, 1200, 1.0), DEFAULT_CANVAS, Grid::Pixels);
        assert_eq!(f.to_os(Point::new(100, 50)), OsPoint { x: 150.75, y: 75.75 });
    }

    #[test]
    fn origin_of_a_second_display() {
        let mut d = display(2560, 1600, 2.0);
        d.origin = OsPoint { x: 1440.0, y: -200.0 };
        let f = Frame::new(d, DEFAULT_CANVAS, Grid::Pixels);
        assert_eq!(f.to_os(Point::new(0, 0)), OsPoint { x: 1440.5, y: -199.5 });
        assert_eq!(f.from_os(OsPoint { x: 1440.5, y: -199.5 }), Point::new(0, 0));
    }

    #[test]
    fn pixels_outside_the_image_are_refused() {
        let f = Frame::new(display(1280, 800, 1.0), DEFAULT_CANVAS, Grid::Pixels);
        assert!(f.to_canvas(1279.0, 799.0, View::Full).is_ok());
        assert_eq!(
            f.to_canvas(1280.0, 10.0, View::Full).unwrap_err().to_string(),
            "coordinate [1280, 10] is outside the 1280x800 screenshot"
        );
        assert!(f.to_canvas(-1.0, 10.0, View::Full).is_err());
        assert!(f.to_canvas(f64::NAN, 10.0, View::Full).is_err());
    }

    #[test]
    fn normalized_grid_divides_by_its_size_and_clamps() {
        for scale in [1.0, 1.5, 2.0] {
            let d = display(scaled(1440, scale), scaled(900, scale), scale);
            let f = Frame::new(d, DEFAULT_CANVAS, Grid::Normalized(1000));
            assert_eq!(f.canvas(), Size::new(1280, 800));
            assert_eq!(f.to_canvas(0.0, 0.0, View::Full).unwrap(), Point::new(0, 0));
            assert_eq!(f.to_canvas(500.0, 500.0, View::Full).unwrap(), Point::new(640, 400));
            assert_eq!(f.to_canvas(999.0, 999.0, View::Full).unwrap(), Point::new(1278, 799));
            assert_eq!(f.to_canvas(1000.0, 1000.0, View::Full).unwrap(), Point::new(1278, 799));
            assert!(f.to_canvas(-3.0, 0.0, View::Full).is_err());
            assert_eq!(f.from_canvas(Point::new(640, 400), View::Full), Some((500, 500)));
            // Gemini's sample, 450 and 120 on its 1440x900 screen, lands on
            // the same logical point.
            let os = f.to_os(f.to_canvas(450.0, 120.0, View::Full).unwrap());
            assert!((os.x - 648.0).abs() < 1.2 && (os.y - 108.0).abs() < 1.2, "{scale}: {os:?}");
        }
    }

    #[test]
    fn zoom_offsets_map_back_to_the_canvas() {
        for scale in [1.0, 1.5, 2.0] {
            let d = display(scaled(1280, scale), scaled(800, scale), scale);
            let f = Frame::new(d, DEFAULT_CANVAS, Grid::Pixels);
            // 320x200 at (600, 400), shown at 1280x800: four image pixels
            // per canvas pixel.
            let view = View::Zoom { region: Rect::new(600, 400, 320, 200), image: Size::new(1280, 800) };
            assert_eq!(f.to_canvas(0.0, 0.0, view).unwrap(), Point::new(600, 400));
            assert_eq!(f.to_canvas(640.0, 400.0, view).unwrap(), Point::new(760, 500));
            assert_eq!(f.to_canvas(1279.0, 799.0, view).unwrap(), Point::new(919, 599));
            assert!(f.to_canvas(1280.0, 0.0, view).is_err());
            assert_eq!(f.from_canvas(Point::new(760, 500), view), Some((640, 400)));
            assert_eq!(f.from_canvas(Point::new(10, 10), view), None);
            let os = f.to_os(Point::new(760, 500));
            assert!((os.x - 760.5).abs() < 1e-9, "{scale}: {os:?}");

            let n = Frame::new(d, DEFAULT_CANVAS, Grid::Normalized(1000));
            assert_eq!(n.to_canvas(500.0, 500.0, view).unwrap(), Point::new(760, 500));
        }
    }

    #[test]
    fn regions_and_their_physical_crop() {
        for (scale, physical) in [(1.0, (1280, 800)), (1.5, (1920, 1200)), (2.0, (2560, 1600))] {
            let d = display(physical.0, physical.1, scale);
            let f = Frame::new(d, DEFAULT_CANVAS, Grid::Pixels);
            let r = f.region_to_canvas([100.0, 200.0, 400.0, 350.0], View::Full).unwrap();
            assert_eq!(r, Rect::new(100, 200, 300, 150));
            let p = f.to_physical(r);
            assert_eq!(
                (p.x, p.y, p.width, p.height),
                (scaled(100, scale), scaled(200, scale), scaled(300, scale), scaled(150, scale))
            );
            let whole = f.region_to_canvas([0.0, 0.0, 1280.0, 800.0], View::Full).unwrap();
            assert_eq!(whole, Rect::new(0, 0, 1280, 800));
        }
        let f = Frame::new(display(1280, 800, 1.0), DEFAULT_CANVAS, Grid::Pixels);
        assert!(f.region_to_canvas([10.0, 10.0, 10.0, 20.0], View::Full).is_err());
        assert!(f.region_to_canvas([10.0, 10.0, 2000.0, 20.0], View::Full).is_err());
    }
}
