//! The person's own desktop on Windows (ADR 0161): its primary monitor
//! captured, input sent with `SendInput`, its top-level windows and their
//! apps, UI Automation trees, and Escape held on a real keyboard.
//!
//! Every call runs on one thread of the desktop's own, which is
//! per-monitor-v2 DPI aware, so that coordinates are physical pixels
//! everywhere, and is in COM's multithreaded apartment, as UI Automation
//! clients should be.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use silt_computer::{AxNode, AxVerb, Button, Capture, Display, Input, OsPoint, OsRect, Size};
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_WARP,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, IDXGIAdapter, IDXGIDevice,
    IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleBitmap, CreateCompatibleDC, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GetDC, GetDIBits, GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
    ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenIntegrityLevel,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, GetUserObjectInformationW, OpenInputDesktop, UOI_NAME,
};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThreadId, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::Accessibility::{
    AutomationElementMode_Full, CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationElement,
    IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern, IUIAutomationRangeValuePattern,
    IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern, IUIAutomationTreeWalker, IUIAutomationValuePattern,
    UIA_BoundingRectanglePropertyId, UIA_ControlTypePropertyId, UIA_ExpandCollapseExpandCollapseStatePropertyId,
    UIA_ExpandCollapsePatternId, UIA_HasKeyboardFocusPropertyId, UIA_InvokePatternId, UIA_IsEnabledPropertyId,
    UIA_IsOffscreenPropertyId, UIA_IsPasswordPropertyId, UIA_IsRequiredForFormPropertyId, UIA_NamePropertyId, UIA_PROPERTY_ID,
    UIA_ProcessIdPropertyId, UIA_RangeValuePatternId, UIA_SelectionItemIsSelectedPropertyId, UIA_SelectionItemPatternId,
    UIA_TogglePatternId, UIA_ToggleToggleStatePropertyId, UIA_ValueIsReadOnlyPropertyId, UIA_ValuePatternId,
    UIA_ValueValuePropertyId, UIA_WindowIsModalPropertyId,
};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT,
    MapVirtualKeyW, SendInput, VIRTUAL_KEY, VK_ESCAPE, VkKeyScanW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, EnumChildWindows, EnumWindows, GA_ROOT, GWL_EXSTYLE, GetAncestor, GetCursorPos,
    GetForegroundWindow, GetMessageW, GetSystemMetrics, GetWindowLongW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
    HC_ACTION, IsIconic, IsWindowVisible, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG, PostThreadMessageW, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SetCursorPos, SetTimer, SetWindowsHookExW, TranslateMessage,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_QUIT, WM_SYSKEYDOWN, WM_TIMER, WS_EX_LAYERED, WS_EX_TRANSPARENT,
    WindowFromPoint,
};
use windows::core::{BOOL, BSTR, Interface as _};

use crate::win32::{self, AxHandle, Facts, Stroke, VirtualKey};

#[derive(Debug, thiserror::Error)]
pub enum Win32Error {
    #[error("{0} failed: {1}")]
    Call(&'static str, windows::core::Error),
    #[error("Windows {0} or later is needed to drive the desktop")]
    TooOld(&'static str),
    #[error(
        "the screen is locked, or shows a secure prompt such as User Account Control, or Silt's daemon isn't running in \
         your desktop session; Windows lets no app see or drive the desktop then"
    )]
    Locked,
    #[error(
        "that window belongs to an app running as administrator, and Windows doesn't let Silt's input reach it (UIPI); \
         run the app normally, or do this step yourself"
    )]
    Elevated,
    #[error("Windows took {sent} of {wanted} input events")]
    Dropped { sent: u32, wanted: u32 },
    #[error("no way of capturing the screen worked: {0}")]
    NoCapture(String),
    #[error("that ref is from an older accessibility snapshot; take a new one")]
    StaleRef,
    #[error("no node is {0:?}")]
    UnknownRef(String),
    #[error("that node belongs to an app the person didn't allow")]
    NotGranted,
    #[error("that node can't {0}")]
    Unsupported(&'static str),
    #[error("{0:?} isn't a number")]
    NotANumber(String),
    #[error("the desktop's thread ended")]
    Gone,
}

trait Context<T> {
    fn on(self, what: &'static str) -> Result<T, Win32Error>;
}

impl<T> Context<T> for windows::core::Result<T> {
    fn on(self, what: &'static str) -> Result<T, Win32Error> {
        self.map_err(|error| Win32Error::Call(what, error))
    }
}

/// A top-level window, by its handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WindowId(isize);

impl WindowId {
    fn hwnd(self) -> HWND {
        HWND(self.0 as *mut _)
    }
}

/// A top-level window that shows on the desktop.
#[derive(Debug, Clone, PartialEq)]
pub struct TopWindow {
    pub id: WindowId,
    /// Its app by executable, as [`win32::app_name`] names it; empty when
    /// its process can't be read, as a protected one's can't.
    pub app: String,
    pub title: String,
    /// Its visible frame, in physical pixels of the virtual desktop.
    pub bounds: OsRect,
    pub focused: bool,
}

/// What an accessibility action did, or the click that stands in for it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Acted {
    Done,
    ClickAt(OsPoint),
}

type Job = Box<dyn FnOnce(&mut Worker) + Send>;

/// The person's desktop: its primary monitor, driven from a thread of its
/// own.
pub struct Desktop {
    jobs: Option<mpsc::Sender<Job>>,
    thread: Option<thread::JoinHandle<()>>,
    display: Display,
}

impl Desktop {
    /// Starts the desktop's thread. Fails on a Windows older than 1703,
    /// which has no per-monitor-v2 DPI awareness, and when the desktop
    /// can't be reached.
    pub fn open() -> Result<Self, Win32Error> {
        let (jobs, received) = mpsc::channel::<Job>();
        let (ready, started) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("silt-desktop".into())
            .spawn(move || match Worker::start() {
                Ok(mut worker) => {
                    let _ = ready.send(Ok(worker.display));
                    for job in received {
                        job(&mut worker);
                    }
                }
                Err(error) => {
                    let _ = ready.send(Err(error));
                }
            })
            .map_err(|_| Win32Error::Gone)?;
        let display = started.recv().map_err(|_| Win32Error::Gone)??;
        Ok(Self { jobs: Some(jobs), thread: Some(thread), display })
    }

    fn run<T: Send + 'static>(
        &self,
        job: impl FnOnce(&mut Worker) -> Result<T, Win32Error> + Send + 'static,
    ) -> Result<T, Win32Error> {
        let (done, answer) = mpsc::sync_channel(1);
        let jobs = self.jobs.as_ref().ok_or(Win32Error::Gone)?;
        jobs.send(Box::new(move |worker| {
            let _ = done.send(job(worker));
        }))
        .map_err(|_| Win32Error::Gone)?;
        answer.recv().map_err(|_| Win32Error::Gone)?
    }

    /// The primary monitor, whose top-left corner Windows puts at (0, 0).
    pub const fn display(&self) -> Display {
        self.display
    }

    /// The primary monitor as it shows now, and which way it was captured:
    /// Windows.Graphics.Capture, else DXGI Desktop Duplication, else GDI.
    pub fn capture(&self) -> Result<(Capture, &'static str), Win32Error> {
        self.run(Worker::capture)
    }

    pub fn inject(&self, input: &Input) -> Result<(), Win32Error> {
        let input = input.clone();
        self.run(move |worker| worker.inject(&input))
    }

    pub fn cursor(&self) -> Result<OsPoint, Win32Error> {
        self.run(|_| cursor())
    }

    /// The windows that show, bottom first.
    pub fn stack(&self) -> Result<Vec<TopWindow>, Win32Error> {
        self.run(|worker| Ok(worker.stack()))
    }

    /// The window that has the keyboard, and its app.
    pub fn focus(&self) -> Result<Option<(WindowId, String)>, Win32Error> {
        self.run(|worker| Ok(worker.focus()))
    }

    /// The UI Automation trees of the windows that show whose app
    /// `granted` admits, under one desktop node. A subtree another app
    /// draws, as a frame hosts a UWP app, is left out unless that app is
    /// admitted too.
    pub fn ax_tree(&self, limit: usize, granted: impl Fn(&str) -> bool + Send + 'static) -> Result<AxNode, Win32Error> {
        self.run(move |worker| worker.ax_tree(limit, &granted))
    }

    /// Acts on a node of the last tree, once its app is still admitted.
    pub fn ax_act(
        &self,
        handle: &str,
        verb: AxVerb,
        value: Option<&str>,
        granted: impl Fn(&str) -> bool + Send + 'static,
    ) -> Result<Acted, Win32Error> {
        let (handle, value) = (handle.to_owned(), value.map(str::to_owned));
        self.run(move |worker| worker.ax_act(&handle, verb, value.as_deref(), &granted))
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        self.jobs.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// COM, for as long as the thread uses it.
struct Com;

impl Com {
    fn start() -> Result<Self, Win32Error> {
        // SAFETY: called once on this thread, undone by `Drop` on it.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok().on("CoInitializeEx")?;
        Ok(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: balances the `CoInitializeEx` in `start`, on the same thread.
        unsafe { CoUninitialize() };
    }
}

/// The desktop thread's state. Fields drop in order, so COM goes last.
struct Worker {
    display: Display,
    monitor: HMONITOR,
    capture: Captures,
    uia: Option<Uia>,
    nodes: Vec<IUIAutomationElement>,
    snapshot: u64,
    integrity: Option<u32>,
    _com: Com,
}

impl Worker {
    fn start() -> Result<Self, Win32Error> {
        // SAFETY: changes this thread's own DPI awareness, which only it uses.
        let before = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if before.is_invalid() {
            return Err(Win32Error::TooOld("10, version 1703,"));
        }
        let com = Com::start()?;
        unlocked()?;
        let (monitor, bounds) = primary()?;
        let display = Display {
            physical: Size {
                width: u32::try_from(bounds.right - bounds.left).unwrap_or_default(),
                height: u32::try_from(bounds.bottom - bounds.top).unwrap_or_default(),
            },
            origin: OsPoint { x: bounds.left.into(), y: bounds.top.into() },
            scale: 1.0,
        };
        Ok(Self {
            display,
            monitor,
            capture: Captures::default(),
            uia: None,
            nodes: Vec::new(),
            snapshot: 0,
            integrity: integrity(
                // SAFETY: takes no arguments and can't fail.
                unsafe { GetCurrentProcessId() },
            ),
            _com: com,
        })
    }

    fn capture(&mut self) -> Result<(Capture, &'static str), Win32Error> {
        unlocked()?;
        let (monitor, display) = (self.monitor, self.display);
        self.capture.take(monitor, display)
    }

    fn inject(&mut self, input: &Input) -> Result<(), Win32Error> {
        unlocked()?;
        match input {
            Input::MoveTo(at) => {
                let (x, y) = (pixel(at.x), pixel(at.y));
                self.reachable(window_at(x, y))?;
                let desk = virtual_desktop();
                let flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
                send(&[mouse(win32::absolute(x, desk.left, desk.width), win32::absolute(y, desk.top, desk.height), 0, flags)])?;
                // Rounding in Windows' own mapping can land a pixel off.
                if cursor()? != (OsPoint { x: x.into(), y: y.into() }) {
                    // SAFETY: moves the pointer; nothing is borrowed.
                    unsafe { SetCursorPos(x, y) }.on("SetCursorPos")?;
                }
                Ok(())
            }
            Input::Press(button) => {
                self.reachable(window_under_cursor()?)?;
                let (flags, data) = button_flags(*button, true);
                send(&[mouse(0, 0, data, flags)])
            }
            Input::Release(button) => {
                let (flags, data) = button_flags(*button, false);
                send(&[mouse(0, 0, data, flags)])
            }
            Input::Wheel { dx, dy } => {
                self.reachable(window_under_cursor()?)?;
                let mut events = Vec::new();
                if *dy != 0 {
                    events.push(mouse(0, 0, win32::wheel_down(*dy).cast_unsigned(), MOUSEEVENTF_WHEEL));
                }
                if *dx != 0 {
                    events.push(mouse(0, 0, win32::wheel_right(*dx).cast_unsigned(), MOUSEEVENTF_HWHEEL));
                }
                send(&events)
            }
            Input::KeyDown(key) => {
                self.reachable(foreground())?;
                send(&[key_event(*key, true)])
            }
            Input::KeyUp(key) => send(&[key_event(*key, false)]),
            Input::Text(text) => {
                self.reachable(foreground())?;
                for stroke in win32::strokes(text) {
                    let pressed = match stroke {
                        Stroke::Key(vk) => [key_input(vk, false), key_input(vk, true)],
                        Stroke::Unit(unit) => [unicode(unit, false), unicode(unit, true)],
                    };
                    send(&pressed)?;
                }
                Ok(())
            }
        }
    }

    /// Refuses input bound for a window of a process above Silt's integrity
    /// level, which Windows would drop without a word (UIPI).
    fn reachable(&self, window: Option<HWND>) -> Result<(), Win32Error> {
        let Some(window) = window else { return Ok(()) };
        let above = match (integrity(process_of(window)), self.integrity) {
            (Some(theirs), Some(ours)) => theirs > ours,
            _ => true,
        };
        if above { Err(Win32Error::Elevated) } else { Ok(()) }
    }

    fn stack(&self) -> Vec<TopWindow> {
        let focused = foreground();
        let mut apps = HashMap::new();
        let mut windows: Vec<TopWindow> = top_windows()
            .into_iter()
            .filter_map(|hwnd| {
                let bounds = shown_bounds(hwnd)?;
                let app = app_of(hwnd, &mut apps);
                Some(TopWindow { id: WindowId(hwnd.0 as isize), app, title: title(hwnd), bounds, focused: Some(hwnd) == focused })
            })
            .collect();
        windows.reverse();
        windows
    }

    fn focus(&self) -> Option<(WindowId, String)> {
        let hwnd = foreground()?;
        Some((WindowId(hwnd.0 as isize), app_of(hwnd, &mut HashMap::new())))
    }

    fn uia(&mut self) -> Result<&Uia, Win32Error> {
        if self.uia.is_none() {
            self.uia = Some(Uia::new()?);
        }
        self.uia.as_ref().ok_or(Win32Error::Gone)
    }

    fn ax_tree(&mut self, limit: usize, granted: &dyn Fn(&str) -> bool) -> Result<AxNode, Win32Error> {
        let stack = self.stack();
        self.snapshot += 1;
        let snapshot = self.snapshot;
        let uia = self.uia()?.clone();
        let mut walk = Walk { uia: &uia, snapshot, nodes: Vec::new(), apps: HashMap::new(), granted, limit };
        let mut children = Vec::new();
        for window in stack.iter().rev().filter(|window| granted(&window.app)) {
            // SAFETY: the handle was listed just now; UIA checks it again.
            let Ok(root) = (unsafe { uia.automation.ElementFromHandle(window.id.hwnd()) }) else { continue };
            // SAFETY: a COM call on an element and a cache request of this thread's.
            let Ok(root) = (unsafe { root.BuildUpdatedCache(&uia.request) }) else { continue };
            children.extend(walk.node(&root, 0));
        }
        self.nodes = walk.nodes;
        Ok(AxNode {
            handle: String::new(),
            role: "desktop frame".into(),
            name: String::new(),
            value: None,
            bounds: None,
            states: Vec::new(),
            children,
        })
    }

    fn ax_act(
        &mut self,
        handle: &str,
        verb: AxVerb,
        value: Option<&str>,
        granted: &dyn Fn(&str) -> bool,
    ) -> Result<Acted, Win32Error> {
        let parsed: AxHandle = handle.parse().map_err(|()| Win32Error::UnknownRef(handle.to_owned()))?;
        if parsed.snapshot != self.snapshot {
            return Err(Win32Error::StaleRef);
        }
        let element = self.nodes.get(parsed.index).cloned().ok_or_else(|| Win32Error::UnknownRef(handle.to_owned()))?;
        // SAFETY: COM calls on an element this thread holds.
        let pid = unsafe { element.CurrentProcessId() }.on("CurrentProcessId")?;
        if !granted(&process_app(pid.cast_unsigned())) {
            return Err(Win32Error::NotGranted);
        }
        let centre = || -> Result<Acted, Win32Error> {
            // SAFETY: as above.
            let rect = unsafe { element.CurrentBoundingRectangle() }.on("CurrentBoundingRectangle")?;
            Ok(Acted::ClickAt(OsPoint {
                x: f64::from(rect.left) + f64::from(rect.right - rect.left) / 2.0,
                y: f64::from(rect.top) + f64::from(rect.bottom - rect.top) / 2.0,
            }))
        };
        // SAFETY: each call is a COM call on an element, or a pattern of it,
        // that this thread holds.
        unsafe {
            match verb {
                AxVerb::Click => {
                    if let Some(invoke) = pattern::<IUIAutomationInvokePattern>(&element, UIA_InvokePatternId.0) {
                        invoke.Invoke().on("Invoke")?;
                    } else if let Some(toggle) = pattern::<IUIAutomationTogglePattern>(&element, UIA_TogglePatternId.0) {
                        toggle.Toggle().on("Toggle")?;
                    } else if let Some(item) =
                        pattern::<IUIAutomationSelectionItemPattern>(&element, UIA_SelectionItemPatternId.0)
                    {
                        item.Select().on("Select")?;
                    } else {
                        return centre();
                    }
                }
                AxVerb::Focus => element.SetFocus().on("SetFocus")?,
                AxVerb::SetValue => {
                    let value = value.unwrap_or_default();
                    if let Some(text) = pattern::<IUIAutomationValuePattern>(&element, UIA_ValuePatternId.0) {
                        text.SetValue(&BSTR::from(value)).on("SetValue")?;
                    } else if let Some(range) = pattern::<IUIAutomationRangeValuePattern>(&element, UIA_RangeValuePatternId.0) {
                        let n: f64 = value.trim().parse().map_err(|_| Win32Error::NotANumber(value.to_owned()))?;
                        range.SetValue(n).on("SetValue")?;
                    } else {
                        return Err(Win32Error::Unsupported("take a value"));
                    }
                }
                AxVerb::Select => match pattern::<IUIAutomationSelectionItemPattern>(&element, UIA_SelectionItemPatternId.0) {
                    Some(item) => item.Select().on("Select")?,
                    None => return centre(),
                },
                AxVerb::Expand | AxVerb::Collapse => {
                    let Some(node) = pattern::<IUIAutomationExpandCollapsePattern>(&element, UIA_ExpandCollapsePatternId.0)
                    else {
                        return Err(Win32Error::Unsupported("expand or collapse"));
                    };
                    if verb == AxVerb::Expand {
                        node.Expand().on("Expand")?;
                    } else {
                        node.Collapse().on("Collapse")?;
                    }
                }
            }
        }
        Ok(Acted::Done)
    }
}

/// A pattern of `element`, when it has one.
///
/// # Safety
/// `T` must be the interface `id` names.
unsafe fn pattern<T: windows::core::Interface>(element: &IUIAutomationElement, id: i32) -> Option<T> {
    // SAFETY: the caller pairs `T` with its pattern id.
    unsafe { element.GetCurrentPatternAs::<T>(windows::Win32::UI::Accessibility::UIA_PATTERN_ID(id)) }.ok()
}

/// UI Automation, with the walker and the properties a tree reads.
#[derive(Clone)]
struct Uia {
    automation: IUIAutomation,
    walker: IUIAutomationTreeWalker,
    request: IUIAutomationCacheRequest,
}

/// The properties read of every node, in one cross-process call each.
const PROPERTIES: [UIA_PROPERTY_ID; 15] = [
    UIA_NamePropertyId,
    UIA_ControlTypePropertyId,
    UIA_BoundingRectanglePropertyId,
    UIA_ProcessIdPropertyId,
    UIA_IsOffscreenPropertyId,
    UIA_IsEnabledPropertyId,
    UIA_HasKeyboardFocusPropertyId,
    UIA_IsPasswordPropertyId,
    UIA_ValueValuePropertyId,
    UIA_ValueIsReadOnlyPropertyId,
    UIA_ToggleToggleStatePropertyId,
    UIA_SelectionItemIsSelectedPropertyId,
    UIA_ExpandCollapseExpandCollapseStatePropertyId,
    UIA_IsRequiredForFormPropertyId,
    UIA_WindowIsModalPropertyId,
];

impl Uia {
    fn new() -> Result<Self, Win32Error> {
        // SAFETY: COM is initialized on this thread; the rest are calls on
        // the objects it returns.
        unsafe {
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).on("CoCreateInstance(CUIAutomation)")?;
            let walker = automation.ControlViewWalker().on("ControlViewWalker")?;
            let request = automation.CreateCacheRequest().on("CreateCacheRequest")?;
            for property in PROPERTIES {
                request.AddProperty(property).on("AddProperty")?;
            }
            request.SetAutomationElementMode(AutomationElementMode_Full).on("SetAutomationElementMode")?;
            Ok(Self { automation, walker, request })
        }
    }
}

/// One tree's walk: the nodes it keeps for `ax_act`, and what it may show.
struct Walk<'a> {
    uia: &'a Uia,
    snapshot: u64,
    nodes: Vec<IUIAutomationElement>,
    apps: HashMap<u32, String>,
    granted: &'a dyn Fn(&str) -> bool,
    limit: usize,
}

impl Walk<'_> {
    fn node(&mut self, element: &IUIAutomationElement, depth: usize) -> Option<AxNode> {
        if self.nodes.len() >= self.limit || depth > 64 {
            return None;
        }
        // SAFETY: reads of the properties cached on an element this thread holds.
        let cached = |id: UIA_PROPERTY_ID| unsafe { element.GetCachedPropertyValue(id) }.ok();
        let pid = cached(UIA_ProcessIdPropertyId).and_then(|v| i32::try_from(&v).ok())?.cast_unsigned();
        let app = self.apps.entry(pid).or_insert_with(|| process_app(pid)).clone();
        if !(self.granted)(&app) {
            return None;
        }
        let flag = |id| cached(id).and_then(|v| bool::try_from(&v).ok());
        let number = |id| cached(id).and_then(|v| i32::try_from(&v).ok());
        if depth > 0 && flag(UIA_IsOffscreenPropertyId) == Some(true) {
            return None;
        }
        let text = |id| cached(id).and_then(|v| BSTR::try_from(&v).ok()).map(|text| String::from_utf16_lossy(&text));
        let facts = Facts {
            focused: flag(UIA_HasKeyboardFocusPropertyId).unwrap_or(false),
            enabled: flag(UIA_IsEnabledPropertyId).unwrap_or(true),
            toggle: number(UIA_ToggleToggleStatePropertyId),
            selected: flag(UIA_SelectionItemIsSelectedPropertyId),
            expand: number(UIA_ExpandCollapseExpandCollapseStatePropertyId),
            value_read_only: flag(UIA_ValueIsReadOnlyPropertyId),
            required: flag(UIA_IsRequiredForFormPropertyId).unwrap_or(false),
            modal: flag(UIA_WindowIsModalPropertyId).unwrap_or(false),
        };
        let value = if flag(UIA_IsPasswordPropertyId) == Some(true) {
            None
        } else {
            text(UIA_ValueValuePropertyId).map(|value| value.chars().take(win32::MAX_VALUE).collect())
        };
        // SAFETY: as above.
        let bounds = unsafe { element.CachedBoundingRectangle() }.ok().filter(|r| r.right > r.left && r.bottom > r.top).map(rect);
        let handle = AxHandle { snapshot: self.snapshot, index: self.nodes.len() };
        self.nodes.push(element.clone());
        let mut children = Vec::new();
        // SAFETY: walks from an element this thread holds, with its walker and request.
        let mut child = unsafe { self.uia.walker.GetFirstChildElementBuildCache(element, &self.uia.request) }.ok();
        while let Some(current) = child {
            children.extend(self.node(&current, depth + 1));
            if self.nodes.len() >= self.limit {
                break;
            }
            // SAFETY: as above.
            child = unsafe { self.uia.walker.GetNextSiblingElementBuildCache(&current, &self.uia.request) }.ok();
        }
        Some(AxNode {
            handle: handle.to_string(),
            role: win32::role(number(UIA_ControlTypePropertyId).unwrap_or_default()).to_owned(),
            name: text(UIA_NamePropertyId).unwrap_or_default(),
            value,
            bounds,
            states: win32::states(&facts).into_iter().map(str::to_owned).collect(),
            children,
        })
    }
}

/// The ways of capturing, tried in order, each kept once it was made.
#[derive(Default)]
struct Captures {
    graphics: Option<Graphics>,
    graphics_failed: Option<String>,
    duplication: Option<Duplication>,
    duplication_failed: Option<String>,
}

impl Captures {
    fn take(&mut self, monitor: HMONITOR, display: Display) -> Result<(Capture, &'static str), Win32Error> {
        let mut why = Vec::new();
        if self.graphics.is_none() && self.graphics_failed.is_none() {
            match Graphics::new(monitor) {
                Ok(graphics) => self.graphics = Some(graphics),
                Err(error) => self.graphics_failed = Some(error.to_string()),
            }
        }
        if let Some(graphics) = &self.graphics {
            match graphics.capture() {
                Ok(capture) => return Ok((capture, "Windows.Graphics.Capture")),
                Err(error) => {
                    why.push(format!("Windows.Graphics.Capture: {error}"));
                    self.graphics = None;
                }
            }
        }
        why.extend(self.graphics_failed.iter().map(|error| format!("Windows.Graphics.Capture: {error}")));
        if self.duplication.is_none() && self.duplication_failed.is_none() {
            match Duplication::new(monitor) {
                Ok(duplication) => self.duplication = Some(duplication),
                Err(error) => self.duplication_failed = Some(error.to_string()),
            }
        }
        if let Some(duplication) = &mut self.duplication {
            match duplication.capture() {
                Ok(capture) => return Ok((capture, "DXGI Desktop Duplication")),
                // A desktop switch or a mode change loses it; it's made again next time.
                Err(error) => {
                    why.push(format!("DXGI Desktop Duplication: {error}"));
                    self.duplication = None;
                }
            }
        }
        why.extend(self.duplication_failed.iter().map(|error| format!("DXGI Desktop Duplication: {error}")));
        match gdi(display) {
            Ok(capture) => Ok((capture, "GDI")),
            Err(error) => {
                why.push(format!("GDI: {error}"));
                Err(Win32Error::NoCapture(why.join("; ")))
            }
        }
    }
}

fn d3d_device(
    adapter: Option<&IDXGIAdapter>,
    driver: D3D_DRIVER_TYPE,
) -> Result<(ID3D11Device, ID3D11DeviceContext), Win32Error> {
    let (mut device, mut context) = (None, None);
    // SAFETY: the out pointers are to locals that outlive the call.
    unsafe {
        D3D11CreateDevice(
            adapter,
            driver,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&raw mut device),
            None,
            Some(&raw mut context),
        )
    }
    .on("D3D11CreateDevice")?;
    device.zip(context).ok_or(Win32Error::Gone)
}

/// A GPU texture's pixels, through a staging copy the CPU can read.
fn read_texture(device: &ID3D11Device, context: &ID3D11DeviceContext, texture: &ID3D11Texture2D) -> Result<Capture, Win32Error> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: `desc` is a local the call fills.
    unsafe { texture.GetDesc(&raw mut desc) };
    desc.Usage = D3D11_USAGE_STAGING;
    desc.BindFlags = 0;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0.cast_unsigned();
    desc.MiscFlags = 0;
    desc.MipLevels = 1;
    desc.ArraySize = 1;
    let mut staging = None;
    // SAFETY: `desc` describes a plain staging texture; `staging` is a local.
    unsafe { device.CreateTexture2D(&raw const desc, None, Some(&raw mut staging)) }.on("CreateTexture2D")?;
    let staging = staging.ok_or(Win32Error::Gone)?;
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    // SAFETY: both textures are this device's and alike in size and format;
    // the mapping is read while mapped, and unmapped before it's dropped.
    let rgba = unsafe {
        context.CopyResource(&staging, texture);
        context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&raw mut mapped)).on("Map")?;
        let pitch = mapped.RowPitch as usize;
        let bytes = std::slice::from_raw_parts(mapped.pData.cast::<u8>(), pitch * desc.Height as usize);
        let rgba = win32::bgra_to_rgba(bytes, pitch, desc.Width as usize, desc.Height as usize);
        context.Unmap(&staging, 0);
        rgba
    };
    Ok(Capture { size: Size { width: desc.Width, height: desc.Height }, rgba })
}

/// Windows.Graphics.Capture of a monitor. Each capture starts a session
/// and takes its first frame, which always shows the monitor as it is now:
/// a running session only sends frames when something changes. Windows
/// draws a yellow border around a monitor while it's captured; leaving it
/// out needs a packaged app's capability and the person's consent.
struct Graphics {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    direct3d: IDirect3DDevice,
    item: GraphicsCaptureItem,
}

impl Graphics {
    fn new(monitor: HMONITOR) -> Result<Self, Win32Error> {
        if !GraphicsCaptureSession::IsSupported().on("GraphicsCaptureSession::IsSupported")? {
            return Err(Win32Error::TooOld("10, version 1903,"));
        }
        let (device, context) = d3d_device(None, D3D_DRIVER_TYPE_HARDWARE).or_else(|_| d3d_device(None, D3D_DRIVER_TYPE_WARP))?;
        let dxgi: IDXGIDevice = device.cast().on("IDXGIDevice")?;
        // SAFETY: a COM call on a device this thread made.
        let direct3d: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
            .on("CreateDirect3D11DeviceFromDXGIDevice")?
            .cast()
            .on("IDirect3DDevice")?;
        let interop =
            windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().on("IGraphicsCaptureItemInterop")?;
        // SAFETY: `monitor` is the primary monitor's handle.
        let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(monitor) }.on("CreateForMonitor")?;
        Ok(Self { device, context, direct3d, item })
    }

    fn capture(&self) -> Result<Capture, Win32Error> {
        let size = self.item.Size().on("GraphicsCaptureItem::Size")?;
        let pool =
            Direct3D11CaptureFramePool::CreateFreeThreaded(&self.direct3d, DirectXPixelFormat::B8G8R8A8UIntNormalized, 1, size)
                .on("CreateFreeThreaded")?;
        let session = pool.CreateCaptureSession(&self.item).on("CreateCaptureSession")?;
        // Captures show the screen as a model acts on it, without the pointer,
        // as X11's do. The setting needs Windows 10 2004; older ones draw it.
        let _ = session.SetIsCursorCaptureEnabled(false);
        session.StartCapture().on("StartCapture")?;
        let deadline = Instant::now() + Duration::from_secs(2);
        let frame = loop {
            match pool.TryGetNextFrame() {
                Ok(frame) => break Ok(frame),
                Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
                Err(error) => break Err(error),
            }
        };
        let captured = frame.on("TryGetNextFrame").and_then(|frame| {
            let surface = frame.Surface().on("Surface")?;
            let access: IDirect3DDxgiInterfaceAccess = surface.cast().on("IDirect3DDxgiInterfaceAccess")?;
            // SAFETY: a COM call on the frame's surface, kept alive by `frame`.
            let texture: ID3D11Texture2D = unsafe { access.GetInterface() }.on("GetInterface")?;
            let capture = read_texture(&self.device, &self.context, &texture);
            let _ = frame.Close();
            capture
        });
        let _ = session.Close();
        let _ = pool.Close();
        captured
    }
}

/// DXGI Desktop Duplication of a monitor. It hands over a frame only once
/// the screen changed, so the last one is kept for when it hasn't.
struct Duplication {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    last: Option<Capture>,
}

impl Duplication {
    fn new(monitor: HMONITOR) -> Result<Self, Win32Error> {
        // SAFETY: COM calls on the factory and what it enumerates.
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().on("CreateDXGIFactory1")?;
            for a in 0.. {
                let adapter = match factory.EnumAdapters1(a) {
                    Ok(adapter) => adapter,
                    Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(error) => return Err(Win32Error::Call("EnumAdapters1", error)),
                };
                for o in 0.. {
                    let Ok(output) = adapter.EnumOutputs(o) else { break };
                    if output.GetDesc().on("GetDesc")?.Monitor != monitor {
                        continue;
                    }
                    let adapter: IDXGIAdapter = adapter.cast().on("IDXGIAdapter")?;
                    let (device, context) = d3d_device(Some(&adapter), D3D_DRIVER_TYPE_UNKNOWN)?;
                    let output: IDXGIOutput1 = output.cast().on("IDXGIOutput1")?;
                    let duplication = output.DuplicateOutput(&device).on("DuplicateOutput")?;
                    return Ok(Self { device, context, duplication, last: None });
                }
            }
        }
        Err(Win32Error::NoCapture("no graphics adapter drives the primary monitor".into()))
    }

    fn capture(&mut self) -> Result<Capture, Win32Error> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        let wait = if self.last.is_some() { 50 } else { 1000 };
        // SAFETY: the out pointers are locals; a frame acquired is released below.
        match unsafe { self.duplication.AcquireNextFrame(wait, &raw mut info, &raw mut resource) } {
            Ok(()) => {
                let read = resource
                    .ok_or(Win32Error::Gone)
                    .and_then(|resource| resource.cast::<ID3D11Texture2D>().on("ID3D11Texture2D"))
                    .and_then(|texture| read_texture(&self.device, &self.context, &texture));
                // SAFETY: releases the frame acquired above.
                let _ = unsafe { self.duplication.ReleaseFrame() };
                let capture = read?;
                self.last = Some(capture.clone());
                Ok(capture)
            }
            Err(error) if error.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                self.last.clone().ok_or(Win32Error::Call("AcquireNextFrame", error))
            }
            Err(error) => Err(Win32Error::Call("AcquireNextFrame", error)),
        }
    }
}

/// GDI's copy of the screen: slower, but it needs no GPU.
fn gdi(display: Display) -> Result<Capture, Win32Error> {
    let width = i32::try_from(display.physical.width).unwrap_or_default();
    let height = i32::try_from(display.physical.height).unwrap_or_default();
    let (left, top) = (pixel(display.origin.x), pixel(display.origin.y));
    let mut bgra = vec![0u8; display.physical.width as usize * display.physical.height as usize * 4];
    // SAFETY: each GDI object made here is released before returning; the
    // bitmap's bits are copied into `bgra`, sized for them.
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return Err(Win32Error::Locked);
        }
        let memory = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, width, height);
        let previous = SelectObject(memory, bitmap.into());
        let copied = BitBlt(memory, 0, 0, width, height, Some(screen), left, top, SRCCOPY | CAPTUREBLT).on("BitBlt");
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: u32::try_from(size_of::<BITMAPINFOHEADER>()).unwrap_or_default(),
                biWidth: width,
                // Negative: rows top first.
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        SelectObject(memory, previous);
        let lines =
            GetDIBits(memory, bitmap, 0, height.cast_unsigned(), Some(bgra.as_mut_ptr().cast()), &raw mut info, DIB_RGB_COLORS);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
        copied?;
        if lines != height {
            return Err(Win32Error::NoCapture("GetDIBits copied too few rows".into()));
        }
    }
    let width = display.physical.width as usize;
    Ok(Capture { size: display.physical, rgba: win32::bgra_to_rgba(&bgra, width * 4, width, display.physical.height as usize) })
}

/// Refuses while the input desktop isn't the person's own: the lock
/// screen and User Account Control's secure desktop are Winlogon's, which
/// an app can't open, see or send input to.
fn unlocked() -> Result<(), Win32Error> {
    // SAFETY: the desktop handle is closed below; the name is read into a
    // local buffer of the size given.
    unsafe {
        let desktop = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS).map_err(|_| Win32Error::Locked)?;
        let mut name = [0u16; 64];
        let read = GetUserObjectInformationW(
            HANDLE(desktop.0),
            UOI_NAME,
            Some(name.as_mut_ptr().cast()),
            u32::try_from(size_of_val(&name)).unwrap_or_default(),
            None,
        );
        let _ = CloseDesktop(desktop);
        read.map_err(|_| Win32Error::Locked)?;
        let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        if String::from_utf16_lossy(&name[..end]).eq_ignore_ascii_case("Default") { Ok(()) } else { Err(Win32Error::Locked) }
    }
}

/// The primary monitor and its bounds in physical pixels.
fn primary() -> Result<(HMONITOR, RECT), Win32Error> {
    // SAFETY: `info` is a local sized as the call expects.
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO { cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or_default(), ..Default::default() };
        if !GetMonitorInfoW(monitor, &raw mut info).as_bool() {
            return Err(Win32Error::Call("GetMonitorInfoW", windows::core::Error::from_thread()));
        }
        Ok((monitor, info.rcMonitor))
    }
}

struct Span {
    left: i32,
    top: i32,
    width: i32,
    height: i32,
}

/// Every monitor together, in physical pixels on this thread.
fn virtual_desktop() -> Span {
    // SAFETY: plain reads of system metrics.
    unsafe {
        Span {
            left: GetSystemMetrics(SM_XVIRTUALSCREEN),
            top: GetSystemMetrics(SM_YVIRTUALSCREEN),
            width: GetSystemMetrics(SM_CXVIRTUALSCREEN),
            height: GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

fn pixel(value: f64) -> i32 {
    #[expect(clippy::cast_possible_truncation, reason = "clamped to i32's range first")]
    let pixel = value.round().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
    pixel
}

fn rect(r: RECT) -> OsRect {
    OsRect { x: r.left.into(), y: r.top.into(), width: f64::from(r.right - r.left), height: f64::from(r.bottom - r.top) }
}

fn cursor() -> Result<OsPoint, Win32Error> {
    let mut at = POINT::default();
    // SAFETY: `at` is a local the call fills.
    unsafe { GetCursorPos(&raw mut at) }.on("GetCursorPos")?;
    Ok(OsPoint { x: at.x.into(), y: at.y.into() })
}

fn root(hwnd: HWND) -> Option<HWND> {
    if hwnd.is_invalid() {
        return None;
    }
    // SAFETY: a lookup on a window handle; a stale one yields null.
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    (!root.is_invalid()).then_some(root)
}

fn window_at(x: i32, y: i32) -> Option<HWND> {
    // SAFETY: a lookup by point.
    root(unsafe { WindowFromPoint(POINT { x, y }) })
}

fn window_under_cursor() -> Result<Option<HWND>, Win32Error> {
    let at = cursor()?;
    Ok(window_at(pixel(at.x), pixel(at.y)))
}

fn foreground() -> Option<HWND> {
    // SAFETY: takes no arguments.
    root(unsafe { GetForegroundWindow() })
}

fn process_of(hwnd: HWND) -> u32 {
    let mut pid = 0;
    // SAFETY: `pid` is a local the call fills.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut pid)) };
    pid
}

/// An open process handle, closed when dropped.
struct Process(HANDLE);

impl Process {
    fn open(pid: u32) -> Option<Self> {
        // SAFETY: opens for limited queries only; `Drop` closes it.
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok().map(Self)
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // SAFETY: the handle was opened for this value alone.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// A process's app, by its executable; empty when it can't be read.
fn process_app(pid: u32) -> String {
    let Some(process) = Process::open(pid) else { return String::new() };
    let mut path = [0u16; 1024];
    let mut len = u32::try_from(path.len()).unwrap_or_default();
    // SAFETY: `path` holds `len` units, and the call writes `len` back.
    let read = unsafe {
        QueryFullProcessImageNameW(process.0, PROCESS_NAME_WIN32, windows::core::PWSTR(path.as_mut_ptr()), &raw mut len)
    };
    if read.is_err() {
        return String::new();
    }
    win32::app_name(&String::from_utf16_lossy(&path[..len as usize]))
}

/// A process's mandatory integrity level, such as medium (0x2000) or high
/// (0x3000) for one run as administrator; `None` when it can't be read.
fn integrity(pid: u32) -> Option<u32> {
    let process = Process::open(pid)?;
    let mut token = HANDLE::default();
    // SAFETY: `token` is closed by `Process`'s drop below.
    unsafe { OpenProcessToken(process.0, TOKEN_QUERY, &raw mut token) }.ok()?;
    let token = Process(token);
    let mut buffer = [0u64; 16];
    let mut len = 0;
    // SAFETY: the label is read from `buffer`, aligned and as long as given,
    // whose SID points into the same buffer.
    unsafe {
        GetTokenInformation(
            token.0,
            TokenIntegrityLevel,
            Some(buffer.as_mut_ptr().cast()),
            u32::try_from(size_of_val(&buffer)).unwrap_or_default(),
            &raw mut len,
        )
        .ok()?;
        let label = &*buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>();
        let count = *GetSidSubAuthorityCount(label.Label.Sid);
        Some(*GetSidSubAuthority(label.Label.Sid, u32::from(count.checked_sub(1)?)))
    }
}

/// The top-level windows, top first.
fn top_windows() -> Vec<HWND> {
    unsafe extern "system" fn collect(hwnd: HWND, list: LPARAM) -> BOOL {
        // SAFETY: `list` is the vector `top_windows` lent for the enumeration.
        unsafe { (*(list.0 as *mut Vec<HWND>)).push(hwnd) };
        true.into()
    }
    let mut list: Vec<HWND> = Vec::new();
    // SAFETY: the callback only pushes to `list`, which outlives the call.
    let _ = unsafe { EnumWindows(Some(collect), LPARAM(&raw mut list as isize)) };
    list
}

/// A window's visible frame, when it shows on the desktop.
fn shown_bounds(hwnd: HWND) -> Option<OsRect> {
    // SAFETY: reads of a window's state into locals sized as given.
    unsafe {
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);
        let style = GetWindowLongW(hwnd, GWL_EXSTYLE).cast_unsigned();
        let through = WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0;
        let mut bounds = RECT::default();
        let framed = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut bounds).cast(),
            u32::try_from(size_of::<RECT>()).unwrap_or_default(),
        );
        if framed.is_err() {
            GetWindowRect(hwnd, &raw mut bounds).ok()?;
        }
        win32::shows(
            IsWindowVisible(hwnd).as_bool(),
            IsIconic(hwnd).as_bool(),
            cloaked != 0,
            style & through == through,
            bounds.right - bounds.left,
            bounds.bottom - bounds.top,
        )
        .then(|| rect(bounds))
    }
}

fn title(hwnd: HWND) -> String {
    let mut text = [0u16; 512];
    // SAFETY: the call writes at most the buffer's length.
    let len = unsafe { GetWindowTextW(hwnd, &mut text) };
    String::from_utf16_lossy(&text[..usize::try_from(len).unwrap_or_default()])
}

/// A window's app. A UWP app's frame belongs to ApplicationFrameHost; its
/// app is the process of the window it frames.
fn app_of(hwnd: HWND, apps: &mut HashMap<u32, String>) -> String {
    let pid = process_of(hwnd);
    let app = apps.entry(pid).or_insert_with(|| process_app(pid)).clone();
    if app != win32::FRAME_HOST {
        return app;
    }
    unsafe extern "system" fn other(child: HWND, found: LPARAM) -> BOOL {
        // SAFETY: `found` is the pair `app_of` lent for the enumeration.
        let (host, pid) = unsafe { &mut *(found.0 as *mut (u32, u32)) };
        let owner = process_of(child);
        if owner != *host {
            *pid = owner;
            return false.into();
        }
        true.into()
    }
    let mut found = (pid, 0u32);
    // SAFETY: the callback only writes to `found`, which outlives the call.
    let _ = unsafe { EnumChildWindows(Some(hwnd), Some(other), LPARAM(&raw mut found as isize)) };
    if found.1 == 0 { app } else { apps.entry(found.1).or_insert_with(|| process_app(found.1)).clone() }
}

fn send(inputs: &[INPUT]) -> Result<(), Win32Error> {
    if inputs.is_empty() {
        return Ok(());
    }
    // SAFETY: `inputs` are whole INPUT structures, and the size given is theirs.
    let sent = unsafe { SendInput(inputs, i32::try_from(size_of::<INPUT>()).unwrap_or_default()) };
    let wanted = u32::try_from(inputs.len()).unwrap_or(u32::MAX);
    if sent == wanted { Ok(()) } else { Err(Win32Error::Dropped { sent, wanted }) }
}

fn mouse(dx: i32, dy: i32, data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn button_flags(button: Button, down: bool) -> (MOUSE_EVENT_FLAGS, u32) {
    const XBUTTON1: u32 = 1;
    const XBUTTON2: u32 = 2;
    match (button, down) {
        (Button::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
        (Button::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
        (Button::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
        (Button::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
        (Button::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
        (Button::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
        (Button::Back, true) => (MOUSEEVENTF_XDOWN, XBUTTON1),
        (Button::Back, false) => (MOUSEEVENTF_XUP, XBUTTON1),
        (Button::Forward, true) => (MOUSEEVENTF_XDOWN, XBUTTON2),
        (Button::Forward, false) => (MOUSEEVENTF_XUP, XBUTTON2),
    }
}

fn keyboard(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

/// A virtual key, with its scan code, which some apps read instead.
fn key_input(vk: VirtualKey, up: bool) -> INPUT {
    // SAFETY: a lookup in the keyboard layout.
    let scan = unsafe { MapVirtualKeyW(u32::from(vk.code), MAPVK_VK_TO_VSC) };
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if vk.extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    keyboard(vk.code, u16::try_from(scan).unwrap_or_default(), flags)
}

fn unicode(unit: u16, up: bool) -> INPUT {
    keyboard(0, unit, if up { KEYEVENTF_UNICODE | KEYEVENTF_KEYUP } else { KEYEVENTF_UNICODE })
}

/// A key of a chord. A character takes the key that types it in the
/// person's layout, then on a US layout, else is typed as itself.
fn key_event(key: silt_computer::Key, down: bool) -> INPUT {
    if let silt_computer::Key::Char(c) = key
        && let Ok(unit) = u16::try_from(u32::from(c.to_ascii_lowercase()))
    {
        // SAFETY: a lookup in the keyboard layout.
        let scanned = unsafe { VkKeyScanW(unit) };
        if scanned != -1 {
            let code = u16::from(scanned.cast_unsigned().to_le_bytes()[0]);
            return key_input(VirtualKey { code, extended: false }, !down);
        }
    }
    match win32::virtual_key(key) {
        Some(vk) => key_input(vk, !down),
        None => {
            let silt_computer::Key::Char(c) = key else { unreachable!("only characters lack a virtual key") };
            unicode(c.encode_utf16(&mut [0; 2])[0], !down)
        }
    }
}

thread_local! {
    static WATCHING: RefCell<Option<Watching>> = const { RefCell::new(None) };
}

/// The watch's state, on its own thread: the hook callback has no argument
/// of ours to carry it.
struct Watching {
    hold: silt_computer::host::Hold,
    held: Option<Box<dyn FnOnce() + Send>>,
}

impl Watching {
    fn check(&mut self, now: u64) {
        if self.hold.stops(now)
            && let Some(held) = self.held.take()
        {
            held();
        }
    }
}

fn now_ms() -> u64 {
    // SAFETY: takes no arguments.
    unsafe { GetTickCount64() }
}

/// Escape held on a real keyboard, through a low-level keyboard hook on a
/// thread of its own. Keys any program injected, Silt's `SendInput` among
/// them, carry `LLKHF_INJECTED` and are ignored, so the agent can neither
/// set it off nor hold it back. It calls `held` once, then stops watching.
pub struct EscapeWatch {
    thread: u32,
    joined: Option<thread::JoinHandle<()>>,
}

impl EscapeWatch {
    pub fn start(held: impl FnOnce() + Send + 'static) -> Result<Self, Win32Error> {
        let (ready, started) = mpsc::sync_channel(1);
        let held: Box<dyn FnOnce() + Send> = Box::new(held);
        let joined = thread::Builder::new()
            .name("silt-escape".into())
            .spawn(move || {
                WATCHING.with(|watching| *watching.borrow_mut() = Some(Watching { hold: Default::default(), held: Some(held) }));
                // SAFETY: the hook procedure is a plain function; it's
                // removed below, on this thread, before the thread ends.
                let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), None, 0) };
                let hook = match hook {
                    Ok(hook) => hook,
                    Err(error) => {
                        let _ = ready.send(Err(Win32Error::Call("SetWindowsHookExW", error)));
                        return;
                    }
                };
                // A key held without auto-repeat sends no more events, so a
                // timer looks too.
                // SAFETY: a thread timer, posted to this thread's queue.
                unsafe { SetTimer(None, 0, 100, None) };
                // SAFETY: takes no arguments.
                let _ = ready.send(Ok(unsafe { GetCurrentThreadId() }));
                let mut message = MSG::default();
                // SAFETY: the loop the hook needs; `message` is a local.
                while unsafe { GetMessageW(&raw mut message, None, 0, 0) }.as_bool() {
                    if message.message == WM_TIMER {
                        WATCHING.with(|watching| watching.borrow_mut().as_mut().map(|w| w.check(now_ms())));
                    }
                    // SAFETY: as above.
                    unsafe {
                        let _ = TranslateMessage(&raw const message);
                        DispatchMessageW(&raw const message);
                    }
                }
                // SAFETY: the hook this thread set.
                let _ = unsafe { UnhookWindowsHookEx(hook) };
            })
            .map_err(|_| Win32Error::Gone)?;
        let thread = started.recv().map_err(|_| Win32Error::Gone)??;
        Ok(Self { thread, joined: Some(joined) })
    }
}

impl Drop for EscapeWatch {
    fn drop(&mut self) {
        // SAFETY: asks the watch's own thread to leave its loop.
        let _ = unsafe { PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0)) };
        if let Some(joined) = self.joined.take() {
            let _ = joined.join();
        }
    }
}

unsafe extern "system" fn on_key(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION.cast_signed() {
        // SAFETY: for HC_ACTION, `lparam` points to the event's KBDLLHOOKSTRUCT.
        let event = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if event.vkCode == u32::from(VK_ESCAPE.0) && !event.flags.contains(LLKHF_INJECTED) {
            let down = matches!(u32::try_from(wparam.0).unwrap_or_default(), WM_KEYDOWN | WM_SYSKEYDOWN);
            let now = now_ms();
            WATCHING.with(|watching| {
                if let Some(watching) = watching.borrow_mut().as_mut() {
                    watching.hold.key(down, now);
                    watching.check(now);
                }
            });
        }
    }
    // SAFETY: passes the event on unchanged, as every hook must.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}
