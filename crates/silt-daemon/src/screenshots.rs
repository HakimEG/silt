//! Screenshots of a computer stay on the machine that took them (ADR 0161).
//! Capture keeps each as a local blob and records its line with a stub in
//! its place, unless the thread's workspace syncs them. It's done where a
//! line is staged, so it holds with or without a daemon (ADR 0018).

use std::collections::HashSet;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use silt_agents::screenshot::{self, Kept};
use silt_log::{ConvOp, Op, SessionRef};
use silt_proto::view::HistoryEntry;
use silt_types::FamilyId;

use crate::core::{Core, CoreError};

/// How far back a family's log is searched for the call a screenshot
/// answers. It's almost always the line before.
const LOOKBACK: usize = 4096;

impl Core {
    /// Loads what [`Core::keep_screenshots`] decides by, before a line
    /// that may need it is staged. A daemon has it from the start; a hook
    /// capturing on its own reads it here.
    pub(crate) async fn ready_for_screenshots(&mut self, line: &str) -> Result<(), CoreError> {
        if !self.workspace_choices_loaded && line.contains("\"base64\"") {
            self.load_workspace_choices().await?;
        }
        Ok(())
    }

    /// `line` of `session` with its computer screenshots kept here as blobs
    /// and stubs in their place, unless the family's workspace syncs them.
    pub(crate) fn keep_screenshots(&self, family: FamilyId, session: &SessionRef, line: String) -> Result<String, CoreError> {
        let answered = screenshot::imaged_results(&session.agent, &line);
        if answered.is_empty() {
            return Ok(line);
        }
        let computer = self.computer_calls(family, session, &line, answered);
        if computer.is_empty() {
            return Ok(line);
        }
        let rules = silt_workspace::ComputerRules::of(&self.effective_policy(&self.family_workspace(family)));
        if rules.sync_screenshots {
            return Ok(line);
        }
        let machine = self
            .remote_of(family)
            .map(|remote| remote.config.name.clone())
            .filter(|name| !name.is_empty())
            .or_else(silt_os::host_name)
            .unwrap_or_else(|| "another machine".into());
        let blobs = self.store.blobs();
        let mut failed = None;
        let stubbed = screenshot::stub(
            &session.agent,
            &line,
            |id| computer.contains(id),
            |found| {
                let bytes = BASE64.decode(found.data).ok()?;
                let blob = blobs.put_blocking(&bytes).map_err(|error| failed = Some(error)).ok()?;
                let (width, height) = silt_media::dimensions_of(&bytes).unzip();
                Some(Kept {
                    media_type: found.media_type.to_owned(),
                    blob: blob.to_string(),
                    size: bytes.len() as u64,
                    width,
                    height,
                    machine: machine.clone(),
                })
            },
        );
        if let Some(error) = failed {
            return Err(error.into());
        }
        Ok(stubbed.unwrap_or(line))
    }

    /// Those of `answered`, the calls `line` answers with an image, that
    /// drive a computer, found in `line` or in the session's lines before.
    fn computer_calls(&self, family: FamilyId, session: &SessionRef, line: &str, answered: Vec<String>) -> HashSet<String> {
        let mut left: HashSet<String> = answered.into_iter().collect();
        let mut computer = HashSet::new();
        let mut look = |line: &str, left: &mut HashSet<String>| {
            for (id, name) in screenshot::calls(&session.agent, line) {
                if left.remove(&id) && screenshot::is_computer_tool(&name) {
                    computer.insert(id);
                }
            }
        };
        look(line, &mut left);
        for delta in crate::sync::log_of(&self.families, family).iter().rev().take(LOOKBACK) {
            if left.is_empty() {
                break;
            }
            if let Op::Conv(ConvOp::Native { session: of, line, .. }) = &delta.op
                && of == session
                && left.iter().any(|id| line.contains(id.as_str()))
            {
                look(line, &mut left);
            }
        }
        computer
    }

    /// `entry` as this machine shows it: a screenshot kept here is shown,
    /// not said to be elsewhere.
    pub(crate) fn shown_here(&self, mut entry: HistoryEntry) -> HistoryEntry {
        if let Some(stored) = entry.image.as_mut().and_then(|image| image.stored.as_mut())
            && stored.kept_on.is_some()
            && stored.blob.parse().is_ok_and(|blob| self.store.blobs().contains(blob))
        {
            stored.kept_on = None;
        }
        entry
    }

    /// `lines` as an agent reads them back here: each screenshot this
    /// machine keeps put back, and words in place of the others.
    pub(crate) async fn screenshots_restored(&self, lines: Vec<String>) -> Result<Vec<String>, CoreError> {
        let mut restored = Vec::with_capacity(lines.len());
        for line in lines {
            let stubs = screenshot::stubs(&line);
            if stubs.is_empty() {
                restored.push(line);
                continue;
            }
            let mut here = Vec::new();
            for kept in stubs {
                if let Some(blob) = kept.blob().filter(|blob| self.store.blobs().contains(*blob)) {
                    here.push((kept.blob, BASE64.encode(self.store.blobs().get(blob).await?)));
                }
            }
            let unstubbed =
                screenshot::unstub(&line, |kept| here.iter().find(|(blob, _)| *blob == kept.blob).map(|(_, data)| data.clone()));
            restored.push(unstubbed.unwrap_or(line));
        }
        Ok(restored)
    }
}
