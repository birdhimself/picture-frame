//! Shows pictures through the display hardware's own layers ("planes"). The
//! hardware blends them on their way to the screen, so a fade costs neither
//! processor nor GPU time; it only takes a new opacity for every frame.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::path::PathBuf;
use std::sync::Arc;

use drm::ClientCapability;
use drm::Device as _;
use drm::buffer::{Buffer as _, DrmFourcc};
use drm::control::atomic::AtomicModeReq;
use drm::control::dumbbuffer::DumbBuffer;
use drm::control::property::Value;
use drm::control::{
    AtomicCommitFlags, Device as _, Mode, ModeTypeFlags, PlaneType, connector, crtc, framebuffer, plane, property,
};

use crate::layer::Layer;
use crate::photo::Size;

/// What's on screen, from back to front. Photos cover the stage.
#[derive(Default)]
pub struct Scene<'a> {
    pub lower: Option<&'a Picture>,
    /// With its opacity, from 0 to 1.
    pub upper: Option<(&'a Picture, f32)>,
    pub overlay: Option<&'a Picture>,
}

/// An image the display can show, and where its top left corner goes.
pub struct Picture {
    memory: Memory,
    pub size: Size,
    pub pitch: usize,
    pub left: u32,
    pub top: u32,
}

enum Memory {
    Display { card: Card, buffer: DumbBuffer, framebuffer: framebuffer::Handle },
    Heap(Vec<u8>),
}

impl Picture {
    /// Gives access to the pixels, which may be slow to read.
    pub fn write<T>(&mut self, f: impl FnOnce(&mut [u8]) -> T) -> io::Result<T> {
        match &mut self.memory {
            Memory::Display { card, buffer, .. } => Ok(f(&mut card.map_dumb_buffer(buffer)?)),
            Memory::Heap(bytes) => Ok(f(bytes)),
        }
    }

    pub fn copy_from(&mut self, layer: &Layer) -> io::Result<()> {
        let pitch = self.pitch;
        self.write(|bytes| {
            for (to, from) in bytes.chunks_exact_mut(pitch).zip(layer.pixels.chunks_exact(layer.width as usize)) {
                to[..from.len() * 4].copy_from_slice(from.as_flattened());
            }
        })
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        if let Memory::Display { card, buffer, framebuffer } = &self.memory {
            // Nothing sensible can be done if this fails.
            let _ = card.destroy_framebuffer(*framebuffer);
            let _ = card.destroy_dumb_buffer(*buffer);
        }
    }
}

pub enum Display {
    Screen(Screen),
    /// Writes what would be on screen to a PNG file; for development.
    Preview { size: Size, file: PathBuf },
}

impl Display {
    pub fn size(&self) -> Size {
        match self {
            Display::Screen(screen) => {
                let (width, height) = screen.mode.size();
                Size { width: width.into(), height: height.into() }
            }
            Display::Preview { size, .. } => *size,
        }
    }

    /// Makes a black picture, or a clear one if it is `transparent`.
    pub fn picture(&self, size: Size, left: u32, top: u32, transparent: bool) -> io::Result<Picture> {
        let (memory, pitch) = match self {
            Display::Screen(screen) => screen.allocate(size, transparent)?,
            Display::Preview { .. } => {
                let pitch = size.width as usize * 4;
                (Memory::Heap(vec![0; pitch * size.height as usize]), pitch)
            }
        };
        Ok(Picture { memory, size, pitch, left, top })
    }

    /// Shows a scene, and waits until it's on screen.
    pub fn show(&mut self, scene: &Scene) -> io::Result<()> {
        match self {
            Display::Screen(screen) => screen.show(scene),
            Display::Preview { size, file } => preview(scene, *size).save(file).map_err(io::Error::other),
        }
    }

    pub fn set_power(&mut self, on: bool) -> io::Result<()> {
        match self {
            Display::Screen(screen) => screen.set_power(on),
            Display::Preview { .. } => Ok(()),
        }
    }
}

fn preview(scene: &Scene, size: Size) -> image::RgbImage {
    let mut image = image::RgbImage::new(size.width, size.height);
    let mut blend = |picture: &Picture, opacity: f32, transparent: bool| {
        let Memory::Heap(bytes) = &picture.memory else { return };
        for (i, pixel) in bytes.chunks_exact(4).enumerate() {
            let i = i as u32;
            let (x, y) = (picture.left + i % picture.size.width, picture.top + i / picture.size.width);
            let alpha = if transparent { f32::from(pixel[3]) / 255.0 } else { 1.0 };
            for (to, from) in image.get_pixel_mut(x, y).0.iter_mut().zip([pixel[2], pixel[1], pixel[0]]) {
                *to = (f32::from(from) * opacity + f32::from(*to) * (1.0 - alpha * opacity)).round() as u8;
            }
        }
    };
    if let Some(picture) = scene.lower {
        blend(picture, 1.0, false);
    }
    if let Some((picture, opacity)) = scene.upper {
        blend(picture, opacity, false);
    }
    if let Some(picture) = scene.overlay {
        blend(picture, 1.0, true);
    }
    image
}

#[derive(Clone)]
struct Card(Arc<File>);

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl drm::Device for Card {}
impl drm::control::Device for Card {}

pub struct Screen {
    card: Card,
    connector: connector::Handle,
    crtc: crtc::Handle,
    mode: Mode,
    lower: Plane,
    upper: Plane,
    overlay: Plane,
    /// Every other plane that might still show something.
    others: Vec<Plane>,
    /// Stands in for a missing lower picture on displays that insist on one.
    backdrop: Option<Picture>,
}

struct Plane {
    handle: plane::Handle,
    kind: u64,
    zpos: u64,
    properties: Properties,
}

/// The settings of a display part, by name.
struct Properties(Vec<(String, property::Handle, u64)>);

impl Properties {
    fn of(card: &Card, handle: impl drm::control::ResourceHandle) -> io::Result<Self> {
        let mut list = Vec::new();
        for (id, value) in card.get_properties(handle)? {
            let info = card.get_property(id)?;
            list.push((info.name().to_string_lossy().into_owned(), id, value));
        }
        Ok(Properties(list))
    }

    fn get(&self, name: &str) -> io::Result<(property::Handle, u64)> {
        let found = self.0.iter().find(|(n, ..)| n == name).map(|(_, id, value)| (*id, *value));
        found.ok_or_else(|| io::Error::other(format!("the display has no {name} setting")))
    }

    fn id(&self, name: &str) -> io::Result<property::Handle> {
        self.get(name).map(|(id, _)| id)
    }
}

impl Screen {
    /// Takes over the screen on the connector named `output`, or the first one
    /// connected if that has none. Lights it up only if `on`.
    pub fn open(output: &str, on: bool) -> io::Result<Self> {
        let mut last = io::Error::other("found no display hardware");
        for index in 0..8 {
            let path = format!("/dev/dri/card{index}");
            let file = match OpenOptions::new().read(true).write(true).open(&path) {
                Ok(file) => file,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => {
                    last = io::Error::other(format!("{path}: {err}"));
                    continue;
                }
            };
            match Self::start(Card(Arc::new(file)), output, on) {
                Ok(screen) => return Ok(screen),
                Err(err) => last = io::Error::other(format!("{path}: {err}")),
            }
        }
        Err(last)
    }

    fn start(card: Card, output: &str, on: bool) -> io::Result<Self> {
        card.set_client_capability(ClientCapability::UniversalPlanes, true)?;
        card.set_client_capability(ClientCapability::Atomic, true)?;

        let resources = card.resource_handles()?;
        let connected: Vec<_> = resources
            .connectors()
            .iter()
            .filter_map(|handle| card.get_connector(*handle, true).ok())
            .filter(|info| info.state() == connector::State::Connected && !info.modes().is_empty())
            .collect();
        let connector = connected
            .iter()
            .find(|info| name(info) == output)
            .or(connected.first())
            .ok_or_else(|| io::Error::other("no screen is connected"))?;
        println!("display: using {} (configured: {output:?})", name(connector));
        let preferred = |mode: &&Mode| mode.mode_type().contains(ModeTypeFlags::PREFERRED);
        let mode = *connector.modes().iter().find(preferred).unwrap_or(&connector.modes()[0]);
        let crtc = connector
            .encoders()
            .iter()
            .filter_map(|handle| card.get_encoder(*handle).ok())
            .find_map(|encoder| resources.filter_crtcs(encoder.possible_crtcs()).first().copied())
            .ok_or_else(|| io::Error::other("the screen can't be driven"))?;

        let mut planes = Vec::new();
        for handle in card.plane_handles()? {
            let info = card.get_plane(handle)?;
            if resources.filter_crtcs(info.possible_crtcs()).contains(&crtc) {
                let properties = Properties::of(&card, handle)?;
                let kind = properties.get("type")?.1;
                let zpos = properties.get("zpos").map_or(0, |(_, value)| value);
                planes.push(Plane { handle, kind, zpos, properties });
            }
        }
        planes.sort_by_key(|plane| (plane.zpos, u32::from(plane.handle)));
        let mut take = |kind: PlaneType| {
            let index = planes.iter().position(|plane| plane.kind == kind as u64);
            index.map(|index| planes.remove(index)).ok_or_else(|| io::Error::other("the display has too few layers"))
        };
        let lower = take(PlaneType::Primary)?;
        let upper = take(PlaneType::Overlay)?;
        let overlay = take(PlaneType::Overlay)?;
        if upper.properties.id("alpha").is_err() {
            eprintln!("this display can't mix layers, so slides will change without a fade");
        }

        let mut screen = Screen {
            card,
            connector: connector.handle(),
            crtc,
            mode,
            lower,
            upper,
            overlay,
            others: planes,
            backdrop: None,
        };
        screen.set_mode(on)?;
        Ok(screen)
    }

    fn set_mode(&mut self, on: bool) -> io::Result<()> {
        let request = |screen: &Self| -> io::Result<AtomicModeReq> {
            let connector = Properties::of(&screen.card, screen.connector)?;
            let crtc = Properties::of(&screen.card, screen.crtc)?;
            let mut request = AtomicModeReq::new();
            request.add_property(screen.connector, connector.id("CRTC_ID")?, Value::CRTC(Some(screen.crtc)));
            request.add_property(screen.crtc, crtc.id("MODE_ID")?, screen.card.create_property_blob(&screen.mode)?);
            request.add_property(screen.crtc, crtc.id("ACTIVE")?, Value::Boolean(on));
            for plane in &screen.others {
                plane.hide(&mut request)?;
            }
            screen.arrange(&mut request, &Scene::default())?;
            Ok(request)
        };
        if self.card.atomic_commit(AtomicCommitFlags::ALLOW_MODESET, request(self)?).is_ok() {
            return Ok(());
        }
        let (width, height) = self.mode.size();
        let size = Size { width: width.into(), height: height.into() };
        let (memory, pitch) = self.allocate(size, false)?;
        self.backdrop = Some(Picture { memory, size, pitch, left: 0, top: 0 });
        self.card.atomic_commit(AtomicCommitFlags::ALLOW_MODESET, request(self)?)
    }

    fn allocate(&self, size: Size, transparent: bool) -> io::Result<(Memory, usize)> {
        let format = if transparent { DrmFourcc::Argb8888 } else { DrmFourcc::Xrgb8888 };
        let mut buffer = self.card.create_dumb_buffer((size.width, size.height), format, 32)?;
        self.card.map_dumb_buffer(&mut buffer)?.fill(0);
        let depth = if transparent { 32 } else { 24 };
        let framebuffer = self.card.add_framebuffer(&buffer, depth, 32)?;
        let pitch = buffer.pitch() as usize;
        Ok((Memory::Display { card: self.card.clone(), buffer, framebuffer }, pitch))
    }

    fn arrange(&self, request: &mut AtomicModeReq, scene: &Scene) -> io::Result<()> {
        self.lower.set(request, self.crtc, scene.lower.or(self.backdrop.as_ref()), 1.0)?;
        self.upper.set(request, self.crtc, scene.upper.map(|(picture, _)| picture), scene.upper.map_or(1.0, |u| u.1))?;
        self.overlay.set(request, self.crtc, scene.overlay, 1.0)
    }

    fn show(&self, scene: &Scene) -> io::Result<()> {
        let mut request = AtomicModeReq::new();
        self.arrange(&mut request, scene)?;
        // Without NONBLOCK this returns once the frame is out, which paces fades.
        self.card.atomic_commit(AtomicCommitFlags::empty(), request)
    }

    fn set_power(&self, on: bool) -> io::Result<()> {
        let mut request = AtomicModeReq::new();
        let active = Properties::of(&self.card, self.crtc)?.id("ACTIVE")?;
        request.add_property(self.crtc, active, Value::Boolean(on));
        self.card.atomic_commit(AtomicCommitFlags::ALLOW_MODESET, request)
    }
}

/// A connector's name as the kernel and the backend have it.
fn name(info: &connector::Info) -> String {
    format!("{}-{}", info.interface().as_str(), info.interface_id())
}

impl Plane {
    fn hide(&self, request: &mut AtomicModeReq) -> io::Result<()> {
        request.add_property(self.handle, self.properties.id("FB_ID")?, Value::Framebuffer(None));
        request.add_property(self.handle, self.properties.id("CRTC_ID")?, Value::CRTC(None));
        Ok(())
    }

    fn set(
        &self,
        request: &mut AtomicModeReq,
        crtc: crtc::Handle,
        picture: Option<&Picture>,
        opacity: f32,
    ) -> io::Result<()> {
        let Some(picture) = picture else { return self.hide(request) };
        let Memory::Display { framebuffer, .. } = &picture.memory else {
            return Err(io::Error::other("not a picture of this display"));
        };
        let (width, height) = (u64::from(picture.size.width), u64::from(picture.size.height));
        request.add_property(self.handle, self.properties.id("FB_ID")?, Value::Framebuffer(Some(*framebuffer)));
        request.add_property(self.handle, self.properties.id("CRTC_ID")?, Value::CRTC(Some(crtc)));
        // The source is in 1/65536ths of a pixel.
        for (name, value) in [("SRC_X", 0), ("SRC_Y", 0), ("SRC_W", width << 16), ("SRC_H", height << 16)] {
            request.add_property(self.handle, self.properties.id(name)?, Value::UnsignedRange(value));
        }
        for (name, value) in [("CRTC_X", picture.left), ("CRTC_Y", picture.top)] {
            request.add_property(self.handle, self.properties.id(name)?, Value::SignedRange(value.into()));
        }
        for (name, value) in [("CRTC_W", width), ("CRTC_H", height)] {
            request.add_property(self.handle, self.properties.id(name)?, Value::UnsignedRange(value));
        }
        if let Ok(alpha) = self.properties.id("alpha") {
            let value = (opacity.clamp(0.0, 1.0) * 65535.0).round() as u64;
            request.add_property(self.handle, alpha, Value::UnsignedRange(value));
        }
        Ok(())
    }
}
