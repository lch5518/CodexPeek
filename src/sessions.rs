//! 로컬 데스크톱의 최근 턴만 읽고 기록이 뒤처진 경우만 별도로 확인합니다.
mod history;
mod recheck;
#[cfg(test)]
mod tests;
mod worker;

use crate::{localization as text, Language, ProjectDisplay, SessionOptions};
use std::{cmp::Reverse, fmt};
pub(crate) use worker::SessionMonitor;

const ACTIVE_TTL: i64 = 30 * 60;
const RECENT_TTL: i64 = 15 * 60;
/// 최근 활동은 작업 실행이 확인됐다는 뜻이 아닙니다. 5분 뒤에는 미확인으로 표시합니다.
const ACTIVITY_TTL: i64 = 5 * 60;

/// 데스크톱이 저장한 최신 작업의 상태입니다. 진행 중에는 사용자 입력 대기도 포함됩니다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionKind {
    /// 종료가 아직 기록되지 않은 최근 작업입니다.
    Running,
    /// 최신 활동에 해당하는 종료 또는 진행 여부를 아직 확인할 수 없습니다.
    Checking,
    /// 정상 종료됐습니다.
    Completed,
    /// 오류로 끝났습니다.
    Failed,
    /// 사용자가 중단했거나 세션이 중단됐습니다.
    Interrupted,
}

/// 팝업 한 줄입니다. 세션 및 프로젝트 이름을 디버그 출력에서 제외합니다.
#[derive(Clone, PartialEq, Eq)]
pub struct SessionLine {
    /// 표시를 허용한 이름 또는 익명 번호입니다.
    pub label: String,
    /// 지역화된 상태입니다.
    pub status: String,
    /// 마지막 갱신 또는 확인된 종료 시각부터 경과한 시간입니다.
    pub elapsed: String,
    /// 프로젝트 제목인 경우에만 없습니다.
    pub kind: Option<SessionKind>,
    /// 그룹 안에서 들여쓰는 행입니다.
    pub nested: bool,
}

impl fmt::Debug for SessionLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionLine")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// 모든 사용량 프로필과 독립인 이 PC의 세션 요약입니다. UI는 이 캐시만 참조합니다.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionPanel {
    /// 총 개수나 조회 상태입니다.
    pub heading: String,
    /// 표시 줄 수 제한 때문에 생략한 세션 수입니다.
    pub more: String,
    /// 작업 표시줄에 들어갈 진행 중 개수입니다. 확인된 진행 작업이 없으면 숨깁니다.
    pub badge: Option<String>,
    /// 프로젝트 제목을 포함하여 최대 일곱 줄입니다.
    pub lines: Vec<SessionLine>,
}

impl SessionPanel {
    fn pending(language: Language, loading: bool) -> Self {
        Self {
            heading: text::sessions_unavailable(language, loading).into(),
            more: String::new(),
            badge: None,
            lines: vec![],
        }
    }

    /// 네이티브 텍스트 툴팁에서도 그룹과 상태를 보존합니다.
    pub(crate) fn plain_text(&self) -> String {
        let mut value = self.heading.clone();
        if !self.more.is_empty() {
            value.push_str(" · ");
            value.push_str(&self.more);
        }
        for row in &self.lines {
            value.push_str(if row.nested { "\n  " } else { "\n" });
            value.push_str(&row.label);
            if row.kind.is_some() {
                value.push_str(" · ");
                value.push_str(&row.status);
                value.push_str(" · ");
                value.push_str(&row.elapsed);
            }
        }
        value
    }
}

#[derive(Clone)]
struct Project {
    key: String,
    label: String,
}

struct Entry {
    lookup: Option<recheck::Key>,
    kind: SessionKind,
    at: i64,
    name: String,
    project: Option<Project>,
}

fn normalize_root(raw: &str) -> String {
    let path = raw.replace('/', "\\");
    let plain = path.strip_prefix(r"\\?\").unwrap_or(&path);
    plain.trim_end_matches('\\').to_lowercase()
}

/// Windows 경로의 구분자 경계로만 대조하며, 동일한 루트가 여러 프로젝트에 있으면 생략합니다.
fn match_root(roots: &[(String, Project)], cwd: &str) -> Option<Project> {
    let cwd = normalize_root(cwd);
    let matches = roots.iter().filter(|(root, _)| {
        !root.is_empty()
            && cwd
                .strip_prefix(root)
                .is_some_and(|remaining| remaining.is_empty() || remaining.starts_with('\\'))
    });
    let (root, project) = matches.clone().max_by_key(|(path, _)| path.len())?;
    if matches
        .into_iter()
        .any(|(path, other)| path == root && other.key != project.key)
    {
        return None;
    }
    Some(project.clone())
}

/// 보이는 세션 수와 정렬을 먼저 결정해 그룹 제목이 작업을 밀어내지 않도록 합니다.
fn panel(items: &[Entry], options: SessionOptions, language: Language, now: i64) -> SessionPanel {
    let mut visible: Vec<_> = items
        .iter()
        .filter(|row| {
            let age = now.saturating_sub(row.at);
            age >= -60
                && if matches!(row.kind, SessionKind::Running | SessionKind::Checking) {
                    age <= ACTIVE_TTL
                } else {
                    options.recent && age <= RECENT_TTL
                }
        })
        .collect();
    let total = visible.len();
    let active = visible
        .iter()
        .filter(|item| item.kind == SessionKind::Running)
        .count();
    visible.sort_by_key(|item| {
        (
            if options.latest_first {
                0
            } else {
                match item.kind {
                    SessionKind::Running => 0,
                    SessionKind::Checking if now.saturating_sub(item.at) < ACTIVITY_TTL => 1,
                    _ => 2,
                }
            },
            Reverse(item.at),
        )
    });
    visible.truncate(usize::from(options.max_rows.clamp(2, 5)));
    let heading = text::sessions_heading(language, total);
    let more = text::sessions_more(language, total.saturating_sub(visible.len()));
    let badge = (active > 0).then(|| text::session_badge(language, active));
    let mut lines = Vec::new();
    let mut numbered = 0;
    while let Some(item) = visible.first().copied() {
        visible.remove(0);
        let project = item
            .project
            .as_ref()
            .filter(|_| options.names && options.projects != ProjectDisplay::Hidden);
        let mut group = vec![item];
        if let Some(project) = project.filter(|_| options.projects == ProjectDisplay::Auto) {
            visible.retain(|other| {
                let same = other.project.as_ref().is_some_and(|p| p.key == project.key);
                if same {
                    group.push(other);
                }
                !same
            });
            if group.len() > 1 {
                lines.push(SessionLine {
                    label: text::session_group(language, &project.label, group.len()),
                    status: String::new(),
                    elapsed: String::new(),
                    kind: None,
                    nested: false,
                });
            }
        }
        let nested = group.len() > 1;
        for row in group {
            numbered += 1;
            let name = if options.names && !row.name.is_empty() {
                row.name.clone()
            } else {
                text::anonymous_session(language, numbered)
            };
            let label = if let Some(p) = project.filter(|_| !nested) {
                format!("{} · {name}", p.label)
            } else {
                name
            };
            let age = now.saturating_sub(row.at).max(0);
            lines.push(SessionLine {
                label,
                status: text::session_kind(row.kind, language, age < ACTIVITY_TTL).into(),
                elapsed: text::session_elapsed(language, age, row.kind == SessionKind::Checking),
                kind: Some(row.kind),
                nested,
            });
        }
    }
    SessionPanel {
        heading,
        more,
        badge,
        lines,
    }
}
