//! Watches the daemon's checkouts and reports paths that may have changed.
//! Event kinds are not trusted: every reported path is re-read and compared.
//!
//! Watches are registered on a thread of their own, never the core's: a
//! big checkout takes thousands of them. Where a backend watches a directory
//! at a time (inotify, kqueue, polling), each directory is watched on its
//! own, leaving out `.git` and what git ignores, and directories are watched
//! as they appear. Where one watch takes in a whole checkout (FSEvents,
//! ReadDirectoryChangesW), what it hears of the directories the others
//! leave out is dropped before it reaches capture.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak, mpsc};
use std::time::{Duration, Instant};

use notify::event::{AccessKind, AccessMode, ModifyKind};
use notify::{EventKind, PathOp, PollWatcher, RecommendedWatcher, UpdatePathsError, Watcher, WatcherKind};
use notify_debouncer_full::{DebounceEventResult, DebouncedEvent, Debouncer, NoCache, new_debouncer_opt};

const DEBOUNCE: Duration = Duration::from_millis(100);
/// How often the debouncer looks for events that have settled; notify's
/// default is a quarter of `DEBOUNCE`.
const TICK: Duration = DEBOUNCE;
const POLL_INTERVAL: Duration = Duration::from_millis(500);
/// How soon a checkout that couldn't be watched is first rescanned, and how
/// rarely at most: a rescan of one big enough to run out of watches is
/// itself costly, and an agent's hooks capture its edits meanwhile.
const RESCAN_FIRST: Duration = Duration::from_secs(1);
const RESCAN_MOST: Duration = Duration::from_secs(30);

type OnChange = Box<dyn Fn(Vec<PathBuf>) + Send>;

/// The checkouts watched, each by its root, for the handler to route the
/// paths it hears about, and what's watched for each root. Checkouts of
/// several threads may share a root (ADR 0089), so each route has its own
/// number.
#[derive(Default)]
struct Shared {
    routes: Vec<Route>,
    roots: HashMap<PathBuf, Root>,
}

struct Route {
    id: u64,
    root: PathBuf,
    on_change: OnChange,
}

struct Root {
    mode: WatchMode,
    /// Whether one watch on the root takes in everything below it.
    recursive: bool,
    /// What's watched: the root alone when `recursive`, else each directory.
    dirs: BTreeSet<PathBuf>,
    /// When `recursive`, the directories a watch a directory at a time
    /// would leave out, whose events are dropped instead, and when the
    /// rules that found them last changed.
    skipped: BTreeSet<PathBuf>,
    rules: Option<silt_git::WatchRulesStamp>,
    /// When the root ran out of watches, to try watching it again later.
    out_of_watches: Option<Instant>,
}

impl Root {
    fn new() -> Self {
        Self {
            mode: WatchMode::Starting,
            recursive: false,
            dirs: BTreeSet::new(),
            skipped: BTreeSet::new(),
            rules: None,
            out_of_watches: None,
        }
    }

    /// Whether `path`, under this root, is in a directory left out.
    fn skips(&self, root: &Path, path: &Path) -> bool {
        !self.skipped.is_empty()
            && path.ancestors().take_while(|at| at.starts_with(root) && *at != root).any(|at| self.skipped.contains(at))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum WatchMode {
    Starting,
    Native,
    Polled,
    Rescan,
}

/// Walks a directory takes at most while directories keep appearing in it.
const REWALKS: usize = 4;

enum Job {
    Register(PathBuf),
    /// Paths under a root that were created, removed or renamed, or whose
    /// `.gitignore` changed, which may change the directories to watch.
    Touched(PathBuf, Vec<PathBuf>),
    /// Events were lost, so directories may have appeared unseen.
    Lost(PathBuf),
    /// Paths under a root watched as a whole that were created, removed or
    /// renamed, which may be directories to leave out.
    Appeared(PathBuf, Vec<PathBuf>),
    /// A root watched as a whole whose ignore rules changed, or whose events
    /// were lost.
    Relearn(PathBuf),
    Release(PathBuf),
    #[cfg(test)]
    FallBack(PathBuf),
    #[cfg(test)]
    Settled(mpsc::Sender<()>),
}

/// One watch for all of the daemon's checkouts. A debouncer each kept a
/// thread waking ten times a second for every checkout, which was most of
/// what an idle daemon spent.
pub struct Watchers {
    shared: Arc<Mutex<Shared>>,
    next: AtomicU64,
    jobs: mpsc::Sender<Job>,
    native: Mutex<Option<Debouncer<RecommendedWatcher, NoCache>>>,
    polled: Mutex<Option<Debouncer<PollWatcher, NoCache>>>,
    /// Whether running out of watches was logged yet.
    warned: AtomicBool,
    poll_everything: bool,
    /// How long a checkout that ran out of watches is rescanned before
    /// watching it is tried again, and how often a root watched as a whole
    /// looks whether its exclude file or index changed.
    every: Duration,
    /// Watches each root as a whole whatever the backend, so the path taken
    /// on macOS and Windows is tested everywhere.
    #[cfg(test)]
    recursive_everything: bool,
    /// Runs after each walk, before its watches are added, so a test can
    /// make a directory in between.
    #[cfg(test)]
    walked: Mutex<Option<Box<dyn FnMut() + Send>>>,
}

/// One checkout being watched, until this is dropped.
pub struct Watched {
    watchers: Arc<Watchers>,
    id: u64,
    root: PathBuf,
    /// When the next rescan is due, while the checkout can't be watched, and
    /// how long the one after waits.
    next_rescan: Option<(Instant, Duration)>,
}

impl Watched {
    /// Whether the checkout should be rescanned now, as it can't be watched.
    /// Each rescan waits twice as long as the one before, up to
    /// [`RESCAN_MOST`].
    pub(crate) fn rescan_due(&mut self, now: Instant) -> bool {
        match self.mode() {
            Some(WatchMode::Rescan) => {}
            // Trying to watch it again, which keeps the back-off if it fails.
            Some(WatchMode::Starting) => return false,
            _ => {
                self.next_rescan = None;
                return false;
            }
        }
        match self.next_rescan {
            Some((due, _)) if now < due => false,
            Some((_, wait)) => {
                self.next_rescan = Some((now + wait, (wait * 2).min(RESCAN_MOST)));
                true
            }
            None => {
                self.next_rescan = Some((now + RESCAN_FIRST, (RESCAN_FIRST * 2).min(RESCAN_MOST)));
                true
            }
        }
    }

    fn mode(&self) -> Option<WatchMode> {
        lock(&self.watchers.shared).roots.get(&self.root).map(|root| root.mode)
    }

    #[cfg(test)]
    fn needs_rescan(&self) -> bool {
        self.mode() == Some(WatchMode::Rescan)
    }
}

impl Watchers {
    pub fn new() -> Arc<Self> {
        Self::starting(false)
    }

    fn starting(poll_everything: bool) -> Arc<Self> {
        Self::with(poll_everything, false, RESCAN_MOST)
    }

    fn with(
        poll_everything: bool,
        #[cfg_attr(not(test), expect(unused_variables))] recursive_everything: bool,
        every: Duration,
    ) -> Arc<Self> {
        let (jobs, receiver) = mpsc::channel();
        let watchers = Arc::new(Self {
            shared: Arc::default(),
            next: AtomicU64::default(),
            jobs,
            native: Mutex::default(),
            polled: Mutex::default(),
            warned: AtomicBool::default(),
            poll_everything,
            every,
            #[cfg(test)]
            recursive_everything,
            #[cfg(test)]
            walked: Mutex::default(),
        });
        let weak = Arc::downgrade(&watchers);
        std::thread::Builder::new()
            .name("silt-watch".into())
            .spawn(move || register(&weak, &receiver, every))
            .expect("a thread for registering watches");
        watchers
    }

    /// Starts watching `root`; `on_change` gets batches of absolute paths,
    /// or the root itself when events were lost and everything must be
    /// rescanned. Watches are registered later, on the watchers' own thread.
    pub fn watch(self: &Arc<Self>, root: &Path, on_change: impl Fn(Vec<PathBuf>) + Send + 'static) -> Watched {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let new = {
            let mut shared = lock(&self.shared);
            shared.routes.push(Route { id, root: root.to_owned(), on_change: Box::new(on_change) });
            let new = !shared.roots.contains_key(root);
            if new {
                shared.roots.insert(root.to_owned(), Root::new());
            }
            new
        };
        if new {
            let _ = self.jobs.send(Job::Register(root.to_owned()));
        }
        Watched { watchers: Arc::clone(self), id, root: root.to_owned(), next_rescan: None }
    }

    /// Waits for the watches asked for so far to be registered.
    #[cfg(test)]
    fn settled(&self) {
        let (done, wait) = mpsc::channel();
        let _ = self.jobs.send(Job::Settled(done));
        let _ = wait.recv();
    }

    #[cfg(test)]
    fn rescan_instead(&self, watched: &Watched) {
        let _ = self.jobs.send(Job::FallBack(watched.root.clone()));
        self.settled();
    }

    fn register_root(&self, root: &Path, repos: &mut Repos) {
        let polled = self.poll_everything || needs_polling(root);
        let recursive = !polled && self.watches_as_a_whole();
        {
            let mut shared = lock(&self.shared);
            let Some(state) = shared.roots.get_mut(root).filter(|state| state.mode == WatchMode::Starting) else {
                return;
            };
            state.mode = if polled { WatchMode::Polled } else { WatchMode::Native };
            state.recursive = recursive;
        }
        if recursive {
            // Learnt before the watch is added, so nothing it hears from
            // what's left out gets through.
            self.relearn(root, repos);
            let (added, failed) = self.add(false, true, &[root.to_owned()]);
            self.keep(root, false, added);
            if let Some(error) = failed {
                self.fall_back(root, &error);
            }
        } else {
            self.rewalk(root, root, repos, false);
        }
        // The core didn't wait for these watches, so what changed meanwhile
        // went unheard.
        let shared = lock(&self.shared);
        if shared.roots.get(root).is_some_and(|state| state.mode != WatchMode::Rescan) {
            for route in shared.routes.iter().filter(|route| route.root == root) {
                (route.on_change)(vec![root.to_owned()]);
            }
        }
    }

    /// Watches what should be watched in `dir` now, and stops watching what
    /// shouldn't, telling the root's checkouts about the directories newly
    /// watched when `report`, as what's in them was never heard about.
    fn rewalk(&self, root: &Path, dir: &Path, repos: &mut Repos, report: bool) {
        let mut reported = Vec::new();
        // A directory made between a walk and the watch on its parent sends
        // no event, so the walk is taken again until it finds nothing new.
        for _ in 0..REWALKS {
            let found: BTreeSet<PathBuf> = dirs_to_watch(repos, root, dir).into_iter().collect();
            #[cfg(test)]
            if let Some(walked) = lock(&self.walked).as_mut() {
                walked();
            }
            let (polled, stale, wanted) = {
                let mut shared = lock(&self.shared);
                let Some(state) = shared.roots.get_mut(root).filter(|state| !state.recursive) else {
                    return;
                };
                let polled = match state.mode {
                    WatchMode::Native => false,
                    WatchMode::Polled => true,
                    WatchMode::Starting | WatchMode::Rescan => return,
                };
                let under: Vec<PathBuf> =
                    state.dirs.range(dir.to_owned()..).take_while(|path| path.starts_with(dir)).cloned().collect();
                let stale: Vec<PathBuf> = under.iter().filter(|path| !found.contains(*path)).cloned().collect();
                for path in &stale {
                    state.dirs.remove(path);
                }
                let wanted: Vec<PathBuf> = found.into_iter().filter(|path| !under.contains(path)).collect();
                let stale = stale.into_iter().filter(|path| !watched_elsewhere(&shared.roots, root, path)).collect::<Vec<_>>();
                (polled, stale, wanted)
            };
            self.remove(polled, stale);
            if wanted.is_empty() {
                break;
            }
            let (added, failed) = self.add(polled, false, &wanted);
            reported.extend(self.keep(root, polled, added));
            if let Some(error) = failed {
                self.fall_back(root, &error);
                return;
            }
        }
        if report && !reported.is_empty() {
            let shared = lock(&self.shared);
            for route in shared.routes.iter().filter(|route| route.root == root) {
                (route.on_change)(reported.clone());
            }
        }
    }

    /// Whether the backend's one watch on a root takes in all below it.
    fn watches_as_a_whole(&self) -> bool {
        #[cfg(test)]
        if self.recursive_everything {
            return true;
        }
        !one_dir_at_a_time(RecommendedWatcher::kind())
    }

    /// Finds again what's left out of a root watched as a whole.
    fn relearn(&self, root: &Path, repos: &mut Repos) {
        let (skipped, rules) = match repo_of(repos, root) {
            Some(repo) => {
                let rules = repo.watch_rules_stamp();
                let skipped = repo.dirs_to_skip(root, root).unwrap_or_else(|error| {
                    tracing::debug!(%error, "hearing all of {} as its ignore rules can't be read", root.display());
                    Vec::new()
                });
                (skipped, Some(rules))
            }
            None => (Vec::new(), None),
        };
        let mut shared = lock(&self.shared);
        if let Some(state) = shared.roots.get_mut(root).filter(|state| state.recursive) {
            state.skipped = skipped.into_iter().collect();
            state.rules = rules;
        }
    }

    /// Leaves out what of `paths`, under a root watched as a whole, is a
    /// directory to leave out.
    fn learn(&self, root: &Path, paths: &[PathBuf], repos: &mut Repos) {
        let Some(repo) = repo_of(repos, root) else {
            return;
        };
        let skipped = match repo.skipped_among(root, paths) {
            Ok(skipped) => skipped,
            Err(error) => {
                tracing::debug!(%error, "could not tell what's ignored in {}", root.display());
                return;
            }
        };
        if skipped.is_empty() {
            return;
        }
        let mut shared = lock(&self.shared);
        if let Some(state) = shared.roots.get_mut(root).filter(|state| state.recursive) {
            state.skipped.extend(skipped);
        }
    }

    /// Done every so often: tries watching again what ran out of watches,
    /// and finds again what's left out of a root watched as a whole whose
    /// exclude file or index changed, which no event under it tells.
    fn look_again(&self, repos: &mut Repos) {
        let now = Instant::now();
        let (retry, recursive): (Vec<PathBuf>, Vec<(PathBuf, Option<silt_git::WatchRulesStamp>)>) = {
            let mut shared = lock(&self.shared);
            let mut retry = Vec::new();
            for (root, state) in &mut shared.roots {
                if state.mode == WatchMode::Rescan
                    && state.out_of_watches.is_some_and(|since| now.duration_since(since) >= self.every)
                {
                    state.mode = WatchMode::Starting;
                    state.out_of_watches = None;
                    retry.push(root.clone());
                }
            }
            let recursive = shared
                .roots
                .iter()
                .filter(|(_, state)| state.recursive && state.mode == WatchMode::Native)
                .map(|(root, state)| (root.clone(), state.rules.clone()))
                .collect();
            (retry, recursive)
        };
        for root in retry {
            tracing::debug!("trying to watch {} again", root.display());
            self.register_root(&root, repos);
        }
        for (root, rules) in recursive {
            if repo_of(repos, &root).map(silt_git::Repo::watch_rules_stamp) != rules {
                self.relearn(&root, repos);
            }
        }
    }

    /// Records `added` as watched for `root`, or stops watching it when the
    /// root was released meanwhile.
    fn keep(&self, root: &Path, polled: bool, added: Vec<PathBuf>) -> Vec<PathBuf> {
        let mut shared = lock(&self.shared);
        if let Some(state) = shared.roots.get_mut(root) {
            state.dirs.extend(added.iter().cloned());
            return added;
        }
        let orphans = added.into_iter().filter(|path| !watched_elsewhere(&shared.roots, root, path)).collect();
        drop(shared);
        self.remove(polled, orphans);
        Vec::new()
    }

    /// Stops watching `root`, to rescan its checkouts every so often instead.
    fn fall_back(&self, root: &Path, error: &notify::Error) {
        let (polled, dirs) = {
            let mut shared = lock(&self.shared);
            let Some(state) = shared.roots.get_mut(root) else {
                return;
            };
            let polled = state.mode == WatchMode::Polled;
            state.mode = WatchMode::Rescan;
            state.skipped.clear();
            state.rules = None;
            if matches!(error.kind, notify::ErrorKind::MaxFilesWatch) {
                state.out_of_watches = Some(Instant::now());
            }
            let dirs = std::mem::take(&mut state.dirs);
            let dirs = dirs.into_iter().filter(|path| !watched_elsewhere(&shared.roots, root, path)).collect();
            (polled, dirs)
        };
        // What was watched before failing is released for the next checkout.
        self.remove(polled, dirs);
        if !matches!(error.kind, notify::ErrorKind::MaxFilesWatch) {
            tracing::warn!(%error, "could not watch {}; rescanning it every so often instead", root.display());
        } else if !self.warned.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                "file watch limit reached for {}; rescanning it, and any other checkout past the limit, every {}s at most \
                 instead (raising fs.inotify.max_user_watches lets them be watched)",
                root.display(),
                RESCAN_MOST.as_secs()
            );
        } else {
            tracing::debug!("file watch limit reached for {}; rescanning it instead", root.display());
        }
    }

    fn release(&self, root: &Path) {
        let (polled, dirs) = {
            let mut shared = lock(&self.shared);
            if shared.routes.iter().any(|route| route.root == root) {
                return;
            }
            let Some(state) = shared.roots.remove(root) else {
                return;
            };
            let dirs = state.dirs.into_iter().filter(|path| !watched_elsewhere(&shared.roots, root, path)).collect();
            (state.mode == WatchMode::Polled, dirs)
        };
        self.remove(polled, dirs);
    }

    /// Watches each of `paths`, skipping those gone already. Returns those
    /// watched, and the error that stopped the rest.
    fn add(&self, polled: bool, recursive: bool, paths: &[PathBuf]) -> (Vec<PathBuf>, Option<notify::Error>) {
        let mut added = Vec::new();
        let mut pending = paths;
        while !pending.is_empty() {
            let ops: Vec<PathOp> = pending
                .iter()
                .map(|path| if recursive { PathOp::watch_recursive(path) } else { PathOp::watch_non_recursive(path) })
                .collect();
            let Err(error) = self.update(polled, ops) else {
                added.extend_from_slice(pending);
                break;
            };
            let Some(_) = error.origin else {
                // Which were applied isn't known, so all may be watched.
                added.extend_from_slice(pending);
                return (added, Some(error.source));
            };
            let applied = pending.len() - error.remaining.len() - 1;
            added.extend_from_slice(&pending[..applied]);
            if !is_gone(&error.source) {
                return (added, Some(error.source));
            }
            pending = &pending[applied + 1..];
        }
        (added, None)
    }

    fn remove(&self, polled: bool, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let ops: Vec<PathOp> = paths.iter().map(PathOp::unwatch).collect();
        if let Err(error) = self.update(polled, ops) {
            // One not watched stops the batch; the rest are still wanted gone.
            for op in error.remaining {
                let _ = self.update(polled, vec![op]);
            }
        }
    }

    #[expect(clippy::result_large_err, reason = "notify's own batch error, kept whole for the operations it didn't apply")]
    fn update(&self, polled: bool, ops: Vec<PathOp>) -> Result<(), UpdatePathsError> {
        let config = notify::Config::default().with_follow_symlinks(false);
        let debouncing = |config| {
            notify_debouncer_full::Config::default().with_timeout(DEBOUNCE).with_tick_rate(TICK).with_notify_config(config)
        };
        let handler = || handler(&self.shared, self.jobs.clone());
        if polled {
            // Capture hashes what changed; comparing contents read every file
            // twice a second.
            let config = config.with_poll_interval(POLL_INTERVAL).with_compare_contents(false);
            updated(&self.polled, || new_debouncer_opt(debouncing(config), handler(), NoCache), ops)
        } else {
            // inotify pairs renames itself; a file-id cache would walk the
            // linked trees anyway.
            updated(&self.native, || new_debouncer_opt(debouncing(config), handler(), NoCache), ops)
        }
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        lock(&self.watchers.shared).routes.retain(|route| route.id != self.id);
        let _ = self.watchers.jobs.send(Job::Release(self.root.clone()));
    }
}

/// The repository of each root, if it's in one, for its ignore rules.
type Repos = HashMap<PathBuf, Option<silt_git::Repo>>;

/// The watchers' own thread: registers and releases watches as asked, and
/// looks again at them `every` so often, until the watchers are dropped.
fn register(watchers: &Weak<Watchers>, jobs: &mpsc::Receiver<Job>, every: Duration) {
    let mut repos = Repos::new();
    let mut next_look = Instant::now() + every;
    loop {
        let job = match jobs.recv_timeout(next_look.saturating_duration_since(Instant::now())) {
            Ok(job) => Some(job),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        let Some(watchers) = watchers.upgrade() else {
            return;
        };
        if Instant::now() >= next_look {
            watchers.look_again(&mut repos);
            next_look = Instant::now() + every;
        }
        let Some(job) = job else {
            continue;
        };
        match job {
            Job::Register(root) => watchers.register_root(&root, &mut repos),
            Job::Touched(root, paths) => {
                for dir in to_rewalk(&watchers.shared, &root, paths) {
                    watchers.rewalk(&root, &dir, &mut repos, true);
                }
            }
            Job::Lost(root) => watchers.rewalk(&root, &root, &mut repos, true),
            Job::Appeared(root, paths) => watchers.learn(&root, &paths, &mut repos),
            Job::Relearn(root) => watchers.relearn(&root, &mut repos),
            Job::Release(root) => {
                watchers.release(&root);
                if !lock(&watchers.shared).roots.contains_key(&root) {
                    repos.remove(&root);
                }
            }
            #[cfg(test)]
            Job::FallBack(root) => watchers.fall_back(&root, &notify::Error::new(notify::ErrorKind::MaxFilesWatch)),
            #[cfg(test)]
            Job::Settled(done) => {
                let _ = done.send(());
            }
        }
    }
}

/// The directories to look at again after `paths` changed under `root`: a
/// directory that appeared or one watched that's gone, and the directory of
/// a changed `.gitignore`. Ones inside another are left to it.
fn to_rewalk(shared: &Mutex<Shared>, root: &Path, paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let known: Vec<(PathBuf, bool)> = {
        let shared = lock(shared);
        let Some(state) = shared.roots.get(root) else {
            return Vec::new();
        };
        paths
            .into_iter()
            .map(|path| {
                let known = state.dirs.contains(&path);
                (path, known)
            })
            .collect()
    };
    let mut dirs: Vec<PathBuf> = known
        .into_iter()
        .filter_map(|(path, known)| {
            if path.file_name().is_some_and(|name| name == ".gitignore") {
                return path.parent().map(Path::to_path_buf);
            }
            let is_dir = std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_dir());
            (is_dir != known).then_some(path)
        })
        .collect();
    dirs.sort();
    dirs.dedup();
    let mut outermost: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        if !outermost.last().is_some_and(|outer| dir.starts_with(outer)) {
            outermost.push(dir);
        }
    }
    outermost
}

/// What to watch of `dir` under `root`: all but `.git`, other repositories
/// and what git ignores.
fn dirs_to_watch(repos: &mut Repos, root: &Path, dir: &Path) -> Vec<PathBuf> {
    match repo_of(repos, root) {
        Some(repo) if dir.starts_with(repo.root()) => repo.dirs_to_watch(root, dir).unwrap_or_else(|error| {
            tracing::debug!(%error, "watching all of {} as its ignore rules can't be read", dir.display());
            dirs_but_git(root, dir)
        }),
        _ => dirs_but_git(root, dir),
    }
}

/// The repository `root` is in, or the folder without git it is, found once.
fn repo_of<'r>(repos: &'r mut Repos, root: &Path) -> Option<&'r silt_git::Repo> {
    repos.entry(root.to_owned()).or_insert_with(|| silt_git::Repo::discover(root).ok()).as_ref()
}

/// `dir` and the directories below it but `.git`, outside a repository.
fn dirs_but_git(root: &Path, dir: &Path) -> Vec<PathBuf> {
    if (dir != root && dir.file_name().is_some_and(|name| name == ".git"))
        || !std::fs::symlink_metadata(dir).is_ok_and(|metadata| metadata.is_dir())
    {
        return Vec::new();
    }
    let mut dirs = Vec::new();
    let mut pending = vec![dir.to_owned()];
    while let Some(at) = pending.pop() {
        for entry in std::fs::read_dir(&at).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) && entry.file_name() != ".git" {
                pending.push(entry.path());
            }
        }
        dirs.push(at);
    }
    dirs
}

/// Whether another root watches `path` too, so it must stay watched.
fn watched_elsewhere(roots: &HashMap<PathBuf, Root>, root: &Path, path: &Path) -> bool {
    roots.iter().any(|(other, state)| other != root && state.dirs.contains(path))
}

/// Whether the backend watches only the directory it's given, so a
/// recursive watch would be one for every directory below it as well.
fn one_dir_at_a_time(kind: WatcherKind) -> bool {
    matches!(kind, WatcherKind::Inotify | WatcherKind::Kqueue | WatcherKind::PollWatcher)
}

fn is_gone(error: &notify::Error) -> bool {
    match &error.kind {
        notify::ErrorKind::PathNotFound => true,
        notify::ErrorKind::Io(error) => error.kind() == std::io::ErrorKind::NotFound,
        _ => false,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Applies `ops` to the debouncer in `slot`, started with `start` the
/// first time.
#[expect(clippy::result_large_err, reason = "notify's own batch error, kept whole for the operations it didn't apply")]
fn updated<W: Watcher>(
    slot: &Mutex<Option<Debouncer<W, NoCache>>>,
    start: impl FnOnce() -> notify::Result<Debouncer<W, NoCache>>,
    ops: Vec<PathOp>,
) -> Result<(), UpdatePathsError> {
    let mut slot = lock(slot);
    if slot.is_none() {
        *slot = Some(start().map_err(|error| UpdatePathsError::new(error, None, Vec::new()))?);
    }
    slot.as_mut().expect("started above").update_paths(ops)
}

fn handler(shared: &Arc<Mutex<Shared>>, jobs: mpsc::Sender<Job>) -> impl FnMut(DebounceEventResult) + Send + 'static {
    let shared = Arc::clone(shared);
    move |result| {
        let events = result.as_deref().ok();
        let shared = lock(&shared);
        let roots: Vec<&Path> = shared.routes.iter().map(|route| route.root.as_path()).collect();
        for (index, paths) in route(&roots, &shared.roots, events) {
            (shared.routes[index].on_change)(paths);
        }
        for job in structural(&shared.roots, events) {
            let _ = jobs.send(job);
        }
    }
}

/// The paths that may have changed, by the index of the root they're under,
/// the deepest when roots nest, and to every root of that path. Lost
/// events, or none at all (`None`), rescan every root. Nothing in `.git`,
/// or in a directory left out of a root watched as a whole, is a change to
/// a checkout's files. Only paths are looked at, never the disk.
fn route(roots: &[&Path], states: &HashMap<PathBuf, Root>, events: Option<&[DebouncedEvent]>) -> Vec<(usize, Vec<PathBuf>)> {
    let everything = || roots.iter().enumerate().map(|(index, root)| (index, vec![root.to_path_buf()])).collect();
    let Some(events) = events else {
        return everything();
    };
    if events.iter().any(|event| event.need_rescan()) {
        return everything();
    }
    let mut routed: Vec<Vec<PathBuf>> = vec![Vec::new(); roots.len()];
    for path in events.iter().filter(|event| may_change(&event.kind)).flat_map(|event| &event.paths) {
        let Some(deepest) = roots.iter().filter(|root| path.starts_with(root)).max_by_key(|root| root.as_os_str().len()) else {
            continue;
        };
        let inside = path.strip_prefix(deepest).expect("under its root");
        if inside.components().any(|component| component.as_os_str() == ".git")
            || states.get(*deepest).is_some_and(|state| state.skips(deepest, path))
        {
            continue;
        }
        for (index, _) in roots.iter().enumerate().filter(|(_, root)| *root == deepest) {
            routed[index].push(path.clone());
        }
    }
    routed
        .into_iter()
        .enumerate()
        .filter(|(_, paths)| !paths.is_empty())
        .map(|(index, mut paths)| {
            paths.sort();
            paths.dedup();
            (index, paths)
        })
        .collect()
}

/// The jobs for the roots that the events may change what's watched of, or
/// what's left out of.
fn structural(roots: &HashMap<PathBuf, Root>, events: Option<&[DebouncedEvent]>) -> Vec<Job> {
    let lost = events.is_none_or(|events| events.iter().any(|event| event.need_rescan()));
    let mut jobs = as_a_whole(roots, events, lost);
    let one_at_a_time = roots
        .iter()
        .filter(|(_, state)| !state.recursive && matches!(state.mode, WatchMode::Native | WatchMode::Polled))
        .map(|(root, _)| root);
    for root in one_at_a_time {
        if lost {
            jobs.push(Job::Lost(root.clone()));
            continue;
        }
        let paths: Vec<PathBuf> = events
            .into_iter()
            .flatten()
            .filter(|event| may_change(&event.kind))
            .flat_map(|event| {
                let moved = is_structural(&event.kind);
                event.paths.iter().filter(move |path| moved || path.file_name().is_some_and(|name| name == ".gitignore"))
            })
            .filter(|path| path.starts_with(root))
            .cloned()
            .collect();
        if !paths.is_empty() {
            jobs.push(Job::Touched(root.clone(), paths));
        }
    }
    jobs
}

/// The jobs for the roots watched as a whole: to find again what's left out
/// when a `.gitignore` or the exclude file in the root's `.git` changed or
/// events were lost, else to look at what appeared outside what's left out
/// already. A root watched as a whole is never among those another nests
/// in, as its own events go to it alone.
fn as_a_whole(roots: &HashMap<PathBuf, Root>, events: Option<&[DebouncedEvent]>, lost: bool) -> Vec<Job> {
    let mut jobs = Vec::new();
    for (root, state) in roots.iter().filter(|(_, state)| state.recursive && state.mode == WatchMode::Native) {
        if lost {
            jobs.push(Job::Relearn(root.clone()));
            continue;
        }
        let mut appeared = Vec::new();
        let mut relearn = false;
        for event in events.into_iter().flatten().filter(|event| may_change(&event.kind)) {
            for path in event.paths.iter().filter(|path| path.starts_with(root)) {
                let inside = path.strip_prefix(root).expect("under its root");
                if path.file_name().is_some_and(|name| name == ".gitignore") && !state.skips(root, path)
                    || inside.starts_with(Path::new(".git").join("info"))
                {
                    relearn = true;
                } else if is_structural(&event.kind) && !inside.starts_with(".git") && !state.skips(root, path) {
                    appeared.push(path.clone());
                }
            }
        }
        if relearn {
            jobs.push(Job::Relearn(root.clone()));
        } else if !appeared.is_empty() {
            appeared.sort();
            appeared.dedup();
            jobs.push(Job::Appeared(root.clone(), appeared));
        }
    }
    jobs
}

/// Whether an event can mean a directory appeared or went.
fn is_structural(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::Create(_)
            | EventKind::Remove(_)
            | EventKind::Modify(ModifyKind::Name(_) | ModifyKind::Any)
            | EventKind::Any
            | EventKind::Other
    )
}

/// Filesystems where events can't be relied on (docs/research/probes.md).
fn needs_polling(root: &Path) -> bool {
    silt_os::needs_polling(root)
}

/// Whether an event can mean the path changed. Opening and reading don't,
/// and must be skipped: rescanning reads every file, which would otherwise
/// report every file again, forever.
fn may_change(kind: &EventKind) -> bool {
    match kind {
        EventKind::Access(AccessKind::Close(AccessMode::Write)) => true,
        EventKind::Access(_) => false,
        _ => true,
    }
}
#[cfg(test)]
mod tests {
    use std::time::Instant;

    use notify::Event;
    use notify::event::{CreateKind, ModifyKind};

    use super::*;

    #[test]
    fn reading_is_not_changing() {
        assert!(!may_change(&EventKind::Access(AccessKind::Open(AccessMode::Any))));
        assert!(!may_change(&EventKind::Access(AccessKind::Close(AccessMode::Read))));
        assert!(may_change(&EventKind::Access(AccessKind::Close(AccessMode::Write))));
        assert!(may_change(&EventKind::Create(CreateKind::File)));
        assert!(may_change(&EventKind::Modify(ModifyKind::Any)));
    }

    fn event(kind: EventKind, path: &str) -> DebouncedEvent {
        DebouncedEvent::new(Event::new(kind).add_path(PathBuf::from(path)), Instant::now())
    }

    fn watched_paths(watchers: &Watchers) -> Vec<PathBuf> {
        let native = lock(&watchers.native);
        let polled = lock(&watchers.polled);
        let mut paths: Vec<PathBuf> = native
            .as_ref()
            .map(|debouncer| debouncer.watched_paths().expect("paths"))
            .into_iter()
            .chain(polled.as_ref().map(|debouncer| debouncer.watched_paths().expect("paths")))
            .flatten()
            .map(|watched| watched.path)
            .collect();
        paths.sort();
        paths
    }

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting until {what}");
            std::thread::sleep(DEBOUNCE);
        }
    }

    fn git_repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = silt_os::canonicalize(dir.path()).expect("canonical");
        assert!(std::process::Command::new("git").args(["init", "-q"]).current_dir(&root).status().expect("git").success());
        (dir, root)
    }

    #[test]
    fn rescanning_releases_partial_watches_and_shared_checkouts_keep_the_fallback() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join("src")).expect("mkdir");
        let watchers = Watchers::new();
        let watched = watchers.watch(dir.path(), |_| {});
        watchers.settled();
        assert!(!watched.needs_rescan());
        assert!(!watched_paths(&watchers).is_empty());
        watchers.rescan_instead(&watched);
        assert!(watched.needs_rescan());
        assert!(watched_paths(&watchers).is_empty());

        let beside = watchers.watch(dir.path(), |_| {});
        assert!(beside.needs_rescan(), "shares the fallback");
        drop(watched);
        watchers.settled();
        assert!(beside.needs_rescan());
        drop(beside);
        watchers.settled();
        let native = watchers.watch(dir.path(), |_| {});
        watchers.settled();
        assert!(!native.needs_rescan(), "watches again after all routes leave");
    }

    #[test]
    fn what_changes_while_watches_are_registered_is_heard() {
        let (_dir, root) = git_repo();
        std::fs::create_dir(root.join("src")).expect("mkdir");
        let watchers = Watchers::new();
        let (sender, receiver) = std::sync::mpsc::channel();
        let _watched = watchers.watch(&root, move |paths| {
            let _ = sender.send(paths);
        });
        std::fs::write(root.join("src/early.rs"), "written before any watch").expect("write");
        watchers.settled();
        let heard: Vec<PathBuf> = receiver.try_iter().flatten().collect();
        assert!(heard.iter().any(|path| root.join("src/early.rs").starts_with(path)), "{heard:?}");
    }

    #[test]
    fn rescans_back_off() {
        let dir = tempfile::tempdir().expect("tempdir");
        let watchers = Watchers::new();
        let mut watched = watchers.watch(dir.path(), |_| {});
        watchers.settled();
        let start = Instant::now();
        assert!(!watched.rescan_due(start), "a watched checkout isn't rescanned");
        watchers.rescan_instead(&watched);
        let mut at = start;
        let mut waits = Vec::new();
        let mut last = start;
        while waits.len() < 7 {
            if watched.rescan_due(at) {
                if at != start {
                    waits.push((at - last).as_secs());
                }
                last = at;
            }
            at += Duration::from_millis(250);
        }
        assert_eq!(waits, [1, 2, 4, 8, 16, 30, 30]);
    }

    #[test]
    fn a_directory_made_between_a_walk_and_its_watches_is_watched() {
        if !one_dir_at_a_time(RecommendedWatcher::kind()) {
            return;
        }
        let (_dir, root) = git_repo();
        std::fs::create_dir(root.join("src")).expect("mkdir");
        let watchers = Watchers::new();
        let late = root.join("src/late");
        let made = late.clone();
        *lock(&watchers.walked) = Some(Box::new(move || {
            let _ = std::fs::create_dir(&made);
        }));
        let (sender, receiver) = std::sync::mpsc::channel();
        let _watched = watchers.watch(&root, move |paths| {
            let _ = sender.send(paths);
        });
        watchers.settled();
        *lock(&watchers.walked) = None;
        assert!(watched_paths(&watchers).contains(&late), "{:?}", watched_paths(&watchers));
        receiver.try_iter().for_each(drop);
        std::fs::write(late.join("file.rs"), "written in it").expect("write");
        until("the file written there is heard", || {
            receiver.try_iter().flatten().any(|path| late.join("file.rs").starts_with(&path))
        });
    }

    #[test]
    fn ignored_directories_and_git_get_no_watches_and_new_directories_do() {
        let (_dir, root) = git_repo();
        std::fs::write(root.join(".gitignore"), "/target/\n").expect("ignore");
        std::fs::create_dir(root.join("src")).expect("mkdir");
        for index in 0..300 {
            std::fs::create_dir_all(root.join(format!("target/debug/{index}"))).expect("mkdir");
        }
        let watchers = Watchers::new();
        let (sender, receiver) = std::sync::mpsc::channel();
        let _watched = watchers.watch(&root, move |paths| {
            let _ = sender.send(paths);
        });
        watchers.settled();
        let watched = watched_paths(&watchers);
        assert!(watched.contains(&root));
        assert!(!watched.iter().any(|path| path.starts_with(root.join("target"))), "{watched:?}");
        assert!(!watched.iter().any(|path| path.starts_with(root.join(".git"))), "{watched:?}");
        if !one_dir_at_a_time(RecommendedWatcher::kind()) {
            return;
        }
        assert_eq!(watched, [root.clone(), root.join("src")]);

        std::fs::create_dir_all(root.join("src/new/deeper")).expect("mkdir");
        std::fs::write(root.join("src/new/deeper/file.rs"), "new").expect("write");
        std::fs::create_dir(root.join("target/more")).expect("mkdir");
        let heard = Arc::new(Mutex::new(Vec::new()));
        until("the new directories are watched", || {
            heard.lock().expect("heard").extend(receiver.try_iter().flatten());
            watched_paths(&watchers).contains(&root.join("src/new/deeper"))
        });
        watchers.settled();
        heard.lock().expect("heard").extend(receiver.try_iter().flatten());
        let heard = heard.lock().expect("heard").clone();
        assert!(heard.iter().any(|path| root.join("src/new/deeper/file.rs").starts_with(path)), "{heard:?}");
        assert!(!heard.iter().any(|path| path.starts_with(root.join(".git"))), "{heard:?}");
        assert!(!watched_paths(&watchers).iter().any(|path| path.starts_with(root.join("target"))));

        std::fs::write(root.join(".gitignore"), "").expect("ignore nothing");
        until("what's no longer ignored is watched", || watched_paths(&watchers).contains(&root.join("target/more")));
        std::fs::write(root.join(".gitignore"), "/target/\n").expect("ignore again");
        until("what's ignored again isn't", || !watched_paths(&watchers).contains(&root.join("target/more")));
        std::fs::remove_dir_all(root.join("src/new")).expect("remove");
        until("what's gone isn't watched", || {
            !watched_paths(&watchers).iter().any(|path| path.starts_with(root.join("src/new")))
        });
    }

    fn skipped(watchers: &Watchers, root: &Path) -> BTreeSet<PathBuf> {
        lock(&watchers.shared).roots.get(root).map(|state| state.skipped.clone()).unwrap_or_default()
    }

    /// What's heard until `marker` is, and a little after.
    fn heard_until(receiver: &mpsc::Receiver<Vec<PathBuf>>, marker: &Path) -> Vec<PathBuf> {
        let mut heard = Vec::new();
        until("the marker is heard", || {
            heard.extend(receiver.try_iter().flatten());
            heard.iter().any(|path| marker.starts_with(path))
        });
        std::thread::sleep(DEBOUNCE * 5);
        heard.extend(receiver.try_iter().flatten());
        heard
    }

    #[test]
    fn what_a_checkout_watched_as_a_whole_ignores_is_not_heard() {
        let (_dir, root) = git_repo();
        std::fs::write(root.join(".gitignore"), "/target/\nnode_modules/\n").expect("ignore");
        std::fs::create_dir_all(root.join("target/debug")).expect("mkdir");
        std::fs::create_dir(root.join("src")).expect("mkdir");
        let watchers = Watchers::with(false, true, RESCAN_MOST);
        let (sender, receiver) = mpsc::channel();
        let _watched = watchers.watch(&root, move |paths| {
            let _ = sender.send(paths);
        });
        watchers.settled();
        assert!(lock(&watchers.shared).roots[&root].recursive);
        assert_eq!(skipped(&watchers, &root), BTreeSet::from([root.join(".git"), root.join("target")]));
        // FSEvents can still report what happened before the watch began.
        while receiver.recv_timeout(DEBOUNCE * 5).is_ok() {}

        for index in 0..200 {
            std::fs::write(root.join(format!("target/debug/{index}.o")), "build output").expect("write");
        }
        std::fs::write(root.join("src/main.rs"), "fn main() {}").expect("write");
        let heard = heard_until(&receiver, &root.join("src/main.rs"));
        assert!(!heard.iter().any(|path| path.starts_with(root.join("target"))), "{heard:?}");

        // A directory that appears ignored is left out once it's seen.
        std::fs::create_dir_all(root.join("node_modules/left-pad")).expect("mkdir");
        until("what appeared ignored is left out", || skipped(&watchers, &root).contains(&root.join("node_modules")));
        receiver.try_iter().for_each(drop);
        for index in 0..200 {
            std::fs::write(root.join(format!("node_modules/left-pad/{index}.js")), "installed").expect("write");
        }
        std::fs::write(root.join("src/lib.rs"), "").expect("write");
        let heard = heard_until(&receiver, &root.join("src/lib.rs"));
        assert!(!heard.iter().any(|path| path.starts_with(root.join("node_modules"))), "{heard:?}");

        // What's no longer ignored is heard again.
        std::fs::write(root.join(".gitignore"), "node_modules/\n").expect("ignore less");
        until("the new rules are learnt", || !skipped(&watchers, &root).contains(&root.join("target")));
        receiver.try_iter().for_each(drop);
        std::fs::write(root.join("target/debug/kept.rs"), "now recorded").expect("write");
        heard_until(&receiver, &root.join("target/debug/kept.rs"));
    }

    #[test]
    fn a_checkout_out_of_watches_tries_watching_again() {
        let (_dir, root) = git_repo();
        std::fs::create_dir(root.join("src")).expect("mkdir");
        let every = Duration::from_millis(300);
        let watchers = Watchers::with(false, false, every);
        let (sender, receiver) = mpsc::channel();
        let mut watched = watchers.watch(&root, move |paths| {
            let _ = sender.send(paths);
        });
        watchers.settled();
        watchers.rescan_instead(&watched);
        assert!(watched.needs_rescan());
        assert!(watched.rescan_due(Instant::now()));
        receiver.try_iter().for_each(drop);
        until("it's watched again", || !watched.needs_rescan());
        watchers.settled();
        assert!(watched_paths(&watchers).contains(&root));
        assert!(!watched.rescan_due(Instant::now()));
        let heard: Vec<PathBuf> = receiver.try_iter().flatten().collect();
        assert!(heard.contains(&root), "what changed meanwhile is rescanned: {heard:?}");
        std::fs::write(root.join("src/main.rs"), "heard").expect("write");
        heard_until(&receiver, &root.join("src/main.rs"));
    }

    #[test]
    fn a_polled_checkout_reads_no_unchanged_file_and_skips_ignored_directories() {
        use std::io::Write as _;

        let (_dir, root) = git_repo();
        std::fs::write(root.join(".gitignore"), "/target/\n").expect("ignore");
        std::fs::create_dir_all(root.join("target/debug")).expect("mkdir");
        let file = root.join("a.txt");
        std::fs::write(&file, "before").expect("write");
        let watchers = Watchers::starting(true);
        let (sender, receiver) = std::sync::mpsc::channel();
        let _watched = watchers.watch(&root, move |paths| {
            let _ = sender.send(paths);
        });
        watchers.settled();
        assert!(lock(&watchers.native).is_none());
        assert_eq!(watched_paths(&watchers), std::slice::from_ref(&root));
        while receiver.recv_timeout(POLL_INTERVAL * 3).is_ok() {}

        // The same size and modification time: only reading would tell.
        let modified = std::fs::metadata(&file).expect("stat").modified().expect("mtime");
        let mut writing = std::fs::OpenOptions::new().write(true).open(&file).expect("open");
        writing.write_all(b"after!").expect("write");
        writing.set_modified(modified).expect("keep the mtime");
        drop(writing);
        assert_eq!(std::fs::read(&file).expect("read"), b"after!");
        assert!(receiver.recv_timeout(POLL_INTERVAL * 4).is_err(), "contents aren't compared");

        std::fs::write(&file, "after a real edit").expect("write");
        assert!(receiver.recv_timeout(Duration::from_secs(5)).is_ok(), "a changed size is a change");
    }

    #[tokio::test]
    async fn periodic_capture_records_edits_and_skips_ignored_output_and_inactive_clones() {
        use crate::core::{Core, Event};
        use silt_store::{BlobStore, Store};
        use silt_types::ActorId;

        let home = tempfile::tempdir().expect("home");
        let dir = tempfile::tempdir().expect("checkout");
        assert!(std::process::Command::new("git").args(["init", "-q"]).current_dir(dir.path()).status().expect("git").success());
        let root = silt_os::canonicalize(dir.path()).expect("canonical");
        std::fs::write(root.join(".gitignore"), "/out/\n").expect("ignore output");
        std::fs::write(root.join("edited.txt"), "before").expect("write");
        std::fs::write(root.join("removed.txt"), "before").expect("write");
        let store = Store::open(home.path()).await.expect("store");
        let mut core = Core::visiting(store, ActorId(1), home.path()).await.expect("core");
        core.start_session(&root, "claude", None, false, false).await.expect("session");
        core.pending.clear();
        let id = *core.checkouts.keys().next().expect("checkout");
        let watchers = Watchers::new();
        let watched = watchers.watch(&root, |_| {});
        watchers.settled();
        watchers.rescan_instead(&watched);
        core.checkouts.get_mut(&id).expect("checkout")._watched = Some(watched);
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        core.events = sender;

        core.tick().await;
        assert!(receiver.try_recv().is_err(), "an inactive personal clone stays left alone");
        core.checkouts.get_mut(&id).expect("checkout").record.managed = true;
        std::fs::write(root.join("edited.txt"), "after editing").expect("edit");
        std::fs::write(root.join("added.txt"), "added").expect("add");
        std::fs::remove_file(root.join("removed.txt")).expect("remove");
        std::fs::create_dir(root.join("out")).expect("output");
        std::fs::write(root.join("out/ignored.txt"), "build output").expect("ignored output");

        core.tick().await;
        let Event::Changed { checkout, paths, noticed, settled } = receiver.try_recv().expect("periodic change") else {
            panic!("expected a checkout rescan");
        };
        core.changed(checkout, paths, noticed, settled).await;
        let entries = core.checkouts[&id].bridge.entries();
        assert_eq!(entries["edited.txt"].hash, Some(BlobStore::hash(b"after editing")));
        assert_eq!(entries["added.txt"].hash, Some(BlobStore::hash(b"added")));
        assert!(!entries.contains_key("removed.txt"));
        assert!(!entries.contains_key("out/ignored.txt"));
    }

    #[test]
    fn a_path_goes_to_the_deepest_checkout_it_is_in() {
        let roots = [Path::new("/repo"), Path::new("/repo/.silt/checkouts/a"), Path::new("/other")];
        let changed = EventKind::Modify(ModifyKind::Any);
        let events = [
            event(changed, "/repo/src/main.rs"),
            event(changed, "/repo/.silt/checkouts/a/lib.rs"),
            event(changed, "/repo/src/main.rs"),
            event(EventKind::Access(AccessKind::Open(AccessMode::Any)), "/other/read.rs"),
            event(changed, "/elsewhere/x"),
        ];
        assert_eq!(
            route(&roots, &HashMap::new(), Some(&events)),
            [(0, vec![PathBuf::from("/repo/src/main.rs")]), (1, vec![PathBuf::from("/repo/.silt/checkouts/a/lib.rs")])]
        );
    }

    #[test]
    fn a_path_goes_to_every_checkout_sharing_its_root() {
        let roots = [Path::new("/repo"), Path::new("/repo"), Path::new("/repo/.silt/checkouts/a")];
        let events = [event(EventKind::Modify(ModifyKind::Any), "/repo/src/main.rs")];
        let main = vec![PathBuf::from("/repo/src/main.rs")];
        assert_eq!(route(&roots, &HashMap::new(), Some(&events)), [(0, main.clone()), (1, main)]);
    }

    #[test]
    fn lost_events_rescan_every_checkout() {
        let roots = [Path::new("/repo"), Path::new("/other")];
        let everything = [(0, vec![PathBuf::from("/repo")]), (1, vec![PathBuf::from("/other")])];
        assert_eq!(route(&roots, &HashMap::new(), None), everything);
        let mut lost = event(EventKind::Other, "/repo");
        lost.event = lost.event.clone().set_flag(notify::event::Flag::Rescan);
        assert_eq!(route(&roots, &HashMap::new(), Some(&[lost])), everything);
    }

    #[test]
    fn rescanning_a_checkout_reports_nothing() {
        let (dir, other) = (tempfile::tempdir().expect("tempdir"), tempfile::tempdir().expect("tempdir"));
        std::fs::write(dir.path().join("a.txt"), "a").expect("write");
        // The first read after a write moves its access time, which macOS
        // reports as a change; a rescan's reads, like these after, don't.
        std::fs::read(dir.path().join("a.txt")).expect("reads");
        let watchers = Watchers::new();
        let (sender, receiver) = std::sync::mpsc::channel();
        let _watched = watchers.watch(dir.path(), move |paths| {
            let _ = sender.send(paths);
        });
        let (other_sender, other_receiver) = std::sync::mpsc::channel();
        let watched_other = watchers.watch(other.path(), move |paths| {
            let _ = other_sender.send(paths);
        });
        watchers.settled();
        // FSEvents can still report what happened before the watch began.
        while receiver.recv_timeout(DEBOUNCE * 5).is_ok() {}
        while other_receiver.try_recv().is_ok() {}
        for entry in std::fs::read_dir(dir.path()).expect("lists") {
            std::fs::read(entry.expect("entry").path()).expect("reads");
        }
        assert!(receiver.recv_timeout(DEBOUNCE * 5).is_err(), "reading files is not a change");
        std::fs::write(dir.path().join("a.txt"), "b").expect("write");
        assert!(receiver.recv_timeout(Duration::from_secs(5)).is_ok(), "writing is");
        // FSEvents may still ask every watch to rescan its own root.
        let heard: Vec<PathBuf> = other_receiver.try_iter().flatten().collect();
        assert!(!heard.iter().any(|path| path.starts_with(dir.path())), "the other checkout heard nothing: {heard:?}");
        drop(watched_other);
        std::fs::write(other.path().join("b.txt"), "b").expect("write");
        assert!(other_receiver.recv_timeout(DEBOUNCE * 5).is_err(), "a checkout no longer watched hears nothing");

        let (beside, beside_receiver) = std::sync::mpsc::channel();
        let watched_beside = watchers.watch(dir.path(), move |paths| {
            let _ = beside.send(paths);
        });
        std::fs::write(dir.path().join("a.txt"), "c").expect("write");
        assert!(receiver.recv_timeout(Duration::from_secs(5)).is_ok(), "the first checkout hears it");
        assert!(beside_receiver.recv_timeout(Duration::from_secs(5)).is_ok(), "and so does the one beside it");
        drop(watched_beside);
        while receiver.try_recv().is_ok() {}
        std::fs::write(dir.path().join("a.txt"), "d").expect("write");
        assert!(receiver.recv_timeout(Duration::from_secs(5)).is_ok(), "the root stays watched for the first");
    }
}
