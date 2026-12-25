//! The clock and date in the frame's own locale, matching what the browser
//! kiosk gets from `Intl.DateTimeFormat`.

use std::fmt;

use icu::datetime::input::{Date, Time};
use icu::datetime::options::Alignment;
use icu::datetime::{DateTimeFormatter, NoCalendarFormatter, fieldsets, parts};
use icu::locale::{Locale, locale};
use jiff::ZonedDateTime;
use jiff::tz::TimeZone;
use writeable::{Part, PartsWrite, Writeable};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Clock {
    pub hours: String,
    pub separator: String,
    pub minutes: String,
    /// "AM"/"PM" or its equivalent; empty for 24-hour locales.
    pub period: String,
    /// The period goes before the time, as in Chinese and Korean.
    pub period_first: bool,
    pub weekday: String,
    pub month_day: String,
}

/// The current time in `zone`, or in the system's if that is empty or unknown.
pub fn now(zone: &str) -> ZonedDateTime {
    let now = ZonedDateTime::now();
    if zone.is_empty() {
        return now;
    }
    match TimeZone::get(zone) {
        Ok(zone) => now.with_time_zone(zone),
        Err(_) => now,
    }
}

pub fn format(now: &ZonedDateTime, language: &str) -> Clock {
    let locale = language.parse::<Locale>().unwrap_or(locale!("en-US"));
    try_format(now, &locale).unwrap_or_else(|| Clock {
        hours: format!("{:02}", now.hour()),
        separator: ":".into(),
        minutes: format!("{:02}", now.minute()),
        ..Clock::default()
    })
}

fn try_format(now: &ZonedDateTime, locale: &Locale) -> Option<Clock> {
    let time = Time::try_new(now.hour() as u8, now.minute() as u8, 0, 0).ok()?;
    let date = Date::try_new_iso(now.year().into(), now.month() as u8, now.day() as u8).ok()?;

    let style = fieldsets::T::hm().with_alignment(Alignment::Column);
    let mut pieces = Pieces::default();
    NoCalendarFormatter::try_new(locale.into(), style).ok()?.format(&time).write_to_parts(&mut pieces).ok()?;
    let position = |part| pieces.0.iter().position(|(p, _)| *p == Some(part));
    let hour = position(parts::HOUR)?;
    let minute = position(parts::MINUTE)?;
    let period = position(parts::DAY_PERIOD);
    let text = |index: usize| pieces.0[index].1.clone();
    let between: String = pieces.0.get(hour + 1..minute)?.iter().map(|(_, text)| text.as_str()).collect();

    let weekday = DateTimeFormatter::try_new(locale.into(), fieldsets::E::long()).ok()?;
    let month_day = fieldsets::MD::medium().with_alignment(Alignment::Column);
    let month_day = DateTimeFormatter::try_new(locale.into(), month_day).ok()?;
    Some(Clock {
        hours: text(hour),
        separator: between.trim().to_owned(),
        minutes: text(minute),
        period: period.map(text).unwrap_or_default(),
        period_first: period.is_some_and(|period| period < hour),
        weekday: weekday.format(&date).to_string().to_uppercase(),
        month_day: month_day.format(&date).to_string().to_uppercase(),
    })
}

/// Collects formatted text together with what each piece of it is.
#[derive(Default)]
struct Pieces(Vec<(Option<Part>, String)>);

impl fmt::Write for Pieces {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        match self.0.last_mut() {
            Some((None, last)) => last.push_str(text),
            _ => self.0.push((None, text.to_owned())),
        }
        Ok(())
    }
}

impl PartsWrite for Pieces {
    type SubPartsWrite = Self;

    fn with_part(&mut self, part: Part, mut write: impl FnMut(&mut Self) -> fmt::Result) -> fmt::Result {
        // Parts can nest, e.g. a number within the hour. Only the outer one matters.
        let mut inner = Self::default();
        write(&mut inner)?;
        self.0.push((Some(part), inner.0.into_iter().map(|(_, text)| text).collect()));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(time: &str, locale: &str) -> Clock {
        format(&format!("{time}[UTC]").parse().unwrap(), locale)
    }

    fn time(clock: &Clock) -> (&str, &str, &str, &str, bool) {
        (&clock.hours, &clock.separator, &clock.minutes, &clock.period, clock.period_first)
    }

    // Expected values are what Intl.DateTimeFormat gives in the browser.
    #[test]
    fn formats_like_the_browser() {
        let us = at("2026-06-06T14:05:00", "en-US");
        assert_eq!(time(&us), ("02", ":", "05", "PM", false));
        assert_eq!((us.weekday.as_str(), us.month_day.as_str()), ("SATURDAY", "JUN 06"));

        let de = at("2026-12-25T09:05:00", "de-DE");
        assert_eq!(time(&de), ("09", ":", "05", "", false));
        assert_eq!((de.weekday.as_str(), de.month_day.as_str()), ("FREITAG", "25. DEZ."));

        let hu = at("2026-06-06T09:05:00", "hu-HU");
        assert_eq!((hu.weekday.as_str(), hu.month_day.as_str()), ("SZOMBAT", "JÚN. 06."));

        let ko = at("2026-06-06T14:05:00", "ko-KR");
        assert!(ko.period_first && !ko.period.is_empty(), "{ko:?}");
    }

    #[test]
    fn survives_bad_settings() {
        assert_eq!(time(&at("2026-06-06T14:05:00", "not a locale")), ("02", ":", "05", "PM", false));
        assert_eq!(now("Not/AZone").time_zone(), ZonedDateTime::now().time_zone());
        assert_eq!(now("Asia/Tokyo").offset().seconds(), 9 * 3600);
    }
}
