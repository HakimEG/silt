//! Input to the person's desktop as an EI sender, on the EIS connection a
//! portal's `ConnectToEIS` gives. The compositor decides which devices a
//! sender gets: an absolute pointer whose regions are the shared windows,
//! buttons, a wheel and a keyboard with the person's keymap, and on newer
//! compositors a text device that types any string.

use std::collections::HashMap;
use std::os::fd::{AsFd as _, OwnedFd};
use std::os::unix::fs::FileExt as _;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use reis::ei;
use reis::event::{DeviceCapability, EiEvent, EiEventConverter};

use super::keymap::Keys;

#[derive(Debug, thiserror::Error)]
pub enum EisError {
    #[error("the input connection failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("the input connection failed: {0}")]
    Protocol(String),
    #[error("the compositor ended the input connection: {0}")]
    Disconnected(String),
    #[error("the compositor gave no {0} to send input with")]
    NoDevice(&'static str),
    #[error("input is paused: the compositor isn't taking it now, as while the screen is locked")]
    Paused,
    #[error("no key on the person's keyboard layout types {0:?}")]
    NoKey(String),
    #[error("Silt can't tell where that window is to point at it")]
    NoRegion,
    #[error(transparent)]
    Keymap(#[from] super::keymap::KeymapError),
}

/// evdev's codes for the pointer's buttons.
pub mod button {
    pub const LEFT: u32 = 0x110;
    pub const RIGHT: u32 = 0x111;
    pub const MIDDLE: u32 = 0x112;
    pub const SIDE: u32 = 0x113;
    pub const EXTRA: u32 = 0x114;
}

/// The wheel's notch, in EI's units.
const NOTCH: i32 = 120;
/// How long to wait for the compositor's devices.
const DEVICES_WAIT: Duration = Duration::from_secs(5);

/// A part of the compositor's space a pointer reaches, as EIS gives it.
#[derive(Debug, Clone, PartialEq)]
pub struct Region {
    pub mapping_id: Option<String>,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

struct Emulated {
    device: reis::event::Device,
    resumed: bool,
    emulating: bool,
}

struct Eis {
    context: ei::Context,
    converter: EiEventConverter,
    devices: Vec<Emulated>,
    keys: HashMap<String, Keys>,
    sequence: u32,
    ended: Option<String>,
}

impl Eis {
    /// Says hello on `socket`, then waits for the pointer and keyboard.
    fn connect(socket: OwnedFd) -> Result<Self, EisError> {
        let context = ei::Context::new(UnixStream::from(socket))?;
        let handshake = reis::handshake::ei_handshake_blocking(&context, "silt", ei::handshake::ContextType::Sender)
            .map_err(|error| EisError::Protocol(error.to_string()))?;
        let converter = EiEventConverter::new(&context, handshake);
        let mut input = Self { context, converter, devices: Vec::new(), keys: HashMap::new(), sequence: 0, ended: None };
        let until = Instant::now() + DEVICES_WAIT;
        while !(input.has(DeviceCapability::PointerAbsolute) && input.has(DeviceCapability::Keyboard)) {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            input.pump(left.min(Duration::from_millis(100)))?;
        }
        Ok(input)
    }

    fn has(&self, capability: DeviceCapability) -> bool {
        self.devices.iter().any(|emulated| emulated.resumed && emulated.device.has_capability(capability))
    }

    /// Reads what the compositor sent, waiting up to `wait` for it.
    fn pump(&mut self, wait: Duration) -> Result<(), EisError> {
        if let Some(why) = &self.ended {
            return Err(EisError::Disconnected(why.clone()));
        }
        if readable(self.context.as_fd(), wait)
            && let Err(error) = self.context.read()
        {
            self.ended = Some(error.to_string());
            return Err(EisError::Disconnected(error.to_string()));
        }
        while let Some(pending) = self.context.pending_event() {
            match pending {
                reis::PendingRequestResult::Request(event) => {
                    self.converter.handle_event(event).map_err(|error| EisError::Protocol(error.to_string()))?;
                }
                reis::PendingRequestResult::ParseError(error) => return Err(EisError::Protocol(error.to_string())),
                reis::PendingRequestResult::InvalidObject(_) => {}
            }
        }
        while let Some(event) = self.converter.next_event() {
            self.on(event)?;
        }
        Ok(())
    }

    fn on(&mut self, event: EiEvent) -> Result<(), EisError> {
        match event {
            EiEvent::SeatAdded(added) => {
                added.seat.bind_capabilities(
                    DeviceCapability::PointerAbsolute
                        | DeviceCapability::Button
                        | DeviceCapability::Scroll
                        | DeviceCapability::Keyboard
                        | DeviceCapability::Text,
                );
                self.flush()?;
            }
            EiEvent::DeviceAdded(added) => {
                if let Some(keymap) = added.device.keymap() {
                    let mut text = vec![0; keymap.size as usize];
                    std::fs::File::from(keymap.fd.try_clone()?).read_exact_at(&mut text, 0)?;
                    let name = added.device.name().unwrap_or_default().to_owned();
                    self.keys.insert(name, Keys::parse(&text)?);
                }
                self.devices.push(Emulated { device: added.device, resumed: false, emulating: false });
            }
            EiEvent::DeviceRemoved(removed) => self.devices.retain(|emulated| emulated.device != removed.device),
            EiEvent::DeviceResumed(resumed) => {
                if let Some(emulated) = self.devices.iter_mut().find(|emulated| emulated.device == resumed.device) {
                    emulated.resumed = true;
                }
            }
            EiEvent::DevicePaused(paused) => {
                if let Some(emulated) = self.devices.iter_mut().find(|emulated| emulated.device == paused.device) {
                    emulated.resumed = false;
                    emulated.emulating = false;
                }
            }
            EiEvent::Disconnected(disconnected) => {
                let why = disconnected.explanation.unwrap_or_else(|| format!("{:?}", disconnected.reason));
                self.ended = Some(why.clone());
                return Err(EisError::Disconnected(why));
            }
            _ => {}
        }
        Ok(())
    }

    fn flush(&self) -> Result<(), EisError> {
        self.context.flush().map_err(|error| EisError::Io(error.into()))
    }

    /// The device with `capability`, emulating, after reading what came.
    fn device(&mut self, capability: DeviceCapability, what: &'static str) -> Result<usize, EisError> {
        self.pump(Duration::ZERO)?;
        let Some(at) = self.devices.iter().position(|emulated| emulated.device.has_capability(capability)) else {
            return Err(EisError::NoDevice(what));
        };
        let serial = self.converter.connection().serial();
        let emulated = &mut self.devices[at];
        if !emulated.resumed {
            return Err(EisError::Paused);
        }
        if !emulated.emulating {
            self.sequence = self.sequence.wrapping_add(1);
            emulated.device.device().start_emulating(serial, self.sequence);
            emulated.emulating = true;
        }
        Ok(at)
    }

    /// Ends a batch of events on device `at` and sends it.
    fn frame(&self, at: usize) -> Result<(), EisError> {
        let serial = self.converter.connection().serial();
        self.devices[at].device.device().frame(serial, now_micros());
        self.flush()
    }

    /// The regions the absolute pointer reaches.
    fn regions(&self) -> Vec<Region> {
        self.devices
            .iter()
            .filter(|emulated| emulated.device.has_capability(DeviceCapability::PointerAbsolute))
            .flat_map(|emulated| emulated.device.regions())
            .map(|region| Region {
                mapping_id: region.mapping_id.clone(),
                x: f64::from(region.x),
                y: f64::from(region.y),
                width: f64::from(region.width),
                height: f64::from(region.height),
            })
            .collect()
    }

    /// Moves the pointer to `x`, `y` in the compositor's logical space.
    fn move_to(&mut self, x: f64, y: f64) -> Result<(), EisError> {
        let at = self.device(DeviceCapability::PointerAbsolute, "absolute pointer")?;
        let pointer: ei::PointerAbsolute = self.devices[at].device.interface().ok_or(EisError::NoDevice("absolute pointer"))?;
        #[expect(clippy::cast_possible_truncation, reason = "EI's coordinates are 32-bit floats")]
        pointer.motion_absolute(x as f32, y as f32);
        self.frame(at)
    }

    fn button(&mut self, code: u32, down: bool) -> Result<(), EisError> {
        let at = self.device(DeviceCapability::Button, "pointer button")?;
        let button: ei::Button = self.devices[at].device.interface().ok_or(EisError::NoDevice("pointer button"))?;
        let state = if down { ei::button::ButtonState::Press } else { ei::button::ButtonState::Released };
        button.button(code, state);
        self.frame(at)
    }

    /// Wheel notches: positive `dy` down, positive `dx` right.
    fn wheel(&mut self, dx: i32, dy: i32) -> Result<(), EisError> {
        let at = self.device(DeviceCapability::Scroll, "scroll wheel")?;
        let scroll: ei::Scroll = self.devices[at].device.interface().ok_or(EisError::NoDevice("scroll wheel"))?;
        scroll.scroll_discrete(dx.saturating_mul(NOTCH), dy.saturating_mul(NOTCH));
        self.frame(at)
    }

    /// Presses or releases the key that types `keysym` on its own, with
    /// no modifiers.
    fn key(&mut self, keysym: u32, down: bool) -> Result<(), EisError> {
        let at = self.device(DeviceCapability::Keyboard, "keyboard")?;
        let press = self.press(at, keysym)?;
        let keyboard: ei::Keyboard = self.devices[at].device.interface().ok_or(EisError::NoDevice("keyboard"))?;
        keyboard.key(press.code, key_state(down));
        self.frame(at)
    }

    /// Types `text`, through the text device where there is one, else key
    /// by key on the person's layout.
    fn text(&mut self, text: &str) -> Result<(), EisError> {
        if self.has(DeviceCapability::Text) {
            let at = self.device(DeviceCapability::Text, "text input")?;
            let typing: ei::Text = self.devices[at].device.interface().ok_or(EisError::NoDevice("text input"))?;
            typing.utf8(text);
            return self.frame(at);
        }
        let at = self.device(DeviceCapability::Keyboard, "keyboard")?;
        let presses = text
            .chars()
            .map(|c| self.press(at, crate::x11::char_keysym(c)).map_err(|_| EisError::NoKey(c.to_string())))
            .collect::<Result<Vec<_>, _>>()?;
        let keyboard: ei::Keyboard = self.devices[at].device.interface().ok_or(EisError::NoDevice("keyboard"))?;
        for press in presses {
            press.held.iter().for_each(|held| keyboard.key(*held, key_state(true)));
            keyboard.key(press.code, key_state(true));
            keyboard.key(press.code, key_state(false));
            press.held.iter().rev().for_each(|held| keyboard.key(*held, key_state(false)));
            self.frame(at)?;
        }
        Ok(())
    }

    fn press(&self, at: usize, keysym: u32) -> Result<super::keymap::Press, EisError> {
        let name = self.devices[at].device.name().unwrap_or_default();
        self.keys.get(name).and_then(|keys| keys.press(keysym)).cloned().ok_or_else(|| EisError::NoKey(format!("{keysym:#x}")))
    }
}

const fn key_state(down: bool) -> ei::keyboard::KeyState {
    if down { ei::keyboard::KeyState::Press } else { ei::keyboard::KeyState::Released }
}

/// Whether `fd` became readable within `wait`.
fn readable(fd: std::os::fd::BorrowedFd<'_>, wait: Duration) -> bool {
    let mut fds = [rustix::event::PollFd::new(&fd, rustix::event::PollFlags::IN)];
    let wait = rustix::time::Timespec::try_from(wait).ok();
    rustix::event::poll(&mut fds, wait.as_ref()).is_ok_and(|ready| ready > 0)
}

/// The monotonic clock in microseconds, as EI stamps frames.
fn now_micros() -> u64 {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    u64::try_from(now.tv_sec).unwrap_or(0) * 1_000_000 + u64::try_from(now.tv_nsec).unwrap_or(0) / 1_000
}

/// What the input thread is asked to do.
enum Command {
    Regions,
    MoveTo(f64, f64),
    Button(u32, bool),
    Wheel(i32, i32),
    Key(u32, bool),
    Text(String),
}

enum Reply {
    Regions(Vec<Region>),
    Done,
}

type Request = (Command, std::sync::mpsc::Sender<Result<Reply, EisError>>);

/// The EIS connection, on a thread of its own: reis's event state isn't
/// `Send`, and the desktop is driven from whichever thread a call runs on.
/// Dropping it ends the thread and the connection.
pub struct Input {
    requests: std::sync::mpsc::Sender<Request>,
}

impl Input {
    /// Says hello on `socket`, then waits for the pointer and keyboard.
    pub fn connect(socket: OwnedFd) -> Result<Self, EisError> {
        let (requests, incoming) = std::sync::mpsc::channel::<Request>();
        let (ready, started) = std::sync::mpsc::channel();
        std::thread::Builder::new().name("silt-eis".into()).spawn(move || {
            let mut eis = match Eis::connect(socket) {
                Ok(eis) => {
                    let _ = ready.send(Ok(()));
                    eis
                }
                Err(error) => {
                    let _ = ready.send(Err(error));
                    return;
                }
            };
            for (command, reply) in incoming {
                let done = match command {
                    Command::Regions => eis.pump(Duration::ZERO).map(|()| Reply::Regions(eis.regions())),
                    Command::MoveTo(x, y) => eis.move_to(x, y).map(|()| Reply::Done),
                    Command::Button(code, down) => eis.button(code, down).map(|()| Reply::Done),
                    Command::Wheel(dx, dy) => eis.wheel(dx, dy).map(|()| Reply::Done),
                    Command::Key(keysym, down) => eis.key(keysym, down).map(|()| Reply::Done),
                    Command::Text(text) => eis.text(&text).map(|()| Reply::Done),
                };
                let _ = reply.send(done);
            }
        })?;
        started.recv().map_err(|_| EisError::Disconnected("the input thread ended".into()))??;
        Ok(Self { requests })
    }

    fn ask(&self, command: Command) -> Result<Reply, EisError> {
        let (reply, answer) = std::sync::mpsc::channel();
        let gone = || EisError::Disconnected("the input thread ended".into());
        self.requests.send((command, reply)).map_err(|_| gone())?;
        answer.recv().map_err(|_| gone())?
    }

    /// The regions the absolute pointer reaches.
    pub fn regions(&self) -> Result<Vec<Region>, EisError> {
        match self.ask(Command::Regions)? {
            Reply::Regions(regions) => Ok(regions),
            Reply::Done => Ok(Vec::new()),
        }
    }

    /// Moves the pointer to `x`, `y` in the compositor's logical space.
    pub fn move_to(&self, x: f64, y: f64) -> Result<(), EisError> {
        self.ask(Command::MoveTo(x, y)).map(drop)
    }

    pub fn button(&self, code: u32, down: bool) -> Result<(), EisError> {
        self.ask(Command::Button(code, down)).map(drop)
    }

    /// Wheel notches: positive `dy` down, positive `dx` right.
    pub fn wheel(&self, dx: i32, dy: i32) -> Result<(), EisError> {
        self.ask(Command::Wheel(dx, dy)).map(drop)
    }

    /// Presses or releases the key that types `keysym` with no modifiers.
    pub fn key(&self, keysym: u32, down: bool) -> Result<(), EisError> {
        self.ask(Command::Key(keysym, down)).map(drop)
    }

    /// Types `text`, through the text device where there is one, else key
    /// by key on the person's layout.
    pub fn text(&self, text: &str) -> Result<(), EisError> {
        self.ask(Command::Text(text.to_owned())).map(drop)
    }
}
