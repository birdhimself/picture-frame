//! Decodes photos to exactly the size they're shown at, straight into a buffer
//! the display can read. On a Pi Zero this is by far the most expensive thing
//! the kiosk does.

use std::io;
use std::panic::AssertUnwindSafe;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

/// Part of a buffer of 4-byte pixels (blue, green, red, unused). It may be slow
/// to read, so it is only ever written, a row at a time.
pub struct Target<'a> {
    pub bytes: &'a mut [u8],
    pub pitch: usize,
    pub left: u32,
    pub top: u32,
    pub size: Size,
}

/// Fills `target` with the photo, cropped like CSS `object-fit: cover`. Gives
/// up with `Interrupted` as soon as `obsolete` returns true.
pub fn decode(data: &[u8], target: Target, obsolete: impl Fn() -> bool) -> io::Result<()> {
    if data.starts_with(&[0xff, 0xd8]) {
        // libjpeg reports corrupt files by unwinding.
        std::panic::catch_unwind(AssertUnwindSafe(|| decode_jpeg(data, target, obsolete)))
            .unwrap_or_else(|_| Err(io::Error::other("corrupt JPEG")))
    } else {
        decode_other(data, target)
    }
}

fn decode_jpeg(data: &[u8], target: Target, obsolete: impl Fn() -> bool) -> io::Result<()> {
    let mut jpeg = mozjpeg::Decompress::new_mem(data)?;
    let full = Size { width: jpeg.width() as u32, height: jpeg.height() as u32 };
    jpeg.scale(scale_eighths(full, target.size));
    jpeg.dct_method(mozjpeg::DctMethod::IntegerFast);
    jpeg.do_fancy_upsampling(false);
    let mut rows = jpeg.to_colorspace(mozjpeg::ColorSpace::JCS_EXT_BGRX)?;

    let size = Size { width: rows.width() as u32, height: rows.height() as u32 };
    let mut scaler = Scaler::new(size, target);
    let mut row = vec![[0u8; 4]; size.width as usize];
    for y in 0..size.height {
        if y % 32 == 0 && obsolete() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        rows.read_scanlines_into(&mut row)?;
        scaler.add_row(&row);
        if scaler.is_done() {
            break; // the rest is cropped
        }
    }
    Ok(())
}

fn decode_other(data: &[u8], target: Target) -> io::Result<()> {
    let image = image::load_from_memory(data).map_err(io::Error::other)?.to_rgb8();
    let mut scaler = Scaler::new(Size { width: image.width(), height: image.height() }, target);
    for row in image.rows() {
        let row: Vec<_> = row.map(|pixel| [pixel[2], pixel[1], pixel[0], 0]).collect();
        scaler.add_row(&row);
    }
    Ok(())
}

/// The smallest n/8 scale that still covers the pane. libjpeg applies it while
/// decoding, which saves most of the work.
fn scale_eighths(full: Size, pane: Size) -> u8 {
    let scaled = |side: u32, n: u32| (side * n).div_ceil(8);
    let covers = |n: &u32| scaled(full.width, *n) >= pane.width && scaled(full.height, *n) >= pane.height;
    (1..8).find(covers).unwrap_or(8) as u8
}

/// The centred part of an image that has the pane's aspect ratio.
#[derive(Debug, PartialEq)]
struct Crop {
    left: u32,
    top: u32,
    size: Size,
}

impl Crop {
    fn covering(image: Size, pane: Size) -> Self {
        let (iw, ih) = (u64::from(image.width), u64::from(image.height));
        let (pw, ph) = (u64::from(pane.width.max(1)), u64::from(pane.height.max(1)));
        let (width, height) = if iw * ph > ih * pw { (ih * pw / ph, ih) } else { (iw, iw * ph / pw) };
        let size = Size { width: (width as u32).max(1), height: (height as u32).max(1) };
        Crop { left: (image.width - size.width) / 2, top: (image.height - size.height) / 2, size }
    }
}

/// Where an output pixel lies between two input ones: the first of them, and
/// how much of the next one to mix in, out of 256.
type Between = (usize, u32);

fn between(to: u32, out: u32, of: u32) -> Between {
    // Pixel centres line up, hence the halves. In 1/256ths of an input pixel.
    let position = (u64::from(2 * to + 1) * u64::from(of) * 128 / u64::from(out)).saturating_sub(128);
    ((position >> 8) as usize, (position & 255) as u32)
}

/// Crops and scales an image that arrives row by row, with linear filtering.
struct Scaler<'a> {
    target: Target<'a>,
    crop: Crop,
    columns: Vec<Between>,
    /// The two latest rows, already cropped and scaled horizontally.
    previous: Vec<u32>,
    current: Vec<u32>,
    row_in: u32,
    row_out: u32,
}

impl<'a> Scaler<'a> {
    fn new(image: Size, target: Target<'a>) -> Self {
        let crop = Crop::covering(image, target.size);
        let width = target.size.width;
        Scaler {
            columns: (0..width).map(|x| between(x, width, crop.size.width)).collect(),
            previous: vec![0; width as usize],
            current: vec![0; width as usize],
            row_in: 0,
            row_out: 0,
            crop,
            target,
        }
    }

    fn is_done(&self) -> bool {
        self.row_out == self.target.size.height
    }

    fn add_row(&mut self, row: &[[u8; 4]]) {
        let row_in = self.row_in;
        self.row_in += 1;
        let Some(y) = row_in.checked_sub(self.crop.top).filter(|y| *y < self.crop.size.height) else {
            return;
        };
        std::mem::swap(&mut self.previous, &mut self.current);
        let row = &row[self.crop.left as usize..][..self.crop.size.width as usize];
        if row.len() == self.current.len() {
            for (to, from) in self.current.iter_mut().zip(row) {
                *to = u32::from_le_bytes(*from);
            }
        } else {
            for (to, &(x, weight)) in self.current.iter_mut().zip(&self.columns) {
                let left = u32::from_le_bytes(row[x]);
                let right = row.get(x + 1).map_or(left, |next| u32::from_le_bytes(*next));
                *to = mix(left, right, weight);
            }
        }

        while !self.is_done() {
            let (first, weight) = between(self.row_out, self.target.size.height, self.crop.size.height);
            let first = first as u32;
            let second = (first + 1).min(self.crop.size.height - 1);
            if second > y {
                return; // wait for the next row
            }
            let above = if first == y { &self.current } else { &self.previous };
            let start = (self.target.top + self.row_out) as usize * self.target.pitch + self.target.left as usize * 4;
            let out = &mut self.target.bytes[start..start + self.columns.len() * 4];
            for ((to, &above), &below) in out.chunks_exact_mut(4).zip(above).zip(&self.current) {
                to.copy_from_slice(&mix(above, below, weight).to_le_bytes());
            }
            self.row_out += 1;
        }
    }
}

/// Mixes two pixels, two channels per multiplication.
fn mix(a: u32, b: u32, weight: u32) -> u32 {
    const HALF: u32 = 0x00ff_00ff;
    let keep = 256 - weight;
    let even = ((a & HALF) * keep + (b & HALF) * weight) >> 8 & HALF;
    let odd = ((a >> 8 & HALF) * keep + (b >> 8 & HALF) * weight) & !HALF;
    even | odd
}

#[cfg(test)]
mod tests {
    use super::*;

    const HD: Size = Size { width: 1920, height: 1080 };

    fn size(width: u32, height: u32) -> Size {
        Size { width, height }
    }

    /// Decodes into the middle of a larger buffer, and returns its pixels.
    fn decode_into(data: &[u8], pane: Size) -> Vec<[u8; 4]> {
        let (left, top) = (3, 2);
        let pitch = (pane.width + 8) as usize * 4;
        let mut bytes = vec![7; pitch * (pane.height + 4) as usize];
        decode(data, Target { bytes: &mut bytes, pitch, left, top, size: pane }, || false).unwrap();
        assert!(bytes[..pitch * 2].iter().all(|b| *b == 7), "stays inside its part");
        assert!(bytes[pitch * (pane.height + 2) as usize..].iter().all(|b| *b == 7), "stays inside its part");
        let rows = bytes.chunks_exact(pitch).skip(2).take(pane.height as usize);
        rows.flat_map(|row| row.chunks_exact(4).skip(3).take(pane.width as usize))
            .map(|pixel| pixel.try_into().unwrap())
            .collect()
    }

    #[test]
    fn crops_to_the_panes_aspect() {
        assert_eq!(Crop::covering(size(2048, 1536), HD), Crop { left: 0, top: 192, size: size(2048, 1152) });
        assert_eq!(Crop::covering(size(4000, 1080), HD), Crop { left: 1040, top: 0, size: size(1920, 1080) });
        assert_eq!(Crop::covering(size(1, 1), HD), Crop { left: 0, top: 0, size: size(1, 1) });
    }

    #[test]
    fn scales_down_as_far_as_the_pane_allows() {
        assert_eq!(scale_eighths(size(2048, 1536), HD), 8); // 7/8 would be 1792 wide
        assert_eq!(scale_eighths(size(2048, 1536), size(1280, 720)), 5);
        assert_eq!(scale_eighths(size(5712, 4284), HD), 3); // 2/8 is too narrow
        assert_eq!(scale_eighths(size(640, 480), HD), 8); // never enlarges
    }

    #[test]
    fn mixes_every_channel() {
        assert_eq!(mix(0x00ff_8040, 0xff00_80c0, 0), 0x00ff_8040);
        assert_eq!(mix(0x00ff_8040, 0xff00_80c0, 128), 0x7f7f_8080);
        assert_eq!(mix(u32::MAX, u32::MAX, 77), u32::MAX);
    }

    fn png(width: u32, height: u32, pixel: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
        let image = image::RgbImage::from_fn(width, height, |x, y| image::Rgb(pixel(x, y)));
        let mut data = io::Cursor::new(Vec::new());
        image.write_to(&mut data, image::ImageFormat::Png).unwrap();
        data.into_inner()
    }

    #[test]
    fn keeps_a_photo_of_the_right_size_as_it_is() {
        let pixels = decode_into(&png(40, 30, |x, y| [x as u8, y as u8, 9]), size(40, 30));
        for (i, pixel) in pixels.iter().enumerate() {
            assert_eq!(pixel[..3], [9, (i / 40) as u8, (i % 40) as u8]);
        }
    }

    #[test]
    fn scales_evenly_in_both_directions() {
        let gradient = png(100, 50, |x, y| [(x * 2) as u8, (y * 4) as u8, 0]);
        for pane in [size(60, 30), size(240, 120)] {
            let pixels = decode_into(&gradient, pane);
            let scale = 100.0 / pane.width as f32;
            for y in 0..pane.height {
                for x in 0..pane.width {
                    let pixel = pixels[(y * pane.width + x) as usize];
                    let at = |i: u32, end: f32| ((i as f32 + 0.5) * scale - 0.5).clamp(0.0, end);
                    let (red, green) = (at(x, 99.0) * 2.0, at(y, 49.0) * 4.0);
                    assert!((f32::from(pixel[2]) - red).abs() <= 2.0, "{pane:?} {x},{y}: {pixel:?}, red {red}");
                    assert!((f32::from(pixel[1]) - green).abs() <= 2.0, "{pane:?} {x},{y}: {pixel:?}, green {green}");
                }
            }
        }
    }

    fn jpeg(width: usize, height: usize) -> Vec<u8> {
        let mut encoder = mozjpeg::Compress::new(mozjpeg::ColorSpace::JCS_RGB);
        encoder.set_size(width, height);
        let mut encoder = encoder.start_compress(Vec::new()).unwrap();
        // Left half red, right half blue.
        let row: Vec<u8> = (0..width).flat_map(|x| if x < width / 2 { [255, 0, 0] } else { [0, 0, 255] }).collect();
        encoder.write_scanlines(&row.repeat(height)).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn decodes_a_cropped_jpeg() {
        for pane in [size(400, 200), size(333, 170), size(900, 100)] {
            let pixels = decode_into(&jpeg(800, 800), pane);
            for row in pixels.chunks_exact(pane.width as usize) {
                let (left, right) = (row[10], row[row.len() - 10]);
                assert!(left[2] > 200 && left[0] < 50, "left is red: {left:?}");
                assert!(right[0] > 200 && right[2] < 50, "right is blue: {right:?}");
            }
        }
    }

    #[test]
    fn reports_broken_files_and_stops_when_obsolete() {
        let mut bytes = vec![0; 64 * 64 * 4];
        let mut run = |data: &[u8], obsolete: bool| {
            let target = Target { bytes: &mut bytes, pitch: 256, left: 0, top: 0, size: size(64, 64) };
            decode(data, target, || obsolete)
        };
        assert!(run(&jpeg(64, 64)[..30], false).is_err());
        assert!(run(b"not an image", false).is_err());
        assert_eq!(run(&jpeg(64, 64), true).unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(run(&jpeg(64, 64), false).is_ok());
    }
}
