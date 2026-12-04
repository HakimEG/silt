//! The person's own desktop (ADR 0161): the second computer an agent can
//! drive, only from a run outside Silt's sandbox whose workspace allows it.
//! The person grants it app by app, by window class, to one run; one run at
//! a time drives it on this machine; other windows are blacked out in its
//! captures and refuse its input; and Stop, or Escape held on a real
//! keyboard, ends it at once. A Wayland session is driven through its
//! portal instead, under rules of its own (`computer_wayland`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use silt_access::computer::{App, Grant, Granted, Grants, Request as GrantRequest, RunKey, RunRef, Scope, ThreadKey};
use tokio::sync::{broadcast, watch};

use crate::CoreError;
use crate::protocol::{BusEvent, HostAppChoice, HostAskView, HostDesktopView, HostDrivingView, HostGrant};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod win32;

/// The tool Silt adds for runs that may reach the person's desktop.
pub const DESKTOP_TOOL: &str = "desktop";
/// How long a call waits for the person's answer: below MCP clients' own
/// timeouts. Asking again keeps waiting on the same card.
const ASK_WAIT: Duration = Duration::from_secs(50);
/// An unanswered card goes once it's this old.
const ASK_OPEN_MS: i64 = 15 * 60 * 1000;
/// A run that made no call this long, such as one whose agent ended, gives
/// the desktop up to the next that asks.
const IDLE: Duration = Duration::from_mins(10);

/// [`DESKTOP_TOOL`] as `tools/list` gives it.
pub fn desktop_tool() -> Value {
    json!({
        "name": DESKTOP_TOOL,
        "description": "Choose the desktop your computer calls go to. `virtual`, the default, is this thread's own, in a \
    sandbox. `host` is the person's own screen: name the apps you need by window class or name, such as `firefox`, and \
    the person chooses which to allow for this run. Only those apps' windows show in your screenshots and take your \
    input; terminals and Silt are never allowed. One run at a time drives it, and the person can stop it at any moment.",
        "inputSchema": {
            "type": "object",
            "required": ["desktop"],
            "properties": {
                "desktop": {"type": "string", "enum": ["virtual", "host"]},
                "apps": {"type": "array", "items": {"type": "string"}, "description": "For `host`: the apps you need"},
                "why": {"type": "string", "description": "For `host`: what you'll do, shown to the person"},
            },
        },
    })
}

/// The run a call comes from, and what its rules let it reach.
#[derive(Debug, Clone)]
pub(crate) struct HostRun {
    pub(crate) run: RunRef,
    /// Its rules reach the host desktop, and it's outside Silt's sandbox.
    pub(crate) allowed: Result<(), String>,
    pub(crate) agent: String,
}

/// The run `token` hashes to, in `thread`.
pub(crate) fn run_ref(thread: silt_types::ThreadId, token: &str) -> RunRef {
    let hash = blake3::hash(token.as_bytes());
    RunRef { thread: ThreadKey(thread.to_string()), run: RunKey(hash.to_hex().to_string()) }
}

#[derive(Clone)]
pub(crate) struct HostDesktop(Arc<tokio::sync::Mutex<Host>>);

impl HostDesktop {
    pub(crate) fn new(bus: broadcast::Sender<BusEvent>, data_dir: &std::path::Path) -> Self {
        Self(Arc::new(tokio::sync::Mutex::new(Host { bus: Some(bus), data_dir: data_dir.to_owned(), ..Host::default() })))
    }
}

#[derive(Default)]
struct Host {
    grants: Grants,
    driver: Option<Arc<Driver>>,
    /// Runs whose computer calls go to the host desktop.
    on_host: HashSet<RunKey>,
    /// Runs the person stopped, and why, told on their next call.
    stopped: HashMap<RunKey, String>,
    asks: Vec<Ask>,
    next_ask: u64,
    bus: Option<broadcast::Sender<BusEvent>>,
    data_dir: std::path::PathBuf,
}

struct Ask {
    view: HostAskView,
    run: RunRef,
    answered: Arc<watch::Sender<Option<Answer>>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Answer {
    Granted(Vec<String>),
    Rejected,
}

impl Host {
    fn announce(&self) {
        if let Some(bus) = &self.bus {
            let _ = bus.send(BusEvent::Approvals);
        }
    }

    fn drop_old_asks(&mut self, now: i64) {
        self.asks.retain(|ask| now - ask.view.created_ms < ASK_OPEN_MS);
    }

    /// Ends `run`'s use of the desktop: its apps' grants, and the lock if
    /// it holds it.
    fn stop_run(&mut self, run: &RunRef, why: &str) -> bool {
        let driving = self.driver.as_ref().is_some_and(|driver| driver.run == *run);
        if driving && let Some(driver) = self.driver.take() {
            driver.stop();
        }
        let was_on = self.on_host.remove(&run.run);
        self.grants.end_host(run);
        if driving || was_on {
            self.stopped.insert(run.run.clone(), why.to_owned());
        }
        driving || was_on
    }
}

/// A tools/call result that is an error the agent reads.
pub(crate) fn told(text: &str) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": true})
}

fn said(text: &str) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": false})
}

impl HostDesktop {
    /// Whether `run`'s computer calls go to the host desktop: `Some` with
    /// what drives it when they do and it may, `Some(Err)` with what to tell
    /// the agent when they do and it may not.
    pub(crate) async fn route(&self, from: &HostRun) -> Option<Result<(Arc<Driver>, Vec<App>), String>> {
        let run = &from.run;
        let mut host = self.0.lock().await;
        // Rules can change while it drives: what they say now holds.
        if let Err(why) = &from.allowed
            && host.on_host.contains(&run.run)
        {
            host.stop_run(run, "the rules changed");
            host.announce();
            return Some(Err(why.clone()));
        }
        if let Some(why) = host.stopped.get(&run.run) {
            return Some(Err(format!(
                "The person stopped your use of their desktop ({why}). Call `{DESKTOP_TOOL}` with `host` to ask again, or with \
                 `virtual` to go back to this thread's own desktop."
            )));
        }
        if !host.on_host.contains(&run.run) {
            return None;
        }
        let apps: Vec<App> = host.grants.apps(run).into_iter().cloned().collect();
        match &host.driver {
            Some(driver) if driver.run == *run && !apps.is_empty() => Some(Ok((driver.clone(), apps))),
            _ => Some(Err(format!("Nothing on the person's desktop is granted to this run now; call `{DESKTOP_TOOL}` to ask."))),
        }
    }

    /// `desktop`'s call: switches the run's calls, asking the person for
    /// the apps it needs on theirs first.
    pub(crate) async fn choose(&self, from: HostRun, arguments: &Value) -> Result<Value, CoreError> {
        let run = from.run.clone();
        match arguments["desktop"].as_str() {
            Some("virtual") => {
                let mut host = self.0.lock().await;
                host.stopped.remove(&run.run);
                if host.stop_run(&run, "the agent went back to its virtual desktop") {
                    host.stopped.remove(&run.run);
                    host.announce();
                }
                Ok(said("Your computer calls go to this thread's virtual desktop. Take a screenshot before acting."))
            }
            Some("host") => {
                if let Err(why) = &from.allowed {
                    return Ok(told(why));
                }
                self.ask_for_host(from, arguments).await
            }
            _ => Ok(told("give `desktop`: `virtual` or `host`")),
        }
    }

    async fn ask_for_host(&self, from: HostRun, arguments: &Value) -> Result<Value, CoreError> {
        let run = from.run.clone();
        let wanted: Vec<App> = arguments["apps"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(App::new)
            .filter(|app| !app.as_str().is_empty())
            .collect();
        let why =
            arguments["why"].as_str().map(str::trim).filter(|why| !why.is_empty()).map(|why| why.chars().take(500).collect());
        let open = open_apps().await.map_err(CoreError::Invalid)?;
        let waiting = {
            let mut host = self.0.lock().await;
            host.drop_old_asks(crate::core::now_ms());
            if let Some(idle) = host.driver.as_ref().filter(|driver| driver.run.run != run.run && driver.idle() > IDLE) {
                let idle = idle.run.clone();
                host.stop_run(&idle, "it went unused for ten minutes");
            }
            if let Some(driver) = host.driver.as_ref().filter(|driver| driver.run.run != run.run) {
                let thread = driver.run.thread.0.clone();
                return Ok(told(&format!(
                    "Another run, in thread {thread}, is driving the person's desktop; one run at a time does. Use your \
                     virtual desktop, or ask later."
                )));
            }
            let held: Vec<App> = host.grants.apps(&run).into_iter().cloned().collect();
            if host.driver.is_some() && !held.is_empty() && wanted.iter().all(|app| held.contains(app)) {
                host.on_host.insert(run.run.clone());
                host.stopped.remove(&run.run);
                return Ok(said(&on_host_now(&held)));
            }
            match host.asks.iter().find(|ask| ask.run == run) {
                Some(ask) => ask.answered.subscribe(),
                None => {
                    host.next_ask += 1;
                    let id = host.next_ask;
                    let view = ask_view(id, &from, why, &wanted, &open);
                    let answered = Arc::new(watch::channel(None).0);
                    let waiting = answered.subscribe();
                    host.asks.push(Ask { view, run: run.clone(), answered });
                    host.announce();
                    waiting
                }
            }
        };
        match wait_for(waiting).await {
            Some(Answer::Granted(apps)) => Ok(said(&on_host_now(&apps.iter().map(|app| App::new(app)).collect::<Vec<_>>()))),
            Some(Answer::Rejected) => Ok(told("The person didn't allow their desktop. Use your virtual desktop instead.")),
            None => Ok(told(&format!(
                "The person hasn't answered yet. Call `{DESKTOP_TOOL}` with `host` again to keep waiting for them."
            ))),
        }
    }

    /// What the UI shows: the cards waiting, and the run driving, if any.
    pub(crate) async fn view(&self, thread: Option<&str>) -> HostDesktopView {
        let mut host = self.0.lock().await;
        host.drop_old_asks(crate::core::now_ms());
        let asks = host
            .asks
            .iter()
            .filter(|ask| thread.is_none_or(|thread| ask.view.thread == thread))
            .map(|ask| ask.view.clone())
            .collect();
        let driving =
            host.driver.as_ref().filter(|driver| thread.is_none_or(|thread| driver.run.thread.0 == thread)).map(|driver| {
                HostDrivingView {
                    thread: driver.run.thread.0.clone(),
                    apps: host.grants.apps(&driver.run).into_iter().map(|app| app.as_str().to_owned()).collect(),
                }
            });
        HostDesktopView { asks, driving }
    }

    /// The person's answer to card `id`: the apps they grant, each with
    /// the hash of its request as the card showed it, or none to refuse.
    pub(crate) async fn answer(&self, id: u64, granted: Vec<HostGrant>) -> Result<&'static str, CoreError> {
        let mut host = self.0.lock().await;
        let at = host
            .asks
            .iter()
            .position(|ask| ask.view.id == id)
            .ok_or_else(|| CoreError::Invalid(format!("no card {id} waits")))?;
        let run = host.asks[at].run.clone();
        if granted.is_empty() {
            let ask = host.asks.remove(at);
            ask.answered.send_replace(Some(Answer::Rejected));
            host.announce();
            return Ok("rejected");
        }
        let mut grants = Vec::new();
        for HostGrant { app, hash } in granted {
            let request = GrantRequest::new(
                Granted::HostApp { app: App::new(&app) },
                Scope::Run { thread: run.thread.clone(), run: run.run.clone() },
            )
            .map_err(|error| CoreError::Invalid(error.to_string()))?;
            grants.push(Grant::approved(request, &hash).map_err(|error| CoreError::Invalid(error.to_string()))?);
        }
        if let Some(driver) = host.driver.as_ref().filter(|driver| driver.run != run) {
            return Err(CoreError::Invalid(format!(
                "a run in thread {} drives this desktop now; stop it before allowing another",
                driver.run.thread.0
            )));
        }
        if host.driver.is_none() {
            let apps: Vec<App> = grants
                .iter()
                .filter_map(|grant| match &grant.request.granted {
                    Granted::HostApp { app } => Some(app.clone()),
                    Granted::Virtual => None,
                })
                .collect();
            let data_dir = host.data_dir.clone();
            // A Wayland portal's dialog waits for the person: other calls
            // mustn't wait behind it.
            drop(host);
            let driver = Driver::start(run.clone(), self.clone(), &data_dir, &apps).await.map_err(CoreError::Invalid)?;
            host = self.0.lock().await;
            if host.driver.is_some() {
                driver.stop();
                return Err(CoreError::Invalid("another run took this desktop meanwhile".into()));
            }
            let at = host.asks.iter().position(|ask| ask.view.id == id);
            let Some(at) = at else {
                driver.stop();
                return Err(CoreError::Invalid(format!("card {id} was answered or withdrawn meanwhile")));
            };
            host.driver = Some(Arc::new(driver));
            return Ok(self.granted(&mut host, at, run, grants));
        }
        Ok(self.granted(&mut host, at, run, grants))
    }

    /// Records the person's grants for card `at`, whose run drives now.
    fn granted(&self, host: &mut Host, at: usize, run: RunRef, grants: Vec<Grant>) -> &'static str {
        let apps: Vec<String> = grants
            .iter()
            .filter_map(|grant| match &grant.request.granted {
                Granted::HostApp { app } => Some(app.as_str().to_owned()),
                Granted::Virtual => None,
            })
            .collect();
        for grant in grants {
            host.grants.add(grant);
        }
        host.on_host.insert(run.run.clone());
        host.stopped.remove(&run.run);
        let ask = host.asks.remove(at);
        ask.answered.send_replace(Some(Answer::Granted(apps)));
        host.announce();
        "granted"
    }

    /// Stop: ends the thread's runs' use of the desktop at once.
    pub(crate) async fn stop_thread(&self, thread: &str, why: &str) -> bool {
        let mut host = self.0.lock().await;
        let runs: Vec<RunRef> = host
            .driver
            .iter()
            .map(|driver| driver.run.clone())
            .chain(host.asks.iter().map(|ask| ask.run.clone()))
            .filter(|run| run.thread.0 == thread)
            .collect();
        let mut stopped = false;
        for run in runs {
            stopped |= host.stop_run(&run, why);
        }
        let before = host.asks.len();
        host.asks.retain(|ask| {
            let theirs = ask.run.thread.0 == thread;
            if theirs {
                ask.answered.send_replace(Some(Answer::Rejected));
            }
            !theirs
        });
        stopped |= host.asks.len() != before;
        if stopped {
            host.announce();
        }
        stopped
    }

    /// Escape was held: whoever drives stops.
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    fn held_escape(&self) {
        self.stop_driving("they held Escape", None);
    }

    /// Whoever drives stops, for `why`; only `only` when given, so an old
    /// session's end never stops a later run.
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    fn stop_driving(&self, why: &'static str, only: Option<RunRef>) {
        let host = self.clone();
        tokio::spawn(async move {
            let mut held = host.0.lock().await;
            let driving = held.driver.as_ref().map(|driver| driver.run.clone());
            if let Some(run) = driving.filter(|run| only.as_ref().is_none_or(|only| only == run)) {
                held.stop_run(&run, why);
                held.announce();
            }
        });
    }
}

async fn wait_for(mut waiting: watch::Receiver<Option<Answer>>) -> Option<Answer> {
    let answered = tokio::time::timeout(ASK_WAIT, waiting.wait_for(Option::is_some)).await;
    match answered {
        Ok(Ok(answer)) => answer.clone(),
        _ => None,
    }
}

fn on_host_now(apps: &[App]) -> String {
    let names: Vec<&str> = apps.iter().map(App::as_str).collect();
    format!(
        "Your computer calls go to the person's own desktop now, with: {}. Only these apps' windows show in your \
         screenshots, the rest is black, and only they take your input; click into one before typing. Take a \
         screenshot before acting. The person can stop you at any moment.",
        names.join(", ")
    )
}

/// The card for `from`'s ask: the apps open on the desktop now, and those
/// it asked for that aren't open.
fn ask_view(id: u64, from: &HostRun, why: Option<String>, wanted: &[App], open: &[(String, Vec<String>)]) -> HostAskView {
    let scope = Scope::Run { thread: from.run.thread.clone(), run: from.run.run.clone() };
    let choice = |class: &str, windows: Vec<String>| {
        let app = App::new(class);
        let hash = GrantRequest::new(Granted::HostApp { app: app.clone() }, scope.clone()).ok().map(|request| request.hash());
        HostAppChoice { class: class.to_owned(), windows, asked: wanted.contains(&app), never: app.never(), hash }
    };
    let mut apps: Vec<HostAppChoice> = open.iter().map(|(class, windows)| choice(class, windows.clone())).collect();
    for app in wanted {
        if !apps.iter().any(|choice| App::new(&choice.class) == *app) {
            apps.push(choice(app.as_str(), Vec::new()));
        }
    }
    apps.sort_by_key(|choice| (choice.never, !choice.asked));
    HostAskView { id, thread: from.run.thread.0.clone(), agent: from.agent.clone(), why, apps, created_ms: crate::core::now_ms() }
}

/// The apps with windows on the person's desktop now, by class, with
/// their windows' titles.
#[cfg(target_os = "linux")]
async fn open_apps() -> Result<Vec<(String, Vec<String>)>, String> {
    if silt_os::wayland::is_session() {
        return tokio::task::spawn_blocking(crate::computer_wayland::open_apps).await.map_err(|error| error.to_string());
    }
    tokio::task::spawn_blocking(|| {
        let display = silt_os::x11::Display::open(None).map_err(|error| unreachable_display(&error))?;
        let titled = display.windows().map_err(|error| error.to_string())?;
        let mut apps: Vec<(String, Vec<String>)> = Vec::new();
        for window in display.stack().map_err(|error| error.to_string())? {
            if window.class.is_empty() {
                continue;
            }
            let title = titled
                .iter()
                .find(|titled| titled.class == window.class && !titled.title.is_empty())
                .map(|titled| titled.title.clone());
            match apps.iter_mut().find(|(class, _)| App::new(class) == App::new(&window.class)) {
                Some((_, titles)) => titles.extend(title.filter(|title| !titles.contains(title))),
                None => apps.push((window.class.clone(), title.into_iter().collect())),
            }
        }
        Ok(apps)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(windows)]
async fn open_apps() -> Result<Vec<(String, Vec<String>)>, String> {
    tokio::task::spawn_blocking(win32::open_apps).await.map_err(|error| error.to_string())?
}

#[cfg(target_os = "macos")]
async fn open_apps() -> Result<Vec<(String, Vec<String>)>, String> {
    macos::open_apps().await
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
async fn open_apps() -> Result<Vec<(String, Vec<String>)>, String> {
    Err("only Linux's X11 desktop can be driven so far".into())
}

#[cfg(target_os = "linux")]
fn unreachable_display(error: &silt_os::x11::X11Error) -> String {
    match std::env::var_os("DISPLAY") {
        None => "Silt's daemon has no DISPLAY or WAYLAND_DISPLAY, so it can't reach this machine's desktop; start it from \
                 your desktop session"
            .into(),
        Some(display) => format!("can't reach this machine's desktop ({}): {error}", display.to_string_lossy()),
    }
}

/// The run driving the desktop: its connection, the sessions its calls go
/// through, the machine's lock and the Escape watch.
pub(crate) struct Driver {
    run: RunRef,
    stopped: Arc<std::sync::atomic::AtomicBool>,
    last_call: std::sync::Mutex<std::time::Instant>,
    #[cfg(target_os = "linux")]
    screen: Screen,
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    sessions: std::sync::Mutex<HashMap<silt_computer::Profile, silt_computer::Session>>,
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    _lock: std::fs::File,
    #[cfg(target_os = "macos")]
    poster: std::sync::Mutex<silt_os::quartz::Poster>,
    #[cfg(target_os = "macos")]
    _watch: silt_os::quartz::EscapeWatch,
    #[cfg(windows)]
    desktop: silt_os::win32::Desktop,
    #[cfg(windows)]
    _watch: silt_os::win32::EscapeWatch,
}

/// What a driver reads and drives: an X11 display, or a Wayland session's
/// portal.
#[cfg(target_os = "linux")]
enum Screen {
    X11 { display: Box<std::sync::Mutex<silt_os::x11::Display>>, _watch: silt_os::x11::EscapeWatch },
    Wayland(Arc<crate::computer_wayland::Wayland>),
}

impl Driver {
    fn stop(&self) {
        self.stopped.store(true, std::sync::atomic::Ordering::SeqCst);
        #[cfg(target_os = "linux")]
        if let Screen::Wayland(wayland) = &self.screen {
            let wayland = wayland.clone();
            tokio::spawn(async move { wayland.close().await });
        }
    }

    fn idle(&self) -> Duration {
        self.last_call.lock().map_or(Duration::ZERO, |last| last.elapsed())
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    fn called(&self) {
        if let Ok(mut last) = self.last_call.lock() {
            *last = std::time::Instant::now();
        }
    }

    #[cfg(target_os = "linux")]
    async fn start(run: RunRef, host: HostDesktop, data_dir: &std::path::Path, apps: &[App]) -> Result<Self, String> {
        if silt_os::wayland::is_session() {
            return Self::start_wayland(run, host, data_dir, apps).await;
        }
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let on_escape = stopped.clone();
        let handle = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            let lock = machine_lock()?;
            let display = silt_os::x11::Display::open(None).map_err(|error| unreachable_display(&error))?;
            let watch = silt_os::x11::EscapeWatch::start(None, move || {
                on_escape.store(true, std::sync::atomic::Ordering::SeqCst);
                let _entered = handle.enter();
                host.held_escape();
            })
            .map_err(|error| error.to_string())?;
            Ok(Self {
                run,
                stopped,
                last_call: std::sync::Mutex::new(std::time::Instant::now()),
                screen: Screen::X11 { display: Box::new(std::sync::Mutex::new(display)), _watch: watch },
                sessions: std::sync::Mutex::default(),
                _lock: lock,
            })
        })
        .await
        .map_err(|error| error.to_string())?
    }

    /// On Wayland: the portal's session, whose dialog asks the person to
    /// pick the windows to share unless a token from the last session for
    /// these apps restores it.
    #[cfg(target_os = "linux")]
    async fn start_wayland(run: RunRef, host: HostDesktop, data_dir: &std::path::Path, apps: &[App]) -> Result<Self, String> {
        use crate::computer_wayland::{STOP_SHORTCUT, Wayland, remember_token, restore_token};
        let lock = tokio::task::spawn_blocking(machine_lock).await.map_err(|error| error.to_string())??;
        let token = restore_token(data_dir, apps);
        let shared = silt_os::wayland::portal::share(token.as_deref()).await.map_err(|error| error.to_string())?;
        remember_token(data_dir, apps, shared.restore_token.as_deref());
        let wayland = Arc::new(Wayland::open(shared).await?);
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (closed, on_close, stopping, this_run) = (wayland.clone(), stopped.clone(), host.clone(), run.clone());
        tokio::spawn(async move {
            closed.closed().await;
            on_close.store(true, std::sync::atomic::Ordering::SeqCst);
            stopping.stop_driving("they stopped sharing their screen", Some(this_run));
        });
        let shortcut =
            STOP_SHORTCUT.get_or_init(|| async { silt_os::wayland::portal::stop_shortcut().await.map(Arc::new) }).await;
        if let Some(shortcut) = shortcut.clone()
            && STOP_SHORTCUT_WATCHED.set(()).is_ok()
        {
            tokio::spawn(async move {
                loop {
                    shortcut.pressed().await;
                    host.stop_driving("they pressed the stop shortcut", None);
                }
            });
        }
        Ok(Self {
            run,
            stopped,
            last_call: std::sync::Mutex::new(std::time::Instant::now()),
            screen: Screen::Wayland(wayland),
            sessions: std::sync::Mutex::default(),
            _lock: lock,
        })
    }

    #[cfg(windows)]
    async fn start(run: RunRef, host: HostDesktop, _: &std::path::Path, _: &[App]) -> Result<Self, String> {
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let on_escape = stopped.clone();
        let handle = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            let (desktop, lock, watch) = win32::start(move || {
                on_escape.store(true, std::sync::atomic::Ordering::SeqCst);
                let _entered = handle.enter();
                host.held_escape();
            })?;
            Ok(Self {
                run,
                stopped,
                last_call: std::sync::Mutex::new(std::time::Instant::now()),
                sessions: std::sync::Mutex::default(),
                _lock: lock,
                desktop,
                _watch: watch,
            })
        })
        .await
        .map_err(|error| error.to_string())?
    }

    #[cfg(target_os = "macos")]
    async fn start(run: RunRef, host: HostDesktop, _: &std::path::Path, _: &[App]) -> Result<Self, String> {
        macos::start(run, host).await
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    async fn start(_: RunRef, _: HostDesktop, _: &std::path::Path, _: &[App]) -> Result<Self, String> {
        Err("only Linux's X11 desktop can be driven so far".into())
    }
}

#[cfg(target_os = "linux")]
static STOP_SHORTCUT_WATCHED: std::sync::OnceLock<()> = std::sync::OnceLock::new();

/// One run at a time on this machine, across every Silt on it: a lock on a
/// file named for the display, held while the run drives it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn machine_lock() -> Result<std::fs::File, String> {
    #[cfg(target_os = "linux")]
    let variable = if silt_os::wayland::is_session() { "WAYLAND_DISPLAY" } else { "DISPLAY" };
    #[cfg(target_os = "macos")]
    let variable = "DISPLAY";
    let display = std::env::var(variable).unwrap_or_default();
    let name: String = display.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, std::path::PathBuf::from);
    let path = dir.join(format!("silt-desktop{name}.lock"));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|error| format!("can't make the desktop's lock {}: {error}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => {
            Err("another Silt on this machine is driving its desktop; one run at a time does".into())
        }
        Err(std::fs::TryLockError::Error(error)) => Err(format!("can't lock the desktop: {error}")),
    }
}

/// A computer call on the host desktop, through the run's session.
#[cfg(target_os = "linux")]
pub(crate) async fn call(
    driver: Arc<Driver>,
    apps: Vec<App>,
    profile: &str,
    tool: &str,
    arguments: Value,
) -> Result<Value, CoreError> {
    let profile: silt_computer::Profile =
        profile.parse().map_err(|error: silt_computer::profile::UnknownProfile| CoreError::Invalid(error.to_string()))?;
    if tool == crate::computer_calls::LAUNCH_TOOL {
        return Ok(told("Programs aren't started on the person's desktop; ask them to open the app, then take a screenshot."));
    }
    let tool = tool.to_owned();
    driver.called();
    tokio::task::spawn_blocking(move || {
        let mut sessions = driver.sessions.lock().map_err(|_| CoreError::Invalid("the desktop's session broke".into()))?;
        let result = match &driver.screen {
            Screen::X11 { display, .. } => {
                let mut display = display.lock().map_err(|_| CoreError::Invalid("the desktop's display broke".into()))?;
                let mut computer = HostComputer {
                    x11: crate::computer::X11Computer::new(
                        &mut display,
                        // The person's own accessibility bus reaches every app of theirs, granted or not.
                        Err("the person's desktop is driven by screenshots"),
                    ),
                    apps: &apps,
                    stopped: &driver.stopped,
                };
                run_call(&mut computer, &mut sessions, profile, &tool, &arguments)
            }
            Screen::Wayland(wayland) => {
                let mut computer = wayland.computer(&apps, &driver.stopped).map_err(CoreError::Invalid)?;
                run_call(&mut computer, &mut sessions, profile, &tool, &arguments)
            }
        };
        serde_json::to_value(result).map_err(|error| CoreError::Invalid(error.to_string()))
    })
    .await
    .map_err(|error| CoreError::Invalid(error.to_string()))?
}

/// One call through the run's session for `profile`. A screen whose size
/// changed, as a shared Wayland window's does, starts a new session, which
/// wants a fresh look before input.
#[cfg(target_os = "linux")]
fn run_call<C: silt_computer::Computer>(
    computer: &mut C,
    sessions: &mut HashMap<silt_computer::Profile, silt_computer::Session>,
    profile: silt_computer::Profile,
    tool: &str,
    arguments: &Value,
) -> silt_computer::ToolResult {
    let display = computer.display();
    let fresh = || silt_computer::Session::new(display, silt_computer::DEFAULT_CANVAS, profile.grid());
    let session = sessions.entry(profile).or_insert_with(fresh);
    if session.frame().display() != display {
        *session = fresh();
    }
    match profile.parse(tool, arguments, session.frame(), silt_computer::Target::Desktop) {
        Ok(call) => {
            let outcome = session.run(computer, &call.actions, profile.lists_windows(tool));
            profile.answer(&call, &outcome, session.frame())
        }
        Err(error) => profile.invalid(tool, &error),
    }
}

#[cfg(windows)]
pub(crate) async fn call(
    driver: Arc<Driver>,
    apps: Vec<App>,
    profile: &str,
    tool: &str,
    arguments: Value,
) -> Result<Value, CoreError> {
    let profile: silt_computer::Profile =
        profile.parse().map_err(|error: silt_computer::profile::UnknownProfile| CoreError::Invalid(error.to_string()))?;
    if tool == crate::computer_calls::LAUNCH_TOOL {
        return Ok(told("Programs aren't started on the person's desktop; ask them to open the app, then take a screenshot."));
    }
    let tool = tool.to_owned();
    driver.called();
    tokio::task::spawn_blocking(move || {
        let computer = win32::HostComputer::new(&driver.desktop, &apps, &driver.stopped);
        let mut sessions = driver.sessions.lock().map_err(|_| CoreError::Invalid("the desktop's session broke".into()))?;
        win32::call(computer, &mut sessions, profile, &tool, &arguments)
    })
    .await
    .map_err(|error| CoreError::Invalid(error.to_string()))?
}

#[cfg(target_os = "macos")]
pub(crate) use macos::call;

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(crate) async fn call(_: Arc<Driver>, _: Vec<App>, _: &str, _: &str, _: Value) -> Result<Value, CoreError> {
    Err(CoreError::Invalid("only Linux's X11 desktop can be driven so far".into()))
}

/// The person's display, kept to the granted apps.
#[cfg(target_os = "linux")]
struct HostComputer<'a> {
    x11: crate::computer::X11Computer<'a>,
    apps: &'a [App],
    stopped: &'a std::sync::atomic::AtomicBool,
}

#[cfg(target_os = "linux")]
const NOT_GRANTED: &str = "That isn't a window of an app the person allowed; it's black in your screenshots.";

#[cfg(target_os = "linux")]
impl HostComputer<'_> {
    fn granted(&self, class: &str) -> bool {
        let app = App::new(class);
        !app.never() && self.apps.contains(&app)
    }

    fn stack(&self) -> Result<Vec<silt_computer::host::Stacked>, String> {
        let windows = self.x11.x11().stack().map_err(|error| error.to_string())?;
        Ok(windows
            .into_iter()
            .map(|window| silt_computer::host::Stacked {
                app: window.class,
                bounds: silt_computer::OsRect {
                    x: window.x.into(),
                    y: window.y.into(),
                    width: window.width.into(),
                    height: window.height.into(),
                },
            })
            .collect())
    }

    fn still_on(&self) -> Result<(), String> {
        if self.stopped.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("The person stopped your use of their desktop.".into());
        }
        Ok(())
    }

    /// Whether `input` lands in a granted app's window. Letting go of a
    /// button or key always may, so none is left held down.
    fn admits(&mut self, input: &silt_computer::Input) -> Result<(), String> {
        use silt_computer::Input;
        let stack = self.stack()?;
        let pointer_in = |computer: &mut Self, stack: &[silt_computer::host::Stacked]| -> Result<bool, String> {
            let at = silt_computer::Computer::cursor(&mut computer.x11)?;
            Ok(silt_computer::host::admits(stack, |app| computer.granted(app), at))
        };
        let admitted = match input {
            Input::Release(_) | Input::KeyUp(_) => true,
            Input::MoveTo(at) => silt_computer::host::admits(&stack, |app| self.granted(app), *at),
            Input::Press(_) | Input::Wheel { .. } => pointer_in(self, &stack)?,
            Input::KeyDown(_) | Input::Text(_) => match self.x11.x11().focus().map_err(|error| error.to_string())? {
                silt_os::x11::Focus::Window(id) => {
                    let frames = self.x11.x11().stack().map_err(|error| error.to_string())?;
                    frames.iter().find(|frame| frame.id == id).is_some_and(|frame| self.granted(&frame.class))
                }
                silt_os::x11::Focus::Pointer => pointer_in(self, &stack)?,
                silt_os::x11::Focus::None => false,
            },
        };
        if admitted { Ok(()) } else { Err(NOT_GRANTED.into()) }
    }
}

#[cfg(target_os = "linux")]
impl silt_computer::Computer for HostComputer<'_> {
    type Error = String;

    fn display(&self) -> silt_computer::Display {
        self.x11.display()
    }

    fn capture(&mut self) -> Result<silt_computer::Capture, String> {
        self.still_on()?;
        let stack = self.stack()?;
        let mut capture = self.x11.capture()?;
        silt_computer::host::black_out(&mut capture, &stack, |app| self.granted(app));
        Ok(capture)
    }

    fn inject(&mut self, input: &silt_computer::Input) -> Result<(), String> {
        self.still_on()?;
        self.admits(input)?;
        self.x11.inject(input)
    }

    fn cursor(&mut self) -> Result<silt_computer::OsPoint, String> {
        self.x11.cursor()
    }

    fn ax_tree(&mut self) -> Result<silt_computer::AxNode, String> {
        self.x11.ax_tree()
    }

    fn ax_act(&mut self, handle: &str, verb: silt_computer::AxVerb, value: Option<&str>) -> Result<(), String> {
        self.x11.ax_act(handle, verb, value)
    }

    fn windows(&mut self) -> Result<Vec<silt_computer::Window>, String> {
        Ok(self
            .stack()?
            .into_iter()
            .filter(|window| self.granted(&window.app))
            .map(|window| silt_computer::Window { title: String::new(), app: window.app, bounds: window.bounds, focused: false })
            .collect())
    }

    fn sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from(thread: u128, token: &str) -> HostRun {
        HostRun { run: run_ref(silt_types::ThreadId(thread), token), allowed: Ok(()), agent: "Claude".into() }
    }

    #[test]
    fn a_card_offers_what_is_open_and_what_was_asked() {
        let asker = from(7, "token");
        let open = vec![
            ("Ledger".to_owned(), vec!["Ledger — q3.ledger".to_owned()]),
            ("Alacritty".to_owned(), vec!["~".to_owned()]),
            ("Nautilus".to_owned(), vec![]),
        ];
        let view = ask_view(1, &asker, Some("check the export".into()), &[App::new("ledger"), App::new("gimp")], &open);
        let shown: Vec<(&str, bool, bool)> = view.apps.iter().map(|app| (app.class.as_str(), app.asked, app.never)).collect();
        assert_eq!(
            shown,
            [("Ledger", true, false), ("gimp", true, false), ("Nautilus", false, false), ("Alacritty", false, true)]
        );
        assert!(view.apps[3].hash.is_none(), "a terminal has nothing to approve");
        let ledger = GrantRequest::new(
            Granted::HostApp { app: App::new("ledger") },
            Scope::Run { thread: asker.run.thread.clone(), run: asker.run.run.clone() },
        )
        .unwrap();
        assert_eq!(view.apps[0].hash.as_deref(), Some(ledger.hash().as_str()), "bound to this run and app");
        assert_eq!(view.thread, silt_types::ThreadId(7).to_string());
    }
}
