//! What a `silt` command and the app ask before anything shows, answered
//! by whoever asks rather than in a turn of the core (ADR 0169): the core
//! may be an hour into recording a change, and neither a command nor
//! switching to this machine should wait for that.
//!
//! The core tells the front door the little it needs of it, at the end of
//! each of its turns: how many agents work, and which clones it knows.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};
use std::time::Duration;

use silt_git::Repo;
use silt_store::Store;
use tokio::sync::broadcast;
use tracing::warn;

use crate::core::{CoreError, Event, ExeStamp, to_response};
use crate::protocol::{BusEvent, DaemonBuild, LongestEvent, Request, Response};
use crate::route::Doors;
use crate::watch::{Watched, Watchers};
use crate::web::WebInfo;

#[derive(Clone)]
pub(crate) struct FrontDoor(Arc<Front>);

struct Front {
    data_dir: PathBuf,
    store: Store,
    /// The ways into the daemon's sides, for the web UI it starts.
    doors: Doors,
    bus: broadcast::Sender<BusEvent>,
    themes: Arc<Themes>,
    /// The program this daemon started from, and that file as it was then,
    /// to tell when an install replaced it.
    exe: Option<(PathBuf, ExeStamp)>,
    /// How many agents the web UI started work now, as the core last said.
    working: AtomicUsize,
    /// The program to restart this daemon on once no agent works in it.
    restart_when_idle: Mutex<Option<PathBuf>>,
    /// The clones the core knows, as it last said.
    clones: RwLock<HashSet<PathBuf>>,
    web: tokio::sync::OnceCell<WebInfo>,
    /// The longest event each side took a turn for, as each last said.
    longest: Mutex<Vec<LongestEvent>>,
}

/// The person's themes, read from their files alone.
pub(crate) struct Themes {
    data_dir: PathBuf,
    bus: broadcast::Sender<BusEvent>,
    watchers: Arc<Watchers>,
    watches: bool,
    /// The watch on `themes/`, from the first page that asks for a theme.
    watch: OnceLock<Option<Watched>>,
}

impl Themes {
    /// Only a daemon watches its themes: a hook's process has no page to tell.
    pub(crate) fn new(data_dir: &Path, bus: broadcast::Sender<BusEvent>, watchers: Arc<Watchers>, watches: bool) -> Self {
        Self { data_dir: data_dir.to_owned(), bus, watchers, watches, watch: OnceLock::new() }
    }

    /// The CSS for what's picked, or for `light`, `dark` and `text` in its
    /// place, with the mode and motion a page starts in. Reads files.
    pub(crate) fn css(
        &self,
        light: Option<String>,
        dark: Option<String>,
        text: Option<silt_theme::TextSettings>,
    ) -> serde_json::Value {
        self.watch();
        let appearance = crate::theme::appearance(&self.data_dir);
        let motion = text.as_ref().unwrap_or(&appearance.text).motion_attribute();
        let css = crate::theme::css(&self.data_dir, light, dark, text);
        serde_json::json!({ "css": css, "mode": appearance.mode, "motion": motion })
    }

    /// Tells every page when a theme file is saved, so a theme's author sees
    /// it as they write it (ADR 0098).
    pub(crate) fn watch(&self) {
        self.watch.get_or_init(|| {
            if !self.watches {
                return None;
            }
            let dir = crate::theme::themes_dir(&self.data_dir);
            std::fs::create_dir_all(&dir).ok()?;
            let bus = self.bus.clone();
            Some(self.watchers.watch(&dir, move |_| {
                let _ = bus.send(BusEvent::Appearance);
            }))
        });
    }
}

impl FrontDoor {
    /// `doors` are where the web UI it starts sends its requests.
    pub(crate) fn new(data_dir: &Path, store: Store, doors: Doors, resident: bool) -> Self {
        let bus = broadcast::channel(crate::bus::CAPACITY).0;
        let themes = Arc::new(Themes::new(data_dir, bus.clone(), Watchers::new(), resident));
        Self(Arc::new(Front {
            data_dir: data_dir.to_owned(),
            store,
            doors,
            bus,
            themes,
            exe: std::env::current_exe().ok().and_then(|exe| ExeStamp::of(&exe).map(|stamp| (exe, stamp))),
            working: AtomicUsize::new(0),
            restart_when_idle: Mutex::new(None),
            clones: RwLock::default(),
            web: tokio::sync::OnceCell::new(),
            longest: Mutex::default(),
        }))
    }

    pub(crate) fn bus(&self) -> &broadcast::Sender<BusEvent> {
        &self.0.bus
    }

    pub(crate) fn watchers(&self) -> Arc<Watchers> {
        Arc::clone(&self.0.themes.watchers)
    }

    pub(crate) fn themes(&self) -> &Arc<Themes> {
        &self.0.themes
    }

    pub(crate) fn exe(&self) -> Option<&Path> {
        self.0.exe.as_ref().map(|(exe, _)| exe.as_path())
    }

    /// What the core knows now that the front door answers from.
    pub(crate) fn told(&self, working: usize, clones: impl Iterator<Item = PathBuf>) {
        self.0.working.store(working, Ordering::Relaxed);
        let clones: HashSet<PathBuf> = clones.collect();
        if *self.0.clones.read().unwrap_or_else(PoisonError::into_inner) != clones {
            *self.0.clones.write().unwrap_or_else(PoisonError::into_inner) = clones;
        }
    }

    pub(crate) fn build(&self) -> DaemonBuild {
        let replaced = self.0.exe.as_ref().is_some_and(|(exe, at)| ExeStamp::of(exe).is_some_and(|now| now != *at));
        // Sessions it records live on through a restart, as their wrappers
        // record them meanwhile and hand them to the next daemon (ADR 0018).
        let working = self.0.working.load(Ordering::Relaxed);
        DaemonBuild { exe: self.exe().map(Path::to_owned), replaced, working }
    }

    pub(crate) fn restart_when_idle(&self, exe: PathBuf) {
        *self.0.restart_when_idle.lock().unwrap_or_else(PoisonError::into_inner) = Some(exe);
    }

    /// The program to restart on, if one was asked for; asked for no longer.
    pub(crate) fn take_restart(&self) -> Option<PathBuf> {
        self.0.restart_when_idle.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    pub(crate) fn restart_wanted(&self) -> bool {
        self.0.restart_when_idle.lock().unwrap_or_else(PoisonError::into_inner).is_some()
    }

    /// The web UI, started if it isn't yet.
    pub(crate) async fn web(&self) -> Result<&WebInfo, CoreError> {
        let front = &self.0;
        let web = front
            .web
            .get_or_try_init(|| async {
                let (data_dir, store) = (front.data_dir.clone(), front.store.clone());
                // What earlier pages left behind, before a page can add more.
                crate::queue::drop_unqueued_files(&data_dir, &store).await;
                let _ = tokio::task::spawn_blocking(move || {
                    crate::media::drop_stale_uploads(&data_dir);
                    crate::media::prune_previews(&data_dir, store.blobs());
                })
                .await;
                crate::web::start(front.doors.clone(), front.bus.clone(), Arc::clone(&front.themes)).await
            })
            .await?;
        Ok(web)
    }

    /// The web UI's URL, starting it first if needed; with `once`, one that
    /// works a single time, to hand to another program. Opened from `cwd`,
    /// it opens on that clone's project, which the core is told to remember.
    pub(crate) async fn open_web(&self, cwd: Option<PathBuf>, once: bool) -> Result<String, CoreError> {
        let project = match cwd {
            Some(cwd) => self.project_at(cwd).await,
            None => None,
        };
        let web = self.web().await?;
        Ok(if once { web.one_time_url(project.as_deref()) } else { web.url(project.as_deref()) })
    }

    /// The clone at `cwd`, if the core knows it or is about to: it remembers
    /// any clone a page is opened from, in a turn of its own.
    async fn project_at(&self, cwd: PathBuf) -> Option<PathBuf> {
        let found = {
            let cwd = cwd.clone();
            tokio::task::spawn_blocking(move || {
                let repo = Repo::discover_clone(&cwd).ok()?;
                let remembered = repo.project().is_ok_and(|project| !silt_types::is_memory(&project));
                Some((repo.root().to_owned(), remembered))
            })
            .await
            .ok()
            .flatten()
        };
        let (root, remembered) = found?;
        if remembered {
            let _ = self.0.doors.agents_events().send(Event::RememberClone { cwd });
        }
        let known = self.0.clones.read().unwrap_or_else(PoisonError::into_inner).contains(&root);
        (known || remembered).then_some(root)
    }

    /// Whether the front door answers `request`; anything else is the
    /// core's, as these are too when wrapped for a server or a run.
    pub(crate) fn answers(request: &Request) -> bool {
        matches!(
            request,
            Request::AgentHomes
                | Request::DaemonBuild
                | Request::LongestEvents { .. }
                | Request::RestartWhenIdle { .. }
                | Request::ThemeCss { .. }
                | Request::OpenWeb { .. }
        )
    }

    /// Answers one of the requests [`Self::answers`] names.
    pub(crate) async fn answer(&self, request: Request) -> Response {
        match request {
            Request::AgentHomes => Response::ok(agent_homes()),
            Request::DaemonBuild => Response::ok(self.build()),
            Request::LongestEvents { reset } => Response::ok(self.longest_events(reset)),
            Request::RestartWhenIdle { exe } => {
                self.restart_when_idle(exe);
                Response::ok(())
            }
            Request::ThemeCss { light, dark, text } => {
                let themes = Arc::clone(&self.0.themes);
                match tokio::task::spawn_blocking(move || themes.css(light, dark, text)).await {
                    Ok(theme) => Response::ok(theme),
                    Err(error) => {
                        warn!(%error, "could not read the themes");
                        Response::error("could not read the themes")
                    }
                }
            }
            Request::OpenWeb { cwd, once } => to_response(self.open_web(cwd, once).await),
            _ => Response::error("that's asked of the daemon's core"),
        }
    }
}

impl FrontDoor {
    /// A side took `took` for a turn on `event`: kept if it's its longest.
    pub(crate) fn took(&self, side: &str, event: &str, took: Duration) {
        let ms = u64::try_from(took.as_millis()).unwrap_or(u64::MAX);
        let mut longest = self.0.longest.lock().unwrap_or_else(PoisonError::into_inner);
        match longest.iter_mut().find(|kept| kept.side == side) {
            Some(kept) if kept.ms >= ms => {}
            Some(kept) => (kept.event, kept.ms) = (event.to_owned(), ms),
            None => longest.push(LongestEvent { side: side.to_owned(), event: event.to_owned(), ms }),
        }
    }

    /// Each side's longest event so far, starting over with `reset`.
    pub(crate) fn longest_events(&self, reset: bool) -> Vec<LongestEvent> {
        let mut longest = self.0.longest.lock().unwrap_or_else(PoisonError::into_inner);
        if reset { std::mem::take(&mut *longest) } else { longest.clone() }
    }
}

/// Where this daemon looks for agents' sessions: each of
/// `silt_agents::HOME_VARIABLES` with its value here.
pub(crate) fn agent_homes() -> Vec<(&'static str, Option<String>)> {
    silt_agents::HOME_VARIABLES.iter().map(|name| (*name, std::env::var(name).ok())).collect()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::sync::mpsc;

    use super::*;

    /// A front door whose core takes nothing: its queues are held, never read.
    struct Unanswered {
        front: FrontDoor,
        _inbox: mpsc::UnboundedReceiver<Event>,
        _views: mpsc::UnboundedReceiver<Event>,
        data: tempfile::TempDir,
    }

    async fn unanswered() -> Unanswered {
        let data = tempfile::tempdir().expect("temp dir");
        let store = Store::open(data.path()).await.expect("opens");
        let (events, inbox) = mpsc::unbounded_channel();
        let (views, viewed) = mpsc::unbounded_channel();
        let front = FrontDoor::new(data.path(), store, Doors::one(crate::route::Door::new(events, views)), true);
        Unanswered { front, _inbox: inbox, _views: viewed, data }
    }

    async fn asked(front: &FrontDoor, request: Request) -> serde_json::Value {
        assert!(FrontDoor::answers(&request), "left to the core: {request:?}");
        let answered = tokio::time::timeout(Duration::from_secs(5), front.answer(request)).await.expect("answers by itself");
        match answered {
            Response::Ok { data } => data,
            Response::Error { message } => panic!("refused: {message}"),
        }
    }

    #[tokio::test]
    async fn each_sides_longest_event_is_kept_and_told_without_the_core() {
        let door = unanswered().await;
        door.front.took("agent", "Hook", Duration::from_millis(40));
        door.front.took("agent", "Tick", Duration::from_millis(12));
        door.front.took("files", "Changed (3 paths)", Duration::from_millis(250));
        let longest = asked(&door.front, Request::LongestEvents { reset: true }).await;
        assert_eq!(
            longest,
            serde_json::json!([
                {"side": "agent", "event": "Hook", "ms": 40},
                {"side": "files", "event": "Changed (3 paths)", "ms": 250},
            ])
        );
        door.front.took("agent", "Tick", Duration::from_millis(3));
        let since = asked(&door.front, Request::LongestEvents { reset: false }).await;
        assert_eq!(since, serde_json::json!([{"side": "agent", "event": "Tick", "ms": 3}]), "it starts over when asked to");
    }

    #[tokio::test]
    async fn what_a_command_asks_first_is_answered_without_the_core() {
        let Unanswered { front, .. } = &unanswered().await;
        let homes = asked(front, Request::AgentHomes).await;
        assert_eq!(homes.as_array().map(Vec::len), Some(silt_agents::HOME_VARIABLES.len()));

        front.told(2, std::iter::empty());
        let build: DaemonBuild = serde_json::from_value(asked(front, Request::DaemonBuild).await).expect("a build");
        assert_eq!((build.working, build.replaced), (2, false));
        assert_eq!(build.exe, std::env::current_exe().ok());

        assert!(!front.restart_wanted());
        asked(front, Request::RestartWhenIdle { exe: PathBuf::from("/new/silt") }).await;
        assert_eq!(front.take_restart(), Some(PathBuf::from("/new/silt")));
        assert!(!front.restart_wanted(), "asked for once");
    }

    #[tokio::test]
    async fn a_pages_theme_is_read_without_the_core() {
        let Unanswered { front, data, .. } = &unanswered().await;
        let theme = asked(front, Request::ThemeCss { light: None, dark: None, text: None }).await;
        assert!(theme["css"].as_str().is_some_and(|css| !css.is_empty()), "{theme}");
        assert!(crate::theme::themes_dir(data.path()).is_dir(), "the themes are watched from the first page on");
    }

    #[tokio::test]
    async fn the_web_ui_opens_without_the_core_and_only_once() {
        let Unanswered { front, .. } = &unanswered().await;
        let url = asked(front, Request::OpenWeb { cwd: None, once: false }).await;
        let url = url.as_str().expect("a URL");
        assert!(url.starts_with("http://127.0.0.1:") && url.contains("#token="), "{url}");
        let again = asked(front, Request::OpenWeb { cwd: None, once: false }).await;
        assert_eq!(again.as_str(), Some(url), "the same server");
        let once = asked(front, Request::OpenWeb { cwd: None, once: true }).await;
        assert!(once.as_str().is_some_and(|once| once.contains("#code=") && !once.contains("token=")), "{once}");
    }

    #[tokio::test]
    async fn opening_from_a_clone_opens_on_it_and_has_the_core_remember_it() {
        let Unanswered { front, _inbox: inbox, .. } = &mut unanswered().await;
        let clone = tempfile::tempdir().expect("temp dir");
        Repo::init(clone.path()).expect("a repository");
        let root = silt_os::canonicalize(clone.path()).expect("resolves");
        let nested = root.join("src");
        std::fs::create_dir_all(&nested).expect("a folder");

        let url = asked(front, Request::OpenWeb { cwd: Some(nested.clone()), once: false }).await;
        let url = url.as_str().expect("a URL").to_owned();
        assert!(url.contains("?project="), "a clone not known yet is about to be: {url}");
        assert!(matches!(inbox.try_recv(), Ok(Event::RememberClone { cwd }) if cwd == nested));

        let elsewhere = tempfile::tempdir().expect("temp dir");
        let url = asked(front, Request::OpenWeb { cwd: Some(elsewhere.path().to_owned()), once: false }).await;
        assert!(!url.as_str().expect("a URL").contains("?project="), "no clone, no project: {url}");
        assert!(inbox.try_recv().is_err(), "and nothing to remember");
    }

    #[test]
    fn anything_else_is_the_cores() {
        assert!(!FrontDoor::answers(&Request::Threads));
        // Wrapped, they carry a server or a run's token to check first.
        let wrapped = Request::OnServer { server: "https://silt.example".into(), asking: Box::new(Request::AgentHomes) };
        assert!(!FrontDoor::answers(&wrapped));
    }
}
