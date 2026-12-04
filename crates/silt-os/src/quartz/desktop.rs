//! The Mac's screen, windows, apps and input: ScreenCaptureKit captures
//! (`CGDisplayCreateImage` is obsoleted in the macOS 15 SDK), the window
//! server's window list, and Quartz events posted at the HID tap.
//! `CGEventPostToPid` isn't used: Chromium and Electron apps drop mouse
//! events posted to them that way.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::AnyThread as _;
use objc2::rc::Retained;
use objc2_app_kit::NSRunningApplication;
use objc2_application_services::{AXIsProcessTrusted, AXIsProcessTrustedWithOptions, kAXTrustedCheckOptionPrompt};
use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGPoint, CGRect, kCFBooleanTrue,
};
use objc2_core_graphics::{
    CGDataProvider, CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayMode, CGEvent, CGEventField, CGEventFlags, CGEventSource,
    CGEventSourceStateID, CGEventTapLocation, CGEventType, CGImage, CGMainDisplayID, CGMouseButton,
    CGPreflightScreenCaptureAccess, CGRectMakeWithDictionaryRepresentation, CGRequestScreenCaptureAccess, CGScrollEventUnit,
    CGWindowListCopyWindowInfo, CGWindowListOption, kCGNullWindowID, kCGWindowAlpha, kCGWindowBounds, kCGWindowLayer,
    kCGWindowName, kCGWindowOwnerName, kCGWindowOwnerPID,
};
use objc2_foundation::{NSArray, NSError};
use objc2_screen_capture_kit::{
    SCContentFilter, SCRunningApplication, SCScreenshotManager, SCShareableContent, SCStreamConfiguration,
};
use silt_computer::{Capture, Display, Input, OsPoint, OsRect, Size};

use super::QuartzError;
use super::keys::{self, FLAG_SHIFT, Stroke, TextPiece};
use super::permissions::Granted;
use super::pointer::{Event, Kind, Pointer, wheels};
use super::screen;

/// How long ScreenCaptureKit may take: it has been seen to take seconds.
const CAPTURE_WAIT: Duration = Duration::from_secs(10);

/// Whether this process asked for what's missing already: macOS shows each
/// prompt once, and asking again only reopens nothing.
static ASKED: AtomicBool = AtomicBool::new(false);

/// Checks the permissions driving the desktop needs, asking for what's
/// missing the first time; the error says what to grant and where.
pub fn access() -> Result<(), QuartzError> {
    // SCScreenshotManager, which captures, came with macOS 14.
    if !objc2::available!(macos = 14.0) {
        return Err(QuartzError::TooOld);
    }
    // ScreenCaptureKit aborts in a process that hasn't reached the window
    // server yet; this reaches it.
    let _ = CGMainDisplayID();
    // SAFETY: takes no arguments and only reads the process's trust.
    let granted = Granted { screen_recording: CGPreflightScreenCaptureAccess(), accessibility: unsafe { AXIsProcessTrusted() } };
    let Some(missing) = granted.missing() else { return Ok(()) };
    if !ASKED.swap(true, Ordering::SeqCst) {
        if !granted.screen_recording {
            CGRequestScreenCaptureAccess();
        }
        if !granted.accessibility {
            // SAFETY: the static is the framework's own key.
            let key: &CFString = unsafe { kAXTrustedCheckOptionPrompt };
            let yes: &CFBoolean = unsafe { kCFBooleanTrue }.ok_or(QuartzError::Nothing("true"))?;
            let options = CFDictionary::<CFString, CFBoolean>::from_slices(&[key], &[yes]);
            // SAFETY: the options hold the one key it reads, with a CFBoolean.
            unsafe { AXIsProcessTrustedWithOptions(Some(options.as_opaque())) };
        }
    }
    Err(QuartzError::Missing(missing))
}

/// The main display: the one with the menu bar, whose top-left corner is
/// the origin of global coordinates.
pub fn main_display() -> Result<Display, QuartzError> {
    let id = CGMainDisplayID();
    let bounds = CGDisplayBounds(id);
    let mode = CGDisplayCopyDisplayMode(id).ok_or(QuartzError::Nothing("display mode"))?;
    let (width, height) = (CGDisplayMode::pixel_width(Some(&mode)), CGDisplayMode::pixel_height(Some(&mode)));
    let pixels = Size::new(u32::try_from(width).unwrap_or(0), u32::try_from(height).unwrap_or(0));
    if pixels.width == 0 || pixels.height == 0 {
        return Err(QuartzError::Nothing("display size"));
    }
    Ok(screen::display(rect(bounds), pixels))
}

fn rect(rect: CGRect) -> OsRect {
    OsRect { x: rect.origin.x, y: rect.origin.y, width: rect.size.width, height: rect.size.height }
}

/// An on-screen window, as the window server lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct Win {
    pub pid: i32,
    /// The name of the app that owns it.
    pub owner: String,
    /// Its title, where the app set one; macOS gives it only with Screen
    /// Recording allowed.
    pub title: String,
    /// In global points.
    pub bounds: OsRect,
    /// 0 for app windows; menus, the Dock and the menu bar sit higher.
    pub layer: i32,
}

/// The windows on screen, bottom first as they're stacked: menus and
/// popups too, as they cover what's under them. Fully transparent ones
/// are left out, as they show nothing and the clicks pass through.
pub fn windows() -> Result<Vec<Win>, QuartzError> {
    let options = CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    let list = CGWindowListCopyWindowInfo(options, kCGNullWindowID).ok_or(QuartzError::Nothing("window list"))?;
    // SAFETY: the window list is an array of dictionaries keyed by strings.
    let list: CFRetained<CFArray<CFDictionary<CFString, CFType>>> = unsafe { CFRetained::cast_unchecked(list) };
    // SAFETY: the keys are the framework's own constants.
    let (pid_key, owner_key, name_key, bounds_key, layer_key, alpha_key) =
        unsafe { (kCGWindowOwnerPID, kCGWindowOwnerName, kCGWindowName, kCGWindowBounds, kCGWindowLayer, kCGWindowAlpha) };
    let number =
        |info: &CFDictionary<CFString, CFType>, key: &CFString| info.get(key).and_then(|value| value.downcast::<CFNumber>().ok());
    let text = |info: &CFDictionary<CFString, CFType>, key: &CFString| {
        info.get(key).and_then(|value| value.downcast::<CFString>().ok()).map(|text| text.to_string()).unwrap_or_default()
    };
    let mut windows = Vec::new();
    // The list is front first.
    for info in list.iter().collect::<Vec<_>>().into_iter().rev() {
        if number(&info, alpha_key).and_then(|alpha| alpha.as_f64()).is_some_and(|alpha| alpha <= 0.0) {
            continue;
        }
        let Some(pid) = number(&info, pid_key).and_then(|pid| pid.as_i32()) else { continue };
        let Some(bounds) = info.get(bounds_key).and_then(|bounds| bounds.downcast::<CFDictionary>().ok()) else { continue };
        let mut found = CGRect::default();
        // SAFETY: `found` is a valid CGRect to write to.
        if !unsafe { CGRectMakeWithDictionaryRepresentation(Some(&bounds), &raw mut found) } {
            continue;
        }
        windows.push(Win {
            pid,
            owner: text(&info, owner_key),
            title: text(&info, name_key),
            bounds: rect(found),
            layer: number(&info, layer_key).and_then(|layer| layer.as_i32()).unwrap_or(0),
        });
    }
    Ok(windows)
}

/// A running app, as a grant names it: by its name or its bundle id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    pub pid: i32,
    pub name: String,
    pub bundle: Option<String>,
}

/// The app process `pid` is, if it's an app.
pub fn app(pid: i32) -> Option<App> {
    let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?;
    let name = app.localizedName().map(|name| name.to_string()).unwrap_or_default();
    let bundle = app.bundleIdentifier().map(|bundle| bundle.to_string());
    Some(App { pid, name, bundle })
}

/// The apps of `windows`, once each, with their names and bundle ids. A
/// window of no app, such as the menu bar's, keeps its owner's name.
pub fn apps(windows: &[Win]) -> Vec<App> {
    let mut apps: Vec<App> = Vec::new();
    for window in windows {
        if apps.iter().any(|app| app.pid == window.pid) {
            continue;
        }
        apps.push(app(window.pid).unwrap_or_else(|| App { pid: window.pid, name: window.owner.clone(), bundle: None }));
    }
    apps
}

/// The main display at its size in pixels, showing only the windows of
/// the processes `pids`: ScreenCaptureKit leaves every other window, the
/// desktop and the Dock out of the image, and what's left is black.
pub fn capture(display: &Display, pids: &[i32]) -> Result<Capture, QuartzError> {
    let size = display.physical;
    let black = || Capture { size, rgba: [0, 0, 0, u8::MAX].repeat(size.width as usize * size.height as usize) };
    if pids.is_empty() {
        return Ok(black());
    }
    let id = CGMainDisplayID();
    let (sent, received) = mpsc::channel::<Result<Capture, String>>();
    let pids = pids.to_vec();
    let on_content = RcBlock::new(move |content: *mut SCShareableContent, error: *mut NSError| {
        let sent = sent.clone();
        // SAFETY: ScreenCaptureKit passes a valid object or null.
        let Some(content) = (unsafe { content.as_ref() }) else {
            let _ = sent.send(Err(said(error)));
            return;
        };
        // SAFETY: the content's arrays hold what their types say.
        let (displays, running) = unsafe { (content.displays(), content.applications()) };
        // SAFETY: reads a property.
        let Some(on) = displays.iter().find(|shown| unsafe { shown.displayID() } == id) else {
            let _ = sent.send(Err("the main display isn't one ScreenCaptureKit lists".into()));
            return;
        };
        // SAFETY: reads a property.
        let included: Vec<Retained<SCRunningApplication>> =
            running.iter().filter(|app| pids.contains(&unsafe { app.processID() })).collect();
        let included = NSArray::from_retained_slice(&included);
        // SAFETY: a display and apps from the same content, and no windows
        // excepted.
        let filter = unsafe {
            SCContentFilter::initWithDisplay_includingApplications_exceptingWindows(
                SCContentFilter::alloc(),
                &on,
                &included,
                &NSArray::new(),
            )
        };
        // SAFETY: a fresh configuration, given sizes in pixels and a pixel
        // format ScreenCaptureKit supports.
        let config = unsafe {
            let config = SCStreamConfiguration::new();
            config.setWidth(size.width as usize);
            config.setHeight(size.height as usize);
            config.setShowsCursor(false);
            config.setPixelFormat(u32::from_be_bytes(*b"BGRA"));
            config
        };
        let on_image = RcBlock::new(move |image: *mut CGImage, error: *mut NSError| {
            // SAFETY: ScreenCaptureKit passes a valid image or null.
            let captured = match unsafe { image.as_ref() } {
                Some(image) => pixels(image, size),
                None => Err(said(error)),
            };
            let _ = sent.send(captured);
        });
        // SAFETY: the filter, configuration and handler outlive the call;
        // the handler is retained by it until it runs.
        unsafe { SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(&filter, &config, Some(&on_image)) };
    });
    // SAFETY: the handler is retained until it runs, on a queue of
    // ScreenCaptureKit's; this thread only waits for it.
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            true,
            true,
            &on_content,
        );
    }
    received.recv_timeout(CAPTURE_WAIT).map_err(|_| QuartzError::TimedOut)?.map_err(QuartzError::Capture)
}

fn said(error: *mut NSError) -> String {
    // SAFETY: an NSError or null.
    unsafe { error.as_ref() }.map_or_else(|| "no image and no error".to_owned(), |error| error.localizedDescription().to_string())
}

/// A captured BGRA image's pixels as RGBA.
fn pixels(image: &CGImage, size: Size) -> Result<Capture, String> {
    let (width, height) = (CGImage::width(Some(image)), CGImage::height(Some(image)));
    if (width, height) != (size.width as usize, size.height as usize) || CGImage::bits_per_pixel(Some(image)) != 32 {
        return Err(format!("ScreenCaptureKit gave a {width}×{height} image for a {}×{} display", size.width, size.height));
    }
    let provider = CGImage::data_provider(Some(image)).ok_or("the image has no pixels")?;
    let data = CGDataProvider::data(Some(&provider)).ok_or("the image's pixels can't be read")?;
    let rgba = screen::bgra_to_rgba(&data.to_vec(), size, CGImage::bytes_per_row(Some(image)))
        .ok_or("the image holds fewer pixels than its size")?;
    Ok(Capture { size, rgba })
}

/// Where the pointer is, in global points.
pub fn cursor() -> Result<OsPoint, QuartzError> {
    let event = CGEvent::new(None).ok_or(QuartzError::Nothing("event"))?;
    let at = CGEvent::location(Some(&event));
    Ok(OsPoint { x: at.x, y: at.y })
}

/// Posts Silt's input where the hardware's enters, keeping what Quartz
/// leaves to the poster: the buttons held, the click count and the
/// modifiers' flags.
#[derive(Debug)]
pub struct Poster {
    pointer: Pointer,
    flags: u64,
    began: Instant,
}

impl Default for Poster {
    fn default() -> Self {
        Self { pointer: Pointer::default(), flags: 0, began: Instant::now() }
    }
}

impl Poster {
    pub fn post(&mut self, input: &Input) -> Result<(), QuartzError> {
        let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState).ok_or(QuartzError::Nothing("event source"))?;
        match input {
            Input::MoveTo(at) => self.mouse(&source, self.pointer.moved(), *at, 0),
            Input::Press(button) => {
                let at = cursor()?;
                let (event, count) = self.pointer.press(*button, at, self.now_ms());
                self.mouse(&source, event, at, count)
            }
            Input::Release(button) => {
                let at = cursor()?;
                let (event, count) = self.pointer.release(*button);
                self.mouse(&source, event, at, count)
            }
            Input::Wheel { dx, dy } => {
                let (vertical, horizontal) = wheels(*dx, *dy);
                let event = CGEvent::new_scroll_wheel_event2(Some(&source), CGScrollEventUnit::Line, 2, vertical, horizontal, 0)
                    .ok_or(QuartzError::Nothing("scroll event"))?;
                self.post_event(&event, self.flags);
                Ok(())
            }
            Input::KeyDown(key) | Input::KeyUp(key) => {
                let down = matches!(input, Input::KeyDown(_));
                if let Some(flag) = keys::flag(*key) {
                    self.flags = if down { self.flags | flag } else { self.flags & !flag };
                }
                match keys::stroke(*key) {
                    Some(Stroke::Code { code, shift }) => {
                        let flags = if shift { self.flags | FLAG_SHIFT } else { self.flags };
                        self.key(&source, code, down, flags, None)
                    }
                    Some(Stroke::Unicode(c)) => {
                        let mut units = [0; 2];
                        self.key(&source, 0, down, self.flags, Some(c.encode_utf16(&mut units)))
                    }
                    None => Err(QuartzError::NoKey(key.to_string())),
                }
            }
            Input::Text(text) => keys::text_pieces(text).iter().try_for_each(|piece| {
                let (code, units) = match piece {
                    TextPiece::Key(code) => (*code, None),
                    TextPiece::Utf16(units) => (0, Some(units.as_slice())),
                };
                self.key(&source, code, true, 0, units)?;
                self.key(&source, code, false, 0, units)
            }),
        }
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.began.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn mouse(&self, source: &CGEventSource, event: Event, at: OsPoint, clicks: i64) -> Result<(), QuartzError> {
        let kind = match event {
            Event::Down(kind) | Event::Up(kind) | Event::Dragged(kind) => kind,
            Event::Moved => Kind::Left,
        };
        let posted = CGEvent::new_mouse_event(
            Some(source),
            CGEventType(event.code()),
            CGPoint { x: at.x, y: at.y },
            CGMouseButton(kind.number()),
        )
        .ok_or(QuartzError::Nothing("mouse event"))?;
        if clicks > 0 {
            CGEvent::set_integer_value_field(Some(&posted), CGEventField::MouseEventClickState, clicks);
        }
        self.post_event(&posted, self.flags);
        Ok(())
    }

    fn key(&self, source: &CGEventSource, code: u16, down: bool, flags: u64, text: Option<&[u16]>) -> Result<(), QuartzError> {
        let posted = CGEvent::new_keyboard_event(Some(source), code, down).ok_or(QuartzError::Nothing("key event"))?;
        if let Some(text) = text {
            // SAFETY: `text` holds `len` UTF-16 units.
            unsafe { CGEvent::keyboard_set_unicode_string(Some(&posted), text.len() as _, text.as_ptr()) };
        }
        self.post_event(&posted, flags);
        Ok(())
    }

    fn post_event(&self, event: &CGEvent, flags: u64) {
        CGEvent::set_flags(Some(event), CGEventFlags(flags));
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(event));
    }
}
