//! Prototype of a kiosk display without browser, compositor or GPU. It shows
//! what the backend's event stream says, just like the web kiosk at /kiosk.

mod canvas;
mod clock;
mod display;
mod events;
mod http;
mod layer;
mod mode;
mod overlay;
mod photo;
mod systemd;

use std::collections::HashMap;
use std::error::Error;
use std::io::{self, ErrorKind};
use std::mem;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use canvas::Canvas;
use display::{Display, Picture, Scene, Screen};
use events::Event;
use http::Server;
use overlay::{Overlay, Reading};
use photo::{Size, Target};

/// Matches the backend's version in a release; local builds may lack one.
const VERSION: Option<&str> = option_env!("PLANE_KIOSK_VERSION");

const FADE: Duration = Duration::from_secs(3);
const HEARTBEAT: Duration = Duration::from_secs(20);
const RETRY: Duration = Duration::from_secs(5);
/// Below this in either direction, margins are ignored; same as the web kiosk.
const MIN_OPENING: u32 = 100;
const SENSOR_STALE: Duration = Duration::from_secs(10 * 60);

fn main() -> Result<(), Box<dyn Error>> {
    let started = Instant::now();
    let mut server = Server("localhost:80".into());
    let mut preview = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            // The updater runs this to see whether a new version starts at all.
            "--health-check" => {
                println!("plane-kiosk {}", VERSION.unwrap_or("(local build)"));
                return Ok(());
            }
            "--server" => server.0 = args.next().ok_or("--server needs host:port")?,
            "--preview" => {
                let (size, file) = args.next().zip(args.next()).ok_or("--preview needs WxH and a file")?;
                let (width, height) = size.split_once('x').ok_or("--preview needs WxH")?;
                let size = Size { width: width.parse()?, height: height.parse()? };
                preview = Some(Display::Preview { size, file: file.into() });
            }
            _ => {
                let known = "--server host:port, --preview WxH file.png";
                return Err(format!("unknown argument {arg}; known: {known}").into());
            }
        }
    }

    systemd::ready();
    let (messages, inbox) = mpsc::channel();
    let (events_server, event_messages) = (server.clone(), messages.clone());
    thread::spawn(move || {
        events::follow(&events_server, |event| {
            let _ = event_messages.send(Message::Event(event));
        })
    });

    // The backend knows which screen to use, and whether it should be on: a
    // frame that restarts at night must stay dark.
    let snapshot = first_snapshot(&inbox);
    let mut settings = &events::Kiosk::default();
    let mut on = true;
    for event in &snapshot {
        match event {
            Event::Kiosk(kiosk) => settings = kiosk,
            Event::Screen(screen) => on = screen.on,
            _ => {}
        }
    }
    println!("backend: connected after {:.1?}, screen on: {on}", started.elapsed());
    let display = match preview {
        Some(preview) => preview,
        None => Display::Screen(Screen::open(&settings.output, &settings.mode, on)?),
    };
    let Size { width, height } = display.size();
    println!("display: {width}x{height} after {:.1?}", started.elapsed());

    let (requests, incoming) = mpsc::channel();
    let mut kiosk = Kiosk::new(display, on, server.clone(), requests, started);
    let latest = kiosk.latest_request.clone();
    thread::spawn(move || load_photos(&server, &incoming, &messages, &latest));

    for event in snapshot {
        kiosk.handle(event)?;
    }
    kiosk.run(&inbox)
}

/// Waits for the backend, for as long as it takes, and returns the events that
/// describe its current state.
fn first_snapshot(inbox: &Receiver<Message>) -> Vec<Event> {
    let mut events = Vec::new();
    loop {
        systemd::alive();
        match inbox.recv_timeout(HEARTBEAT) {
            // Whatever an earlier attempt got is incomplete.
            Ok(Message::Event(Event::Connected)) => events.clear(),
            Ok(Message::Event(Event::Ready)) => {
                events.push(Event::Ready);
                return events;
            }
            Ok(Message::Event(event)) => events.push(event),
            Ok(Message::Loaded { .. }) | Err(_) => {}
        }
    }
}

enum Message {
    Event(Event),
    Loaded { request: Request, result: io::Result<()> },
}

/// The part of a picture a photo goes to, and what it looks like there.
struct Pane {
    left: u32,
    top: u32,
    size: Size,
    looks: Size,
}

/// Asks for a slide to be drawn on `picture`.
struct Request {
    id: u64,
    names: Vec<String>,
    panes: Vec<Pane>,
    max_crop: u32,
    picture: Picture,
}

fn load_photos(server: &Server, requests: &Receiver<Request>, messages: &Sender<Message>, latest: &AtomicU64) {
    // SAFETY: nice() has no preconditions. On Linux it applies to this thread only.
    unsafe { libc::nice(10) };
    while let Ok(mut request) = requests.recv() {
        let result = load(server, &mut request, latest);
        if messages.send(Message::Loaded { request, result }).is_err() {
            return;
        }
    }
}

fn load(server: &Server, request: &mut Request, latest: &AtomicU64) -> io::Result<()> {
    let begin = Instant::now();
    let photos = request.names.iter().map(|name| server.get_bytes(&format!("/img/{name}"), Duration::from_secs(30)));
    let photos = photos.collect::<io::Result<Vec<_>>>()?;
    let fetched = begin.elapsed();

    let pitch = request.picture.pitch;
    request.picture.write(|bytes| {
        // The gap between a pair keeps what was there before.
        if photos.len() > 1 {
            bytes.fill(0);
        }
        for (photo, &Pane { left, top, size, looks }) in photos.iter().zip(&request.panes) {
            let target = Target { bytes, pitch, left, top, size, looks };
            photo::decode(photo, target, request.max_crop, || latest.load(Ordering::Relaxed) != request.id)?;
        }
        Ok::<_, io::Error>(())
    })??;
    let count = photos.len();
    println!("photo: {count} loaded, fetch {fetched:.1?}, decode {:.1?}", begin.elapsed() - fetched);
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum Front {
    Nothing,
    Lower,
    Upper,
}

struct Kiosk {
    display: Display,
    server: Server,
    requests: Sender<Request>,
    started: Instant,

    settings: events::Kiosk,
    connected: bool,
    sensors: HashMap<String, events::Sensor>,
    weather: Option<events::Weather>,
    screen_on: bool,

    /// Two pictures take turns. Fading the upper one in or out looks the same
    /// as always fading in the new slide, and needs no copying.
    lower: Option<Picture>,
    upper: Option<Picture>,
    front: Front,
    shown: Vec<String>,
    /// The slide the backend last asked for, until it's on screen.
    wanted: Option<Vec<String>>,
    latest_request: Arc<AtomicU64>,
    /// Whether the photo thread has the hidden picture.
    loading: bool,
    retry_at: Option<Instant>,

    /// The overlay on screen, a spare one to draw the next on, and its content.
    overlay: Option<Picture>,
    spare_overlay: Option<Picture>,
    drawn: Option<(Overlay, Canvas)>,
}

impl Kiosk {
    fn new(display: Display, screen_on: bool, server: Server, requests: Sender<Request>, started: Instant) -> Self {
        Kiosk {
            display,
            server,
            requests,
            started,
            settings: events::Kiosk::default(),
            connected: false,
            sensors: HashMap::new(),
            weather: None,
            screen_on,
            lower: None,
            upper: None,
            front: Front::Nothing,
            shown: Vec::new(),
            wanted: None,
            latest_request: Arc::default(),
            loading: false,
            retry_at: None,
            overlay: None,
            spare_overlay: None,
            drawn: None,
        }
    }

    fn run(&mut self, inbox: &Receiver<Message>) -> Result<(), Box<dyn Error>> {
        let mut next_beat = Instant::now() + HEARTBEAT;
        loop {
            systemd::alive();
            let mut wake = next_beat.min(Instant::now() + until_next_minute());
            if let Some(retry_at) = self.retry_at {
                wake = wake.min(retry_at);
            }
            let message = match inbox.recv_timeout(wake.saturating_duration_since(Instant::now())) {
                Ok(message) => Some(message),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return Err("a background thread stopped".into()),
            };
            // Take in everything that's waiting before drawing: a new
            // connection starts with a burst of events.
            let messages = message.into_iter().chain(std::iter::from_fn(|| inbox.try_recv().ok()));
            for message in messages.collect::<Vec<_>>() {
                match message {
                    Message::Event(event) => self.handle(event)?,
                    Message::Loaded { request, result } => self.loaded(request, result)?,
                }
            }
            if self.retry_at.is_some_and(|at| at <= Instant::now()) {
                self.retry_at = None;
                self.request_wanted()?;
            }
            if next_beat <= Instant::now() {
                next_beat = Instant::now() + HEARTBEAT;
                self.beat();
            }
            self.update_overlay()?;
        }
    }

    fn handle(&mut self, event: Event) -> io::Result<()> {
        match event {
            Event::Connected => {
                self.sensors.clear();
                self.weather = None;
            }
            Event::Kiosk(settings) => {
                let version = &self.settings.version;
                if !version.is_empty() && *version != settings.version {
                    // An update replaces this program as well. Checked before
                    // the next heartbeat, which tells the backend that the new
                    // version works.
                    println!("backend: updated to {}, restarting", settings.version);
                    std::process::exit(0);
                }
                let previous = mem::replace(&mut self.settings, settings);
                let screen = |settings: &events::Kiosk| (settings.mode.clone(), settings.output.clone());
                if self.connected && screen(&self.settings) != screen(&previous) {
                    println!("display: new screen settings, restarting");
                    std::process::exit(0);
                }
                if (self.settings.margins, &self.settings.shape) != (previous.margins, &previous.shape) {
                    self.reset_stage()?;
                    self.beat(); // pairs depend on the shape
                } else if self.settings.max_crop != previous.max_crop && !self.shown.is_empty() {
                    // Draw the current slide again, and fade over to that.
                    let shown = mem::take(&mut self.shown);
                    self.wanted.get_or_insert(shown);
                    self.request_wanted()?;
                }
            }
            Event::Sensor(sensor) => {
                self.sensors.insert(sensor.key(), sensor);
            }
            // An empty icon marks a failed poll.
            Event::Weather(weather) => self.weather = Some(weather).filter(|w| !w.icon_code.is_empty()),
            Event::Image(image) => {
                if !image.names.is_empty() {
                    self.wanted = Some(image.names);
                    self.request_wanted()?;
                }
            }
            Event::Screen(screen) => {
                if screen.on != self.screen_on {
                    self.screen_on = screen.on;
                    self.display.set_power(screen.on)?;
                    if screen.on {
                        self.show()?;
                    }
                }
            }
            Event::Ready => {
                self.connected = true;
                self.beat();
            }
        }
        Ok(())
    }

    fn beat(&self) {
        if self.settings.version.is_empty() {
            return;
        }
        let Size { width, height } = self.canvas().size;
        let version = VERSION.unwrap_or(&self.settings.version);
        let path = format!("/api/heartbeat?version={version}&width={width}&height={height}");
        let server = self.server.clone();
        thread::spawn(move || {
            if let Err(err) = server.post(&path) {
                eprintln!("http: {err}");
            }
        });
    }

    // --- Layout ---

    fn canvas(&self) -> Canvas {
        Canvas::new(self.display.size(), &self.settings.shape)
    }

    /// The part of the screen the margins leave over: left and top in the real
    /// picture, and its size.
    fn stage(&self) -> (u32, u32, Canvas) {
        let canvas = self.canvas();
        let opening = |size: u32, before: u32, after: u32| size.saturating_sub(before).saturating_sub(after);
        let margins = self.settings.margins;
        let width = opening(canvas.size.width, margins.left, margins.right);
        let height = opening(canvas.size.height, margins.top, margins.bottom);
        if width.min(height) < MIN_OPENING {
            return (0, 0, canvas);
        }
        let size = Size { width, height };
        let (left, top, real) = canvas.place(margins.left, margins.top, size);
        (left, top, Canvas { size, real })
    }

    /// Where the photos of a slide go within the stage.
    fn panes(&self, count: usize) -> Vec<Pane> {
        let (.., stage) = self.stage();
        let pane = |left: u32, top: u32, looks: Size| {
            let (left, top, size) = stage.place(left, top, looks);
            Pane { left, top, size, looks }
        };
        let whole = stage.size;
        if count < 2 {
            return vec![pane(0, 0, whole)];
        }
        let gap = (overlay::rem(whole) / 2.0).round() as u32;
        if overlay::portrait(whole) {
            let half = Size { height: (whole.height - gap) / 2, ..whole };
            vec![pane(0, 0, half), pane(0, whole.height - half.height, half)]
        } else {
            let half = Size { width: (whole.width - gap) / 2, ..whole };
            vec![pane(0, 0, half), pane(whole.width - half.width, 0, half)]
        }
    }

    /// Starts over with pictures of the right size.
    fn reset_stage(&mut self) -> io::Result<()> {
        self.front = Front::Nothing;
        self.wanted.get_or_insert(mem::take(&mut self.shown));
        self.show()?;
        (self.lower, self.upper) = (None, None);
        self.latest_request.fetch_add(1, Ordering::Relaxed);
        if self.wanted.as_ref().is_some_and(|names| names.is_empty()) {
            self.wanted = None;
        }
        self.request_wanted()
    }

    // --- Slides ---

    /// Loads the wanted slide into the picture that isn't shown. If that is
    /// still being drawn on, loaded() calls this again.
    fn request_wanted(&mut self) -> io::Result<()> {
        let Some(names) = self.wanted.clone().filter(|names| *names != self.shown) else {
            self.wanted = None;
            return Ok(());
        };
        let id = self.latest_request.fetch_add(1, Ordering::Relaxed) + 1;
        if self.loading {
            return Ok(());
        }
        let (left, top, stage) = self.stage();
        let hidden = if self.front == Front::Lower { &mut self.upper } else { &mut self.lower };
        let picture = match hidden.take() {
            Some(picture) => picture,
            None => self.display.picture(stage.real, left, top, false)?,
        };
        self.loading = true;
        let panes = self.panes(names.len());
        let _ = self.requests.send(Request { id, names, panes, max_crop: self.settings.max_crop, picture });
        Ok(())
    }

    fn loaded(&mut self, request: Request, result: io::Result<()>) -> io::Result<()> {
        self.loading = false;
        let Request { id, names, picture, .. } = request;
        let (left, top, stage) = self.stage();
        let fits = (picture.left, picture.top, picture.size) == (left, top, stage.real);
        if fits {
            let hidden = if self.front == Front::Lower { &mut self.upper } else { &mut self.lower };
            *hidden = Some(picture);
        }
        if !fits || id != self.latest_request.load(Ordering::Relaxed) {
            return self.request_wanted(); // a newer slide is waiting
        }
        if let Err(err) = result {
            if err.kind() != ErrorKind::Interrupted {
                eprintln!("photo: {names:?}: {err}");
            }
            // Deleted or broken. Keep the current slide, unless there is none.
            if self.front == Front::Nothing {
                self.retry_at = Some(Instant::now() + RETRY);
            } else {
                self.wanted = None;
            }
            return Ok(());
        }

        self.wanted = None;
        self.shown = names;
        match self.front {
            Front::Nothing => {
                self.front = Front::Lower;
                self.show()?;
                println!("first photo after {:.1?}", self.started.elapsed());
            }
            Front::Lower => self.fade(Front::Upper)?,
            Front::Upper => self.fade(Front::Lower)?,
        }
        Ok(())
    }

    fn fade(&mut self, to: Front) -> io::Result<()> {
        let (begin, cpu) = (Instant::now(), cpu_time());
        let mut frames = 0;
        let (mut last, mut longest) = (begin, Duration::ZERO);
        loop {
            let progress = (begin.elapsed().as_secs_f32() / FADE.as_secs_f32()).min(1.0);
            // Slow at both ends.
            let eased = progress * progress * (3.0 - 2.0 * progress);
            if progress >= 1.0 || !self.screen_on {
                break;
            }
            let opacity = if to == Front::Upper { eased } else { 1.0 - eased };
            let upper = self.upper.as_ref().map(|picture| (picture, opacity));
            let scene = Scene { lower: self.lower.as_ref(), upper, overlay: self.overlay.as_ref() };
            if let Err(err) = self.display.show(&scene) {
                eprintln!("fade: {err}; switching without one");
                break;
            }
            if let Display::Preview { .. } = self.display {
                break; // a file can't show a fade
            }
            frames += 1;
            longest = longest.max(last.elapsed());
            last = Instant::now();
        }
        self.front = to;
        self.show()?;
        let seconds = begin.elapsed().as_secs_f64();
        let rate = f64::from(frames) / seconds;
        let busy = 100.0 * (cpu_time() - cpu).as_secs_f64() / seconds;
        println!(
            "fade: {frames} frames, {rate:.0} fps, longest frame {longest:.0?}, {busy:.0} % CPU, {} MB resident",
            resident_mb()
        );
        Ok(())
    }

    /// Shows the current slide and overlay, without the hidden picture.
    fn show(&mut self) -> io::Result<()> {
        if !self.screen_on {
            return Ok(());
        }
        let scene = Scene {
            lower: self.lower.as_ref().filter(|_| self.front == Front::Lower),
            upper: self.upper.as_ref().filter(|_| self.front == Front::Upper).map(|picture| (picture, 1.0)),
            overlay: self.overlay.as_ref(),
        };
        self.display.show(&scene)
    }

    // --- Overlay ---

    fn update_overlay(&mut self) -> io::Result<()> {
        if !self.connected {
            return Ok(());
        }
        let (left, top, stage) = self.stage();
        let content = self.overlay_content();
        if self.drawn.as_ref().is_some_and(|(drawn, size)| (drawn, size) == (&content, &stage)) {
            return Ok(());
        }
        let layer = content.draw(stage);
        self.drawn = Some((content, stage));

        let next = match layer {
            Some(layer) => {
                let size = Size { width: layer.width, height: layer.height };
                let top = top + stage.real.height - size.height;
                let fits = |spare: &Picture| (spare.left, spare.top, spare.size) == (left, top, size);
                let mut picture = match self.spare_overlay.take().filter(fits) {
                    Some(spare) => spare,
                    None => self.display.picture(size, left, top, true)?,
                };
                picture.copy_from(&layer)?;
                Some(picture)
            }
            None => None,
        };
        let previous = mem::replace(&mut self.overlay, next);
        self.show()?;
        self.spare_overlay = previous;
        Ok(())
    }

    fn overlay_content(&self) -> Overlay {
        let settings = &self.settings;
        let now = clock::now(&settings.timezone);
        let configured = |key: &str| settings.sensors.iter().any(|sensor| sensor == key);
        let mut readings = Vec::new();
        if settings.weather || configured("outside:temperature") {
            let outside = self.reading("outside:temperature").or(self.weather.as_ref().map(|w| w.temp));
            let icon = weather_icon(self.weather.as_ref().map_or("", |w| &w.icon_code));
            readings.push(Reading {
                value: display(outside, 1, "°"),
                label: settings.labels.outside.to_uppercase(),
                icon: settings.weather.then_some(icon),
                least_width: 15.0,
            });
        }
        if configured("inside:temperature") {
            readings.push(Reading {
                value: display(self.reading("inside:temperature"), 1, "°"),
                label: settings.labels.inside.to_uppercase(),
                icon: None,
                least_width: 8.0,
            });
        }
        if configured("inside:humidity") {
            readings.push(Reading {
                value: display(self.reading("inside:humidity"), 0, "%"),
                label: settings.labels.humidity.to_uppercase(),
                icon: None,
                least_width: 7.5,
            });
        }
        let clock = (!settings.hide_clock_date).then(|| clock::format(&now, &settings.locale));
        Overlay { clock, readings, minute: now.minute() as u8 }
    }

    fn reading(&self, key: &str) -> Option<f64> {
        let sensor = self.sensors.get(key)?;
        let age = jiff::Timestamp::now().duration_since(sensor.timestamp);
        (age.unsigned_abs() <= SENSOR_STALE || age.is_negative()).then_some(sensor.value)
    }
}

fn until_next_minute() -> Duration {
    let now = jiff::ZonedDateTime::now();
    let into_minute = now.second() as u64 * 1000 + now.millisecond() as u64;
    Duration::from_millis(60_000 - into_minute.min(59_990))
}

fn display(value: Option<f64>, decimals: usize, unit: &str) -> String {
    match value {
        Some(value) => format!("{value:.decimals$}{unit}"),
        None => format!("--{unit}"),
    }
}

/// The icon for an OpenWeatherMap code; unknown ones get a clear sky.
fn weather_icon(code: &str) -> &'static [u8] {
    macro_rules! icon {
        ($name:literal) => {
            include_bytes!(concat!("../assets/icons/", $name, ".svg"))
        };
    }
    match code {
        "01n" => icon!("clear-night"),
        "02d" => icon!("partly-cloudy-day"),
        "02n" => icon!("partly-cloudy-night"),
        "03d" | "03n" => icon!("cloudy"),
        "04d" => icon!("overcast-day"),
        "04n" => icon!("overcast-night"),
        "09d" | "09n" => icon!("drizzle"),
        "10d" | "10n" => icon!("rain"),
        "11d" => icon!("thunderstorms-day"),
        "11n" => icon!("thunderstorms-night"),
        "13d" | "13n" => icon!("snow"),
        "50d" | "50n" => icon!("mist"),
        _ => icon!("clear-day"),
    }
}

/// Processor time this process has used so far.
fn cpu_time() -> Duration {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `time` is valid for writes, and this clock always exists on Linux.
    unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut time) };
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

fn resident_mb() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = status.lines().find_map(|line| line.strip_prefix("VmRSS:"));
    line.and_then(|line| line.trim().strip_suffix(" kB")?.trim().parse::<u64>().ok()).unwrap_or(0) / 1024
}
