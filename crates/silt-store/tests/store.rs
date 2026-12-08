use std::path::PathBuf;

use silt_crdt::{InodeKind, Parent};
use silt_log::{Author, Content, Family, Op};
use silt_store::{
    AgentMessageKind, AgentRunRecord, BlobStore, DiskFile, FolderFile, ParkedWrite, SearchHit, SearchRow, SessionFileOffset,
    SessionRead, SessionRecord, Snapshot, Store, ThreadRecord, ThreadSeenRecord,
};
use silt_types::{ActorId, BlobHash, DeltaId, FamilyId, Frontier, Lamport, ThreadId};

const THREAD: ThreadId = ThreadId(11);
const FAMILY: FamilyId = FamilyId(22);

async fn store_with_thread() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = Store::open(dir.path()).await.expect("opens");
    add_thread(&store).await;
    (dir, store)
}

async fn add_thread(store: &Store) {
    store
        .create_thread(&ThreadRecord {
            id: THREAD,
            family: FAMILY,
            repo_root: PathBuf::from("/repo"),
            repo: "github.com/u/repo".into(),
            created_ms: 1,
            owner: String::new(),
        })
        .await
        .expect("thread");
}

#[tokio::test]
async fn deltas_round_trip_in_order_across_reopen() {
    let (dir, store) = store_with_thread().await;
    let mut family = Family::new();
    let mut appended = Vec::new();
    for name in ["a.txt", "b.txt"] {
        let delta = family.delta(
            ActorId(1),
            THREAD,
            Author::User,
            5,
            family.thread_head(THREAD),
            Op::Create {
                kind: InodeKind::File,
                parent: Parent::Root,
                name: name.into(),
                content: Content::Empty,
                executable: false,
            },
        );
        family.apply(delta.clone(), &mut std::collections::HashMap::new()).expect("applies");
        store.append_deltas(FAMILY, std::slice::from_ref(&delta)).await.expect("appends");
        appended.push(delta);
    }
    drop(store);

    let store = Store::open(dir.path()).await.expect("reopens");
    assert_eq!(store.deltas(FAMILY).await.expect("loads"), appended);
    assert_eq!(store.families().await.expect("families"), vec![FAMILY]);
    assert_eq!(store.threads().await.expect("threads")[0].id, THREAD);
}

#[tokio::test]
async fn a_long_family_reads_the_same_once_packed_into_chunks() {
    let (_dir, store) = store_with_thread().await;
    let appended = titles(2_500);
    // Unevenly, so packing happens partway through a batch.
    for batch in appended.chunks(700) {
        store.append_deltas(FAMILY, batch).await.expect("appends");
    }
    assert_eq!(store.deltas(FAMILY).await.expect("loads"), appended);
    for after in [0, 998, 999, 1_000, 1_500, 1_999, 2_000, 2_400, 2_499] {
        let from = usize::try_from(after + 1).expect("a position");
        assert_eq!(store.deltas_after(FAMILY, after).await.expect("loads"), appended[from..], "after {after}");
    }

    let stored = store.stored_deltas(FAMILY).await.expect("reads");
    assert_eq!(stored.len(), appended.len());
    for range in [0..0, 0..1, 998..1_002, 999..1_000, 1_999..2_001, 2_400..2_500, 0..2_500] {
        assert_eq!(stored.decode(range.clone()).expect("decodes"), appended[range.clone()], "{range:?}");
    }

    store.replace_deltas(FAMILY, &appended[..10]).await.expect("replaces");
    assert_eq!(store.deltas(FAMILY).await.expect("loads"), appended[..10], "chunks of the replaced deltas are gone");
}

#[tokio::test]
async fn a_family_large_enough_to_decode_on_several_threads_reads_the_same() {
    let (_dir, store) = store_with_thread().await;
    // Text that barely compresses, so its chunks pass the size decoded on several threads.
    let mut seed = 7_u64;
    let mut noise = |length: usize| -> String {
        (0..length)
            .map(|_| {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                char::from(b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"[(seed >> 58) as usize])
            })
            .collect()
    };
    let mut family = Family::new();
    let appended: Vec<_> = (0..6_300)
        .map(|_| {
            let op = Op::Conv(silt_log::ConvOp::Title(noise(1_500)));
            let delta = family.delta(ActorId(1), THREAD, Author::User, 5, family.thread_head(THREAD), op);
            family.apply(delta.clone(), &mut std::collections::HashMap::new()).expect("applies");
            delta
        })
        .collect();
    store.append_deltas(FAMILY, &appended).await.expect("appends");
    let stored = store.stored_deltas(FAMILY).await.expect("reads");
    for range in [0..6_300, 1..6_299, 999..5_001, 2_000..2_001] {
        assert_eq!(stored.decode(range.clone()).expect("decodes"), appended[range.clone()], "{range:?}");
    }
}

#[tokio::test]
async fn deltas_are_read_by_id_from_chunks_and_rows_alike() {
    let (_dir, store) = store_with_thread().await;
    let appended = titles(1_200);
    store.append_deltas(FAMILY, &appended).await.expect("appends");
    let wanted = [&appended[5], &appended[999], &appended[1_000], &appended[1_199]];
    let ids: Vec<DeltaId> = wanted.iter().map(|delta| delta.span.first()).collect();
    let found = store.deltas_by_id(FAMILY, &ids).await.expect("reads");
    assert_eq!(found, wanted.map(Clone::clone), "in a chunk and in rows after it");
    let unknown = DeltaId::new(ActorId(9), Lamport(3));
    assert!(store.deltas_by_id(FAMILY, &[unknown]).await.expect("reads").is_empty());
}

#[tokio::test]
async fn search_rows_written_after_their_deltas_are_pending_until_written() {
    let (_dir, store) = store_with_thread().await;
    store.append_deltas(FAMILY, &titles(10)).await.expect("appends");
    let pulled = titles(31);
    store.append_deltas_unindexed(FAMILY, &pulled[10..30]).await.expect("appends");
    assert_eq!(store.deltas(FAMILY).await.expect("loads"), pulled[..30]);
    assert_eq!(store.pending_search().await.expect("pending"), vec![(FAMILY, 10)]);
    store.append_deltas_unindexed(FAMILY, &pulled[30..]).await.expect("appends");
    assert_eq!(store.pending_search().await.expect("pending"), vec![(FAMILY, 10)], "the first unwritten stays");

    let row = |delta: &silt_log::Delta, body: &str| silt_store::SearchRow {
        thread: THREAD,
        delta: delta.span.first(),
        kind: "user".into(),
        body: body.into(),
    };
    store.write_pending_search(FAMILY, &[row(&pulled[12], "halfway there")], 19).await.expect("writes");
    assert_eq!(store.pending_search().await.expect("pending"), vec![(FAMILY, 20)]);
    store.write_pending_search(FAMILY, &[row(&pulled[25], "the rest")], 30).await.expect("writes");
    assert!(store.pending_search().await.expect("pending").is_empty());
    assert_eq!(store.search("halfway", 10).await.expect("searches").len(), 1);
    assert_eq!(store.search("rest", 10).await.expect("searches").len(), 1);
}

#[tokio::test]
async fn compacting_compresses_the_chunks_stored_plain_and_reads_back_the_same() {
    let (dir, store) = store_with_thread().await;
    let appended = titles(2_500);
    store.append_deltas(FAMILY, &appended).await.expect("appends");
    // A chunk as stores before ADR 0035 kept it: packed, not compressed.
    let raw =
        sqlx::SqlitePool::connect(&format!("sqlite://{}", dir.path().join("silt.sqlite").display())).await.expect("connects");
    let (first, data): (i64, Vec<u8>) = sqlx::query_as("SELECT first_seq, data FROM delta_chunks ORDER BY first_seq LIMIT 1")
        .fetch_one(&raw)
        .await
        .expect("a chunk");
    let packed = zstd::stream::decode_all(data.as_slice()).expect("decompresses");
    sqlx::query("UPDATE delta_chunks SET codec = 0, data = ? WHERE first_seq = ?")
        .bind(&packed)
        .bind(first)
        .execute(&raw)
        .await
        .expect("stores it plain");
    raw.close().await;
    let before = store.reclaimable().await.expect("measures");
    assert_eq!(before.plain_chunks, 1);
    assert!(before.is_worth_it());

    let compacted = store.compact().await.expect("compacts");
    assert_eq!(compacted.recompressed, 1);
    assert!(compacted.after <= compacted.before);
    assert_eq!(store.reclaimable().await.expect("measures").plain_chunks, 0);
    assert!(!store.reclaimable().await.expect("measures").is_worth_it());
    assert_eq!(store.deltas(FAMILY).await.expect("loads"), appended);
}

#[tokio::test]
async fn deltas_appended_one_by_one_or_all_at_once_read_the_same() {
    let appended = titles(2_100);
    let (_dir, one_by_one) = store_with_thread().await;
    for delta in &appended {
        one_by_one.append_deltas(FAMILY, std::slice::from_ref(delta)).await.expect("appends");
    }
    let (_other, at_once) = store_with_thread().await;
    at_once.append_deltas(FAMILY, &appended).await.expect("appends");
    for store in [&one_by_one, &at_once] {
        assert_eq!(store.deltas(FAMILY).await.expect("loads"), appended);
        assert_eq!(store.deltas_after(FAMILY, 1_500).await.expect("loads"), appended[1_501..]);
        assert_eq!(store.position(FAMILY).await.expect("position"), Some(2_099));
    }
}

#[tokio::test]
async fn a_failed_append_stores_none_of_its_deltas_rows_or_progress() {
    let (_dir, store) = store_with_thread().await;
    let checkout = store.add_checkout(THREAD, &PathBuf::from("/repo"), ActorId(5), false, 1).await.expect("checkout");
    let session =
        SessionRecord { agent: "claude-code".into(), session_id: "abc".into(), thread: THREAD, checkout_id: checkout.id };
    store.add_session(&session, 1).await.expect("session");
    let appended = titles(1_500);
    store.append_deltas(FAMILY, &appended[..10]).await.expect("appends");

    // The last delta is one stored already, which the store refuses.
    let mut batch = appended[10..].to_vec();
    batch.push(appended[0].clone());
    let rows: Vec<SearchRow> = batch
        .iter()
        .map(|delta| SearchRow { thread: THREAD, delta: delta.span.first(), kind: "user".into(), body: "unindexed".into() })
        .collect();
    let offset = SessionFileOffset { file: "main".into(), path: PathBuf::from("/t.jsonl"), offset: 99 };
    let read = SessionRead { agent: "claude-code", session_id: "abc", offset: &offset };
    let refused = store.append_deltas_with(FAMILY, &batch, &rows, Some(read)).await;
    assert!(matches!(refused, Err(silt_store::StoreError::IdsTaken)), "{refused:?}");

    assert_eq!(store.deltas(FAMILY).await.expect("loads"), appended[..10]);
    assert!(store.search("unindexed", 10).await.expect("search").is_empty());
    assert!(store.session_offsets("claude-code", "abc").await.expect("offsets").is_empty());
    store.append_deltas(FAMILY, &appended[10..]).await.expect("appends what's left");
    assert_eq!(store.deltas(FAMILY).await.expect("loads"), appended);
}

#[tokio::test]
async fn search_rows_appended_in_bulk_are_found_and_go_with_their_family() {
    let (_dir, store) = store_with_thread().await;
    let appended = titles(1_200);
    let rows: Vec<SearchRow> = appended
        .iter()
        .enumerate()
        .map(|(index, delta)| SearchRow {
            thread: THREAD,
            delta: delta.span.first(),
            kind: "user".into(),
            body: format!("marker{index} text"),
        })
        .collect();
    store.append_deltas_with(FAMILY, &appended, &rows, None).await.expect("appends");
    let hits = store.search("marker1199", 10).await.expect("search");
    assert_eq!(hits.iter().map(|hit| hit.delta).collect::<Vec<_>>(), [appended[1_199].span.first()]);
    store.replace_deltas(FAMILY, &[]).await.expect("replaces");
    assert!(store.search("marker0", 10).await.expect("search").is_empty());
}

fn titles(count: usize) -> Vec<silt_log::Delta> {
    let mut family = Family::new();
    (0..count)
        .map(|index| {
            let op = Op::Conv(silt_log::ConvOp::Title(format!("title {index}")));
            let delta = family.delta(ActorId(1), THREAD, Author::User, 5, family.thread_head(THREAD), op);
            family.apply(delta.clone(), &mut std::collections::HashMap::new()).expect("applies");
            delta
        })
        .collect()
}

#[tokio::test]
async fn a_queue_keeps_its_order_through_edits_moves_and_takes() {
    let (_dir, store) = store_with_thread().await;
    let texts = |queue: Vec<silt_store::QueuedPrompt>| queue.into_iter().map(|queued| queued.text).collect::<Vec<_>>();
    let first = store.enqueue(THREAD, "ada", "first", &[], 1, false).await.expect("adds");
    let second = store.enqueue(THREAD, "ada", "second", &[], 2, false).await.expect("adds");
    store.enqueue(THREAD, "bob", "urgent", &[], 3, true).await.expect("adds at the front");
    assert_eq!(texts(store.queue(THREAD).await.expect("reads")), ["urgent", "first", "second"]);

    assert!(store.edit_queued(THREAD, first, "first, edited").await.expect("edits"));
    assert!(store.move_queued(THREAD, second, 0).await.expect("moves"));
    assert_eq!(texts(store.queue(THREAD).await.expect("reads")), ["second", "urgent", "first, edited"]);

    assert_eq!(store.take_next(THREAD).await.expect("takes").map(|queued| queued.text), Some("second".into()));
    assert!(store.take_queued(THREAD, second).await.expect("takes").is_none(), "taken once");
    assert!(!store.edit_queued(THREAD, second, "too late").await.expect("edits"), "a sent prompt can't change");
    assert_eq!(texts(store.queue(THREAD).await.expect("reads")), ["urgent", "first, edited"]);
}

#[tokio::test]
async fn a_queued_prompt_keeps_its_files_in_order() {
    let (_dir, store) = store_with_thread().await;
    let files = [
        silt_store::QueuedFile { name: "shot.png".into(), mime: "image/png".into() },
        silt_store::QueuedFile { name: "notes.txt".into(), mime: "text/plain".into() },
    ];
    let id = store.enqueue(THREAD, "ada", "look at these", &files, 1, false).await.expect("adds");
    store.enqueue(THREAD, "ada", "and then this", &[], 2, false).await.expect("adds");
    let queue = store.queue(THREAD).await.expect("reads");
    assert_eq!(queue[0].files, files);
    assert!(queue[1].files.is_empty());
    assert!(store.edit_queued(THREAD, id, "look at these, edited").await.expect("edits"));
    assert_eq!(store.queued_ids().await.expect("reads").len(), 2);
    let taken = store.take_next(THREAD).await.expect("takes").expect("one");
    assert_eq!((taken.text.as_str(), taken.files.as_slice()), ("look at these, edited", files.as_slice()), "an edit keeps them");
}

#[tokio::test]
async fn a_thread_s_agent_run_is_kept_and_replaced() {
    let (dir, store) = store_with_thread().await;
    assert!(store.agent_runs().await.expect("reads").is_empty());
    let mut run = AgentRunRecord {
        agent: "Codex".into(),
        state: "working".into(),
        error: None,
        preset: "ask_before_commands".into(),
        mode: Some("auto".into()),
        settings: [("model".to_owned(), "gpt-6.2-sol".to_owned())].into(),
        sandbox: None,
        updated_ms: 5,
    };
    store.put_agent_run(THREAD, &run).await.expect("saves");
    run.state = "error".into();
    run.settings.insert("effort".into(), "high".into());
    run.error = Some("it crashed".into());
    run.sandbox = Some(r#"{"on":true,"network":"gateway"}"#.into());
    store.put_agent_run(THREAD, &run).await.expect("replaces");
    drop(store);
    let store = Store::open(dir.path()).await.expect("reopens");
    assert_eq!(store.agent_runs().await.expect("reads").remove(&THREAD), Some(run));
}

#[tokio::test]
async fn a_snapshot_lasts_until_the_family_s_deltas_are_replaced() {
    let (dir, store) = store_with_thread().await;
    assert_eq!(store.snapshot(FAMILY).await.expect("reads"), None);
    let snapshot = Snapshot { format: 1, covers: 2, data: b"projection".to_vec() };
    store.put_snapshot(FAMILY, &snapshot).await.expect("saves");
    let newer = Snapshot { format: 1, covers: 5, data: b"later".to_vec() };
    store.put_snapshot(FAMILY, &newer).await.expect("replaces");
    drop(store);

    let store = Store::open(dir.path()).await.expect("reopens");
    assert_eq!(store.snapshot(FAMILY).await.expect("reads"), Some(newer));
    store.replace_deltas(FAMILY, &[]).await.expect("replaces");
    assert_eq!(store.snapshot(FAMILY).await.expect("reads"), None, "it was a snapshot of other deltas");
    store.put_snapshot(FAMILY, &snapshot).await.expect("saves");
    store.clear_deltas(FAMILY).await.expect("clears");
    assert_eq!(store.snapshot(FAMILY).await.expect("reads"), None);
}

#[tokio::test]
async fn notices_are_handed_over_once_in_order_and_go_with_their_thread() {
    let (dir, store) = store_with_thread().await;
    store.add_notice(THREAD, "first", 1).await.expect("adds");
    store.add_notice(THREAD, "second", 2).await.expect("adds");
    drop(store);

    let store = Store::open(dir.path()).await.expect("reopens");
    assert_eq!(store.take_notices(THREAD).await.expect("takes"), ["first", "second"]);
    assert!(store.take_notices(THREAD).await.expect("takes").is_empty(), "taken once");
    store.add_notice(THREAD, "unread", 3).await.expect("adds");
    store.remove_thread(THREAD).await.expect("removes");
    assert!(store.take_notices(THREAD).await.expect("takes").is_empty());
}

#[tokio::test]
async fn a_removed_thread_leaves_no_seen_marks_or_git_states() {
    let (_dir, store) = store_with_thread().await;
    let checkout = store.add_checkout(THREAD, &PathBuf::from("/repo"), ActorId(5), false, 1).await.expect("checkout");
    store.put_checkout_git_state(checkout.id, THREAD, "state", "head").await.expect("keeps the git state");
    let mark = ThreadSeenRecord {
        thread: THREAD,
        path: "patients.csv".into(),
        hash: "h".into(),
        version: None,
        seen: true,
        at_ms: 1,
        pending: true,
    };
    store.put_thread_seen_mark(&mark).await.expect("keeps the mark");
    store.remove_thread(THREAD).await.expect("removes");
    assert!(store.thread_seen_marks().await.expect("reads").is_empty(), "file names are personal data too");
    assert_eq!(store.checkout_git_state(checkout.id, THREAD).await.expect("reads"), None);
}

#[tokio::test]
async fn writes_waiting_for_a_blob_are_kept_across_reopen_until_it_arrives() {
    let (dir, store) = store_with_thread().await;
    let checkout = store.add_checkout(THREAD, &PathBuf::from("/repo"), ActorId(5), false, 1).await.expect("checkout");
    let inode = DeltaId::new(ActorId(1), Lamport(1));
    let (large, base) = (BlobHash([1; 32]), BlobHash([2; 32]));
    store.park_write(checkout.id, inode, large, true).await.expect("parks");
    store.park_write(checkout.id, inode, large, false).await.expect("parks again");
    store.park_write(checkout.id, inode, base, false).await.expect("parks another");
    drop(store);

    let store = Store::open(dir.path()).await.expect("reopens");
    let mut parked = store.parked_writes().await.expect("reads");
    parked.sort_by_key(|write| write.blob.0);
    let write = |blob, force| ParkedWrite { checkout: checkout.id, inode, blob, force };
    assert_eq!(parked, [write(large, true), write(base, false)], "a forced write stays forced");
    store.unpark_writes(large).await.expect("forgets");
    assert_eq!(store.parked_writes().await.expect("reads"), [write(base, false)]);
    let other = DeltaId::new(ActorId(1), Lamport(2));
    store.park_write(checkout.id, other, base, false).await.expect("parks another file's");
    store.unpark_write(checkout.id, inode, base).await.expect("forgets one file's");
    assert_eq!(
        store.parked_writes().await.expect("reads"),
        [ParkedWrite { checkout: checkout.id, inode: other, blob: base, force: false }]
    );
    store.remove_thread(THREAD).await.expect("removes");
    assert!(store.parked_writes().await.expect("reads").is_empty(), "nor once its thread is gone");
}

#[tokio::test]
async fn checkouts_and_disk_state() {
    let (_dir, store) = store_with_thread().await;
    let checkout = store.add_checkout(THREAD, &PathBuf::from("/repo"), ActorId(5), false, 1).await.expect("checkout");
    let file = DiskFile {
        inode: DeltaId::new(ActorId(1), Lamport(1)),
        hash: Some(BlobHash([1; 32])),
        size: 3,
        mtime_ns: 99,
        executable: false,
        version: Frontier::single(DeltaId::new(ActorId(5), Lamport(2))),
    };
    store.put_disk_file(checkout.id, "src/main.rs", &file).await.expect("put");
    assert_eq!(store.disk_files(checkout.id).await.expect("files")["src/main.rs"], file);
    let updated = DiskFile { size: 4, executable: true, ..file.clone() };
    store.put_disk_file(checkout.id, "src/main.rs", &updated).await.expect("update");
    assert_eq!(store.disk_files(checkout.id).await.expect("files")["src/main.rs"], updated);
    let unread = DiskFile { hash: None, ..file };
    store.put_disk_files(checkout.id, &[("src/main.rs", unread.clone())]).await.expect("unread");
    assert_eq!(store.disk_files(checkout.id).await.expect("files")["src/main.rs"], unread);
    store.remove_disk_file(checkout.id, "src/main.rs").await.expect("remove");
    assert!(store.disk_files(checkout.id).await.expect("files").is_empty());
    assert_eq!(store.checkouts().await.expect("checkouts"), vec![checkout]);
}

#[tokio::test]
async fn session_offsets_persist() {
    let (_dir, store) = store_with_thread().await;
    let checkout = store.add_checkout(THREAD, &PathBuf::from("/repo"), ActorId(5), false, 1).await.expect("checkout");
    let session =
        SessionRecord { agent: "claude-code".into(), session_id: "abc".into(), thread: THREAD, checkout_id: checkout.id };
    store.add_session(&session, 1).await.expect("session");
    store.add_session(&session, 2).await.expect("adding again is a no-op");
    let offset =
        SessionFileOffset { file: "main".into(), path: PathBuf::from("/home/u/.claude/projects/x/abc.jsonl"), offset: 1234 };
    store.set_session_offset("claude-code", "abc", &offset).await.expect("offset");
    store.set_session_offset("claude-code", "abc", &SessionFileOffset { offset: 2000, ..offset.clone() }).await.expect("advance");
    assert_eq!(store.sessions().await.expect("sessions"), vec![session]);
    assert_eq!(
        store.session_offsets("claude-code", "abc").await.expect("offsets"),
        vec![SessionFileOffset { offset: 2000, ..offset }]
    );
}

#[tokio::test]
async fn a_thread_goes_with_the_sessions_of_a_checkout_rebound_to_it() {
    let (_dir, store) = store_with_thread().await;
    let checkout = store.add_checkout(THREAD, &PathBuf::from("/repo"), ActorId(5), false, 1).await.expect("checkout");
    let session =
        SessionRecord { agent: "claude-code".into(), session_id: "abc".into(), thread: THREAD, checkout_id: checkout.id };
    store.add_session(&session, 1).await.expect("session");
    const RECOVERY: ThreadId = ThreadId(12);
    store
        .create_thread(&ThreadRecord {
            id: RECOVERY,
            family: FAMILY,
            repo_root: PathBuf::from("/repo"),
            repo: "github.com/u/repo".into(),
            created_ms: 2,
            owner: String::new(),
        })
        .await
        .expect("thread");
    store.rebind_checkout(checkout.id, RECOVERY, ActorId(6)).await.expect("rebinds");

    store.remove_thread(RECOVERY).await.expect("removes the thread and the checkout's sessions");
    assert!(store.checkouts().await.expect("checkouts").is_empty());
    assert!(store.sessions().await.expect("sessions").is_empty());
}

#[tokio::test]
async fn a_clone_has_a_checkout_for_each_thread_working_there() {
    let (_dir, store) = store_with_thread().await;
    const OTHER: ThreadId = ThreadId(13);
    store
        .create_thread(&ThreadRecord {
            id: OTHER,
            family: FAMILY,
            repo_root: PathBuf::from("/repo"),
            repo: "github.com/u/repo".into(),
            created_ms: 2,
            owner: String::new(),
        })
        .await
        .expect("thread");
    let repo = PathBuf::from("/repo");
    let first = store.add_checkout(THREAD, &repo, ActorId(5), false, 1).await.expect("checkout");
    let second = store.add_checkout(OTHER, &repo, ActorId(6), false, 2).await.expect("a second thread's checkout");
    store.add_checkout(OTHER, &PathBuf::from("/elsewhere"), ActorId(7), false, 3).await.expect("checkout");
    assert!(store.add_checkout(OTHER, &repo, ActorId(8), false, 4).await.is_err(), "one per thread");
    assert_eq!(store.checkouts_at(&repo).await.expect("checkouts"), [first.clone(), second.clone()]);

    let session =
        |id: &str, thread, checkout_id| SessionRecord { agent: "claude-code".into(), session_id: id.into(), thread, checkout_id };
    store.add_session(&session("a", THREAD, first.id), 1).await.expect("session");
    store.add_session(&session("b", OTHER, second.id), 1).await.expect("session");
    store.remove_thread(OTHER).await.expect("removes");
    assert_eq!(store.checkouts_at(&repo).await.expect("checkouts"), std::slice::from_ref(&first));
    assert_eq!(store.sessions().await.expect("sessions"), [session("a", THREAD, first.id)]);
}

#[tokio::test]
async fn full_text_search_finds_prefixes_and_ignores_query_syntax() {
    let (_dir, store) = store_with_thread().await;
    let delta = DeltaId::new(ActorId(1), Lamport(4));
    let row = |delta, kind: &str, body: &str| SearchRow { thread: THREAD, delta, kind: kind.into(), body: body.into() };
    let rows = [
        row(delta, "assistant", "Refactored the tokenizer to handle unicode escapes"),
        row(DeltaId::new(ActorId(1), Lamport(9)), "user", "fix the parser"),
    ];
    store.append_deltas_with(FAMILY, &[], &rows, None).await.expect("index");

    let hits = store.search("tokeni unicode", 10).await.expect("search");
    assert_eq!(hits.len(), 1);
    let SearchHit { thread, delta: found, kind, snippet } = &hits[0];
    assert_eq!((*thread, *found, kind.as_str()), (THREAD, delta, "assistant"));
    assert!(snippet.contains("[tokenizer]"), "{snippet}");

    assert!(store.search("\"unbalanced AND (", 10).await.expect("search").is_empty());
    assert!(store.search("   ", 10).await.expect("search").is_empty());

    store.replace_deltas(FAMILY, &[]).await.expect("replaces");
    assert!(store.search("parser", 10).await.expect("search").is_empty(), "a family read again is indexed again, not twice");
}

#[tokio::test]
async fn blobs_are_content_addressed() {
    let dir = tempfile::tempdir().expect("temp dir");
    let blobs = BlobStore::new(dir.path());
    let hash = blobs.put(b"binary \0 data").await.expect("put");
    assert_eq!(hash, BlobStore::hash(b"binary \0 data"));
    assert_eq!(blobs.put(b"binary \0 data").await.expect("put again"), hash);
    assert_eq!(blobs.get(hash).await.expect("get"), b"binary \0 data");
}

#[tokio::test]
async fn sync_state_round_trips() {
    let (_dir, store) = store_with_thread().await;
    assert_eq!(store.sync_state(FAMILY).await.expect("default"), silt_store::SyncState::default());
    let state = silt_store::SyncState {
        generation: Some(u64::MAX - 3),
        pushed: 10,
        pulled: 7,
        last_pulled: Some(DeltaId::new(ActorId(2), Lamport(5))),
        view: u64::MAX - 9,
    };
    store.set_sync_state(FAMILY, &state).await.expect("set");
    assert_eq!(store.sync_state(FAMILY).await.expect("get"), state);
}

#[tokio::test]
async fn an_agents_open_sessions_end_together() {
    let (_dir, store) = store_with_thread().await;
    let checkout = store.add_checkout(THREAD, &PathBuf::from("/repo"), ActorId(5), false, 1).await.expect("checkout");
    for (agent, id, created) in [("acp", "a1", 1), ("acp", "a2", 2), ("acp", "a3", 3), ("claude-code", "c1", 4)] {
        let session = SessionRecord { agent: agent.into(), session_id: id.into(), thread: THREAD, checkout_id: checkout.id };
        store.add_session(&session, created).await.expect("session");
    }
    store.session_ended("acp", "a3", 5).await.expect("ended");

    assert_eq!(store.end_open_sessions("acp", 10).await.expect("ended"), 2);
    let ended = store.ended_sessions().await.expect("ended");
    let expected = [("acp", "a1"), ("acp", "a2"), ("acp", "a3")].map(|(agent, id)| (agent.to_owned(), id.to_owned()));
    assert_eq!(ended, expected.into_iter().collect());
    let ended_at: Vec<_> =
        store.session_activity().await.expect("activity").into_iter().map(|session| session.ended_ms).collect();
    assert_eq!(ended_at, [Some(10), Some(10), Some(5), None], "one already ended keeps when it did");
}

#[tokio::test]
async fn an_agents_presence_and_messages_are_kept_once() {
    let (_dir, store) = store_with_thread().await;
    const OTHER: ThreadId = ThreadId(14);
    store
        .create_thread(&ThreadRecord {
            id: OTHER,
            family: FAMILY,
            repo_root: PathBuf::from("/repo"),
            repo: "github.com/u/repo".into(),
            created_ms: 2,
            owner: String::new(),
        })
        .await
        .expect("thread");
    let checkout = store.add_checkout(THREAD, &PathBuf::from("/repo"), ActorId(5), false, 1).await.expect("checkout");
    let session =
        SessionRecord { agent: "claude-code".into(), session_id: "s1".into(), thread: THREAD, checkout_id: checkout.id };
    store.add_session(&session, 3).await.expect("session");

    store.session_seen("claude-code", "s1", 10).await.expect("seen");
    store.session_doing("claude-code", "s1", "add a farewell").await.expect("doing");
    store.session_idle("claude-code", "s1", true).await.expect("idle");
    let activity = store.session_activity().await.expect("activity");
    assert_eq!(activity.len(), 1);
    let found = &activity[0];
    assert_eq!(
        (found.thread, found.checkout.as_path(), found.repo.as_str()),
        (THREAD, PathBuf::from("/repo").as_path(), "github.com/u/repo")
    );
    assert_eq!(
        (found.seen_ms, found.ended_ms, found.idle, found.doing.as_deref()),
        (Some(10), None, true, Some("add a farewell"))
    );

    store.session_ended("claude-code", "s1", 20).await.expect("ended");
    store.session_seen("claude-code", "s1", 30).await.expect("seen");
    let ended = &store.session_activity().await.expect("activity")[0];
    assert_eq!((ended.seen_ms, ended.ended_ms), (Some(10), Some(20)), "a hook heard late doesn't revive it");
    store.session_revived("claude-code", "s1", 40).await.expect("revived");
    let revived = &store.session_activity().await.expect("activity")[0];
    assert_eq!((revived.seen_ms, revived.ended_ms, revived.idle), (Some(40), None, false));
    assert!(store.ended_sessions().await.expect("ended").is_empty());

    for (path, at) in [("a.rs", 1), ("b.rs", 2), ("a.rs", 3)] {
        store.touch_file("claude-code", "s1", path, at).await.expect("touched");
    }
    store.touch_file("claude-code", "nobody", "c.rs", 4).await.expect("a session not here is left out");
    assert_eq!(store.recent_touches("claude-code", "s1", 8).await.expect("touches"), ["a.rs", "b.rs"]);
    assert_eq!(store.recent_touches("claude-code", "s1", 1).await.expect("touches"), ["a.rs"]);

    store.add_agent_message(THREAD, OTHER, AgentMessageKind::Arrival, "started", 5).await.expect("message");
    store.add_agent_message(THREAD, OTHER, AgentMessageKind::Message, "hello", 6).await.expect("message");
    store.add_agent_message(OTHER, THREAD, AgentMessageKind::Message, "hi back", 7).await.expect("message");
    let taken = store.take_agent_messages(THREAD).await.expect("taken");
    let kinds: Vec<_> = taken.iter().map(|message| (message.from, message.kind, message.body.as_str())).collect();
    assert_eq!(kinds, [(OTHER, AgentMessageKind::Arrival, "started"), (OTHER, AgentMessageKind::Message, "hello")]);
    assert!(store.take_agent_messages(THREAD).await.expect("taken").is_empty(), "handed over once");

    store.remove_thread(THREAD).await.expect("removes");
    assert!(store.take_agent_messages(OTHER).await.expect("taken").is_empty(), "messages from a removed thread go with it");
}

#[tokio::test]
async fn a_folders_directory_records_are_replaced_and_forgotten() {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = Store::open(dir.path()).await.expect("opens");
    let (folder, other) = (PathBuf::from("/repo"), PathBuf::from("/other"));
    store.put_folder_dirs(&folder, &[(String::new(), Some(vec![1])), ("a".into(), Some(vec![2]))]).await.expect("put");
    store.put_folder_dirs(&other, &[("a".into(), Some(vec![9]))]).await.expect("put");
    store.put_folder_dirs(&folder, &[("a".into(), None), ("b".into(), Some(vec![3]))]).await.expect("put");
    store.put_folder_dirs(&folder, &[(String::new(), Some(vec![4]))]).await.expect("put");
    let mut found = store.folder_dirs(&folder).await.expect("reads");
    found.sort();
    assert_eq!(found, [(String::new(), vec![4]), ("b".to_owned(), vec![3])]);
    assert_eq!(store.folder_dirs(&other).await.expect("reads"), [("a".to_owned(), vec![9])]);
}

#[tokio::test]
async fn a_folders_files_keep_what_still_holds() {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = Store::open(dir.path()).await.expect("opens");
    let folder = PathBuf::from("/repo");
    let stat = silt_os::FileStat { size: 3, mtime_ns: 100, ctime_ns: 100, ino: u64::MAX, mode: 0o100_644 };
    let seconds = |count: i64| 100 + count * 1_000_000_000;
    let hashed = FolderFile { stat, hash: Some(BlobHash([1; 32])), oid: None, observed_ns: seconds(3) };
    store.put_folder_files(&folder, &[("a", hashed)]).await.expect("put");
    let oid = silt_types::GitOid([2; 20]);
    store
        .put_folder_files(&folder, &[("a", FolderFile { hash: None, oid: Some(oid), observed_ns: seconds(4), ..hashed })])
        .await
        .expect("put");
    let found = store.folder_files(&folder).await.expect("reads")["a"];
    assert_eq!(
        found,
        FolderFile { oid: Some(oid), observed_ns: seconds(4), ..hashed },
        "the same bytes, as git and as capture saw them"
    );
    assert!(found.holds_for(&stat));
    assert!(!found.holds_for(&silt_os::FileStat { ino: 1, ..stat }), "another file put in its place");

    let racy = FolderFile { stat: silt_os::FileStat { mtime_ns: seconds(5), ..stat }, observed_ns: seconds(6), ..hashed };
    store.put_folder_files(&folder, &[("a", racy)]).await.expect("put");
    assert!(
        !store.folder_files(&folder).await.expect("reads")["a"].holds_for(&racy.stat),
        "written within 2 s of being looked at"
    );
    let later = FolderFile { hash: None, oid: Some(oid), observed_ns: seconds(9), ..racy };
    store.put_folder_files(&folder, &[("a", later)]).await.expect("put");
    assert_eq!(store.folder_files(&folder).await.expect("reads")["a"].hash, None, "a racy row's hash isn't trusted");

    store.forget_folder_files(&folder, &["a"]).await.expect("forgets");
    assert!(store.folder_files(&folder).await.expect("reads").is_empty());
}

fn wal_bytes(dir: &std::path::Path) -> u64 {
    std::fs::metadata(dir.join("silt.sqlite-wal")).map_or(0, |metadata| metadata.len())
}

/// Whether the WAL goes below `limit` within `tenths` of a second; the store
/// looks at it every half second.
async fn wal_below(dir: &std::path::Path, limit: u64, tenths: u32) -> bool {
    for _ in 0..tenths {
        if wal_bytes(dir) < limit {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    false
}

#[tokio::test]
async fn a_long_lived_store_empties_its_wal_once_writes_pause_and_readers_let_go() {
    const LIMIT: u64 = 1 << 20;
    let dir = tempfile::tempdir().expect("temp dir");
    let store = Store::open_long_lived(dir.path()).await.expect("opens");
    add_thread(&store).await;
    let states: Vec<Vec<u8>> = (0..2_000u32).map(|n| n.to_le_bytes().repeat(2_048)).collect();
    let states: Vec<&[u8]> = states.iter().map(Vec::as_slice).collect();
    let snapshot = Snapshot { format: 1, covers: 1, data: b"snapshot".to_vec() };
    store.put_snapshot_with_states(FAMILY, &snapshot, &states).await.expect("stores");
    assert!(wal_bytes(dir.path()) > 8 * LIMIT, "the burst went through the WAL");

    // A reader in the middle of a read holds the WAL, as the file states'
    // reader does, and writers mustn't wait for it.
    let reader =
        rusqlite::Connection::open_with_flags(dir.path().join("silt.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("reader opens");
    reader.execute_batch("BEGIN; SELECT COUNT(*) FROM file_states;").expect("reads");
    assert!(!wal_below(dir.path(), LIMIT, 25).await, "emptied under a reader");
    let started = std::time::Instant::now();
    store.put_snapshot_with_states(FAMILY, &snapshot, &states[..1]).await.expect("stores under a reader");
    assert!(started.elapsed() < std::time::Duration::from_secs(1), "a write waited {:?}", started.elapsed());

    reader.execute_batch("COMMIT").expect("ends the read");
    assert!(wal_below(dir.path(), LIMIT, 100).await, "the WAL stayed at {} bytes", wal_bytes(dir.path()));
    assert_eq!(store.stored_file_states().await.expect("reads").len(), states.len());
}
