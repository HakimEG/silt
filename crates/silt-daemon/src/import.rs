//! Importing the sessions agents already have on disk, each into a thread
//! of its own kept on this machine until sent (ADR 0043).

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use silt_agents::{Agent, Capture, Found, OnDisk, complete_lines_ending};
use silt_checkout::{ImportFile, import};
use silt_git::{FileMode, Repo};
use silt_log::{Delta, Family};
use silt_store::{CheckoutId, ImportRecord, SearchRow, SessionRecord, ThreadRecord};
use silt_types::{FamilyId, ThreadId};

use tokio::sync::oneshot;

use crate::core::{Core, CoreError, Event, now_ms};
use crate::homes::Home;
use crate::protocol::{BusEvent, FoundFolder, FoundSessions, ImportCandidate, ImportedThread, Response, Sent, error_chain};
use crate::remote::Remote;
use crate::sessions::{Session, resolve_agent};

/// An import from the web UI under way: the sessions still to import, how
/// many there were, how many threads it made, and the sessions it couldn't
/// import.
pub(crate) struct ImportRun {
    left: VecDeque<ImportCandidate>,
    total: usize,
    made: usize,
    failed: Vec<String>,
}

/// Records staged before they are stored in one write.
const BATCH: usize = 4096;

impl From<(&str, OnDisk)> for ImportCandidate {
    fn from((agent, found): (&str, OnDisk)) -> Self {
        Self { agent: agent.to_owned(), id: found.id, transcript: found.transcript, cwd: found.cwd, started_ms: found.started_ms }
    }
}

/// The sessions on disk not yet recorded or imported, of `agent` or of
/// every agent, that ran under one of `paths` or anywhere without any.
/// Free of the core, as listing every agent's sessions takes seconds.
async fn candidates(
    store: &silt_store::Store,
    clones: &[PathBuf],
    paths: &[PathBuf],
    agent: Option<&str>,
) -> Result<Vec<ImportCandidate>, CoreError> {
    let agents: Vec<&'static dyn Agent> = match agent {
        Some(name) => vec![resolve_agent(name)?],
        None => silt_agents::AGENTS.to_vec(),
    };
    let paths: Vec<PathBuf> = paths.iter().map(|path| silt_os::canonicalize(path).unwrap_or_else(|_| path.clone())).collect();
    let known = known_sessions(store).await?;
    let mut found: Vec<ImportCandidate> = Vec::new();
    // Agents listed per directory are asked last, in the directories the
    // others' sessions ran in too.
    let (by_directory, whole): (Vec<_>, Vec<_>) = agents.into_iter().partition(|agent| agent.capture() == Capture::Snapshot);
    for agent in whole {
        let listed = tokio::task::spawn_blocking(move || agent.on_disk(&[])).await?;
        found.extend(listed.into_iter().map(|session| ImportCandidate::from((agent.id(), session))));
    }
    let mut dirs: BTreeSet<PathBuf> = clones.iter().cloned().collect();
    dirs.extend(paths.iter().cloned());
    dirs.extend(found.iter().filter_map(|candidate| candidate.cwd.clone()));
    let dirs: Vec<PathBuf> = dirs.into_iter().collect();
    for agent in by_directory {
        let dirs = dirs.clone();
        let listed = tokio::task::spawn_blocking(move || agent.on_disk(&dirs)).await?;
        found.extend(listed.into_iter().map(|session| ImportCandidate::from((agent.id(), session))));
    }
    found.retain(|candidate| {
        !known.contains(&(candidate.agent.clone(), candidate.id.clone()))
            && (paths.is_empty() || candidate.cwd.as_deref().is_some_and(|cwd| paths.iter().any(|path| cwd.starts_with(path))))
    });
    found.sort_by(|a, b| a.started_ms.cmp(&b.started_ms).then_with(|| a.id.cmp(&b.id)));
    Ok(found)
}

async fn known_sessions(store: &silt_store::Store) -> Result<HashSet<(String, String)>, CoreError> {
    let recorded = store.sessions().await?.into_iter().map(|record| (record.agent, record.session_id));
    let imported = store.imports().await?.into_iter().map(|record| (record.agent, record.session_id));
    Ok(recorded.chain(imported).collect())
}

/// The folders `candidates` ran in, newest first: each a clone's root, or
/// the folder itself outside git (ADR 0044).
fn folders_of(candidates: Vec<ImportCandidate>, clones: &[PathBuf]) -> Result<Vec<FoundFolder>, CoreError> {
    let mut folders: Vec<FoundFolder> = Vec::new();
    for candidate in candidates {
        let Some(cwd) = candidate.cwd.as_deref().filter(|cwd| cwd.is_dir()) else {
            continue;
        };
        let repo = Repo::discover(cwd).ok();
        let path = repo.as_ref().map_or_else(|| cwd.to_owned(), |repo| repo.root().to_owned());
        let agent =
            resolve_agent(&candidate.agent).map_or_else(|_| candidate.agent.clone(), |agent| agent.display_name().to_owned());
        let index = match folders.iter().position(|folder| folder.path == path) {
            Some(index) => index,
            None => {
                let repo_name = match &repo {
                    Some(repo) => repo.remote_url("origin")?.map(|url| silt_git::normalize_remote(&url)).unwrap_or_default(),
                    None => String::new(),
                };
                folders.push(FoundFolder {
                    added: clones.contains(&path),
                    path,
                    repo: repo_name,
                    git: repo.is_some(),
                    sessions: Vec::new(),
                    last_ms: None,
                });
                folders.len() - 1
            }
        };
        let folder = &mut folders[index];
        match folder.sessions.iter_mut().find(|sessions| sessions.agent == agent) {
            Some(sessions) => sessions.count += 1,
            None => folder.sessions.push(FoundSessions { agent, agent_id: candidate.agent.clone(), count: 1 }),
        }
        folder.last_ms = folder.last_ms.max(candidate.started_ms);
    }
    for folder in &mut folders {
        folder.sessions.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.agent.cmp(&b.agent)));
    }
    folders.sort_by(|a, b| b.last_ms.cmp(&a.last_ms).then_with(|| a.path.cmp(&b.path)));
    Ok(folders)
}

impl Core {
    pub(crate) async fn import_candidates(
        &self,
        paths: &[PathBuf],
        agent: Option<&str>,
    ) -> Result<Vec<ImportCandidate>, CoreError> {
        candidates(&self.store, &self.known_clones(), paths, agent).await
    }

    /// The folders the sessions not yet imported ran in, answered off the
    /// core's loop, which listing them would hold up for seconds.
    pub(crate) fn found_folders(&self) -> impl Future<Output = Result<Vec<FoundFolder>, CoreError>> + Send + use<> {
        let (store, clones) = (self.store.clone(), self.known_clones());
        async move { folders_of(candidates(&store, &clones, &[], None).await?, &clones) }
    }

    fn known_clones(&self) -> Vec<PathBuf> {
        self.clones.values().cloned().collect()
    }

    /// Imports every session not yet imported under `paths`, or all of
    /// them, and answers how many threads it made. One session a turn of
    /// the core's loop, so what else is asked meanwhile is answered between
    /// them rather than after the whole history.
    pub(crate) fn import_found(&self, paths: Vec<PathBuf>, reply: oneshot::Sender<Response>) {
        let (store, clones, events) = (self.store.clone(), self.known_clones(), self.events.clone());
        tokio::spawn(async move {
            match candidates(&store, &clones, &paths, None).await {
                Ok(left) => {
                    let run = ImportRun { total: left.len(), left: left.into(), made: 0, failed: Vec::new() };
                    let _ = events.send(Event::Importing { run, reply });
                }
                Err(error) => {
                    let _ = reply.send(Response::error(error));
                }
            }
        });
    }

    /// The next of an import's sessions, then the rest after whatever else
    /// is waiting. A session that can't be imported doesn't stop the others;
    /// the answer names it once they're done.
    pub(crate) async fn import_next(&mut self, mut run: ImportRun, reply: oneshot::Sender<Response>) {
        if let Some(candidate) = run.left.pop_front() {
            let (agent, id) = (candidate.agent.clone(), candidate.id.clone());
            match self.import_session(candidate).await {
                Ok(Some(_)) => run.made += 1,
                Ok(None) => {}
                Err(error) => run.failed.push(format!("{agent} session {id}: {}", error_chain(&error))),
            }
            self.announce(BusEvent::Importing { done: run.total - run.left.len(), total: run.total });
        }
        if !run.left.is_empty() {
            let _ = self.events.send(Event::Importing { run, reply });
        } else if let Some(first) = run.failed.first() {
            let others = match run.failed.len() {
                1 => String::new(),
                more => format!(" and {} more", more - 1),
            };
            let made = run.made;
            let _ = reply.send(Response::error(format!("imported {made}; could not import {first}{others}")));
        } else {
            let _ = reply.send(Response::ok(run.made));
        }
    }

    async fn known_sessions(&self) -> Result<HashSet<(String, String)>, CoreError> {
        known_sessions(&self.store).await
    }

    /// Imports one session into a new thread, or `None` when it was
    /// recorded or imported before.
    pub(crate) async fn import_session(&mut self, candidate: ImportCandidate) -> Result<Option<ImportedThread>, CoreError> {
        let agent = resolve_agent(&candidate.agent)?;
        if !silt_agents::is_safe_id(&candidate.id) {
            return Err(CoreError::Invalid(format!("{:?} isn't a session id", candidate.id)));
        }
        if self.known_sessions().await?.contains(&(agent.id().to_owned(), candidate.id.clone())) {
            return Ok(None);
        }
        let started = candidate
            .started_ms
            .or_else(|| fs::metadata(&candidate.transcript).ok()?.modified().ok().map(system_ms))
            .unwrap_or_else(now_ms);
        let cwd = candidate.cwd.clone().unwrap_or_default();
        let repo = candidate.cwd.as_deref().filter(|cwd| cwd.is_dir()).and_then(|cwd| Repo::discover(cwd).ok());
        let project = match &repo {
            Some(repo) => repo.project()?,
            None => String::new(),
        };
        let base = match &repo {
            Some(repo) => repo.commit_at(started)?,
            None => None,
        };
        // A session that ran in a managed checkout is a thread of the clone
        // the checkout was made from, which then needs its commit.
        let clone = repo.as_ref().and_then(Repo::managed_source);
        if let (Some(clone), Some(repo), Some(base)) = (&clone, &repo, base)
            && let Err(error) = clone.fetch_from_checkout(repo, base)
        {
            tracing::warn!(%error, "could not fetch an imported session's commit into its clone");
        }
        let clone_root = clone.as_ref().or(repo.as_ref()).map(|repo| repo.root().to_owned());

        // Exported before the thread is made, so a session that can't be
        // leaves no empty thread behind and is offered again.
        let snapshot = if agent.capture() == Capture::Snapshot {
            let found = Found { id: candidate.id.clone(), transcript: candidate.transcript.clone() };
            let ran_in = cwd.clone();
            let lines = tokio::task::spawn_blocking(move || agent.snapshot(&found, &ran_in))
                .await?
                .map_err(|source| CoreError::Agent { doing: "export the session", source })?;
            Some(lines)
        } else {
            None
        };

        let thread = ThreadId(uuid::Uuid::now_v7().as_u128());
        let family_id = FamilyId(uuid::Uuid::now_v7().as_u128());
        self.set_home(family_id, Home::Local).await?;
        let (workspace, _) = self.project_workspace(&project, clone_root.as_deref());
        self.pin_workspace(family_id, &workspace.id).await?;
        let record = ThreadRecord {
            id: thread,
            family: family_id,
            repo_root: clone_root.unwrap_or_default(),
            repo: project.clone(),
            created_ms: started,
            owner: String::new(),
        };
        self.store.create_thread(&record).await?;
        self.register_thread(&record);
        self.threads.insert(thread, record);
        let mut family = Family::new();
        let deltas = import(&mut family, self.thread_actor(thread), thread, base.map(|commit| (commit, None)), &[], started)?;
        // Held projected here from its first delta on.
        let by = crate::log_hub::By { side: self.side, projected: true };
        self.log.commit(by, family_id, &deltas, self.store.append_deltas(family_id, &deltas)).await?;
        self.families.insert(family_id, family);
        self.announce_family(family_id, &deltas);
        self.store
            .add_import(
                &ImportRecord { agent: agent.id().to_owned(), session_id: candidate.id.clone(), thread, family: family_id },
                now_ms(),
            )
            .await?;

        let checkout_root = repo.as_ref().map_or_else(|| cwd.clone(), |repo| repo.root().to_owned());
        self.sessions.push(imported_session(agent, &candidate, thread, family_id, &cwd));
        self.recorded_at = Some(started);
        let read = self.read_imported(agent, &candidate, &checkout_root, started, snapshot).await;
        self.recorded_at = None;
        self.sessions.retain(|session| session.record.session_id != candidate.id || session.record.thread != thread);
        let lines = read?;
        // The folder its agent ran in is a clone the person works in, so its project
        // can start threads; a clone already known, which a worktree's session also
        // names, stays the one.
        if !project.is_empty() && !self.clones.contains_key(&project) {
            self.remember_clone(&checkout_root).await;
        }
        self.announce(BusEvent::Threads);
        Ok(Some(ImportedThread {
            thread: thread.to_string(),
            agent: agent.id().to_owned(),
            session_id: candidate.id,
            project,
            cwd: candidate.cwd,
            started_ms: started,
            lines,
        }))
    }

    /// Records everything the session's files hold, or its `snapshot`, with
    /// the times its records carry. How many records it read.
    async fn read_imported(
        &mut self,
        agent: &'static dyn Agent,
        candidate: &ImportCandidate,
        checkout_root: &Path,
        started: i64,
        snapshot: Option<Vec<String>>,
    ) -> Result<usize, CoreError> {
        let thread = self.session(&candidate.id).map(|session| session.record.thread).expect("pushed by the caller");
        let family = self.threads[&thread].family;
        let reference = self.session(&candidate.id).expect("pushed by the caller").reference();
        self.append_session_started(family, thread, reference, candidate.cwd.as_deref().unwrap_or(Path::new("")), checkout_root)
            .await?;
        if let Some(lines) = snapshot {
            return self.import_lines(&candidate.id, "main", lines, started).await;
        }
        let mut files = vec![("main".to_owned(), candidate.transcript.clone())];
        files.extend(
            agent.side_transcripts(&candidate.transcript).into_iter().map(|(name, path)| (format!("subagent:{name}"), path)),
        );
        let mut read = 0;
        for (key, path) in files {
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            let (lines, _) = complete_lines_ending(&bytes);
            let lines = lines.into_iter().map(|(line, _)| line).collect();
            read += self.import_lines(&candidate.id, &key, lines, started).await?;
        }
        if let Some(dir) = agent.session_dir(&candidate.transcript) {
            let reference = self.session(&candidate.id).expect("pushed by the caller").reference();
            let op = silt_log::ConvOp::SessionDir { session: reference.clone(), dir: dir.to_string_lossy().into_owned() };
            self.append_conv(family, thread, crate::sessions::agent_author(&reference), op).await?;
        }
        self.attach_side_files(&candidate.id, &candidate.transcript).await?;
        self.close_open_tool(&candidate.id).await?;
        Ok(read)
    }

    /// Stages and stores one file's records in batches, a batch ending
    /// before each turn mark so marks follow the records they belong to.
    async fn import_lines(&mut self, session_id: &str, key: &str, lines: Vec<String>, started: i64) -> Result<usize, CoreError> {
        let count = lines.len();
        let mut time = started;
        let mut deltas: Vec<Delta> = Vec::new();
        let mut rows: Vec<SearchRow> = Vec::new();
        let mut family = None;
        for line in lines {
            time = silt_agents::record_time(&line).unwrap_or(time);
            self.recorded_at = Some(time);
            let staged = self.stage_line(session_id, key, line)?;
            family = Some(staged.family);
            deltas.push(staged.delta);
            rows.extend(staged.rows);
            if !staged.marks.is_empty() || deltas.len() >= BATCH {
                self.persist_with(staged.family, &std::mem::take(&mut deltas), &std::mem::take(&mut rows), None).await?;
                for mark in staged.marks {
                    self.apply_mark(session_id, mark, Instant::now()).await?;
                }
            }
        }
        if let Some(family) = family.filter(|_| !deltas.is_empty()) {
            self.persist_with(family, &deltas, &rows, None).await?;
        }
        Ok(count)
    }

    /// Gives a thread with a genesis that never had a file the genesis
    /// commit's tree, as a new thread starts with, before it is
    /// checked out: imported threads leave it until needed (ADR 0043).
    pub(crate) async fn import_tree_if_missing(&mut self, thread: ThreadId, repo: &Repo) -> Result<(), CoreError> {
        let family_id = self.threads[&thread].family;
        // Trashed files stay in the tree, so a thread that deleted every
        // file isn't mistaken for one that never had any.
        if !self.families[&family_id].thread_view(thread).tree().inodes().is_empty() {
            return Ok(());
        }
        let Some(commit) = self.genesis_commit(family_id)? else {
            return Ok(());
        };
        let files: Vec<ImportFile> = repo
            .files_at(commit)?
            .into_iter()
            .filter(|file| file.mode != FileMode::Symlink)
            .map(|file| ImportFile { path: file.path, oid: file.oid, executable: file.mode == FileMode::Executable })
            .collect();
        if files.is_empty() {
            return Ok(());
        }
        let actor = self.files_actor(thread);
        let family = self.families.get_mut(&family_id).expect("projected above");
        // `import` applies them; storing them is what's left.
        let created = import(family, actor, thread, None, &files, now_ms())?;
        self.persist(family_id, &created).await
    }

    /// Sends imported threads kept on this machine to a server signed in
    /// to (ADR 0043): `threads`, those of `project`, or with neither all.
    pub(crate) async fn send(
        &mut self,
        threads: &[String],
        project: Option<&str>,
        server: Option<&str>,
    ) -> Result<Sent, CoreError> {
        let named = match server {
            Some(url) => {
                let url = url.trim_end_matches('/');
                Some(self.remotes.iter().find(|remote| remote.config.url == url).cloned().ok_or_else(|| {
                    CoreError::Invalid(format!("not signed in to {url}; run `silt auth login --server {url}` first"))
                })?)
            }
            None => None,
        };
        let held: HashMap<ThreadId, FamilyId> = self
            .store
            .imports()
            .await?
            .into_iter()
            .filter(|record| self.threads.contains_key(&record.thread) && self.homes.get(&record.family) == Some(&Home::Local))
            .map(|record| (record.thread, record.family))
            .collect();
        let chosen: Vec<ThreadId> = if threads.is_empty() {
            held.keys().copied().filter(|thread| project.is_none_or(|project| self.threads[thread].repo == project)).collect()
        } else {
            let mut chosen = Vec::new();
            for selector in threads {
                let thread = self.find_thread(selector)?;
                if !held.contains_key(&thread) {
                    return Err(CoreError::Invalid(format!(
                        "thread {} isn't an imported thread kept on this machine",
                        thread.short()
                    )));
                }
                chosen.push(thread);
            }
            chosen
        };
        // The secrets file as it is now: the guide says to add old secrets
        // to it before sending.
        let added = crate::core::redactor(&self.data_dir).secrets().to_vec();
        self.redactor = self.redactor.clone().with(added.iter().cloned());
        self.learn_secrets(added);
        let mut secrets = BTreeSet::new();
        let mut sent_to = BTreeSet::new();
        for thread in &chosen {
            let family = held[thread];
            let remote = self.send_target(family, named.as_ref())?;
            sent_to.insert(remote.config.url.clone());
            for delta in self.local_log(family) {
                secrets.extend(self.redactor.redact_delta(delta).found);
            }
            self.set_home(family, Home::Server(remote.config.url.clone())).await?;
            let record = ThreadRecord { owner: remote.config.user.clone(), ..self.threads[thread].clone() };
            self.store.create_thread(&record).await?;
            self.threads.insert(*thread, record);
        }
        self.drive_sync();
        self.announce(BusEvent::Threads);
        let server = sent_to.into_iter().collect::<Vec<_>>().join(", ");
        Ok(Sent { threads: chosen.len(), server, redacted: secrets.len() })
    }

    /// The server an imported family is sent to: the one named, else its
    /// workspace's (ADR 0065). A workspace that locks its home takes no other.
    fn send_target(&self, family: FamilyId, named: Option<&Remote>) -> Result<Remote, CoreError> {
        let workspace = self.family_workspace(family);
        let home = self.workspace_home(&workspace);
        let own = match &home {
            Some(Home::Server(url)) => self.remotes.iter().find(|remote| remote.config.url == *url),
            _ => None,
        };
        if let Some(named) = named {
            if own.is_none_or(|own| own.config.url != named.config.url) {
                self.rules(&workspace).check_home().map_err(|refusal| CoreError::Invalid(refusal.to_string()))?;
            }
            return Ok(named.clone());
        }
        match home {
            Some(Home::Local) => Err(CoreError::Invalid(format!(
                "{} keeps its threads on this machine; name a server with --server to send them anyway",
                workspace.name
            ))),
            _ => own
                .or_else(|| self.default_remote())
                .cloned()
                .ok_or_else(|| CoreError::Invalid("not connected to a server; use `silt auth login`".into())),
        }
    }

    /// Imported families kept on this machine until sent, which a project's
    /// new home doesn't move.
    pub(crate) async fn held_imports(&self) -> Result<HashSet<FamilyId>, CoreError> {
        Ok(self
            .store
            .imports()
            .await?
            .into_iter()
            .map(|record| record.family)
            .filter(|family| self.homes.get(family) == Some(&Home::Local))
            .collect())
    }
}

/// The session being imported, while its records are read: never live, in
/// no checkout.
fn imported_session(
    agent: &'static dyn Agent,
    candidate: &ImportCandidate,
    thread: ThreadId,
    family: FamilyId,
    cwd: &Path,
) -> Session {
    Session {
        record: SessionRecord {
            agent: agent.id().to_owned(),
            session_id: candidate.id.clone(),
            thread,
            checkout_id: CheckoutId(-1),
        },
        family,
        agent,
        agent_cwd: cwd.to_owned(),
        transcript: Some(candidate.transcript.clone()),
        offsets: HashMap::new(),
        readers: HashMap::new(),
        in_turn: false,
        closed_tool: None,
        turn_closed: None,
        live: false,
        attached: HashMap::new(),
        recorded: HashSet::new(),
        snapshot_running: false,
        last_snapshot: None::<Instant>,
        log_unread: false,
    }
}

fn system_ms(time: std::time::SystemTime) -> i64 {
    time.duration_since(std::time::UNIX_EPOCH).map_or(0, |elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
}
