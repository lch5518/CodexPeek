//! 최신 사용자 활동이 아직 로컬 턴 목록에 없는 경우에만 단명 서버로 보완합니다.
use super::{Entry, SessionKind, ACTIVE_TTL};
use crate::{
    codex::{TurnStamp, MAX_THREADS},
    UsageError,
};
use std::collections::HashMap;

const QUIET_SECONDS: i64 = 6;
const CLI_COOLDOWN: i64 = 300;

/// 되돌리기와 같은 초의 새 입력을 구분합니다. 스트리밍으로 바뀌는 파일 수정 시각은 제외합니다.
#[derive(Clone, Eq, Hash, PartialEq)]
pub(super) struct Key {
    pub(super) id: String,
    pub(super) segment: Option<String>,
    pub(super) activity_ms: i64,
}

impl Key {
    /// API의 초 단위 시각과 대조할 때만 정밀도를 낮춥니다.
    fn activity_seconds(&self) -> i64 {
        self.activity_ms / 1000
    }
}

#[derive(Default)]
struct Answer {
    stamp: Option<TurnStamp>,
    retry_at: i64,
    failures: u8,
    unchanged_through: i64,
}

#[derive(Default)]
pub(super) struct Rechecks {
    answers: HashMap<Key, Answer>,
    next_batch: i64,
}

impl Rechecks {
    /// 로컬 기록이 따라잡거나 턴이 바뀌면 이전 응답을 즉시 버립니다.
    /// 완료는 재사용하고, 미확정 턴은 스트리밍이 잠잠해진 뒤에만 다시 확인합니다.
    pub(super) fn prepare(&mut self, entries: &mut [Entry], now: i64) -> Vec<Key> {
        self.answers.retain(|key, _| {
            entries.iter().any(|row| {
                row.lookup.as_ref() == Some(key) && now.saturating_sub(row.at) <= ACTIVE_TTL
            })
        });
        let mut due = Vec::new();
        for row in entries {
            let Some(key) = &row.lookup else { continue };
            let age = now.saturating_sub(row.at);
            if age > ACTIVE_TTL {
                continue;
            }
            let answer = self.answers.get(key);
            row.kind = SessionKind::Checking;
            if let Some(stamp) = answer.and_then(|a| a.stamp) {
                row.kind = stamp.kind;
                if let Some(end) = stamp.completed {
                    row.at = end;
                    continue;
                }
            }
            if answer.is_some_and(|a| age < QUIET_SECONDS || row.at <= a.unchanged_through) {
                continue;
            }
            if now >= self.next_batch
                && now.saturating_sub(key.activity_seconds()) >= 2
                && answer.is_none_or(|a| now >= a.retry_at)
            {
                due.push((answer.map_or(0, |a| a.retry_at), key));
            }
        }
        due.sort_by_key(|(retry, _)| *retry);
        due.into_iter()
            .take(MAX_THREADS)
            .map(|(_, key)| key.clone())
            .collect()
    }

    /// API가 이전 턴이나 조회 도중 시작된 다른 턴을 돌려주면 반영하지 않습니다.
    pub(super) fn record(
        &mut self,
        keys: Vec<Key>,
        result: Result<Vec<Option<TurnStamp>>, UsageError>,
        now: i64,
    ) {
        if matches!(result, Err(UsageError::RpcOverloaded)) {
            self.next_batch = now + 5;
            return;
        }
        // CLI 자체가 없거나 메서드를 지원하지 않으면 다른 대화에도 같은 문제가 발생합니다.
        self.next_batch = now
            + if matches!(
                result,
                Err(UsageError::UnsupportedCli | UsageError::CliNotFound)
            ) {
                CLI_COOLDOWN
            } else {
                15
            };
        let stamps = result.unwrap_or_default();
        for (index, key) in keys.into_iter().enumerate() {
            let activity = key.activity_seconds();
            let stamp = stamps.get(index).copied().flatten().filter(|s| {
                s.started.abs_diff(activity) <= 1 && s.completed.is_none_or(|end| end >= activity)
            });
            let answer = self.answers.entry(key).or_default();
            if let Some(stamp) = stamp {
                // 같은 미종료 턴을 두 번 확인했다면 이후에는 새 활동이 있을 때만 조회합니다.
                if answer.stamp.is_some() && stamp.completed.is_none() {
                    answer.unchanged_through = now - QUIET_SECONDS;
                }
                answer.stamp = Some(stamp);
                answer.retry_at = now + 30;
                answer.failures = 0;
            } else {
                answer.stamp = None;
                answer.retry_at = now + (30_i64 << answer.failures).min(300);
                answer.failures = (answer.failures + 1).min(4);
                // 두 번 실패한 뒤에는 변경 없는 기록으로 프로세스를 다시 시작하지 않습니다.
                // 조회 도중 발생한 갱신은 다음 주기에 재확인할 수 있도록 여유를 둡니다.
                if answer.failures >= 2 {
                    answer.unchanged_through = now - QUIET_SECONDS;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(n: usize) -> Entry {
        Entry {
            lookup: Some(Key {
                id: format!("00000000-0000-0000-0000-{n:012}"),
                segment: None,
                activity_ms: 100_000,
            }),
            kind: SessionKind::Checking,
            at: 101,
            name: String::new(),
            project: None,
        }
    }

    #[test]
    fn settled_answer_survives_unrelated_writes_but_never_overrides_a_new_turn() {
        let mut checks = Rechecks::default();
        let mut rows = [candidate(1)];
        assert!(checks.prepare(&mut rows, 101).is_empty());
        let keys = checks.prepare(&mut rows, 102);
        assert_eq!(keys.len(), 1);
        let completed = TurnStamp {
            kind: SessionKind::Completed,
            started: 100,
            completed: Some(101),
        };
        checks.record(keys, Ok(vec![Some(completed)]), 102);
        for now in 103..150 {
            rows[0] = candidate(1);
            assert!(checks.prepare(&mut rows, now).is_empty());
            assert_eq!(rows[0].kind, SessionKind::Completed);
        }
        rows[0] = candidate(1);
        rows[0].lookup.as_mut().unwrap().activity_ms = 148_000;
        let next = checks.prepare(&mut rows, 150);
        assert_eq!(next.len(), 1);
        checks.record(next, Ok(vec![Some(completed)]), 151);
        assert!(checks.prepare(&mut rows, 170).is_empty());
        assert_eq!(rows[0].kind, SessionKind::Checking);
        rows[0].lookup = None;
        rows[0].kind = SessionKind::Running;
        assert!(checks.prepare(&mut rows, 190).is_empty());
        assert_eq!(rows[0].kind, SessionKind::Running);
        assert!(checks.answers.is_empty());
    }

    #[test]
    fn incomplete_turn_waits_for_a_quiet_period_and_failures_back_off() {
        let mut checks = Rechecks::default();
        let mut rows = [candidate(1)];
        let keys = checks.prepare(&mut rows, 110);
        checks.record(
            keys,
            Ok(vec![Some(TurnStamp {
                kind: SessionKind::Checking,
                started: 100,
                completed: None,
            })]),
            110,
        );
        assert!(checks.prepare(&mut rows, 130).is_empty());
        rows[0].at = 150;
        assert!(checks.prepare(&mut rows, 151).is_empty());
        for (now, delay) in [(156, 30), (186, 60), (246, 120), (366, 240), (606, 300)] {
            rows[0].at = now - QUIET_SECONDS;
            let keys = checks.prepare(&mut rows, now);
            assert_eq!(keys.len(), 1);
            checks.record(keys, Err(UsageError::RequestFailed), now);
            assert!(checks.prepare(&mut rows, now + delay - 1).is_empty());
        }
        assert!(checks.prepare(&mut rows, 2000).is_empty());
    }

    #[test]
    fn repeated_failures_stop_until_new_evidence_and_wait_for_quiet() {
        let mut checks = Rechecks::default();
        let mut rows = [candidate(1)];
        for now in [110, 140] {
            let keys = checks.prepare(&mut rows, now);
            assert_eq!(keys.len(), 1);
            checks.record(keys, Ok(vec![None]), now);
        }
        for now in 141..=700 {
            assert!(checks.prepare(&mut rows, now).is_empty());
        }
        assert_eq!(rows[0].kind, SessionKind::Checking);
        rows[0].at = 701;
        assert!(checks.prepare(&mut rows, 702).is_empty());
        assert_eq!(checks.prepare(&mut rows, 707).len(), 1);
    }

    #[test]
    fn stalled_candidates_have_bounded_cost_over_the_active_window() {
        let mut checks = Rechecks::default();
        let mut rows: Vec<_> = (0..64).map(candidate).collect();
        let mut attempts = HashMap::new();
        let mut batches = 0;
        for now in (102..=101 + ACTIVE_TTL).step_by(2) {
            let keys = checks.prepare(&mut rows, now);
            if keys.is_empty() {
                continue;
            }
            batches += 1;
            assert!(keys.len() <= MAX_THREADS);
            for key in &keys {
                *attempts.entry(key.clone()).or_insert(0) += 1;
            }
            checks.record(keys, Err(UsageError::RequestFailed), now);
        }
        assert_eq!(attempts.len(), rows.len());
        assert!(attempts.values().all(|&count| count == 2));
        assert_eq!(batches, 2 * rows.len() / MAX_THREADS);
        assert!(rows.iter().all(|row| row.kind == SessionKind::Checking));
    }

    #[test]
    fn unavailable_cli_backs_off_for_all_candidates() {
        for error in [UsageError::UnsupportedCli, UsageError::CliNotFound] {
            let mut checks = Rechecks::default();
            let mut rows: Vec<_> = (0..MAX_THREADS + 1).map(candidate).collect();
            let keys = checks.prepare(&mut rows, 110);
            checks.record(keys, Err(error), 110);
            assert!(checks.prepare(&mut rows, 409).is_empty());
            assert_eq!(checks.prepare(&mut rows, 410).len(), MAX_THREADS);
        }
    }

    #[test]
    fn unchanged_open_turn_stops_polling_until_activity_resumes() {
        let mut checks = Rechecks::default();
        let mut rows = [candidate(1)];
        let stamp = TurnStamp {
            kind: SessionKind::Running,
            started: 100,
            completed: None,
        };
        for now in [110, 140] {
            let keys = checks.prepare(&mut rows, now);
            assert_eq!(keys.len(), 1);
            checks.record(keys, Ok(vec![Some(stamp)]), now);
        }
        assert!(checks.prepare(&mut rows, 500).is_empty());
        assert_eq!(rows[0].kind, SessionKind::Running);
        rows[0].at = 501;
        assert_eq!(checks.prepare(&mut rows, 508).len(), 1);
    }

    #[test]
    fn bounds_batches_and_yields_to_profile_polling() {
        let mut checks = Rechecks::default();
        let mut rows: Vec<_> = (0..6).map(candidate).collect();
        let keys = checks.prepare(&mut rows, 110);
        assert_eq!(keys.len(), 4);
        checks.record(keys, Err(UsageError::RpcOverloaded), 110);
        assert!(checks.prepare(&mut rows, 114).is_empty());
        let keys = checks.prepare(&mut rows, 115);
        checks.record(keys, Ok(vec![None; 4]), 115);
        assert!(checks.prepare(&mut rows, 129).is_empty());
        assert_eq!(checks.prepare(&mut rows, 130).len(), 2);
    }
}
