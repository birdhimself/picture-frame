//! Decodes photos to exactly the size they're shown at, straight into a buffer
//! the display can read. On a Pi Zero this is by far the most expensive thing
//! the kiosk does.

use std::io;
use std::ops::Range;
use std::panic::AssertUnwindSafe;

use crate::canvas::Canvas;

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
    /// What it looks like on the screen: the same as `size`, unless the screen
    /// stretches the picture.
    pub looks: Size,
}

/// Draws the photo on `target`. It fills the space, cropped like CSS
/// `object-fit: cover`, unless that would cut off more than `max_crop` percent
/// of it. Then it's shown whole, on a blurred background. Gives up with
/// `Interrupted` as soon as `obsolete` returns true.
pub fn decode(data: &[u8], target: Target, max_crop: u32, obsolete: impl Fn() -> bool) -> io::Result<()> {
    if data.starts_with(&[0xff, 0xd8]) {
        // libjpeg reports corrupt files by unwinding.
        std::panic::catch_unwind(AssertUnwindSafe(|| decode_jpeg(data, target, max_crop, obsolete)))
            .unwrap_or_else(|_| Err(io::Error::other("corrupt JPEG")))
    } else {
        decode_other(data, target, max_crop)
    }
}

fn decode_jpeg(data: &[u8], mut target: Target, max_crop: u32, obsolete: impl Fn() -> bool) -> io::Result<()> {
    let mut jpeg = mozjpeg::Decompress::new_mem(data)?;
    let full = Size { width: jpeg.width() as u32, height: jpeg.height() as u32 };
    let place = Placement::new(full, &target, max_crop);
    jpeg.scale(scale_eighths(full, place.size));
    jpeg.dct_method(mozjpeg::DctMethod::IntegerFast);
    jpeg.do_fancy_upsampling(false);
    let mut rows = jpeg.to_colorspace(mozjpeg::ColorSpace::JCS_EXT_BGRX)?;

    let size = Size { width: rows.width() as u32, height: rows.height() as u32 };
    let mut backdrop = place.whole.then(|| Backdrop::new(size));
    let mut scaler = Scaler::new(size, target.part(place));
    let mut row = vec![[0u8; 4]; size.width as usize];
    for y in 0..size.height {
        if y % 32 == 0 && obsolete() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        rows.read_scanlines_into(&mut row)?;
        scaler.add_row(&row);
        match &mut backdrop {
            Some(backdrop) => backdrop.add_row(&row),
            None if scaler.is_done() => break, // the rest is cropped
            None => {}
        }
    }
    if let Some(backdrop) = backdrop {
        backdrop.draw(target, place);
    }
    Ok(())
}

fn decode_other(data: &[u8], mut target: Target, max_crop: u32) -> io::Result<()> {
    let image = image::load_from_memory(data).map_err(io::Error::other)?.to_rgb8();
    let size = Size { width: image.width(), height: image.height() };
    let place = Placement::new(size, &target, max_crop);
    let mut backdrop = place.whole.then(|| Backdrop::new(size));
    let mut scaler = Scaler::new(size, target.part(place));
    for row in image.rows() {
        let row: Vec<_> = row.map(|pixel| [pixel[2], pixel[1], pixel[0], 0]).collect();
        scaler.add_row(&row);
        if let Some(backdrop) = &mut backdrop {
            backdrop.add_row(&row);
        }
    }
    if let Some(backdrop) = backdrop {
        backdrop.draw(target, place);
    }
    Ok(())
}

impl Target<'_> {
    fn part(&mut self, place: Placement) -> Target<'_> {
        Target {
            bytes: self.bytes,
            pitch: self.pitch,
            left: self.left + place.left,
            top: self.top + place.top,
            size: place.size,
            looks: place.looks,
        }
    }
}

/// Where in its space a photo goes.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Placement {
    left: u32,
    top: u32,
    size: Size,
    looks: Size,
    /// Shown whole, which leaves room around it.
    whole: bool,
}

impl Placement {
    fn new(image: Size, target: &Target, max_crop: u32) -> Self {
        let pane = target.looks;
        let area = |size: Size| u64::from(size.width) * u64::from(size.height);
        let kept = area(Crop::covering(image, pane).size);
        // Rounded down, so that a limit of 0 forgives less than a pixel's worth.
        let lost = 100 * area(image).saturating_sub(kept) / area(image).max(1);
        if lost <= u64::from(max_crop) {
            return Placement { left: 0, top: 0, size: target.size, looks: pane, whole: false };
        }
        // The largest part of the space with the photo's shape: the same sum as
        // for cropping, the other way around.
        let fit = Crop::covering(pane, image);
        let canvas = Canvas { size: pane, real: target.size };
        let (left, top, size) = canvas.place(fit.left, fit.top, fit.size);
        Placement { left, top, size, looks: fit.size, whole: true }
    }
}

/// Averages a photo down to a few pixels while it is decoded, to draw it large
/// and blurred behind itself. Blurring those few takes next to no time.
struct Backdrop {
    image: Size,
    size: Size,
    sums: Vec<[u32; 4]>,
    row: u32,
}

impl Backdrop {
    const LONGEST: u32 = 48;
    /// Darker than the photo, so that this stands out. Out of 256.
    const BRIGHTNESS: u32 = 165;

    fn new(image: Size) -> Self {
        let cell = image.width.max(image.height).div_ceil(Self::LONGEST).max(1);
        let size = Size { width: image.width.div_ceil(cell), height: image.height.div_ceil(cell) };
        Backdrop { image, size, sums: vec![[0; 4]; (size.width * size.height) as usize], row: 0 }
    }

    fn add_row(&mut self, row: &[[u8; 4]]) {
        let y = self.row;
        self.row += 1;
        // A sample of the pixels is plenty.
        if y % 2 == 1 {
            return;
        }
        let start = (y * self.size.height / self.image.height * self.size.width) as usize;
        let cells = &mut self.sums[start..start + self.size.width as usize];
        for (x, pixel) in row.iter().enumerate().step_by(3) {
            let sum = &mut cells[x * self.size.width as usize / self.image.width as usize];
            for (sum, channel) in sum.iter_mut().zip(&pixel[..3]) {
                *sum += u32::from(*channel);
            }
            sum[3] += 1;
        }
    }

    /// Fills `target` except for the part the photo is on.
    fn draw(self, target: Target, photo: Placement) {
        let width = self.size.width as usize;
        // More bits than a colour has, so that the blur doesn't lose any.
        let mut cells: Vec<[u32; 3]> = self
            .sums
            .iter()
            .map(|[b, g, r, count]| [b, g, r].map(|sum| sum * Self::BRIGHTNESS / (*count).max(1)))
            .collect();
        for _ in 0..3 {
            cells = blur(&cells, width);
        }
        let crop = Crop::covering(self.size, target.looks);
        let Size { width: out_width, height: out_height } = target.size;
        let columns: Vec<Between> = (0..out_width).map(|x| between(x, out_width, crop.size.width)).collect();
        // Each row of output: a mix of two rows of cells, one cell more than
        // the crop is wide so that the last one has a neighbour.
        let mut line = vec![[0i32; 3]; crop.size.width as usize + 1];
        for y in 0..out_height {
            let (above, weight) = between(y, out_height, crop.size.height);
            let below = (above + 1).min(crop.size.height as usize - 1);
            let cell = |x: usize, y: usize| {
                let x = x.min(crop.size.width as usize - 1);
                cells[(crop.top as usize + y) * width + crop.left as usize + x]
            };
            for (x, to) in line.iter_mut().enumerate() {
                let (above, below) = (cell(x, above), cell(x, below));
                *to = std::array::from_fn(|c| ((above[c] * (256 - weight) + below[c] * weight) >> 8) as i32);
            }

            let start = (target.top + y) as usize * target.pitch + target.left as usize * 4;
            let out = &mut target.bytes[start..start + out_width as usize * 4];
            let dither = &DITHER[y as usize % 8];
            let mut write = |range: Range<usize>| {
                let out = out[range.start * 4..range.end * 4].chunks_exact_mut(4);
                for ((x, &(cell, weight)), to) in columns.iter().enumerate().take(range.end).skip(range.start).zip(out) {
                    let (left, right) = (&line[cell], &line[cell + 1]);
                    let level = |c: usize| {
                        let exact = left[c] + (((right[c] - left[c]) * weight as i32) >> 8);
                        ((exact + dither[x % 8]) >> 8) as u8
                    };
                    to.copy_from_slice(&[level(0), level(1), level(2), 0]);
                }
            };
            if (photo.top..photo.top + photo.size.height).contains(&y) {
                write(0..photo.left as usize);
                write((photo.left + photo.size.width) as usize..out_width as usize);
            } else {
                write(0..out_width as usize);
            }
        }
    }
}

/// Added before rounding, in 1/256ths of a colour level. Without it, a smooth
/// dark background would show its 256 levels as steps.
const DITHER: [[i32; 8]; 8] = {
    let mut table = [[0; 8]; 8];
    let mut y = 0;
    while y < 8 {
        let mut x = 0;
        while x < 8 {
            // A Bayer matrix: interleaves the bits of x ^ y and y, lowest first.
            let (a, b) = (x ^ y, y);
            let rank = (a & 1) << 5 | (b & 1) << 4 | (a & 2) << 2 | (b & 2) << 1 | (a & 4) >> 1 | (b & 4) >> 2;
            table[y][x] = rank as i32 * 4 + 2;
            x += 1;
        }
        y += 1;
    }
    table
};

/// Averages every cell with its neighbours, up to two away in both directions.
fn blur(cells: &[[u32; 3]], width: usize) -> Vec<[u32; 3]> {
    const REACH: usize = 2;
    let pass = |cells: &[[u32; 3]], at: &dyn Fn(usize, usize) -> usize, along: usize, across: usize| {
        let mut out = vec![[0; 3]; cells.len()];
        for j in 0..across {
            for i in 0..along {
                let near = i.saturating_sub(REACH)..(i + REACH + 1).min(along);
                let count = near.len() as u32;
                for channel in 0..3 {
                    let sum: u32 = near.clone().map(|i| cells[at(i, j)][channel]).sum();
                    out[at(i, j)][channel] = sum / count;
                }
            }
        }
        out
    };
    let height = cells.len() / width;
    let cells = pass(cells, &|x, y| y * width + x, width, height);
    pass(&cells, &|y, x| y * width + x, height, width)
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
        let crop = Crop::covering(image, target.looks);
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
        decode_within(data, pane, pane, 100)
    }

    fn decode_within(data: &[u8], pane: Size, looks: Size, max_crop: u32) -> Vec<[u8; 4]> {
        let (left, top) = (3, 2);
        let pitch = (pane.width + 8) as usize * 4;
        let mut bytes = vec![7; pitch * (pane.height + 4) as usize];
        decode(data, Target { bytes: &mut bytes, pitch, left, top, size: pane, looks }, max_crop, || false).unwrap();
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
            let target = Target { bytes: &mut bytes, pitch: 256, left: 0, top: 0, size: size(64, 64), looks: size(64, 64) };
            decode(data, target, 100, || obsolete)
        };
        assert!(run(&jpeg(64, 64)[..30], false).is_err());
        assert!(run(b"not an image", false).is_err());
        assert_eq!(run(&jpeg(64, 64), true).unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(run(&jpeg(64, 64), false).is_ok());
    }

    #[test]
    fn shows_a_photo_whole_beyond_the_crop_limit() {
        let place = |image, pane, max_crop| {
            Placement::new(image, &Target { bytes: &mut [], pitch: 0, left: 0, top: 0, size: pane, looks: pane }, max_crop)
        };
        let whole = |image, pane, max_crop| place(image, pane, max_crop).whole;
        // A 4:3 photo loses 25% on a 16:9 screen, a lone portrait one 57%.
        assert!(!whole(size(2048, 1536), HD, 30));
        assert!(whole(size(2048, 1536), HD, 20));
        assert!(whole(size(1536, 2048), HD, 30));
        assert!(!whole(size(1536, 2048), HD, 100));
        // In a pair, a portrait photo loses 15%, a phone screenshot 47%.
        assert!(!whole(size(1536, 2048), size(954, 1080), 30));
        assert!(whole(size(1206, 2622), size(954, 1080), 30));
        // Never cropping still allows for rounding.
        assert!(!whole(size(1920, 1080), size(1366, 768), 0));

        let fit = |left, top, size| Placement { left, top, size, looks: size, whole: true };
        assert_eq!(place(size(1536, 2048), HD, 30), fit(555, 0, size(810, 1080)));
        assert_eq!(place(size(4000, 1000), HD, 30), fit(0, 300, size(1920, 480)));
    }

    #[test]
    fn surrounds_a_whole_photo_with_a_darker_blur() {
        // White on top, black below; twice as high as it's wide.
        let photo = png(100, 200, |_, y| if y < 100 { [240; 3] } else { [0; 3] });
        let pane = size(300, 200);
        let pixels = decode_within(&photo, pane, pane, 30);
        let at = |x: u32, y: u32| pixels[(y * pane.width + x) as usize][0];
        // The photo itself is untouched, up to its sharp edge.
        assert_eq!((at(100, 0), at(199, 99), at(150, 100), at(199, 199)), (240, 240, 0, 0));
        // Beside it: dimmer than the photo, and a gradual transition.
        for x in [0, 99, 200, 299] {
            let column: Vec<u8> = (0..200).map(|y| at(x, y)).collect();
            assert!((60..175).contains(&column[0]), "top of column {x}: {}", column[0]);
            // One more or less is the dither.
            assert!(column.windows(2).all(|pair| (-1..12).contains(&(i32::from(pair[0]) - i32::from(pair[1])))), "column {x}: {column:?}");
        }
    }

    #[test]
    fn squeezes_photos_for_a_screen_that_stretches() {
        // A square photo on a 3:2 screen that gets 16:9. It's shown whole: 200
        // by 200 of the 300x200 the viewer sees, which is 200 by 170 real pixels.
        let photo = png(200, 200, |_, y| if y < 100 { [250, 0, 0] } else { [0, 0, 250] });
        let (pane, looks) = (size(300, 170), size(300, 200));
        let pixels = decode_within(&photo, pane, looks, 0);
        let at = |x: u32, y: u32| pixels[(y * pane.width + x) as usize];
        for x in [50, 249] {
            assert_eq!((at(x, 0)[2], at(x, 80)[2], at(x, 90)[0], at(x, 169)[0]), (250, 250, 250, 250));
        }
        assert!(at(49, 0)[2] < 200 && at(250, 169)[0] < 200, "the blur starts right beside it");
        // Filling the screen crops a third of the height, as the viewer sees it.
        // The colours still meet in the middle.
        let pixels = decode_within(&photo, pane, looks, 100);
        assert_eq!((pixels[82 * 300][2], pixels[88 * 300][0]), (250, 250));
    }

    #[test]
    fn dither_covers_every_step_once() {
        let mut steps: Vec<i32> = DITHER.as_flattened().to_vec();
        steps.sort_unstable();
        assert_eq!(steps, (0..64).map(|rank| rank * 4 + 2).collect::<Vec<_>>());
    }

    #[test]
    fn a_plain_photo_gets_a_plain_background() {
        for (width, height) in [(40, 200), (200, 40), (1, 90)] {
            let pixels = decode_within(&png(width, height, |_, _| [200, 100, 50]), size(120, 100), size(120, 100), 0);
            let expected = |channel: u8| (u32::from(channel) * Backdrop::BRIGHTNESS / 256) as u8;
            let background = [expected(50), expected(100), expected(200)];
            for pixel in &pixels {
                let near = |color: [u8; 3]| pixel.iter().zip(color).all(|(a, b)| a.abs_diff(b) <= 1);
                assert!(near([50, 100, 200]) || near(background), "{width}x{height}: {pixel:?}");
            }
        }
    }
}
