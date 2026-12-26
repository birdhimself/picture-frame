//! Video modes the screen doesn't list. The Pi 1 to 3 can't exceed a pixel clock
//! of 162 MHz, which rules out the usual timing for 1920x1280 at 60 Hz by a hair.
//! At 59 Hz, or with less blanking between the lines, it fits.

use drm::control::Mode;
use drm_ffi::drm_mode_modeinfo;

/// From `drm_mode.h`: both sync pulses' directions, as reduced blanking has them.
const HSYNC_POSITIVE: u32 = 1 << 0;
const VSYNC_NEGATIVE: u32 = 1 << 3;
/// The picture may not start sooner than this after the last one, in microseconds.
const MIN_VERTICAL_BLANK: f64 = 460.0;

/// A resolution and refresh rate, written `1920x1280@59`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Wanted {
    pub width: u16,
    pub height: u16,
    pub rate: u16,
}

impl Wanted {
    /// Returns nothing for an empty or malformed setting.
    pub fn parse(setting: &str) -> Option<Self> {
        let (size, rate) = setting.trim().split_once('@')?;
        let (width, height) = size.split_once('x')?;
        let wanted = Wanted { width: width.parse().ok()?, height: height.parse().ok()?, rate: rate.parse().ok()? };
        (wanted.width >= 320 && wanted.height >= 200 && (20..=240).contains(&wanted.rate)).then_some(wanted)
    }

    pub fn matches(&self, mode: &Mode) -> bool {
        mode.size() == (self.width, self.height) && mode.vrefresh() == u32::from(self.rate)
    }

    /// Ways to get this mode, the most widely understood first: the VESA standard
    /// for reduced blanking (CVT-RB), then its tighter second version.
    pub fn timings(&self) -> [Mode; 2] {
        [self.reduced_blanking(), self.reduced_blanking_2()]
    }

    /// Lines without picture that are needed to fill the minimum pause.
    fn blank_lines(&self) -> u16 {
        let line = (1e6 / f64::from(self.rate) - MIN_VERTICAL_BLANK) / f64::from(self.height);
        (MIN_VERTICAL_BLANK / line) as u16 + 1
    }

    fn reduced_blanking(&self) -> Mode {
        let (width, height) = (u32::from(self.width), u32::from(self.height));
        // The length of the vertical sync pulse tells the screen the shape.
        let sync = [(4, 3, 4), (16, 9, 5), (16, 10, 6), (5, 4, 7), (15, 9, 7)]
            .iter()
            .find(|(across, down, _)| height * across / down / 8 * 8 == width)
            .map_or(10, |(.., sync)| *sync);
        let blank = self.blank_lines().max(3 + sync + 6);
        // In steps of 0.25 MHz.
        self.mode([48, 32, 80], [3, sync, blank - 3 - sync], 250)
    }

    fn reduced_blanking_2(&self) -> Mode {
        let blank = self.blank_lines().max(1 + 8 + 6);
        self.mode([8, 32, 40], [blank - 8 - 6, 8, 6], 1)
    }

    /// `across` and `down` are the pixels and lines before, during and after sync.
    fn mode(&self, across: [u16; 3], down: [u16; 3], clock_step: u32) -> Mode {
        let total = |visible: u16, blank: [u16; 3]| visible + blank.iter().sum::<u16>();
        let (htotal, vtotal) = (total(self.width, across), total(self.height, down));
        let clock = u32::from(htotal) * u32::from(vtotal) * u32::from(self.rate) / 1000;
        let mut name = [0; 32];
        for (to, from) in name.iter_mut().zip(format!("{}x{}", self.width, self.height).bytes()) {
            *to = from as _;
        }
        Mode::from(drm_mode_modeinfo {
            clock: clock / clock_step * clock_step,
            hdisplay: self.width,
            hsync_start: self.width + across[0],
            hsync_end: self.width + across[0] + across[1],
            htotal,
            hskew: 0,
            vdisplay: self.height,
            vsync_start: self.height + down[0],
            vsync_end: self.height + down[0] + down[1],
            vtotal,
            vscan: 0,
            vrefresh: self.rate.into(),
            flags: HSYNC_POSITIVE | VSYNC_NEGATIVE,
            type_: 0,
            name,
        })
    }
}

pub fn describe(mode: &Mode) -> String {
    let (width, height) = mode.size();
    format!("{width}x{height}@{} ({:.1} MHz)", mode.vrefresh(), f64::from(mode.clock()) / 1000.0)
}

/// The mode a screen prefers according to its own description, even if the
/// kernel left it out because this Pi can't do it.
pub fn preferred(edid: &[u8]) -> Option<String> {
    let timing = edid.get(54..72)?;
    let clock = u32::from(u16::from_le_bytes([timing[0], timing[1]])) * 10;
    // Eight bits of each number, and the upper four of two of them in one byte.
    let number = |low: usize, high: usize, shift: u8| u32::from(timing[low]) | u32::from(timing[high] >> shift & 15) << 8;
    let (width, hblank) = (number(2, 4, 4), number(3, 4, 0));
    let (height, vblank) = (number(5, 7, 4), number(6, 7, 0));
    let total = (width + hblank) * (height + vblank);
    if clock == 0 || total == 0 {
        return None;
    }
    let rate = f64::from(clock) * 1000.0 / f64::from(total);
    Some(format!("{width}x{height}@{rate:.0} ({:.1} MHz)", f64::from(clock) / 1000.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_setting() {
        assert_eq!(Wanted::parse("1920x1280@59"), Some(Wanted { width: 1920, height: 1280, rate: 59 }));
        for bad in ["", "1920x1280", "1920@59", "x@", "1920x1280@", "1920x1280@500", "10x10@60", "-1x5@60"] {
            assert_eq!(Wanted::parse(bad), None, "{bad}");
        }
    }

    fn timings(setting: &str) -> [(u32, (u16, u16, u16), (u16, u16, u16)); 2] {
        Wanted::parse(setting).unwrap().timings().map(|mode| (mode.clock(), mode.hsync(), mode.vsync()))
    }

    #[test]
    fn follows_the_standard() {
        // The values `cvt -r 1920 1080 60` and `cvt -r 1920 1200 60` print.
        assert_eq!(timings("1920x1080@60")[0], (138_500, (1968, 2000, 2080), (1083, 1088, 1111)));
        assert_eq!(timings("1920x1200@60")[0], (154_000, (1968, 2000, 2080), (1203, 1209, 1235)));
        // From the CVT 1.2 standard's own table for reduced blanking 2.
        assert_eq!(timings("1920x1080@60")[1], (133_320, (1928, 1960, 2000), (1097, 1105, 1111)));
    }

    #[test]
    fn finds_ways_below_the_pis_limit() {
        const LIMIT: u32 = 162_000;
        assert!(timings("1920x1280@60")[0].0 > LIMIT);
        assert!(timings("1920x1280@60")[1].0 < LIMIT);
        assert!(timings("1920x1280@59")[0].0 < LIMIT);
        assert!(timings("1920x1280@50")[0].0 < LIMIT);
    }

    #[test]
    fn reads_a_screens_preferred_mode() {
        // 1920x1080 at 60 Hz: 148.5 MHz, 280 and 45 of blanking.
        let mut edid = [0; 128];
        edid[54..62].copy_from_slice(&[0x02, 0x3a, 0x80, 0x18, 0x71, 0x38, 0x2d, 0x40]);
        assert_eq!(preferred(&edid).unwrap(), "1920x1080@60 (148.5 MHz)");
        assert_eq!(preferred(&[0; 128]), None);
        assert_eq!(preferred(&[]), None);
    }
}
