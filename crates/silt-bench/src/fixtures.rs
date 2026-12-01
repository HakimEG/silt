//! Fixtures as big as real use (ADR 0034), generated the same way every
//! time and cached, since writing them takes longer than some budgets.

use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

/// Bump when a generator changes, so no stale fixture is measured.
const FIXTURE_VERSION: u32 = 2;

pub const TRANSCRIPT_BYTES: u64 = 100_000_000;
pub const REPO_FILES: usize = 50_000;
pub const SESSION_ID: &str = "5e1f0000-0000-4000-8000-000000000001";

pub struct Fixtures {
    dir: PathBuf,
}

impl Fixtures {
    pub fn in_dir(root: &Path) -> Self {
        Self { dir: root.join(format!("v{FIXTURE_VERSION}")) }
    }

    pub fn transcript(&self) -> io::Result<PathBuf> {
        let path = self.dir.join("transcript.jsonl");
        cached(&path, |p| p.is_file(), |tmp| write_transcript(tmp, TRANSCRIPT_BYTES))?;
        Ok(path)
    }

    /// The committed part of the large working tree's repository: `files`
    /// small text files and some binaries, in one commit. A run clones it
    /// and changes the clone with [`dirty`].
    pub fn tree_repo(&self, size: TreeSize) -> io::Result<PathBuf> {
        let shape = size.shape();
        let path = self.dir.join(format!("tree-repo-{}", shape.files));
        cached(&path, is_git_repo, |tmp| write_tree_repo(tmp, &shape))?;
        Ok(path)
    }

    /// A git repository of `REPO_FILES` small files in one commit.
    pub fn big_repo(&self) -> io::Result<PathBuf> {
        let path = self.dir.join("repo-50k");
        cached(&path, is_git_repo, |tmp| write_repo(tmp, REPO_FILES))?;
        Ok(path)
    }
}

fn is_git_repo(path: &Path) -> bool {
    path.join(".git").join("HEAD").is_file()
}

fn cached(path: &Path, ready: impl FnOnce(&Path) -> bool, make: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<()> {
    if ready(path) {
        return Ok(());
    }
    // Cache cleaners such as `Swatinem/rust-cache` strip files under `target/`
    // while leaving empty directories behind; replace anything incomplete.
    remove_if_exists(path)?;
    let parent = path.parent().expect("a fixture lives in a directory");
    fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(".{}.partial", path.file_name().expect("named").to_string_lossy()));
    remove_if_exists(&tmp)?;
    eprintln!("silt-bench: writing fixture {}", path.display());
    make(&tmp)?;
    fs::rename(&tmp, path)
}

fn remove_if_exists(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// How big the large working trees are: small enough for the gate to run,
/// or as big as the design aims at (docs/research/large-working-trees.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum TreeSize {
    Gate,
    Large,
}

#[derive(Debug, Clone, Copy)]
pub struct TreeShape {
    /// Tracked text files in the repository.
    pub files: usize,
    /// Tracked binaries, unchanged.
    pub tracked_binaries: usize,
    /// Untracked files, small text unless counted below.
    pub untracked: usize,
    /// Of the untracked, binaries of `BINARY_BYTES`.
    pub untracked_binaries: usize,
    /// Of the untracked, text files over the text limit (5 MiB).
    pub big_texts: usize,
    /// Of the untracked, binaries of `LARGE_BINARY_BYTES`, over 8 MiB, which
    /// a volume without clones adopts rather than copies (ADR 0146).
    pub large_binaries: usize,
    /// Small text files in the folder without commits.
    pub folder_files: usize,
    /// Sparse files in that folder, and the size of each.
    pub sparse_files: usize,
    pub sparse_bytes: u64,
}

const TRACKED_BINARY_BYTES: usize = 256 * 1024;
const BINARY_BYTES: usize = 1024 * 1024;
const BIG_TEXT_BYTES: usize = 6 * 1024 * 1024;
const LARGE_BINARY_BYTES: usize = 32 * 1024 * 1024;
/// One in this many tracked files is modified: 5%.
const MODIFIED_EVERY: usize = 20;

impl TreeSize {
    pub fn shape(self) -> TreeShape {
        match self {
            Self::Gate => TreeShape {
                files: 20_000,
                tracked_binaries: 20,
                untracked: 2_000,
                untracked_binaries: 10,
                big_texts: 2,
                large_binaries: 4,
                folder_files: 1_000,
                sparse_files: 4,
                sparse_bytes: 256 << 20,
            },
            Self::Large => TreeShape {
                files: 1_000_000,
                tracked_binaries: 200,
                untracked: 10_000,
                untracked_binaries: 100,
                big_texts: 10,
                large_binaries: 40,
                folder_files: 100_000,
                sparse_files: 16,
                sparse_bytes: 4 << 30,
            },
        }
    }
}

fn write_tree_repo(repo: &Path, shape: &TreeShape) -> io::Result<()> {
    let mut bytes = Words(0x9E37_79B9_7F4A_7C15);
    for index in 0..shape.files {
        let dir = repo.join(format!("src/d{}", index / 100));
        if index % 100 == 0 {
            fs::create_dir_all(&dir)?;
        }
        fs::write(dir.join(format!("f{index}.rs")), format!("pub fn f{index}() {{}}\n"))?;
    }
    fs::create_dir_all(repo.join("assets"))?;
    for index in 0..shape.tracked_binaries {
        fs::write(repo.join(format!("assets/a{index}.bin")), bytes.binary(TRACKED_BINARY_BYTES))?;
    }
    git(repo, &["init", "-q", "-b", "main"])?;
    git(repo, &["config", "gc.auto", "0"])?;
    git(repo, &["add", "."])?;
    git(repo, &["-c", "user.name=bench", "-c", "user.email=bench@example.com", "commit", "-q", "-m", "files"])
}

/// Changes a clone of [`Fixtures::tree_repo`] as a working tree people
/// work in looks: one tracked file in twenty modified, and untracked files,
/// some binaries and some text over the text limit.
pub fn dirty(checkout: &Path, shape: &TreeShape) -> io::Result<()> {
    let mut bytes = Words(0xD1B5_4A32_D192_ED03);
    for index in (0..shape.files).step_by(MODIFIED_EVERY) {
        let path = checkout.join(format!("src/d{}/f{index}.rs", index / 100));
        fs::write(path, format!("pub fn f{index}() {{}}\npub fn g{index}() -> u32 {{ {index} }}\n"))?;
    }
    let small = shape.untracked - shape.untracked_binaries - shape.big_texts - shape.large_binaries;
    for index in 0..small {
        let dir = checkout.join(format!("scratch/d{}", index / 100));
        if index % 100 == 0 {
            fs::create_dir_all(&dir)?;
        }
        fs::write(dir.join(format!("n{index}.txt")), bytes.sentence(40))?;
    }
    fs::create_dir_all(checkout.join("out"))?;
    for index in 0..shape.untracked_binaries {
        fs::write(checkout.join(format!("out/o{index}.bin")), bytes.binary(BINARY_BYTES))?;
    }
    for index in 0..shape.large_binaries {
        fs::write(checkout.join(format!("out/model{index}.bin")), bytes.binary(LARGE_BINARY_BYTES))?;
    }
    for index in 0..shape.big_texts {
        let line = bytes.sentence(20) + "\n";
        let text = line.repeat(BIG_TEXT_BYTES / line.len() + 1);
        fs::write(checkout.join(format!("out/log{index}.txt")), text)?;
    }
    Ok(())
}

/// A folder of large files in a git repository with no commits: what a
/// folder without git costs today. The large files are sparse, a few bytes
/// at each end around a hole, so they take next to no disk while reading
/// them still takes the time their size does. Cheap enough to write for
/// each run, so it isn't cached.
pub fn sparse_folder(folder: &Path, shape: &TreeShape) -> io::Result<()> {
    let mut words = Words(0x2F1A_9C3B_6D4E_5F70);
    for index in 0..shape.folder_files {
        let dir = folder.join(format!("notes/d{}", index / 100));
        if index % 100 == 0 {
            fs::create_dir_all(&dir)?;
        }
        fs::write(dir.join(format!("n{index}.md")), words.sentence(40))?;
    }
    fs::create_dir_all(folder.join("data"))?;
    for index in 0..shape.sparse_files {
        let mut file = fs::File::create(folder.join(format!("data/level{index}.pak")))?;
        // Each its own bytes, as the store would keep one copy of the same.
        file.write_all(b"PAK\0")?;
        file.write_all(&(index as u64).to_le_bytes())?;
        file.set_len(shape.sparse_bytes)?;
        std::io::Seek::seek(&mut file, io::SeekFrom::End(-8))?;
        file.write_all(b"\0END\xff\xfe\xfd\xfc")?;
    }
    git(folder, &["init", "-q", "-b", "main"])
}

/// A clone of `repo` at `to`, for a run to change as it likes.
pub fn clone_repo(repo: &Path, to: &Path) -> io::Result<()> {
    // Copied, not linked: the scratch dir is in /tmp, often another filesystem.
    git(Path::new("/"), &["clone", "-q", "--local", "--no-hardlinks", &repo.to_string_lossy(), &to.to_string_lossy()])
}

/// A repository of `files` small files, a hundred to a directory.
pub fn write_repo(repo: &Path, files: usize) -> io::Result<()> {
    for index in 0..files {
        let dir = repo.join(format!("src/d{}", index / 100));
        fs::create_dir_all(&dir)?;
        fs::write(dir.join(format!("f{index}.rs")), format!("pub fn f{index}() {{}}\n"))?;
    }
    git(repo, &["init", "-q", "-b", "main"])?;
    // A commit of 50k objects sets off git's auto-gc in the background, which
    // repacks them while the fixture is renamed into place and cloned.
    git(repo, &["config", "gc.auto", "0"])?;
    git(repo, &["add", "."])?;
    git(repo, &["-c", "user.name=bench", "-c", "user.email=bench@example.com", "commit", "-q", "-m", "files"])
}

fn git(dir: &Path, args: &[&str]) -> io::Result<()> {
    let status = Command::new("git").args(args).current_dir(dir).status()?;
    if status.success() { Ok(()) } else { Err(io::Error::other(format!("git {} failed", args.join(" ")))) }
}

/// Writes Claude Code transcript lines until `bytes` are written.
pub fn write_transcript(path: &Path, bytes: u64) -> io::Result<()> {
    let mut out = BufWriter::new(fs::File::create(path)?);
    let mut lines = Transcript::new("/bench/repo");
    let mut written = 0;
    while written < bytes {
        for line in lines.prompt() {
            out.write_all(line.as_bytes())?;
            out.write_all(b"\n")?;
            written += line.len() as u64 + 1;
        }
    }
    out.flush()
}

/// The lines of `prompts` turns of a small session, for fixtures where the
/// transcript isn't what's measured.
pub fn small_transcript(path: &Path, cwd: &Path, prompts: usize) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut lines = Transcript::new(&cwd.to_string_lossy());
    let text: String = (0..prompts).flat_map(|_| lines.prompt()).map(|line| line + "\n").collect();
    fs::write(path, text)
}

/// Generates lines shaped like a long real Claude Code session: per prompt,
/// a few tool calls, each with thinking, its result and hook attachments,
/// plus the small bookkeeping lines Claude writes. Tool results carry most
/// of the bytes, as they do in real sessions.
struct Transcript {
    cwd: String,
    words: Words,
    index: usize,
    parent: Option<String>,
}

impl Transcript {
    fn new(cwd: &str) -> Self {
        Self { cwd: cwd.to_owned(), words: Words(0x2545_F491_4F6C_DD1D), index: 0, parent: None }
    }

    fn prompt(&mut self) -> Vec<String> {
        let mut lines = Vec::new();
        let prompt = self.words.sentence(60);
        lines.push(self.entry("user", json!({ "message": { "role": "user", "content": prompt } })));
        for kind in ["last-prompt", "mode", "permission-mode", "ai-title", "agent-name", "bridge-session"] {
            let value = self.words.sentence(8);
            lines.push(self.entry(kind, json!({ "value": value })));
        }
        let tools = 3 + self.index % 2;
        for tool in 0..tools {
            if tool % 3 == 0 {
                let thinking = json!([{ "type": "thinking", "thinking": "", "signature": self.words.token(1600) }]);
                lines.push(self.assistant(thinking));
            }
            let id = format!("toolu_{:024x}", self.index);
            let path = format!("{}/src/d{}/f{}.rs", self.cwd, self.index % 500, self.index);
            let call = json!([{ "type": "tool_use", "id": id, "name": "Read", "input": { "file_path": path, "limit": 200 } }]);
            lines.push(self.assistant(call));
            // What the model is shown is a small part of the line; the
            // structured result beside it, which isn't searched, is most of
            // it, as in real sessions.
            let output = self.words.code(1 + usize::from(self.index.is_multiple_of(4)));
            let original = self.words.code(3 + self.index % 5);
            lines.push(self.entry(
                "user",
                json!({
                    "message": { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": id, "content": output }] },
                    "toolUseResult": {
                        "type": "text",
                        "file": { "filePath": path, "content": output, "numLines": 40 },
                        "originalFile": original,
                    },
                }),
            ));
            for event in ["PreToolUse", "PostToolUse"] {
                let attachment = json!({
                    "type": "hook_success",
                    "hookName": format!("{event}:Read"),
                    "toolUseID": id,
                    "hookEvent": event,
                    "content": "",
                    "stdout": self.words.sentence(40),
                    "stderr": "",
                    "exitCode": 0,
                    "command": "silt hook claude",
                    "durationMs": 12,
                });
                lines.push(self.entry("attachment", json!({ "attachment": attachment })));
            }
        }
        let reply = json!([{ "type": "text", "text": self.words.sentence(25) }]);
        lines.push(self.assistant(reply));
        lines
    }

    fn assistant(&mut self, content: Value) -> String {
        let message = json!({
            "model": "claude-opus-4",
            "id": format!("msg_{:024x}", self.index),
            "type": "message",
            "role": "assistant",
            "content": content,
            "stop_reason": "tool_use",
            "stop_sequence": null,
            "usage": {
                "input_tokens": 3,
                "cache_creation_input_tokens": 512,
                "cache_read_input_tokens": 98_304,
                "output_tokens": 220,
                "service_tier": "standard",
                "cache_creation": { "ephemeral_1h_input_tokens": 512, "ephemeral_5m_input_tokens": 0 },
            },
        });
        self.entry("assistant", json!({ "message": message, "requestId": format!("req_{:024x}", self.index) }))
    }

    fn entry(&mut self, kind: &str, fields: Value) -> String {
        self.index += 1;
        let uuid = format!("00000000-0000-4000-8000-{:012x}", self.index);
        let mut line = json!({
            "parentUuid": self.parent,
            "isSidechain": false,
            "type": kind,
            "uuid": uuid,
            "timestamp": format!("2026-10-20T10:{:02}:{:02}.000Z", (self.index / 60) % 60, self.index % 60),
            "userType": "external",
            "entrypoint": "cli",
            "cwd": self.cwd,
            "sessionId": SESSION_ID,
            "version": "2.1.0",
            "gitBranch": "main",
        });
        if let (Value::Object(line), Value::Object(fields)) = (&mut line, fields) {
            line.extend(fields);
        }
        self.parent = Some(uuid);
        line.to_string()
    }
}

/// Text from a fixed-seed generator, so each run writes the same bytes and
/// the search index sees varied words, as it does with real sessions.
struct Words(u64);

const WORDS: &[&str] = &[
    "the",
    "module",
    "function",
    "returns",
    "error",
    "store",
    "delta",
    "thread",
    "family",
    "fork",
    "merge",
    "commit",
    "checkout",
    "transcript",
    "session",
    "agent",
    "hook",
    "test",
    "builds",
    "passes",
    "fails",
    "reads",
    "writes",
    "index",
    "search",
    "query",
    "row",
    "chunk",
    "snapshot",
    "replica",
    "sync",
    "server",
    "daemon",
    "socket",
    "request",
    "answer",
    "budget",
    "measure",
    "parse",
    "line",
    "offset",
    "batch",
    "commit",
    "lock",
    "turn",
    "tool",
    "result",
    "file",
    "path",
    "rename",
    "diff",
    "patch",
    "review",
    "approve",
    "pull",
    "push",
    "branch",
    "graph",
    "history",
    "inbox",
    "notice",
    "project",
    "clone",
    "remote",
    "blob",
    "hash",
    "encode",
    "decode",
    "frontier",
    "version",
    "lamport",
    "actor",
    "span",
    "tree",
    "inode",
    "text",
    "anchor",
    "cursor",
    "range",
    "slice",
    "vector",
    "map",
    "set",
];

impl Words {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn word(&mut self) -> &'static str {
        #[expect(clippy::cast_possible_truncation, reason = "taken modulo a short list")]
        let index = (self.next() % WORDS.len() as u64) as usize;
        WORDS[index]
    }

    fn sentence(&mut self, words: usize) -> String {
        (0..words).map(|_| self.word()).collect::<Vec<_>>().join(" ")
    }

    /// `length` bytes that don't compress, as media and archives don't.
    fn binary(&mut self, length: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(length + 8);
        while out.len() < length {
            out.extend_from_slice(&self.next().to_le_bytes());
        }
        out.truncate(length);
        out
    }

    fn token(&mut self, length: usize) -> String {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        (0..length).map(|_| char::from(ALPHABET[(self.next() % 64) as usize])).collect()
    }

    /// About `lines` × 10 lines of Rust-looking source, as a file read
    /// returns.
    fn code(&mut self, lines: usize) -> String {
        let mut code = String::new();
        for number in 0..lines * 10 {
            let (name, other) = (self.word(), self.word());
            code.push_str(&format!(
                "{number:>6}\tpub fn {name}_{other}(&self) -> Result<{}, Error> {{ self.{other}() }}\n",
                self.word()
            ));
        }
        code
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_transcript_every_time() {
        let mut first = Transcript::new("/repo");
        let mut second = Transcript::new("/repo");
        assert_eq!(first.prompt(), second.prompt());
    }

    #[test]
    fn every_line_is_json_chained_to_the_one_before() {
        let lines = Transcript::new("/repo").prompt();
        let mut parent = Value::Null;
        for line in &lines {
            let value: Value = serde_json::from_str(line).expect("json");
            assert_eq!(value["parentUuid"], parent);
            assert_eq!(value["sessionId"], SESSION_ID);
            parent = value["uuid"].clone();
        }
    }

    #[test]
    fn lines_are_about_as_big_as_a_real_sessions() {
        let mut transcript = Transcript::new("/home/someone/project");
        let lines: Vec<String> = (0..50).flat_map(|_| transcript.prompt()).collect();
        let average = lines.iter().map(String::len).sum::<usize>() / lines.len();
        assert!((1_200..2_600).contains(&average), "{average} bytes a line");
    }

    /// Tool results shown to the model, which search indexes, are about 7%
    /// of a real session's bytes.
    #[test]
    fn tool_results_take_as_much_as_in_a_real_session() {
        let mut transcript = Transcript::new("/home/someone/project");
        let lines: Vec<String> = (0..50).flat_map(|_| transcript.prompt()).collect();
        let results: usize = lines
            .iter()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter_map(|line| line["message"]["content"][0]["content"].as_str().map(str::len))
            .sum();
        let share = results as f64 / lines.iter().map(String::len).sum::<usize>() as f64;
        assert!((0.05..0.10).contains(&share), "{share:.3} of the bytes");
    }

    #[test]
    fn an_emptied_fixture_directory_is_rebuilt() {
        let root = tempfile::tempdir().expect("tempdir");
        let repo = root.path().join("repo-50k");
        fs::create_dir_all(repo.join(".git/objects")).expect("empty dirs");
        let mut built = false;
        cached(&repo, is_git_repo, |tmp| {
            built = true;
            fs::create_dir_all(tmp.join(".git"))?;
            fs::write(tmp.join(".git/HEAD"), "ref: refs/heads/main\n")
        })
        .expect("rebuild");
        assert!(built);
        assert!(is_git_repo(&repo));

        let mut rebuilt = false;
        cached(&repo, is_git_repo, |_| {
            rebuilt = true;
            Ok(())
        })
        .expect("reuse");
        assert!(!rebuilt);
    }
}
