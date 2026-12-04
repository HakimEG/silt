//! The shared windows as one screen. A Wayland compositor tells a client
//! nothing of where windows are, so each window the person shared is a
//! tile, laid left to right with a black gap between, and the agent's
//! screen is the tiles: nothing else on the desktop is in it.

use silt_computer::{Capture, OsPoint, Size};

/// The black between two tiles, in pixels.
pub const GAP: u32 = 16;

/// Where a window's picture sits in its stream's whole frame, which is
/// what the EIS region a pointer moves in covers: a compositor may cast a
/// window in a bigger frame and crop it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub size: Size,
    pub x: u32,
    pub y: u32,
    pub frame: Size,
}

impl Placement {
    /// `hit`, a fraction of the tile, as a fraction of the whole frame.
    pub fn in_frame(&self, hit: Hit) -> (f64, f64) {
        let along = |at: u32, length: u32, fraction: f64, whole: u32| {
            (f64::from(at) + fraction * f64::from(length)) / f64::from(whole.max(1))
        };
        (along(self.x, self.size.width, hit.x, self.frame.width), along(self.y, self.size.height, hit.y, self.frame.height))
    }
}

/// One shared window's latest picture, at its physical size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tile {
    pub placement: Placement,
    pub rgba: Vec<u8>,
}

/// Where a point of the screen lands: in which tile, at what fraction of
/// its width and height, so the caller scales it to the stream's own units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hit {
    pub tile: usize,
    pub x: f64,
    pub y: f64,
}

/// The screen's size for tiles of `sizes`.
pub fn screen(sizes: &[Size]) -> Size {
    let gaps = GAP * u32::try_from(sizes.len().saturating_sub(1)).unwrap_or(u32::MAX);
    Size {
        width: sizes.iter().map(|size| size.width).sum::<u32>().saturating_add(gaps).max(1),
        height: sizes.iter().map(|size| size.height).max().unwrap_or(1).max(1),
    }
}

/// The left edge of each tile.
fn lefts(sizes: &[Size]) -> impl Iterator<Item = u32> + '_ {
    sizes.iter().scan(0u32, |left, size| {
        let at = *left;
        *left = left.saturating_add(size.width).saturating_add(GAP);
        Some(at)
    })
}

/// The tile under `at`, or none in a gap, below a short tile or outside.
pub fn hit(sizes: &[Size], at: OsPoint) -> Option<Hit> {
    lefts(sizes).zip(sizes).enumerate().find_map(|(tile, (left, size))| {
        let x = at.x - f64::from(left);
        let inside = x >= 0.0 && at.y >= 0.0 && x < f64::from(size.width) && at.y < f64::from(size.height);
        inside.then(|| Hit { tile, x: x / f64::from(size.width), y: at.y / f64::from(size.height) })
    })
}

/// The tiles drawn side by side on black.
pub fn compose(tiles: &[Tile]) -> Capture {
    let sizes: Vec<Size> = tiles.iter().map(|tile| tile.placement.size).collect();
    let size = screen(&sizes);
    let width = size.width as usize;
    let mut rgba = [0, 0, 0, u8::MAX].repeat(width * size.height as usize);
    for (tile, left) in tiles.iter().zip(lefts(&sizes)) {
        let row = tile.placement.size.width as usize * 4;
        for (y, line) in tile.rgba.chunks_exact(row).enumerate().take(tile.placement.size.height as usize) {
            let at = (y * width + left as usize) * 4;
            rgba[at..at + row].copy_from_slice(line);
        }
    }
    Capture { size, rgba }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile(width: u32, height: u32, shade: u8) -> Tile {
        let size = Size::new(width, height);
        Tile {
            placement: Placement { size, x: 0, y: 0, frame: size },
            rgba: [shade, shade, shade, 255].repeat((width * height) as usize),
        }
    }

    #[test]
    fn tiles_sit_side_by_side_with_a_gap() {
        let sizes = [Size::new(100, 50), Size::new(40, 80)];
        assert_eq!(screen(&sizes), Size::new(100 + GAP + 40, 80));
        assert_eq!(screen(&[]), Size::new(1, 1));
        let at = |x, y| OsPoint { x, y };
        assert_eq!(hit(&sizes, at(50.0, 25.0)), Some(Hit { tile: 0, x: 0.5, y: 0.5 }));
        assert_eq!(hit(&sizes, at(f64::from(100 + GAP) + 10.0, 40.0)), Some(Hit { tile: 1, x: 0.25, y: 0.5 }));
        assert_eq!(hit(&sizes, at(100.0, 10.0)), None, "the gap");
        assert_eq!(hit(&sizes, at(10.0, 60.0)), None, "below the shorter tile");
        assert_eq!(hit(&sizes, at(-1.0, 10.0)), None);
        assert_eq!(hit(&sizes, at(f64::from(100 + GAP + 40), 10.0)), None, "the right edge is outside");
    }

    #[test]
    fn a_cropped_window_maps_into_its_whole_frame() {
        let placement = Placement { size: Size::new(100, 50), x: 60, y: 20, frame: Size::new(400, 200) };
        assert_eq!(placement.in_frame(Hit { tile: 0, x: 0.5, y: 0.5 }), (110.0 / 400.0, 45.0 / 200.0));
        assert_eq!(placement.in_frame(Hit { tile: 0, x: 0.0, y: 0.0 }), (60.0 / 400.0, 20.0 / 200.0));
    }

    #[test]
    fn the_screen_is_the_tiles_on_black() {
        let screen = compose(&[tile(2, 1, 9), tile(1, 2, 7)]);
        assert_eq!(screen.size, Size::new(2 + GAP + 1, 2));
        let shade = |x: u32, y: u32| screen.rgba[((y * screen.size.width + x) * 4) as usize];
        assert_eq!((shade(0, 0), shade(1, 0), shade(2, 0)), (9, 9, 0));
        assert_eq!((shade(0, 1), shade(2 + GAP, 0), shade(2 + GAP, 1)), (0, 7, 7));
        assert!(screen.rgba.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255));
    }
}
