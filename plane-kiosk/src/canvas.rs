//! Some screens stretch the picture to their own shape, e.g. 1920x1080 to 3:2.
//! Everything is laid out for what the viewer sees, and drawn squeezed so that
//! the stretching undoes it.

use crate::photo::Size;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Canvas {
    /// The size to lay things out in; its pixels look square.
    pub size: Size,
    /// The size of the picture the screen gets.
    pub real: Size,
}

impl Canvas {
    /// `shape` is the screen's real shape such as `3:2`; anything else means that
    /// it shows the picture as it is.
    pub fn new(real: Size, shape: &str) -> Self {
        Canvas { size: Self::unstretched(real, shape).unwrap_or(real), real }
    }

    fn unstretched(real: Size, shape: &str) -> Option<Size> {
        let (across, down) = shape.trim().split_once(':')?;
        let (across, down) = (across.parse::<u32>().ok()?, down.parse::<u32>().ok()?);
        if across == 0 || down == 0 || across > 100 || down > 100 {
            return None;
        }
        // Never smaller than the real picture, so that no detail is lost.
        let height = (real.width * down).div_ceil(across);
        if height >= real.height {
            return Some(Size { height, ..real });
        }
        Some(Size { width: (real.height * across).div_ceil(down), ..real })
    }

    /// Real pixels per laid out one, across and down.
    pub fn scale(&self) -> (f32, f32) {
        let ratio = |real: u32, size: u32| real as f32 / size as f32;
        (ratio(self.real.width, self.size.width), ratio(self.real.height, self.size.height))
    }

    /// Where an area ends up in the real picture. Areas that touch still do.
    pub fn place(&self, left: u32, top: u32, size: Size) -> (u32, u32, Size) {
        let across = |x: u32| (x * self.real.width + self.size.width / 2) / self.size.width;
        let down = |y: u32| (y * self.real.height + self.size.height / 2) / self.size.height;
        let (x, y) = (across(left), down(top));
        (x, y, Size { width: across(left + size.width) - x, height: down(top + size.height) - y })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HD: Size = Size { width: 1920, height: 1080 };

    #[test]
    fn lays_out_for_the_shape_the_viewer_sees() {
        let size = |shape| Canvas::new(HD, shape).size;
        assert_eq!(size("3:2"), Size { width: 1920, height: 1280 });
        assert_eq!(size("16:9"), HD);
        assert_eq!(size("21:9"), Size { width: 2520, height: 1080 });
        for ignored in ["", "auto", "0:3", "3:0", "3", "900:1"] {
            assert_eq!(size(ignored), HD, "{ignored}");
        }
    }

    #[test]
    fn squeezes_areas_without_gaps() {
        let canvas = Canvas::new(HD, "3:2");
        assert_eq!(canvas.place(0, 0, canvas.size), (0, 0, HD));
        let (_, top, upper) = canvas.place(100, 0, Size { width: 50, height: 333 });
        let (left, lower, _) = canvas.place(100, 333, Size { width: 50, height: 10 });
        assert_eq!((left, upper.width, top + upper.height), (100, 50, lower));
        let plain = Canvas::new(HD, "");
        assert_eq!(plain.place(7, 9, Size { width: 20, height: 30 }), (7, 9, Size { width: 20, height: 30 }));
    }
}
