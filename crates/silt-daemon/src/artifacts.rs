//! What an agent the web UI runs shows the person: an image, a video or a
//! sound in the conversation, or a versioned artifact beside it (ADR 0068).

use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use silt_log::{Author, ConvOp, Op, SessionFile, SessionRef};
use silt_proto::view::{ArtifactContent, ArtifactView};
use silt_types::{BlobHash, ThreadId};

use crate::core::{Core, CoreError};
use crate::design;
use crate::protocol::{ArtifactGuide, ArtifactPut, ArtifactRead, DesignSystemView, NewArtifact};

/// The largest artifact or image kept.
pub(crate) const ARTIFACT_BYTES: u64 = silt_proto::artifact::ARTIFACT_BYTES;
const TITLE_CHARS: usize = 200;
const CAPTION_CHARS: usize = 500;

/// What an artifact's kind is shown as, and whether its content is text.
fn text_media_type(kind: &str) -> Option<&'static str> {
    match kind {
        "html" => Some("text/html"),
        "svg" => Some("image/svg+xml"),
        "markdown" => Some("text/markdown"),
        "mermaid" => Some("text/vnd.mermaid"),
        kind if silt_proto::artifact_types::is_type(kind) => Some("application/json"),
        "doc" => Some("text/markdown"),
        "sheet" | "whiteboard" => Some("application/json"),
        _ => None,
    }
}

/// An artifact id as an agent passes it back: 12 lowercase hex characters.
pub(crate) fn valid_id(id: &str) -> bool {
    id.len() == 12 && id.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn new_id() -> String {
    format!("{:032x}", uuid::Uuid::new_v4().as_u128())[..12].to_owned()
}

/// The folders an agent may not show the person files from.
#[derive(Debug, Default)]
pub(crate) struct Denies {
    pub(crate) folders: Vec<PathBuf>,
    /// The run's own chat's folder, shown from although Silt's data, which
    /// is denied, holds it.
    pub(crate) own_chat: Option<PathBuf>,
}

impl Denies {
    fn refuses(&self, real: &Path) -> bool {
        let canonical = |folder: &PathBuf| silt_os::canonicalize(folder).unwrap_or_else(|_| folder.clone());
        if self.own_chat.as_ref().is_some_and(|chat| real.starts_with(canonical(chat))) {
            return false;
        }
        self.folders.iter().any(|folder| real.starts_with(canonical(folder)))
    }
}

/// The file `path` names for a run in `checkout`, if an agent may show it:
/// a regular file `denied` doesn't refuse. Its size is the caller's to
/// check: an image, a video or a sound has no limit (ADR 0121).
pub(crate) fn readable_file(path: &str, checkout: &Path, denied: &Denies) -> Result<PathBuf, CoreError> {
    let given = Path::new(path);
    let joined = if given.is_absolute() { given.to_owned() } else { checkout.join(given) };
    let real = silt_os::canonicalize(&joined).map_err(|_| CoreError::Invalid(format!("there is no file at {path}")))?;
    if denied.refuses(&real) {
        return Err(CoreError::Invalid(format!("{path} is in a folder agents here may not show")));
    }
    let meta = std::fs::metadata(&real).map_err(|_| CoreError::Invalid(format!("there is no file at {path}")))?;
    if !meta.is_file() {
        return Err(CoreError::Invalid(format!("{path} isn't a file")));
    }
    Ok(real)
}

/// The content and its media type, checked against the kind asked for.
fn content_of(new: &NewArtifact, kind: &str, file: Option<&Path>) -> Result<(Vec<u8>, &'static str), CoreError> {
    let bytes = match (&new.content, file) {
        (Some(_), Some(_)) => return Err(CoreError::Invalid("give content or path, not both".into())),
        (Some(content), None) => content.clone().into_bytes(),
        (None, Some(file)) => {
            if std::fs::metadata(file)?.len() > ARTIFACT_BYTES {
                return Err(CoreError::Invalid(format!(
                    "the file is too large: a {kind} artifact is at most 10 MiB; an image, a video or a sound has no limit"
                )));
            }
            std::fs::read(file)?
        }
        (None, None) => return Err(CoreError::Invalid("give the content, or the path of a file holding it".into())),
    };
    if bytes.len() as u64 > ARTIFACT_BYTES {
        return Err(CoreError::Invalid("the content is too large: an artifact is at most 10 MiB".into()));
    }
    if kind == "image" {
        let media_type = silt_media::sniff(&bytes)
            .filter(|(_, kind)| *kind == silt_media::Kind::Image)
            .map(|(media_type, _)| media_type)
            .ok_or_else(|| CoreError::Invalid(format!("an image must be {}", silt_proto::artifact::IMAGE_FORMATS)))?;
        return Ok((bytes, media_type));
    }
    if matches!(kind, "video" | "audio") {
        return Err(CoreError::Invalid(format!("a {kind} is shown from a file: give its path")));
    }
    let media_type = text_media_type(kind).ok_or_else(|| {
        CoreError::Invalid(format!(
            "an artifact's kind is html, svg, markdown, mermaid, image, video, audio, slides, canvas, data or report, not {kind}"
        ))
    })?;
    if std::str::from_utf8(&bytes).is_err() {
        return Err(CoreError::Invalid(format!("a {kind} artifact is text, and this isn't UTF-8")));
    }
    if kind == "svg" && !silt_media::looks_like_svg(std::str::from_utf8(&bytes).unwrap_or_default()) {
        return Err(CoreError::Invalid("this isn't SVG".into()));
    }
    silt_proto::artifact_types::validate(kind, std::str::from_utf8(&bytes).unwrap_or_default()).map_err(CoreError::Invalid)?;
    Ok((bytes, media_type))
}

/// Who a version is recorded for: the run that made it, or the person a
/// page saved itself for.
enum Recorded {
    ByRun,
    ByPage(String),
}

/// The highest version of artifact `id` among `entries`, or 0.
fn latest_version<'a>(entries: impl IntoIterator<Item = &'a ArtifactView>, id: &str) -> u32 {
    entries.into_iter().filter(|artifact| artifact.id == id).map(|artifact| artifact.version).max().unwrap_or(0)
}

impl Core {
    /// Keeps what a run asks to show, for the thread its token was made for,
    /// and only while the daemon runs that thread's agent for the web UI.
    pub(crate) async fn put_artifact(&mut self, token: &str, new: NewArtifact) -> Result<ArtifactPut, CoreError> {
        let hash = blake3::hash(token.as_bytes());
        let silt_store::RunToken { thread, workspace, .. } = self
            .store
            .run_token(hash.as_bytes())
            .await?
            .ok_or_else(|| CoreError::Invalid("this run's token isn't known here".into()))?;
        let (session, checkout) = self
            .acp_run_place(thread)
            .ok_or_else(|| CoreError::Invalid("only an agent the web UI runs can show the person something".into()))?;
        let reference = self
            .session_mut(&session)
            .map(|session| session.reference())
            .ok_or_else(|| CoreError::Invalid("the run's session isn't recorded yet".into()))?;
        self.put_version(thread, &workspace, reference, Some(checkout), new, Recorded::ByRun).await
    }

    /// A version a page saved itself as, for this machine's person (ADR 0072),
    /// recorded in the session that recorded the artifact's latest version.
    pub(crate) async fn publish_artifact(
        &mut self,
        thread: &str,
        id: &str,
        html: String,
        base: Option<u32>,
    ) -> Result<ArtifactPut, CoreError> {
        let thread = self.find_thread(thread)?;
        if !valid_id(id) {
            return Err(CoreError::Invalid(format!("{id} isn't an artifact id")));
        }
        let entries = self.history_entries(thread);
        let latest = entries
            .iter()
            .filter_map(|(_, entry)| entry.artifact.as_ref())
            .filter(|artifact| artifact.id == id)
            .max_by_key(|artifact| artifact.version)
            .cloned()
            .ok_or_else(|| CoreError::Invalid(format!("this thread has no artifact {id}")))?;
        if latest.kind != "html" {
            return Err(CoreError::Invalid("only an HTML artifact's page saves itself".into()));
        }
        if !latest.capabilities.as_ref().is_some_and(|declared| declared.contains_key("artifact")) {
            return Err(CoreError::Invalid(format!("artifact {id} doesn't declare artifact")));
        }
        if base.is_some_and(|base| base != latest.version) {
            return Err(CoreError::Invalid(format!("conflict: version {} is the latest", latest.version)));
        }
        if !self.may_write(thread) {
            return Err(CoreError::Invalid("only the thread's owner and collaborators save its artifacts' pages".into()));
        }
        let reference = self
            .artifact_session(thread, id)
            .ok_or_else(|| CoreError::Invalid(format!("no session recorded artifact {id} here")))?;
        let by = match self.own_user(thread) {
            user if user.is_empty() => "you".to_owned(),
            user => user,
        };
        let new = NewArtifact {
            title: latest.title.clone(),
            kind: "html".into(),
            content: Some(html),
            path: None,
            id: Some(id.to_owned()),
            caption: None,
            inline: false,
            design_system: None,
            edits: Vec::new(),
            note: Some(format!("Saved by the page, for {by}")),
            ..NewArtifact::default()
        };
        let checkout = Some(self.threads[&thread].repo_root.clone()).filter(|root| !root.as_os_str().is_empty());
        self.put_version(thread, "", reference, checkout, new, Recorded::ByPage(by)).await
    }

    /// Keeps a doc, a sheet or a whiteboard as it stands as its next
    /// version, from the person's Save version, with their note (ADR 0077).
    pub(crate) async fn save_edited_version(
        &mut self,
        thread: &str,
        id: &str,
        note: Option<String>,
    ) -> Result<ArtifactPut, CoreError> {
        let thread = self.find_thread(thread)?;
        if !valid_id(id) {
            return Err(CoreError::Invalid(format!("{id} isn't an artifact id")));
        }
        let latest = self
            .history_entries(thread)
            .iter()
            .filter_map(|(_, entry)| entry.artifact.as_ref())
            .filter(|artifact| artifact.id == id)
            .max_by_key(|artifact| artifact.version)
            .cloned()
            .ok_or_else(|| CoreError::Invalid(format!("this thread has no artifact {id}")))?;
        if !silt_proto::edited::is_edited(&latest.kind) {
            return Err(CoreError::Invalid("only a doc, a sheet or a whiteboard is saved as it stands".into()));
        }
        if !self.may_write(thread) {
            return Err(CoreError::Invalid("only the thread's owner and collaborators save its artifacts' versions".into()));
        }
        let note = note.map(|note| note.trim().chars().take(silt_proto::artifact::NOTE_CHARS).collect::<String>());
        let reference = self
            .artifact_session(thread, id)
            .ok_or_else(|| CoreError::Invalid(format!("no session recorded artifact {id} here")))?;
        let by = match self.own_user(thread) {
            user if user.is_empty() => "you".to_owned(),
            user => user,
        };
        let new = NewArtifact {
            title: latest.title.clone(),
            kind: latest.kind.clone(),
            id: Some(id.to_owned()),
            note: Some(note.filter(|note| !note.is_empty()).unwrap_or_else(|| format!("Saved by {by}"))),
            ..NewArtifact::default()
        };
        self.put_version(thread, "", reference, None, new, Recorded::ByPage(by)).await
    }

    /// Publishes or updates a Deep Research `report` artifact on `thread` (ADR 0164).
    pub(crate) async fn put_report_artifact(
        &mut self,
        thread: ThreadId,
        existing_id: Option<String>,
        title: String,
        description: Option<String>,
        report_json: String,
        note: Option<String>,
    ) -> Result<ArtifactPut, CoreError> {
        let reference = if let Some((session_id, _)) = self.acp_run_place(thread)
            && let Some(session) = self.session_mut(&session_id)
        {
            session.reference()
        } else if let Some(id) = existing_id.as_deref()
            && let Some(reference) = self.artifact_session(thread, id)
        {
            reference
        } else {
            SessionRef { agent: "silt".into(), id: format!("research-{}", thread.short()) }
        };
        let new = NewArtifact {
            title,
            kind: "report".into(),
            content: Some(report_json),
            id: existing_id,
            note,
            description,
            ..NewArtifact::default()
        };
        let checkout = Some(self.threads[&thread].repo_root.clone()).filter(|root| !root.as_os_str().is_empty());
        self.put_version(thread, "", reference, checkout, new, Recorded::ByPage("Silt".into())).await
    }

    /// A version's files: the last version's, with `changes` and `edited`
    /// made, each new one kept as a blob and marked as added. Only an HTML
    /// page has files.
    #[expect(clippy::too_many_arguments, reason = "the parts of one version")]
    async fn version_files(
        &mut self,
        mut kept: std::collections::BTreeMap<String, silt_proto::artifact::ArtifactFile>,
        changes: std::collections::BTreeMap<String, Option<crate::protocol::NewFile>>,
        edited: std::collections::BTreeMap<String, String>,
        kind: &str,
        checkout: Option<&Path>,
        workspace: &str,
        page_bytes: u64,
    ) -> Result<Vec<(String, silt_proto::artifact::ArtifactFile, bool)>, CoreError> {
        use silt_proto::artifact::{ArtifactFile, FILE_BYTES, FILES, VERSION_BYTES, file_media_type, file_path_ok};
        if (!changes.is_empty() || !edited.is_empty()) && !matches!(kind, "html" | "slides" | "canvas") {
            return Err(CoreError::Invalid("only an HTML page, a deck or a canvas has files beside it".into()));
        }
        let mut added = std::collections::BTreeSet::new();
        let put = |bytes: Vec<u8>, path: &str| -> Result<(Vec<u8>, &'static str), CoreError> {
            if !file_path_ok(path) {
                return Err(CoreError::Invalid(format!("{path} isn't a path a version's file may have")));
            }
            let media_type =
                file_media_type(path).ok_or_else(|| CoreError::Invalid(format!("{path}: a frame has no use for that type")))?;
            if bytes.len() as u64 > FILE_BYTES {
                return Err(CoreError::Invalid(format!("{path} is over {} MiB", FILE_BYTES >> 20)));
            }
            Ok((bytes, media_type))
        };
        let mut incoming: Vec<(String, Vec<u8>)> = Vec::new();
        for (path, change) in changes {
            let Some(file) = change else {
                kept.remove(&path);
                continue;
            };
            let bytes = match (file.content, file.base64, file.path) {
                (Some(text), None, None) => text.into_bytes(),
                (None, Some(encoded), None) => BASE64
                    .decode(encoded.trim())
                    .map_err(|_| CoreError::Invalid(format!("{path}: base64 that doesn't decode")))?,
                (None, None, Some(from)) => {
                    let checkout =
                        checkout.ok_or_else(|| CoreError::Invalid(format!("{path}: no checkout to read {from} from")))?;
                    let real = readable_file(&from, checkout, &self.show_denies(workspace, checkout))?;
                    if std::fs::metadata(&real).map_or(0, |meta| meta.len()) > FILE_BYTES {
                        return Err(CoreError::Invalid(format!("{path} is over {} MiB", FILE_BYTES >> 20)));
                    }
                    std::fs::read(&real).map_err(|_| CoreError::Invalid(format!("{path}: couldn't read {from}")))?
                }
                _ => return Err(CoreError::Invalid(format!("{path}: give content, base64 or a path"))),
            };
            incoming.push((path, bytes));
        }
        incoming.extend(edited.into_iter().map(|(path, text)| (path, text.into_bytes())));
        for (path, bytes) in incoming {
            let (bytes, media_type) = put(bytes, &path)?;
            let blob = self.store.blobs().put(&bytes).await?;
            kept.insert(
                path.clone(),
                ArtifactFile { blob: blob.to_string(), size: bytes.len() as u64, media_type: media_type.to_owned() },
            );
            added.insert(path);
        }
        if kept.len() > FILES {
            return Err(CoreError::Invalid(format!("a version has at most {FILES} files")));
        }
        let total: u64 = page_bytes + kept.values().map(|file| file.size).sum::<u64>();
        if total > VERSION_BYTES {
            return Err(CoreError::Invalid(format!(
                "a version's page and files are at most {} MiB together",
                VERSION_BYTES >> 20
            )));
        }
        Ok(kept
            .into_iter()
            .map(|(path, file)| {
                let new = added.contains(&path);
                (path, file, new)
            })
            .collect())
    }

    /// A file of `id`'s version (the latest when none) in `thread`: its
    /// type and its bytes.
    pub(crate) async fn artifact_file(
        &self,
        thread: &str,
        id: &str,
        version: Option<u32>,
        path: &str,
    ) -> Result<silt_proto::view::ArtifactContent, CoreError> {
        let thread = self.find_thread(thread)?;
        let entries = self.history_entries(thread);
        let view = entries
            .iter()
            .filter_map(|(_, entry)| entry.artifact.as_ref())
            .filter(|artifact| artifact.id == id && version.is_none_or(|wanted| wanted == artifact.version))
            .max_by_key(|artifact| artifact.version)
            .ok_or_else(|| CoreError::Invalid(format!("no artifact {id} here")))?;
        let file = view
            .files
            .as_ref()
            .and_then(|files| files.get(path))
            .ok_or_else(|| CoreError::Invalid(format!("version {} has no file {path}", view.version)))?;
        let hash = file.blob.parse().map_err(|_| CoreError::Invalid(format!("{path} isn't kept here")))?;
        let bytes = self.store.blobs().get(hash).await?;
        Ok(silt_proto::view::ArtifactContent { media_type: file.media_type.clone(), data: BASE64.encode(bytes) })
    }

    /// A doc's text or a sheet's typed cells as they stand, for a version.
    async fn edited_snapshot(&mut self, thread: ThreadId, id: &str, kind: &str) -> Result<String, CoreError> {
        let thread_id = thread.to_string();
        if kind == "doc" {
            let read = self.doc_data(&thread_id, id, silt_proto::edited::DocRequest::Read).await?;
            return Ok(read["text"].as_str().unwrap_or_default().to_owned());
        }
        if kind == "whiteboard" {
            let items =
                self.page_data(&thread_id, id, silt_proto::page::PageRequest::List { collection: "items".into() }, None).await?;
            let items: Vec<serde_json::Value> = items.as_array().into_iter().flatten().map(|doc| doc["data"].clone()).collect();
            return Ok(serde_json::json!({ "items": items }).to_string());
        }
        // The first sheet as `rows`, as a one-sheet artifact gives it, and every sheet under `sheets`.
        let mut sheets = Vec::new();
        let mut count = 1;
        let mut sheet = 0;
        while sheet < count {
            let read = self.sheet_data(&thread_id, id, silt_proto::edited::SheetRequest::Read { sheet, range: None }).await?;
            count = read["sheets"].as_u64().map_or(1, |count| count as u16);
            sheets.push(serde_json::json!({ "rows": read["raw"] }));
            sheet += 1;
        }
        Ok(silt_proto::edited::sheet_content(sheets))
    }

    /// Seeds a new doc's text or a new sheet's cells from its first version.
    async fn seed_edited(&mut self, thread: ThreadId, id: &str, kind: &str, content: &str) -> Result<(), CoreError> {
        let thread_id = thread.to_string();
        if kind == "doc" {
            if !content.is_empty() {
                let edit = silt_proto::edited::DocEdit::Splice { pos: 0, delete: 0, insert: content.to_owned() };
                self.doc_data(&thread_id, id, silt_proto::edited::DocRequest::Edit { edits: vec![edit], base: None }).await?;
            }
            return Ok(());
        }
        if kind == "whiteboard" {
            let board: serde_json::Value = serde_json::from_str(content).unwrap_or_default();
            let writes: Vec<serde_json::Value> = board["items"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| {
                    Some(serde_json::json!({"op": "set", "path": format!("items/{}", item["id"].as_str()?), "value": item}))
                })
                .collect();
            if !writes.is_empty() {
                let request: silt_proto::page::PageRequest =
                    serde_json::from_value(serde_json::json!({"op": "batch", "writes": writes}))
                        .map_err(|error| CoreError::Invalid(error.to_string()))?;
                self.page_data(&thread_id, id, request, None).await?;
            }
            return Ok(());
        }
        for (sheet, cells) in silt_proto::edited::seeded_sheets(content).into_iter().enumerate() {
            let sheet = u16::try_from(sheet).unwrap_or(u16::MAX);
            self.sheet_data(&thread_id, id, silt_proto::edited::SheetRequest::Set { sheet, cells, ids: Default::default() })
                .await?;
        }
        Ok(())
    }

    /// The session whose record line names the artifact's latest version.
    pub(crate) fn artifact_session(&self, thread: ThreadId, id: &str) -> Option<SessionRef> {
        let family = self.threads.get(&thread)?.family;
        let needle = format!("\"id\":\"{id}\"");
        self.local_log(family).iter().rev().find_map(|delta| match &delta.op {
            Op::Conv(ConvOp::Native { session, line, .. }) if line.contains("\"t\":\"artifact\"") && line.contains(&needle) => {
                Some(session.clone())
            }
            _ => None,
        })
    }

    async fn put_version(
        &mut self,
        thread: ThreadId,
        workspace: &str,
        reference: SessionRef,
        checkout: Option<PathBuf>,
        new: NewArtifact,
        recorded: Recorded,
    ) -> Result<ArtifactPut, CoreError> {
        // A new version may leave its title and kind as the last version's.
        let earlier = match new.id.as_deref() {
            Some(id) if valid_id(id) => self
                .history_entries(thread)
                .iter()
                .filter_map(|(_, entry)| entry.artifact.as_ref())
                .filter(|artifact| artifact.id == id)
                .max_by_key(|artifact| artifact.version)
                .map(|artifact| (artifact.title.clone(), artifact.kind.clone())),
            _ => None,
        };
        let title = match (new.title.trim(), &earlier) {
            ("", Some((title, _))) => title.clone(),
            (title, _) => title.to_owned(),
        };
        if title.is_empty() || title.chars().count() > TITLE_CHARS {
            return Err(CoreError::Invalid(format!("a title is 1 to {TITLE_CHARS} characters")));
        }
        let caption = new.caption.as_deref().map(str::trim).filter(|caption| !caption.is_empty()).map(str::to_owned);
        if caption.as_ref().is_some_and(|caption| caption.chars().count() > CAPTION_CHARS) {
            return Err(CoreError::Invalid(format!("a caption is at most {CAPTION_CHARS} characters")));
        }
        let kind = match (new.inline, new.kind.trim(), &earlier) {
            // An image, a video or a sound, which keep_media tells apart.
            (true, _, _) => "image".to_owned(),
            (false, "", Some((_, kind))) => kind.clone(),
            (false, kind, _) => kind.to_owned(),
        };
        let note = silt_proto::artifact::short_text(new.note.as_deref(), silt_proto::artifact::NOTE_CHARS, "a note")
            .map_err(CoreError::Invalid)?;
        let described = silt_proto::artifact::short_text(
            new.description.as_deref(),
            silt_proto::artifact::DESCRIPTION_CHARS,
            "a description",
        )
        .map_err(CoreError::Invalid)?;
        let entries = self.history_entries(thread);
        let artifacts: Vec<&ArtifactView> = entries.iter().filter_map(|(_, entry)| entry.artifact.as_ref()).collect();
        let mut new = new;
        // Edits of the version's files apply to those files; the rest, to its page.
        let (file_edits, page_edits): (Vec<_>, Vec<_>) =
            std::mem::take(&mut new.edits).into_iter().partition(|edit| edit.file.is_some());
        new.edits = page_edits;
        let latest_of = |id: Option<&str>| {
            id.and_then(|id| {
                artifacts.iter().filter(|artifact| artifact.id == id).max_by_key(|artifact| artifact.version).copied()
            })
        };
        if new.edits.is_empty()
            && new.content.is_none()
            && new.path.is_none()
            && (!file_edits.is_empty() || !new.files.is_empty())
        {
            // Only its files change: the page stays as it was.
            let latest = latest_of(new.id.as_deref())
                .ok_or_else(|| CoreError::Invalid("a version's files change an artifact: give its id".into()))?;
            let hash =
                latest.blob.parse().map_err(|_| CoreError::Invalid("the latest version's content isn't kept here".into()))?;
            new.content = Some(
                String::from_utf8(self.store.blobs().get(hash).await?)
                    .map_err(|_| CoreError::Invalid("the latest version isn't text".into()))?,
            );
        }
        let mut edited_files: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
        for edit in &file_edits {
            let path = edit.file.clone().unwrap_or_default();
            let source = match edited_files.get(&path) {
                Some(source) => source.clone(),
                None => {
                    let file = latest_of(new.id.as_deref())
                        .and_then(|latest| latest.files.as_ref())
                        .and_then(|files| files.get(&path))
                        .ok_or_else(|| CoreError::Invalid(format!("the latest version has no file {path}")))?;
                    let hash = file.blob.parse().map_err(|_| CoreError::Invalid(format!("{path} isn't kept here")))?;
                    String::from_utf8(self.store.blobs().get(hash).await?)
                        .map_err(|_| CoreError::Invalid(format!("{path} isn't text, so it's replaced, not edited")))?
                }
            };
            let edited = silt_proto::artifact::apply_edits(&source, std::slice::from_ref(edit))
                .map_err(|error| CoreError::Invalid(format!("{path}: {error}")))?;
            edited_files.insert(path, edited);
        }
        if let Some(patch) = new.patch.take() {
            if new.content.is_some() || new.path.is_some() || !new.edits.is_empty() {
                return Err(CoreError::Invalid("give a patch, or content, a path or edits, not more than one".into()));
            }
            let latest = latest_of(new.id.as_deref())
                .ok_or_else(|| CoreError::Invalid("a patch changes an artifact: give its id".into()))?;
            if !silt_proto::artifact_types::is_type(&latest.kind) {
                return Err(CoreError::Invalid(format!("a {} artifact is changed by edits, not a patch", latest.kind)));
            }
            let hash =
                latest.blob.parse().map_err(|_| CoreError::Invalid("the latest version's content isn't kept here".into()))?;
            let source = String::from_utf8(self.store.blobs().get(hash).await?)
                .map_err(|_| CoreError::Invalid("the latest version isn't text".into()))?;
            new.content = Some(silt_proto::artifact_types::apply_patch(&source, &patch).map_err(CoreError::Invalid)?);
        }
        if !new.edits.is_empty() {
            if new.content.is_some() || new.path.is_some() {
                return Err(CoreError::Invalid("give edits, or content or a path, not both".into()));
            }
            let id = new.id.as_deref().ok_or_else(|| CoreError::Invalid("edits change an artifact: give its id".into()))?;
            let latest = artifacts
                .iter()
                .filter(|artifact| artifact.id == id)
                .max_by_key(|artifact| artifact.version)
                .ok_or_else(|| CoreError::Invalid(format!("this thread has no artifact {id}")))?;
            if !matches!(latest.kind.as_str(), "html" | "svg" | "markdown" | "mermaid") {
                return Err(CoreError::Invalid(format!("a {} artifact is changed by a new file, not edits", latest.kind)));
            }
            let hash =
                latest.blob.parse().map_err(|_| CoreError::Invalid("the latest version's content isn't kept here".into()))?;
            let source = String::from_utf8(self.store.blobs().get(hash).await?)
                .map_err(|_| CoreError::Invalid("the latest version isn't text".into()))?;
            let edited =
                silt_proto::artifact::apply_edits(&source, &new.edits).map_err(|error| CoreError::Invalid(error.to_string()))?;
            new.content = Some(edited);
        }
        let file = match &new.path {
            Some(path) => {
                let checkout =
                    checkout.as_deref().ok_or_else(|| CoreError::Invalid("a page saves its own source, not a file".into()))?;
                Some(readable_file(path, checkout, &self.show_denies(workspace, checkout))?)
            }
            None => None,
        };
        // A doc's or a sheet's later version is a snapshot of it as it
        // stands; content given for a doc replaces its text (ADR 0077).
        let edited_id = new.id.as_deref().filter(|_| silt_proto::edited::is_edited(&kind)).map(str::to_owned);
        if let Some(existing) = &edited_id {
            if kind == "doc"
                && let Some(text) = new.content.take()
            {
                let current = self.doc_data(&thread.to_string(), existing, silt_proto::edited::DocRequest::Read).await?;
                let length = current["text"].as_str().unwrap_or_default().chars().count();
                let edit = silt_proto::edited::DocEdit::Splice { pos: 0, delete: length, insert: text };
                self.doc_data(
                    &thread.to_string(),
                    existing,
                    silt_proto::edited::DocRequest::Edit { edits: vec![edit], base: None },
                )
                .await?;
            }
            if new.content.is_none() && new.path.is_none() {
                new.content = Some(self.edited_snapshot(thread, existing, &kind).await?);
            }
        }
        // An image, a video or a sound from a file is kept as it is, however
        // large, with an image's previews (ADR 0121); an SVG, being text, isn't.
        let media = match (&file, kind.as_str()) {
            (Some(file), "image" | "video" | "audio") => self.keep_media(file, &kind, new.inline).await?,
            _ => None,
        };
        let kind = media.as_ref().map_or(kind, |media| media.kind.to_owned());
        let (bytes, media_type) = match &media {
            Some(media) => (Vec::new(), media.media_type),
            None => content_of(&new, &kind, file.as_deref())?,
        };
        let (id, version) = match new.id.as_deref() {
            Some(id) if !valid_id(id) => return Err(CoreError::Invalid(format!("{id} isn't an artifact id"))),
            Some(id) => match latest_version(artifacts.iter().copied(), id) {
                0 => return Err(CoreError::Invalid(format!("this thread has no artifact {id}"))),
                latest => (id.to_owned(), latest + 1),
            },
            None => (new_id(), 1),
        };
        let last = artifacts.iter().filter(|artifact| artifact.id == id).max_by_key(|artifact| artifact.version);
        let previous = last.map(|artifact| artifact.design_system.clone().unwrap_or_else(|| design::NONE.to_owned()));
        let description = described.or_else(|| last.and_then(|artifact| artifact.description.clone()));
        let capabilities = match &new.capabilities {
            None => last.and_then(|artifact| artifact.capabilities.clone()),
            Some(declared) if declared.is_empty() => None,
            Some(declared) => Some(silt_proto::artifact::checked_capabilities(declared).map_err(CoreError::Invalid)?),
        };
        let files = self
            .version_files(
                last.and_then(|artifact| artifact.files.clone()).unwrap_or_default(),
                std::mem::take(&mut new.files),
                edited_files,
                &kind,
                checkout.as_deref(),
                workspace,
                media.as_ref().map_or(bytes.len() as u64, |media| media.size),
            )
            .await?;
        // A doc or a sheet is edited by anyone who may comment unless it says
        // otherwise, which the server checks by its declaration; a whiteboard
        // made before it took images takes them from its next version.
        let capabilities = silt_proto::artifact::with_kind_defaults(&kind, capabilities);
        let mut missing = None;
        let styled = if matches!(kind.as_str(), "html" | "data") {
            let workspace_default = self.workspace_design_system(workspace);
            let repository = checkout.as_deref().and_then(design::project_default);
            let picked = design::project_choices(&self.data_dir).remove(&self.threads[&thread].repo);
            let defaults = design::Defaults {
                picked: picked.as_deref(),
                repository: repository.as_deref(),
                workspace: workspace_default.as_deref(),
            };
            let asked = new.design_system.as_deref().map(str::trim).is_some_and(|name| !name.is_empty());
            match design::chosen(new.design_system.as_deref(), previous.as_deref(), defaults) {
                Some(name) => match design::find(&design::systems(checkout.as_deref(), &self.data_dir), name) {
                    Ok(system) => Some((system.name.to_string(), system.compiled()?)),
                    // A name carried over from the last version or a default
                    // may be one this machine lacks, or one Silt no longer
                    // ships (ADR 0087): the version goes unstyled and says so.
                    Err(_) if !asked => {
                        missing = Some(name.to_owned());
                        None
                    }
                    Err(error) => return Err(error),
                },
                None => None,
            }
        } else {
            None
        };

        // Not redacted: a data: URI or an SRI hash reads as a secret, and
        // redacting it breaks the page (ADR 0071).
        let (size, blob) = match &media {
            Some(media) => (media.size, media.blob),
            None => (bytes.len() as u64, self.store.blobs().put(&bytes).await?),
        };
        let family = self.threads[&thread].family;
        let name = format!("artifact/{id}/v{version}/{}", file_name(&kind, media_type));
        let page_session = reference.clone();
        self.append_conv(family, thread, Author::User, ConvOp::Attachment { session: reference.clone(), name, blob }).await?;
        for preview in media.iter().flat_map(|media| &media.previews) {
            let name = format!(
                "artifact/{id}/v{version}/preview-{}.{}",
                preview.height.max(preview.width),
                extension(&preview.media_type)
            );
            let blob = preview.blob.parse().map_err(|_| CoreError::Invalid("a preview isn't kept".into()))?;
            self.append_conv(family, thread, Author::User, ConvOp::Attachment { session: reference.clone(), name, blob }).await?;
        }
        for (path, file, added) in &files {
            if *added {
                let blob = file.blob.parse().map_err(|_| CoreError::Invalid(format!("{path} isn't kept")))?;
                let name = format!("artifact/{id}/v{version}/files/{path}");
                self.append_conv(family, thread, Author::User, ConvOp::Attachment { session: reference.clone(), name, blob })
                    .await?;
            }
        }
        let files: std::collections::BTreeMap<String, silt_proto::artifact::ArtifactFile> =
            files.into_iter().map(|(path, file, _)| (path, file)).collect();
        let (design_system, style, dropped) = match styled {
            Some((system, compiled)) => {
                let style = self.store.blobs().put(compiled.css.as_bytes()).await?;
                let name = format!("artifact/{id}/v{version}/design-system.css");
                self.append_conv(family, thread, Author::User, ConvOp::Attachment { session: reference, name, blob: style })
                    .await?;
                (Some(system), Some(style.to_string()), compiled.dropped)
            }
            None => (None, None, Vec::new()),
        };
        let contract = if kind == "html" {
            let kept = last.and_then(|artifact| artifact.contract.as_deref());
            Some(silt_proto::artifact::contract_for(new.contract.as_deref(), kept).map_err(CoreError::Invalid)?)
        } else {
            None
        };
        let view = ArtifactView {
            contract,
            id: id.clone(),
            version,
            title,
            kind,
            media_type: media_type.to_owned(),
            blob: blob.to_string(),
            size,
            inline: new.inline,
            caption,
            design_system: design_system.clone(),
            style,
            note,
            description,
            capabilities,
            files: (!files.is_empty()).then_some(files),
            width: media.as_ref().and_then(|media| media.width),
            height: media.as_ref().and_then(|media| media.height),
            previews: media.map(|media| media.previews).unwrap_or_default(),
            by: match &recorded {
                Recorded::ByRun => None,
                Recorded::ByPage(by) => Some(by.clone()),
            },
        };
        let line = silt_agents::acp::artifact(&view);
        match recorded {
            Recorded::ByRun => self.record_acp(thread, &line).await?,
            // Recorded in the session this machine keeps, where it keeps it,
            // so its readers see the line; else straight onto the log.
            Recorded::ByPage(_) if self.session_mut(&page_session.id).is_some() => {
                self.record_line(&page_session.id, "main", line, None).await?;
            }
            Recorded::ByPage(_) => {
                let op = ConvOp::Native { session: page_session, file: SessionFile::Main, line };
                self.append_conv(family, thread, Author::User, op).await?;
            }
        }
        if version == 1 && silt_proto::edited::is_edited(&view.kind) {
            self.seed_edited(thread, &id, &view.kind, std::str::from_utf8(&bytes).unwrap_or_default()).await?;
        }
        Ok(ArtifactPut { id, version, design_system, dropped, missing })
    }

    /// The design system a run reads before making an artifact: the one
    /// named, else its project's default, else its workspace's (ADR 0071).
    pub(crate) async fn artifact_guide(&self, token: &str, asked: Option<String>) -> Result<ArtifactGuide, CoreError> {
        let hash = blake3::hash(token.as_bytes());
        let silt_store::RunToken { thread, workspace, .. } = self
            .store
            .run_token(hash.as_bytes())
            .await?
            .ok_or_else(|| CoreError::Invalid("this run's token isn't known here".into()))?;
        let checkout = self.acp_run_place(thread).map(|(_, checkout)| checkout);
        let systems = design::systems(checkout.as_deref(), &self.data_dir);
        let repository = checkout.as_deref().and_then(design::project_default);
        let workspace_default = self.workspace_design_system(&workspace);
        let picked = design::project_choices(&self.data_dir).remove(&self.threads[&thread].repo);
        let defaults = design::Defaults {
            picked: picked.as_deref(),
            repository: repository.as_deref(),
            workspace: workspace_default.as_deref(),
        };
        let (name, why) = match asked.as_deref() {
            Some(asked) => (design::chosen(Some(asked), None, defaults), "asked for"),
            None => match defaults.first() {
                Some((name, why)) => (design::chosen(Some(name), None, defaults), why),
                None => (None, ""),
            },
        };
        // Only a name asked for must exist; a default naming one this
        // machine lacks leaves none applying (ADR 0087).
        let (system, missing) = match name.map(|name| (name, design::find(&systems, name))) {
            None => (None, None),
            Some((_, Ok(system))) => (Some(system), None),
            Some((_, Err(error))) if asked.is_some() => return Err(error),
            Some((name, Err(_))) => (None, Some((name.to_owned(), why.to_owned()))),
        };
        Ok(ArtifactGuide {
            system: system.as_ref().map(|system| system.view(true)),
            why: system.is_some().then(|| why.to_owned()),
            systems: systems.iter().map(|system| system.view(false)).collect(),
            missing,
        })
    }

    /// A version of an artifact of the thread `token` was made for, the
    /// latest when `version` is none, as the agent revises it after a
    /// handoff or a fork.
    pub(crate) async fn artifact_read(&self, token: &str, id: &str, version: Option<u32>) -> Result<ArtifactRead, CoreError> {
        if !valid_id(id) {
            return Err(CoreError::Invalid(format!("{id} isn't an artifact id")));
        }
        let hash = blake3::hash(token.as_bytes());
        let silt_store::RunToken { thread, .. } = self
            .store
            .run_token(hash.as_bytes())
            .await?
            .ok_or_else(|| CoreError::Invalid("this run's token isn't known here".into()))?;
        self.artifact_version(thread, id, version).await
    }

    /// A version of one of `thread`'s artifacts as the web UI's frame route
    /// composes it (ADR 0074), the latest when `version` is none.
    pub(crate) async fn artifact_version_of(
        &self,
        thread: &str,
        id: &str,
        version: Option<u32>,
    ) -> Result<ArtifactRead, CoreError> {
        if !valid_id(id) {
            return Err(CoreError::Invalid(format!("{id} isn't an artifact id")));
        }
        let thread = self.find_thread(thread)?;
        self.artifact_version(thread, id, version).await
    }

    async fn artifact_version(&self, thread: ThreadId, id: &str, version: Option<u32>) -> Result<ArtifactRead, CoreError> {
        let entries = self.history_entries(thread);
        let versions: Vec<&ArtifactView> =
            entries.iter().filter_map(|(_, entry)| entry.artifact.as_ref()).filter(|artifact| artifact.id == id).collect();
        let latest = latest_version(versions.iter().copied(), id);
        if latest == 0 {
            return Err(CoreError::Invalid(format!("this thread has no artifact {id}")));
        }
        let wanted = version.unwrap_or(latest);
        let artifact = versions
            .iter()
            .find(|artifact| artifact.version == wanted)
            .ok_or_else(|| CoreError::Invalid(format!("artifact {id} has versions 1 to {latest}, not {wanted}")))?;
        let blob: BlobHash = artifact.blob.parse().map_err(|_| CoreError::Invalid("the version's blob doesn't read".into()))?;
        refuse_whole(&artifact.media_type, self.store.blobs().size(blob))?;
        let family = self.threads[&thread].family;
        let bytes = self.blob(family, blob).await?;
        let style = match artifact.style.as_deref().and_then(|style| style.parse::<BlobHash>().ok()) {
            Some(style) => Some(String::from_utf8_lossy(&self.blob(family, style).await?).into_owned()),
            None => None,
        };
        Ok(ArtifactRead {
            id: id.to_owned(),
            version: wanted,
            latest,
            title: artifact.title.clone(),
            kind: artifact.kind.clone(),
            media_type: artifact.media_type.clone(),
            design_system: artifact.design_system.clone(),
            data: BASE64.encode(bytes),
            style,
        })
    }

    /// The design system picked for each project on this machine.
    pub(crate) fn project_design_systems(&self) -> std::collections::BTreeMap<String, String> {
        design::project_choices(&self.data_dir)
    }

    /// Picks the design system a project's artifacts take on this machine,
    /// above the repository's default and the workspace's; `None` drops it.
    pub(crate) fn set_project_design_system(&self, repo: &str, name: Option<&str>) -> Result<&'static str, CoreError> {
        design::set_project_choice(&self.data_dir, repo, name)?;
        Ok("design system saved")
    }

    /// The person's design systems and the built-in ones, and a clone's own.
    pub(crate) fn design_systems(&self, clone: Option<&std::path::Path>) -> Vec<DesignSystemView> {
        design::systems(clone, &self.data_dir).iter().map(|system| system.view(false)).collect()
    }

    /// An artifact's content, if an artifact of `thread`'s history names
    /// `blob`; no other blob is served this way.
    pub(crate) async fn artifact_content(&self, thread: &str, blob: &str) -> Result<ArtifactContent, CoreError> {
        let thread = self.find_thread(thread)?;
        let media_type = self
            .artifact_media_type(thread, blob)
            .ok_or_else(|| CoreError::Invalid(format!("this thread has no artifact {blob}")))?;
        let hash: BlobHash = blob.parse().map_err(|_| CoreError::Invalid(format!("{blob} isn't a blob")))?;
        refuse_whole(&media_type, self.store.blobs().size(hash))?;
        let bytes = self.blob(self.threads[&thread].family, hash).await?;
        Ok(ArtifactContent { media_type, data: BASE64.encode(bytes) })
    }

    fn artifact_media_type(&self, thread: ThreadId, blob: &str) -> Option<String> {
        self.history_entries(thread)
            .iter()
            .filter_map(|(_, entry)| entry.artifact.as_ref())
            .find_map(|artifact| artifact.media_type_of(blob))
    }
}

/// Refuses to read a video, a sound, or anything over [`ARTIFACT_BYTES`],
/// whole into one answer: it's read by range from its blob (ADR 0121).
fn refuse_whole(media_type: &str, size: Option<u64>) -> Result<(), CoreError> {
    let large = size.is_some_and(|size| size > ARTIFACT_BYTES);
    if silt_media::plays(media_type) || large {
        return Err(CoreError::Invalid("this file is read by range from its blob, not whole".into()));
    }
    Ok(())
}

/// The name a version is kept under beside the session.
fn file_name(kind: &str, media_type: &str) -> &'static str {
    match (kind, media_type) {
        ("html", _) => "index.html",
        ("svg", _) | (_, "image/svg+xml") => "image.svg",
        ("markdown", _) => "index.md",
        ("mermaid", _) => "diagram.mmd",
        (_, "application/json") => "content.json",
        (_, "image/png") => "image.png",
        (_, "image/jpeg") => "image.jpg",
        (_, "image/gif") => "image.gif",
        (_, "image/webp") => "image.webp",
        (_, "video/mp4") => "video.mp4",
        (_, "video/webm") => "video.webm",
        (_, "video/quicktime") => "video.mov",
        (_, "video/x-matroska") => "video.mkv",
        (_, "audio/mpeg") => "audio.mp3",
        (_, "audio/wav") => "audio.wav",
        (_, "audio/ogg") => "audio.ogg",
        (_, "audio/flac") => "audio.flac",
        (_, "audio/mp4") => "audio.m4a",
        (_, "audio/aac") => "audio.aac",
        (_, "audio/webm") => "audio.webm",
        (_, "audio/x-matroska") => "audio.mka",
        _ => "content",
    }
}

/// A preview's file extension, by its media type.
pub(crate) fn extension(media_type: &str) -> &'static str {
    match media_type {
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/png" => "png",
        _ => "bin",
    }
}

/// An image, a video or a sound an agent showed, kept as given (ADR 0121).
pub(crate) struct KeptMedia {
    pub(crate) kind: &'static str,
    pub(crate) media_type: &'static str,
    pub(crate) blob: BlobHash,
    pub(crate) size: u64,
    pub(crate) width: Option<u32>,
    pub(crate) height: Option<u32>,
    pub(crate) previews: Vec<silt_proto::view::PreviewView>,
}

/// The first bytes of the file, as [`silt_media::sniff`] reads them.
pub(crate) fn head_of(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut head = Vec::with_capacity(silt_media::HEAD);
    std::fs::File::open(path)?.take(silt_media::HEAD as u64).read_to_end(&mut head)?;
    Ok(head)
}

impl Core {
    /// Keeps the image, video or sound at `file` without reading it whole,
    /// with an image's previews; `None` for an SVG, which goes as text.
    /// `either` takes whichever it is, as `silt_show` does.
    pub(crate) async fn keep_media(&self, file: &Path, kind: &str, either: bool) -> Result<Option<KeptMedia>, CoreError> {
        use silt_media::Kind;
        let found = silt_media::sniff(&head_of(file)?);
        let (media_type, found) = match found {
            Some(("image/svg+xml", _)) => return Ok(None),
            Some(found) => found,
            None if kind == "video" => {
                return Err(CoreError::Invalid(format!("a video must be {}", silt_proto::artifact::VIDEO_FORMATS)));
            }
            None if kind == "audio" => {
                return Err(CoreError::Invalid(format!("a sound must be {}", silt_proto::artifact::AUDIO_FORMATS)));
            }
            None if either => {
                return Err(CoreError::Invalid(format!(
                    "silt_show shows an image ({}), a video ({}) or a sound ({})",
                    silt_proto::artifact::IMAGE_FORMATS,
                    silt_proto::artifact::VIDEO_FORMATS,
                    silt_proto::artifact::AUDIO_FORMATS,
                )));
            }
            None => return Ok(None),
        };
        let kind = match (found, kind, either) {
            (Kind::Image, _, true) | (Kind::Image, "image", _) => "image",
            (Kind::Video, _, true) | (Kind::Video, "video", _) => "video",
            (Kind::Audio, _, true) | (Kind::Audio, "audio", _) => "audio",
            (Kind::Video, _, false) => return Err(CoreError::Invalid("this is a video: give kind video".into())),
            (Kind::Audio, _, false) => return Err(CoreError::Invalid("this is a sound: give kind audio".into())),
            (Kind::Image, _, false) => return Err(CoreError::Invalid("this is an image: give kind image".into())),
        };
        let (blob, size) = self.store.blobs().put_file(file, false).await?;
        let (width, height, previews) = if kind == "image" { self.previews_of(file).await? } else { (None, None, Vec::new()) };
        Ok(Some(KeptMedia { kind, media_type, blob, size, width, height, previews }))
    }

    /// An image's size and previews, each kept as a blob; an image that
    /// can't be decoded gets none, and the viewer offers its original.
    pub(crate) async fn previews_of(
        &self,
        file: &Path,
    ) -> Result<(Option<u32>, Option<u32>, Vec<silt_proto::view::PreviewView>), CoreError> {
        let path = file.to_owned();
        let made = tokio::task::spawn_blocking(move || silt_media::previews(&path)).await.map_err(std::io::Error::other)?;
        let made = match made {
            Ok(made) => made,
            Err(error) => {
                tracing::warn!(%error, "an image got no previews");
                let size = silt_media::dimensions(file);
                return Ok((size.map(|size| size.0), size.map(|size| size.1), Vec::new()));
            }
        };
        let mut previews = Vec::new();
        for preview in made.previews {
            let blob = self.store.blobs().put(&preview.bytes).await?;
            previews.push(silt_proto::view::PreviewView {
                blob: blob.to_string(),
                media_type: preview.media_type.to_owned(),
                width: preview.width,
                height: preview.height,
                size: preview.bytes.len() as u64,
            });
        }
        Ok((Some(made.width), Some(made.height), previews))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new(kind: &str, content: Option<&str>) -> NewArtifact {
        NewArtifact {
            contract: None,
            title: "t".into(),
            kind: kind.into(),
            content: content.map(str::to_owned),
            path: None,
            id: None,
            caption: None,
            inline: false,
            design_system: None,
            edits: Vec::new(),
            note: None,
            description: None,
            capabilities: None,
            files: Default::default(),
            patch: None,
        }
    }

    #[test]
    fn ids_are_twelve_hex_characters() {
        assert!(valid_id(&new_id()));
        assert!(valid_id("0123456789ab"));
        for bad in ["0123456789AB", "0123456789a", "../etc/pass", "0123456789abc", ""] {
            assert!(!valid_id(bad), "{bad}");
        }
    }

    #[test]
    fn content_is_checked_against_its_kind() {
        assert_eq!(content_of(&new("html", Some("<p>hi</p>")), "html", None).expect("html").1, "text/html");
        assert_eq!(content_of(&new("svg", Some("<svg></svg>")), "svg", None).expect("svg").1, "image/svg+xml");
        assert!(content_of(&new("svg", Some("<p>no</p>")), "svg", None).is_err());
        assert!(content_of(&new("pdf", Some("x")), "pdf", None).is_err());
        assert!(content_of(&new("image", Some("not an image")), "image", None).is_err());
        assert_eq!(content_of(&new("image", Some("<svg/>")), "image", None).expect("svg image").1, "image/svg+xml");
        assert!(content_of(&new("html", None), "html", None).is_err(), "nothing to keep");
        assert!(content_of(&new("video", Some("x")), "video", None).is_err(), "a video comes from a file");
        assert!(content_of(&new("audio", Some("x")), "audio", None).is_err(), "so does a sound");
    }

    #[test]
    fn a_path_must_be_a_file_outside_denied_folders() {
        let checkout = tempfile::tempdir().expect("temp dir");
        let denied = tempfile::tempdir().expect("temp dir");
        std::fs::write(checkout.path().join("chart.svg"), "<svg/>").expect("write");
        std::fs::write(denied.path().join("secret.html"), "<p>no</p>").expect("write");
        std::fs::create_dir(checkout.path().join("folder")).expect("dir");
        let denies = Denies { folders: vec![denied.path().to_owned()], own_chat: None };
        assert!(readable_file("chart.svg", checkout.path(), &denies).is_ok());
        let secret = denied.path().join("secret.html");
        assert!(readable_file(&secret.to_string_lossy(), checkout.path(), &denies).is_err());
        assert!(readable_file("folder", checkout.path(), &denies).is_err());
        assert!(readable_file("missing.png", checkout.path(), &denies).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&secret, checkout.path().join("link.html")).expect("link");
            assert!(readable_file("link.html", checkout.path(), &denies).is_err(), "a link into a denied folder");
        }
    }

    #[test]
    fn a_chat_shows_its_own_folder_and_nothing_else_in_the_data_dir() {
        let data = tempfile::tempdir().expect("temp dir");
        let chat = data.path().join("chats/a-chat");
        let other = data.path().join("chats/another");
        std::fs::create_dir_all(&chat).expect("dir");
        std::fs::create_dir_all(&other).expect("dir");
        std::fs::write(chat.join("tree.png"), "png").expect("write");
        std::fs::write(other.join("theirs.png"), "png").expect("write");
        std::fs::write(data.path().join("redaction-key"), "key").expect("write");
        let key = data.path().join("redaction-key");
        let project = Denies { folders: vec![data.path().to_owned()], own_chat: None };
        assert!(readable_file(&chat.join("tree.png").to_string_lossy(), &chat, &project).is_err(), "not its own chat");
        let own = Denies { folders: vec![data.path().to_owned()], own_chat: Some(chat.clone()) };
        assert!(readable_file("tree.png", &chat, &own).is_ok());
        assert!(readable_file(&key.to_string_lossy(), &chat, &own).is_err(), "the rest of Silt's data");
        assert!(readable_file("../another/theirs.png", &chat, &own).is_err(), "another chat");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&key, chat.join("link.png")).expect("link");
            assert!(readable_file("link.png", &chat, &own).is_err(), "a link out of the chat");
        }
    }

    #[test]
    fn versions_count_up_per_id() {
        let view = |id: &str, version| ArtifactView {
            contract: None,
            id: id.into(),
            version,
            title: "t".into(),
            kind: "html".into(),
            media_type: "text/html".into(),
            blob: String::new(),
            size: 0,
            inline: false,
            caption: None,
            design_system: None,
            style: None,
            note: None,
            description: None,
            capabilities: None,
            by: None,
            files: None,
            width: None,
            height: None,
            previews: Vec::new(),
        };
        let all = [view("aaaaaaaaaaaa", 1), view("aaaaaaaaaaaa", 2), view("bbbbbbbbbbbb", 1)];
        assert_eq!(latest_version(&all, "aaaaaaaaaaaa"), 2);
        assert_eq!(latest_version(&all, "cccccccccccc"), 0);
    }
}
