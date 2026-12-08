use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use silt_store::Store;
use silt_types::ActorId;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tracing::warn;

use crate::capture_lock::CaptureLock;
use crate::core::{Core, CoreError, Event};
use crate::front::FrontDoor;
use crate::log_hub::{LogHub, Side};
use crate::protocol::{Request, Response};
use crate::route::{Door, Doors};
use crate::sides::Role;

const TAIL_INTERVAL: Duration = Duration::from_millis(300);
/// How often a daemon with nothing going on looks for new commits and for
/// what was recorded without it: often enough to be soon, rare enough to
/// cost nothing.
const IDLE_TICK: Duration = Duration::from_secs(2);
const SHUTDOWN_REPLY_WAIT: Duration = Duration::from_secs(2);
/// The stack of the files' side's thread: a request's handling nests deep.
const FILES_STACK: usize = 32 << 20;
/// How long one event may hold the core before it's logged: every other
/// event waits behind it, a thread being opened in the web UI too.
const SLOW_EVENT: Duration = Duration::from_millis(250);

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error(transparent)]
    Store(#[from] silt_store::StoreError),
    #[error("could not listen on {path}")]
    Listen { path: String, source: io::Error },
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("another Silt daemon already runs for {0}")]
    AlreadyRunning(String),
}

const LOCK_ATTEMPTS: u32 = 10;
const LOCK_RETRY: Duration = Duration::from_millis(100);

fn lock_path(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join("daemon.lock")
}

/// Whether a daemon runs for `data_dir`, answering or not.
pub fn holds_lock(data_dir: &Path) -> bool {
    fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path(data_dir))
        .is_ok_and(|file| matches!(file.try_lock(), Err(fs::TryLockError::WouldBlock)))
}

/// Runs the daemon for the data in `data_dir` until asked to shut down.
pub async fn run(data_dir: &Path, socket: &Path) -> Result<(), RunError> {
    // The data dir holds the device's token and everyone's work. Closing it
    // to other users covers every file in it, whatever its own mode; a
    // process-wide umask would also reach files written into checkouts.
    crate::paths::make_private(data_dir)?;
    #[cfg(unix)]
    if let Some(dir) = socket.parent() {
        crate::paths::make_private(dir)?;
    }
    // One daemon per data directory: a second would take over the socket
    // and fight the first over the store.
    let lock = fs::OpenOptions::new().create(true).truncate(false).write(true).open(lock_path(data_dir))?;
    // `holds_lock` takes the lock for a moment to look, and a daemon that is
    // stopping lets go shortly: only a lock held for a while means another
    // daemon runs.
    let mut attempts = 0;
    while let Err(error) = lock.try_lock() {
        match error {
            fs::TryLockError::WouldBlock if attempts < LOCK_ATTEMPTS => {
                attempts += 1;
                tokio::time::sleep(LOCK_RETRY).await;
            }
            fs::TryLockError::WouldBlock => return Err(RunError::AlreadyRunning(data_dir.display().to_string())),
            fs::TryLockError::Error(error) => return Err(error.into()),
        }
    }
    let store = Store::open_long_lived(data_dir).await?;
    let actor = load_actor(data_dir)?;
    let (events, inbox) = mpsc::unbounded_channel();
    let capture_lock = CaptureLock::open(data_dir)?;

    // Taking requests before everything is loaded: they wait in the queue
    // for the load, and come before the rescans it queues (ADR 0034).
    let views = crate::core::Views::default();
    // With two sides, the files' side has a queue, a loop and a thread of
    // its own, and the two share the log.
    let files = two_sides().then(|| (mpsc::unbounded_channel(), crate::core::Views::default()));
    let doors = |ahead: bool| {
        let door = |events: &mpsc::UnboundedSender<Event>, views: &mpsc::UnboundedSender<Event>| {
            Door::new(events.clone(), if ahead { views.clone() } else { events.clone() })
        };
        match &files {
            Some(((files_events, _), files_views)) => {
                Doors::two(door(&events, &views.sender), door(files_events, &files_views.sender))
            }
            None => Doors::one(door(&events, &views.sender)),
        }
    };
    // What a command or the app asks first is answered from here on,
    // whatever the core is doing (ADR 0169).
    let front = FrontDoor::new(data_dir, store.clone(), doors(true), true);
    let log = LogHub::new(store.clone());
    if files.is_some() {
        log.start().await?;
        log.join(Side::Agent).await;
        log.join(Side::Files).await;
        log.wakes(Side::Agent, events.clone()).await;
        if let Some(((files_events, _), _)) = &files {
            log.wakes(Side::Files, files_events.clone()).await;
        }
    }
    let queues = Queues { doors: doors(true), front: Some(front.clone()) };
    let (answered, mut answered_rx) = mpsc::unbounded_channel();
    listen(socket, queues, answered)?;
    // A sandboxed run's requests get no place ahead of the rest.
    #[cfg(unix)]
    listen_for_agents(&crate::paths::agents_socket_in(data_dir), doors(false))?;
    // Without a turn, so hooks capturing meanwhile don't wait on a long
    // load; what they store is taken in at the first turn.
    let (role, files_role) = match &files {
        Some(((files_events, _), _)) => {
            let (agents, files) = Role::pair(&log, &events, files_events);
            (Some(agents), Some(files))
        }
        None => (None, None),
    };
    let mut core = match Core::load_behind(front.clone(), store.clone(), actor, data_dir, events.clone(), role).await {
        Ok(core) => core,
        Err(error) => {
            remove_sockets(socket, data_dir);
            return Err(error.into());
        }
    };
    // After the requests that came during the load: rows a crash left
    // unwritten, then a store from an older Silt compacted.
    core.views = views;
    // What's asked of a checkout is done after the event that asked.
    core.defers_files = true;
    core.tell_front();
    core.queue_index_pending();
    core.start_lan_if_wanted().await;
    let _ = events.send(Event::Compact);
    let stopping = Arc::new(AtomicBool::new(false));
    // The files' side loads once the agent's has, which does what's done
    // once for the daemon.
    let files_side = files.map(|((files_events, files_inbox), files_views)| {
        let role = files_role.expect("made with the agent's side's");
        let ticked = files_events.clone();
        let (store, data_dir) = (store.clone(), data_dir.to_owned());
        let runtime = tokio::runtime::Handle::current();
        let ending = EndsWithItsSide(Arc::clone(&stopping));
        // As deep as the main thread's, which the one core ran on.
        let thread = std::thread::Builder::new().name("silt-files".to_owned()).stack_size(FILES_STACK).spawn(move || {
            let _ending = ending;
            runtime.block_on(files_side(front, store, actor, data_dir, files_events, files_inbox, files_views, role))
        });
        (ticked, thread)
    });
    let tick_events = events.clone();
    let files_ticks = files_side.as_ref().map(|(events, _)| events.clone());
    let idle = Arc::new(AtomicBool::new(false));
    let ticking_idle = Arc::clone(&idle);
    tokio::spawn(async move {
        loop {
            let wait = if ticking_idle.load(Ordering::Relaxed) { IDLE_TICK } else { TAIL_INTERVAL };
            tokio::time::sleep(wait).await;
            if let Some(files) = &files_ticks {
                let _ = files.send(Event::Tick);
            }
            if tick_events.send(Event::Tick).is_err() {
                break;
            }
        }
    });

    let shutdown = turns(&mut core, inbox, &capture_lock, Some(&idle)).await?;
    if let Some(reply) = shutdown {
        let _turn = capture_lock.turn_of(core.side).await?;
        // The files' side stops what it's writing first.
        stopping.store(true, Ordering::Relaxed);
        if let Some((files_events, thread)) = files_side {
            let (stopped, done) = oneshot::channel();
            if files_events.send(Event::Request(Request::Shutdown, stopped)).is_ok() {
                let _ = done.await;
            }
            if let Ok(thread) = thread {
                let _ = tokio::task::spawn_blocking(move || thread.join()).await;
            }
        }
        core.writing.stop_all();
        core.stop_recordings();
        core.end_agents().await;
        core.tick().await;
        core.keep_digests().await;
        if let Err(error) = core.store.checkpoint().await {
            warn!(%error, "could not copy the WAL into the database");
        }
        remove_sockets(socket, data_dir);
        let _ = reply.send(Response::ok("shutting down"));
        let _ = tokio::time::timeout(SHUTDOWN_REPLY_WAIT, answered_rx.recv()).await;
        hold_until_exit(lock);
        return Ok(());
    }
    remove_sockets(socket, data_dir);
    hold_until_exit(lock);
    Ok(())
}

/// Ends the daemon when its files' side ends without being told to, as a
/// panic there or an error its loop can't go on from: half a daemon would
/// answer for the conversation and refuse everything about files. The next
/// `silt` command starts a whole one, as after a panic on one loop.
struct EndsWithItsSide(Arc<AtomicBool>);

impl Drop for EndsWithItsSide {
    fn drop(&mut self) {
        if !self.0.load(Ordering::Relaxed) {
            tracing::error!("the files' side ended by itself; the daemon stops with it");
            std::process::exit(101);
        }
    }
}

/// Whether the daemon runs the files' side on a loop of its own (ADR 0169).
fn two_sides() -> bool {
    std::env::var_os("SILT_TWO_SIDES").is_none_or(|value| value != "0")
}

/// The files' side of a daemon with two: its own core, on its own thread,
/// until it's told to stop.
#[expect(clippy::too_many_arguments, reason = "all that the daemon's start hands its other side")]
async fn files_side(
    front: FrontDoor,
    store: Store,
    actor: ActorId,
    data_dir: std::path::PathBuf,
    events: mpsc::UnboundedSender<Event>,
    inbox: mpsc::UnboundedReceiver<Event>,
    views: crate::core::Views,
    role: Role,
) {
    let lock = match CaptureLock::open(&data_dir) {
        Ok(lock) => lock,
        Err(error) => return warn!(%error, "the files' side could not take its turns"),
    };
    let mut core = match Core::load_behind(front, store, actor, &data_dir, events, Some(role)).await {
        Ok(core) => core,
        Err(error) => return warn!(%error, "the files' side could not load"),
    };
    core.views = views;
    core.defers_files = true;
    match turns(&mut core, inbox, &lock, None).await {
        Ok(Some(reply)) => {
            core.writing.stop_all();
            core.stop_recordings();
            core.tick().await;
            let _ = reply.send(Response::ok("stopped"));
        }
        Ok(None) => {}
        Err(error) => warn!(%error, "the files' side stopped"),
    }
}

/// Takes a core's events one at a time until its queue closes or it's told
/// to shut down, which the caller then does with the answer to give.
async fn turns(
    core: &mut Core,
    mut inbox: mpsc::UnboundedReceiver<Event>,
    lock: &CaptureLock,
    idle: Option<&AtomicBool>,
) -> Result<Option<oneshot::Sender<Response>>, RunError> {
    loop {
        // What a page shows comes first: a thread switched to waits for no
        // capture queued before it.
        let event = tokio::select! {
            biased;
            Some(event) = core.views.receiver.recv() => event,
            event = inbox.recv() => match event {
                Some(event) => event,
                None => return Ok(None),
            },
        };
        let began = Instant::now();
        let what = label(&event);
        if let Some(idle) = idle {
            idle.store(core.idle(), Ordering::Relaxed);
        }
        if let Some(reply) = turn(core, event, lock).await? {
            return Ok(Some(reply));
        }
        let took = began.elapsed();
        let (side, named) = match core.side {
            Some(Side::Agent) => ("agent", "the agent's side"),
            Some(Side::Files) => ("files", "the files' side"),
            None => ("daemon", "the daemon"),
        };
        core.front.took(side, &what, took);
        if took >= SLOW_EVENT {
            warn!(event = %what, ms = took.as_millis(), side = named, "an event held its side; what else it had to do waited");
        }
    }
}

/// One event of a core, as a turn of its side: with its lock held, from
/// what the store holds now, and with what it asked of checkouts done
/// after it where this core does that. The reply to give once the caller
/// has shut down, if the event asks for that.
pub(crate) async fn turn(
    core: &mut Core,
    event: Event,
    lock: &CaptureLock,
) -> Result<Option<oneshot::Sender<Response>>, RunError> {
    let _turn = lock.turn_of(core.side).await?;
    // The agent's side's copy of a log is in the store's order: nothing
    // else is committed during its turn.
    let _order = match core.side {
        Some(Side::Agent) => Some(core.log.order().await),
        _ => None,
    };
    if let Err(error) = core.catch_up_with_store().await {
        warn!(%error, "could not take in what was recorded elsewhere");
    }
    if core.is_agents()
        && let Err(error) = core.capture_spooled().await
    {
        warn!(%error, "could not record a hook left for later");
    }
    let Some(event) = core.unless_loading(event) else {
        return Ok(None);
    };
    match event {
        Event::Request(Request::Shutdown, reply) => return Ok(Some(reply)),
        Event::Request(request, reply) => core.request(request, reply).await,
        Event::Changed { checkout, paths, noticed, settled } => core.changed(checkout, paths, noticed, settled).await,
        Event::Loaded { family, result, size, histories } => {
            core.loaded(family, *result, size, histories);
            core.take_in_unapplied(family).await;
        }
        Event::HistoryRead { thread, whole, copy } => core.history_read(thread, whole.map(|whole| *whole), copy),
        Event::Digests => core.take_stale_digest().await,
        Event::FirstCapture { checkout } => core.capture_first(checkout).await,
        Event::LargeChange { checkout } => core.record_large_change(checkout).await,
        Event::Tick => {
            core.tick().await;
            if core.is_agents() {
                core.restart_if_idle();
            }
        }
        Event::Discovered { token, found } => core.discovered(token, found).await,
        Event::Importing { run, reply } => core.import_next(run, reply).await,
        Event::Snapshotted { session_id, result } => core.snapshotted(&session_id, result).await,
        Event::Drain { session_id } => core.drain(&session_id).await,
        Event::Compact => {
            core.finish_erasures().await;
            core.compact_if_worth_it().await;
        }
        Event::IndexPending => {
            if let Err(error) = core.index_pending().await {
                warn!(%error, "could not write the search rows of pulled deltas; they're written at the next start");
            }
        }
        Event::Acp { thread, run, event } => core.acp_event(thread, run, event).await,
        Event::AgentProbed { agent, offered } => core.agent_probed(agent, offered),
        Event::Judged(judged) => core.judged(*judged).await,
        Event::EscalationWaited { thread, id } => core.escalation_waited(thread, id),
        Event::Pushed { family, epoch, generation, outcome, error } => {
            core.pushed(family, epoch, generation, outcome, error).await
        }
        Event::Pulled { family, epoch, generation, outcome, error } => {
            core.pulled(family, epoch, generation, outcome, error).await
        }
        Event::BlobFetched { hash, result } => core.blob_fetched(hash, result).await,
        Event::Done(done) => core.done(*done).await,
        Event::Listed { server, listing, requested } => core.listed(&server, listing, requested).await,
        Event::OrgPolicies { server, policies } => core.org_policies_fetched(&server, policies).await,
        Event::Personal(synced) => core.personal_synced(*synced).await,
        Event::NotesSettings { server, projects } => core.notes_settings_read(&server, projects),
        Event::Control(event) => core.control_event(event).await,
        Event::RememberClone { cwd } => core.remember_clone(&cwd).await,
        Event::Job(job) | Event::JobFor { job, .. } => job(core).await,
    }
    // What the event asked of checkouts: its own deltas are recorded
    // and told already.
    if core.is_files() {
        let _ = core.work_through_files().await;
    }
    if core.is_agents() {
        core.tell_front();
    }
    match core.side {
        Some(Side::Agent) => core.tell_files(),
        Some(Side::Files) | None => core.tell_agents(),
    }
    if let Err(error) = core.end_turn().await {
        warn!(%error, "could not note what the store holds");
    }
    Ok(None)
}

/// What kind of event it is, to log. Only a request's name: its fields
/// may hold a secret, or a hook's whole payload.
fn label(event: &Event) -> String {
    let name = match event {
        Event::Request(request, _) => {
            let mut name = Name(String::new());
            let _ = write!(name, "{request:?}");
            return name.0;
        }
        Event::Digests => "Digests",
        Event::Loaded { .. } => "Loaded",
        Event::HistoryRead { .. } => "HistoryRead (whole)",
        Event::Changed { paths, .. } => return format!("Changed ({} paths)", paths.len()),
        Event::Tick => "Tick",
        Event::FirstCapture { .. } => "FirstCapture",
        Event::LargeChange { .. } => "LargeChange",
        Event::Pushed { .. } => "Pushed",
        Event::Pulled { .. } => "Pulled",
        Event::BlobFetched { .. } => "BlobFetched",
        Event::Done(_) => "Done",
        Event::Listed { .. } => "Listed",
        Event::OrgPolicies { .. } => "OrgPolicies",
        Event::Personal(_) => "Personal",
        Event::Discovered { .. } => "Discovered",
        Event::Importing { .. } => "Importing",
        Event::Snapshotted { .. } => "Snapshotted",
        Event::Drain { .. } => "Drain",
        Event::Compact => "Compact",
        Event::IndexPending => "IndexPending",
        Event::Acp { .. } => "Acp",
        Event::AgentProbed { .. } => "AgentProbed",
        Event::Judged(_) => "Judged",
        Event::EscalationWaited { .. } => "EscalationWaited",
        Event::Control(_) => "Control",
        Event::RememberClone { .. } => "RememberClone",
        Event::Job(_) | Event::JobFor { .. } => "Job",
        Event::NotesSettings { .. } => "NotesSettings",
    };
    name.to_owned()
}

/// A value's `Debug` up to its variant's name, and no further: formatting
/// stops there, so a large request costs nothing to name.
struct Name(String);

impl std::fmt::Write for Name {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        let end = text.find(|char: char| !char.is_alphanumeric() && char != '_').unwrap_or(text.len());
        self.0.push_str(&text[..end]);
        if end < text.len() { Err(std::fmt::Error) } else { Ok(()) }
    }
}

/// Keeps the daemon's lock until the process exits. A free lock tells
/// `silt daemon stop` the store is left alone, and the store's connections
/// close on their own threads after `run` returns.
/// Removes the daemon's sockets, so nothing finds one no daemon answers,
/// and a copy of the data dir copies none.
fn remove_sockets(socket: &Path, data_dir: &Path) {
    let _ = fs::remove_file(socket);
    #[cfg(unix)]
    let _ = fs::remove_file(crate::paths::agents_socket_in(data_dir));
    #[cfg(not(unix))]
    let _ = data_dir;
}

fn hold_until_exit(lock: fs::File) {
    std::mem::forget(lock);
}

/// Takes connections on the socket, from this user's own processes only:
/// whoever reaches it controls the daemon.
#[cfg(unix)]
fn listen(socket: &Path, queues: Queues, answered: mpsc::UnboundedSender<()>) -> Result<(), RunError> {
    use std::os::unix::fs::PermissionsExt as _;
    if socket.exists() {
        fs::remove_file(socket)?;
    }
    let listener = tokio::net::UnixListener::bind(socket)
        .map_err(|source| RunError::Listen { path: socket.display().to_string(), source })?;
    fs::set_permissions(socket, fs::Permissions::from_mode(0o600))?;
    let me = silt_os::uid();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            if stream.peer_cred().is_ok_and(|peer| peer.uid() == me) {
                tokio::spawn(serve(stream, queues.clone(), answered.clone()));
            }
        }
    });
    Ok(())
}

/// Takes connections from sandboxed agents' runs (ADR 0093). Whatever
/// reaches it may ask only what a run's token allows, so the person's
/// authority never enters a sandbox.
#[cfg(unix)]
fn listen_for_agents(socket: &Path, doors: Doors) -> Result<(), RunError> {
    use std::os::unix::fs::PermissionsExt as _;
    if socket.exists() {
        fs::remove_file(socket)?;
    }
    let listener = tokio::net::UnixListener::bind(socket)
        .map_err(|source| RunError::Listen { path: socket.display().to_string(), source })?;
    fs::set_permissions(socket, fs::Permissions::from_mode(0o600))?;
    let me = silt_os::uid();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            if stream.peer_cred().is_ok_and(|peer| peer.uid() == me) {
                let (answered, _) = mpsc::unbounded_channel();
                // A sandboxed run's requests get no place ahead of the rest.
                let queues = Queues { doors: doors.clone(), front: None };
                tokio::spawn(serve_as(stream, queues, answered, Authority::Run));
            }
        }
    });
    Ok(())
}

/// Takes connections on the pipe, which only this user can open. Each
/// client gets the waiting instance, and a new one waits for the next.
#[cfg(windows)]
fn listen(socket: &Path, queues: Queues, answered: mpsc::UnboundedSender<()>) -> Result<(), RunError> {
    let listen_error = |source| RunError::Listen { path: socket.display().to_string(), source };
    let name = socket.as_os_str().to_owned();
    let mut waiting = silt_os::pipe::serve(&name, true).map_err(listen_error)?;
    tokio::spawn(async move {
        while waiting.connect().await.is_ok() {
            let next = match silt_os::pipe::serve(&name, false) {
                Ok(next) => next,
                Err(error) => {
                    warn!(%error, "could not wait for the next client");
                    break;
                }
            };
            tokio::spawn(serve(std::mem::replace(&mut waiting, next), queues.clone(), answered.clone()));
        }
    });
    Ok(())
}

/// Whose requests a connection carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Authority {
    /// The person's: anything.
    Person,
    /// A sandboxed run's: only requests that carry its token.
    Run,
}

/// Serves one connection. `answered` hears when a shutdown request has been
/// answered, since the daemon exits, and drops this task, right after.
async fn serve(stream: impl AsyncRead + AsyncWrite + Send + 'static, queues: Queues, answered: mpsc::UnboundedSender<()>) {
    serve_as(stream, queues, answered, Authority::Person).await;
}

/// Where a connection's requests go: those that only read what a page shows
/// ahead of the rest (ADR 0127), and what a command asks first to no queue
/// at all (ADR 0169).
#[derive(Clone)]
struct Queues {
    doors: Doors,
    /// None for a sandboxed run's connections, which may ask none of it.
    front: Option<FrontDoor>,
}

async fn serve_as(
    stream: impl AsyncRead + AsyncWrite + Send + 'static,
    queues: Queues,
    answered: mpsc::UnboundedSender<()>,
    authority: Authority,
) {
    let (read, mut write) = tokio::io::split(stream);
    let mut lines = BufReader::new(read).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let request = serde_json::from_str::<Request>(&line);
        let shutdown = matches!(request, Ok(Request::Shutdown));
        let response = match request {
            // Asks only whether the daemon is there, so it is answered even
            // while the daemon loads or works through a long event.
            Ok(Request::Ping) => Response::ok("pong"),
            Ok(request) if authority == Authority::Run && !matches!(request, Request::Scoped { .. }) => {
                Response::error("a sandboxed agent's run may only ask with its run's token")
            }
            Ok(request) => {
                // What a command and the app ask before anything shows waits
                // for no turn of the core, as a ping doesn't.
                if let Some(front) = queues.front.as_ref().filter(|_| FrontDoor::answers(&request)) {
                    let response = front.answer(request).await;
                    if write_response(&mut write, &response).await.is_err() {
                        break;
                    }
                    continue;
                }
                let hook = matches!(request, Request::Hook { .. });
                let (reply, response) = oneshot::channel();
                if !queues.doors.send(request, reply) {
                    break;
                }
                let answer = if hook {
                    // A hook's connection carries it alone and closes once the
                    // hook stops waiting, which the daemon then leaves to it.
                    tokio::select! {
                        answer = response => answer,
                        _ = lines.next_line() => break,
                    }
                } else {
                    response.await
                };
                answer.unwrap_or_else(|_| Response::error("the daemon stopped"))
            }
            Err(error) => Response::error(format!("invalid request: {error}")),
        };
        let written = write_response(&mut write, &response).await;
        if shutdown {
            // Windows drops what a pipe still holds once its server closes it,
            // so the daemon exits only after the client read the answer and left.
            if written.is_ok() {
                let _ = lines.next_line().await;
            }
            let _ = answered.send(());
        }
        if let Err(error) = written {
            warn!(%error, "client went away");
            break;
        }
    }
}

async fn write_response(write: &mut (impl AsyncWrite + Unpin), response: &Response) -> io::Result<()> {
    let mut encoded = serde_json::to_vec(response)?;
    encoded.push(b'\n');
    write.write_all(&encoded).await?;
    write.flush().await
}

/// This daemon's actor, kept across restarts so its deltas stay one chain.
pub(crate) fn load_actor(data_dir: &Path) -> io::Result<ActorId> {
    let path = data_dir.join("actor");
    if let Ok(text) = fs::read_to_string(&path)
        && let Ok(actor) = text.trim().parse::<ActorId>()
    {
        return Ok(actor);
    }
    let actor = ActorId(uuid::Uuid::new_v4().as_u128());
    fs::write(&path, actor.to_string())?;
    Ok(actor)
}

#[cfg(test)]
mod tests {
    use tokio::io::DuplexStream;

    use super::*;

    /// A connection to a daemon whose core takes nothing: what's queued for
    /// it is held, never read.
    struct Connection {
        lines: tokio::io::Lines<BufReader<tokio::io::ReadHalf<DuplexStream>>>,
        write: tokio::io::WriteHalf<DuplexStream>,
        inbox: mpsc::UnboundedReceiver<Event>,
        _views: mpsc::UnboundedReceiver<Event>,
        _data: tempfile::TempDir,
    }

    async fn connect() -> Connection {
        let data = tempfile::tempdir().expect("temp dir");
        let store = Store::open(data.path()).await.expect("opens");
        let (events, inbox) = mpsc::unbounded_channel();
        let (views, viewed) = mpsc::unbounded_channel();
        let doors = Doors::one(Door::new(events, views));
        let front = FrontDoor::new(data.path(), store, doors.clone(), true);
        let (client, server) = tokio::io::duplex(1 << 16);
        let (answered, _) = mpsc::unbounded_channel();
        tokio::spawn(serve(server, Queues { doors, front: Some(front) }, answered));
        let (read, write) = tokio::io::split(client);
        Connection { lines: BufReader::new(read).lines(), write, inbox, _views: viewed, _data: data }
    }

    impl Connection {
        async fn send(&mut self, request: &Request) {
            let mut line = serde_json::to_vec(request).expect("encodes");
            line.push(b'\n');
            self.write.write_all(&line).await.expect("sends");
        }

        async fn answer(&mut self) -> Option<Response> {
            let line = tokio::time::timeout(Duration::from_millis(500), self.lines.next_line()).await.ok()?;
            Some(serde_json::from_str(&line.expect("reads").expect("a line")).expect("a response"))
        }
    }

    #[tokio::test]
    async fn what_a_command_asks_first_is_answered_while_the_core_takes_nothing() {
        let mut connection = connect().await;
        let first = [
            Request::Ping,
            Request::AgentHomes,
            Request::DaemonBuild,
            Request::RestartWhenIdle { exe: "/new/silt".into() },
            Request::ThemeCss { light: None, dark: None, text: None },
            Request::OpenWeb { cwd: None, once: false },
        ];
        for request in first {
            connection.send(&request).await;
            let answer = connection.answer().await;
            assert!(matches!(answer, Some(Response::Ok { .. })), "{request:?} waited for the core: {answer:?}");
        }
        assert!(connection.inbox.try_recv().is_err(), "none of them reached the core's queue");

        connection.send(&Request::Reload).await;
        assert!(connection.answer().await.is_none(), "anything else waits for the core");
        assert!(matches!(connection.inbox.try_recv(), Ok(Event::Request(Request::Reload, _))));
    }

    #[tokio::test]
    async fn a_sandboxed_run_is_answered_none_of_it() {
        let data = tempfile::tempdir().expect("temp dir");
        let store = Store::open(data.path()).await.expect("opens");
        let (events, _inbox) = mpsc::unbounded_channel();
        let doors = Doors::one(Door::new(events.clone(), events));
        let front = FrontDoor::new(data.path(), store, doors.clone(), true);
        let (client, server) = tokio::io::duplex(1 << 16);
        let (answered, _) = mpsc::unbounded_channel();
        let queues = Queues { doors, front: Some(front) };
        tokio::spawn(serve_as(server, queues, answered, Authority::Run));
        let (read, mut write) = tokio::io::split(client);
        write.write_all(b"{\"request\":\"open_web\",\"cwd\":null,\"once\":false}\n").await.expect("sends");
        let line = BufReader::new(read).lines().next_line().await.expect("reads").expect("a line");
        assert!(matches!(serde_json::from_str(&line), Ok(Response::Error { .. })), "{line}");
    }
}
