use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::{FutureExt as _, Stream, StreamExt as _};
use silt_checkout::{Bridge, DiskAction, DiskContent, DiskEntry, DiskFile, TextBase};
use silt_crdt::InodeId;
use silt_git::{ListedFile, Repo};
use silt_log::{Author, Base, BaseText, ConvOp, Delta, GitOp, Hide, Op, ThreadState, ThreadView};
use silt_proto::{Listing, Visibility};
use silt_redact::Redactor;
use silt_store::{CheckoutId, CheckoutRecord, SearchRow, SessionRead, SessionRecord, Store, ThreadRecord};
use silt_sync::{ClientSync, Outcome};
use silt_types::{ActorId, BlobHash, DeviceId, FamilyId, Frontier, GitOid, ThreadId};
use silt_workspace::RecordLimit;
use tokio::sync::{mpsc, oneshot};
use tracing::{info, warn};

use crate::disk::{self, Body, Scan, Scanned};
use crate::first_scan::Race;
use crate::homes::Home;
use crate::lifecycle::Lifecycle;
use crate::load::{self, Loaded};
use crate::protocol::{Mount, Request, Response};
use crate::remote::{self, Remote};
use crate::sessions::{self, PendingSession, Session};
use crate::views::{Only, TurnRange};
use crate::watch::{Watched, Watchers};

/// The web UI's requests that only read what a page shows
/// ([`Request::is_view`]), apart from every other event: the core takes them
/// first, and answers those waiting between the steps of long work.
pub(crate) struct Views {
    pub(crate) sender: mpsc::UnboundedSender<Event>,
    pub(crate) receiver: mpsc::UnboundedReceiver<Event>,
}

impl Default for Views {
    fn default() -> Self {
        let (sender, receiver) = mpsc::unbounded_channel();
        Self { sender, receiver }
    }
}

pub enum Event {
    Request(Request, oneshot::Sender<Response>),
    /// Time to take the next stale family digest (ADR 0116).
    Digests,
    /// The loader's answer for a family events wait for (ADR 0116).
    Loaded {
        family: FamilyId,
        result: Box<Result<crate::load::Loaded, CoreError>>,
        size: Option<u64>,
        histories: Vec<crate::history::WholeRead>,
    },
    /// A thread's history read whole off the core, or nothing if that
    /// failed (ADR 0127); `copy` if read in a copy of its family the loader
    /// loaded.
    HistoryRead {
        thread: ThreadId,
        whole: Option<Box<crate::history::WholeRead>>,
        copy: bool,
    },
    /// Paths in a checkout may have changed, as the watcher noticed at
    /// `noticed`; `settled` once the agents' transcripts have had time to
    /// catch up.
    Changed {
        checkout: CheckoutId,
        paths: Vec<PathBuf>,
        noticed: Instant,
        settled: bool,
    },
    Tick,
    /// Time to read the next files of a new thread's checkout (#333).
    FirstCapture {
        checkout: CheckoutId,
    },
    /// Time to record the next chunk of a change too large for one turn
    /// (#579).
    LargeChange {
        checkout: CheckoutId,
    },
    /// A push's answer, from sync epoch `epoch`.
    Pushed {
        family: FamilyId,
        epoch: u64,
        generation: Option<u64>,
        outcome: Outcome,
        error: Option<String>,
    },
    /// A job handed off the core finished (`off_core`).
    Done(Box<crate::off_core::Done>),
    /// Whether a blob a checkout write waits for is now stored here.
    BlobFetched {
        hash: BlobHash,
        result: Result<crate::sync::Fetch, String>,
    },
    Pulled {
        family: FamilyId,
        epoch: u64,
        generation: Option<u64>,
        outcome: Outcome,
        error: Option<String>,
    },
    /// A listing, and when it was asked for.
    /// A server's listing, asked for at `requested`.
    Listed {
        server: String,
        listing: Result<Listing, String>,
        requested: Instant,
    },
    /// The policies of a server's orgs, as it answered (ADR 0065).
    OrgPolicies {
        server: String,
        policies: Vec<(String, silt_workspace::Policy)>,
    },
    /// What the server took of this person's thread states and seen marks,
    /// and all it holds of them (ADR 0024).
    Personal(Box<crate::personal::Synced>),
    Discovered {
        token: u64,
        found: Option<silt_agents::Found>,
    },
    /// An import's sessions still to import, one a turn.
    Importing {
        run: crate::import::ImportRun,
        reply: oneshot::Sender<Response>,
    },
    Snapshotted {
        session_id: String,
        result: Result<Vec<String>, String>,
    },
    /// Read the next chunk of a session's backlog.
    Drain {
        session_id: String,
    },
    /// Compact the store if it's worth it, once after starting.
    Compact,
    /// Write a batch of the search rows still pending for pulled deltas.
    IndexPending,
    Acp {
        thread: ThreadId,
        run: u64,
        event: crate::acp::AcpEvent,
    },
    /// What a judge of Auto's check answered (ADR 0132).
    Judged(Box<crate::judges::Judged>),
    /// An agent's `silt_escalate` waited as long as it may.
    EscalationWaited {
        thread: ThreadId,
        id: u64,
    },
    /// What an agent offers, as a session opened only to ask said; none
    /// where it couldn't be asked.
    AgentProbed {
        agent: String,
        offered: Option<crate::acp::Offered>,
    },
    Control(crate::control::ControlEvent),
    /// The web UI was opened from this folder, whose clone to remember.
    RememberClone {
        cwd: PathBuf,
    },
    /// Work the other side, or a task carrying a request between the two,
    /// has this side do in a turn of its own (ADR 0169).
    Job(crate::sides::Job),
    /// The same, once the family it reads is held here, as a request that
    /// names it waits for it (ADR 0116).
    JobFor {
        family: FamilyId,
        job: crate::sides::Job,
    },
    /// A server's projects and their git notes settings (ADR 0042).
    NotesSettings {
        server: String,
        projects: Vec<(String, silt_proto::GitNotes)>,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error(transparent)]
    Store(#[from] silt_store::StoreError),
    #[error(transparent)]
    Git(#[from] silt_git::GitError),
    #[error(transparent)]
    Log(#[from] silt_log::LogError),
    #[error(transparent)]
    Bridge(#[from] silt_checkout::BridgeError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("could not {doing} on the server")]
    Server {
        doing: &'static str,
        #[source]
        source: crate::remote::RemoteError,
    },
    #[error("a background task stopped")]
    Background(#[from] tokio::task::JoinError),
    #[error(transparent)]
    Text(#[from] silt_crdt::TextError),
    #[error("could not encode a snapshot of a family")]
    Encode(#[source] postcard::Error),
    #[error("the hook's input is not what Silt expects")]
    HookInput(#[source] serde_json::Error),
    #[error("another process kept the capture lock too long")]
    LockTimeout,
    #[error("could not push to the server: {0}")]
    Push(String),
    #[error("could not {doing}")]
    Agent {
        doing: &'static str,
        #[source]
        source: silt_agents::AgentError,
    },
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Llm(#[from] silt_llm::LlmError),
}

/// A working directory with its symlinks resolved, as checkout paths are
/// recorded, so the two compare.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CanonicalCwd(PathBuf);

impl CanonicalCwd {
    pub(crate) fn new(cwd: &Path) -> std::io::Result<Self> {
        silt_os::canonicalize(cwd).map(Self)
    }
}

impl std::ops::Deref for CanonicalCwd {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

pub(crate) struct Checkout {
    pub(crate) record: CheckoutRecord,
    pub(crate) family: FamilyId,
    pub(crate) repo: Repo,
    pub(crate) bridge: Bridge,
    pub(crate) _watched: Option<Watched>,
}

pub struct Core {
    pub(crate) store: Store,
    pub(crate) actor: ActorId,
    /// Families projected here, and those only known from the server whose
    /// deltas aren't projected, as there's no local clone to read git
    /// blobs from; each held only while in use (ADR 0116).
    pub(crate) families: crate::families::Families,
    pub(crate) threads: HashMap<ThreadId, ThreadRecord>,
    pub(crate) checkouts: BTreeMap<CheckoutId, Checkout>,
    pub(crate) sessions: Vec<Session>,
    pub(crate) pending: Vec<PendingSession>,
    /// Readers for indexing what other machines record.
    pub(crate) index_transcripts: silt_agents::Transcripts,
    pub(crate) next_token: u64,
    /// Plugin calls waiting for, or answered by, the person (ADR 0093).
    pub(crate) approvals: crate::plugins::Approvals,
    /// Devices held for threads' sandboxes (ADR 0093).
    #[cfg(unix)]
    pub(crate) relays: crate::devices::Relays,
    /// When the watcher noticed the changes being taken in, for crediting
    /// them to the tool that was running then.
    pub(crate) change_noticed: Option<Instant>,
    /// Who made the changes being taken in, as known when they were queued
    /// to record later: who's at work by then may be someone else.
    pub(crate) recording_as: Option<silt_log::Author>,
    /// The session whose hook named the files being taken in, which made
    /// those edits whoever else has a tool open (ADR 0089).
    pub(crate) deciding: Option<String>,
    /// When a step without a watcher first held a checkout's changes back
    /// for its agent's tool marks.
    pub(crate) marks_awaited: HashMap<CheckoutId, Instant>,
    /// Set while a new thread takes in its clone's uncommitted changes,
    /// which are part of where it starts, not edits made in it.
    pub(crate) importing: bool,
    /// The time the conversation deltas being staged carry, while a session
    /// that ran before is imported (ADR 0043); else they carry now.
    pub(crate) recorded_at: Option<i64>,
    /// Whether an [`Event::IndexPending`] waits in the queue. One at a time,
    /// so a request queued behind a pull waits for one batch of rows, not
    /// one per page pulled.
    pub(crate) index_queued: bool,
    /// Threads in the trash, hidden until restored or purged.
    pub(crate) deleted: HashSet<ThreadId>,
    /// When this machine last moved each thread into or out of the trash;
    /// listings asked for before that are out of date for it.
    pub(crate) trash_changed: HashMap<ThreadId, Instant>,
    /// Each thread's collaborators, from the server's listing.
    pub(crate) collaborators: crate::activity::Collaborators,
    /// The threads with a visibility of their own, as the server last listed
    /// them.
    pub(crate) visibility: HashMap<ThreadId, Visibility>,
    /// Clones this machine knows by repository, for projecting families
    /// that started elsewhere.
    pub(crate) clones: HashMap<String, PathBuf>,
    /// The cloud sessions started here, newest last (ADR 0040).
    pub(crate) cloud_launches: Vec<crate::protocol::CloudLaunch>,
    /// Families whose next pull waits until then, after a delta that
    /// couldn't apply yet, and how long they waited this time.
    pub(crate) pull_paused: HashMap<FamilyId, (Instant, Duration)>,
    /// Agents the web UI started, by thread.
    pub(crate) acp: HashMap<ThreadId, crate::acp::AcpRun>,
    pub(crate) events: mpsc::UnboundedSender<Event>,
    /// The web UI's requests that only read what a page shows.
    pub(crate) views: Views,
    pub(crate) data_dir: PathBuf,
    /// The servers this machine is signed in to, the default first (ADR 0032).
    pub(crate) remotes: Vec<Remote>,
    /// Where families given a home sync; see [`Core::remote_of`].
    pub(crate) homes: HashMap<FamilyId, Home>,
    /// Where each project's new families go, by repository.
    pub(crate) project_homes: HashMap<String, Home>,
    /// The workspaces the person made; `None` for the one Default (ADR 0065).
    pub(crate) workspaces: Option<silt_workspace::Workspaces>,
    /// Projects the person put in a workspace, by repository.
    pub(crate) project_workspaces: HashMap<String, silt_workspace::WorkspaceId>,
    /// The workspace each family was made in.
    pub(crate) family_workspaces: HashMap<FamilyId, silt_workspace::WorkspaceId>,
    /// Each project's settings on this machine, above its workspace's.
    pub(crate) project_settings: silt_workspace::ProjectsSettings,
    /// Whether the workspaces, which projects and families are in, and
    /// projects' settings were read, as a hook's own core reads them only
    /// when capture needs them.
    pub(crate) workspace_choices_loaded: bool,
    /// Org policies as last fetched, by server and org.
    pub(crate) org_policies: HashMap<(String, String), silt_workspace::OrgPolicy>,
    /// The server the request being handled asks, for what belongs to no
    /// thread; see [`Core::asked_remote`].
    pub(crate) asked_server: Option<String>,
    /// The workspace the request being handled may read, for an agent's
    /// history tools (ADR 0065).
    pub(crate) scope: Option<crate::workspaces::Scope>,
    pub(crate) syncs: HashMap<FamilyId, ClientSync>,
    /// Bumped when a family's sync state is replaced, so answers to requests
    /// made before aren't taken as answers to new ones.
    pub(crate) sync_epochs: HashMap<FamilyId, u64>,
    pub(crate) redactor: Redactor,
    /// Secrets already remembered in the store, which keeps redacting them
    /// after they leave the environment (ADR 0019).
    pub(crate) known_secrets: HashSet<String>,
    /// When each server's listing was last asked for, by URL.
    pub(crate) last_listings: HashMap<String, Instant>,
    pub(crate) notes_settings: crate::notes::NotesSettings,
    /// The local models here and their downloads (ADR 0092).
    pub(crate) models: std::sync::Arc<crate::models::LocalModelsHere>,
    /// What each agent's plan has used (ADR 0095).
    pub(crate) usage: std::sync::Arc<crate::usage::Usage>,
    /// Whether a newer Silt is out, and the update installing it (ADR 0100).
    pub(crate) updates: std::sync::Arc<crate::updates::Updates>,
    /// Each server's last sync error, by URL.
    pub(crate) sync_errors: HashMap<String, String>,
    /// The HEAD commit each checkout was last seen at.
    pub(crate) heads: HashMap<CheckoutId, GitOid>,
    /// What each checkout's HEAD files looked like then.
    pub(crate) head_stamps: HashMap<CheckoutId, silt_git::HeadStamp>,
    pub(crate) kept: crate::memory::Kept,
    /// When eviction last ran and what it freed, since the daemon started.
    pub(crate) blob_check: crate::memory::BlobCheck,
    /// What the views across families read of those not held (ADR 0116).
    pub(crate) digests: HashMap<FamilyId, crate::digest::Digest>,
    pub(crate) waiting: crate::loading::Waiting,
    pub(crate) kept_stats: crate::diff_kept::KeptStats,
    /// Families whose stored digests don't say what the store holds.
    pub(crate) stale_digests: Vec<FamilyId>,
    /// Where deltas are appended, and what others appended is noticed
    /// (ADR 0169).
    pub(crate) log: crate::log_hub::LogHub,
    /// Which of the daemon's sides this is; none in a process that does
    /// both, as a hook's.
    pub(crate) side: Option<crate::log_hub::Side>,
    /// The way to the daemon's other side, when it has two (ADR 0169).
    pub(crate) other: Option<crate::sides::Reach>,
    /// How the agent's side's sessions stand, as it last told (ADR 0169).
    pub(crate) told: crate::activity::Told,
    /// What the files' side still has to record, as it last said.
    pub(crate) behind: crate::activity::Behind,
    /// Where files read ahead of an edit were kept as they were, while
    /// they're recorded from there.
    pub(crate) ahead_now: Option<crate::files_queue::KeptAhead>,
    /// The files being read whose copies are read in their place, with
    /// the stat each had when it was kept.
    pub(crate) kept_ahead: HashMap<String, (PathBuf, silt_os::FileStat)>,
    /// The store's count of thread and checkout rows written, as last
    /// read here: the daemon's other side writes them too.
    pub(crate) records_seen: u64,
    /// What the other side committed to families still loading here.
    pub(crate) unapplied: HashMap<FamilyId, Vec<Delta>>,
    /// What's answered without a turn of this core, and what it's told (ADR 0169).
    pub(crate) front: crate::front::FrontDoor,
    /// What's asked of each checkout, in order (ADR 0169).
    pub(crate) files: crate::files_queue::FilesQueues,
    /// Whether what's asked of a checkout waits until after the event that
    /// asked, as in a daemon, rather than being done as it's asked.
    pub(crate) defers_files: bool,
    /// Hooks whose marks and answers wait for what they asked of their
    /// checkouts.
    pub(crate) parked: HashMap<crate::files_queue::Waited, crate::capture::Parked>,
    /// Whether the mark just recorded asked what git did during its tool.
    pub(crate) git_asked: bool,
    /// What recovery forks this daemon made, for `silt auth status`.
    pub(crate) recoveries: Vec<String>,
    /// The families a recovery was last asked for, and when.
    pub(crate) recovering: HashMap<FamilyId, Instant>,
    /// The same, by thread, for the web UI's reconcile page.
    pub(crate) recovered: Vec<silt_proto::view::RecoveryView>,
    /// Blobs this daemon already sent the server, so a retried push doesn't
    /// send them again.
    pub(crate) uploaded: std::sync::Arc<std::sync::Mutex<HashSet<BlobHash>>>,
    /// Large files, sent after their deltas (ADR 0121).
    pub(crate) deferred: crate::sync::DeferredUploads,
    /// Checkout writes waiting for a blob being fetched (ADR 0121).
    pub(crate) fetches: crate::sync::BlobFetches,
    /// Large files being written into checkouts off the core.
    pub(crate) writing: crate::large_writes::Writing,
    /// Files over the record limit being recorded on request (ADR 0146).
    pub(crate) recordings: crate::record::Recordings,
    /// Each thread's latest Hand off (ADR 0146).
    pub(crate) handoffs: crate::handoff::Handoffs,
    /// The blobs file pages showed, which their pages then read.
    pub(crate) media_files: crate::media::MediaFiles,
    pub(crate) registry_checked: bool,
    /// When this daemon last asked each agent what it offers, by registry
    /// id, so one that doesn't answer isn't asked again on every look.
    pub(crate) asked: HashMap<String, i64>,
    /// The agents being asked what they offer, and what tells them the
    /// daemon is ending, so none is left running past it.
    pub(crate) probes: tokio::task::JoinSet<()>,
    pub(crate) ending: tokio::sync::watch::Sender<bool>,
    /// Whether this is the daemon, which holds every family and watches its
    /// checkouts, rather than a hook or wrapper holding only its own
    /// family and watching nothing (ADR 0018).
    pub(crate) resident: bool,
    /// Threads a wrapper recorded on its own until this daemon took them
    /// over.
    pub(crate) adopted: HashSet<ThreadId>,
    /// The rooms of the pages open on this machine (ADR 0081).
    pub(crate) rooms: silt_proto::rooms::Hub,
    /// The page connectors' running MCP clients (ADR 0080).
    pub(crate) page_clients: std::sync::Arc<crate::connectors::Clients>,
    /// When each artifact's page last asked `sample`, for its rate.
    pub(crate) samples: HashMap<String, Vec<Instant>>,
    /// How many page questions this machine's agent answers now, across pages.
    pub(crate) sampling: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Questions whose pages offered tools, by name (ADR 0072).
    pub(crate) sample_calls: HashMap<String, crate::sample::WaitingTools>,
    /// What stops each named question running now, by thread, artifact and name.
    pub(crate) sample_stops: HashMap<String, std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// What changed, for browsers listening (ADR 0021).
    pub(crate) bus: tokio::sync::broadcast::Sender<crate::protocol::BusEvent>,
    /// Phones on the local network (ADR 0112).
    pub(crate) lan: crate::lan::Lan,
    /// How each thread's agent stands as last stored (ADR 0022).
    pub(crate) agent_runs: HashMap<ThreadId, silt_store::AgentRunRecord>,
    /// Agents asking other agents (ADR 0120).
    pub(crate) asks: crate::asks::Asks,
    /// The judges threads chose for Auto's check (ADR 0132).
    pub(crate) judges: crate::judges::Judges,
    /// What each thread's summary reads from its log, with the family's log
    /// length it was read at.
    pub(crate) summary_folds: Mutex<HashMap<FamilyId, crate::views::FamilyFold>>,
    /// This person's state of each thread (ADR 0024).
    pub(crate) personal: crate::personal::Personal,
    pub(crate) copilot_memory: crate::copilot_memory::CopilotMemory,
    pub(crate) memory_threads: crate::memory_threads::MemoryThreads,
    /// The servers that have answered a listing since the daemon started.
    pub(crate) listed_from: HashSet<String>,
    /// The control channel to the server (ADR 0026).
    pub(crate) control: crate::control::Control,
    /// Files that vanished from each checkout, waiting a moment for the
    /// other half of a rename.
    rename_waits: HashMap<CheckoutId, Vec<RenameWait>>,
    /// Checkouts whose files too recent to trust by their stat were left
    /// for a look once they settled, which reads those still recent.
    pub(crate) settling: HashSet<CheckoutId>,
    /// Sessions with a backlog whose next chunk is queued.
    pub(crate) draining: HashSet<String>,
    /// Threads' history entries, as of the length of the family's log they
    /// were read at, and where they changed between the readings before.
    pub(crate) history_cache: Mutex<HashMap<ThreadId, crate::history::Kept>>,
    watchers: Arc<Watchers>,
    /// A listing of a checkout's whole worktree taken while the hook that
    /// will compare it loads, for that comparison to take.
    prelisted: Option<(CheckoutId, Prelisting)>,
    /// Files a new thread's listing found to equal its import, which the
    /// scan of that listing leaves out (#333).
    listed_unchanged: Option<(CheckoutId, HashSet<String>)>,
    /// New threads' files still to read once their agents started, a chunk
    /// at a time (#333).
    pub(crate) first_captures: HashMap<CheckoutId, std::collections::VecDeque<String>>,
    /// The stat each of those was listed with (`None`: not there), for the
    /// race rule: read as listed, it's the thread's base; changed since,
    /// it's an edit.
    pub(crate) as_listed: HashMap<CheckoutId, HashMap<String, Option<silt_os::FileStat>>>,
    /// Changes still to record a chunk at a time (#579).
    pub(crate) large_changes: HashMap<CheckoutId, crate::large_change::LargeChange>,
    /// What each checkout's current scan took in (#221).
    pub(crate) large_scans: HashMap<CheckoutId, crate::large_scan::Tally>,
    /// The directories each project is meant to record, which never warn,
    /// loaded from the store when first asked.
    pub(crate) large_scan_dismissed: Option<HashMap<String, HashSet<String>>>,
    pub(crate) large_scan_limits: crate::large_scan::Limits,
}

/// What sets the files' side's actors apart from the threads'
/// ([`Core::files_actor`]).
const FILES_ACTOR: u128 = 0x66696c_65735f73_6964655f_6163746f;

/// Pulled deltas whose search rows are written in one turn of the daemon.
const INDEX_BATCH: i64 = 5000;

/// A worktree's listing, being taken on a thread of its own.
type Prelisting = std::thread::JoinHandle<Result<Vec<ListedFile>, silt_git::GitError>>;

/// How long a vanished file waits for the file it was renamed to.
pub(crate) const RENAME_WAIT: Duration = Duration::from_millis(1000);

/// How old a file's modification time must be for its stat to be trusted:
/// a write within it may leave the size and time as they were.
const SETTLE_MS: i64 = 2_000;

#[derive(Debug, Clone)]
struct RenameWait {
    path: String,
    hash: BlobHash,
    size: u64,
    at: Instant,
}

/// Reads the bases of files held by reference: git's objects for lazily
/// imported files, and text bases from the blob store (ADR 0146).
pub(crate) struct RepoBases<'a> {
    repo: Option<&'a Repo>,
    blobs: &'a silt_store::BlobStore,
    /// Bases a capture batch staged and hasn't stored yet, as those kept as
    /// rows are stored with the batch's deltas (ADR 0152).
    staged: &'a [TextBase],
}

impl<'a> RepoBases<'a> {
    pub(crate) fn new(repo: &'a Repo, blobs: &'a silt_store::BlobStore) -> Self {
        Self { repo: Some(repo), blobs, staged: &[] }
    }

    pub(crate) fn maybe(repo: Option<&'a Repo>, blobs: &'a silt_store::BlobStore) -> Self {
        Self { repo, blobs, staged: &[] }
    }

    fn with_staged(self, staged: &'a [TextBase]) -> Self {
        Self { staged, ..self }
    }
}

impl BaseText for RepoBases<'_> {
    fn text(&mut self, base: Base) -> Option<String> {
        let bytes = match base {
            Base::Git(oid) => self.repo?.blob(oid).ok()?,
            Base::Blob(hash) => {
                if let Some(staged) = self.staged.iter().find(|staged| staged.hash == hash) {
                    return Some(staged.text.clone());
                }
                return String::from_utf8(self.blobs.read(hash).ok()?).ok();
            }
        };
        if bytes.contains(&0) {
            return None;
        }
        String::from_utf8(bytes).ok()
    }
}

/// What a checkout write puts on disk: bytes in hand, or a stored blob,
/// cloned or read as it's written.
pub(crate) enum WriteSource {
    Bytes(Vec<u8>),
    /// A blob of the store, cloned where it can be and else read raw,
    /// however it's kept.
    Stored(BlobHash),
}

impl WriteSource {
    fn hash(&self) -> BlobHash {
        match self {
            Self::Bytes(bytes) => silt_store::BlobStore::hash(bytes),
            Self::Stored(hash) => *hash,
        }
    }

    fn write(
        &self,
        blobs: &silt_store::BlobStore,
        root: &Path,
        path: &str,
        executable: bool,
        temporary: disk::Temporary<'_>,
        unchanged: impl FnOnce(Option<BlobHash>) -> bool,
    ) -> std::io::Result<Option<disk::Hashed>> {
        match self {
            Self::Bytes(bytes) => disk::replace(root, path, &mut bytes.as_slice(), executable, unchanged),
            Self::Stored(hash) => disk::replace_from_blob(root, path, blobs, *hash, executable, temporary, unchanged),
        }
    }
}

/// What a checkout write checks the file on disk against.
pub(crate) struct Checked {
    /// The checkout's record of the file, as it was when the write began.
    pub(crate) entry: Option<DiskEntry>,
    pub(crate) executable: bool,
    /// Overwrite a file the checkout never recorded (materializing a thread).
    pub(crate) force: bool,
    /// Whether the checkout's file system keeps the executable bit.
    pub(crate) modes_count: bool,
    /// For a write off the core, what it has copied, and whether to stop.
    pub(crate) off_core: Option<Arc<disk::Progress>>,
}

/// Writes `source` at `path`, unless the file there changed since `checked`
/// recorded it, as checked right before the new content takes its place
/// (ADR 0016); then `None`. A file already as `source` is left as it is.
/// It reads and writes whole files, so a large one is written off the core.
pub(crate) fn write_checked(
    source: &WriteSource,
    blobs: &silt_store::BlobStore,
    root: &Path,
    path: &str,
    checked: &Checked,
) -> std::io::Result<Option<disk::Hashed>> {
    let current = disk::hashed(root, path)?;
    let recorded = recorded_hash(checked.entry.as_ref(), current.as_ref());
    let unchanged = |current: Option<BlobHash>| current.is_none() || current == recorded || (checked.force && recorded.is_none());
    if !unchanged(current.as_ref().map(|current| current.hash)) {
        return Ok(None);
    }
    match current {
        Some(current) if current.hash == source.hash() && (current.executable == checked.executable || !checked.modes_count) => {
            Ok(Some(current))
        }
        _ => {
            let temporary = checked.off_core.as_deref().map_or(disk::Temporary::Core, disk::Temporary::OffCore);
            source.write(blobs, root, path, checked.executable, temporary, unchanged)
        }
    }
}

impl Core {
    /// Loads everything from the store, restarts watchers and tails, and
    /// queues a rescan of every checkout to pick up changes made while the
    /// daemon was down.
    #[cfg(test)]
    pub async fn load(
        store: Store,
        actor: ActorId,
        data_dir: &Path,
        events: mpsc::UnboundedSender<Event>,
    ) -> Result<Self, CoreError> {
        let views = Views::default();
        let doors = crate::route::Doors::one(crate::route::Door::new(events.clone(), views.sender.clone()));
        let front = crate::front::FrontDoor::new(data_dir, store.clone(), doors, true);
        let mut core = Self::load_behind(front, store, actor, data_dir, events, None).await?;
        core.views = views;
        Ok(core)
    }

    /// [`Self::load`] behind a front door already answering, whose web UI
    /// sends its views where the caller then has this core read them.
    pub(crate) async fn load_behind(
        front: crate::front::FrontDoor,
        store: Store,
        actor: ActorId,
        data_dir: &Path,
        events: mpsc::UnboundedSender<Event>,
        role: Option<crate::sides::Role>,
    ) -> Result<Self, CoreError> {
        let shares_log = role.is_some();
        let mut core = Self::open(store, actor, data_dir, events, Some(front), role).await?;
        // What's done once for the daemon is the agent's side's, which
        // loads first.
        let (agents, files) = (core.is_agents(), core.is_files());
        let moving = core.store.clone();
        tokio::spawn(async move {
            if !agents {
                return;
            }
            match moving.move_in_file_states().await {
                Ok(0) => {}
                Ok(moved) => info!(moved, "moved files' states into the store"),
                Err(error) => warn!(%error, "could not move files' states into the store; trying again at the next start"),
            }
            match moving.blobs().move_in_rows().await {
                Ok(0) => {}
                Ok(moved) => info!(moved, "moved small blobs into the store"),
                Err(error) => warn!(%error, "could not move small blobs into the store; trying again at the next start"),
            }
        });
        // Before reading anything, as loading doesn't hold up other writers:
        // catching up afterwards takes in what they stored meanwhile.
        if !shares_log {
            core.log.start().await?;
        }
        core.clones = core
            .store
            .clones()
            .await?
            .into_iter()
            .filter(|(_, path)| path.join(".git").exists() || silt_git::is_recorded_folder(path))
            .collect();
        core.homes =
            core.store.family_homes().await?.into_iter().map(|(family, home)| (family, Home::from_stored(home))).collect();
        core.project_homes =
            core.store.project_homes().await?.into_iter().map(|(repo, home)| (repo, Home::from_stored(home))).collect();
        core.load_workspaces().await?;
        if agents {
            core.install_org_plugins();
            core.repair_checkouts_taken_for_clones().await;
            core.follow_clones_to_their_projects().await;
            core.remember_clones_threads_ran_in().await;
            core.share_workspace_homes();
        }
        let families: HashSet<FamilyId> = core.threads.values().map(|thread| thread.family).collect();
        // Each family's clone is its first thread's found on disk. Most
        // families share a few clones, and finding one takes a millisecond
        // or more on Windows: each is looked for once.
        let mut found: HashMap<&Path, Option<PathBuf>> = HashMap::new();
        let mut clones: HashMap<FamilyId, PathBuf> = HashMap::new();
        for thread in core.threads.values().filter(|thread| !thread.repo_root.as_os_str().is_empty()) {
            if clones.contains_key(&thread.family) {
                continue;
            }
            let clone = found
                .entry(&thread.repo_root)
                .or_insert_with(|| Repo::discover(&thread.repo_root).ok().map(|repo| repo.root().to_owned()));
            if let Some(clone) = clone {
                clones.insert(thread.family, clone.clone());
            }
        }
        for family_id in families.iter().copied() {
            core.families.know(family_id, clones.remove(&family_id));
            if agents {
                let state = core.store.sync_state(family_id).await?;
                let sync = ClientSync::new(state.generation, state.pushed, state.pulled, state.last_pulled, state.view);
                core.syncs.insert(family_id, sync);
            }
        }
        for record in core.store.checkouts().await? {
            if !record.path.exists() {
                continue;
            }
            // The agent's side holds a checkout to know where it is, not
            // what's recorded of it.
            let entries = if files { stored_entries(&core.store, record.id).await? } else { BTreeMap::new() };
            core.start_checkout(record, entries)?;
        }
        if files {
            core.take_parked_writes().await?;
        }
        if agents {
            // No ACP agent outlives the daemon that ran it, even one killed
            // with the machine, which ended none of their sessions.
            core.store.end_open_sessions(silt_agents::acp::AGENT, now_ms()).await?;
            core.load_sessions().await?;
            core.load_agent_runs().await?;
            core.load_thread_states().await?;
            core.recover_plugin_calls().await?;
            core.read_digests(&families).await?;
        }
        // The files' side looks its checkouts over as it starts, and credits
        // what it finds from how the sessions stand: told now, not at the
        // end of the agent's side's first turn, which may come later.
        core.tell_other_side();
        // Queued rather than done here, so the socket is already taking
        // requests while they run; they still come before any request.
        for checkout in core.checkouts.values().filter(|_| files) {
            let _ = core.events.send(Event::Changed {
                checkout: checkout.record.id,
                paths: vec![checkout.record.path.clone()],
                noticed: Instant::now(),
                settled: true,
            });
        }
        Ok(core)
    }

    /// A core holding only `record`'s session, its checkout and its family:
    /// what a hook capturing without the daemon needs (ADR 0018). What the
    /// hook will do with the checkout, `ahead`, starts on other threads
    /// meanwhile.
    pub(crate) async fn for_session(
        store: Store,
        actor: ActorId,
        data_dir: &Path,
        record: SessionRecord,
        ahead: Ahead,
    ) -> Result<Self, CoreError> {
        let mut core = Self::visiting(store, actor, data_dir).await?;
        let Some(thread) = core.threads.get(&record.thread).cloned() else {
            return Ok(core);
        };
        let checkout = core
            .store
            .checkouts()
            .await?
            .into_iter()
            .find(|checkout| checkout.id == record.checkout_id && checkout.path.exists());
        let repo = checkout
            .as_ref()
            .map(|checkout| checkout.path.clone())
            .into_iter()
            .chain((!thread.repo_root.as_os_str().is_empty()).then_some(thread.repo_root))
            .find_map(|path| Repo::discover(&path).ok());
        if let Some(checkout) = checkout.as_ref().filter(|_| ahead.compares) {
            let (id, root) = (checkout.id, checkout.path.clone());
            let listing = std::thread::spawn(move || Repo::discover(&root)?.worktree_listing_under(""));
            core.prelisted = Some((id, listing));
        }
        let filters = checkout.as_ref().filter(|_| ahead.records).map(|checkout| {
            let root = checkout.path.clone();
            std::thread::spawn(move || Repo::needs_git_cli_filters(&root))
        });
        // The database reads the checkout's entries while the family's
        // snapshot is decoded here.
        let entries = async {
            match &checkout {
                Some(checkout) => stored_entries(&core.store, checkout.id).await.map(Some),
                None => Ok(None),
            }
        };
        let (loaded, entries) = tokio::join!(load::family_unread(&core.store, thread.family, repo.as_ref()), entries);
        core.take_loaded(thread.family, loaded?, repo.as_ref());
        let mut sessions = vec![record];
        if let (Some(checkout), Some(entries)) = (checkout, entries?) {
            let (id, path) = (checkout.id, checkout.path.clone());
            core.hold_checkout(checkout, entries)?;
            if let Some(Ok(Ok(check))) = filters.map(std::thread::JoinHandle::join) {
                core.checkout(id)?.repo.knows_git_cli_filters(check);
            }
            sessions.extend(core.hold_sharing(&path, id).await?);
        }
        core.take_sessions(sessions).await?;
        Ok(core)
    }

    /// Holds the other checkouts at `path` whose threads' agents work there
    /// too, with their families, and returns their sessions: an edit found
    /// here is theirs to take in as well, and their open tools say who made
    /// it (ADR 0089).
    async fn hold_sharing(&mut self, path: &Path, own: CheckoutId) -> Result<Vec<SessionRecord>, CoreError> {
        let mut held = Vec::new();
        for record in self.store.checkouts_at(path).await? {
            let Some(family) = self.threads.get(&record.thread).map(|thread| thread.family) else {
                continue;
            };
            if record.id == own || !self.agent_at_work_anywhere(record.thread) {
                continue;
            }
            if !self.families.contains_key(&family) {
                let repo = Repo::discover(path).ok();
                self.take_loaded(family, load::family_unread(&self.store, family, repo.as_ref()).await?, repo.as_ref());
            }
            let entries = stored_entries(&self.store, record.id).await?;
            held.push(record.id);
            self.hold_checkout(record, entries)?;
        }
        if held.is_empty() {
            return Ok(Vec::new());
        }
        Ok(self.store.sessions().await?.into_iter().filter(|session| held.contains(&session.checkout_id)).collect())
    }

    /// A core for a process other than the daemon, holding no family yet.
    /// Nothing listens to its events, as it has no watchers or timers.
    pub(crate) async fn visiting(store: Store, actor: ActorId, data_dir: &Path) -> Result<Self, CoreError> {
        let (events, _) = mpsc::unbounded_channel();
        Self::open(store, actor, data_dir, events, None, None).await
    }

    /// The parts every `Core` starts from: thread records and what is known
    /// of secrets, but no family, checkout or session yet.
    async fn open(
        store: Store,
        actor: ActorId,
        data_dir: &Path,
        events: mpsc::UnboundedSender<Event>,
        front: Option<crate::front::FrontDoor>,
        role: Option<crate::sides::Role>,
    ) -> Result<Self, CoreError> {
        let (side, other, log, told, behind, files, media_files, collaborators) = match role {
            Some(role) => (
                Some(role.side),
                Some(role.other),
                role.log,
                role.told,
                role.behind,
                role.files,
                role.media_files,
                role.collaborators,
            ),
            None => {
                let log = crate::log_hub::LogHub::new(store.clone());
                (
                    None,
                    None,
                    log,
                    Default::default(),
                    Default::default(),
                    Default::default(),
                    Default::default(),
                    Default::default(),
                )
            }
        };
        // Only the daemon is given one, to answer from before it has loaded.
        let resident = front.is_some();
        let views = Views::default();
        let front = front.unwrap_or_else(|| {
            let doors = crate::route::Doors::one(crate::route::Door::new(events.clone(), views.sender.clone()));
            crate::front::FrontDoor::new(data_dir, store.clone(), doors, false)
        });
        let models = std::sync::Arc::new(crate::models::LocalModelsHere::new(data_dir, store.clone()));
        let bus = front.bus().clone();
        let loader = if resident { Some(crate::families::Loader::start(data_dir)?) } else { None };
        let mut core = Self {
            lan: crate::lan::Lan::new(data_dir, bus.clone()),
            log,
            store,
            actor,
            families: crate::families::Families::new(loader),
            threads: HashMap::new(),
            checkouts: BTreeMap::new(),
            sessions: Vec::new(),
            pending: Vec::new(),
            index_transcripts: silt_agents::Transcripts::default(),
            next_token: 0,
            approvals: crate::plugins::Approvals::default(),
            #[cfg(unix)]
            relays: crate::devices::Relays::default(),
            change_noticed: None,
            recording_as: None,
            deciding: None,
            marks_awaited: HashMap::new(),
            importing: false,
            recorded_at: None,
            index_queued: false,
            deleted: HashSet::new(),
            trash_changed: HashMap::new(),
            collaborators,
            visibility: HashMap::new(),
            clones: HashMap::new(),
            cloud_launches: Vec::new(),
            pull_paused: HashMap::new(),
            acp: HashMap::new(),
            events,
            data_dir: data_dir.to_owned(),
            remotes: remote::load_sign_ins(data_dir).into_iter().map(Remote::new).collect(),
            homes: HashMap::new(),
            project_homes: HashMap::new(),
            workspaces: None,
            project_workspaces: HashMap::new(),
            family_workspaces: HashMap::new(),
            project_settings: silt_workspace::ProjectsSettings::new(),
            workspace_choices_loaded: false,
            org_policies: HashMap::new(),
            asked_server: None,
            scope: None,
            syncs: HashMap::new(),
            sync_epochs: HashMap::new(),
            redactor: redactor(data_dir),
            known_secrets: HashSet::new(),
            last_listings: HashMap::new(),
            notes_settings: crate::notes::NotesSettings::default(),
            models,
            usage: std::sync::Arc::new(crate::usage::Usage::new()),
            updates: std::sync::Arc::new(crate::updates::Updates::new(data_dir)),
            sync_errors: HashMap::new(),
            heads: HashMap::new(),
            head_stamps: HashMap::new(),
            kept: crate::memory::Kept::default(),
            blob_check: Default::default(),
            digests: HashMap::new(),
            waiting: crate::loading::Waiting::default(),
            kept_stats: crate::diff_kept::KeptStats::default(),
            stale_digests: Vec::new(),
            side,
            other,
            told,
            behind,
            ahead_now: None,
            kept_ahead: HashMap::new(),
            records_seen: 0,
            unapplied: HashMap::new(),
            watchers: front.watchers(),
            front,
            files,
            defers_files: false,
            parked: HashMap::new(),
            git_asked: false,
            recoveries: Vec::new(),
            recovering: HashMap::new(),
            recovered: Vec::new(),
            uploaded: std::sync::Arc::default(),
            fetches: crate::sync::BlobFetches::default(),
            writing: crate::large_writes::Writing::default(),
            recordings: crate::record::Recordings::default(),
            deferred: Default::default(),
            handoffs: Default::default(),
            media_files,
            registry_checked: false,
            asked: HashMap::new(),
            probes: tokio::task::JoinSet::new(),
            ending: tokio::sync::watch::Sender::new(false),
            resident,
            adopted: HashSet::new(),
            samples: HashMap::new(),
            sampling: std::sync::Arc::default(),
            sample_calls: HashMap::new(),
            sample_stops: HashMap::new(),
            page_clients: std::sync::Arc::default(),
            rooms: silt_proto::rooms::Hub::default(),
            bus,
            agent_runs: HashMap::new(),
            asks: crate::asks::Asks::load(data_dir),
            judges: crate::judges::Judges::load(data_dir),
            summary_folds: Mutex::new(HashMap::new()),
            personal: crate::personal::Personal::default(),
            copilot_memory: Default::default(),
            memory_threads: Default::default(),
            listed_from: HashSet::new(),
            control: crate::control::Control::default(),
            rename_waits: HashMap::new(),
            settling: HashSet::new(),
            draining: HashSet::new(),
            history_cache: Mutex::default(),
            views,
            prelisted: None,
            listed_unchanged: None,
            first_captures: HashMap::new(),
            as_listed: HashMap::new(),
            large_changes: HashMap::new(),
            large_scans: HashMap::new(),
            large_scan_dismissed: None,
            large_scan_limits: crate::large_scan::Limits::from_env(),
        };
        for thread in core.store.threads().await? {
            core.threads.insert(thread.id, thread);
        }
        core.deleted = core.store.deleted_threads().await?.into_iter().collect();
        // Remembered secrets are redacted too, so deltas recorded while a
        // secret was in the environment stay redacted after it's gone.
        let stored = core.store.secrets().await?;
        core.store.learn_secrets(core.redactor.secrets()).await?;
        core.redactor = core.redactor.clone().with(stored.iter().cloned());
        core.known_secrets = stored.into_iter().chain(core.redactor.secrets().iter().cloned()).collect();
        Ok(core)
    }

    /// Handles a request. Some answer `reply` later, off the event loop.
    pub async fn request(&mut self, request: Request, reply: oneshot::Sender<Response>) {
        // A hook that stopped waiting captured in its own process, and its
        // agent went on: taking it in now would record it after what came
        // since, a new prompt after the tool it started, say.
        if matches!(request, Request::Hook { .. }) && reply.is_closed() {
            return;
        }
        if let Request::Hook { event, input } = request {
            return self.hook_asked(&event, input, reply).await;
        }
        if let Request::OnServer { server, asking } = request {
            let server = server.trim_end_matches('/').to_owned();
            if !self.remotes.iter().any(|remote| remote.config.url == server) {
                let _ = reply.send(Response::error(format!("this machine isn't signed in to {server}")));
                return;
            }
            self.asked_server = Some(server);
            Box::pin(self.request(*asking, reply)).await;
            self.asked_server = None;
            return;
        }
        if let Request::Scoped { token, asking } = request {
            // A sandboxed run's hooks capture as anyone's do, once its token
            // shows it's a run Silt started (ADR 0093).
            if let Request::Hook { event, input } = *asking {
                let answer = match self.run_thread(&token).await {
                    // Only for its own thread's sessions: another's would hand
                    // it that thread's messages, and mark the session for others.
                    Ok(thread) if self.hook_session_elsewhere(&input, &thread) => {
                        Response::error("a run's hooks speak for its own thread's sessions only")
                    }
                    Ok(_) => return self.hook_asked(&event, input, reply).await,
                    Err(error) => to_response::<()>(Err(error)),
                };
                let _ = reply.send(answer);
                return;
            }
            if let Request::PutArtifact { artifact } = *asking {
                let _ = reply.send(to_response(self.put_artifact(&token, *artifact).await));
                return;
            }
            if let Request::ArtifactGuide { design_system } = *asking {
                let _ = reply.send(to_response(self.artifact_guide(&token, design_system).await));
                return;
            }
            if let Request::DesignSkillUsed { .. } = *asking {
                let answer = match self.run_thread(&token).await {
                    Ok(thread) => crate::design::note_design_skill(&self.data_dir, &thread).map(|()| "noted"),
                    Err(error) => Err(error),
                };
                let _ = reply.send(to_response(answer));
                return;
            }
            if let Request::ArtifactRead { id, version } = *asking {
                let _ = reply.send(to_response(self.artifact_read(&token, &id, version).await));
                return;
            }
            if let Request::PageData { artifact, asked, as_level, .. } = *asking {
                let _ = reply.send(to_response(self.run_page_data(&token, &artifact, asked, as_level).await));
                return;
            }
            if let Request::PageAssets { artifact, asked, .. } = *asking {
                // The agent adds a file to a page it made, as its people do.
                let answer = match self.run_thread(&token).await {
                    Ok(thread) => self.page_assets(&thread, &artifact, asked).await,
                    Err(error) => Err(error),
                };
                let _ = reply.send(to_response(answer));
                return;
            }
            if let Request::Askable { .. }
            | Request::Ask { .. }
            | Request::AskWait { .. }
            | Request::AskStop { .. }
            | Request::AskTake { .. } = &*asking
            {
                // An agent the web UI runs asks for its own thread only.
                match self.run_thread(&token).await.and_then(|thread| self.find_thread(&thread)) {
                    Ok(thread) => self.ask_request(Some(thread), *asking, reply).await,
                    Err(error) => {
                        let _ = reply.send(to_response::<()>(Err(error)));
                    }
                }
                return;
            }
            if let Request::Escalate { call, why, .. } = &*asking {
                // An agent asks for its own thread only.
                match self.run_thread(&token).await.and_then(|thread| self.find_thread(&thread)) {
                    Ok(thread) => self.escalate(thread, call, why, reply).await,
                    Err(error) => {
                        let _ = reply.send(to_response::<()>(Err(error)));
                    }
                }
                return;
            }
            if let Request::Agents { .. } | Request::Message { .. } = &*asking {
                // An agent the web UI runs speaks for its own thread only.
                let answer = match self.run_thread(&token).await.and_then(|thread| self.find_thread(&thread)) {
                    Ok(thread) => match *asking {
                        Request::Message { to, text, .. } => self.message(thread, &to, &text).await,
                        _ => self.agents(thread).await,
                    },
                    Err(error) => Err(error),
                };
                let _ = reply.send(to_response(answer));
                return;
            }
            if let Request::PageAsset { artifact, asset, .. } = *asking {
                let answer = match self.run_thread(&token).await {
                    Ok(thread) => self.page_asset(&thread, &artifact, &asset).await,
                    Err(error) => Err(error),
                };
                let _ = reply.send(to_response(answer));
                return;
            }
            if let Request::RoomAgent { artifact, emit, presence, .. } = *asking {
                // A thread that syncs with a server meets its views in the
                // server's room, so the agent speaks there.
                let remote = match self.run_thread(&token).await {
                    Ok(thread) => {
                        self.find_thread(&thread).ok().and_then(|id| self.remote_for(id).cloned()).map(|remote| (thread, remote))
                    }
                    Err(_) => None,
                };
                if let Some((thread, remote)) = remote {
                    tokio::spawn(async move {
                        let answer = remote
                            .room_agent(&thread, &artifact, emit, presence)
                            .await
                            .map_err(|error| CoreError::Invalid(error.to_string()));
                        let _ = reply.send(to_response(answer));
                    });
                    return;
                }
                let answer = match self.run_thread(&token).await {
                    Ok(thread) => self.room_agent(&thread, &artifact, emit, presence).map(|(deliveries, heard)| {
                        // What the agent said reaches the open views through the web server.
                        let _ = self.bus.send(crate::protocol::BusEvent::Room {
                            deliveries: serde_json::to_value(deliveries).unwrap_or_default(),
                        });
                        heard
                    }),
                    Err(error) => Err(error),
                };
                let _ = reply.send(to_response(answer));
                return;
            }
            if let Request::DocData { artifact, asked, .. } = *asking {
                let writes = !matches!(asked, silt_proto::edited::DocRequest::Read);
                let answer = match self.run_thread(&token).await {
                    Ok(thread) => {
                        let answer = self.doc_data(&thread, &artifact, asked).await;
                        if writes && answer.is_ok() {
                            self.agent_edited(&thread, &artifact);
                        }
                        answer
                    }
                    Err(error) => Err(error),
                };
                let _ = reply.send(to_response(answer));
                return;
            }
            if let Request::SheetData { artifact, asked, .. } = *asking {
                let writes = !matches!(asked, silt_proto::edited::SheetRequest::Read { .. });
                let answer = match self.run_thread(&token).await {
                    Ok(thread) => {
                        let answer = self.sheet_data(&thread, &artifact, asked).await;
                        if writes && answer.is_ok() {
                            self.agent_edited(&thread, &artifact);
                        }
                        answer
                    }
                    Err(error) => Err(error),
                };
                let _ = reply.send(to_response(answer));
                return;
            }
            match *asking {
                Request::PluginTools => {
                    self.plugin_tools(&token, reply).await;
                    return;
                }
                Request::PluginCall { tool, input } => {
                    self.plugin_call(&token, &tool, input, reply).await;
                    return;
                }
                Request::PluginWait { approval } => {
                    self.plugin_wait(&token, approval, reply).await;
                    return;
                }
                _ => {}
            }
            let workspace = match self.scope_of(&token, &asking).await {
                Ok(workspace) => workspace,
                Err(error) => {
                    let _ = reply.send(Response::error(error));
                    return;
                }
            };
            self.scope = Some(workspace);
            Box::pin(self.request(*asking, reply)).await;
            self.scope = None;
            return;
        }
        match self.elsewhere(&request) {
            Some(crate::control::Elsewhere::PassOn(thread, command)) => {
                return answer_later(reply, self.pass_on(thread, command));
            }
            Some(crate::control::Elsewhere::Refuse(why)) => {
                let _ = reply.send(Response::error(why));
                return;
            }
            None => {}
        }
        if let Request::Askable { .. }
        | Request::Ask { .. }
        | Request::AskWait { .. }
        | Request::AskStop { .. }
        | Request::AskTake { .. } = &request
        {
            let caller = match &request {
                Request::Askable { thread } | Request::Ask { thread, .. } | Request::AskWait { thread, .. } => {
                    Some(thread.clone())
                }
                Request::AskStop { thread, .. } | Request::AskTake { thread, .. } => thread.clone(),
                _ => None,
            };
            match caller.map(|caller| self.find_thread(&caller)).transpose() {
                Ok(caller) => self.ask_request(caller, request, reply).await,
                Err(error) => {
                    let _ = reply.send(to_response::<()>(Err(error)));
                }
            }
            return;
        }
        if let Request::Escalate { thread, call, why } = &request {
            match self.find_thread(thread) {
                Ok(thread) => self.escalate(thread, call, why, reply).await,
                Err(error) => {
                    let _ = reply.send(to_response::<()>(Err(error)));
                }
            }
            return;
        }
        let response = match request {
            Request::OnServer { .. } => Response::error("a request names one server at a time"),
            Request::Escalate { .. } => Response::error("an escalation is answered above"),
            Request::EscalationAnswer { thread, id, allow, words } => match self.find_thread(&thread) {
                Ok(thread) => to_response(self.escalation_answer(thread, id, allow, words.as_deref()).await),
                Err(error) => Response::error(error),
            },
            Request::SetJudge { thread, judge } => match self.find_thread(&thread) {
                Ok(thread) => to_response(self.set_judge(thread, judge).await),
                Err(error) => Response::error(error),
            },
            Request::Asks => Response::ok(self.asks_view()),
            Request::Askable { .. }
            | Request::Ask { .. }
            | Request::AskWait { .. }
            | Request::AskStop { .. }
            | Request::AskTake { .. } => Response::error("an ask is answered above"),
            Request::Scoped { .. } => Response::error("a request carries one token"),
            Request::PluginTools | Request::PluginCall { .. } | Request::PluginWait { .. } => {
                Response::error("only an agent's run calls plugins, with its token")
            }
            Request::Plugins => Response::ok(crate::plugins::installed::views(&self.data_dir)),
            Request::PluginRule { id, action, rule, field, pattern } => {
                let matching = field.zip(pattern);
                to_response(crate::plugins::installed::set_rule(&self.data_dir, &id, &action, rule, matching).map(|()| "saved"))
            }
            Request::PluginSet { id, key, value, environment, workspace } => to_response(
                crate::plugins::installed::set_setting(
                    &self.data_dir,
                    &id,
                    &key,
                    &value,
                    environment.as_deref(),
                    workspace.as_deref(),
                )
                .map(|()| "saved"),
            ),
            Request::PluginEnvironment { id, name, patterns } => {
                to_response(crate::plugins::installed::set_environment(&self.data_dir, &id, &name, &patterns).map(|()| "saved"))
            }
            Request::PluginActivity { id } => to_response(self.plugin_activity(&id).await),
            Request::PluginTrust { publisher, trusted } => {
                to_response(crate::plugins::installed::set_trusted(&self.data_dir, &publisher, trusted).map(|()| "saved"))
            }
            Request::PluginTurn { id, workspace, on } => {
                let every: Vec<String> =
                    self.workspaces().workspaces.iter().map(|workspace| workspace.id.as_str().to_owned()).collect();
                to_response(crate::plugins::installed::turn(&self.data_dir, &id, &workspace, on, &every).map(|()| "saved"))
            }
            Request::PluginRemove { name } => {
                to_response(crate::plugins::install::remove(&self.data_dir, &name).map(|()| "removed"))
            }
            Request::Approvals { thread, all } => to_response(self.approvals_view(thread.as_deref(), all).await),
            Request::ApprovalAnswer { id, approve, hash, grant } => to_response(
                self.approval_answer(id, approve, &hash, grant).await.map(|()| if approve { "approved" } else { "rejected" }),
            ),
            Request::BindRunToken { token, thread } => {
                let bound = match self.find_thread(&thread) {
                    Ok(thread) => {
                        self.store.bind_run_token(blake3::hash(token.as_bytes()).as_bytes(), thread).await.map_err(Into::into)
                    }
                    Err(error) => Err(error),
                };
                to_response(bound.map(|()| "bound"))
            }
            Request::RelayDevices { thread, devices } => {
                #[cfg(unix)]
                let relayed = match self.find_thread(&thread) {
                    Ok(thread) => self.relay_devices(thread, &devices).await,
                    Err(error) => Err(error),
                };
                #[cfg(not(unix))]
                let relayed: Result<Vec<crate::sandbox::Relayed>, CoreError> = {
                    let _ = (thread, devices);
                    Err(CoreError::Invalid("Silt relays devices on Linux and macOS".into()))
                };
                to_response(relayed)
            }
            Request::ReleaseDevice { thread, device } => {
                #[cfg(unix)]
                let released = self.find_thread(&thread).and_then(|thread| self.release_device(thread, &device));
                #[cfg(not(unix))]
                let released: Result<(), CoreError> = {
                    let _ = (thread, device);
                    Err(CoreError::Invalid("Silt relays devices on Linux and macOS".into()))
                };
                to_response(released.map(|()| "released"))
            }
            Request::GrantRevoke { id } => to_response(self.grant_revoke(id).await.map(|()| "revoked")),
            Request::FolderRevoke { thread, path } => {
                to_response(self.folder_revoke(&thread, &path).map(|()| "taken back; the agent loses it when its turn ends"))
            }
            Request::Access { thread } => to_response(self.access_view(&thread).await),
            Request::PutArtifact { .. } => Response::error("only an agent's run shows the person something, with its token"),
            Request::ArtifactGuide { .. } => Response::error("only an agent's run asks for its artifact guide, with its token"),
            Request::DesignSystems { clone } => Response::ok(self.design_systems(clone.as_deref())),
            Request::ProjectDesignSystems => Response::ok(self.project_design_systems()),
            Request::DesignCatalog => Response::ok(self.design_catalog()),
            Request::DesignSystem { source, name, clone, thread } => {
                to_response(self.design_system(source, &name, clone.as_deref(), thread.as_deref()))
            }
            Request::DesignAsset { source, name, clone, thread, path } => {
                to_response(self.design_asset(source, &name, clone.as_deref(), thread.as_deref(), &path))
            }
            Request::ThreadDesignSystem { thread } => to_response(self.thread_design(&thread)),
            Request::DesignSkillUsed { thread } => {
                to_response(crate::design::note_design_skill(&self.data_dir, &thread).map(|()| "noted"))
            }
            Request::KeepDesignSystem { thread, name } => to_response(self.keep_design_system(&thread, &name)),
            Request::Themes => {
                self.front.themes().watch();
                Response::ok(crate::theme::catalog(&self.data_dir))
            }
            Request::ThemeDetail { id } => match crate::theme::detail(&self.data_dir, &id) {
                Some(detail) => Response::ok(detail),
                None => Response::error(format!("no theme {id}")),
            },
            Request::SetAppearance { settings } => {
                let saved = crate::theme::set_appearance(&self.data_dir, &settings);
                if saved.is_ok() {
                    let _ = self.bus.send(crate::protocol::BusEvent::Appearance);
                }
                to_response(saved.map(|()| "saved"))
            }
            Request::ThemeFont { id, file } => match crate::theme::font(&self.data_dir, &id, &file) {
                Some((bytes, media_type)) => {
                    use base64::Engine as _;
                    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
                    Response::ok(serde_json::json!({ "media_type": media_type, "data": data }))
                }
                None => Response::error("no such font"),
            },
            Request::ImportTheme { text } => to_response(crate::theme::import(&self.data_dir, &text)),
            Request::DuplicateTheme { from } => to_response(crate::theme::duplicate(&self.data_dir, &from)),
            Request::ThemeCss { light, dark, text } => Response::ok(self.front.themes().css(light, dark, text)),
            Request::Memory => to_response(self.memory_overview().await),
            Request::MemoryOf { clone } => to_response(self.memory_of(clone.as_deref()).await),
            Request::SetMemory { clone, store, file, text } => {
                to_response(self.set_memory(clone.as_deref(), &store, file.as_deref(), &text).map(|()| "saved"))
            }
            Request::ForgetMemory { clone, store, file } => {
                to_response(self.forget_memory(clone.as_deref(), &store, &file).map(|()| "forgotten"))
            }
            Request::MoveMemory { clone, store, file, to } => {
                to_response(self.move_memory(clone.as_deref(), &store, &file, to.as_deref()))
            }
            Request::SetCopilotMemory { clone, on } => to_response(self.set_copilot_memory(&clone, on)),
            Request::SendCopilotMemory => Response::ok(self.send_copilot_memory()),
            Request::MemorySettings => {
                Response::ok(crate::protocol::MemorySettings { share: silt_agents::memory::sharing(&self.data_dir) })
            }
            Request::SetMemorySettings { settings } => to_response(
                silt_agents::memory::set_sharing(&self.data_dir, settings.share)
                    .map(|()| "saved")
                    .map_err(|error| CoreError::Invalid(format!("couldn't save memory.json: {error}"))),
            ),
            Request::NetworkSettings => to_response(crate::network::view(&self.data_dir)),
            Request::SetNetworkSettings { settings } => {
                to_response(crate::network::save(&self.data_dir, settings).map(|()| "saved"))
            }
            Request::ArtifactSettings => Response::ok(crate::design::artifact_settings(&self.data_dir)),
            Request::SetArtifactSettings { settings } => {
                to_response(crate::design::set_artifact_settings(&self.data_dir, settings).map(|()| "saved"))
            }
            Request::PageData { thread, artifact, asked, as_level } => {
                to_response(self.page_data(&thread, &artifact, asked, as_level).await)
            }
            Request::PublishArtifact { thread, artifact, html, base } => {
                to_response(self.publish_artifact(&thread, &artifact, html, base).await)
            }
            Request::PageViewer { thread } => to_response(self.page_viewer(&thread)),
            Request::ArtifactListing => return answer_later(reply, Ok(self.artifact_listing_merged())),
            // The id becomes a directory's name, so it's checked first.
            Request::ArtifactThumbnail { artifact, .. } if artifact.parse::<silt_types::ArtifactId>().is_err() => {
                Response::error("not an artifact id")
            }
            Request::ArtifactThumbnail { thread, artifact } => {
                let kept = self.kept_thumbnail(&thread, &artifact).await;
                let source = self.thumbnail_source(&thread, &artifact).await;
                let events = self.events.clone();
                let dir = self.data_dir.join("thumbnails").join(&artifact);
                return answer_later(
                    reply,
                    Ok(async move {
                        if let Some(jpeg) = kept? {
                            return Ok(serde_json::json!({ "media_type": "image/jpeg", "data": jpeg }));
                        }
                        let Some((page, style, version)) = source? else {
                            return Err(CoreError::Invalid("only an HTML version has a thumbnail".into()));
                        };
                        let jpeg = tokio::task::spawn_blocking(move || crate::thumbnails::render(&page, style.as_deref(), &dir))
                            .await
                            .map_err(|error| CoreError::Invalid(error.to_string()))?
                            .map_err(CoreError::Invalid)?
                            .ok_or_else(|| CoreError::Invalid("no headless browser here to draw one".into()))?;
                        use base64::Engine as _;
                        let encoded = base64::engine::general_purpose::STANDARD.encode(&jpeg);
                        let (kept, _) = tokio::sync::oneshot::channel();
                        let keep = Request::KeepThumbnail { thread, artifact, version, jpeg: encoded.clone() };
                        let _ = events.send(Event::Request(keep, kept));
                        Ok(serde_json::json!({ "media_type": "image/jpeg", "data": encoded }))
                    }),
                );
            }
            Request::KeepThumbnail { thread, artifact, version, jpeg } => {
                use base64::Engine as _;
                match base64::engine::general_purpose::STANDARD.decode(jpeg) {
                    Ok(bytes) => to_response(self.keep_thumbnail(&thread, &artifact, version, bytes).await.map(|()| "kept")),
                    Err(_) => Response::error("not base64"),
                }
            }
            Request::PinArtifact { thread, artifact, pinned } => {
                let full = self.find_thread(&thread).map(|id| id.to_string());
                return answer_later(
                    reply,
                    self.pin_artifact(&thread, &artifact, pinned).and(full).map(|full| self.share_pin(&full, &artifact, pinned)),
                );
            }
            Request::ArchiveArtifact { thread, artifact, archived } => {
                to_response(self.archive_artifact(&thread, &artifact, archived).await.map(|()| "saved"))
            }
            Request::PageAssets { thread, artifact, asked } => to_response(self.page_assets(&thread, &artifact, asked).await),
            Request::DocData { thread, artifact, asked } => to_response(self.doc_data(&thread, &artifact, asked).await),
            Request::SheetData { thread, artifact, asked } => to_response(self.sheet_data(&thread, &artifact, asked).await),
            Request::RoomAgent { .. } => Response::error("only an agent's run speaks in a room, with its token"),
            Request::RoomRoute { thread } => Response::ok(
                self.find_thread(&thread)
                    .ok()
                    .and_then(|thread| self.remote_for(thread))
                    .map(|remote| serde_json::json!({ "url": remote.config.url, "token": remote.config.token })),
            ),
            Request::RoomJoin { key, peer } => to_response(self.room_join(key, peer, false)),
            Request::RoomSend { key, peer, sent } => Response::ok(self.room_send(&key, &peer, sent)),
            Request::RoomLeave { key, peer } => Response::ok(self.room_leave(&key, &peer)),
            Request::PageConnectors => Response::ok(crate::connectors::connectors(&self.data_dir)),
            Request::SetPageConnectors { connectors } => {
                to_response(crate::connectors::set_connectors(&self.data_dir, &connectors).map(|()| "saved"))
            }
            Request::ImportPageConnectors => to_response(self.import_page_connectors()),
            Request::ConnectorTools { name } => return answer_later(reply, self.connector_tools(&name)),
            Request::SetConnectorSecret { name, header, value } => to_response(
                crate::connectors::set_connector_secret(&self.data_dir, &name, &header, value.as_deref()).map(|()| "saved"),
            ),
            Request::PageMcp { thread, artifact, asked } => return answer_later(reply, self.page_mcp(&thread, &artifact, asked)),
            Request::PageFiles { thread, artifact, asked } => to_response(self.page_files(&thread, &artifact, asked)),
            Request::PageAsset { thread, artifact, asset } => to_response(self.page_asset(&thread, &artifact, &asset).await),
            Request::ArtifactFile { thread, id, version, path } => {
                to_response(self.artifact_file(&thread, &id, version, &path).await)
            }
            Request::Sample { thread, artifact, ask, input, images, tools, model } => {
                let asked = crate::sample::Question { input, images, tools, model };
                return answer_later(reply, self.sample(&thread, artifact.as_deref(), ask, asked));
            }
            Request::ArtifactPdf { thread, artifact, html } => {
                let printable = self
                    .find_thread(&thread)
                    .and_then(|thread| {
                        self.edited_artifact(thread, &artifact, "doc")
                            .or_else(|_| self.edited_artifact(thread, &artifact, "slides"))
                    })
                    .and_then(|id| {
                        if html.len() > DOC_PDF_HTML_BYTES {
                            return Err(CoreError::Invalid("the page is too large to print".into()));
                        }
                        Ok(self.data_dir.join("pdf").join(id.to_string()))
                    });
                return answer_later(
                    reply,
                    printable.map(|dir| async move {
                        use base64::Engine as _;
                        let printed = tokio::task::spawn_blocking(move || crate::thumbnails::pdf(&html, &dir))
                            .await
                            .map_err(|error| CoreError::Invalid(error.to_string()))?
                            .map_err(CoreError::Invalid)?
                            .ok_or_else(|| {
                                CoreError::Invalid(
                                    "this computer has no headless browser (Node with Playwright) to print a PDF".into(),
                                )
                            })?;
                        Ok(silt_proto::view::ArtifactContent {
                            media_type: "application/pdf".into(),
                            data: base64::engine::general_purpose::STANDARD.encode(printed),
                        })
                    }),
                );
            }
            Request::SaveEditedVersion { thread, artifact, note } => {
                to_response(self.save_edited_version(&thread, &artifact, note).await)
            }
            Request::SampleToolCall { ask, name, input } => {
                return answer_later(reply, self.sample_tool_call(&ask, name, input));
            }
            Request::SampleToolResult { thread, artifact, ask, call, result } => {
                to_response(self.sample_tool_result(&thread, &artifact, &ask, call, result))
            }
            Request::StopSample { thread, artifact, ask } => to_response(self.stop_sample(&thread, &artifact, &ask)),
            Request::ArtifactGrants { thread, artifact } => match self.find_thread(&thread) {
                Ok(thread) => {
                    let latest = self.version_view(thread, &artifact, None);
                    Response::ok(crate::design::artifact_grants(&self.data_dir, &thread.to_string(), &artifact, latest.as_ref()))
                }
                Err(error) => Response::failure(&error),
            },
            Request::SetArtifactGrant { thread, artifact, capability, state, version } => match self.find_thread(&thread) {
                Ok(thread) => {
                    let declared = self.version_view(thread, &artifact, version);
                    to_response(
                        crate::design::set_artifact_grant(
                            &self.data_dir,
                            &thread.to_string(),
                            &artifact,
                            &capability,
                            state.as_deref(),
                            declared.as_ref(),
                        )
                        .map(|()| "saved"),
                    )
                }
                Err(error) => Response::failure(&error),
            },
            Request::SetProjectDesignSystem { repo, design_system } => {
                to_response(self.set_project_design_system(&repo, design_system.as_deref()))
            }
            Request::ArtifactRead { .. } => Response::error("only an agent's run reads its artifacts back, with its token"),
            Request::ArtifactContent { thread, blob } => to_response(self.artifact_content(&thread, &blob).await),
            Request::BlobSource { thread, blob } => to_response(self.blob_source(&thread, &blob)),
            Request::MayUpload => to_response(Ok::<_, CoreError>(crate::media::uploads_dir(&self.data_dir))),
            Request::ArtifactVersion { thread, id, version } => {
                to_response(self.artifact_version_of(&thread, &id, version).await)
            }
            Request::Ping => Response::ok("pong"),
            Request::Compact => to_response(self.compact().await),
            Request::Evict => to_response(self.evict().await),
            Request::Storage => return answer_later(reply, Ok(self.storage_view())),
            Request::SetStorage { blob_budget_gib } => match crate::storage::set_blob_budget(&self.data_dir, blob_budget_gib) {
                Ok(()) => return answer_later(reply, Ok(self.storage_view())),
                Err(error) => to_response::<()>(Err(error)),
            },
            Request::StorageKept => return answer_later(reply, Ok(self.storage_kept())),
            Request::LargeScans => to_response(self.large_scans_view().await),
            Request::IgnoreLargeScan { thread, dir, place } => to_response(self.ignore_large_scan(&thread, &dir, place).await),
            Request::DismissLargeScan { repo, dir } => to_response(self.dismiss_large_scan(&repo, dir.as_deref()).await),
            Request::WarnAgain { repo, dir } => to_response(self.warn_again(&repo, &dir).await),
            Request::DaemonBuild => {
                self.tell_front();
                Response::ok(self.front.build())
            }
            Request::RestartWhenIdle { exe } => {
                self.front.restart_when_idle(exe);
                Response::ok(())
            }
            Request::AgentHomes => Response::ok(crate::front::agent_homes()),
            Request::LongestEvents { reset } => Response::ok(self.front.longest_events(reset)),
            Request::StartSession { cwd, agent, session_id, isolated, existing, cloud } => {
                let started = self.start_session(&cwd, &agent, session_id.as_deref(), isolated, existing).await;
                let started = match (started, cloud) {
                    (Ok(started), Some(cloud)) => self.mark_cloud(started, &agent, cloud).await,
                    (started, _) => started,
                };
                to_response(started)
            }
            // Wrapped for a server, where its answer can't wait.
            Request::Hook { event, input } => self.hook(&event, input).await,
            Request::ImportCandidates { paths, agent } => to_response(self.import_candidates(&paths, agent.as_deref()).await),
            Request::Import { candidate } => to_response(self.import_session(candidate).await),
            Request::FoundFolders => return answer_later(reply, Ok(self.found_folders())),
            Request::ImportFound { paths } => return self.import_found(paths, reply),
            Request::Send { threads, project, server } => {
                to_response(self.send(&threads, project.as_deref(), server.as_deref()).await)
            }
            Request::EndSession { thread } => match self.find_thread(&thread) {
                Ok(thread) => {
                    let ended = to_response(self.end_session(thread).await);
                    return self.answer_once_recorded(thread, reply, ended).await;
                }
                Err(error) => Response::error(error),
            },
            Request::CloneOf { thread } => to_response(self.find_thread(&thread).and_then(|thread| self.clone_of(thread))),
            Request::Models => {
                let models = self.models.clone();
                return answer_later(reply, Ok(async move { Ok::<_, CoreError>(models.view().await) }));
            }
            Request::ModelPull { source } => to_response(self.models.start_pull(&source)),
            Request::RuntimePull => to_response(self.models.start_runtime_pull()),
            Request::Update { desktop } => {
                // A page opened before the first tick sees that check under way.
                self.updates.check_if_due();
                let updates = self.updates.clone();
                let desktop = desktop.as_deref().and_then(silt_update::Commit::parse);
                return answer_later(reply, Ok(async move { Ok::<_, CoreError>(updates.view(desktop).await) }));
            }
            Request::UpdateCheck => {
                self.updates.start_check();
                to_response(Ok::<_, CoreError>("checking"))
            }
            Request::UpdateStart => to_response(self.updates.start(self.front.exe()).map(|()| "started")),
            Request::UpdateWaiting => to_response(Ok::<_, CoreError>(self.updates.waiting())),
            Request::ModelSearch { query } => {
                let models = self.models.clone();
                return answer_later(reply, Ok(async move { models.search(&query).await }));
            }
            Request::ModelFiles { repo } => {
                let models = self.models.clone();
                return answer_later(reply, Ok(async move { models.files(&repo).await }));
            }
            Request::ThreadErase { thread, confirm } => to_response(self.erase(&thread, confirm).await),
            Request::ModelRemove { model } => {
                let models = self.models.clone();
                return answer_later(reply, Ok(async move { models.remove(&model).await }));
            }
            Request::ChatSettings => to_response(Ok::<_, CoreError>(crate::chats::settings(&self.data_dir))),
            Request::SetChatSettings { settings } => {
                to_response(crate::chats::save_settings(&self.data_dir, &settings).map(|()| "chat settings saved"))
            }
            Request::MakeProject { thread } => to_response(self.make_project(&thread).await),
            Request::Adopt { thread } => match self.find_thread(&thread) {
                Ok(thread) => to_response(self.adopt(thread).await),
                Err(error) => Response::error(error),
            },
            Request::Threads => Response::ok(self.thread_summaries()),
            Request::Show { thread } => to_response(self.find_thread(&thread).map(|thread| self.show(thread))),
            Request::Diff { thread, turn, to_turn, base, files, path, hide_git, hide_others } => {
                let hide = Hide { git: hide_git, others: hide_others };
                let only = Only { files, path: path.as_deref() };
                let turns = TurnRange { turn, to_turn };
                to_response(self.find_thread(&thread).and_then(|thread| self.diff(thread, turns, base.as_deref(), only, hide)))
            }
            Request::DiffStats { thread, turn, to_turn, base, hide_git, hide_others } => {
                let hide = Hide { git: hide_git, others: hide_others };
                let turns = TurnRange { turn, to_turn };
                to_response(
                    self.find_thread(&thread).and_then(|thread| self.diff_stats_kept(thread, turns, base.as_deref(), hide)),
                )
            }
            Request::ThreadSeen { thread, turn, to_turn, base, hide_git, hide_others } => {
                let hide = Hide { git: hide_git, others: hide_others };
                let turns = TurnRange { turn, to_turn };
                to_response(self.find_thread(&thread).and_then(|thread| self.thread_seen(thread, turns, base.as_deref(), hide)))
            }
            Request::MarkThreadSeen { thread, mark } => to_response(self.mark_thread_seen(&thread, mark).await),
            Request::DiffTurns { thread, turn, to_turn, base, files, path, hide_git, hide_others } => {
                let hide = Hide { git: hide_git, others: hide_others };
                let only = Only { files, path: path.as_deref() };
                let turns = TurnRange { turn, to_turn };
                to_response(
                    self.find_thread(&thread).and_then(|thread| self.diff_turns(thread, turns, base.as_deref(), only, hide)),
                )
            }
            Request::Search { query, limit, filters } => {
                to_response(self.search(&query, limit, &filters).await.map(|results| self.scoped_results(results)))
            }
            Request::Reload => {
                self.remotes = remote::load_sign_ins(&self.data_dir).into_iter().map(Remote::new).collect();
                let fresh = redactor(&self.data_dir);
                let secrets = fresh.secrets().to_vec();
                self.redactor = self.redactor.clone().with(secrets.iter().cloned());
                self.learn_secrets(secrets);
                for family in self.syncs.keys().copied().collect::<Vec<_>>() {
                    *self.sync_epochs.entry(family).or_default() += 1;
                }
                self.syncs.clear();
                for family in self.families.ids() {
                    let state = self.store.sync_state(family).await.unwrap_or_default();
                    let sync = ClientSync::new(state.generation, state.pushed, state.pulled, state.last_pulled, state.view);
                    self.replace_sync(family, sync);
                }
                self.drive_sync();
                // The daemon's other side reads who is signed in again too.
                self.store.records_changed();
                Response::ok("reloaded")
            }
            Request::Status => Response::ok(crate::protocol::DaemonStatus {
                server: self.default_remote().map(|remote| remote.config.url.clone()),
                device: self.default_remote().map(|remote| remote.config.device.to_string()),
                servers: self
                    .remotes
                    .iter()
                    .map(|remote| silt_proto::view::SignIn {
                        url: remote.config.url.clone(),
                        user: remote.config.user.clone(),
                        device: remote.config.device.to_string(),
                        name: remote.config.name.clone(),
                        sync_error: self.sync_errors.get(&remote.config.url).cloned(),
                    })
                    .collect(),
                sync_error: self.default_remote().and_then(|remote| self.sync_errors.get(&remote.config.url).cloned()),
                threads: self.threads.len(),
                diverged: self
                    .threads
                    .values()
                    .filter(|thread| self.syncs.get(&thread.family).is_some_and(|sync| sync.diverged().is_some()))
                    .map(|thread| thread.id.to_string())
                    .collect(),
                recovered: self.recoveries.clone(),
                version: silt_update::VERSION.to_owned(),
                recoveries: self.recovered.clone(),
            }),
            Request::Resume { thread, cwd, here, agent } => to_response(self.resume(&thread, &cwd, here, agent.as_deref()).await),
            Request::Fork { thread, cwd, here, agent, private, turn } => {
                to_response(self.fork(&thread, &cwd, here, agent.as_deref(), private, turn).await)
            }
            Request::Pull { thread, cwd } => to_response(self.pull(thread.as_deref(), &cwd).await),
            Request::Revert { thread, cwd, turn } => to_response(self.revert(thread.as_deref(), &cwd, turn).await),
            Request::Unrestorable { thread, cwd, turn } => to_response(self.unrestorable(thread.as_deref(), &cwd, turn)),
            Request::Record { thread, cwd, path } => return self.record(thread.as_deref(), &cwd, &path, reply),
            Request::Recording { thread, path } => to_response(self.recording(&thread, &path)),
            Request::StopRecording { thread, path } => to_response(self.stop_recording(&thread, &path)),
            Request::MrCreate { thread, cwd, title, summary } => {
                to_response(self.mr_create(thread.as_deref(), &cwd, title, summary).await)
            }
            Request::MrList { thread } => to_response(self.mr_list(thread.as_deref())),
            Request::MrShow { mr, hide_git, hide_others } => {
                to_response(self.mr_show(&mr, Hide { git: hide_git, others: hide_others }))
            }
            Request::MrApprove { mr, keep } => to_response(self.mr_approve(&mr, &keep).await),
            Request::MrDecline { mr, reason } => to_response(self.mr_decline(&mr, reason).await),
            Request::MrRequestChanges { mr, reason } => to_response(self.mr_request_changes(&mr, reason).await),
            Request::MrSeen { mr, path, seen } => to_response(self.mark_seen(&mr, &path, seen).await),
            Request::MrGuide { mr, text } => to_response(self.mr_guide(&mr, text).await),
            Request::Turns { thread } => {
                to_response(self.find_thread(&thread).map(|thread| self.kept_turns(thread).as_ref().clone()))
            }
            Request::Unwritten { thread } => to_response(self.find_thread(&thread).map(|thread| self.unwritten(thread))),
            Request::Waiting { thread } => to_response(self.find_thread(&thread).map(|thread| self.waiting_files(thread))),
            Request::FilesBehind { thread } => to_response(self.find_thread(&thread).map(|thread| self.files_behind(thread))),
            Request::Handoff { thread } => to_response(self.find_thread(&thread).map(|thread| self.handoff_view(thread))),
            Request::HandOff { thread } => to_response(self.find_thread(&thread).and_then(|thread| self.start_handoff(thread))),
            Request::StopHandoff { thread } => to_response(self.find_thread(&thread).map(|thread| self.stop_handoff(thread))),
            Request::Commits { thread } => to_response(self.find_thread(&thread).map(|thread| self.commits(thread))),
            Request::FindCommit { commit } => to_response(self.find_commit(&commit)),
            Request::Graph { query } => Response::ok(self.graph(&query)),
            Request::OpenWeb { cwd, once } => {
                if let Some(cwd) = &cwd {
                    self.remember_clone(cwd).await;
                    self.tell_front();
                }
                to_response(self.front.open_web(cwd, once).await)
            }
            Request::HistoryRead { thread, offset, limit, known, cut, tail, before } => {
                let asked = crate::history::PageAsked { offset, limit, known, cut, tail, before };
                match self.find_thread(&thread) {
                    Ok(thread) => {
                        let read = self.deltas_for_page(thread, asked).await;
                        to_response::<_>(Ok(self.history_page(thread, asked, &read)))
                    }
                    Err(error) => Response::error(error),
                }
            }
            Request::HistorySearch { thread, query, limit } => match self.find_thread(&thread) {
                Ok(thread) => to_response(self.history_search(thread, &query, limit).await),
                Err(error) => Response::error(error),
            },
            Request::FileHistory { thread, path } => {
                to_response(self.find_thread(&thread).and_then(|thread| self.file_history(thread, &path)))
            }
            Request::FileAt { thread, query } => match self.find_thread(&thread) {
                Ok(thread) => to_response(self.file_asking(thread, &query).await),
                Err(error) => Response::error(error),
            },
            Request::InFlight { cwd, path, thread } => match self.scope_allows_clone(&cwd) {
                true => {
                    let caller = thread.as_deref().map(|thread| self.find_thread(thread)).transpose();
                    match caller {
                        Ok(caller) => to_response(self.in_flight_anywhere(&cwd, &path, caller).await),
                        Err(error) => to_response::<()>(Err(error)),
                    }
                }
                false => Response::ok(Vec::<crate::protocol::InFlight>::new()),
            },
            Request::Agents { thread } => match self.find_thread(&thread) {
                Ok(thread) => to_response(self.agents(thread).await),
                Err(error) => to_response::<()>(Err(error)),
            },
            Request::Message { from, to, text } => match self.find_thread(&from) {
                Ok(from) => to_response(self.message(from, &to, &text).await),
                Err(error) => to_response::<()>(Err(error)),
            },
            Request::Blame { cwd, path } => to_response(self.blame(&cwd, &path)),
            Request::Comment { thread, on, text, cwd } => to_response(self.add_comment(&thread, on, text, &cwd).await),
            Request::Comments { thread, base, hide_git, hide_others, cwd } => {
                let hide = Hide { git: hide_git, others: hide_others };
                to_response(self.list_comments(&thread, base.as_deref(), hide, &cwd).await)
            }
            Request::AnchorLines { thread, on, cwd } => to_response(self.anchor_lines(&thread, on, &cwd).await),
            Request::PlaceAnchors { thread, place, cwd } => to_response(self.place_anchors(&thread, place, &cwd).await),
            Request::CommentsSent { thread, comments, cwd } => to_response(self.comments_sent(&thread, &comments, &cwd).await),
            Request::ResolveComment { thread, comment, cwd } => to_response(self.resolve_comment(&thread, &comment, &cwd).await),
            Request::Reply { thread, comment, text, cwd } => to_response(self.reply(&thread, &comment, text, &cwd).await),
            Request::SetVisibility { cwd, thread, visibility } => {
                to_response(self.set_visibility(&cwd, thread.as_deref(), visibility).await)
            }
            Request::Inbox { all } => return answer_later(reply, self.inbox(all)),
            Request::InboxRead { read } => return answer_later(reply, self.inbox_read(read)),
            Request::ThreadDelete { thread } => to_response(self.thread_lifecycle(&thread, Lifecycle::Delete).await),
            Request::ThreadRestore { thread } => to_response(self.thread_lifecycle(&thread, Lifecycle::Restore).await),
            Request::ThreadPurge { thread } => to_response(self.thread_lifecycle(&thread, Lifecycle::Purge).await),
            Request::Trash => Response::ok(self.trash()),
            Request::ThreadShare { thread, user, remove } => to_response(self.share(&thread, &user, remove).await),
            Request::Replica { thread, after } => to_response(self.replica_deltas(&thread, after).await),
            Request::GitText { thread, oid } => to_response(self.git_text(&thread, &oid)),
            Request::BrowserDeltas { thread, deltas } => to_response(self.receive_from_browser(&thread, &deltas).await),
            Request::Live { thread } => to_response(self.live_state(&thread)),
            Request::Presence { thread, file, line, draft, leaving } => {
                return answer_later(reply, self.presence(&thread, file, line, draft, leaving));
            }
            Request::AcpAgents => Response::ok(self.acp_agents()),
            Request::AgentUsage { agent, thread, refresh } => {
                // A thread's folder may be in a workspace whose agents sign in apart; a thread not here asks as this machine.
                let cwd = thread.and_then(|thread| self.find_thread(&thread).and_then(|thread| self.clone_of(thread)).ok());
                let usage = self.usage.clone();
                let off = crate::network::allowed(&self.data_dir).no_plan_usage();
                return answer_later(reply, Ok(async move { usage.of(&agent, cwd.as_deref(), off, refresh).await }));
            }
            Request::AcpStart { thread, clone, agent, options } => {
                to_response(self.acp_start(thread.as_deref(), clone.as_deref(), &agent, options).await)
            }
            Request::DesignStart(start) => to_response(self.design_start(start).await),
            Request::Branches { clone } => to_response(self.branches(&clone)),
            Request::CloudStart { clone, task } => return answer_later(reply, self.cloud_start(&clone, &task)),
            Request::CloudLaunched { launch } => {
                self.cloud_launched(launch);
                Response::ok(())
            }
            Request::CloudLaunches => Response::ok(self.cloud_launches()),
            Request::CloudSend { thread, text } => return answer_later(reply, self.cloud_send(&thread, &text)),
            Request::Projects => return answer_later(reply, Ok(self.projects())),
            Request::Orgs => return answer_later(reply, self.orgs()),
            Request::Devices => return answer_later(reply, self.devices()),
            Request::PairPhone => return answer_later(reply, self.pair_phone()),
            Request::LanStatus => Response::ok(self.lan.view()),
            Request::LanTurn { on } => match self.lan_turn(on).await {
                Ok(()) => Response::ok(self.lan.view()),
                Err(error) => Response::error(error),
            },
            Request::LanPair { capabilities } => match self.lan.pair(capabilities) {
                Ok(view) => Response::ok(view),
                Err(error) => Response::Error { message: error },
            },
            Request::LanAnswer { ask, allow } => match self.lan.answer(&ask, allow) {
                Ok(view) => Response::ok(view),
                Err(error) => Response::Error { message: error },
            },
            Request::LanPhoneChange { phone, name, capabilities } => match self.lan.change(&phone, name, capabilities) {
                Ok(view) => Response::ok(view),
                Err(error) => Response::Error { message: error },
            },
            Request::LanPhoneRevoke { phone } => match self.lan.revoke(&phone) {
                Ok(view) => Response::ok(view),
                Err(error) => Response::Error { message: error },
            },
            Request::LanForget => match self.lan_forget().await {
                Ok(()) => Response::ok(self.lan.view()),
                Err(error) => Response::error(error),
            },
            Request::LanPush { phone, subscription } => match self.lan.subscribe(&phone, subscription) {
                Ok(()) => Response::ok("saved"),
                Err(error) => Response::Error { message: error },
            },
            Request::ThreadLinks { thread } => return answer_later(reply, self.thread_links(&thread, None, None)),
            Request::ThreadLink { thread, link } => return answer_later(reply, self.thread_links(&thread, Some(link), None)),
            Request::ThreadLinkRevoke { thread, link } => {
                return answer_later(reply, self.thread_links(&thread, None, Some(link)));
            }
            Request::NotificationSettings => return answer_later(reply, self.notification_settings(None)),
            Request::NotificationSetting { setting } => return answer_later(reply, self.notification_settings(Some(setting))),
            Request::DeviceChange { id, change } => return answer_later(reply, self.device_change(id, change)),
            Request::DeviceRevoke { id } => return answer_later(reply, self.device_revoke(id)),
            Request::OrgChange { change } => return answer_later(reply, self.org_change(change)),
            Request::ThreadState { thread, change } => to_response(self.change_thread_state(&thread, change).await),
            Request::AddClone { path } => to_response(self.add_clone(&path).await),
            Request::NewProject { path } => to_response(self.new_project(&path).await),
            Request::Subfolders { dir } => return answer_later(reply, Ok(crate::projects::subfolders(dir))),
            Request::CloneProject { url, path } => return answer_later(reply, self.clone_project(&url, &path)),
            Request::ProjectHome { repo, home } => to_response(self.set_project_home(&repo, &home).await),
            Request::RecordLimit { repo } => to_response(Ok::<_, CoreError>(self.record_limit_view(repo.as_deref()))),
            Request::SetRecordLimit(set) => to_response(match (set.repo, set.workspace) {
                (Some(repo), _) => self.set_project_record_limit(&repo, set.mib),
                (None, Some(workspace)) => self.set_workspace_record_limit(&workspace, set.mib),
                (None, None) => Err(CoreError::Invalid("say which project or workspace".into())),
            }),
            Request::Workspaces => to_response(Ok::<_, CoreError>(self.workspaces_view())),
            Request::RunRules { thread, cwd, agent, args } => {
                to_response(self.run_rules_here(thread.as_deref(), cwd.as_deref(), &agent, &args).await)
            }
            Request::SetWorkspaces { workspaces } => to_response(self.set_workspaces(workspaces).map(|()| "workspaces saved")),
            Request::AssignProject { repo, workspace } => match workspace.map(silt_workspace::WorkspaceId::new).transpose() {
                Ok(workspace) => to_response(self.assign_project(&repo, workspace).await),
                Err(error) => Response::error(error),
            },
            Request::AcpPrompt { thread, text, plan, attachments } => match crate::acp::decode(attachments, &self.data_dir) {
                Ok(attachments) => to_response(self.acp_prompt_with(&thread, &text, plan, attachments).await),
                Err(error) => Response::error(error),
            },
            Request::AcpMode { thread, mode } => match self.find_thread(&thread) {
                Ok(thread) => to_response(self.set_mode(thread, &mode).await),
                Err(error) => Response::error(error),
            },
            Request::AcpSetting { thread, id, value } => match self.find_thread(&thread) {
                Ok(thread) => to_response(self.set_setting(thread, id, value).await),
                Err(error) => Response::error(error),
            },
            Request::AgentPreset { thread, preset } => match self.find_thread(&thread) {
                Ok(thread) => to_response(self.set_preset(thread, preset).await),
                Err(error) => Response::error(error),
            },
            Request::AgentSandbox { thread, sandbox } => match self.find_thread(&thread) {
                Ok(thread) => to_response(self.set_sandbox(thread, sandbox).await),
                Err(error) => Response::error(error),
            },
            Request::AcpSteer { thread, text, attachments } => {
                let steer = match (self.find_thread(&thread), crate::acp::decode(attachments, &self.data_dir)) {
                    (Ok(thread), Ok(files)) => self.acp_steer(thread, &text, files).await,
                    (Err(error), _) | (_, Err(error)) => Err(error),
                };
                to_response(steer)
            }
            Request::Queue { thread } => match self.find_thread(&thread) {
                Ok(thread) => to_response(self.queue(thread).await),
                Err(error) => Response::error(error),
            },
            Request::QueueAdd { thread, text } => match self.find_thread(&thread) {
                Ok(thread) => to_response(self.enqueue(thread, &text, false).await),
                Err(error) => Response::error(error),
            },
            Request::QueueEdit { thread, id, text } => match self.find_thread(&thread) {
                Ok(thread) => to_response(self.queue_edit(thread, id, &text).await),
                Err(error) => Response::error(error),
            },
            Request::QueueMove { thread, id, to } => match self.find_thread(&thread) {
                Ok(thread) => to_response(self.queue_move(thread, id, to).await),
                Err(error) => Response::error(error),
            },
            Request::QueueRemove { thread, id } => match self.find_thread(&thread) {
                Ok(thread) => to_response(self.queue_remove(thread, id).await),
                Err(error) => Response::error(error),
            },
            Request::QueueSend { thread, id } => match self.find_thread(&thread) {
                Ok(thread) => to_response(self.queue_send(thread, id).await),
                Err(error) => Response::error(error),
            },
            Request::AcpCancel { thread } => to_response(self.acp_command(&thread, silt_acp::Command::Cancel).await),
            Request::AcpInterrupt { thread } => to_response(self.acp_command(&thread, silt_acp::Command::Interrupt).await),
            Request::AcpStopTask { thread, call } => to_response(self.stop_task(&thread, &call).await),
            Request::AcpAnswer { thread, id, option } => {
                to_response(self.acp_command(&thread, silt_acp::Command::Answer { id, option }).await)
            }
            Request::AcpReply { thread, id, answers } => to_response(self.acp_reply(&thread, id, answers).await),
            Request::AcpStop { thread } => to_response(self.acp_command(&thread, silt_acp::Command::Stop).await),
            Request::AcpSignIn { thread, method } => to_response(self.acp_sign_in(&thread, &method).await),
            Request::AcpSignInCode { thread, code } => to_response(self.acp_sign_in_code(&thread, &code).await),
            Request::AcpSignInCancel { thread } => to_response(self.acp_sign_in_cancel(&thread).await),
            Request::Shutdown => Response::ok("shutting down"),
        };
        self.answer(reply, response);
    }

    /// Answers whoever asked, once what this side publishes for the other
    /// is current: an agent goes on as soon as it's answered, and what it
    /// then changes is credited from how its sessions stand, and read
    /// ahead of an edit while a first scan still runs (ADR 0169).
    pub(crate) fn answer(&self, reply: oneshot::Sender<Response>, response: Response) {
        self.tell_other_side();
        let _ = reply.send(response);
    }

    pub async fn changed(&mut self, checkout: CheckoutId, paths: Vec<PathBuf>, noticed: Instant, settled: bool) {
        if self
            .checkouts
            .get(&checkout)
            .is_some_and(|checkout| self.recorded_elsewhere(checkout.record.thread) || self.left_alone(&checkout.record))
        {
            return;
        }
        if !settled && self.marks_from_transcripts(checkout) {
            self.settle_changes(checkout, paths, noticed);
            return;
        }
        // The agent's side reads transcripts; with two sides it's nudged to,
        // and has told how its sessions stand.
        self.send_agent(move |agents| Box::pin(agents.tail_marked_sessions(checkout))).await;
        // What the marks just read asked of the checkout comes before what
        // the watcher heard, as it was theirs.
        if let Err(error) = self.work_through_files().await {
            warn!(%error, %checkout, "could not record what a tool or a turn changed");
        }
        if self.awaits_tool_marks(checkout, noticed) {
            self.settle_changes(checkout, paths, noticed);
            return;
        }
        self.change_noticed = Some(noticed);
        if let Err(error) = self.ingest_changes(checkout, paths).await {
            warn!(%error, %checkout, "could not record changes");
        }
        self.change_noticed = None;
    }

    /// [`Self::ingest_paths`] for what a watcher heard. Files as recorded
    /// but changed too recently to trust that are left for one look once
    /// they've settled, rather than read now: right after a clone, the
    /// rescan that follows registering a new thread's watches would read
    /// every file again.
    pub(crate) async fn ingest_changes(&mut self, checkout_id: CheckoutId, paths: Vec<PathBuf>) -> Result<(), CoreError> {
        self.files_side()?;
        let mut changes = self.list_changes(checkout_id, paths.clone()).await?;
        if self.queues(checkout_id, &changes) {
            self.leave_unsettled(checkout_id, paths, &mut changes.worklist, &changes.unsettled);
            self.leave_to_first_capture(checkout_id, &mut changes.worklist);
            return self.queue_change(checkout_id, changes);
        }
        let mut planned = self.plan_listed(checkout_id, changes).await?;
        self.leave_unsettled(checkout_id, paths, &mut planned.worklist, &planned.unsettled);
        self.leave_to_first_capture(checkout_id, &mut planned.worklist);
        self.ingest_planned(checkout_id, planned).await
    }

    /// Leaves out of `worklist` the files `unsettled` holds, for one look
    /// at all of `paths` once they've settled.
    fn leave_unsettled(
        &mut self,
        checkout_id: CheckoutId,
        paths: Vec<PathBuf>,
        worklist: &mut Vec<String>,
        unsettled: &HashSet<String>,
    ) {
        if unsettled.is_empty() || self.settling.remove(&checkout_id) {
            return;
        }
        let before = worklist.len();
        worklist.retain(|path| !unsettled.contains(path));
        if worklist.len() < before {
            self.settling.insert(checkout_id);
            let events = self.events.clone();
            let wait = Duration::from_millis(SETTLE_MS.unsigned_abs()) + RENAME_WAIT / 2;
            tokio::spawn(async move {
                tokio::time::sleep(wait).await;
                let _ = events.send(Event::Changed { checkout: checkout_id, paths, noticed: Instant::now(), settled: false });
            });
        }
    }

    pub async fn tick(&mut self) {
        if self.is_agents() {
            self.tick_agents().await;
        }
        if self.is_files() {
            self.tick_files().await;
        }
        self.keep_memory().await;
    }

    /// What the files' side does each tick: git's new commits, the blobs
    /// its writes wait for, and checkouts that can't be watched.
    async fn tick_files(&mut self) {
        if self.resident {
            self.drive_memory_threads().await;
        }
        if self.side.is_some() {
            // With one side, the agent's side's tick does these.
            self.drive_blob_fetches();
            self.drive_notes_settings();
        }
        if let Err(error) = self.check_commits().await {
            warn!(%error, "could not record new commits");
        }
        let watched: Vec<CheckoutId> = self
            .checkouts
            .values()
            .filter(|checkout| !self.left_alone(&checkout.record) && !self.recorded_elsewhere(checkout.record.thread))
            .map(|checkout| checkout.record.id)
            .collect();
        let now = Instant::now();
        for id in watched {
            let Some(checkout) = self.checkouts.get_mut(&id) else {
                continue;
            };
            if checkout._watched.as_mut().is_some_and(|watched| watched.rescan_due(now)) {
                let _ = self.events.send(Event::Changed {
                    checkout: id,
                    paths: vec![checkout.record.path.clone()],
                    noticed: now,
                    settled: false,
                });
            }
        }
    }

    /// What the agent's side does each tick: syncing, and reading what
    /// agents wrote.
    async fn tick_agents(&mut self) {
        self.drive_sync();
        self.lan.tick();
        if self.resident {
            self.drive_copilot_memory();
            self.updates.check_if_due();
            crate::plugins::updates::check_if_due(&self.data_dir);
        }
        self.drive_notes_settings();
        if self.resident {
            self.drive_control().await;
        }
        self.end_quiet_own_turns().await;
        self.notice_ended_background().await;
        self.poll_sessions();
        let ids: Vec<String> = self
            .sessions
            .iter()
            .filter(|session| {
                (session.live || sessions::transcript_grew(session)) && !self.recorded_elsewhere(session.record.thread)
            })
            .map(|session| session.record.session_id.clone())
            .collect();
        for id in ids {
            if let Err(error) = self.tail_session(&id).await {
                warn!(%error, session = id, "could not read the session transcript");
            }
        }
    }

    /// Whether nothing needs the tick soon: no agent running or awaited, no
    /// backlog draining and no server whose long polls the tick keeps going.
    pub(crate) fn idle(&self) -> bool {
        self.remotes.is_empty()
            && self.pending.is_empty()
            && self.acp.is_empty()
            && self.draining.is_empty()
            && !self.sessions.iter().any(|session| session.live)
    }

    /// Whether the person's own clone is theirs again: its thread's agent
    /// has finished, so what they do in it now is no part of the thread
    /// until an agent works there again, when
    /// [`Self::take_in_what_changed_meanwhile`] takes it in.
    /// A managed checkout is the thread's alone, so it's always recorded.
    pub(crate) fn left_alone(&self, checkout: &CheckoutRecord) -> bool {
        !checkout.managed && !self.agent_at_work(checkout.thread) && !self.is_memory_thread(checkout.thread)
    }

    /// Whether `thread` holds a person's memory, whose folder records
    /// whoever changes it, agent or not (ADR 0137).
    pub(crate) fn is_memory_thread(&self, thread: ThreadId) -> bool {
        self.threads.get(&thread).is_some_and(|record| silt_types::is_memory(&record.repo))
    }

    /// Whether an agent works in the thread: running, starting, or awaited.
    pub(crate) fn agent_at_work(&self, thread: ThreadId) -> bool {
        if self.side == Some(crate::log_hub::Side::Files) {
            return self.told.now().at_work.contains(&thread);
        }
        self.running(thread).is_ok()
            || self.pending.iter().any(|pending| pending.thread == thread)
            || self.sessions.iter().any(|session| session.record.thread == thread && session.live)
    }

    /// [`Self::agent_at_work`], or a wrapper records the thread on its own,
    /// which a process other than that wrapper sees only by its lock.
    pub(crate) fn agent_at_work_anywhere(&self, thread: ThreadId) -> bool {
        self.agent_at_work(thread) || crate::capture_lock::RecordingLock::held(&self.data_dir, thread)
    }

    /// The other checkouts at `checkout`'s path whose threads' agents work
    /// there too, so an edit found through `checkout` is theirs to take in
    /// as well (ADR 0089).
    pub(crate) fn sharing(&self, checkout: CheckoutId) -> Vec<CheckoutId> {
        let Some(held) = self.checkouts.get(&checkout) else {
            return Vec::new();
        };
        self.rows_at(&held.record.path)
            .filter(|id| *id != checkout)
            .filter(|id| self.checkouts.get(id).is_some_and(|other| self.agent_at_work_anywhere(other.record.thread)))
            .collect()
    }

    /// Records what changed in a clone left alone while no agent worked in
    /// it, as the person's, before an agent starts there and its edits begin.
    pub(crate) async fn take_in_what_changed_meanwhile(&mut self, checkout: CheckoutId) -> Result<(), CoreError> {
        match self.checkouts.get(&checkout) {
            // The agent's side of a daemon asks, with the person as who made
            // them settled now, and goes on (ADR 0169).
            Some(held) if self.left_alone(&held.record) && self.side == Some(crate::log_hub::Side::Agent) => {
                self.scan_ended_here(checkout).await
            }
            Some(held) if self.left_alone(&held.record) => self.rescan(checkout).await,
            _ => Ok(()),
        }
    }

    /// Whether a wrapper records the thread on its own, so its changes and
    /// transcripts are left to it.
    fn recorded_elsewhere(&self, thread: ThreadId) -> bool {
        !self.adopted.contains(&thread) && crate::capture_lock::RecordingLock::held(&self.data_dir, thread)
    }

    pub(crate) fn start_checkout(
        &mut self,
        record: CheckoutRecord,
        entries: BTreeMap<String, DiskEntry>,
    ) -> Result<(), CoreError> {
        let (id, path) = (record.id, record.path.clone());
        self.hold_checkout(record, entries)?;
        // Only the side that records a checkout watches it.
        if !self.resident || !self.is_files() {
            return Ok(());
        }
        let events = self.events.clone();
        let watched = self.watchers.watch(&path, move |paths| {
            let _ = events.send(Event::Changed { checkout: id, paths, noticed: Instant::now(), settled: false });
        });
        self.checkouts.get_mut(&id).expect("just held")._watched = Some(watched);
        Ok(())
    }

    /// Takes on a checkout without watching it, as a hook capturing on its
    /// own does: it compares the disk when the hook runs.
    pub(crate) fn hold_checkout(
        &mut self,
        record: CheckoutRecord,
        entries: BTreeMap<String, DiskEntry>,
    ) -> Result<(), CoreError> {
        let family = self
            .threads
            .get(&record.thread)
            .map(|thread| thread.family)
            .ok_or_else(|| CoreError::Invalid("checkout of an unknown thread".into()))?;
        let repo = Repo::discover(&record.path)?;
        // A daemon compares its checkouts again and again.
        if self.resident {
            repo.keep_walks();
        }
        let bridge = Bridge::new(record.actor, record.thread, entries);
        self.checkouts.insert(record.id, Checkout { record, family, repo, bridge, _watched: None });
        Ok(())
    }

    pub(crate) async fn rescan(&mut self, checkout: CheckoutId) -> Result<(), CoreError> {
        let root = self.checkout(checkout)?.record.path.clone();
        self.ingest_paths(checkout, vec![root]).await?;
        self.note_git_since(checkout).await
    }

    /// When git moved the checkout's refs since its thread last looked,
    /// other than by a commit, the edits recorded as the person's since
    /// then are git's, as a `git pull` run by hand between turns makes
    /// (ADR 0069). A tool call that ran git is the tool's (`note_git`).
    pub(crate) async fn note_git_since(&mut self, checkout_id: CheckoutId) -> Result<(), CoreError> {
        let checkout = self.checkout(checkout_id)?;
        let (family_id, thread, now) = (checkout.family, checkout.record.thread, checkout.repo.git_state());
        let Some(family) = self.families.get(&family_id) else {
            return Ok(());
        };
        let head = family.thread_head(thread);
        let looked = self.store.checkout_git_state(checkout_id, thread).await?;
        self.store.put_checkout_git_state(checkout_id, thread, &now.to_string(), &head.to_string()).await?;
        let Some((state, since)) = looked else {
            return Ok(());
        };
        let (Ok(state), Ok(since)) = (state.parse::<silt_git::GitState>(), since.parse::<Frontier>()) else {
            return Ok(());
        };
        if !self.checkout(checkout_id)?.repo.rewritten_since(&state) {
            return Ok(());
        }
        let family = &self.families[&family_id];
        let spans = silt_log::GitMade::persons_edits_since(family.log(), thread, &family.graph().version_vector(&since));
        if spans.is_empty() {
            return Ok(());
        }
        let head = family.thread_head(thread);
        self.append_files_op(family_id, thread, head, Op::Git(GitOp::Made { spans })).await?;
        Ok(())
    }

    /// Records changes under `paths` (absolute; directories are scanned).
    /// A change still queued is recorded first, as callers rely on all
    /// that's on disk being recorded once this returns.
    pub(crate) async fn ingest_paths(&mut self, checkout_id: CheckoutId, paths: Vec<PathBuf>) -> Result<(), CoreError> {
        self.files_side()?;
        self.finish_large_change(checkout_id).await;
        let mut planned = self.plan_ingest(checkout_id, paths).await?;
        self.leave_to_first_capture(checkout_id, &mut planned.worklist);
        self.ingest_planned(checkout_id, planned).await
    }

    /// [`Self::rescan`] after a tool or a turn ended, which nothing waits
    /// on: a change too large to record in one turn of the core is queued
    /// (#579), as who made it is known now.
    pub(crate) async fn rescan_ended(&mut self, checkout: CheckoutId) -> Result<(), CoreError> {
        self.files_side()?;
        let root = self.checkout(checkout)?.record.path.clone();
        let mut changes = self.list_changes(checkout, vec![root]).await?;
        if self.queues(checkout, &changes) {
            self.leave_to_first_capture(checkout, &mut changes.worklist);
            return self.queue_change(checkout, changes);
        }
        let mut planned = self.plan_listed(checkout, changes).await?;
        self.leave_to_first_capture(checkout, &mut planned.worklist);
        self.ingest_planned(checkout, planned).await?;
        self.note_git_since(checkout).await
    }

    /// What [`Self::ingest_paths`] must read under `paths`, found without
    /// reading any file but those moved.
    pub(crate) async fn plan_ingest(&mut self, checkout_id: CheckoutId, paths: Vec<PathBuf>) -> Result<Planned, CoreError> {
        let changes = self.list_changes(checkout_id, paths).await?;
        self.plan_listed(checkout_id, changes).await
    }

    /// [`Self::plan_ingest`] of what [`Self::list_changes`] found: moves
    /// recorded, and the rest tallied for the large scan warning.
    pub(crate) async fn plan_listed(&mut self, checkout_id: CheckoutId, changes: Changes) -> Result<Planned, CoreError> {
        let Changes { mut worklist, listed, ignores_changed, unsettled, new_sizes } = changes;
        let moved: HashSet<String> = self.ingest_renames(checkout_id, &worklist, &listed).await?.into_iter().collect();
        worklist.retain(|candidate| !moved.contains(candidate));
        self.tally_scan(checkout_id, &worklist, &new_sizes).await?;
        Ok(Planned { worklist, ignores_changed, unsettled })
    }

    /// The files under `paths` that may have changed, found by their stat
    /// alone.
    pub(crate) async fn list_changes(&mut self, checkout_id: CheckoutId, paths: Vec<PathBuf>) -> Result<Changes, CoreError> {
        let limit = self.checkout_record_limit(checkout_id).await?;
        let checkout = self.checkout(checkout_id)?;
        let root = checkout.record.path.clone();
        if paths.iter().any(|path| path.file_name() == Some(".gitattributes".as_ref())) {
            checkout.repo.attributes_changed();
        }
        let mut probes = Vec::new();
        for path in paths {
            let Ok(relative) = path.strip_prefix(&root) else {
                continue;
            };
            let relative = relative.to_string_lossy().replace('\\', "/");
            // Before any look at it: Windows holds a look at a file being
            // written up while it scans it.
            if !relative.is_empty()
                && (disk::is_internal(&relative)
                    || self.writing.holds_back(checkout_id, &relative)
                    || self.recording_holds_back(checkout_id, &relative))
            {
                continue;
            }
            probes.push(if path.is_dir() {
                let files = self.files_under(checkout_id, &relative).await?;
                if relative.is_empty() { Probe::Root(files) } else { Probe::Dir(files) }
            } else if relative.is_empty() {
                continue;
            } else if path.exists() {
                Probe::File(relative)
            } else {
                Probe::Gone(relative)
            });
        }
        let whole = probes.iter().any(|probe| matches!(probe, Probe::Root(_)));
        let unchanged = self.listed_unchanged.take_if(|(listed, _)| *listed == checkout_id && whole).map(|(_, paths)| paths);
        let checkout = self.checkout(checkout_id)?;
        let view = self.families.get(&checkout.family).filter(|_| whole).map(|family| family.thread_view(checkout.record.thread));
        let family_paths = view.as_ref().map(ThreadView::paths).unwrap_or_default();
        let modes_count = checkout.repo.tracks_file_mode();
        let is_dir = |path: &str| {
            let kind = view.as_ref().zip(family_paths.get(path)).and_then(|(view, inode)| view.tree().kind(*inode));
            kind == Some(silt_crdt::InodeKind::Dir)
        };
        let (entries, now) = (checkout.bridge.entries(), now_ms());
        // Left unread under a limit raised since, so read now (ADR 0146).
        // Asking the family loads the file's state, and most unread entries
        // are files listed as matching their import, so only those that
        // were ever over a limit are asked about.
        let newly_under: HashSet<&str> = self
            .families
            .get(&checkout.family)
            .map(|family| {
                entries
                    .iter()
                    .filter(|(_, entry)| entry.hash.is_none() && RecordLimit::MIN.exceeded_by(entry.size))
                    .filter(|(_, entry)| !limit.exceeded_by(entry.size) && family.is_unrecorded(entry.inode))
                    .map(|(path, _)| path.as_str())
                    .collect()
            })
            .unwrap_or_default();
        // A file of the same size, modification time and mode as recorded is
        // unchanged, as `ingest_files` would find; left out here, by the stat
        // git's listing took, so comparing a whole checkout doesn't take each
        // file in turn. Only a match is trusted, to leave a file out.
        let mut recorded = Recorded::new(entries);
        let mut unsettled = HashSet::new();
        let mut new_sizes: HashMap<String, u64> = HashMap::new();
        let maybe_changed = |file: &ListedFile| {
            if newly_under.contains(file.path.as_str()) {
                return true;
            }
            if unchanged.as_ref().is_some_and(|unchanged| unchanged.contains(&file.path)) {
                return false;
            }
            match (recorded.get(&file.path), file.stat) {
                (Some(entry), Some(stat))
                    if entry.size == stat.size
                        && entry.mtime_ns == stat.mtime_ns
                        && (entry.executable == file.executable || !modes_count) =>
                {
                    let recent = !settled(stat.mtime_ns, now);
                    if recent {
                        unsettled.insert(file.path.clone());
                    }
                    recent
                }
                (None, Some(stat)) => {
                    new_sizes.insert(file.path.clone(), stat.size);
                    true
                }
                _ => true,
            }
        };
        let thread_paths = family_paths.keys().map(String::as_str);
        let Candidates { paths, listed } = candidates(probes, entries.keys(), thread_paths, is_dir, maybe_changed);
        let Sorted { paths: worklist, mut ignored } = self.sorted(checkout_id, paths, &listed)?;
        // Most ignored paths, such as a build's output, were never the thread's.
        let entries = self.checkout(checkout_id)?.bridge.entries();
        ignored.retain(|path| entries.contains_key(path) || family_paths.contains_key(path));
        self.forget_ignored(checkout_id, ignored).await?;
        // What a changed `.gitignore` now ignores may be anywhere, and only a
        // rescan of the whole checkout asks about each recorded file.
        let ignores_changed = !whole && worklist.iter().any(|path| path.rsplit('/').next() == Some(".gitignore"));
        if worklist.iter().any(|path| path.rsplit('/').next() == Some(".gitattributes")) {
            self.checkout(checkout_id)?.repo.attributes_changed();
        }
        Ok(Changes { worklist, listed, ignores_changed, unsettled, new_sizes })
    }

    /// Reads and records what [`Self::plan_ingest`] found.
    pub(crate) async fn ingest_planned(&mut self, checkout_id: CheckoutId, planned: Planned) -> Result<(), CoreError> {
        let Planned { mut worklist, ignores_changed, .. } = planned;
        let mut rounds = 0;
        while !worklist.is_empty() && rounds < 8 {
            rounds += 1;
            let retry = self.ingest_files(checkout_id, std::mem::take(&mut worklist)).await;
            worklist = self.trackable(checkout_id, retry, &HashSet::new())?;
        }
        if ignores_changed {
            Box::pin(self.rescan(checkout_id)).await?;
        }
        Ok(())
    }

    /// Records each vanished file whose exact bytes reappeared at a new path
    /// as a move: in the same batch, or in one soon after, as a busy watcher
    /// may report the two halves of a rename apart. Returns the paths it
    /// handled, a vanished file still waiting for its other half among them.
    /// `listed` are files git just listed, so they are there.
    async fn ingest_renames(
        &mut self,
        checkout_id: CheckoutId,
        paths: &[String],
        listed: &HashSet<String>,
    ) -> Result<Vec<String>, CoreError> {
        let (mut vanished, _) = self.vanished_among(checkout_id, paths, listed)?;
        let moves = self.match_moves(checkout_id, paths, &mut vanished).await?;
        let mut handled: Vec<String> = moves.iter().flat_map(|moved| [moved.from.clone(), moved.to.clone()]).collect();
        let instead = self.record_moves(checkout_id, moves).await?;
        handled.retain(|path| !instead.contains(path));
        if self.resident {
            let root = self.checkout(checkout_id)?.record.path.clone();
            handled.extend(self.wait_for_renames(checkout_id, &root, vanished.into_iter()));
        }
        Ok(handled)
    }

    /// Splits `paths` into the recorded files gone from disk, by content,
    /// and the rest. `listed` are files git just listed, so they are there.
    pub(crate) fn vanished_among(
        &self,
        checkout_id: CheckoutId,
        paths: &[String],
        listed: &HashSet<String>,
    ) -> Result<(Vanished, Vec<String>), CoreError> {
        let checkout = self.checkout(checkout_id)?;
        let (root, entries) = (&checkout.record.path, checkout.bridge.entries());
        let mut vanished = Vanished::new();
        let mut rest = Vec::new();
        for path in paths {
            // An unreadable file is left to `ingest_files`, which reports it.
            match entries.get(path) {
                // A file never read can't be recognised elsewhere.
                Some(DiskEntry { hash: Some(hash), size, .. })
                    if !listed.contains(path) && matches!(disk::is_file(root, path), Ok(false)) =>
                {
                    vanished.entry((*hash, *size)).or_default().push(path.clone());
                }
                _ => rest.push(path.clone()),
            }
        }
        Ok((vanished, rest))
    }

    /// The files of `paths` new to the checkout that hold what one of
    /// `vanished` did, or one that vanished moments ago, each taken out of
    /// those it matched.
    pub(crate) async fn match_moves(
        &mut self,
        checkout_id: CheckoutId,
        paths: &[String],
        vanished: &mut Vanished,
    ) -> Result<Vec<Move>, CoreError> {
        let limit = self.checkout_record_limit(checkout_id).await?;
        let checkout = self.checkout(checkout_id)?;
        let (root, entries) = (checkout.record.path.clone(), checkout.bridge.entries());
        let unrecorded: Vec<String> = paths.iter().filter(|path| !entries.contains_key(*path)).cloned().collect();
        let waiting = self.rename_waits.entry(checkout_id).or_default();
        waiting.retain(|wait| wait.at.elapsed() < RENAME_WAIT * 4);
        // Reading new files only pays when a file went, and only those of a
        // size that went.
        if vanished.is_empty() && waiting.is_empty() {
            return Ok(Vec::new());
        }
        let sizes: Arc<HashSet<u64>> =
            Arc::new(vanished.keys().map(|(_, size)| *size).chain(waiting.iter().map(|wait| wait.size)).collect());
        let hashing = unrecorded.into_iter().map(|path| {
            let (root, sizes) = (root.clone(), sizes.clone());
            move || {
                let (size, ..) = disk::stat(&root, &path).ok().flatten().filter(|(size, ..)| !limit.exceeded_by(*size))?;
                let (hash, size) = disk::hash(&root, &path).ok().flatten().filter(|_| sizes.contains(&size))?;
                Some((path, hash, size))
            }
        });
        let mut hashed = on_blocking_threads(hashing);
        let mut appeared = Vec::new();
        while let Some(found) = self.answering_views_for(hashed.next()).await {
            appeared.extend(found.ok().flatten());
        }
        let mut moves = Vec::new();
        for (to, hash, size) in appeared {
            let from = match vanished.get_mut(&(hash, size)).and_then(Vec::pop) {
                Some(from) => from,
                None => {
                    let waiting = self.rename_waits.entry(checkout_id).or_default();
                    let Some(index) = waiting.iter().position(|wait| wait.hash == hash && wait.size == size) else {
                        continue;
                    };
                    waiting.remove(index).path
                }
            };
            moves.push(Move { from, to, hash });
        }
        vanished.retain(|_, paths| !paths.is_empty());
        Ok(moves)
    }

    /// Records `moves`, read and hashed again on blocking threads and stored
    /// in batches, each in one transaction. Returns the paths of those that
    /// can't be recorded as moves, as the new file changed again since it
    /// was hashed, for `ingest_files` to record as a delete and a new file.
    pub(crate) async fn record_moves(&mut self, checkout_id: CheckoutId, moves: Vec<Move>) -> Result<HashSet<String>, CoreError> {
        let mut instead = HashSet::new();
        if moves.is_empty() {
            return Ok(instead);
        }
        let limit = self.checkout_record_limit(checkout_id).await?;
        let (root, blobs) = (self.checkout(checkout_id)?.record.path.clone(), self.store.blobs().clone());
        let scanning = moves.iter().map(|moved| {
            let (root, to, blobs) = (root.clone(), moved.to.clone(), blobs.clone());
            move || disk::scan(&root, &to, None, None, limit, &blobs)
        });
        let mut scans = on_blocking_threads(scanning.collect::<Vec<_>>());
        let mut batch = Captured::default();
        for moved in moves {
            let next = match scans.next().now_or_never() {
                Some(next) => next,
                None => {
                    instead.extend(self.flush(checkout_id, &mut batch).await);
                    self.answering_views_for(scans.next()).await
                }
            };
            let staged = match next {
                Some(Ok(Ok(Scan::Found(scanned)))) if scanned.hash == moved.hash => {
                    self.stage_move(checkout_id, &moved, scanned, &mut batch).await
                }
                _ => Ok(false),
            };
            match staged {
                Ok(true) => {}
                Ok(false) => instead.extend([moved.from, moved.to]),
                Err(error) => {
                    warn!(%error, from = moved.from, to = moved.to, "could not record a move");
                    instead.extend([moved.from, moved.to]);
                }
            }
            if batch.is_full() {
                instead.extend(self.flush(checkout_id, &mut batch).await);
                self.answer_views().await;
            }
        }
        instead.extend(self.flush(checkout_id, &mut batch).await);
        Ok(instead)
    }

    /// Applies a move to the family in memory, adding its deltas to `batch`
    /// for [`Self::flush`] to store. False when it's no longer a move: the
    /// old file is back, or either was recorded since they were matched.
    async fn stage_move(
        &mut self,
        checkout_id: CheckoutId,
        moved: &Move,
        scanned: Scanned,
        batch: &mut Captured,
    ) -> Result<bool, CoreError> {
        let checkout = self.checkout(checkout_id)?;
        let entries = checkout.bridge.entries();
        let still_moved = entries.get(&moved.from).is_some_and(|entry| entry.hash == Some(moved.hash))
            && !entries.contains_key(&moved.to)
            && matches!(disk::is_file(&checkout.record.path, &moved.from), Ok(false));
        if !still_moved {
            return Ok(false);
        }
        let disk_file = self.disk_file(checkout_id, &moved.to, scanned).await?;
        let author = self.author_for(checkout_id);
        let family_id = self.checkout(checkout_id)?.family;
        let checkout = self.checkouts.get_mut(&checkout_id).expect("checked above");
        let family = self.families.get_mut(&family_id).expect("checkout's family is loaded");
        let renamed = checkout.bridge.rename(
            family,
            &mut RepoBases::new(&checkout.repo, self.store.blobs()).with_staged(&batch.bases),
            &moved.from,
            &moved.to,
            &disk_file,
            &author,
            now_ms(),
        )?;
        let Some(ingested) = renamed else {
            return Ok(false);
        };
        batch.paths.extend([moved.from.clone(), moved.to.clone()]);
        batch.touched.push(moved.to.clone());
        batch.deltas.extend(ingested.deltas);
        batch.bases.extend(ingested.bases);
        Ok(true)
    }

    /// Holds back recording the deletion of files that vanished with nothing
    /// to match them yet, for a moment, and looks again then. Returns those
    /// it holds back; one it already waited for is recorded as deleted.
    fn wait_for_renames(
        &mut self,
        checkout_id: CheckoutId,
        root: &Path,
        vanished: impl Iterator<Item = ((BlobHash, u64), Vec<String>)>,
    ) -> Vec<String> {
        let waiting = self.rename_waits.entry(checkout_id).or_default();
        let mut held = Vec::new();
        for ((hash, size), paths) in vanished {
            for path in paths {
                match waiting.iter().position(|wait| wait.path == path) {
                    Some(index) if waiting[index].at.elapsed() >= RENAME_WAIT => {
                        waiting.remove(index);
                    }
                    Some(_) => held.push(path),
                    None => {
                        waiting.push(RenameWait { path: path.clone(), hash, size, at: Instant::now() });
                        held.push(path);
                    }
                }
            }
        }
        if !held.is_empty() {
            let (events, paths) = (self.events.clone(), held.iter().map(|path| root.join(path)).collect());
            tokio::spawn(async move {
                tokio::time::sleep(RENAME_WAIT).await;
                let _ = events.send(Event::Changed { checkout: checkout_id, paths, noticed: Instant::now(), settled: true });
            });
        }
        held
    }

    /// The files under `relative`, listed on a blocking thread: walking a
    /// large worktree and looking at each file takes long, longer on Windows
    /// or a drive WSL reaches through Windows. The core answers pages' views
    /// meanwhile, and the walks the checkout keeps go with the listing.
    /// Leaves a new checkout's `listing` for its first scan, which takes the
    /// `unchanged` files in it as recorded.
    pub(crate) fn listed_first(&mut self, checkout: CheckoutId, listing: Vec<ListedFile>, unchanged: HashSet<String>) {
        self.prelisted = Some((checkout, std::thread::spawn(move || Ok(listing))));
        self.listed_unchanged = Some((checkout, unchanged));
    }

    pub(crate) async fn files_under(&mut self, checkout: CheckoutId, relative: &str) -> Result<Vec<ListedFile>, CoreError> {
        let prelisted = self.prelisted.take_if(|(listed, _)| *listed == checkout && relative.is_empty());
        if let Some(Ok(files)) = prelisted.map(|(_, listing)| listing.join()) {
            return Ok(files?);
        }
        let held = self.checkout(checkout)?;
        let (root, folder, mut walks) = (held.record.path.clone(), held.repo.root().to_owned(), held.repo.take_walks());
        // What the last daemon's walks found, so a restart reads only the
        // directories that changed since (ADR 0158).
        if walks.wants_stored() {
            match self.store.folder_dirs(&folder).await {
                Ok(stored) => walks.take_stored(stored),
                Err(error) => warn!(%error, "could not read what earlier walks of {} found", folder.display()),
            }
        }
        let dir = relative.to_owned();
        let listing = tokio::task::spawn_blocking(move || match Repo::discover(&root) {
            Ok(repo) => {
                repo.give_walks(walks);
                let files = repo.worktree_listing_under(&dir);
                (Some(files), repo.take_walks())
            }
            Err(_) => (None, walks),
        });
        let listed = self.answering_views(listing).await;
        let (files, mut walks) = listed.unwrap_or((None, silt_git::Walks::default()));
        let changes = walks.take_changes();
        self.checkout(checkout)?.repo.give_walks(walks);
        // A first walk of a large tree stores a record per directory.
        let store = self.store.clone();
        let stored = self.answering_views_for(async { store.put_folder_dirs(&folder, &changes).await }).await;
        if let Err(error) = stored {
            warn!(%error, "could not store what the walk of {} found", folder.display());
        }
        let held = self.checkout(checkout)?;
        let files = match files {
            Some(files) => files?,
            None => held.repo.worktree_listing_under(relative)?,
        };
        let prefix = format!("{relative}/");
        Ok(files
            .into_iter()
            .filter(|file| relative.is_empty() || file.path.starts_with(&prefix) || file.path == relative)
            .collect())
    }

    /// Waits for `work`, answering pages' views meanwhile.
    pub(crate) async fn answering_views<T>(&mut self, work: tokio::task::JoinHandle<T>) -> Result<T, tokio::task::JoinError> {
        self.answering_views_for(work).await
    }

    /// [`Self::answering_views`] for any future that doesn't hold the core.
    pub(crate) async fn answering_views_for<F: Future>(&mut self, work: F) -> F::Output {
        let mut work = std::pin::pin!(work);
        loop {
            tokio::select! {
                biased;
                done = &mut work => return done,
                Some(event) = self.views.receiver.recv() => {
                    if let Some(Event::Request(request, reply)) = self.unless_loading(event) {
                        Box::pin(self.request(request, reply)).await;
                    }
                }
            }
        }
    }

    /// Records the disk state of `paths`. They are read, hashed and stored on
    /// blocking threads, a few at a time, while the core applies what was
    /// read in batches, each stored in one transaction, and answers pages'
    /// views while it waits (ADR 0128). Returns paths that changed again
    /// meanwhile and need another pass. One file that can't be recorded
    /// doesn't keep the rest from being recorded.
    pub(crate) async fn ingest_files(&mut self, checkout_id: CheckoutId, paths: Vec<String>) -> Vec<String> {
        // A file kept as it was ahead of an edit is read from its copy by
        // whatever reads it first: the edit may be on disk already when a
        // scan asked for before it is done (ADR 0169).
        self.kept_ahead = self.files.kept_ahead(checkout_id);
        if let Some(now) = &self.ahead_now {
            for (path, stat) in &now.stats {
                self.kept_ahead.insert(path.clone(), (now.root.clone(), *stat));
            }
        }
        let unfinished = self.ingest_files_kept(checkout_id, paths).await;
        self.kept_ahead.clear();
        unfinished
    }

    async fn ingest_files_kept(&mut self, checkout_id: CheckoutId, paths: Vec<String>) -> Vec<String> {
        let mut paths = paths;
        // Taken in once written, so the write isn't taken for an edit, and
        // once recorded, so its recording reads it alone.
        self.writing.hold_back(checkout_id, &mut paths);
        paths.retain(|path| !self.recording_holds_back(checkout_id, path));
        let Ok(limit) = self.checkout_record_limit(checkout_id).await else {
            return Vec::new();
        };
        let Ok(checkout) = self.checkout(checkout_id) else {
            return Vec::new();
        };
        let (root, entries, blobs) = (checkout.record.path.clone(), checkout.bridge.entries(), self.store.blobs().clone());
        // A file the thread still has as git has it is compared with git's
        // blob, so an unchanged one that isn't text isn't stored again.
        let view = self.families.get(&checkout.family).map(|family| (family.thread_view(checkout.record.thread), family));
        let recorded_as = |path: &str| {
            let (view, family) = view.as_ref()?;
            family.file(*view.paths().get(path)?)
        };
        let modes_count = checkout.repo.tracks_file_mode();
        let looking = paths.into_iter().map(|path| {
            let recorded = recorded_as(&path);
            let git = match recorded {
                Some(silt_log::FileView::GitText(oid)) => Some(oid),
                _ => None,
            };
            let unread = matches!(recorded, Some(silt_log::FileView::Unrecorded { .. }));
            // A file read ahead of an edit is recorded as it was kept then.
            let root = self.kept_ahead.get(&path).map_or(&root, |(kept, _)| kept).clone();
            let (blobs, entry) = (blobs.clone(), entries.get(&path).cloned());
            move || {
                let looking = Looking { modes_count, git, unread, limit };
                let scan = look(&root, &path, entry.as_ref(), looking, &blobs, &disk::Progress::default());
                (path, entry, scan)
            }
        });
        let mut scans = on_blocking_threads(looking.collect::<Vec<_>>());
        let (mut batch, mut again) = (Captured::default(), Vec::new());
        loop {
            let next = match scans.next().now_or_never() {
                Some(next) => next,
                // What's read so far is stored before waiting, so a view
                // answered meanwhile sees only what's stored.
                None => {
                    again.extend(self.flush(checkout_id, &mut batch).await);
                    self.answering_views_for(scans.next()).await
                }
            };
            let Some(joined) = next else {
                break;
            };
            let (path, entry, scan) = match joined {
                Ok(scanned) => scanned,
                Err(error) => {
                    warn!(%error, "could not read a file to record it");
                    continue;
                }
            };
            let staged = match scan {
                Ok((scan, stored)) => self.stage(checkout_id, &path, entry, scan, stored, &mut batch).await,
                Err(error) => Err(error.into()),
            };
            if let Err(error) = staged {
                warn!(%error, path, "could not record a change to a file");
                // The log holds deltas of this checkout's own actor that
                // the checkout never wrote: it's from before them.
                if error.breaks_its_actors_chain()
                    && let Some(family) = self.checkouts.get(&checkout_id).map(|checkout| checkout.family)
                {
                    self.recover_later(family);
                }
            }
            if batch.is_full() {
                again.extend(self.flush(checkout_id, &mut batch).await);
                self.answer_views().await;
            }
        }
        again.extend(self.flush(checkout_id, &mut batch).await);
        again
    }

    /// Applies what was read of one file to the family in memory, adding the
    /// deltas to `batch` for [`Self::flush`] to store. `stored` is the text
    /// base already stored as the file was read.
    pub(crate) async fn stage(
        &mut self,
        checkout_id: CheckoutId,
        path: &str,
        entry: Option<DiskEntry>,
        scan: Scan,
        stored: Option<BlobHash>,
        batch: &mut Captured,
    ) -> Result<(), CoreError> {
        let checkout = self.checkout(checkout_id)?;
        // Written or recorded since it was read, by an earlier file's
        // writes: read again rather than take what was read for current.
        if checkout.bridge.entries().get(path) != entry.as_ref() {
            batch.again.push(path.to_owned());
            return Ok(());
        }
        let (family_id, thread) = (checkout.family, checkout.record.thread);
        let in_family =
            || self.families.get(&family_id).is_some_and(|family| family.thread_view(thread).paths().contains_key(path));
        let mut found = None;
        let mut stat = None;
        let disk_file = match scan {
            Scan::Known { size, mtime_ns } => {
                let checkout = self.checkouts.get_mut(&checkout_id).expect("checked above");
                if checkout.bridge.refresh(path, size, mtime_ns) {
                    batch.paths.push(path.to_owned());
                }
                return Ok(());
            }
            Scan::Absent if entry.is_none() && !in_family() && !self.listed_present(checkout_id, path) => return Ok(()),
            Scan::Absent => None,
            Scan::Found(scanned) => {
                batch.bytes += match &scanned.body {
                    Body::Text(text) => text.len(),
                    Body::Stored | Body::Git(_) => 0,
                };
                found = Some(silt_store::FolderFile {
                    stat: scanned.stat,
                    hash: Some(scanned.hash),
                    oid: match scanned.body {
                        Body::Git(oid) => Some(oid),
                        Body::Text(_) | Body::Stored => None,
                    },
                    observed_ns: scanned.observed_ns,
                });
                stat = Some(scanned.stat);
                Some(self.disk_file(checkout_id, path, scanned).await?)
            }
            Scan::Unrecorded { size, mtime_ns, executable, stat: found_stat } => {
                stat = Some(found_stat);
                Some(self.unrecorded_file(checkout_id, path, entry.as_ref(), size, mtime_ns, executable)?)
            }
        };
        // A file kept ahead of an edit was its own file then, not the copy
        // just read.
        if let Some((_, kept)) = self.kept_ahead.get(path) {
            stat = Some(*kept);
        }
        let race = self.race(checkout_id, path, stat);
        let author = match race {
            Race::AsListed => Author::Import,
            Race::Not | Race::Changed(_) => self.author_for(checkout_id),
        };
        let at_listing = match race {
            Race::Changed(listed) => Some(self.found_unrecorded(checkout_id, path, listed)?),
            Race::Not | Race::AsListed => None,
        };
        let checkout = self.checkouts.get_mut(&checkout_id).expect("checked above");
        let family = self.families.get_mut(&family_id).expect("checkout's family is loaded");
        if let Some(at_listing) = at_listing {
            // What the listing found is all that's known of the thread's
            // base: there, unread; what was read since is a change (#385).
            let listed = checkout.bridge.ingest(
                family,
                &mut RepoBases::new(&checkout.repo, self.store.blobs()).with_staged(&batch.bases),
                path,
                Some(at_listing),
                &Author::Import,
                now_ms(),
            )?;
            batch.deltas.extend(listed.deltas);
        }
        let ingested = checkout.bridge.ingest(
            family,
            &mut RepoBases::new(&checkout.repo, self.store.blobs()).with_staged(&batch.bases),
            path,
            disk_file,
            &author,
            now_ms(),
        )?;
        if !ingested.deltas.is_empty() {
            batch.touched.push(path.to_owned());
        }
        batch.paths.push(path.to_owned());
        batch.found.extend(found.map(|found| (path.to_owned(), found)));
        batch.deltas.extend(ingested.deltas);
        batch.actions.extend(ingested.actions);
        batch.bases.extend(ingested.bases.into_iter().filter(|base| Some(base.hash) != stored));
        Ok(())
    }

    /// Stores what `batch` staged, in one transaction, then does what follows
    /// from it. Returns paths that changed again meanwhile.
    pub(crate) async fn flush(&mut self, checkout_id: CheckoutId, batch: &mut Captured) -> Vec<String> {
        let Captured { deltas, actions, paths, touched, again, found, bases, .. } = std::mem::take(batch);
        if paths.is_empty() {
            return again;
        }
        let flushed: Result<Vec<String>, CoreError> = async {
            let family_id = self.checkout(checkout_id)?.family;
            let small = self.store_bases(bases).await?;
            self.persist_captured(family_id, checkout_id, &deltas, &paths, &small).await?;
            let folder = &self.checkout(checkout_id)?.record.path;
            let found: Vec<_> = found.iter().map(|(path, file)| (path.as_str(), *file)).collect();
            if let Err(error) = self.store.put_folder_files(folder, &found).await {
                warn!(%error, "could not keep what capture found in the folder");
            }
            let author = self.author_for(checkout_id);
            for path in &touched {
                self.touched(&author, path).await?;
            }
            let again = self.perform(checkout_id, actions).await?;
            self.propagate(checkout_id, &deltas).await?;
            Ok(again)
        }
        .await;
        match flushed {
            Ok(more) => again.into_iter().chain(more).collect(),
            Err(error) => {
                warn!(%error, files = paths.len(), "could not record changes to files");
                again
            }
        }
    }

    /// Stores the text bases a batch's deltas name that are files, before
    /// the deltas, so no stored delta names a base this machine lacks, and
    /// returns those kept as rows, stored with the deltas (ADR 0152). Most
    /// files were stored as theirs were read; those, and a base found
    /// again, as by a second thread in the same folder, are only kept
    /// fresh, so a sweep running meanwhile leaves them.
    async fn store_bases(&self, bases: Vec<TextBase>) -> Result<Vec<Vec<u8>>, CoreError> {
        let blobs = self.store.blobs();
        let (small, large): (Vec<Vec<u8>>, Vec<Vec<u8>>) =
            bases.into_iter().map(|base| base.text.into_bytes()).partition(|text| blobs.keeps_as_row(text.len()));
        blobs.put_all(large).await?;
        Ok(small)
    }

    /// Stores `deltas` recorded from the checkout's files with its records
    /// of `paths`, in one transaction (see [`Self::persist`]).
    async fn persist_captured(
        &mut self,
        family_id: FamilyId,
        checkout_id: CheckoutId,
        deltas: &[Delta],
        paths: &[String],
        blobs: &[Vec<u8>],
    ) -> Result<(), CoreError> {
        let entries = self.checkout(checkout_id)?.bridge.entries();
        let files: Vec<_> = paths.iter().map(|path| (path.as_str(), entries.get(path).map(stored_entry))).collect();
        let blobs: Vec<&[u8]> = blobs.iter().map(Vec::as_slice).collect();
        let write = self.store.append_captured(family_id, deltas, checkout_id, &files, &blobs);
        let written = self.log.commit(self.committing(family_id), family_id, deltas, write).await;
        self.persisted(family_id, deltas, written).await
    }

    /// Notes a file an agent of this thread edited, for its peers to hear of
    /// (ADR 0090).
    async fn touched(&self, author: &Author, path: &str) -> Result<(), CoreError> {
        if let Author::Agent { agent, session, .. } = author
            && !session.is_empty()
        {
            self.store.touch_file(agent, session, path, now_ms()).await?;
        }
        Ok(())
    }

    async fn disk_file(&self, checkout: CheckoutId, path: &str, scanned: Scanned) -> Result<DiskFile, CoreError> {
        let content = match &scanned.body {
            Body::Text(bytes) => {
                let clean = self.checkout(checkout)?.repo.filters()?.to_git(path, bytes)?;
                match String::from_utf8(clean) {
                    Ok(text) => DiskContent::Text(text),
                    Err(error) => DiskContent::Blob(self.store.blobs().put(error.as_bytes()).await?),
                }
            }
            Body::Stored => DiskContent::Blob(scanned.hash),
            Body::Git(oid) => DiskContent::GitBlob(*oid),
        };
        let executable = self.executable(checkout, path, scanned.executable)?;
        Ok(DiskFile { content, executable, hash: Some(scanned.hash), size: scanned.size, mtime_ns: scanned.mtime_ns })
    }

    /// Whether the file at `path`, found `executable` on disk, is.
    fn executable(&self, checkout: CheckoutId, path: &str, executable: bool) -> Result<bool, CoreError> {
        let checkout = self.checkout(checkout)?;
        if checkout.repo.tracks_file_mode() {
            return Ok(executable);
        }
        // The filesystem can't keep the bit, so what the thread says stands.
        Ok(self.families.get(&checkout.family).is_some_and(|family| {
            let view = family.thread_view(checkout.record.thread);
            view.paths().get(path).is_some_and(|inode| view.is_executable(*inode))
        }))
    }

    /// A file as a new thread's listing found it, `stat`, and never read.
    fn found_unrecorded(&self, checkout_id: CheckoutId, path: &str, stat: silt_os::FileStat) -> Result<DiskFile, CoreError> {
        let executable = self.executable(checkout_id, path, stat.is_executable())?;
        let content = DiskContent::Unrecorded { size: stat.size };
        Ok(DiskFile { content, executable, hash: None, size: stat.size, mtime_ns: stat.mtime_ns })
    }

    /// A file over the record limit, as its stat has it (ADR 0146). One the
    /// thread has as git has it, never recorded here and the size of git's
    /// blob, is taken to be git's: reading it to tell is what the limit
    /// spares. Once recorded, any change to its stat is a change.
    fn unrecorded_file(
        &self,
        checkout_id: CheckoutId,
        path: &str,
        entry: Option<&DiskEntry>,
        size: u64,
        mtime_ns: i64,
        executable: bool,
    ) -> Result<DiskFile, CoreError> {
        let checkout = self.checkout(checkout_id)?;
        let git = self.families.get(&checkout.family).and_then(|family| {
            let view = family.thread_view(checkout.record.thread);
            match family.file(*view.paths().get(path)?)? {
                silt_log::FileView::GitText(oid) => Some(oid),
                _ => None,
            }
        });
        let content = match git {
            Some(oid) if entry.is_none() && checkout.repo.blob_size(oid).ok() == Some(size) => DiskContent::GitBlob(oid),
            _ => DiskContent::Unrecorded { size },
        };
        let executable = self.executable(checkout_id, path, executable)?;
        Ok(DiskFile { content, executable, hash: None, size, mtime_ns })
    }

    /// Brings other checkouts of the family up to date with `deltas`, taking
    /// in what changed in them meanwhile.
    async fn propagate(&mut self, from: CheckoutId, deltas: &[Delta]) -> Result<(), CoreError> {
        let family_id = self.checkout(from)?.family;
        let others: Vec<CheckoutId> = self
            .checkouts
            .iter()
            .filter(|(id, checkout)| **id != from && checkout.family == family_id)
            .map(|(id, _)| *id)
            .collect();
        for other in others {
            let checkout = self.checkout(other)?;
            let inodes: Vec<InodeId> =
                deltas.iter().filter(|delta| !checkout.bridge.is_own(delta)).filter_map(touched_inode).collect();
            let family = &self.families[&family_id];
            let actions = checkout.bridge.reconcile(family, &mut RepoBases::new(&checkout.repo, self.store.blobs()), inodes);
            let again = self.perform(other, actions).await?;
            self.ingest_changed_meanwhile(other, again).await?;
        }
        Ok(())
    }

    /// Applies disk actions, skipping files that changed on disk since they
    /// were last recorded; those are returned to be ingested first.
    pub(crate) async fn perform(&mut self, checkout_id: CheckoutId, actions: Vec<DiskAction>) -> Result<Vec<String>, CoreError> {
        self.perform_with(checkout_id, actions, false).await
    }

    /// The thread's files a checkout here doesn't write. Case folds where any
    /// of the thread's checkouts here says so, and by default on Windows.
    pub(crate) fn unwritten(&self, thread: ThreadId) -> Vec<String> {
        let Some(family) = self.families.get(&self.threads[&thread].family) else {
            return Vec::new();
        };
        let mut checkouts = self.checkouts.values().filter(|checkout| checkout.record.thread == thread).peekable();
        let folds_case =
            if checkouts.peek().is_some() { checkouts.any(|checkout| checkout.repo.ignores_case()) } else { cfg!(windows) };
        silt_checkout::unwritten(family.thread_view(thread).paths().keys().map(String::as_str), folds_case)
    }

    /// Where the filesystem folds case, paths of the thread that differ only
    /// in case would be one file, each write replacing the other. Only the
    /// first of them, in path order, is written.
    fn without_case_clashes(&self, checkout_id: CheckoutId, mut actions: Vec<DiskAction>) -> Result<Vec<DiskAction>, CoreError> {
        let checkout = self.checkout(checkout_id)?;
        if !checkout.repo.ignores_case() {
            return Ok(actions);
        }
        let Some(family) = self.families.get(&checkout.family) else {
            return Ok(actions);
        };
        let mut first: HashMap<String, String> = HashMap::new();
        for path in family.thread_view(checkout.record.thread).paths().keys() {
            first.entry(path.to_lowercase()).or_insert_with(|| path.clone());
        }
        actions.retain(|action| match action {
            DiskAction::Write { path, .. } | DiskAction::AwaitBase { path, .. } => {
                let kept = first.get(&path.to_lowercase()).is_none_or(|winner| winner == path);
                if !kept {
                    warn!(
                        path,
                        "not writing a file whose name differs only in case from another's; this filesystem would merge them"
                    );
                }
                kept
            }
            DiskAction::Remove { .. } => true,
        });
        Ok(actions)
    }

    /// Like [`Core::perform`]; with `force`, files on disk are overwritten
    /// even when the checkout never recorded them (materializing a thread).
    pub(crate) async fn perform_with(
        &mut self,
        checkout_id: CheckoutId,
        actions: Vec<DiskAction>,
        force: bool,
    ) -> Result<Vec<String>, CoreError> {
        self.files_side()?;
        let actions = self.without_case_clashes(checkout_id, actions)?;
        let mut changed_meanwhile = Vec::new();
        for action in actions {
            match self.perform_action(checkout_id, action, force).await {
                Ok(Some(path)) => changed_meanwhile.push(path),
                Ok(None) => {}
                // One file that can't be written must not keep the others
                // from reaching the disk.
                Err(error) => warn!(%error, "could not update a file of the checkout"),
            }
        }
        Ok(changed_meanwhile)
    }

    /// Applies one disk action; returns the path when the file changed on
    /// disk since it was last recorded.
    async fn perform_action(
        &mut self,
        checkout_id: CheckoutId,
        action: DiskAction,
        force: bool,
    ) -> Result<Option<String>, CoreError> {
        let root = self.checkout(checkout_id)?.record.path.clone();
        // One write of a file at a time: this one follows once it's done.
        if self.writing_meanwhile(checkout_id, &action) {
            return Ok(None);
        }
        match action {
            DiskAction::Write { path, inode, content, executable, version, moved_from } => {
                // The bytes come first: fetching them may wait, and the disk
                // must be checked after any wait, right before writing.
                let source = match content {
                    // Never read, so there's nothing to write (ADR 0146).
                    DiskContent::Unrecorded { .. } => return Ok(None),
                    DiskContent::Text(text) => {
                        WriteSource::Bytes(self.checkout(checkout_id)?.repo.filters()?.to_worktree(&path, text.as_bytes())?)
                    }
                    DiskContent::Blob(hash) => {
                        let family = self.checkout(checkout_id)?.family;
                        if !self.local_blob(family, hash).await? {
                            // Left as it is on disk until the blob arrives.
                            self.wait_for_blob(family, hash, checkout_id, inode, force).await?;
                            return Ok(None);
                        }
                        if self.store.blobs().size(hash).is_some_and(crate::large_writes::is_large) {
                            let write =
                                crate::large_writes::LargeWrite { path, inode, hash, executable, version, moved_from, force };
                            self.write_off_core(checkout_id, write).await?;
                            return Ok(None);
                        }
                        WriteSource::Stored(hash)
                    }
                    DiskContent::GitBlob(oid) => {
                        let repo = &self.checkout(checkout_id)?.repo;
                        WriteSource::Bytes(repo.filters()?.to_worktree(&path, &repo.blob(oid)?)?)
                    }
                };
                let checkout = self.checkout(checkout_id)?;
                let checked = Checked {
                    entry: checkout.bridge.entries().get(&path).cloned(),
                    executable,
                    force,
                    modes_count: checkout.repo.tracks_file_mode(),
                    off_core: None,
                };
                let Some(written) = write_checked(&source, self.store.blobs(), &root, &path, &checked)? else {
                    return Ok(Some(path));
                };
                return self.record_write(checkout_id, &root, path, inode, version, written, moved_from).await;
            }
            DiskAction::Remove { path } => return self.remove_from_disk(checkout_id, &root, path).await,
            DiskAction::AwaitBase { path, inode, base } => {
                // Here, yet not read as text: fetching it again wouldn't help.
                if self.store.blobs().contains(base) {
                    warn!(path, %base, "a file's text base isn't readable as text; it's left as it is on disk");
                    return Ok(None);
                }
                let checkout = self.checkout(checkout_id)?;
                let (family, thread) = (checkout.family, checkout.record.thread);
                tracing::info!(path, %base, %thread, "a file waits for its text base before it's written; it's left as it is on disk meanwhile");
                self.wait_for_blob(family, base, checkout_id, inode, force).await?;
            }
        }
        Ok(None)
    }

    /// Records what a checkout write put on disk, and removes the file it
    /// was moved from; returns that file's path when it changed meanwhile.
    #[expect(clippy::too_many_arguments, reason = "one write's parts, as its action has them")]
    pub(crate) async fn record_write(
        &mut self,
        checkout_id: CheckoutId,
        root: &Path,
        path: String,
        inode: InodeId,
        version: Frontier,
        written: disk::Hashed,
        moved_from: Option<String>,
    ) -> Result<Option<String>, CoreError> {
        let entry = DiskEntry {
            inode,
            hash: Some(written.hash),
            size: written.size,
            mtime_ns: written.mtime_ns,
            executable: written.executable,
            version,
        };
        self.checkouts
            .get_mut(&checkout_id)
            .ok_or_else(|| CoreError::Invalid(format!("unknown checkout {checkout_id}")))?
            .bridge
            .record_written(&path, entry);
        self.persist_entry(checkout_id, &path).await?;
        match moved_from {
            Some(old) => self.remove_from_disk(checkout_id, root, old).await,
            None => Ok(None),
        }
    }

    /// Removes a file the thread no longer has there, unless it changed on
    /// disk since it was recorded; then returns its path.
    pub(crate) async fn remove_from_disk(
        &mut self,
        checkout_id: CheckoutId,
        root: &Path,
        path: String,
    ) -> Result<Option<String>, CoreError> {
        let current = disk::hashed(root, &path)?;
        let recorded = recorded_hash(self.checkout(checkout_id)?.bridge.entries().get(&path), current.as_ref());
        if current.as_ref().is_some_and(|current| Some(current.hash) != recorded) {
            return Ok(Some(path));
        }
        disk::remove(root, &path)?;
        self.checkouts.get_mut(&checkout_id).expect("checked above").bridge.record_removed(&path);
        self.store.remove_disk_file(checkout_id, &path).await?;
        Ok(None)
    }

    /// Takes in files that changed on disk while the thread's version was
    /// being written there. Ignored files stay out: a peer's file of the
    /// same name must not make this machine record its own `.env`.
    pub(crate) async fn ingest_changed_meanwhile(
        &mut self,
        checkout_id: CheckoutId,
        paths: Vec<String>,
    ) -> Result<(), CoreError> {
        let paths = self.trackable(checkout_id, paths, &HashSet::new())?;
        Box::pin(self.ingest_files(checkout_id, paths)).await;
        Ok(())
    }

    /// `paths` without Silt's and git's own data and ignored files. Those
    /// `listed` git just listed as not ignored, and it isn't asked again:
    /// asking about every file of a large checkout takes it seconds.
    fn trackable(&self, checkout_id: CheckoutId, paths: Vec<String>, listed: &HashSet<String>) -> Result<Vec<String>, CoreError> {
        Ok(self.sorted(checkout_id, paths, listed)?.paths)
    }

    /// [`Self::trackable`], and which of `paths` git ignores.
    fn sorted(&self, checkout_id: CheckoutId, mut paths: Vec<String>, listed: &HashSet<String>) -> Result<Sorted, CoreError> {
        paths.retain(|path| !disk::is_internal(path));
        let unlisted: Vec<String> = paths.iter().filter(|path| !listed.contains(*path)).cloned().collect();
        if unlisted.is_empty() {
            return Ok(Sorted { paths, ignored: Vec::new() });
        }
        let repo = &self.checkout(checkout_id)?.repo;
        let mut ignored = Vec::new();
        match repo.ignored(&unlisted) {
            Ok(found) => paths.retain(|path| {
                let kept = !found.contains(path);
                if !kept {
                    ignored.push(path.clone());
                }
                kept
            }),
            // git refuses some paths, such as those inside a submodule;
            // asking one at a time leaves out only those.
            Err(_) => paths.retain(|path| {
                listed.contains(path)
                    || match repo.ignored(std::slice::from_ref(path)) {
                        Ok(found) if found.is_empty() => true,
                        Ok(_) => {
                            ignored.push(path.clone());
                            false
                        }
                        Err(error) => {
                            warn!(%error, path, "leaving out a path git won't check");
                            false
                        }
                    }
            }),
        }
        Ok(Sorted { paths, ignored })
    }

    /// Takes the files of `paths` that this checkout brought into its thread
    /// out of it again, as git ignores them now and doesn't track them; the
    /// files stay on disk (ADR 0060). A dependency directory recorded before
    /// `.gitignore` named it otherwise stays in the thread for good.
    async fn forget_ignored(&mut self, checkout_id: CheckoutId, ignored: Vec<String>) -> Result<(), CoreError> {
        if ignored.is_empty() {
            return Ok(());
        }
        let family_id = self.checkout(checkout_id)?.family;
        let author = self.author_for(checkout_id);
        let checkout = self.checkouts.get_mut(&checkout_id).expect("checked above");
        let Some(family) = self.families.get_mut(&family_id) else {
            return Ok(());
        };
        let forgotten = checkout.bridge.forget(
            family,
            &mut RepoBases::new(&checkout.repo, self.store.blobs()),
            &ignored,
            &author,
            now_ms(),
        )?;
        if forgotten.paths.is_empty() {
            return Ok(());
        }
        tracing::info!(files = forgotten.paths.len(), "taking files git now ignores out of the thread");
        self.persist(family_id, &forgotten.deltas).await?;
        self.store.remove_disk_files(checkout_id, &forgotten.paths).await?;
        self.propagate(checkout_id, &forgotten.deltas).await
    }

    pub(crate) async fn persist_entry(&self, checkout: CheckoutId, path: &str) -> Result<(), CoreError> {
        match self.checkout(checkout)?.bridge.entries().get(path) {
            Some(entry) => self.store.put_disk_file(checkout, path, &stored_entry(entry)).await?,
            None => self.store.remove_disk_file(checkout, path).await?,
        }
        Ok(())
    }

    pub(crate) async fn append_conv(
        &mut self,
        family_id: FamilyId,
        thread: ThreadId,
        author: Author,
        op: ConvOp,
    ) -> Result<Delta, CoreError> {
        // The conversation is the agent's side's to write (ADR 0169).
        if self.side == Some(crate::log_hub::Side::Files) {
            return self
                .on_agent(move |agents| Box::pin(async move { agents.append_conv(family_id, thread, author, op).await }))
                .await?;
        }
        self.append_conv_with(family_id, thread, author, op, Vec::new(), None).await
    }

    /// Like `append_conv`, storing with the delta its searchable texts, as
    /// `(kind, body)`, and how far the session file it came from was read.
    pub(crate) async fn append_conv_with(
        &mut self,
        family_id: FamilyId,
        thread: ThreadId,
        author: Author,
        op: ConvOp,
        texts: Vec<(String, String)>,
        read: Option<SessionRead<'_>>,
    ) -> Result<Delta, CoreError> {
        let (delta, rows) = self.stage_conv(family_id, thread, author, op, texts)?;
        self.persist_with(family_id, std::slice::from_ref(&delta), &rows, read).await?;
        Ok(delta)
    }

    /// Applies a conversation delta to the family in memory only, with its
    /// search rows; the caller persists it, alone or with others.
    pub(crate) fn stage_conv(
        &mut self,
        family_id: FamilyId,
        thread: ThreadId,
        author: Author,
        op: ConvOp,
        texts: Vec<(String, String)>,
    ) -> Result<(Delta, Vec<SearchRow>), CoreError> {
        let actor = self.thread_actor(thread);
        let family = self.families.get_mut(&family_id).expect("session's family is loaded");
        let time = self.recorded_at.unwrap_or_else(now_ms);
        let delta = family.delta(actor, thread, author, time, family.thread_head(thread), Op::Conv(op));
        family.apply(delta.clone(), &mut HashMap::new())?;
        let rows = texts.into_iter().map(|(kind, body)| SearchRow { thread, delta: delta.span.first(), kind, body }).collect();
        Ok((delta, rows))
    }

    /// Stores deltas just applied to the family in memory. If the store
    /// fails, the family and its checkouts' records of the disk are reloaded
    /// from the store, so memory never holds what a restart would lose and
    /// nothing builds on it; a later pull or rescan records it again.
    pub(crate) async fn persist(&mut self, family_id: FamilyId, deltas: &[Delta]) -> Result<(), CoreError> {
        self.persist_with(family_id, deltas, &[], None).await
    }

    /// `persist`, with the deltas' search rows and session progress.
    pub(crate) async fn persist_with(
        &mut self,
        family_id: FamilyId,
        deltas: &[Delta],
        rows: &[SearchRow],
        read: Option<SessionRead<'_>>,
    ) -> Result<(), CoreError> {
        let write = self.store.append_deltas_with(family_id, deltas, rows, read);
        let written = self.log.commit(self.committing(family_id), family_id, deltas, write).await;
        self.persisted(family_id, deltas, written).await
    }

    /// [`Self::persist_with`] for deltas pulled from a server, whose search
    /// rows are written afterwards, by [`Event::IndexPending`].
    pub(crate) async fn persist_unindexed(&mut self, family_id: FamilyId, deltas: &[Delta]) -> Result<(), CoreError> {
        let write = self.store.append_deltas_unindexed(family_id, deltas);
        let written = self.log.commit(self.committing(family_id), family_id, deltas, write).await;
        let persisted = self.persisted(family_id, deltas, written).await;
        self.queue_index_pending();
        persisted
    }

    pub(crate) fn queue_index_pending(&mut self) {
        if !self.index_queued {
            self.index_queued = self.events.send(Event::IndexPending).is_ok();
        }
    }

    /// Who commits to the family here, for the log service.
    pub(crate) fn committing(&self, family: FamilyId) -> crate::log_hub::By {
        crate::log_hub::By { side: self.side, projected: self.families.contains_key(&family) }
    }

    /// What follows writing `deltas`: a snapshot when one is due and word to
    /// whoever listens, or the family read back from the store when the
    /// write failed, so what's in memory never runs ahead of it.
    async fn persisted(
        &mut self,
        family_id: FamilyId,
        deltas: &[Delta],
        written: Result<(), silt_store::StoreError>,
    ) -> Result<(), CoreError> {
        let Err(error) = written else {
            self.snapshot_if_due(family_id).await;
            // With two sides the agent's answers what a page shows, and
            // tells of the files' side's deltas once it has taken them in.
            if self.is_agents() {
                self.announce_family(family_id, deltas);
            }
            return Ok(());
        };
        if let Err(reload) = self.reload_family(family_id).await {
            warn!(error = %reload, family = %family_id, "could not reload the family after a failed write");
        }
        // The other side pulled deltas of this machine's own actors while
        // these were made with the same ids: Silt's data here is from
        // before them (ADR 0009).
        if matches!(error, silt_store::StoreError::IdsTaken) && self.stored_under_their_ids(family_id, deltas).await {
            self.recover_later(family_id);
        }
        Err(error.into())
    }

    /// Whether the store holds another delta under the id of one of
    /// `deltas`, rather than these same ones written twice.
    async fn stored_under_their_ids(&self, family_id: FamilyId, deltas: &[Delta]) -> bool {
        let ids: Vec<silt_types::DeltaId> = deltas.iter().map(|delta| delta.span.first()).collect();
        let stored = self.store.deltas_by_id(family_id, &ids).await.unwrap_or_default();
        stored.iter().any(|stored| deltas.iter().any(|delta| delta.span.first() == stored.span.first() && delta != stored))
    }

    /// Writes a batch of the search rows still pending for deltas pulled
    /// from a server, and queues the next batch while any is left.
    pub(crate) async fn index_pending(&mut self) -> Result<(), CoreError> {
        self.index_queued = false;
        let Some((family, from)) = self.store.pending_search().await?.into_iter().next() else {
            return Ok(());
        };
        let to = from + INDEX_BATCH;
        let stored = self.store.stored_deltas_in(family, from..to).await?;
        let batch = usize::try_from(INDEX_BATCH).expect("a small batch");
        let deltas = stored.decode(0..stored.len().min(batch))?;
        let rows = self.search_rows(&deltas);
        self.store.write_pending_search(family, &rows, to - 1).await?;
        self.queue_index_pending();
        Ok(())
    }

    pub(crate) async fn reload_family(&mut self, family_id: FamilyId) -> Result<(), CoreError> {
        let repo = if self.families.contains_key(&family_id) { Some(self.family_repo(family_id)?) } else { None };
        let loaded = load::family(&self.store, family_id, repo.as_ref()).await?;
        self.take_loaded(family_id, loaded, repo.as_ref());
        let ids: Vec<CheckoutId> =
            self.checkouts.iter().filter(|(_, checkout)| checkout.family == family_id).map(|(id, _)| *id).collect();
        for id in ids {
            let entries = stored_entries(&self.store, id).await?;
            let checkout = self.checkouts.get_mut(&id).expect("listed above");
            checkout.bridge = Bridge::new(checkout.record.actor, checkout.record.thread, entries);
        }
        Ok(())
    }

    /// Holds what was loaded of the family from `repo`.
    pub(crate) fn take_loaded(&mut self, family_id: FamilyId, loaded: Loaded, repo: Option<&Repo>) {
        self.families.hold(family_id, loaded, repo.map(|repo| repo.root().to_owned()));
    }

    /// Saves the family's projection once enough was recorded since its last
    /// snapshot, and not while one of its sessions' backlog drains, which
    /// takes one when done. A snapshot that can't be saved only makes the
    /// next load slower.
    /// Compacts the store, holding it meanwhile.
    pub(crate) async fn compact(&self) -> Result<crate::protocol::Compaction, CoreError> {
        let silt_store::Compacted { before, after, recompressed } = self.store.compact().await?;
        tracing::info!(before, after, recompressed, "compacted the store");
        Ok(crate::protocol::Compaction { before, after, recompressed })
    }

    /// Compacts the store when that gives back enough to be worth holding it
    /// for: a store from before ADR 0035, once.
    pub(crate) async fn compact_if_worth_it(&self) {
        match self.store.reclaimable().await {
            Ok(reclaimable) if reclaimable.is_worth_it() => {
                if let Err(error) = self.compact().await {
                    warn!(%error, "could not compact the store");
                }
            }
            Ok(_) => {}
            Err(error) => warn!(%error, "could not tell whether the store needs compacting"),
        }
    }

    pub(crate) async fn snapshot_if_due(&mut self, family_id: FamilyId) {
        // A snapshot covers the first so many deltas of a log as the store
        // has them, which is the order of the agent's side's copy alone.
        if self.side == Some(crate::log_hub::Side::Files) {
            return;
        }
        let draining = |session: &&crate::sessions::Session| self.draining.contains(&session.record.session_id);
        if self.sessions.iter().filter(draining).any(|session| session.family == family_id) {
            return;
        }
        // A new thread's family is snapshotted once its files are read, not
        // on the way to its agent's start.
        if self.first_captures.keys().any(|checkout| self.checkouts.get(checkout).is_some_and(|held| held.family == family_id)) {
            return;
        }
        let Some((covered, outdated)) = self.families.snapshotted(&family_id) else {
            return;
        };
        let Some(family) = self.families.loaded_mut(&family_id) else {
            return;
        };
        if !outdated && family.log_len() < covered + load::SNAPSHOT_EVERY {
            return;
        }
        match load::save_snapshot(&self.store, family_id, family).await {
            Ok(covers) => {
                self.families.set_snapshotted(&family_id, covers);
            }
            Err(error) => warn!(%error, family = %family_id, "could not save a snapshot of the family"),
        }
    }

    pub(crate) fn checkout(&self, id: CheckoutId) -> Result<&Checkout, CoreError> {
        self.checkouts.get(&id).ok_or_else(|| CoreError::Invalid(format!("unknown checkout {id}")))
    }

    pub(crate) fn families(&self) -> &crate::families::Families {
        &self.families
    }

    pub(crate) fn thread_records(&self) -> &HashMap<ThreadId, ThreadRecord> {
        &self.threads
    }

    pub(crate) fn store(&self) -> &Store {
        &self.store
    }

    /// The thread whose id starts or ends with `prefix` (ids are shown by
    /// their last digits).
    pub(crate) fn find_thread(&self, prefix: &str) -> Result<ThreadId, CoreError> {
        let matches: Vec<ThreadId> = self
            .threads
            .iter()
            .filter(|(thread, record)| {
                let id = thread.to_string();
                (id.starts_with(prefix) || id.ends_with(prefix)) && self.in_scope(record.family)
            })
            .map(|(thread, _)| *thread)
            .collect();
        match matches.as_slice() {
            [thread] => Ok(*thread),
            [] => Err(CoreError::Invalid(format!("no thread matches {prefix}"))),
            _ => Err(CoreError::Invalid(format!("{prefix} matches several threads"))),
        }
    }
}

impl Core {
    /// Stores a bundle of `commit` and its history that origin lacks and
    /// that `known` (commits bundled before) doesn't reach, so another
    /// machine can get it from the server (ADR 0009).
    pub(crate) async fn record_bundle(
        &mut self,
        family_id: FamilyId,
        thread: ThreadId,
        repo: &Repo,
        commit: GitOid,
        known: &[GitOid],
    ) -> Result<(), CoreError> {
        // Bundling a long history takes git a while; off the event loop.
        let (root, known_commits) = (repo.root().to_owned(), known.to_vec());
        let bundled = tokio::task::spawn_blocking(move || Repo::discover(&root)?.bundle(commit, &known_commits)).await?;
        let Some(bytes) = bundled? else {
            return Ok(());
        };
        self.push_to_mirror(family_id, thread, repo, commit);
        let blob = self.store.blobs().put(&bytes).await?;
        let actor = self.files_actor(thread);
        let family = self.families.get_mut(&family_id).expect("thread's family is loaded");
        let op = Op::Git(GitOp::Bundle { commits: vec![commit], blob });
        let delta = family.delta(actor, thread, Author::Import, now_ms(), family.thread_head(thread), op);
        family.apply(delta.clone(), &mut HashMap::new())?;
        self.persist(family_id, &[delta]).await?;
        Ok(())
    }

    /// Records commits made in checkouts since the last look, with bundles.
    pub(crate) async fn check_commits(&mut self) -> Result<(), CoreError> {
        self.files_side()?;
        let ids: Vec<CheckoutId> = self.checkouts.keys().copied().collect();
        for id in ids {
            if let Err(error) = self.check_commit(id).await {
                warn!(%error, checkout = %id, "could not record a new commit");
            }
        }
        Ok(())
    }

    /// Records the checkout's HEAD when it differs from the last commit its
    /// thread has, which also catches commits made while the daemon was
    /// down. The head is remembered only once it is recorded, so a failure
    /// is retried next time.
    async fn check_commit(&mut self, id: CheckoutId) -> Result<(), CoreError> {
        self.follow_git_init(id);
        let checkout = &self.checkouts[&id];
        // Taken first, so a commit made while HEAD is read changes it.
        let stamp = checkout.repo.head_stamp();
        if self.heads.contains_key(&id) && self.head_stamps.get(&id) == Some(&stamp) {
            return Ok(());
        }
        let Some(head) = checkout.repo.head_commit()? else {
            return Ok(());
        };
        let (family_id, thread) = (checkout.family, checkout.record.thread);
        let known = match self.heads.get(&id) {
            Some(known) => Some(*known),
            None => self.recorded_commit(family_id, thread),
        };
        if known == Some(head) {
            self.heads.insert(id, head);
            self.head_stamps.insert(id, stamp);
            return Ok(());
        }
        let branch = checkout.repo.head_branch()?;
        let repo = Repo::discover(&checkout.record.path)?;
        let actor = self.files_actor(thread);
        let family = self.families.get_mut(&family_id).expect("checkout's family is loaded");
        let op = Op::Git(GitOp::Committed { commit: head, branch });
        let delta = family.delta(actor, thread, Author::User, now_ms(), family.thread_head(thread), op);
        let recorded = delta.span.first();
        family.apply(delta.clone(), &mut HashMap::new())?;
        self.persist(family_id, &[delta]).await?;
        self.note_commit(family_id, thread, self.checkouts[&id].record.path.clone(), head, recorded);
        repo.protect(&thread.to_string(), head)?;
        self.record_bundle(family_id, thread, &repo, head, known.as_slice()).await?;
        self.heads.insert(id, head);
        self.head_stamps.insert(id, stamp);
        Ok(())
    }

    /// The last commit the thread has recorded, its own or inherited.
    pub(crate) fn recorded_commit(&self, family_id: FamilyId, thread: ThreadId) -> Option<GitOid> {
        if let Some(digest) = self.digested(family_id) {
            return digest.threads.get(&thread)?.commit;
        }
        let family = self.viewed(family_id)?;
        let seen = family.graph().version_vector(&family.thread_head(thread));
        let commit = |delta: &Delta| match &delta.op {
            Op::Git(GitOp::Genesis { commit, .. } | GitOp::Committed { commit, .. }) if seen.contains(delta.span.first()) => {
                Some(*commit)
            }
            _ => None,
        };
        // A thread's last commit is most often recent: the log is read whole
        // only when it isn't among what came since it was.
        let (start, recent) = family.recent_log();
        recent.iter().rev().find_map(commit).or_else(|| (start > 0).then(|| family.log().iter().rev().find_map(commit)).flatten())
    }

    /// Threads whose lease moved to another device stop taking writes from
    /// this one. `before` holds the heads the moved threads had here before
    /// `deltas` arrived, which is where this device's work continues.
    pub(crate) async fn lease_changes(
        &mut self,
        deltas: &[Delta],
        before: &HashMap<ThreadId, Frontier>,
    ) -> Result<(), CoreError> {
        // The deltas are of one family, so of one server.
        let Some(device) = deltas.first().and_then(|delta| self.device_for(delta.thread)) else {
            return Ok(());
        };
        let holder = |thread: ThreadId| {
            self.threads
                .get(&thread)
                .and_then(|record| self.families.get(&record.family))
                .and_then(|family| family.thread(thread))
                .and_then(ThreadState::lease)
                .map(|(holder, _)| holder)
        };
        for thread in moved_threads(deltas, device, holder) {
            self.thread_moved(thread, before.get(&thread).cloned()).await?;
        }
        Ok(())
    }

    /// Another device took `thread`'s lease: checkouts of it here continue in
    /// a fork from `at` (by default the thread's head), so nothing written
    /// here lands in the moved thread and nothing from there lands here.
    pub(crate) async fn thread_moved(&mut self, thread: ThreadId, at: Option<Frontier>) -> Result<(), CoreError> {
        let ids: Vec<CheckoutId> =
            self.checkouts.iter().filter(|(_, checkout)| checkout.record.thread == thread).map(|(id, _)| *id).collect();
        if ids.is_empty() {
            return Ok(());
        }
        let fork = self.fork_thread_at(thread, at, None).await?;
        for id in ids {
            self.store.move_checkout(id, fork).await?;
            let checkout = self.checkouts.get_mut(&id).expect("listed above");
            checkout.record.thread = fork;
            checkout.bridge = Bridge::new(checkout.record.actor, fork, checkout.bridge.entries().clone());
            for session in self.sessions.iter_mut().filter(|session| session.record.checkout_id == id) {
                session.record.thread = fork;
            }
            warn!(%thread, %fork, "the thread moved to another device; continuing here in a fork");
        }
        Ok(())
    }

    /// Pushes a commit origin lacks to the server's git mirror, in the
    /// background; the bundle recorded next to it covers a failure.
    fn push_to_mirror(&self, family: FamilyId, thread: ThreadId, repo: &Repo, commit: GitOid) {
        let Some(remote) = self.remote_of(family) else {
            return;
        };
        let (url, headers) = remote.git_mirror(family);
        let root = repo.root().to_owned();
        tokio::task::spawn_blocking(move || {
            let pushed = Repo::discover(&root).map_err(|error| error.to_string()).and_then(|repo| {
                repo.push_to_mirror(&url, &headers, commit, &thread.to_string()).map_err(|error| error.to_string())
            });
            if let Err(error) = pushed {
                warn!(%error, "could not push to the server's git mirror");
            }
        });
    }

    /// The web UI, started if it isn't yet.
    async fn web(&self) -> Result<&crate::web::WebInfo, CoreError> {
        self.front.web().await
    }

    /// Lets phones on the local network reach this machine, or stops (ADR 0112).
    pub(crate) async fn lan_turn(&mut self, on: bool) -> Result<(), CoreError> {
        let shared = self.lan.shared.clone();
        let web = self.web().await?.clone();
        self.lan.turn(on, || web.lan_router(shared)).await?;
        Ok(())
    }

    /// Starts the network listener at the daemon's start, when the person
    /// left it on.
    pub(crate) async fn start_lan_if_wanted(&mut self) {
        if self.lan.wanted()
            && let Err(error) = self.lan_turn(true).await
        {
            warn!(%error, "could not let phones on the network reach this machine");
        }
    }

    async fn lan_forget(&mut self) -> Result<(), CoreError> {
        let shared = self.lan.shared.clone();
        let web = self.web().await?.clone();
        self.lan.forget(|| web.lan_router(shared)).await?;
        Ok(())
    }

    fn inbox(
        &self,
        all: bool,
    ) -> Result<impl Future<Output = Result<Vec<crate::protocol::InboxEntry>, CoreError>> + use<>, CoreError> {
        // Notifications come from people on a server; a machine without one has none.
        let remotes = if self.asked_server.is_none() && self.remotes.is_empty() { Vec::new() } else { self.asked_remotes()? };
        Ok(async move {
            let mut entries = Vec::new();
            let mut failed = None;
            for remote in &remotes {
                let reply = match remote.inbox(all).await {
                    Ok(reply) => reply,
                    Err(source) => {
                        warn!(%source, server = remote.config.url, "could not read a server's inbox");
                        failed = Some(source);
                        continue;
                    }
                };
                entries.extend(reply.notifications.into_iter().map(|notification| crate::protocol::InboxEntry {
                    id: notification.id,
                    kind: notification.kind,
                    thread: notification.thread.to_string(),
                    actor: notification.actor,
                    text: notification.text,
                    created_ms: notification.created_ms,
                    read: notification.read,
                    action: notification.action,
                    notify: notification.notify,
                    server: Some(remote.config.url.clone()),
                }));
            }
            if entries.is_empty()
                && let Some(source) = failed
            {
                return Err(CoreError::Server { doing: "read the inbox", source });
            }
            entries.sort_by_key(|entry| std::cmp::Reverse(entry.created_ms));
            Ok(entries)
        })
    }

    /// Marks notifications read on the server named, or on every server
    /// for all of them.
    fn inbox_read(
        &self,
        read: silt_proto::InboxRead,
    ) -> Result<impl Future<Output = Result<&'static str, CoreError>> + use<>, CoreError> {
        let remotes = self.asked_remotes()?;
        Ok(async move {
            for remote in &remotes {
                remote.inbox_read(&read).await.map_err(|source| CoreError::Server { doing: "mark the inbox read", source })?;
            }
            Ok("read")
        })
    }

    fn presence(
        &self,
        selector: &str,
        file: Option<String>,
        line: Option<u32>,
        draft: String,
        leaving: bool,
    ) -> Result<impl Future<Output = Result<silt_proto::PresenceReply, CoreError>> + use<>, CoreError> {
        let thread = self.find_thread(selector)?;
        let remote = self.remote_for(thread).cloned();
        let update = silt_proto::PresenceUpdate {
            thread,
            file,
            line,
            draft: self.redactor.replace(&draft),
            leaving,
            agent: self.agent_status(thread).filter(|status| status.state.running()).map(|status| silt_proto::AgentActivity {
                name: status.agent,
                state: status.state,
                streaming: self.redactor.replace(&status.streaming),
            }),
        };
        Ok(async move {
            let Some(remote) = remote else {
                return Ok(silt_proto::PresenceReply::default());
            };
            remote.presence(&update).await.map_err(|source| CoreError::Server { doing: "share presence", source })
        })
    }

    /// Teammates' current drafts for the thread's next prompt, for its
    /// agent (ADR 0014).
    pub(crate) async fn teammates_drafts(&self, thread: ThreadId) -> Option<String> {
        let drafts: Vec<String> =
            self.teammates_draft_list(thread).await.into_iter().map(|(user, draft)| format!("- {user}: {draft}")).collect();
        (!drafts.is_empty()).then(|| {
            format!(
                "Teammates watching this thread are drafting too; consider their drafts with this prompt:\n{}",
                drafts.join("\n")
            )
        })
    }

    /// Remembers secrets just redacted, so they stay redacted (ADR 0019).
    pub(crate) fn learn_secrets(&mut self, found: Vec<String>) {
        let new: Vec<String> = found.into_iter().filter(|secret| self.known_secrets.insert(secret.clone())).collect();
        if new.is_empty() {
            return;
        }
        let store = self.store.clone();
        tokio::spawn(async move {
            if let Err(error) = store.learn_secrets(&new).await {
                warn!(%error, "could not remember redacted secrets");
            }
        });
    }

    /// Who else is drafting a prompt for the thread, and what.
    pub(crate) async fn teammates_draft_list(&self, thread: ThreadId) -> Vec<(String, String)> {
        let Some(remote) = self.remote_for(thread) else {
            return Vec::new();
        };
        let Ok(reply) = remote.present(thread).await else {
            return Vec::new();
        };
        reply
            .people
            .into_iter()
            .filter(|person| !person.draft.trim().is_empty())
            .map(|person| (person.user, person.draft.trim().to_owned()))
            .collect()
    }

    /// This machine's clone of the thread's repository: the one it was
    /// recorded in, or one known for its repository.
    pub(crate) fn clone_of(&self, thread: ThreadId) -> Result<PathBuf, CoreError> {
        if self.is_chat(thread) {
            // Resume and fork pick the chat's folder themselves.
            return Ok(self.chat_folder_here(thread).unwrap_or_else(|| crate::chats::chats_dir(&self.data_dir)));
        }
        let record = &self.threads[&thread];
        if !record.repo_root.as_os_str().is_empty()
            && (record.repo_root.join(".git").exists() || silt_git::is_recorded_folder(&record.repo_root))
        {
            // Threads started in a managed checkout before it was taken for
            // its clone recorded the checkout.
            let source = Repo::discover(&record.repo_root).ok().and_then(|repo| repo.managed_source());
            return Ok(source.map_or_else(|| record.repo_root.clone(), |source| source.root().to_owned()));
        }
        self.clones
            .get(&record.repo)
            .cloned()
            .ok_or_else(|| CoreError::Invalid(format!("no clone of {} on this machine; run `silt open` in one", record.repo)))
    }

    /// Notes the clone at `cwd`, here and in the store, so agents can start
    /// new threads in it after a restart. A managed checkout's clone is the
    /// one it was made from, or new checkouts would be made in it.
    pub(crate) async fn remember_clone(&mut self, cwd: &Path) {
        let Ok(repo) = Repo::discover_clone(cwd) else {
            return;
        };
        let Ok(identity) = repo.project() else {
            return;
        };
        if silt_types::is_memory(&identity) {
            return;
        }
        if self.clones.get(&identity).map(PathBuf::as_path) == Some(repo.root()) {
            return;
        }
        if let Err(error) = self.store.remember_clone(&identity, repo.root()).await {
            warn!(%error, "could not remember the clone");
        }
        self.clones.insert(identity.clone(), repo.root().to_owned());
        self.follow_clone_to(repo.root(), &identity).await;
        self.share_workspace_homes();
    }

    /// Points a project's clone that is a managed checkout, as remembering
    /// one took them before, at the clone it was made from. The checkouts
    /// made in it stay where they are, as they hold work.
    async fn repair_checkouts_taken_for_clones(&mut self) {
        let taken: Vec<(String, PathBuf)> = self
            .clones
            .iter()
            .filter_map(|(project, path)| {
                let source = Repo::discover(path).ok()?.managed_source()?;
                Some((project.clone(), source.root().to_owned()))
            })
            .collect();
        for (project, source) in taken {
            info!(%project, clone = %source.display(), "a managed checkout was taken for the project's clone; using its clone");
            if let Err(error) = self.store.remember_clone(&project, &source).await {
                warn!(%error, "could not repair the project's clone");
            }
            self.clones.insert(project, source);
        }
    }

    /// Remembers a clone for each project a thread was recorded in that has
    /// none here, so its project can start threads: sessions imported before
    /// imports remembered their folder left none. The latest thread's folder
    /// wins, and a linked worktree (`.git` a file) is never taken as the clone.
    async fn remember_clones_threads_ran_in(&mut self) {
        let mut ran_in: Vec<(i64, String, PathBuf)> = self
            .threads
            .values()
            .filter(|thread| {
                !thread.repo.is_empty()
                    && !silt_types::is_chat(&thread.repo)
                    && !silt_types::is_memory(&thread.repo)
                    && !self.clones.contains_key(&thread.repo)
            })
            .filter(|thread| thread.repo_root.join(".git").is_dir() || silt_git::is_recorded_folder(&thread.repo_root))
            .map(|thread| (thread.created_ms, thread.repo.clone(), thread.repo_root.clone()))
            .collect();
        ran_in.sort_by_key(|(created_ms, ..)| std::cmp::Reverse(*created_ms));
        for (_, repo, root) in ran_in {
            if !self.clones.contains_key(&repo) {
                self.remember_clone(&root).await;
            }
        }
    }

    /// Whether this machine's user may write into `thread`: its owner or a
    /// collaborator, or anyone when there is no server.
    pub(crate) fn may_write(&self, thread: ThreadId) -> bool {
        let user = self.own_user(thread);
        let Some(record) = self.threads.get(&thread) else {
            return false;
        };
        user.is_empty() || record.owner.is_empty() || record.owner == user || self.collaborators.has(thread, &user)
    }

    async fn share(&mut self, selector: &str, user: &str, remove: bool) -> Result<String, CoreError> {
        let thread = self.find_thread(selector)?;
        let remote = self.server_for(thread)?;
        remote.share(thread, user, remove).await.map_err(|source| CoreError::Server { doing: "share the thread", source })?;
        let mut names = self.collaborators.of(thread);
        names.retain(|name| name != user);
        if !remove {
            names.push(user.to_owned());
        }
        self.collaborators.set(thread, names);
        let short = thread.short();
        Ok(if remove {
            format!("{user} no longer writes into thread {short}")
        } else {
            format!("{user} can now edit thread {short} with you")
        })
    }

    pub(crate) fn mount(&self, source: &Repo) -> Mount {
        let project = match source.remote_url("origin").ok().flatten() {
            Some(url) => silt_git::normalize_remote(&url),
            None => source.root().to_string_lossy().into_owned(),
        };
        let project: String = project.chars().map(|ch| if ch.is_ascii_alphanumeric() || ch == '.' { ch } else { '-' }).collect();
        Mount { source: source.root().to_owned(), shared: self.data_dir.join("linked").join(project.trim_matches('-')) }
    }

    /// The actor for this daemon's own deltas in one thread. Threads of a
    /// family grow concurrently, and an actor's deltas must form one chain.
    /// Notes that the agent running in `thread` wrote `artifact`, a doc or a
    /// sheet, this turn.
    fn agent_edited(&mut self, thread: &str, artifact: &str) {
        if let Ok(thread) = self.find_thread(thread)
            && let Some(run) = self.acp.get_mut(&thread)
        {
            run.edited.insert(artifact.to_owned());
        }
    }

    pub(crate) fn thread_actor(&self, thread: ThreadId) -> ActorId {
        self.actor.derive(thread.0)
    }

    /// The actor for what this daemon learns of a thread from its files that
    /// is no checkout's tree: git's commits, bundles and rewrites, and a tree
    /// imported later. The files' side writes as it, and the agent's side as
    /// [`Self::thread_actor`], so each actor's deltas stay one chain
    /// whichever side wrote last (ADR 0169). Derived from this machine's
    /// actor, not the thread's, which anyone who reads the thread knows
    /// (ADR 0016).
    pub(crate) fn files_actor(&self, thread: ThreadId) -> ActorId {
        self.actor.derive(FILES_ACTOR).derive(thread.0)
    }

    /// Starts a new thread in `from`'s family at `from`'s current head.
    pub(crate) async fn fork_thread(&mut self, from: ThreadId) -> Result<ThreadId, CoreError> {
        self.fork_thread_at(from, None, None).await
    }

    /// Starts a new thread in `from`'s family at `at`, by default `from`'s
    /// current head. A fork with its own `visibility` is registered with the
    /// server before it has a delta to push, so it is never visible to
    /// anyone else in between.
    pub(crate) async fn fork_thread_at(
        &mut self,
        from: ThreadId,
        at: Option<Frontier>,
        visibility: Option<Visibility>,
    ) -> Result<ThreadId, CoreError> {
        // A thread starts with a delta of its own actor's, the agent's
        // side's to write (ADR 0169).
        if self.side == Some(crate::log_hub::Side::Files) {
            return self
                .on_agent(move |agents| Box::pin(async move { agents.fork_thread_at(from, at, visibility).await }))
                .await?;
        }
        let source = self.threads[&from].clone();
        let fork = ThreadId(uuid::Uuid::now_v7().as_u128());
        let record = ThreadRecord { id: fork, created_ms: now_ms(), owner: self.own_user(from), ..source.clone() };
        match (&visibility, self.remote_for(from)) {
            (Some(_), Some(remote)) => remote
                .register_thread(&crate::sync::thread_info(&record), visibility, crate::sync::origin_url(&record))
                .await
                .map_err(|source| CoreError::Server { doing: "register the fork", source })?,
            _ => self.register_thread(&record),
        }
        self.store.create_thread(&record).await?;
        self.threads.insert(fork, record);
        let actor = self.thread_actor(fork);
        let family = self.families.get_mut(&source.family).expect("forked thread's family is loaded");
        let parents = at.unwrap_or_else(|| family.thread_head(from));
        let delta = family.delta(actor, fork, Author::User, now_ms(), parents, Op::Fork { from });
        family.apply(delta.clone(), &mut HashMap::new())?;
        self.persist(source.family, &[delta]).await?;
        Ok(fork)
    }
}

/// The characters a delta's text base brings to its file, counted as the
/// delta's insert: a new text file is a base rather than an insert of its
/// text (ADR 0146).
pub(crate) fn based_chars(bases: &mut dyn BaseText, op: &Op) -> usize {
    match op {
        Op::Create { content: silt_log::Content::TextBlob(hash), .. }
        | Op::SetContent { content: silt_log::Content::TextBlob(hash), .. } => {
            bases.text(Base::Blob(*hash)).map_or(0, |text| text.chars().count())
        }
        _ => 0,
    }
}

pub(crate) fn touched_inode(delta: &Delta) -> Option<InodeId> {
    match &delta.op {
        Op::Create { .. } => Some(InodeId(delta.span.first())),
        Op::Move { inode, .. }
        | Op::Delete { inode }
        | Op::Text { inode, .. }
        | Op::SetContent { inode, .. }
        | Op::SetExecutable { inode, .. } => Some(*inode),
        Op::Conv(_)
        | Op::Git(_)
        | Op::Lease { .. }
        | Op::Fork { .. }
        | Op::Merge { .. }
        | Op::Mr(_)
        | Op::Comment(_)
        | Op::Page(_) => None,
    }
}

/// Whether a file's modification time can be trusted to change with its
/// bytes. File times tick coarsely, so two quick writes can share one; a
/// recent time isn't trusted, as git doesn't.
/// Files read, hashed and stored at once, off the core.
fn parallel_reads() -> usize {
    std::thread::available_parallelism().map_or(4, std::num::NonZero::get).clamp(2, 8)
}

/// Runs `jobs` on blocking threads, [`parallel_reads`] at a time, giving
/// their results in order.
fn on_blocking_threads<T: Send + 'static>(
    jobs: impl IntoIterator<Item = impl FnOnce() -> T + Send + 'static>,
) -> impl Stream<Item = Result<T, tokio::task::JoinError>> + Unpin {
    futures_util::stream::iter(jobs).map(tokio::task::spawn_blocking).buffered(parallel_reads())
}

/// What the thread has of a file [`look`] looks at.
#[derive(Clone, Copy)]
pub(crate) struct Looking {
    /// Whether the checkout's file system keeps the executable bit.
    pub(crate) modes_count: bool,
    /// Git's blob, when the thread has the file as git has it.
    pub(crate) git: Option<GitOid>,
    /// The thread has it unrecorded, over the record limit.
    pub(crate) unread: bool,
    pub(crate) limit: RecordLimit,
}

/// What capture finds at `path`, on a blocking thread: a file of the same
/// size and modification time as recorded is unchanged, without reading
/// it, which a rescan would do for every file. With it, the text base it
/// stored, if it stored one.
pub(crate) fn look(
    root: &Path,
    path: &str,
    entry: Option<&DiskEntry>,
    looking: Looking,
    blobs: &silt_store::BlobStore,
    progress: &disk::Progress,
) -> std::io::Result<(Scan, Option<BlobHash>)> {
    let stat = disk::stat(root, path).ok().flatten();
    // `chmod` leaves the size, the modification time and the bytes as they
    // were, so only the mode says the file changed.
    let mode_changed =
        looking.modes_count && entry.zip(stat).is_some_and(|(entry, (_, _, executable))| entry.executable != executable);
    if let (Some(entry), Some((size, mtime_ns, _))) = (entry, stat)
        && !mode_changed
        && entry.size == size
        && entry.mtime_ns == mtime_ns
    {
        // One over the limit has only its stat to compare, recent or not,
        // and one left unread under a limit raised since is read now.
        let over = looking.unread && looking.limit.exceeded_by(size);
        let newly_under = looking.unread && !over;
        if (over || settled(mtime_ns, now_ms())) && !newly_under {
            return Ok((Scan::Known { size, mtime_ns }, None));
        }
    }
    let known = entry.filter(|_| !mode_changed).and_then(|entry| entry.hash);
    let scan = disk::scan_with(root, path, known, looking.git, looking.limit, blobs, progress)?;
    // Text git doesn't track, new to this checkout, becomes a text base: one
    // kept as a file is stored here, off the core, as a binary is, rather
    // than when its batch is stored (ADR 0146). One kept as a row is stored
    // with its batch (ADR 0152), and so is one a clean filter changes.
    if entry.is_none()
        && looking.git.is_none()
        && let Scan::Found(Scanned { body: Body::Text(text), .. }) = &scan
        && !blobs.keeps_as_row(text.len())
    {
        let stored = blobs.put_blocking(text)?;
        return Ok((scan, Some(stored)));
    }
    Ok((scan, None))
}

/// The files a scan of a checkout reads, in order.
pub(crate) struct Planned {
    pub(crate) worklist: Vec<String>,
    /// A `.gitignore` among them changed, so the whole checkout is compared
    /// after.
    pub(crate) ignores_changed: bool,
    /// Those of them as recorded, there only as they changed too recently
    /// for that to be trusted.
    pub(crate) unsettled: HashSet<String>,
}

/// What [`Core::list_changes`] found, for [`Core::plan_listed`].
pub(crate) struct Changes {
    pub(crate) worklist: Vec<String>,
    /// Those git just listed, so they are there.
    pub(crate) listed: HashSet<String>,
    pub(crate) ignores_changed: bool,
    pub(crate) unsettled: HashSet<String>,
    /// The size of each new file, as listed.
    pub(crate) new_sizes: HashMap<String, u64>,
}

/// Recorded files gone from disk, by content and size.
pub(crate) type Vanished = BTreeMap<(BlobHash, u64), Vec<String>>;

/// A file found at `to` holding what `from`, gone, held.
pub(crate) struct Move {
    pub(crate) from: String,
    pub(crate) to: String,
    pub(crate) hash: BlobHash,
}

/// Files staged at most, and text bytes, before a batch is stored.
const BATCH_FILES: usize = 256;
const BATCH_BYTES: usize = 32 << 20;

/// What a batch of files read for capture changed, until it's stored.
#[derive(Default)]
pub(crate) struct Captured {
    deltas: Vec<Delta>,
    actions: Vec<DiskAction>,
    /// The files whose records go with the deltas.
    paths: Vec<String>,
    /// Those the deltas changed.
    touched: Vec<String>,
    /// Those to read again.
    again: Vec<String>,
    /// What was read, for the folder's records (#333).
    found: Vec<(String, silt_store::FolderFile)>,
    /// The text bases the deltas name.
    bases: Vec<TextBase>,
    bytes: usize,
}

impl Captured {
    fn is_full(&self) -> bool {
        self.paths.len() >= BATCH_FILES || self.bytes >= BATCH_BYTES
    }
}

/// The hash a checkout's record of a file stands for. A file not read,
/// listed as matching its version or over the record limit, is taken to
/// hold what's there now while its size and modification time are as
/// recorded, as a scan takes it to be unchanged.
fn recorded_hash(entry: Option<&DiskEntry>, current: Option<&disk::Hashed>) -> Option<BlobHash> {
    let entry = entry?;
    entry.hash.or_else(|| {
        current.filter(|current| current.size == entry.size && current.mtime_ns == entry.mtime_ns).map(|current| current.hash)
    })
}

pub(crate) fn stored_entry(entry: &DiskEntry) -> silt_store::DiskFile {
    silt_store::DiskFile {
        inode: entry.inode.0,
        hash: entry.hash,
        size: entry.size,
        mtime_ns: entry.mtime_ns,
        executable: entry.executable,
        version: entry.version.clone(),
    }
}

fn settled(mtime_ns: i64, now_ms: i64) -> bool {
    mtime_ns != 0 && mtime_ns < (now_ms - SETTLE_MS).saturating_mul(1_000_000)
}

/// What was found at a path that changed in a checkout.
enum Probe {
    /// The checkout's root, with the files under it.
    Root(Vec<ListedFile>),
    /// Another directory, with the files under it.
    Dir(Vec<ListedFile>),
    File(String),
    Gone(String),
}

/// The files to look at again after changes at `probes`, and which of them
/// git listed. A listed file is left out when `maybe_changed` says it is as
/// recorded. A rescan of the root also looks at every file recorded on disk
/// or in the thread (`recorded` and `thread_paths`, each sorted) that wasn't
/// listed, and a path that is gone takes the
/// recorded files under it along, since either may have disappeared.
fn candidates<'a>(
    probes: Vec<Probe>,
    recorded: impl Iterator<Item = &'a String> + Clone,
    thread_paths: impl Iterator<Item = &'a str>,
    is_dir: impl Fn(&str) -> bool,
    mut maybe_changed: impl FnMut(&ListedFile) -> bool,
) -> Candidates {
    let mut paths = Vec::new();
    if probes.iter().any(|probe| matches!(probe, Probe::Root(_))) {
        let mut listed: Vec<&str> = probes
            .iter()
            .flat_map(|probe| match probe {
                Probe::Root(files) | Probe::Dir(files) => files.as_slice(),
                Probe::File(_) | Probe::Gone(_) => &[],
            })
            .map(|file| file.path.as_str())
            .collect();
        listed.sort_unstable();
        paths.extend(unlisted(recorded.clone().map(String::as_str), &listed).into_iter().map(str::to_owned));
        // Directories are never listed, so only what wasn't is asked.
        paths.extend(unlisted(thread_paths, &listed).into_iter().filter(|path| !is_dir(path)).map(str::to_owned));
    }
    let mut listed = HashSet::new();
    for probe in probes {
        match probe {
            Probe::Root(files) | Probe::Dir(files) => {
                for file in files.into_iter().filter(|file| maybe_changed(file)) {
                    listed.insert(file.path.clone());
                    paths.push(file.path);
                }
            }
            Probe::File(path) => paths.push(path),
            Probe::Gone(path) => {
                let prefix = format!("{path}/");
                paths.extend(recorded.clone().filter(|recorded| recorded.starts_with(&prefix)).cloned());
                paths.push(path);
            }
        }
    }
    paths.sort();
    paths.dedup();
    Candidates { paths, listed }
}

/// Paths to look at, and those git ignores.
struct Sorted {
    paths: Vec<String>,
    ignored: Vec<String>,
}

struct Candidates {
    paths: Vec<String>,
    /// Those of `paths` git listed, so they are there.
    listed: HashSet<String>,
}

/// A checkout's recorded entries, looked up in order by walking them
/// alongside, as a listing of the whole checkout asks for each in turn.
struct Recorded<'a> {
    entries: &'a BTreeMap<String, DiskEntry>,
    walk: std::iter::Peekable<std::collections::btree_map::Iter<'a, String, DiskEntry>>,
    /// The last entry walked past.
    passed: Option<&'a str>,
}

impl<'a> Recorded<'a> {
    fn new(entries: &'a BTreeMap<String, DiskEntry>) -> Self {
        Self { entries, walk: entries.iter().peekable(), passed: None }
    }

    fn get(&mut self, path: &str) -> Option<&'a DiskEntry> {
        // Asked out of order, it looks the path up instead.
        if self.passed.is_some_and(|passed| passed >= path) {
            return self.entries.get(path);
        }
        while let Some((recorded, _)) = self.walk.next_if(|(recorded, _)| recorded.as_str() < path) {
            self.passed = Some(recorded);
        }
        self.walk.peek().filter(|(recorded, _)| recorded.as_str() == path).map(|(_, entry)| *entry)
    }
}

/// The paths of `paths` that aren't in `listed`, both sorted: walked side by
/// side, as a whole checkout's tens of thousands would be slow to hash.
fn unlisted<'a>(paths: impl Iterator<Item = &'a str>, listed: &[&str]) -> Vec<&'a str> {
    let mut at = 0;
    paths
        .filter(|path| {
            while listed.get(at).is_some_and(|listed| listed < path) {
                at += 1;
            }
            listed.get(at) != Some(path)
        })
        .collect()
}

/// Threads whose lease `deltas` moved to a device other than `device`. The
/// lease with the highest epoch holds, so an older one arriving late moves
/// nothing.
fn moved_threads(deltas: &[Delta], device: DeviceId, holder: impl Fn(ThreadId) -> Option<DeviceId>) -> Vec<ThreadId> {
    let mut leased: Vec<ThreadId> =
        deltas.iter().filter(|delta| matches!(delta.op, Op::Lease { .. })).map(|delta| delta.thread).collect();
    leased.sort();
    leased.dedup();
    leased.retain(|thread| holder(*thread).is_some_and(|holder| holder != device));
    leased
}

/// What a hook capturing in its own process will do with its checkout, to
/// start on other threads while its family loads (ADR 0034).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Ahead {
    /// Compare the whole checkout, which lists its worktree.
    pub(crate) compares: bool,
    /// Record changed files, which needs to know how their filters work.
    pub(crate) records: bool,
}

/// What the store says a checkout's files on disk were last recorded as.
pub(crate) async fn stored_entries(store: &Store, checkout: CheckoutId) -> Result<BTreeMap<String, DiskEntry>, CoreError> {
    Ok(store
        .disk_files(checkout)
        .await?
        .into_iter()
        .map(|(path, file)| {
            (
                path,
                DiskEntry {
                    inode: InodeId(file.inode),
                    hash: file.hash,
                    size: file.size,
                    mtime_ns: file.mtime_ns,
                    executable: file.executable,
                    version: file.version,
                },
            )
        })
        .collect())
}

/// Redacts the secrets in this process's environment and in the data
/// directory's `secrets` file, with this machine's key (ADR 0123).
pub(crate) fn redactor(data_dir: &Path) -> Redactor {
    let file = data_dir.join("secrets");
    let secrets = silt_redact::read_secrets_file(&file).unwrap_or_else(|error| {
        warn!(%error, path = %file.display(), "could not read the secrets file; its secrets are not redacted");
        Vec::new()
    });
    Redactor::from_env(redaction_key(data_dir)).with(secrets)
}

/// This machine's redaction key, else one for this run alone: placeholders
/// then differ after a restart, which costs nothing but their sameness.
fn redaction_key(data_dir: &Path) -> silt_redact::RedactionKey {
    silt_redact::RedactionKey::load_or_create(&data_dir.join(silt_redact::KEY_FILE)).unwrap_or_else(|error| {
        warn!(error = %crate::protocol::error_chain(&error), "could not keep a redaction key; using one for this run");
        silt_redact::RedactionKey::generate().expect("the system's random number generator works")
    })
}

/// Answers `reply` once `call`, a call to the server, is done, off the event
/// loop: a slow server then holds up only this request.
/// The most of a doc's page printed to a PDF, in bytes.
const DOC_PDF_HTML_BYTES: usize = 8 << 20;

fn answer_later<T, F>(reply: oneshot::Sender<Response>, call: Result<F, CoreError>)
where
    T: serde::Serialize,
    F: Future<Output = Result<T, CoreError>> + Send + 'static,
{
    match call {
        Ok(call) => {
            tokio::spawn(async move {
                let _ = reply.send(to_response(call.await));
            });
        }
        Err(error) => {
            let _ = reply.send(Response::error(error));
        }
    }
}

pub(crate) fn to_response<T: serde::Serialize>(result: Result<T, CoreError>) -> Response {
    match result {
        Ok(value) => Response::ok(value),
        Err(error) => Response::failure(&error),
    }
}

/// What tells one file at a path from another put there since: an install
/// may keep the modification time it shipped with, but not the creation
/// time, where the file system keeps one, and the size too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExeStamp {
    created: Option<SystemTime>,
    modified: Option<SystemTime>,
    len: u64,
}

impl ExeStamp {
    pub(crate) fn of(path: &Path) -> Option<Self> {
        let metadata = std::fs::metadata(path).ok()?;
        Some(Self { created: metadata.created().ok(), modified: metadata.modified().ok(), len: metadata.len() })
    }
}

impl Core {
    /// Tells the front door what it answers from of this core (ADR 0169).
    pub(crate) fn tell_front(&self) {
        let working = self.acp.values().filter(|run| run.working()).count();
        self.front.told(working, self.clones.values().cloned());
    }

    /// Hands a restart asked for while agents worked to `silt daemon
    /// restart` once none does. That stops this daemon and starts the new
    /// one, or asks again if an agent started meanwhile.
    pub(crate) fn restart_if_idle(&mut self) {
        if !self.front.restart_wanted() || self.acp.values().any(crate::acp::AcpRun::working) {
            return;
        }
        let Some(exe) = self.front.take_restart() else {
            return;
        };
        let mut command = std::process::Command::new(&exe);
        command.args(["daemon", "restart"]).current_dir("/").stdin(std::process::Stdio::null());
        match silt_os::spawn_detached(&mut command) {
            Ok(()) => tracing::info!(exe = %exe.display(), "no agent works now; restarting on the build asked for"),
            Err(error) => warn!(%error, exe = %exe.display(), "could not restart the daemon; `silt daemon restart` does"),
        }
    }
}

impl CoreError {
    /// Whether a delta was refused for not descending from its own actor's
    /// last one in the log.
    fn breaks_its_actors_chain(&self) -> bool {
        use silt_crdt::CausalError::BrokenActorChain;
        use silt_log::LogError::Causal;
        matches!(
            self,
            Self::Log(Causal(BrokenActorChain { .. }))
                | Self::Bridge(silt_checkout::BridgeError::Log(Causal(BrokenActorChain { .. })))
        )
    }
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use silt_types::{DeltaSpan, Lamport};

    use super::*;

    #[test]
    fn a_rescan_looks_at_what_changed_and_what_may_be_gone() {
        let recorded = ["a/one".to_owned(), "a/two".to_owned(), "ab".to_owned(), "b".to_owned()];
        let found = candidates(
            vec![Probe::Gone("a".into()), Probe::File("c".into()), Probe::Dir(listed(&["d/x"]))],
            recorded.iter(),
            ["thread-only"].into_iter(),
            |_| false,
            |_| true,
        );
        assert_eq!(found.paths, ["a", "a/one", "a/two", "c", "d/x"]);
        assert_eq!(found.listed, HashSet::from(["d/x".to_owned()]));
        let root = candidates(
            vec![Probe::Root(listed(&["new", "b"]))],
            recorded.iter(),
            ["a-dir", "b", "thread-only"].into_iter(),
            |path| path == "a-dir",
            |_| true,
        );
        assert_eq!(root.paths, ["a/one", "a/two", "ab", "b", "new", "thread-only"]);
    }

    #[test]
    fn a_rescan_leaves_out_listed_files_as_recorded() {
        let recorded = ["gone".to_owned(), "same".to_owned()];
        let root = candidates(
            vec![Probe::Root(listed(&["new", "same", "touched"]))],
            recorded.iter(),
            ["same", "thread-only"].into_iter(),
            |_| false,
            |file| file.path != "same",
        );
        assert_eq!(root.paths, ["gone", "new", "thread-only", "touched"]);
        assert_eq!(root.listed, HashSet::from(["new".to_owned(), "touched".to_owned()]));
    }

    #[test]
    fn recorded_entries_are_found_in_order_or_not() {
        let entry = |size| DiskEntry {
            inode: InodeId(silt_types::DeltaId::new(ActorId(1), Lamport(size))),
            hash: Some(BlobHash([0; 32])),
            size,
            mtime_ns: 0,
            executable: false,
            version: Frontier::default(),
        };
        let entries: BTreeMap<String, DiskEntry> =
            [("a", 1), ("c", 3), ("e", 5)].map(|(path, size)| (path.to_owned(), entry(size))).into();
        let mut recorded = Recorded::new(&entries);
        let size = |found: Option<&DiskEntry>| found.map(|entry| entry.size);
        assert_eq!(size(recorded.get("a")), Some(1));
        assert_eq!(size(recorded.get("b")), None);
        assert_eq!(size(recorded.get("e")), Some(5));
        assert_eq!(size(recorded.get("c")), Some(3), "asked out of order");
        assert_eq!(size(recorded.get("f")), None);
    }

    fn listed(paths: &[&str]) -> Vec<ListedFile> {
        paths.iter().map(|path| ListedFile { path: (*path).to_owned(), stat: None, executable: false }).collect()
    }

    /// The most memory this process held at once since `reset_peak`, where
    /// the system says.
    fn peak_memory() -> Option<u64> {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        let line = status.lines().find(|line| line.starts_with("VmHWM:"))?;
        Some(line.split_whitespace().nth(1)?.parse::<u64>().ok()? * 1024)
    }

    fn reset_peak() {
        let _ = std::fs::write("/proc/self/clear_refs", "5");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_file_larger_than_capture_may_hold_is_streamed_while_views_are_answered() {
        const SIZE: u64 = 1 << 30;
        const ALLOWED: u64 = 384 << 20;
        let (data, repo) = (tempfile::tempdir().expect("temp dir"), tempfile::tempdir().expect("temp dir"));
        let git = std::process::Command::new("git").args(["init", "-q"]).current_dir(repo.path()).status();
        assert!(git.expect("git").success());
        // Sparse: it takes no room on disk, nor in the blob store.
        let image = std::fs::File::create(repo.path().join("disk.img")).expect("creates");
        image.set_len(SIZE).expect("sizes");
        std::io::Write::write_all(&mut &image, b"boot").expect("writes");
        drop(image);
        std::fs::write(repo.path().join("notes.md"), "beside it\n").expect("writes");
        // Under the record limit, so it's read.
        let mut workspaces = silt_workspace::Workspaces::single(None);
        workspaces.workspaces[0].defaults.record_limit_mib = Some(2048);
        crate::workspaces::save(data.path(), &workspaces).expect("saves");
        let store = Store::open(data.path()).await.expect("opens");
        let (events, _inbox) = mpsc::unbounded_channel();
        let mut core = Core::load(store, ActorId(1), data.path(), events).await.expect("loads");

        // A page asks for the thread listing every 10 ms meanwhile.
        let views = core.views.sender.clone();
        let asking = tokio::spawn(async move {
            let mut waits = Vec::new();
            loop {
                let (reply, answer) = oneshot::channel();
                let asked = Instant::now();
                if views.send(Event::Request(Request::Threads, reply)).is_err() || answer.await.is_err() {
                    return waits;
                }
                waits.push((asked, asked.elapsed()));
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        reset_peak();
        let started = Instant::now();
        let created = core.create_thread(repo.path(), false, true, None).await.expect("captures");
        let (ended, took) = (Instant::now(), started.elapsed());
        let peak = peak_memory();

        let family = core.families.get(&created.family).expect("held");
        let view = family.thread_view(created.thread);
        let inode = view.paths()["disk.img"];
        let Some(silt_log::FileView::Blob(hash)) = family.file(inode) else {
            panic!("a large file is a blob");
        };
        assert_eq!(core.store.blobs().size(hash), Some(SIZE));
        assert!(view.paths().contains_key("notes.md"));
        if let Some(peak) = peak {
            assert!(peak < ALLOWED, "held {} MiB at most to read a {} MiB file", peak >> 20, SIZE >> 20);
        }

        drop(core);
        let waits: Vec<Duration> =
            asking.await.expect("asks").into_iter().filter(|(asked, _)| *asked < ended).map(|(_, wait)| wait).collect();
        let longest = waits.iter().max().copied().unwrap_or_default();
        assert!(waits.len() > 1, "views were answered while the file was read");
        assert!(longest < took / 2, "a view waited {longest:?} of the {took:?} capture took");
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(["-c", "user.name=test", "-c", "user.email=test@example.invalid"])
            .args(args)
            .current_dir(dir)
            .status();
        assert!(status.expect("git").success(), "git {args:?}");
    }

    #[tokio::test]
    async fn a_page_opened_from_a_clone_not_known_yet_has_the_core_remember_it() {
        let (data, clone) = (tempfile::tempdir().expect("temp dir"), tempfile::tempdir().expect("temp dir"));
        git(clone.path(), &["init", "-q", "-b", "main"]);
        git(clone.path(), &["remote", "add", "origin", "https://example.invalid/opened.git"]);
        let root = silt_os::canonicalize(clone.path()).expect("canonical");
        let store = Store::open(data.path()).await.expect("opens");
        let (events, mut inbox) = mpsc::unbounded_channel();
        let mut core = Core::load(store, ActorId(1), data.path(), events).await.expect("loads");

        // Asked at the front door, which takes no turn of the core.
        let url = core.front.open_web(Some(root.clone()), false).await.expect("opens");
        assert!(url.contains("?project="), "{url}");
        assert!(core.clones.is_empty(), "the core hasn't had its turn");
        let mut remembered = false;
        while let Ok(event) = inbox.try_recv() {
            if let Event::RememberClone { cwd } = event {
                core.remember_clone(&cwd).await;
                remembered = true;
            }
        }
        assert!(remembered, "the core is told");
        assert_eq!(core.clones.get("example.invalid/opened"), Some(&root));

        // Asked of the core, as a request wrapped for a server is, it's
        // remembered before the answer.
        let other = tempfile::tempdir().expect("temp dir");
        git(other.path(), &["init", "-q", "-b", "main"]);
        git(other.path(), &["remote", "add", "origin", "https://example.invalid/other.git"]);
        let (reply, answer) = oneshot::channel();
        core.request(Request::OpenWeb { cwd: Some(other.path().to_owned()), once: false }, reply).await;
        assert!(matches!(answer.await, Ok(Response::Ok { data }) if data.as_str().is_some_and(|url| url.contains("?project="))));
        assert!(core.clones.contains_key("example.invalid/other"));
    }

    #[tokio::test]
    async fn a_session_started_in_a_managed_checkout_is_its_clones_and_nests_nothing() {
        let (data, clone) = (tempfile::tempdir().expect("temp dir"), tempfile::tempdir().expect("temp dir"));
        git(clone.path(), &["init", "-q", "-b", "main"]);
        git(clone.path(), &["remote", "add", "origin", "https://example.invalid/nest.git"]);
        std::fs::write(clone.path().join("README.md"), "hello\n").expect("writes");
        git(clone.path(), &["add", "."]);
        git(clone.path(), &["commit", "-q", "-m", "init"]);
        let root = silt_os::canonicalize(clone.path()).expect("canonical");
        let store = Store::open(data.path()).await.expect("opens");
        let (events, _inbox) = mpsc::unbounded_channel();
        let mut core = Core::load(store, ActorId(1), data.path(), events).await.expect("loads");
        let first = core.create_thread(&root, true, true, None).await.expect("first thread");
        assert!(first.checkout.starts_with(root.join(".silt/checkouts")));
        std::fs::write(first.checkout.join("work.md"), "work\n").expect("writes");
        git(&first.checkout, &["add", "."]);
        git(&first.checkout, &["commit", "-q", "-m", "work in the checkout"]);

        let beside = core.create_thread(&first.checkout, true, true, None).await.expect("from inside the checkout");
        let project = "example.invalid/nest";
        assert_eq!(core.clones.get(project), Some(&root), "the clone stays the project's");
        assert_eq!(core.threads[&beside.thread].repo_root, root);
        assert_eq!(beside.checkout.parent(), first.checkout.parent(), "made beside it, not in it");
        assert!(beside.checkout.join("work.md").exists(), "from what's checked out where it started");
        assert!(!first.checkout.join(".silt").exists());

        let here = core.create_thread(&first.checkout, false, true, None).await.expect("working in the checkout");
        assert_eq!(here.checkout, first.checkout);
        assert_eq!(core.threads[&here.thread].repo_root, root);
        assert_eq!(core.clone_of(here.thread).expect("a clone"), root);

        // As earlier versions left it: the checkout remembered as the clone.
        core.store.remember_clone(project, &first.checkout).await.expect("remembers");
        drop(core);
        let store = Store::open(data.path()).await.expect("opens");
        let (events, _inbox) = mpsc::unbounded_channel();
        let core = Core::load(store, ActorId(1), data.path(), events).await.expect("loads");
        assert_eq!(core.clones.get(project), Some(&root), "repaired");
        let stored: HashMap<String, PathBuf> = core.store.clones().await.expect("reads").into_iter().collect();
        assert_eq!(stored.get(project), Some(&root));
    }

    #[tokio::test]
    async fn unchanged_files_git_has_are_neither_stored_nor_recorded_and_a_touch_is_noted() {
        let (data, repo) = (tempfile::tempdir().expect("temp dir"), tempfile::tempdir().expect("temp dir"));
        git(repo.path(), &["init", "-q", "-b", "main"]);
        let logo: Vec<u8> = (0..4096u32).map(|n| (n % 7) as u8).collect();
        std::fs::write(repo.path().join("logo.png"), &logo).expect("writes");
        let long = "a line of a long generated file\n".repeat(silt_checkout::TEXT_LIMIT / 32 + 1024);
        std::fs::write(repo.path().join("schema.sql"), &long).expect("writes");
        std::fs::write(repo.path().join("README.md"), "hello\n").expect("writes");
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-q", "-m", "assets"]);
        let store = Store::open(data.path()).await.expect("opens");
        let (events, _inbox) = mpsc::unbounded_channel();
        let mut core = Core::load(store, ActorId(1), data.path(), events).await.expect("loads");
        let created = core.create_thread(repo.path(), false, true, None).await.expect("captures");

        assert!(core.store.blobs().list().await.expect("lists").is_empty(), "git's copies aren't stored again");
        let family = core.families.get(&created.family).expect("held");
        let changed: Vec<_> =
            family.log().iter().filter(|delta| matches!(delta.op, Op::SetContent { .. } | Op::Text { .. })).collect();
        assert!(changed.is_empty(), "nothing is recorded as changed: {changed:?}");
        let view = family.thread_view(created.thread);
        for path in ["logo.png", "schema.sql"] {
            assert!(matches!(family.file(view.paths()[path]), Some(silt_log::FileView::GitText(_))), "{path} is git's");
        }

        // Touched, its bytes as they were: noted, so the next look doesn't read it.
        let touched = std::time::SystemTime::now() - Duration::from_secs(3600);
        for path in ["logo.png", "schema.sql"] {
            let file = std::fs::File::options().write(true).open(repo.path().join(path)).expect("opens");
            file.set_modified(touched).expect("touches");
        }
        core.rescan(created.checkout_id).await.expect("rescans");
        let checkout = core.checkout(created.checkout_id).expect("held");
        let stored = core.store.disk_files(created.checkout_id).await.expect("reads");
        for path in ["logo.png", "schema.sql"] {
            let mtime_ns = silt_git::mtime_ns(&std::fs::metadata(repo.path().join(path)).expect("stats"));
            assert_eq!(checkout.bridge.entries()[path].mtime_ns, mtime_ns, "{path}'s record has its new time");
            assert_eq!(stored[path].mtime_ns, mtime_ns, "and so does the store's");
        }
        let family = core.families.get(&created.family).expect("held");
        assert!(!family.log().iter().any(|delta| matches!(delta.op, Op::SetContent { .. } | Op::Text { .. })));
        assert!(core.store.blobs().list().await.expect("lists").is_empty());
    }

    #[tokio::test]
    async fn a_watchers_rescan_leaves_recent_files_as_recorded_for_one_look_once_settled() {
        let (data, repo) = (tempfile::tempdir().expect("temp dir"), tempfile::tempdir().expect("temp dir"));
        git(repo.path(), &["init", "-q", "-b", "main"]);
        std::fs::write(repo.path().join("a.txt"), "before").expect("writes");
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-q", "-m", "a"]);
        let store = Store::open(data.path()).await.expect("opens");
        let (events, _inbox) = mpsc::unbounded_channel();
        let mut core = Core::load(store, ActorId(1), data.path(), events).await.expect("loads");
        let created = core.create_thread(repo.path(), true, true, None).await.expect("captures");
        let id = created.checkout_id;
        let root = core.checkout(id).expect("held").record.path.clone();
        let as_head = |core: &Core| {
            let family = core.families.get(&created.family).expect("held");
            let view = family.thread_view(created.thread);
            matches!(family.file(view.paths()["a.txt"]), Some(silt_log::FileView::GitText(_)))
        };
        assert!(as_head(&core), "the checkout's file is recorded as git has it");

        // Rewritten within the time a stat can't be trusted for, keeping
        // the size and modification time: only reading would tell.
        let file = root.join("a.txt");
        let modified = std::fs::metadata(&file).expect("stats").modified().expect("mtime");
        std::fs::write(&file, "after!").expect("rewrites");
        std::fs::File::options().write(true).open(&file).expect("opens").set_modified(modified).expect("touches");

        core.changed(id, vec![root.clone()], Instant::now(), true).await;
        assert!(as_head(&core), "left for a look once it has settled");
        assert!(core.settling.contains(&id));
        core.changed(id, vec![root], Instant::now(), true).await;
        assert!(!as_head(&core), "that look reads what's still recent");
        assert!(!core.settling.contains(&id));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_file_made_executable_with_its_bytes_unchanged_is_recorded() {
        let (data, repo) = (tempfile::tempdir().expect("temp dir"), tempfile::tempdir().expect("temp dir"));
        git(repo.path(), &["init", "-q", "-b", "main"]);
        // Long settled, so only the mode can tell the files changed.
        let written = std::time::SystemTime::now() - Duration::from_secs(3600);
        for path in ["build.sh", "deploy.sh"] {
            std::fs::write(repo.path().join(path), "echo hi\n").expect("writes");
            let file = std::fs::File::options().write(true).open(repo.path().join(path)).expect("opens");
            file.set_modified(written).expect("touches");
        }
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-q", "-m", "scripts"]);
        let store = Store::open(data.path()).await.expect("opens");
        let (events, _inbox) = mpsc::unbounded_channel();
        let mut core = Core::load(store, ActorId(1), data.path(), events).await.expect("loads");
        let created = core.create_thread(repo.path(), false, true, None).await.expect("captures");
        let executable = |core: &Core, path: &str| {
            let family = core.families.get(&created.family).expect("held");
            let view = family.thread_view(created.thread);
            view.is_executable(view.paths()[path])
        };
        assert!(!executable(&core, "build.sh") && !executable(&core, "deploy.sh"));

        for path in ["build.sh", "deploy.sh"] {
            silt_os::make_executable(&repo.path().join(path)).expect("chmod +x");
            let mtime_ns = silt_git::mtime_ns(&std::fs::metadata(repo.path().join(path)).expect("stats"));
            assert_eq!(core.checkout(created.checkout_id).expect("held").bridge.entries()[path].mtime_ns, mtime_ns);
        }
        // A watcher names the file under the checkout's root, which is the
        // canonical path (macOS's temporary folders are behind a link); a
        // rescan finds it in git's listing.
        let root = core.checkout(created.checkout_id).expect("held").record.path.clone();
        core.ingest_paths(created.checkout_id, vec![root.join("build.sh")]).await.expect("ingests");
        assert!(executable(&core, "build.sh"), "a named file's new mode is recorded");
        core.rescan(created.checkout_id).await.expect("rescans");
        assert!(executable(&core, "deploy.sh"), "and so is a listed one's");
        let family = core.families.get(&created.family).expect("held");
        let changed: Vec<_> =
            family.log().iter().filter(|delta| matches!(delta.op, Op::SetContent { .. } | Op::Text { .. })).collect();
        assert!(changed.is_empty(), "only the modes changed: {changed:?}");
    }

    #[test]
    fn only_threads_leased_elsewhere_move() {
        let (here, there) = (DeviceId(1), DeviceId(2));
        let lease = |thread: u128, device: DeviceId| Delta {
            span: DeltaSpan::new(ActorId(1), Lamport(thread as u64), 1),
            parents: Frontier::default(),
            thread: ThreadId(thread),
            author: Author::User,
            time_ms: 0,
            op: Op::Lease { device, epoch: 1 },
        };
        let deltas = [lease(1, there), lease(1, there), lease(2, here), lease(3, there)];
        // Thread 3's newer lease is held here, so the one arriving late moves nothing.
        let holder = |thread: ThreadId| Some(if thread.0 == 1 { there } else { here });
        assert_eq!(moved_threads(&deltas, here, holder), [ThreadId(1)]);
    }
}
