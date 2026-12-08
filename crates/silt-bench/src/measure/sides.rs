//! `daemon.agent_event` and `daemon.files_event`: the longest event each
//! side of the daemon takes a turn for (ADR 0169) while an agent's command
//! moves thousands of files in a checkout of 20k and the agent goes on
//! with its turn. The agent's side stays responsive only as long as each
//! of its events is short, and the files' side falls behind by as long as
//! each of its takes.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use exn::{Exn, ResultExt};
use silt_daemon::protocol::{LongestEvent, Request};
use silt_daemon::{NewRun, Recorder};

use crate::budgets::{AGENT_EVENT, FILES_EVENT, Measured};
use crate::daemon::Home;
use crate::fixtures::write_repo;
use crate::{BenchError, fail};

const FILES: usize = 20_000;
/// Directories of a hundred files each that the command moves.
const MOVED: usize = 30;
const TOOLS: usize = 3;

pub async fn measure(silt: &Path, root: &Path) -> Result<Vec<(&'static str, Measured)>, Exn<BenchError>> {
    let home = Home::new(silt, root);
    let repo = root.join("repo");
    let started = Instant::now();
    write_repo(&repo, FILES).or_raise(|| BenchError("cannot write the 20k-file repository".into()))?;
    let session = uuid::Uuid::new_v4().to_string();
    let run = NewRun { cwd: &repo, agent: "claude", session_id: Some(&session), isolated: false };
    drop(Recorder::start(&home.data, run).await.or_raise(|| BenchError("cannot start a session".into()))?);
    // An mtime under 2 s old isn't trusted, so a fresh checkout's files
    // would all be read at the first compare.
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    eprintln!("silt-bench: {FILES} files set up in {:.1?}", started.elapsed());

    let daemon = home.start()?;
    let hook = |event: &str, tool: usize| {
        let input = serde_json::json!({
            "session_id": session,
            "hook_event_name": event,
            "prompt": "move the cache",
            "tool_name": "Bash",
            "tool_use_id": format!("toolu_{tool}"),
            "tool_input": { "command": "scripts/move.sh" },
        });
        home.request(&Request::Hook { event: event.to_owned(), input })
    };
    // The first compare after a daemon starts is of the whole checkout,
    // and isn't what this measures.
    hook("UserPromptSubmit", 0)?;
    home.request(&Request::LongestEvents { reset: true })?;
    for tool in 0..TOOLS {
        hook("PreToolUse", tool)?;
        for dir in 0..MOVED {
            let from = repo.join(format!("src/d{}", tool * MOVED + dir));
            let to = repo.join(format!("moved/t{tool}/d{dir}"));
            fs::create_dir_all(to.parent().expect("under the repository"))
                .or_raise(|| BenchError("cannot make a directory".into()))?;
            fs::rename(&from, &to).or_raise(|| BenchError("the command can't move a directory".into()))?;
        }
        // Answered once what the command changed is recorded.
        hook("PostToolUse", tool)?;
    }
    hook("Stop", TOOLS)?;
    let longest = home.request(&Request::LongestEvents { reset: false })?;
    daemon.stop()?;

    let longest: Vec<LongestEvent> =
        serde_json::from_value(longest).or_raise(|| BenchError("the daemon's longest events don't read".into()))?;
    let of = |side: &str| {
        let found =
            longest.iter().find(|event| event.side == side).ok_or_else(|| fail(format!("the daemon has no {side} side")))?;
        eprintln!("silt-bench: the {side} side's longest event was {} for {} ms", found.event, found.ms);
        Ok::<_, Exn<BenchError>>(Measured::Time(Duration::from_millis(found.ms)))
    };
    Ok(vec![(AGENT_EVENT, of("agent")?), (FILES_EVENT, of("files")?)])
}
