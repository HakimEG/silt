//! Two checkouts of one thread, each with an in-memory "disk", kept in step
//! through one family like the daemon does.

use std::collections::{BTreeMap, HashMap};
use std::sync::{LazyLock, Mutex};

use silt_checkout::{
    Bridge, DiskAction, DiskContent, DiskEntry, DiskFile, ImportFile, TEXT_BASE_MIN, TEXT_LIMIT, TextBase, import, text_base_hash,
};
use silt_log::{Author, Base, Content, Delta, Family, FileView, Op};
use silt_types::{ActorId, BlobHash, GitOid, ThreadId};

const THREAD: ThreadId = ThreadId(1);

fn oid(byte: u8) -> GitOid {
    GitOid([byte; 20])
}

const TEXT_BASE: BlobHash = BlobHash([6; 32]);

/// The text bases checkouts stored, as the blob store would keep them.
/// Content-addressed, so tests share them.
static STORED: LazyLock<Mutex<HashMap<Base, String>>> = LazyLock::new(Mutex::default);

fn store(bases: Vec<TextBase>) {
    let mut stored = STORED.lock().expect("lock");
    for TextBase { hash, text } in bases {
        assert_eq!(hash, text_base_hash(&text));
        stored.insert(Base::Blob(hash), text);
    }
}

fn bases() -> HashMap<Base, String> {
    let mut bases = STORED.lock().expect("lock").clone();
    bases.extend([
        (Base::Git(oid(1)), "fn main() {\n    println!(\"hi\");\n}\n".to_owned()),
        (Base::Git(oid(2)), "# readme\n".to_owned()),
        (Base::Blob(TEXT_BASE), "notes\n".to_owned()),
    ]);
    bases
}

struct Checkout {
    bridge: Bridge,
    disk: BTreeMap<String, String>,
}

impl Checkout {
    fn new(actor: u128, family: &Family) -> Self {
        Self::on_thread(actor, THREAD, family)
    }

    fn on_thread(actor: u128, thread: ThreadId, family: &Family) -> Self {
        let mut checkout = Self { bridge: Bridge::new(ActorId(actor), thread, BTreeMap::new()), disk: BTreeMap::new() };
        let inodes = family.tree().inodes();
        let actions = checkout.bridge.reconcile(family, &mut bases(), inodes);
        checkout.perform(actions);
        checkout
    }

    fn file(text: &str) -> DiskFile {
        DiskFile {
            content: DiskContent::Text(text.to_owned()),
            executable: false,
            hash: Some(content_hash(text)),
            size: text.len() as u64,
            mtime_ns: 0,
        }
    }

    /// The agent or user edited `path` on this checkout's disk.
    fn edit(&mut self, family: &mut Family, path: &str, text: Option<&str>) -> Vec<Delta> {
        match text {
            Some(text) => self.disk.insert(path.to_owned(), text.to_owned()),
            None => self.disk.remove(path),
        };
        let ingested = self.bridge.ingest(family, &mut bases(), path, text.map(Self::file), &Author::User, 0).expect("ingests");
        store(ingested.bases);
        self.perform(ingested.actions);
        ingested.deltas
    }

    /// Deltas from elsewhere were applied to the family.
    fn sync(&mut self, family: &Family, deltas: &[Delta]) {
        let inodes: Vec<_> = deltas.iter().filter(|delta| !self.bridge.is_own(delta)).filter_map(touched_inode).collect();
        let actions = self.bridge.reconcile(family, &mut bases(), inodes);
        self.perform(actions);
    }

    fn perform(&mut self, actions: Vec<DiskAction>) {
        for action in actions {
            match action {
                DiskAction::Write { path, inode, content: DiskContent::Text(text), version, moved_from, .. } => {
                    if let Some(old) = moved_from {
                        self.bridge.record_removed(&old);
                        self.disk.remove(&old);
                    }
                    self.bridge.record_written(
                        &path,
                        DiskEntry {
                            inode,
                            hash: Some(content_hash(&text)),
                            size: text.len() as u64,
                            mtime_ns: 0,
                            executable: false,
                            version,
                        },
                    );
                    self.disk.insert(path, text);
                }
                DiskAction::Write { .. } => panic!("no binary files in this test"),
                DiskAction::Remove { path } => {
                    self.bridge.record_removed(&path);
                    self.disk.remove(&path);
                }
                DiskAction::AwaitBase { .. } => {}
            }
        }
    }
}

fn touched_inode(delta: &Delta) -> Option<silt_crdt::InodeId> {
    use silt_log::Op;
    match &delta.op {
        Op::Create { .. } => Some(silt_crdt::InodeId(delta.span.first())),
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

/// Text of `lines` numbered lines, long enough to be a text base.
fn long(lines: std::ops::Range<usize>) -> String {
    let text: String = lines.map(|line| format!("line {line:04} of a note long enough to be kept as a base\n")).collect();
    assert!(text.len() >= TEXT_BASE_MIN, "{} bytes", text.len());
    text
}

/// Stand-in for a content hash; only equality matters here.
fn content_hash(text: &str) -> BlobHash {
    let mut hash = [0u8; 32];
    for (index, byte) in text.bytes().enumerate() {
        hash[index % 32] = hash[index % 32].wrapping_mul(31).wrapping_add(byte);
    }
    BlobHash(hash)
}

fn imported_family() -> Family {
    let mut family = Family::new();
    import(
        &mut family,
        ActorId(100),
        THREAD,
        Some((oid(9), Some("main".into()))),
        &[
            ImportFile { path: "README.md".into(), oid: oid(2), executable: false },
            ImportFile { path: "src/main.rs".into(), oid: oid(1), executable: false },
        ],
        0,
    )
    .expect("imports");
    family
}

fn family_text(family: &Family, path: &str) -> String {
    let inode = family.tree().paths()[path];
    match family.file(inode) {
        Some(FileView::Text(text)) => text,
        Some(view @ (FileView::GitText(_) | FileView::TextBlob(_))) => bases()[&view.base().expect("a base")].clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn import_materializes_and_edits_flow_to_the_other_checkout() {
    let mut family = imported_family();
    let mut a = Checkout::new(1, &family);
    let mut b = Checkout::new(2, &family);
    assert_eq!(a.disk["src/main.rs"], bases()[&Base::Git(oid(1))]);

    let deltas = a.edit(&mut family, "src/main.rs", Some("fn main() {\n    println!(\"hello\");\n}\n"));
    assert_eq!(deltas.len(), 2, "a one-word change is one delete and one insert");
    b.sync(&family, &deltas);
    assert_eq!(b.disk["src/main.rs"], "fn main() {\n    println!(\"hello\");\n}\n");
}

#[test]
fn simultaneous_disk_writes_in_two_checkouts_both_survive() {
    let mut family = imported_family();
    let mut a = Checkout::new(1, &family);
    let mut b = Checkout::new(2, &family);

    let from_a = a.edit(&mut family, "src/main.rs", Some("// a\nfn main() {\n    println!(\"hi\");\n}\n"));
    let from_b = b.edit(&mut family, "src/main.rs", Some("fn main() {\n    println!(\"hi\");\n}\n// b\n"));

    let merged = "// a\nfn main() {\n    println!(\"hi\");\n}\n// b\n";
    assert_eq!(family_text(&family, "src/main.rs"), merged);
    assert_eq!(b.disk["src/main.rs"], merged, "b's ingest saw the merge and wrote it back");
    a.sync(&family, &from_b);
    assert_eq!(a.disk["src/main.rs"], merged);
    assert!(!from_a.is_empty());
}

#[test]
fn new_files_create_directories_and_deletes_propagate() {
    let mut family = imported_family();
    let mut a = Checkout::new(1, &family);
    let mut b = Checkout::new(2, &family);

    let created = a.edit(&mut family, "src/parser/lexer.rs", Some("pub struct Lexer;\n"));
    b.sync(&family, &created);
    assert_eq!(b.disk["src/parser/lexer.rs"], "pub struct Lexer;\n");

    let deleted = a.edit(&mut family, "README.md", None);
    b.sync(&family, &deleted);
    assert!(!b.disk.contains_key("README.md"));
    assert!(!family.tree().paths().contains_key("README.md"));
}

#[test]
fn forgetting_takes_only_a_checkouts_own_files_out_of_the_thread_and_leaves_the_disk() {
    let mut family = imported_family();
    let mut a = Checkout::new(1, &family);
    let mut b = Checkout::new(2, &family);
    let mut made = a.edit(&mut family, ".venv/lib/site.py", Some("import os\n"));
    made.extend(b.edit(&mut family, ".venv/lib/theirs.py", Some("import sys\n")));
    a.sync(&family, &made);
    b.sync(&family, &made);

    let paths = [".venv/lib/site.py", ".venv/lib/theirs.py", "README.md", "not/there.py"].map(str::to_owned);
    let forgotten = a.bridge.forget(&mut family, &mut bases(), &paths, &Author::User, 0).expect("forgets");
    assert_eq!(forgotten.paths, [".venv/lib/site.py"], "only a's own file, not b's nor the imported one");
    assert!(!a.bridge.entries().contains_key(".venv/lib/site.py"));
    assert_eq!(a.disk[".venv/lib/site.py"], "import os\n", "the file stays on a's disk");
    let thread_paths = family.thread_view(THREAD).paths();
    assert!(!thread_paths.contains_key(".venv/lib/site.py"));
    assert!(thread_paths.contains_key(".venv/lib/theirs.py") && thread_paths.contains_key("README.md"));

    b.sync(&family, &forgotten.deltas);
    assert!(!b.disk.contains_key(".venv/lib/site.py"), "other checkouts of the thread lose it, as with any delete");
}

#[test]
fn rewriting_what_was_written_creates_no_deltas() {
    let mut family = imported_family();
    let mut a = Checkout::new(1, &family);
    let mut b = Checkout::new(2, &family);
    let deltas = a.edit(&mut family, "README.md", Some("# readme\nmore\n"));
    b.sync(&family, &deltas);
    let echo = b.edit(&mut family, "README.md", Some("# readme\nmore\n"));
    assert!(echo.is_empty());
}

#[test]
fn edits_continue_after_many_rounds() {
    let mut family = imported_family();
    let mut a = Checkout::new(1, &family);
    let mut b = Checkout::new(2, &family);
    let mut expected = bases()[&Base::Git(oid(2))].clone();
    for round in 0..20 {
        expected.push_str(&format!("line {round}\n"));
        let (writer, reader) = if round % 2 == 0 { (&mut a, &mut b) } else { (&mut b, &mut a) };
        let deltas = writer.edit(&mut family, "README.md", Some(&expected));
        reader.sync(&family, &deltas);
        assert_eq!(reader.disk["README.md"], expected);
    }
    assert_eq!(family_text(&family, "README.md"), expected);
}

#[test]
fn a_fork_sees_its_own_edits_and_the_source_does_not() {
    let mut family = imported_family();
    let mut source = Checkout::new(1, &family);
    let fork = ThreadId(2);
    let fork_delta =
        family.delta(ActorId(100), fork, Author::User, 0, family.thread_head(THREAD), silt_log::Op::Fork { from: THREAD });
    family.apply(fork_delta, &mut bases()).expect("forks");
    let mut forked = Checkout::on_thread(3, fork, &family);
    assert_eq!(forked.disk["README.md"], "# readme\n");

    let from_fork = forked.edit(&mut family, "README.md", Some("# readme\nfork work\n"));
    source.sync(&family, &from_fork);
    assert_eq!(source.disk["README.md"], "# readme\n", "the source thread doesn't see fork edits");

    let from_source = source.edit(&mut family, "src/new.rs", Some("// source work\n"));
    forked.sync(&family, &from_source);
    assert!(!forked.disk.contains_key("src/new.rs"), "the fork doesn't see later source edits");
    assert_eq!(
        family.thread_view(fork).file(family.tree().paths()["README.md"]),
        Some(FileView::Text("# readme\nfork work\n".into()))
    );
}

#[test]
fn an_edit_without_a_record_of_the_disk_does_not_take_in_a_forks_work() {
    let mut family = imported_family();
    let mut source = Checkout::new(1, &family);
    let fork = ThreadId(2);
    let fork_delta =
        family.delta(ActorId(100), fork, Author::User, 0, family.thread_head(THREAD), silt_log::Op::Fork { from: THREAD });
    family.apply(fork_delta, &mut bases()).expect("forks");
    let mut forked = Checkout::on_thread(3, fork, &family);
    forked.edit(&mut family, "README.md", Some("# readme\nfork work\n"));

    source.bridge.record_removed("README.md");
    let edits = source.edit(&mut family, "README.md", Some("# readme\nsource work\n"));
    let fork_head = family.thread_head(fork);
    assert!(
        edits.iter().all(|delta| fork_head.ids().iter().all(|id| !family.graph().is_ancestor(*id, &delta.parents))),
        "the source's edit doesn't build on the fork"
    );
    let readme = family.tree().paths()["README.md"];
    assert_eq!(family.thread_view(THREAD).file(readme), Some(FileView::Text("# readme\nsource work\n".into())));
}

#[test]
fn an_edit_whose_recorded_version_was_never_stored_builds_on_the_thread() {
    let mut family = imported_family();
    let mut checkout = Checkout::new(1, &family);
    // A version a write that failed left behind: nothing in the family has it.
    let entry = checkout.bridge.entries()["README.md"].clone();
    let lost = silt_types::Frontier::from(silt_types::DeltaId::new(ActorId(9), silt_types::Lamport(42)));
    checkout.bridge.record_written("README.md", DiskEntry { version: lost, ..entry });

    let edits = checkout.edit(&mut family, "README.md", Some("# readme\nafter a lost write\n"));
    assert!(!edits.is_empty());
    assert_eq!(family_text(&family, "README.md"), "# readme\nafter a lost write\n");
}

#[test]
fn a_binary_file_moved_elsewhere_is_written_before_it_leaves_its_old_path() {
    let mut family = Family::new();
    let logo = ImportFile { path: "logo.png".into(), oid: oid(3), executable: false };
    import(&mut family, ActorId(100), THREAD, Some((oid(9), None)), &[logo], 0).expect("imports");
    let inode = family.tree().paths()["logo.png"];
    let entry = DiskEntry {
        inode,
        hash: Some(BlobHash([3; 32])),
        size: 3,
        mtime_ns: 0,
        executable: false,
        version: family.thread_head(THREAD),
    };
    let bridge = Bridge::new(ActorId(1), THREAD, BTreeMap::from([("logo.png".to_owned(), entry)]));
    let moved = family.delta(
        ActorId(2),
        THREAD,
        Author::User,
        0,
        family.thread_head(THREAD),
        silt_log::Op::Move { inode, parent: silt_crdt::Parent::Root, name: "icon.png".into() },
    );
    family.apply(moved, &mut bases()).expect("moves");

    let actions = bridge.reconcile(&family, &mut bases(), [inode]);
    assert_eq!(actions.len(), 1, "{actions:?}");
    assert!(
        matches!(&actions[0], DiskAction::Write { path, content: DiskContent::GitBlob(blob), moved_from: Some(old), .. }
            if path == "icon.png" && *blob == oid(3) && old == "logo.png"),
        "{actions:?}"
    );
}

#[test]
fn a_file_replaced_by_a_directory_keeps_the_directorys_files() {
    let mut family = imported_family();
    let mut checkout = Checkout::new(1, &family);
    checkout.disk.remove("README.md");
    checkout.edit(&mut family, "README.md/notes.md", Some("notes\n"));
    let paths = family.tree().paths();
    assert_eq!(family.tree().kind(paths["README.md"]), Some(silt_crdt::InodeKind::Dir));
    assert_eq!(family_text(&family, "README.md/notes.md"), "notes\n");
}

#[test]
fn a_binary_git_file_that_becomes_text_is_replaced() {
    let mut family = Family::new();
    let logo = ImportFile { path: "logo.png".into(), oid: oid(3), executable: false };
    import(&mut family, ActorId(100), THREAD, Some((oid(9), None)), &[logo], 0).expect("imports");
    let mut bridge = Bridge::new(ActorId(1), THREAD, BTreeMap::new());
    let text = long(0..100);
    let ingested = bridge
        .ingest(&mut family, &mut bases(), "logo.png", Some(Checkout::file(&text)), &Author::User, 0)
        .expect("records the new text instead of failing on the binary base");
    let base = text_base_hash(&text);
    assert!(
        matches!(&ingested.deltas[..], [Delta { op: Op::SetContent { content: Content::TextBlob(hash), .. }, .. }] if *hash == base)
    );
    assert_eq!(ingested.bases, [TextBase { hash: base, text: text.clone() }]);
    store(ingested.bases);
    assert_eq!(family_text(&family, "logo.png"), text);
}

#[test]
fn short_text_replacing_a_binary_is_inserted() {
    let mut family = Family::new();
    let logo = ImportFile { path: "logo.png".into(), oid: oid(3), executable: false };
    import(&mut family, ActorId(100), THREAD, Some((oid(9), None)), &[logo], 0).expect("imports");
    let mut bridge = Bridge::new(ActorId(1), THREAD, BTreeMap::new());
    let ingested = bridge
        .ingest(&mut family, &mut bases(), "logo.png", Some(Checkout::file("now text\n")), &Author::User, 0)
        .expect("ingests");
    assert!(ingested.bases.is_empty());
    assert!(matches!(
        &ingested.deltas[..],
        [Delta { op: Op::SetContent { content: Content::Empty, .. }, .. }, Delta { op: Op::Text { .. }, .. }]
    ));
    assert_eq!(family_text(&family, "logo.png"), "now text\n");
}

#[test]
fn a_git_file_too_long_for_text_is_replaced_rather_than_edited() {
    let mut family = Family::new();
    let generated = ImportFile { path: "generated.json".into(), oid: oid(4), executable: false };
    import(&mut family, ActorId(100), THREAD, Some((oid(9), None)), &[generated], 0).expect("imports");
    let mut bases = bases();
    bases.insert(Base::Git(oid(4)), "x".repeat(TEXT_LIMIT + 1));
    let mut bridge = Bridge::new(ActorId(1), THREAD, BTreeMap::new());
    let text = long(0..100);
    let ingested =
        bridge.ingest(&mut family, &mut bases, "generated.json", Some(Checkout::file(&text)), &Author::User, 0).expect("ingests");
    let base = text_base_hash(&text);
    assert!(
        matches!(&ingested.deltas[..], [Delta { op: Op::SetContent { content: Content::TextBlob(hash), .. }, .. }] if *hash == base),
        "the long base is never copied into the file's text: {:?}",
        ingested.deltas
    );
    let inode = family.tree().paths()["generated.json"];
    assert_eq!(family.file(inode), Some(FileView::TextBlob(base)));
}

#[test]
fn both_files_of_one_name_reach_the_disk() {
    let mut family = imported_family();
    let head = family.thread_head(THREAD);
    let same = |actor: u128| {
        family.delta(
            ActorId(actor),
            THREAD,
            Author::User,
            0,
            head.clone(),
            silt_log::Op::Create {
                kind: silt_crdt::InodeKind::File,
                parent: silt_crdt::Parent::Root,
                name: "notes.md".into(),
                content: silt_log::Content::Empty,
                executable: false,
            },
        )
    };
    let (first, second) = (same(7), same(8));
    family.apply(first, &mut bases()).expect("applies");
    family.apply(second, &mut bases()).expect("applies");
    let checkout = Checkout::new(1, &family);
    let notes: Vec<&String> = checkout.disk.keys().filter(|path| path.starts_with("notes.md")).collect();
    assert_eq!(notes.len(), 2, "the one that lost the name is written under its conflict name: {notes:?}");
}

#[test]
fn a_file_never_written_here_is_missing_not_deleted() {
    let mut family = imported_family();
    let mut checkout = Checkout::new(1, &family);
    checkout.bridge.record_removed("README.md");
    let deltas = checkout.edit(&mut family, "README.md", None);
    assert!(deltas.is_empty(), "{deltas:?}");
    assert!(family.tree().paths().contains_key("README.md"));
}

#[test]
fn a_rename_is_a_move_so_concurrent_edits_follow_the_file() {
    let mut family = imported_family();
    let mut a = Checkout::new(1, &family);
    let mut b = Checkout::new(2, &family);
    let inode = family.tree().paths()["src/main.rs"];

    let text = a.disk.remove("src/main.rs").expect("materialized");
    a.disk.insert("src/bin/app.rs".into(), text.clone());
    let moved = a
        .bridge
        .rename(&mut family, &mut bases(), "src/main.rs", "src/bin/app.rs", &Checkout::file(&text), &Author::User, 0)
        .expect("renames")
        .expect("src/main.rs is a file of the thread");
    assert!(moved.deltas.iter().any(|delta| matches!(delta.op, silt_log::Op::Move { .. })));
    assert!(!moved.deltas.iter().any(|delta| matches!(delta.op, silt_log::Op::Delete { .. })));
    assert_eq!(family.tree().paths()["src/bin/app.rs"], inode);

    let edited = b.edit(&mut family, "src/main.rs", Some("// b\nfn main() {\n    println!(\"hi\");\n}\n"));
    b.sync(&family, &moved.deltas);
    a.sync(&family, &edited);
    let merged = "// b\nfn main() {\n    println!(\"hi\");\n}\n";
    assert_eq!(a.disk["src/bin/app.rs"], merged);
    assert_eq!(b.disk.get("src/bin/app.rs").map(String::as_str), Some(merged));
    assert!(!b.disk.contains_key("src/main.rs"));
}

/// A family with an untracked text file held by its base, and a file over
/// the record limit (ADR 0146).
fn family_with_references() -> (Family, silt_crdt::InodeId, silt_crdt::InodeId) {
    let mut family = Family::new();
    let create = |family: &mut Family, name: &str, content: Content| {
        let op = Op::Create {
            kind: silt_crdt::InodeKind::File,
            parent: silt_crdt::Parent::Root,
            name: name.into(),
            content,
            executable: false,
        };
        let delta = family.delta(ActorId(100), THREAD, Author::User, 0, family.thread_head(THREAD), op);
        family.apply(delta.clone(), &mut bases()).expect("applies");
        silt_crdt::InodeId(delta.span.first())
    };
    let notes = create(&mut family, "notes.txt", Content::TextBlob(TEXT_BASE));
    let large = create(&mut family, "game.pak", Content::Unrecorded { size: 1 << 40 });
    (family, notes, large)
}

#[test]
fn a_text_blob_is_written_from_its_base_and_edited_as_text() {
    let (mut family, notes, _) = family_with_references();
    let mut checkout = Checkout::new(1, &family);
    assert_eq!(checkout.disk.get("notes.txt").map(String::as_str), Some("notes\n"));
    let edits = checkout.edit(&mut family, "notes.txt", Some("notes\nmore\n"));
    assert!(edits.iter().all(|delta| matches!(delta.op, Op::Text { .. })), "edited, not replaced: {edits:?}");
    assert_eq!(family_text(&family, "notes.txt"), "notes\nmore\n");
    assert_eq!(family.file(notes), Some(FileView::Text("notes\nmore\n".into())));
}

#[test]
fn a_text_blob_whose_base_isnt_here_is_left_as_it_is_on_disk_until_it_arrives() {
    let (mut family, notes, _) = family_with_references();
    let bridge = Bridge::new(ActorId(1), THREAD, BTreeMap::new());
    let actions = bridge.reconcile(&family, &mut HashMap::new(), [notes]);
    assert_eq!(
        actions,
        [DiskAction::AwaitBase { path: "notes.txt".into(), inode: notes, base: TEXT_BASE }],
        "parked, never written as its raw bytes, which skip git's filters"
    );
    let actions = bridge.reconcile(&family, &mut bases(), [notes]);
    assert!(
        matches!(&actions[..], [DiskAction::Write { path, content: DiskContent::Text(text), .. }] if path == "notes.txt" && text == "notes\n"),
        "{actions:?}"
    );

    // Moved meanwhile, it stays where it was until the base is here, then
    // moves as it's written.
    let version = family.thread_head(THREAD);
    let entry = DiskEntry { inode: notes, hash: Some(content_hash("notes\n")), size: 6, mtime_ns: 0, executable: false, version };
    let bridge = Bridge::new(ActorId(1), THREAD, BTreeMap::from([("notes.txt".to_owned(), entry)]));
    let moved = family.delta(
        ActorId(2),
        THREAD,
        Author::User,
        0,
        family.thread_head(THREAD),
        Op::Move { inode: notes, parent: silt_crdt::Parent::Root, name: "notes.md".into() },
    );
    family.apply(moved, &mut bases()).expect("moves");
    let actions = bridge.reconcile(&family, &mut HashMap::new(), [notes]);
    assert_eq!(actions, [DiskAction::AwaitBase { path: "notes.md".into(), inode: notes, base: TEXT_BASE }], "nothing removed");
    let actions = bridge.reconcile(&family, &mut bases(), [notes]);
    assert!(
        matches!(&actions[..], [DiskAction::Write { path, moved_from: Some(old), content: DiskContent::Text(_), .. }]
            if path == "notes.md" && old == "notes.txt"),
        "{actions:?}"
    );
}

#[test]
fn an_unrecorded_file_is_never_written_and_its_absence_is_no_delete() {
    let (mut family, _, large) = family_with_references();
    let mut checkout = Checkout::new(1, &family);
    assert!(!checkout.disk.contains_key("game.pak"), "nothing to write");
    assert!(!checkout.bridge.entries().contains_key("game.pak"), "no entry for it");
    let deltas = checkout.edit(&mut family, "game.pak", None);
    assert!(deltas.is_empty(), "{deltas:?}");
    assert_eq!(family.file(large), Some(FileView::Unrecorded { size: 1 << 40 }));
}

fn unrecorded(size: u64, mtime_ns: i64) -> DiskFile {
    DiskFile { content: DiskContent::Unrecorded { size }, executable: false, hash: None, size, mtime_ns }
}

#[test]
fn a_file_over_the_record_limit_is_created_unread_and_each_change_is_recorded() {
    let mut family = Family::new();
    let mut bridge = Bridge::new(ActorId(1), THREAD, BTreeMap::new());
    let mut ingest = |family: &mut Family, file| {
        bridge.ingest(family, &mut bases(), "big.iso", Some(file), &Author::User, 0).expect("ingests")
    };
    let created = ingest(&mut family, unrecorded(1 << 30, 1));
    assert!(matches!(
        created.deltas[..],
        [Delta { op: Op::Create { content: Content::Unrecorded { size: 1_073_741_824 }, .. }, .. }]
    ));
    assert!(created.actions.is_empty(), "nothing to write back");
    // Touched: the same size, a new time.
    let touched = ingest(&mut family, unrecorded(1 << 30, 2));
    assert!(
        matches!(
            touched.deltas[..],
            [Delta { op: Op::SetContent { content: Content::Unrecorded { size: 1_073_741_824 }, .. }, .. }]
        ),
        "{:?}",
        touched.deltas
    );
    assert!(touched.actions.is_empty());
}

#[test]
fn an_unrecorded_file_now_under_the_limit_is_recorded_whole() {
    let mut family = Family::new();
    let mut bridge = Bridge::new(ActorId(1), THREAD, BTreeMap::new());
    bridge.ingest(&mut family, &mut bases(), "notes.txt", Some(unrecorded(6, 1)), &Author::User, 0).expect("ingests");
    let inode = *family.thread_view(THREAD).paths().get("notes.txt").expect("created");
    assert_eq!(bridge.entries()["notes.txt"].hash, None);
    bridge.ingest(&mut family, &mut bases(), "notes.txt", Some(Checkout::file("notes\n")), &Author::User, 0).expect("ingests");
    assert_eq!(family.file(inode), Some(FileView::Text("notes\n".to_owned())));
    assert_eq!(bridge.entries()["notes.txt"].hash, Some(content_hash("notes\n")));
}

#[test]
fn a_new_text_file_is_a_text_base_and_edits_on_it_are_text() {
    let mut family = Family::new();
    let mut a = Checkout::new(1, &family);
    let mut b = Checkout::new(2, &family);
    let text = long(1..100);
    let created = a.edit(&mut family, "notes/todo.md", Some(&text));
    let base = text_base_hash(&text);
    assert!(created.iter().all(|delta| !matches!(delta.op, Op::Text { .. })), "no insert of the whole text: {created:?}");
    assert!(created.iter().any(|delta| matches!(delta.op, Op::Create { content: Content::TextBlob(hash), .. } if hash == base)));
    let inode = family.tree().paths()["notes/todo.md"];
    assert_eq!(family.file(inode), Some(FileView::TextBlob(base)));
    b.sync(&family, &created);
    assert_eq!(b.disk["notes/todo.md"], text);

    let more = long(1..101);
    let edited = a.edit(&mut family, "notes/todo.md", Some(&more));
    assert!(!edited.is_empty() && edited.iter().all(|delta| matches!(delta.op, Op::Text { .. })), "{edited:?}");
    b.sync(&family, &edited);
    assert_eq!(b.disk["notes/todo.md"], more);
    let from_b = long(0..101);
    let theirs = b.edit(&mut family, "notes/todo.md", Some(&from_b));
    a.sync(&family, &theirs);
    assert_eq!(a.disk["notes/todo.md"], from_b);
}

#[test]
fn the_same_text_found_twice_names_one_base() {
    let mut family = Family::new();
    let mut bridge = Bridge::new(ActorId(1), THREAD, BTreeMap::new());
    let mut other = Bridge::new(ActorId(2), ThreadId(2), BTreeMap::new());
    let same = long(0..100);
    let first = bridge.ingest(&mut family, &mut bases(), "a.txt", Some(Checkout::file(&same)), &Author::User, 0);
    let second = other.ingest(&mut family, &mut bases(), "a.txt", Some(Checkout::file(&same)), &Author::User, 0);
    let (first, second) = (first.expect("ingests"), second.expect("ingests"));
    assert_eq!(first.bases.len(), 1);
    assert_eq!(first.bases, second.bases, "content-addressed, so the store keeps it once");
}

#[test]
fn an_empty_new_file_needs_no_base() {
    let mut family = Family::new();
    let mut bridge = Bridge::new(ActorId(1), THREAD, BTreeMap::new());
    let ingested =
        bridge.ingest(&mut family, &mut bases(), "empty", Some(Checkout::file("")), &Author::User, 0).expect("ingests");
    assert!(ingested.bases.is_empty());
    assert!(matches!(&ingested.deltas[..], [Delta { op: Op::Create { content: Content::Empty, .. }, .. }]));
}

#[test]
fn short_new_text_is_inserted_and_long_is_a_base_until_small_blobs_are_rows() {
    let mut family = Family::new();
    let mut bridge = Bridge::new(ActorId(1), THREAD, BTreeMap::new());
    let short = "x".repeat(99) + "\n";
    let ingested =
        bridge.ingest(&mut family, &mut bases(), "short.txt", Some(Checkout::file(&short)), &Author::User, 0).expect("ingests");
    assert!(ingested.bases.is_empty());
    assert!(matches!(
        &ingested.deltas[..],
        [Delta { op: Op::Create { content: Content::Empty, .. }, .. }, Delta { op: Op::Text { .. }, .. }]
    ));
    assert_eq!(family_text(&family, "short.txt"), short);

    let long = "y".repeat(5 * 1024 - 1) + "\n";
    let ingested =
        bridge.ingest(&mut family, &mut bases(), "long.txt", Some(Checkout::file(&long)), &Author::User, 0).expect("ingests");
    let base = text_base_hash(&long);
    assert!(
        matches!(&ingested.deltas[..], [Delta { op: Op::Create { content: Content::TextBlob(hash), .. }, .. }] if *hash == base)
    );
    assert_eq!(ingested.bases, [TextBase { hash: base, text: long }]);
}
