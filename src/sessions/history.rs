//! 데스크톱의 내부 스키마 전용 읽기 경계입니다. 다른 파일이나 원문으로 우회하지 않습니다.
#[cfg(test)]
mod tests;
use super::{
    match_root, normalize_root, recheck::Key, Entry, Project, ProjectDisplay, SessionKind,
    SessionOptions, ACTIVE_TTL,
};
use rusqlite::{limits::Limit, Connection, OpenFlags, OptionalExtension, Result};
use std::{
    path::Path,
    time::{Duration, Instant},
};

const MAX_CANDIDATES: usize = 64;
const MAX_PROJECTS: usize = 128;

pub(super) struct History {
    state: Connection,
    turns: Connection,
    versions: Option<(i64, i64)>,
    pub(super) entries: Vec<Entry>,
}

/// WAL을 따르면서 데이터베이스 생성과 쓰기를 거부합니다. 경합 시 한도 UI와 독립적으로 실패합니다.
fn reader(path: &Path, table: &str) -> Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::from_millis(25))?;
    db.execute_batch(
        "PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY;
                      PRAGMA cache_size=-512; PRAGMA mmap_size=0;",
    )?;
    db.set_limit(Limit::SQLITE_LIMIT_LENGTH, 4 * 1024 * 1024)?;
    db.query_row(
        "SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1",
        [table],
        |_| Ok(()),
    )?;
    Ok(db)
}

/// DB 값은 한 줄로 자르고 제어 문자와 방향 제어 코드는 표시하지 않습니다.
fn label(raw: &str) -> String {
    raw.chars()
        .take(80)
        .filter(|c| {
            !c.is_control()
                && !matches!(*c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}')
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// 되돌린 대화의 파일명은 rollout-날짜T시각-대화ID_기록ID.jsonl입니다.
/// DB에 있는 이름만 해석합니다. 경로를 열거나 다른 대화의 기록 ID를 사용하지 않습니다.
fn reverted_rollout_id<'a>(thread: &str, path: &'a str) -> Option<&'a str> {
    let name = path.rsplit(['/', '\\']).next()?;
    let name = name.strip_suffix(".zst").unwrap_or(name);
    let core = name.strip_prefix("rollout-")?.strip_suffix(".jsonl")?;
    let (stamp, ids) = core.split_at_checked(20)?;
    let (owner, segment) = ids.split_once('_')?;
    let valid_stamp = stamp
        .bytes()
        .zip(b"0000-00-00T00-00-00-")
        .all(|(b, &mask)| {
            if mask == b'0' {
                b.is_ascii_digit()
            } else {
                b == mask
            }
        });
    (valid_stamp
        && owner.eq_ignore_ascii_case(thread)
        && crate::codex::valid_thread_id(owner)
        && crate::codex::valid_thread_id(segment))
    .then_some(segment)
}

impl History {
    pub(super) fn open(home: &Path) -> Result<Self> {
        Ok(Self {
            state: reader(&home.join("state_5.sqlite"), "threads")?,
            turns: reader(&home.join("thread_history_1.sqlite"), "thread_turns")?,
            versions: None,
            entries: Vec::new(),
        })
    }

    /// 같은 연결에서 관측한 변경 번호만 비교합니다. 조회 중 생긴 변경은 다음 주기에 다시 읽습니다.
    pub(super) fn update(&mut self, options: SessionOptions, now: i64) -> Result<()> {
        let version =
            |db: &Connection| db.query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0));
        let versions = (version(&self.state)?, version(&self.turns)?);
        if self.versions == Some(versions) {
            return Ok(());
        }
        let deadline = Instant::now() + Duration::from_millis(100);
        for db in [&self.state, &self.turns] {
            db.progress_handler(500, Some(move || Instant::now() > deadline))?;
        }
        self.entries = self.read(options, now)?;
        self.versions = Some(versions);
        Ok(())
    }

    /// 이름 표시를 선택한 경우에만 명시적 name과 프로젝트 연결용 메타데이터를 읽습니다.
    fn read(&self, options: SessionOptions, now: i64) -> Result<Vec<Entry>> {
        let projects = options.names && options.projects != ProjectDisplay::Hidden;
        let roots = if projects {
            self.roots().unwrap_or_default()
        } else {
            vec![]
        };
        // 가장 긴 표준 파일명(.jsonl.zst 포함) 111자와 바로 앞 경계만 있으면 됩니다.
        let recent_sql = "SELECT id,updated_at_ms,recency_at_ms,substr(rollout_path,-112)
             FROM threads INDEXED BY idx_threads_updated_at_ms
             WHERE archived=0 AND updated_at_ms BETWEEN ?1 AND ?2 AND source='vscode' AND thread_source='user'
             AND agent_path IS NULL AND attached_thread_parent_id IS NULL
             ORDER BY updated_at_ms DESC,id DESC LIMIT ?3";
        // 예전 스키마에서는 이름 변경 등도 포함하는 updated_at만으로 재조회를 추측하지 않습니다.
        let mut recent = self.state.prepare(recent_sql).or_else(|_| {
            let mut column = self
                .state
                .prepare("SELECT 1 FROM pragma_table_info('threads') WHERE name=?1")?;
            let mut legacy = recent_sql.to_owned();
            if !column.exists(["recency_at_ms"])? {
                legacy = legacy.replace("recency_at_ms", "NULL");
            }
            if !column.exists(["rollout_path"])? {
                legacy = legacy.replace("substr(rollout_path,-112)", "NULL");
            }
            self.state.prepare(&legacy)
        })?;
        let mut latest = self.turns.prepare(
            "SELECT status,started_at,completed_at FROM thread_turns INDEXED BY idx_thread_turns_page
             WHERE thread_id=?1 ORDER BY rollout_ordinal DESC LIMIT 1")?;
        // 같은 턴에 추가한 입력은 recency만 갱신합니다. 본문과 식별자를 반환하지 않고
        // 마지막 입력이 현재 턴에 속하는지와 기록 시각만 대조합니다. 인덱스가 없으면 생략합니다.
        let mut follow_up = self.turns.prepare(
            "SELECT created_at_ms,turn_id=(SELECT turn_id FROM thread_turns INDEXED BY idx_thread_turns_page
             WHERE thread_id=?1 ORDER BY rollout_ordinal DESC LIMIT 1)
             FROM thread_items INDEXED BY idx_thread_items_user_messages
             WHERE thread_id=?1 AND item_type='userMessage' ORDER BY rollout_ordinal DESC LIMIT 1"
        ).ok();
        let mut names = if options.names {
            self.state
                .prepare("SELECT substr(name,1,96) FROM threads WHERE id=?1")
                .ok()
        } else {
            None
        };
        let mut mapping = if projects && !roots.is_empty() {
            self.state
                .prepare("SELECT project_id,substr(cwd,1,4096) FROM threads WHERE id=?1")
                .ok()
        } else {
            None
        };
        let mut candidates = recent.query([
            (now - ACTIVE_TTL) * 1000,
            (now + 60) * 1000,
            MAX_CANDIDATES as i64,
        ])?;
        let mut entries = Vec::new();
        while let Some(row) = candidates.next()? {
            let id: String = row.get(0)?;
            if id.len() > 128 {
                continue;
            }
            let updated = row.get::<_, i64>(1)? / 1000;
            let activity_ms = row.get::<_, Option<i64>>(2)?;
            // 기록 DB에서만 별도 ID를 사용합니다. 이름·프로젝트와 CLI는 대화 ID를 유지합니다.
            let segment = row
                .get_ref(3)?
                .as_str()
                .ok()
                .and_then(|path| reverted_rollout_id(&id, path))
                .map(str::to_ascii_lowercase);
            let history_id = segment.as_deref().unwrap_or(&id);
            let turn = latest
                .query_row([history_id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<i64>>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                    ))
                })
                .optional()?;
            // 새 사용자 활동이 마지막 턴보다 늦을 때만 보완합니다. 스트리밍의 파일 갱신이나
            // 이름 변경은 새 턴이 아닙니다. 초 단위 기록의 반올림 오차는 허용합니다.
            let recorded = turn
                .as_ref()
                .and_then(|(_, start, end)| (*end).or_else(|| start.map(|s| s.saturating_add(1))));
            let mut unmatched = activity_ms.filter(|&ms| {
                let time = ms / 1000;
                time > 0
                    && time <= updated + 1
                    && time <= now + 60
                    && recorded.is_none_or(|stamp| time > stamp)
                    && crate::codex::valid_thread_id(&id)
            });
            if matches!(turn.as_ref(), Some((s,Some(_),None)) if s=="inProgress") {
                if let (Some(stmt), Some(activity_ms)) = (follow_up.as_mut(), unmatched) {
                    let same_turn = stmt
                        .query_row([history_id], |r| {
                            Ok(r.get::<_, Option<bool>>(1)? == Some(true)
                                && r.get::<_, Option<i64>>(0)?
                                    .is_some_and(|ms| ms.abs_diff(activity_ms) <= 1000))
                        })
                        .optional()?;
                    if same_turn == Some(true) {
                        unmatched = None;
                    }
                }
            }
            let lookup = unmatched.map(|activity_ms| Key {
                id: id.clone(),
                segment,
                activity_ms,
            });
            let (kind, at) = match turn
                .as_ref()
                .map(|(s, start, end)| (s.as_str(), *start, *end))
            {
                _ if lookup.is_some() => (SessionKind::Checking, updated),
                Some(("inProgress", Some(start), None)) if start <= now + 60 => {
                    (SessionKind::Running, updated.max(start))
                }
                Some(("completed", _, Some(end))) => (SessionKind::Completed, end),
                Some(("interrupted", _, Some(end))) => (SessionKind::Interrupted, end),
                Some(("failed", _, Some(end))) => (SessionKind::Failed, end),
                _ => continue,
            };
            if !matches!(kind, SessionKind::Running | SessionKind::Checking)
                && (!options.recent || now.saturating_sub(at) > super::RECENT_TTL)
            {
                continue;
            }
            let name = if let Some(stmt) = names.as_mut() {
                stmt.query_row([&id], |row| row.get::<_, Option<String>>(0))
                    .optional()?
                    .flatten()
                    .map(|s| label(&s))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let project = if let Some(stmt) = mapping.as_mut() {
                let value = stmt
                    .query_row([&id], |row| {
                        Ok((
                            row.get::<_, Option<String>>(0)?,
                            row.get::<_, Option<String>>(1)?,
                        ))
                    })
                    .optional()?;
                match value {
                    Some((Some(key), _)) => roots
                        .iter()
                        .find(|(_, p)| p.key == key)
                        .map(|(_, p)| p.clone()),
                    Some((None, Some(cwd))) if cwd.len() < 4096 => match_root(&roots, &cwd),
                    _ => None,
                }
            } else {
                None
            };
            entries.push(Entry {
                lookup,
                kind,
                at,
                name,
                project,
            });
        }
        Ok(entries)
    }

    fn roots(&self) -> Result<Vec<(String, Project)>> {
        let mut stmt = self.state.prepare(
            "SELECT p.id,substr(p.name,1,96),substr(r.path,1,4096) FROM project_roots r
             JOIN projects p ON p.id=r.project_id WHERE p.name IS NOT NULL LIMIT ?1",
        )?;
        let mut rows = stmt.query([MAX_PROJECTS as i64])?;
        let mut roots = Vec::new();
        while let Some(row) = rows.next()? {
            let key: String = row.get(0)?;
            let label = label(&row.get::<_, String>(1)?);
            let raw: String = row.get(2)?;
            if key.len() <= 128 && !label.is_empty() && raw.len() < 4096 {
                roots.push((normalize_root(&raw), Project { key, label }));
            }
        }
        Ok(roots)
    }
}
