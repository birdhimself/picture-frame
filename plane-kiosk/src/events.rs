//! The backend's event stream, which drives everything on screen.

use std::io::{self, BufRead};
use std::time::Duration;

use serde::Deserialize;

use crate::http::Server;

/// The server pings every 30 s, so a longer silence means a dead stream.
const SILENCE: Duration = Duration::from_secs(75);

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Kiosk {
    pub version: String,
    pub locale: String,
    pub hide_clock_date: bool,
    pub timezone: String,
    #[serde(deserialize_with = "null_as_default")]
    pub sensors: Vec<String>,
    pub weather: bool,
    pub labels: Labels,
    pub margins: Margins,
    /// The connector to use, e.g. `HDMI-A-1`.
    pub output: String,
    /// How much of a photo may be cut off, in percent.
    #[serde(default = "no_crop_limit")]
    pub max_crop: u32,
    /// A video mode such as `1920x1280@59`; empty for the screen's own choice.
    pub mode: String,
    /// The screen's shape, such as `3:2`, if it stretches the picture.
    pub shape: String,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Labels {
    pub outside: String,
    pub inside: String,
    pub humidity: String,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Margins {
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
    pub left: u32,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Sensor {
    pub device_id: String,
    #[serde(default)]
    pub role: String,
    pub kind: String,
    pub value: f64,
    pub timestamp: jiff::Timestamp,
}

impl Sensor {
    /// Role (or device) and kind, e.g. `inside:temperature`.
    pub fn key(&self) -> String {
        let source = if self.role.is_empty() { &self.device_id } else { &self.role };
        format!("{source}:{}", self.kind)
    }
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Weather {
    pub icon_code: String,
    pub temp: f64,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Image {
    #[serde(deserialize_with = "null_as_default")]
    pub names: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Screen {
    pub on: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A new stream: what follows is a full snapshot.
    Connected,
    Kiosk(Kiosk),
    Sensor(Sensor),
    Weather(Weather),
    Image(Image),
    Screen(Screen),
    Ready,
}

/// For a backend that doesn't have the setting yet.
fn no_crop_limit() -> u32 {
    100
}

/// Go encodes a nil slice as null.
fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::deserialize(deserializer)?.unwrap_or_default())
}

/// Reads the stream forever, reconnecting whenever it ends.
pub fn follow(server: &Server, mut on_event: impl FnMut(Event)) -> ! {
    let mut connected = true;
    loop {
        let stream = server.get("/events", SILENCE).and_then(|body| {
            connected = true;
            on_event(Event::Connected);
            read(body, &mut on_event)
        });
        // Said once, not for every attempt while the backend is away.
        if std::mem::take(&mut connected) {
            let reason = stream.err().map_or("the backend closed it".into(), |err| err.to_string());
            eprintln!("events: no connection, will keep trying: {reason}");
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

fn read(body: impl BufRead, on_event: &mut impl FnMut(Event)) -> io::Result<()> {
    let mut kind = String::new();
    let mut data = String::new();
    for line in body.lines() {
        let line = line?;
        if let Some(value) = line.strip_prefix("event:") {
            kind = value.trim().to_owned();
        } else if let Some(value) = line.strip_prefix("data:") {
            data.push_str(value.trim());
        } else if line.is_empty() {
            match parse(&kind, &data) {
                Ok(Some(event)) => on_event(event),
                Ok(None) => {}
                Err(err) => eprintln!("events: bad {kind} event: {err}"),
            }
            kind.clear();
            data.clear();
        }
    }
    Ok(())
}

fn parse(kind: &str, data: &str) -> serde_json::Result<Option<Event>> {
    Ok(Some(match kind {
        "kiosk" => Event::Kiosk(serde_json::from_str(data)?),
        "sensor" => Event::Sensor(serde_json::from_str(data)?),
        "weather" => Event::Weather(serde_json::from_str(data)?),
        "image" => Event::Image(serde_json::from_str(data)?),
        "screen" => Event::Screen(serde_json::from_str(data)?),
        "ready" => Event::Ready,
        _ => return Ok(None),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_events_and_skips_unknown_and_broken_ones() {
        let stream = "id: 1\nevent: image\ndata: {\"names\":[\"a.jpg\",\"b.jpg\"]}\n\n\
                      event: ping\ndata: {}\n\n\
                      event: image\ndata: {broken\n\n\
                      event: image\ndata: {\"names\":null}\n\n\
                      event: kiosk\ndata: {\"version\":\"v1\",\"sensors\":null,\"margins\":{\"top\":5}}\n\n\
                      event: ready\ndata: {}\n\n";
        let mut events = Vec::new();
        read(stream.as_bytes(), &mut |event| events.push(event)).unwrap();
        assert_eq!(
            events,
            [
                Event::Image(Image { names: vec!["a.jpg".into(), "b.jpg".into()] }),
                Event::Image(Image { names: vec![] }),
                Event::Kiosk(Kiosk {
                    version: "v1".into(),
                    margins: Margins { top: 5, ..Default::default() },
                    max_crop: 100,
                    ..Default::default()
                }),
                Event::Ready,
            ]
        );
    }

    #[test]
    fn sensor_key_prefers_the_role() {
        let json = r#"{"device_id":"d1","role":"inside","kind":"temperature","value":21.5,"timestamp":"2026-12-25T17:00:00.5+01:00"}"#;
        let Ok(Some(Event::Sensor(mut sensor))) = parse("sensor", json) else { panic!("no sensor") };
        assert_eq!(sensor.key(), "inside:temperature");
        sensor.role.clear();
        assert_eq!(sensor.key(), "d1:temperature");
    }
}
