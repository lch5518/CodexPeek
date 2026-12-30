use super::*;
use crate::Language;
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "peek-session-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn databases(home: &Path) -> (Connection, Connection) {
    let state = Connection::open(home.join("state_5.sqlite")).unwrap();
    let turns = Connection::open(home.join("thread_history_1.sqlite")).unwrap();
    // Deliberately omit title, preview, messages, auth, and every other content field.
    state.execute_batch(r"
        PRAGMA journal_mode=WAL;
        CREATE TABLE threads(id TEXT PRIMARY KEY,updated_at_ms INTEGER,archived INTEGER DEFAULT 0,
            source TEXT DEFAULT 'vscode',thread_source TEXT DEFAULT 'user', agent_path TEXT,attached_thread_parent_id TEXT,
            project_id TEXT,cwd TEXT,name TEXT,recency_at_ms INTEGER,rollout_path TEXT);
        CREATE INDEX idx_threads_updated_at_ms ON threads(updated_at_ms DESC,id DESC);
        CREATE TABLE project_roots(project_id TEXT,path TEXT);
        CREATE TABLE projects(id TEXT PRIMARY KEY,name TEXT);
        INSERT INTO projects VALUES('A','Studio');
        INSERT INTO project_roots VALUES('A','C:\Design');
        INSERT INTO threads(id,updated_at_ms,project_id,cwd,name) VALUES
            ('a',10000000,'A',NULL,'Setup'),
            ('b',9999000,NULL,'\\?\C:\Design\Child','Check'),
            ('c',9998000,NULL,NULL,NULL),
            ('d',9997000,NULL,NULL,'Export'),
            ('e',9996000,NULL,NULL,'Other'),
            ('f',9995000,NULL,NULL,'Agent'),
            ('g',9994000,NULL,NULL,'Never'),
            ('h',9993000,NULL,NULL,'Broken'),
            ('i',9992000,NULL,NULL,'Unknown');
        UPDATE threads SET archived=1 WHERE id='e';
        UPDATE threads SET agent_path='worker' WHERE id='f';
        UPDATE threads SET source='cli' WHERE id='g';
    ").unwrap();
    turns.execute_batch("
        PRAGMA journal_mode=WAL;
        CREATE TABLE thread_turns(thread_id TEXT,rollout_ordinal INTEGER,status TEXT,started_at INTEGER,completed_at INTEGER);
        CREATE UNIQUE INDEX idx_thread_turns_page ON thread_turns(thread_id,rollout_ordinal);
        INSERT INTO thread_turns VALUES
          ('a',1,'completed',9910,9920),('a',2,'inProgress',9990,NULL),
          ('b',1,'completed',9915,9999),('c',1,'interrupted',9950,9998),
          ('d',1,'failed',9950,9997),('e',1,'inProgress',9996,NULL),
          ('f',1,'inProgress',9995,NULL),('g',1,'inProgress',9994,NULL),
          ('h',1,'completed',9993,NULL),('i',1,'unknown',9993,9999);
    ").unwrap();
    (state, turns)
}

fn options() -> SessionOptions {
    SessionOptions {
        enabled: true,
        names: true,
        max_rows: 5,
        ..SessionOptions::default()
    }
}

#[test]
fn follows_wal_filters_sessions_and_never_writes() {
    let home = Folder::new();
    let (state, turns) = databases(&home.0);
    let mut db = History::open(&home.0).unwrap();
    let options = options();
    db.update(options, 10000).unwrap();
    assert_eq!(db.entries.len(), 4);
    assert_eq!(
        db.entries.iter().map(|e| e.kind).collect::<Vec<_>>(),
        vec![
            SessionKind::Running,
            SessionKind::Completed,
            SessionKind::Interrupted,
            SessionKind::Failed
        ]
    );
    let view = super::super::panel(&db.entries, options, Language::Korean, 10000);
    assert_eq!(view.lines[0].label, "Studio 2개");
    assert_eq!(view.lines[2].label, "Check");
    assert!(view.lines[2].nested);
    assert!(db.state.execute("DELETE FROM threads", []).is_err());
    assert!(db.turns.execute("DELETE FROM thread_turns", []).is_err());
    let before = db.entries.as_ptr();
    db.update(options, 10001).unwrap();
    assert_eq!(db.entries.as_ptr(), before);
    turns.execute("UPDATE thread_turns SET completed_at=10001,status='completed' WHERE thread_id='a' AND rollout_ordinal=2",[]).unwrap();
    db.update(options, 10002).unwrap();
    assert_eq!(db.entries[0].kind, SessionKind::Completed);
    state
        .execute("UPDATE threads SET name=?1 WHERE id='a'", ["A\nB\u{202e}C"])
        .unwrap();
    db.update(options, 10003).unwrap();
    assert_eq!(db.entries[0].name, "ABC");
    assert!(
        super::super::panel(&db.entries, options, Language::Korean, 11000)
            .lines
            .is_empty()
    );
}

#[test]
fn only_new_turns_missing_from_history_need_a_recheck() {
    let home = Folder::new();
    let (state, turns) = databases(&home.0);
    state
        .execute_batch(
            "
        ALTER TABLE threads DROP COLUMN rollout_path;
        UPDATE threads SET recency_at_ms=9990000 WHERE id='a';
        UPDATE threads SET recency_at_ms=9915000,updated_at_ms=10000000 WHERE id='b';
        UPDATE threads SET recency_at_ms=9998000,id='00000000-0000-4000-8000-00000000000c' WHERE id='c';
        UPDATE threads SET recency_at_ms=9997000,id='00000000-0000-4000-8000-00000000000d' WHERE id='d';
        UPDATE threads SET recency_at_ms=9995000 WHERE id IN ('e','f','g');
    ",
        )
        .unwrap();
    turns
        .execute_batch(
            "
        UPDATE thread_turns SET completed_at=100,started_at=90,thread_id='00000000-0000-4000-8000-00000000000c' WHERE thread_id='c';
        DELETE FROM thread_turns WHERE thread_id='d';
    ",
        )
        .unwrap();
    let mut db = History::open(&home.0).unwrap();
    let private = SessionOptions {
        names: false,
        recent: false,
        ..options()
    };
    db.update(private, 10000).unwrap();
    let missing = db
        .entries
        .iter()
        .filter_map(|e| e.lookup.as_ref().map(|k| k.activity_ms))
        .collect::<Vec<_>>();
    assert_eq!(missing, [9_998_000, 9_997_000]);
    let view = super::super::panel(&db.entries, private, Language::Korean, 10000);
    assert_eq!(view.badge.as_deref(), Some("진행 1"));
    assert_eq!(view.lines.len(), 3);
    assert_eq!(view.lines[1].status, "최근 활동");
    assert_eq!(view.lines[1].elapsed, "방금");
    turns
        .execute_batch(
            "INSERT INTO thread_turns VALUES
      ('00000000-0000-4000-8000-00000000000c',2,'inProgress',9998,NULL),
      ('00000000-0000-4000-8000-00000000000d',1,'completed',9997,10001)",
        )
        .unwrap();
    db.update(private, 10002).unwrap();
    assert_eq!(db.entries.len(), 2);
    assert!(db.entries.iter().all(|e| e.lookup.is_none()));
}

#[test]
fn rollout_suffix_requires_a_canonical_name_owned_by_this_thread() {
    let id = "00000000-0000-4000-8000-0000000000aa";
    let segment = "00000000-0000-4000-8000-0000000000bb";
    let prefix = "rollout-2026-12-17T03-04-05";
    let name = format!("{prefix}-{id}_{segment}.jsonl");
    assert_eq!(
        reverted_rollout_id(id, &format!("/older/{name}.zst")),
        Some(segment)
    );
    for other in [
        format!("{prefix}-{id}.jsonl"),
        format!("{prefix}-{segment}_{id}.jsonl"),
        format!("{prefix}-{id}_not-an-id.jsonl"),
        format!("{name}/other.jsonl"),
        format!("{name}.bak"),
        format!("prefix-{name}"),
        name.replace("2026", "가1"),
        name.replace("03-04", "03x04"),
    ] {
        assert_eq!(reverted_rollout_id(id, &other), None);
    }
}

#[test]
fn reverted_thread_uses_current_rollout_for_turns_only() {
    let home = Folder::new();
    let (state, turns) = databases(&home.0);
    let id = "00000000-0000-4000-8000-0000000000aa";
    let segment = "00000000-0000-4000-8000-0000000000bb";
    let path =
        format!(r"\\?\C:\old_files\sessions\rollout-2026-12-17T03-04-05-{id}_{segment}.jsonl");
    state
        .execute(
            "UPDATE threads SET id=?1,rollout_path=?2,recency_at_ms=9990000 WHERE id='a'",
            [id, &path],
        )
        .unwrap();
    turns
        .execute(
            "UPDATE thread_turns SET thread_id=?1 WHERE thread_id='a' AND rollout_ordinal=1",
            [id],
        )
        .unwrap();
    turns
        .execute(
            "UPDATE thread_turns SET thread_id=?1 WHERE thread_id='a' AND rollout_ordinal=2",
            [segment],
        )
        .unwrap();
    let mut db = History::open(&home.0).unwrap();
    db.update(options(), 10000).unwrap();
    let entry = &db.entries[0];
    assert_eq!(entry.kind, SessionKind::Running);
    assert!(entry.lookup.is_none());
    assert_eq!(entry.name, "Setup");
    assert_eq!(entry.project.as_ref().unwrap().label, "Studio");

    turns
        .execute(
            "UPDATE thread_turns SET status='completed',completed_at=9998 WHERE thread_id=?1",
            [segment],
        )
        .unwrap();
    db.update(options(), 10001).unwrap();
    assert_eq!(db.entries[0].kind, SessionKind::Completed);
    assert_eq!(db.entries[0].at, 9998);

    // A new segment has no turn yet. Never reuse the previous segment's completed turn.
    let next = path.replace(segment, "00000000-0000-4000-8000-0000000000cc");
    state
        .execute(
            "UPDATE threads SET rollout_path=?1 WHERE id=?2",
            [&next, id],
        )
        .unwrap();
    db.update(options(), 10002).unwrap();
    assert_eq!(db.entries[0].kind, SessionKind::Checking);
    assert_eq!(db.entries[0].lookup.as_ref().unwrap().id, id);
    let missing = db.entries[0].lookup.clone();
    let another = next.replace("0000cc.jsonl", "0000dd.jsonl");
    state
        .execute(
            "UPDATE threads SET rollout_path=?1 WHERE id=?2",
            [&another, id],
        )
        .unwrap();
    db.update(options(), 10002).unwrap();
    assert!(db.entries[0].lookup.is_some() && db.entries[0].lookup != missing);
    let previous = db.entries[0].lookup.clone();
    state
        .execute(
            "UPDATE threads SET recency_at_ms=recency_at_ms+1 WHERE id=?1",
            [id],
        )
        .unwrap();
    db.update(options(), 10002).unwrap();
    assert!(db.entries[0].lookup.is_some() && db.entries[0].lookup != previous);
    // Older schemas can provide the rollout path without the activity timestamp.
    state
        .execute_batch("ALTER TABLE threads DROP COLUMN recency_at_ms")
        .unwrap();
    state
        .execute(
            "UPDATE threads SET rollout_path=?1 WHERE id=?2",
            [&path, id],
        )
        .unwrap();
    db.update(options(), 10003).unwrap();
    assert_eq!(db.entries[0].at, 9998);
}

#[test]
fn follow_up_input_on_the_open_turn_keeps_verified_progress() {
    let home = Folder::new();
    let (state, turns) = databases(&home.0);
    let key = "00000000-0000-4000-8000-0000000000aa";
    state
        .execute(
            "UPDATE threads SET id=?1, recency_at_ms=9995000 WHERE id='a'",
            [key],
        )
        .unwrap();
    turns.execute_batch("
        ALTER TABLE thread_turns ADD COLUMN turn_id TEXT;
        CREATE TABLE thread_items(thread_id TEXT,turn_id TEXT,item_type TEXT,rollout_ordinal INTEGER,created_at_ms INTEGER);
        CREATE INDEX idx_thread_items_user_messages ON thread_items(thread_id,rollout_ordinal) WHERE item_type='userMessage';
    ").unwrap();
    turns.execute("UPDATE thread_turns SET thread_id=?1, turn_id='live' WHERE thread_id='a' AND rollout_ordinal=2",[key]).unwrap();
    turns
        .execute(
            "INSERT INTO thread_items VALUES(?1,'live','userMessage',10,9995460)",
            [key],
        )
        .unwrap();
    let mut db = History::open(&home.0).unwrap();
    db.update(options(), 10001).unwrap();
    assert_eq!(db.entries[0].kind, SessionKind::Running);
    assert!(db.entries[0].lookup.is_none());
    let id = "00000000-0000-4000-8000-0000000000bb";
    let path = format!("/sessions/rollout-2026-12-17T03-04-05-{id}_{key}.jsonl");
    state
        .execute(
            "UPDATE threads SET id=?1,rollout_path=?2 WHERE id=?3",
            [id, &path, key],
        )
        .unwrap();
    db.update(options(), 10001).unwrap();
    assert_eq!(db.entries[0].kind, SessionKind::Running);
    assert!(db.entries[0].lookup.is_none());
    turns
        .execute("UPDATE thread_items SET turn_id='other'", [])
        .unwrap();
    db.update(options(), 10002).unwrap();
    assert_eq!(db.entries[0].kind, SessionKind::Checking);
    turns
        .execute(
            "UPDATE thread_items SET turn_id='live',created_at_ms=9990000",
            [],
        )
        .unwrap();
    db.update(options(), 10003).unwrap();
    assert!(db.entries[0].lookup.is_some());
}

#[test]
fn private_mode_uses_no_names_or_root_tables() {
    let home = Folder::new();
    let (state, _) = databases(&home.0);
    state
        .execute_batch(
            "DROP TABLE project_roots; DROP TABLE projects;
        ALTER TABLE threads DROP COLUMN name; ALTER TABLE threads DROP COLUMN cwd;
        ALTER TABLE threads DROP COLUMN recency_at_ms; ALTER TABLE threads DROP COLUMN rollout_path;",
        )
        .unwrap();
    let mut db = History::open(&home.0).unwrap();
    db.update(
        SessionOptions {
            names: false,
            recent: false,
            ..options()
        },
        10000,
    )
    .unwrap();
    assert_eq!(db.entries.len(), 1);
    assert!(db.entries[0].project.is_none() && db.entries[0].name.is_empty());
}

#[test]
fn unsupported_schema_and_missing_db_fail_closed() {
    let home = Folder::new();
    assert!(History::open(&home.0).is_err());
    assert_eq!(fs::read_dir(&home.0).unwrap().count(), 0);
    let (_state, turns) = databases(&home.0);
    turns
        .execute_batch("DROP INDEX idx_thread_turns_page")
        .unwrap();
    let mut db = History::open(&home.0).unwrap();
    assert!(db.update(options(), 10000).is_err());
    assert!(db.entries.is_empty());
}

#[test]
fn bounded_sessions_reuse_the_cache_and_expire_with_no_further_writes() {
    let home = Folder::new();
    let (state, turns) = databases(&home.0);
    state.execute_batch("WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<80)
        INSERT INTO threads(id,updated_at_ms,name,project_id) SELECT 'work'||x,10001000,'Title','A' FROM n;").unwrap();
    turns
        .execute_batch(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<80)
        INSERT INTO thread_turns SELECT 'work'||x,1,'inProgress',10001,NULL FROM n;",
        )
        .unwrap();
    let mut db = History::open(&home.0).unwrap();
    let now = 10002;
    let started = Instant::now();
    db.update(options(), now).unwrap();
    let first = started.elapsed();
    assert_eq!(db.entries.len(), MAX_CANDIDATES);
    let mut cache_hits = Vec::new();
    for _ in 0..100 {
        let before = Instant::now();
        db.update(options(), now).unwrap();
        let view = super::super::panel(&db.entries, options(), Language::Korean, now);
        cache_hits.push(before.elapsed());
        assert_eq!(view.lines.len(), 6);
        assert_eq!(view.badge.as_deref(), Some("진행 64"));
    }
    cache_hits.sort();
    eprintln!("64 candidates (synthetic), first read {first:?}, unchanged poll including panel median {:?}, p95 {:?}", cache_hits[49],cache_hits[94]);
    let stale = super::super::panel(&db.entries, options(), Language::Korean, now + ACTIVE_TTL);
    assert!(stale.lines.is_empty() && stale.badge.is_none());
}
