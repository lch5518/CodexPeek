use super::{
    initialize_session, receive_result, send_request, AppServerUsageProvider, JsonlTransport,
    Operation, OperationCancellation, Request,
};
use crate::{ProfileExecutionContext, SessionKind, UsageError};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const MAX_THREADS: usize = 4;

/// 세션 ID나 본문 없이 최신 턴의 상태와 시각만 전달합니다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TurnStamp {
    /// 관찰용 서버에서 종료를 확정할 수 없는 턴은 확인 중입니다.
    pub(crate) kind: SessionKind,
    /// 턴이 시작된 Unix 초입니다.
    pub(crate) started: i64,
    /// 종료가 확인된 경우에만 제공되는 Unix 초입니다.
    pub(crate) completed: Option<i64>,
}

impl AppServerUsageProvider {
    /// 시스템 프로필에서 최대 네 개의 최신 턴을 한 프로세스로 순차 조회합니다.
    /// 입력 순서를 유지하고, 턴이 없거나 상태와 시각이 맞지 않으면 해당 위치를 비웁니다.
    /// 계정 요청과 경합하면 조회를 양보하며 전체 작업에는 하나의 제한 시간을 적용합니다.
    pub(crate) fn latest_turns(
        &self,
        ids: Vec<String>,
        cancellation: OperationCancellation,
    ) -> Result<Vec<Option<TurnStamp>>, UsageError> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        if ids.len() > MAX_THREADS
            || ids
                .iter()
                .enumerate()
                .any(|(i, id)| !valid_uuid(id) || ids[..i].contains(id))
        {
            return Err(UsageError::RequestFailed);
        }
        self.run_profile_operation(
            &ProfileExecutionContext::system(),
            Operation::LatestTurns,
            LOOKUP_TIMEOUT,
            cancellation,
            move |transport, deadline| {
                // 실제 서버 과부하는 계정 조회와의 짧은 경합보다 길게 백오프합니다.
                read_turns(transport, &ids, deadline).map_err(|error| match error {
                    UsageError::RpcOverloaded => UsageError::RequestFailed,
                    other => other,
                })
            },
        )
    }
}

pub(crate) fn valid_uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, byte)| match i {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LatestTurnParams<'a> {
    thread_id: &'a str,
    limit: u8,
    sort_direction: &'static str,
    items_view: &'static str,
}

#[derive(Deserialize)]
struct TurnPage {
    data: Vec<Turn>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Turn {
    status: Status,
    started_at: Option<i64>,
    completed_at: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Status {
    InProgress,
    Completed,
    Interrupted,
    Failed,
    #[serde(other)]
    Unknown,
}

impl TurnPage {
    /// 별도 프로세스가 읽은 진행 중 턴은 종료 시각 없이 interrupted로 보일 수 있습니다.
    /// 이 경우 실제 중단으로 확정하지 않으며, 모순되거나 미래인 시각은 무시합니다.
    fn stamp(&self, now: i64) -> Option<TurnStamp> {
        let [turn] = self.data.as_slice() else {
            return None;
        };
        let started = turn.started_at?;
        let completed = turn.completed_at;
        let latest = now.saturating_add(60);
        if !(1..=latest).contains(&started)
            || completed.is_some_and(|end| !(started..=latest).contains(&end))
        {
            return None;
        }
        let kind = match (&turn.status, completed) {
            (Status::InProgress, None) => SessionKind::Running,
            (Status::Interrupted, None) => SessionKind::Checking,
            (Status::Interrupted, Some(_)) => SessionKind::Interrupted,
            (Status::Completed, Some(_)) => SessionKind::Completed,
            (Status::Failed, Some(_)) => SessionKind::Failed,
            _ => return None,
        };
        Some(TurnStamp {
            kind,
            started,
            completed,
        })
    }
}

/// 초기화 후 각 세션의 최신 턴 한 건만 요청합니다. 응답 본문과 오류 내용은 보관하지 않습니다.
fn read_turns(
    transport: &mut impl JsonlTransport,
    ids: &[String],
    deadline: Instant,
) -> Result<Vec<Option<TurnStamp>>, UsageError> {
    initialize_session(transport, 1, deadline)?;
    let mut results = Vec::with_capacity(ids.len());
    for (id, thread_id) in (2..).zip(ids) {
        let request = Request {
            id: Some(id),
            method: "thread/turns/list",
            params: LatestTurnParams {
                thread_id,
                limit: 1,
                sort_direction: "desc",
                items_view: "notLoaded",
            },
        };
        send_request(transport, &request, deadline)?;
        let page: TurnPage = match receive_result(transport, id, deadline) {
            Ok(page) => page,
            // 한 세션이 삭제된 경우에도 같은 묶음의 나머지 결과를 유지합니다.
            Err(UsageError::RequestFailed) => {
                results.push(None);
                continue;
            }
            Err(error) => return Err(error),
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| UsageError::RequestFailed)?
            .as_secs() as i64;
        results.push(page.stamp(now));
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::super::ScriptedTransport;
    use super::*;

    const FIRST: &str = "00000000-0000-4000-8000-000000000001";
    const SECOND: &str = "00000000-0000-4000-8000-000000000002";

    #[test]
    fn requests_only_latest_metadata_in_order_and_discards_unrequested_properties() {
        let mut transport = ScriptedTransport::new([
            r#"{"id":1,"result":{}}"#,
            r#"{"id":2,"result":{"data":[{"status":"interrupted","startedAt":123,"completedAt":null,"id":"omit","items":[{"text":"omit"}],"error":{"message":"omit"}}]}}"#,
            r#"{"id":3,"result":{"data":[]}}"#,
        ]);
        let ids = [FIRST.to_owned(), SECOND.to_owned()];
        let results = read_turns(&mut transport, &ids, Instant::now() + LOOKUP_TIMEOUT).unwrap();
        assert_eq!(
            results,
            [
                Some(TurnStamp {
                    kind: SessionKind::Checking,
                    started: 123,
                    completed: None
                }),
                None
            ]
        );
        assert!(!format!("{results:?}").contains("omit"));
        assert_eq!(transport.requests().len(), 4);
        let methods: Vec<_> = transport
            .requests()
            .iter()
            .map(|line| {
                let sent: serde_json::Value = serde_json::from_str(line).unwrap();
                sent["method"].as_str().unwrap().to_owned()
            })
            .collect();
        assert_eq!(
            methods,
            [
                "initialize",
                "initialized",
                "thread/turns/list",
                "thread/turns/list"
            ]
        );
        for (index, id) in ids.iter().enumerate() {
            let sent: serde_json::Value =
                serde_json::from_str(&transport.requests()[index + 2]).unwrap();
            assert_eq!(
                sent,
                serde_json::json!({
                    "id": index + 2, "method": "thread/turns/list",
                    "params": {"threadId":id,"limit":1,"sortDirection":"desc","itemsView":"notLoaded"}
                })
            );
        }
    }

    #[test]
    fn only_consistent_timestamps_and_known_statuses_are_accepted() {
        for (status, start, end, expected) in [
            ("inProgress", 5, None, Some(SessionKind::Running)),
            ("completed", 5, Some(6), Some(SessionKind::Completed)),
            ("failed", 5, Some(5), Some(SessionKind::Failed)),
            ("interrupted", 5, Some(5), Some(SessionKind::Interrupted)),
            ("completed", 5, None, None),
            ("failed", 5, None, None),
            ("inProgress", 5, Some(6), None),
            ("unknown", 5, Some(6), None),
            ("interrupted", 5, Some(4), None),
            ("interrupted", 0, None, None),
            ("completed", 5, Some(71), None),
            ("inProgress", 71, None, None),
        ] {
            let page: TurnPage = serde_json::from_value(serde_json::json!({
                "data":[{"status":status,"startedAt":start,"completedAt":end}]
            }))
            .unwrap();
            assert_eq!(page.stamp(10).map(|stamp| stamp.kind), expected, "{status}");
        }
    }

    #[test]
    fn missing_session_does_not_hide_other_results() {
        let mut transport = ScriptedTransport::new([
            r#"{"id":1,"result":{}}"#,
            r#"{"id":2,"error":{"code":-32602,"message":"omit"}}"#,
            r#"{"id":3,"result":{"data":[{"status":"completed","startedAt":100,"completedAt":105}]}}"#,
        ]);
        let results = read_turns(
            &mut transport,
            &[FIRST.into(), SECOND.into()],
            Instant::now() + LOOKUP_TIMEOUT,
        )
        .unwrap();
        assert_eq!(results[0], None);
        assert_eq!(results[1].unwrap().kind, SessionKind::Completed);
    }

    #[test]
    fn malformed_response_and_unsupported_method_return_safe_errors() {
        for (reply, expected) in [
            (
                r#"{"id":2,"result":{"data":[{"status":"completed","startedAt":"invalid"}]}}"#,
                UsageError::InvalidResponse,
            ),
            (
                r#"{"id":2,"error":{"code":-32601,"message":"omit"}}"#,
                UsageError::UnsupportedCli,
            ),
        ] {
            let mut transport = ScriptedTransport::new([r#"{"id":1,"result":{}}"#, reply]);
            assert_eq!(
                read_turns(
                    &mut transport,
                    &[FIRST.to_owned()],
                    Instant::now() + LOOKUP_TIMEOUT
                ),
                Err(expected)
            );
        }
    }

    #[test]
    fn invalid_cancelled_or_busy_batches_never_launch_a_process() {
        let provider = AppServerUsageProvider::new();
        let token = OperationCancellation::default();
        assert_eq!(provider.latest_turns(vec![], token.clone()), Ok(vec![]));
        for ids in [
            vec![format!("{}z", &FIRST[..35])],
            vec!["../invalid".into()],
            vec![FIRST.into(), FIRST.into()],
            (0..5).map(|n| format!("{}{n}", &FIRST[..35])).collect(),
        ] {
            assert_eq!(
                provider.latest_turns(ids, token.clone()),
                Err(UsageError::RequestFailed)
            );
        }
        let _normal = provider
            .in_flight
            .acquire(Operation::Profile, Instant::now() + LOOKUP_TIMEOUT, &token)
            .unwrap();
        assert_eq!(
            provider
                .clone()
                .latest_turns(vec![FIRST.into()], token.clone()),
            Err(UsageError::RpcOverloaded)
        );
        drop(_normal);
        token.cancel();
        assert_eq!(
            provider.latest_turns(vec![FIRST.into()], token),
            Err(UsageError::RequestFailed)
        );
    }
}
