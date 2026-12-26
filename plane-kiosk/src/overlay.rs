//! The clock, date and readings. Sizes and positions follow the web kiosk's
//! Overlay.svelte; all of them are in rem.

use crate::canvas::Canvas;
use crate::clock::Clock;
use crate::layer::{Layer, Style, text_width};
use crate::photo::Size;

const SIDE: f32 = 3.75;
const BOTTOM: f32 = 3.0;
const SHADE: f32 = 8.25;
const CLOCK_HEIGHT: f32 = 11.75;
const READINGS_HEIGHT: f32 = 4.625;
const ICON: f32 = 5.5;

const TIME: Style = Style { size: 7.0, weight: 500.0, tracking: 0.0, alpha: 1.0, tabular: true };
const PERIOD: Style = Style { size: 3.0, weight: 600.0, tracking: 0.1, alpha: 1.0, tabular: false };
const DATE: Style = Style { size: 1.875, weight: 600.0, tracking: 0.1, alpha: 0.94, tabular: false };
const VALUE: Style = Style { size: 3.0, weight: 400.0, tracking: 0.0, alpha: 1.0, tabular: false };
const LABEL: Style = Style { size: 0.875, weight: 500.0, tracking: 0.05, alpha: 0.8, tabular: false };

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Overlay {
    pub clock: Option<Clock>,
    pub readings: Vec<Reading>,
    /// Of the hour. Moves everything in a small circle, to spare OLED panels.
    pub minute: u8,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reading {
    pub value: String,
    pub label: String,
    pub icon: Option<&'static [u8]>,
    pub least_width: f32,
}

pub fn portrait(stage: Size) -> bool {
    stage.height >= stage.width
}

/// Pixels per rem: 16 at 1366x768. Bound by the tighter side in landscape, by
/// the width in portrait.
pub fn rem(stage: Size) -> f32 {
    let (width, height) = (stage.width as f32, stage.height as f32);
    if portrait(stage) { width / 48.0 } else { (width / 85.375).min(height / 48.0) }
}

impl Overlay {
    /// Draws the overlay, which belongs at the bottom of the stage.
    pub fn draw(&self, stage: Canvas) -> Option<Layer> {
        let (scale, real) = (stage.scale(), stage.real);
        let stage = stage.size;
        let portrait = portrait(stage);
        let clock_height = if self.clock.is_some() { CLOCK_HEIGHT } else { 0.0 };
        let readings_height = if self.readings.is_empty() { 0.0 } else { READINGS_HEIGHT };
        let content = if portrait {
            let gap = if clock_height > 0.0 && readings_height > 0.0 { 3.0 } else { 0.0 };
            clock_height + gap + readings_height
        } else {
            clock_height.max(readings_height)
        };
        if content == 0.0 {
            return None;
        }

        let rem = rem(stage);
        // Whole real pixels, so that the bottom is exactly where the stage ends.
        let real_height = ((SHADE + content + BOTTOM) * rem * scale.1).round().min(real.height as f32);
        let height = real_height / scale.1;
        let layer = Layer::shaded(real.width, real_height as u32, rem, scale);
        let angle = f32::from(self.minute) / 60.0 * std::f32::consts::TAU;
        // Whole pixels, like in the browser.
        let shift = |rems: f32| (rems * rem).round() / rem;
        let (dx, dy) = (shift(0.75 * angle.cos()), shift(0.5 * angle.sin()));
        let bottom = height / rem - BOTTOM + dy;
        let mut painter = Painter { layer, rem };

        if let Some(clock) = &self.clock {
            let top = if portrait { bottom - content } else { bottom - CLOCK_HEIGHT };
            painter.clock(clock, SIDE + dx, top);
        }
        // Mirrored in landscape, so that both side margins move together.
        let mut x = if portrait { SIDE + dx } else { stage.width as f32 / rem - SIDE - dx };
        let top = bottom - READINGS_HEIGHT;
        if portrait {
            for reading in &self.readings {
                painter.reading(reading, x, top, true);
                x += painter.reading_width(reading, true) + 2.25;
            }
        } else {
            for reading in self.readings.iter().rev() {
                painter.reading(reading, x, top, false);
                x -= painter.reading_width(reading, false) + 2.25;
            }
        }
        Some(painter.layer)
    }
}

/// Draws in rem on a layer in pixels.
struct Painter {
    layer: Layer,
    rem: f32,
}

impl Painter {
    fn style(&self, style: Style) -> Style {
        Style { size: style.size * self.rem, ..style }
    }

    fn width(&self, text: &str, style: Style) -> f32 {
        text_width(text, self.style(style)) / self.rem
    }

    /// Returns where the text ends.
    fn text(&mut self, text: &str, style: Style, x: f32, y: f32) -> f32 {
        self.layer.text(text, self.style(style), x * self.rem, y * self.rem);
        x + self.width(text, style)
    }

    fn clock(&mut self, clock: &Clock, left: f32, top: f32) {
        // Both sizes share a baseline, which is 0.859 of the size down.
        let period_top = top + 0.859 * (TIME.size - PERIOD.size);
        let mut x = left;
        if clock.period_first && !clock.period.is_empty() {
            x = self.text(&clock.period, PERIOD, x, period_top) + 0.5;
        }
        x = self.text(&clock.hours, TIME, x, top) - 0.25;
        x = self.text(&clock.separator, Style { tabular: false, ..TIME }, x, top) - 0.25;
        x = self.text(&clock.minutes, TIME, x, top);
        if !clock.period_first && !clock.period.is_empty() {
            self.text(&clock.period, PERIOD, x + 0.5, period_top);
        }

        let rem = self.rem;
        self.layer.rectangle(left * rem, (top + 8.25) * rem, 4.0 * rem, 0.125 * rem, 0.8);

        // CSS puts a space between the parts, with its own tracking.
        let y = top + 9.6875;
        let space = self.width(" ", DATE);
        x = self.text(&clock.weekday, DATE, left, y) + space;
        x = self.text("·", Style { alpha: 0.56, ..DATE }, x, y) + space;
        self.text(&clock.month_day, DATE, x, y);
    }

    fn reading_width(&self, reading: &Reading, align_left: bool) -> f32 {
        let icon = if reading.icon.is_some() { ICON + 1.0 } else { 0.0 };
        let label = self.width(&reading.label, LABEL) + if align_left { icon } else { 0.0 };
        let width = (icon + self.width(&reading.value, VALUE)).max(label);
        if align_left { width } else { width.max(reading.least_width) }
    }

    /// `x` is the reading's left side if aligned left, or else its right side.
    fn reading(&mut self, reading: &Reading, x: f32, top: f32, align_left: bool) {
        let icon = if reading.icon.is_some() { ICON + 1.0 } else { 0.0 };
        let start = |width: f32| if align_left { x + icon } else { x - width };
        let value = start(self.width(&reading.value, VALUE));
        let label = start(self.width(&reading.label, LABEL));
        self.text(&reading.value, VALUE, value, top);
        self.text(&reading.label, LABEL, label, top + 3.5625);
        if let Some(svg) = reading.icon {
            let y = top + (VALUE.size - ICON) / 2.0;
            self.layer.icon(svg, (value - icon) * self.rem, y * self.rem, ICON * self.rem);
        }
    }
}
