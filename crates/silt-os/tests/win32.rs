//! The Windows desktop backend against a window of the test's own, on a
//! real interactive desktop, such as CI's Windows runner.

#[cfg(windows)]
#[expect(unsafe_code, reason = "the test's window is made with Win32 calls")]
mod desktop {
    use std::sync::Mutex;
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    use silt_computer::{AxNode, Button, Input, Key, OsPoint};
    use silt_os::win32::{Desktop, EscapeWatch, app_name};
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Gdi::{BeginPaint, CreateSolidBrush, EndPaint, FillRect, PAINTSTRUCT};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, MSG, PostThreadMessageW, RegisterClassW,
        SetForegroundWindow, TranslateMessage, WM_CHAR, WM_LBUTTONDOWN, WM_PAINT, WM_QUIT, WNDCLASSW, WS_EX_TOPMOST, WS_POPUP,
        WS_VISIBLE,
    };
    use windows::core::w;

    const LEFT: i32 = 120;
    const TOP: i32 = 140;
    const WIDTH: i32 = 240;
    const HEIGHT: i32 = 160;
    const TITLE: &str = "Silt desktop test";
    /// What the window paints: 0x00BBGGRR.
    const RED: u32 = 0x0000_00E0;

    static SEEN: Mutex<Vec<(u32, isize)>> = Mutex::new(Vec::new());

    unsafe extern "system" fn proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match message {
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                // SAFETY: paints the window this procedure is called for.
                unsafe {
                    let dc = BeginPaint(hwnd, &raw mut paint);
                    let brush = CreateSolidBrush(COLORREF(RED));
                    FillRect(dc, &raw const paint.rcPaint, brush);
                    let _ = EndPaint(hwnd, &raw const paint);
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                SEEN.lock().unwrap().push((message, lparam.0));
                LRESULT(0)
            }
            WM_CHAR => {
                SEEN.lock().unwrap().push((message, wparam.0.cast_signed()));
                LRESULT(0)
            }
            // SAFETY: the default for everything else.
            _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
        }
    }

    /// A topmost red window of this process, with its own message loop.
    struct TestWindow {
        thread: u32,
        joined: Option<thread::JoinHandle<()>>,
    }

    impl TestWindow {
        fn open() -> Self {
            let (ready, opened) = mpsc::sync_channel(1);
            let joined = thread::spawn(move || {
                // SAFETY: a window, its class and loop, all on this thread.
                unsafe {
                    SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                    let instance = GetModuleHandleW(None).unwrap();
                    let class = WNDCLASSW {
                        lpfnWndProc: Some(proc),
                        hInstance: instance.into(),
                        lpszClassName: w!("SiltDesktopTest"),
                        ..Default::default()
                    };
                    RegisterClassW(&raw const class);
                    let hwnd = CreateWindowExW(
                        WS_EX_TOPMOST,
                        w!("SiltDesktopTest"),
                        w!("Silt desktop test"),
                        WS_POPUP | WS_VISIBLE,
                        LEFT,
                        TOP,
                        WIDTH,
                        HEIGHT,
                        None,
                        None,
                        Some(instance.into()),
                        None,
                    )
                    .unwrap();
                    let _ = SetForegroundWindow(hwnd);
                    ready.send(GetCurrentThreadId()).unwrap();
                    let mut message = MSG::default();
                    while GetMessageW(&raw mut message, None, 0, 0).as_bool() {
                        let _ = TranslateMessage(&raw const message);
                        DispatchMessageW(&raw const message);
                    }
                    let _ = DestroyWindow(hwnd);
                }
            });
            let thread = opened.recv().unwrap();
            thread::sleep(Duration::from_millis(500));
            Self { thread, joined: Some(joined) }
        }
    }

    impl Drop for TestWindow {
        fn drop(&mut self) {
            // SAFETY: asks the window's thread to leave its loop.
            let _ = unsafe { PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0)) };
            if let Some(joined) = self.joined.take() {
                let _ = joined.join();
            }
        }
    }

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}; saw {:?}", SEEN.lock().unwrap());
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn names(node: &AxNode, out: &mut Vec<String>) {
        out.push(node.name.clone());
        node.children.iter().for_each(|child| names(child, out));
    }

    /// One test, as the steps share the window and the person's pointer.
    #[test]
    fn drives_a_window_of_its_own() {
        let me = app_name(&std::env::current_exe().unwrap().to_string_lossy());
        let _window = TestWindow::open();
        let desktop = Desktop::open().expect("this needs an interactive, unlocked desktop");
        let display = desktop.display();
        println!("primary monitor: {display:?}");

        let stack = desktop.stack().unwrap();
        let ours = stack.iter().find(|window| window.title == TITLE).expect("the test's window is listed");
        assert_eq!(ours.app, me);
        assert_eq!(
            (ours.bounds.x, ours.bounds.y, ours.bounds.width, ours.bounds.height),
            (f64::from(LEFT), f64::from(TOP), f64::from(WIDTH), f64::from(HEIGHT))
        );
        assert_eq!(stack.last().map(|window| window.title.as_str()), Some(TITLE), "topmost, so last");

        let (capture, how) = desktop.capture().unwrap();
        println!("captured {:?} through {how}", capture.size);
        assert_eq!(capture.size, display.physical);
        let at = |x: i32, y: i32| {
            let i = (usize::try_from(y).unwrap() * capture.size.width as usize + usize::try_from(x).unwrap()) * 4;
            <[u8; 4]>::try_from(&capture.rgba[i..i + 4]).unwrap()
        };
        assert_eq!(at(LEFT + WIDTH / 2, TOP + HEIGHT / 2), [0xE0, 0, 0, 255], "the window's red, as RGBA");

        let centre = OsPoint { x: f64::from(LEFT + WIDTH / 2), y: f64::from(TOP + HEIGHT / 2) };
        desktop.inject(&Input::MoveTo(centre)).unwrap();
        assert_eq!(desktop.cursor().unwrap(), centre);
        desktop.inject(&Input::Press(Button::Left)).unwrap();
        desktop.inject(&Input::Release(Button::Left)).unwrap();
        let client = (HEIGHT / 2) as isize * 0x1_0000 + (WIDTH / 2) as isize;
        wait_for("the click", || SEEN.lock().unwrap().contains(&(WM_LBUTTONDOWN, client)));

        let (_, app) = desktop.focus().unwrap().expect("a window has the keyboard");
        assert_eq!(app, me, "clicking it brought it forward");
        desktop.inject(&Input::Text("hé\n".into())).unwrap();
        desktop.inject(&Input::KeyDown(Key::Char('x'))).unwrap();
        desktop.inject(&Input::KeyUp(Key::Char('x'))).unwrap();
        let typed = |seen: &[(u32, isize)]| -> String {
            seen.iter().filter(|(m, _)| *m == WM_CHAR).filter_map(|(_, c)| char::from_u32(u32::try_from(*c).ok()?)).collect()
        };
        wait_for("the typing", || typed(&SEEN.lock().unwrap()) == "hé\rx");

        let fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let watch = {
            let fired = fired.clone();
            EscapeWatch::start(move || fired.store(true, std::sync::atomic::Ordering::SeqCst)).unwrap()
        };
        desktop.inject(&Input::KeyDown(Key::Escape)).unwrap();
        thread::sleep(Duration::from_millis(1500));
        desktop.inject(&Input::KeyUp(Key::Escape)).unwrap();
        assert!(!fired.load(std::sync::atomic::Ordering::SeqCst), "Silt's own Escape doesn't stop it");
        drop(watch);

        let none = desktop.ax_tree(100, |_| false).unwrap();
        assert!(none.children.is_empty(), "no app allowed, no tree");
        let tree = desktop.ax_tree(2001, move |app| app == me).unwrap();
        let mut seen = Vec::new();
        names(&tree, &mut seen);
        assert!(seen.iter().any(|name| name == TITLE), "the window's own node: {seen:?}");
    }
}
