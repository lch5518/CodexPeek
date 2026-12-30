use std::{
    sync::mpsc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use std::collections::BTreeMap;
#[cfg(test)]
use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use crate::{
    CodexUsage, DailyTokenUsage, ProfileExecutionContext, ResetCredits, UsageError, UsageWindow,
    WindowKind,
};

use super::{
    locator::{locate_cli, RecentCli},
    process::{ChildTransport, FrameReadError, ProcessGuard},
};

mod turns;
pub(crate) use turns::{valid_uuid as valid_thread_id, TurnStamp, MAX_THREADS};

const CLIENT_NAME: &str = "codex_usage_monitor";
const CLIENT_TITLE: &str = "Codex Usage Monitor";
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(30);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const MAX_JSONL_FRAME_BYTES: usize = 256 * 1024;
const MAX_DAILY_TOKEN_USAGE_DAYS: usize = 14;
const CANCELLATION_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// app-server가 제공한 로그인 페이지를 안전하게 여는 콜백입니다.
///
/// 구현은 URL을 다시 검증해야 하며, 실패 시 브라우저 실행 오류를 반환해야 합니다.
pub type LoginPageOpener = Arc<dyn Fn(&str) -> std::io::Result<()> + Send + Sync>;

/// 프로필 계정 작업의 취소 상태를 clone 간에 공유하는 토큰입니다.
///
/// 토큰에는 프로필 식별자나 경로가 저장되지 않으며, 취소 요청 여부만 원자적으로 공유합니다.
#[derive(Clone, Default)]
pub struct OperationCancellation(Arc<AtomicBool>);

impl OperationCancellation {
    /// 이 토큰을 사용하는 진행 중인 작업에 취소를 요청합니다.
    ///
    /// 호출은 블로킹하지 않으며, 작업 측이 상태를 확인하면 해당 app-server 프로세스 트리를
    /// 종료합니다.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    /// 취소 요청이 관찰되었는지 반환합니다.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// 프로필별 사용량 조회와 로그인·로그아웃을 제공하는 객체 안전 인터페이스입니다.
pub trait ProfileAccountProvider: Send + Sync {
    /// 지정한 프로필의 사용량을 조회합니다.
    ///
    /// `allow_auth_refresh`가 참이면 인증 관련 조회 실패 후 한 번만 계정 정보를 갱신합니다.
    /// `cancellation`이 설정되면 자식 프로세스 트리를 종료하고 안전한 오류를 반환합니다.
    fn fetch_profile(
        &self,
        profile: &ProfileExecutionContext,
        allow_auth_refresh: bool,
        cancellation: OperationCancellation,
    ) -> Result<CodexUsage, UsageError>;

    /// 지정한 프로필의 ChatGPT 로그인을 시작하고 완료 여부를 반환합니다.
    ///
    /// `open`은 검증된 로그인 URL을 여는 데 사용하며, 작업은 최대 5분으로 제한됩니다.
    /// 취소 시 진행 중인 app-server 프로세스 트리가 종료됩니다.
    fn login_profile(
        &self,
        profile: &ProfileExecutionContext,
        open: LoginPageOpener,
        cancellation: OperationCancellation,
    ) -> Result<bool, UsageError>;

    /// 지정한 프로필의 Codex 계정 세션을 로그아웃합니다.
    ///
    /// 작업은 30초로 제한되며, 취소나 제한 시간 만료 시 자식 프로세스 트리가 종료됩니다.
    fn logout_profile(
        &self,
        profile: &ProfileExecutionContext,
        cancellation: OperationCancellation,
    ) -> Result<(), UsageError>;
}

/// Codex 사용량을 가져오는 동기식 제공자입니다.
pub trait UsageProvider: Send + Sync {
    /// 현재 Codex 사용량을 조회합니다.
    ///
    /// `allow_auth_refresh`가 참이면 인증 관련 요청 실패 뒤에만 계정 정보를 한 번 갱신할 수 있습니다.
    /// 성공하면 수집 시각을 포함한 사용량을 반환하고, CLI·app-server·응답 형식 문제는 민감한 원인을
    /// 포함하지 않는 `UsageError`로 반환합니다. 구현체는 동시 호출을 안전하게 제한해야 합니다.
    fn fetch(&self, allow_auth_refresh: bool) -> Result<CodexUsage, UsageError>;
}

/// 로컬 Codex app-server RPC를 이용하는 사용량 제공자입니다.
///
/// 제공자는 호출마다 단명 프로세스를 사용하며, 전체 호출은 30초 안에 끝나야 합니다.
#[derive(Clone)]
pub struct AppServerUsageProvider {
    in_flight: Arc<FlightGate>,
    recent_cli: Arc<Mutex<Option<RecentCli>>>,
}

impl std::fmt::Debug for AppServerUsageProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppServerUsageProvider")
            .finish_non_exhaustive()
    }
}

impl AppServerUsageProvider {
    /// 인증 정책을 보관하지 않는 새 제공자를 생성합니다.
    ///
    /// 인증 갱신 여부는 각 `fetch` 호출의 `allow_auth_refresh` 인자로 결정됩니다.
    /// 반환된 제공자는 clone 간에도 공유되는 single-flight 제한으로 동시 RPC를 하나만 허용합니다.
    pub fn new() -> Self {
        Self {
            in_flight: Arc::default(),
            recent_cli: Arc::default(),
        }
    }
}

impl Default for AppServerUsageProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl UsageProvider for AppServerUsageProvider {
    fn fetch(&self, allow_auth_refresh: bool) -> Result<CodexUsage, UsageError> {
        self.fetch_profile(
            &ProfileExecutionContext::system(),
            allow_auth_refresh,
            OperationCancellation::default(),
        )
    }
}

impl ProfileAccountProvider for AppServerUsageProvider {
    fn fetch_profile(
        &self,
        profile: &ProfileExecutionContext,
        allow_auth_refresh: bool,
        cancellation: OperationCancellation,
    ) -> Result<CodexUsage, UsageError> {
        self.run_profile_operation(
            profile,
            Operation::Profile,
            PROVIDER_TIMEOUT,
            cancellation,
            move |transport, deadline| {
                run_jsonl_session_until(transport, allow_auth_refresh, deadline)
            },
        )
    }

    fn login_profile(
        &self,
        profile: &ProfileExecutionContext,
        open: LoginPageOpener,
        cancellation: OperationCancellation,
    ) -> Result<bool, UsageError> {
        self.run_profile_operation(
            profile,
            Operation::Profile,
            LOGIN_TIMEOUT,
            cancellation,
            move |transport, deadline| {
                login_with_chatgpt_until(transport, deadline, move |url| open(url))
            },
        )
    }

    fn logout_profile(
        &self,
        profile: &ProfileExecutionContext,
        cancellation: OperationCancellation,
    ) -> Result<(), UsageError> {
        self.run_profile_operation(
            profile,
            Operation::Profile,
            PROVIDER_TIMEOUT,
            cancellation,
            logout_until,
        )
    }
}

impl AppServerUsageProvider {
    fn run_profile_operation<R, F>(
        &self,
        profile: &ProfileExecutionContext,
        priority: Operation,
        timeout: Duration,
        cancellation: OperationCancellation,
        operation: F,
    ) -> Result<R, UsageError>
    where
        R: Send + 'static,
        F: FnOnce(&mut ProcessJsonlTransport, Instant) -> Result<R, UsageError> + Send + 'static,
    {
        let deadline = Instant::now() + timeout;
        let in_flight_reset = self.in_flight.acquire(priority, deadline, &cancellation)?;
        let cancelled = || {
            cancellation.is_cancelled()
                || (priority == Operation::LatestTurns && self.in_flight.profile_waiting())
        };
        // 일반 계정 요청은 항상 기존 탐색 순서를 따릅니다. 재조회만 직전 결과를 재사용합니다.
        let cached = if priority == Operation::LatestTurns {
            self.recent_cli
                .lock()
                .ok()
                .and_then(|cli| cli.as_ref()?.unchanged(Instant::now()))
        } else {
            None
        };
        let candidate = if let Some(candidate) = cached {
            candidate
        } else {
            let candidate = locate_cli(deadline)?;
            if let Ok(mut recent) = self.recent_cli.lock() {
                *recent = RecentCli::remember(&candidate, Instant::now());
            }
            candidate
        };
        if cancelled() {
            return Err(UsageError::RequestFailed);
        }
        let mut guard = ProcessGuard::start(candidate, deadline, profile)?;
        let transport = guard.take_transport()?;
        let (sender, receiver) = mpsc::sync_channel(1);
        let worker_reset = in_flight_reset.clone();
        thread::spawn(move || {
            let mut transport = ProcessJsonlTransport { transport };
            let result = operation(&mut transport, deadline);
            drop(transport);
            drop(worker_reset);
            let _ = sender.send(result);
        });

        let result = loop {
            if cancelled() {
                guard.terminate_tree();
                break Err(UsageError::RequestFailed);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                guard.terminate_tree();
                break Err(UsageError::RpcTimeout);
            }
            match receiver.recv_timeout(remaining.min(CANCELLATION_POLL_INTERVAL)) {
                Ok(result) => break result,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    guard.terminate_tree();
                    break Err(UsageError::RequestFailed);
                }
            }
        };
        guard.shutdown_until(deadline.min(Instant::now() + Duration::from_millis(250)));
        result
    }
}

#[cfg(test)]
fn run_bounded_operation<F>(deadline: Instant, operation: F) -> Result<CodexUsage, UsageError>
where
    F: FnOnce() -> Result<CodexUsage, UsageError> + Send + 'static,
{
    let (sender, receiver) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let _ = sender.send(operation());
    });
    match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(UsageError::RpcTimeout),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(UsageError::RequestFailed),
    }
}

#[cfg(test)]
fn run_serialized_operation<F>(
    in_flight: Arc<FlightGate>,
    deadline: Instant,
    operation: F,
) -> Result<CodexUsage, UsageError>
where
    F: FnOnce() -> Result<CodexUsage, UsageError> + Send + 'static,
{
    let reset = in_flight.acquire(
        Operation::Profile,
        deadline,
        &OperationCancellation::default(),
    )?;
    run_bounded_operation(deadline, move || {
        let _reset = reset;
        operation()
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Profile,
    LatestTurns,
}

#[derive(Debug, Default)]
struct FlightState {
    active: Option<Operation>,
    profile_waiting: bool,
}

#[derive(Debug, Default)]
struct FlightGate {
    state: Mutex<FlightState>,
    released: Condvar,
}

impl FlightGate {
    /// 계정 요청 한 건만 진행 중인 세션 조회에 취소를 요청하고 종료를 기다립니다.
    /// 그 외 경합은 즉시 거절하며 대기 시간도 호출의 전체 제한 시간에 포함합니다.
    fn acquire(
        self: &Arc<Self>,
        operation: Operation,
        deadline: Instant,
        cancellation: &OperationCancellation,
    ) -> Result<Arc<InFlightReset>, UsageError> {
        let mut state = self.state.lock().map_err(|_| UsageError::RequestFailed)?;
        if cancellation.is_cancelled() {
            return Err(UsageError::RequestFailed);
        }
        if state.profile_waiting
            || state.active == Some(Operation::Profile)
            || (operation == Operation::LatestTurns && state.active.is_some())
        {
            return Err(UsageError::RpcOverloaded);
        }
        while state.active.is_some() {
            state.profile_waiting = true;
            let remaining = deadline.saturating_duration_since(Instant::now());
            (state, _) = self
                .released
                .wait_timeout(state, remaining.min(CANCELLATION_POLL_INTERVAL))
                .map_err(|_| UsageError::RequestFailed)?;
            state.profile_waiting = false;
            if cancellation.is_cancelled() {
                return Err(UsageError::RequestFailed);
            }
            check_deadline(deadline)?;
        }
        state.active = Some(operation);
        Ok(Arc::new(InFlightReset(Arc::clone(self))))
    }

    fn profile_waiting(&self) -> bool {
        self.state
            .lock()
            .map_or(true, |state| state.profile_waiting)
    }
}

/// 작업 스레드와 자식 프로세스 관리자가 모두 종료했을 때 다음 RPC를 허용합니다.
struct InFlightReset(Arc<FlightGate>);

impl Drop for InFlightReset {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.state.lock() {
            state.active = None;
            self.0.released.notify_one();
        }
    }
}

trait JsonlTransport {
    fn write_line(&mut self, line: &str) -> Result<(), TransportError>;
    fn read_line(&mut self) -> Result<Option<String>, TransportError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransportError {
    Failed,
    Invalid,
}

struct ProcessJsonlTransport {
    transport: ChildTransport,
}

impl JsonlTransport for ProcessJsonlTransport {
    fn write_line(&mut self, line: &str) -> Result<(), TransportError> {
        self.transport
            .write_line(line)
            .map_err(|_| TransportError::Failed)
    }

    fn read_line(&mut self) -> Result<Option<String>, TransportError> {
        self.transport.read_line().map_err(|error| match error {
            FrameReadError::Io => TransportError::Failed,
            FrameReadError::Invalid => TransportError::Invalid,
        })
    }
}

#[derive(Serialize)]
struct Request<'a, P: Serialize> {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
    method: &'a str,
    params: P,
}

#[derive(Serialize)]
struct NoParamsRequest<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
    method: &'a str,
}

#[derive(Deserialize)]
struct ResponseHeader {
    id: Option<u64>,
    error: Option<RpcError>,
}

#[derive(Deserialize)]
struct RpcError {
    code: i64,
}

#[derive(Deserialize)]
struct ResultEnvelope<T> {
    result: T,
}

#[derive(Deserialize)]
struct AccountResult {
    account: Option<AccountDto>,
}

#[derive(Deserialize)]
struct AccountDto {
    #[serde(rename = "type")]
    account_type: String,
    email: Option<String>,
}

#[derive(Deserialize)]
struct RateLimitsResult {
    #[serde(rename = "rateLimits")]
    rate_limits: RateLimitDto,
    /// 사용량 제한 초기화 리셋권 정보입니다. 구버전 CLI는 이 필드를 제공하지 않을 수 있습니다.
    #[serde(rename = "rateLimitResetCredits", default)]
    reset_credits: Option<ResetCreditsDto>,
}

#[derive(Deserialize)]
struct RateLimitDto {
    primary: Option<UsageWindowDto>,
    secondary: Option<UsageWindowDto>,
}

/// 리셋권 응답의 최상위 구조입니다.
#[derive(Deserialize)]
struct ResetCreditsDto {
    /// 사용 가능한 리셋권 개수입니다.
    #[serde(rename = "availableCount", default)]
    available_count: u32,
    /// 개별 리셋권 목록입니다. 만료 시각 확인에만 사용합니다.
    #[serde(default)]
    credits: Option<Vec<CreditDto>>,
}

/// 단일 리셋권 항목입니다. 표시에 필요한 만료 시각만 추출합니다.
#[derive(Deserialize)]
struct CreditDto {
    /// UNIX epoch 초 또는 RFC 3339 UTC 문자열로 전달되는 만료 시각입니다.
    #[serde(rename = "expiresAt")]
    expires_at: Option<ResetCreditExpiryDto>,
}

#[derive(Deserialize)]
struct TokenUsageResult {
    #[serde(rename = "dailyUsageBuckets", default)]
    daily_usage_buckets: Option<Vec<TokenUsageBucketDto>>,
}

#[derive(Deserialize)]
struct TokenUsageBucketDto {
    #[serde(rename = "startDate")]
    start_date: String,
    tokens: i64,
}

/// app-server 버전별 리셋권 만료 시각 표현입니다.
///
/// 숫자 Unix 초와 RFC 3339 UTC 문자열만 보관하며, 다른 JSON 형식은 응답 전체를 안전하게
/// 거절합니다.
#[derive(Deserialize)]
#[serde(untagged)]
enum ResetCreditExpiryDto {
    UnixSeconds(i64),
    Rfc3339Utc(String),
}

#[derive(Deserialize)]
struct UsageWindowDto {
    #[serde(rename = "usedPercent")]
    used_percent: f64,
    #[serde(rename = "windowDurationMins")]
    window_duration_mins: Option<u64>,
    #[serde(rename = "resetsAt")]
    resets_at: Option<i64>,
}

#[cfg(test)]
fn run_jsonl_session<T: JsonlTransport>(
    transport: &mut T,
    allow_auth_refresh: bool,
    timeout: Duration,
) -> Result<CodexUsage, UsageError> {
    run_jsonl_session_until(transport, allow_auth_refresh, Instant::now() + timeout)
}

fn run_jsonl_session_until<T: JsonlTransport>(
    transport: &mut T,
    allow_auth_refresh: bool,
    deadline: Instant,
) -> Result<CodexUsage, UsageError> {
    let mut next_id = 1;
    initialize_session(transport, next_id, deadline)?;
    next_id += 1;
    let mut account =
        read_account(transport, next_id, false, deadline)?.ok_or(UsageError::NotLoggedIn)?;

    next_id += 1;
    let usage = match read_rate_limits(transport, next_id, deadline) {
        Ok(usage) => usage,
        Err(UsageError::RequestFailed) if allow_auth_refresh => {
            next_id += 1;
            account = read_account(transport, next_id, true, deadline)?
                .ok_or(UsageError::AuthenticationExpired)?;
            next_id += 1;
            read_rate_limits(transport, next_id, deadline)?
        }
        Err(error) => return Err(error),
    };
    next_id += 1;
    let daily_token_usage =
        read_daily_token_usage(transport, next_id, deadline).unwrap_or_default();
    Ok(CodexUsage {
        account_email: if account.account_type == "chatgpt" {
            account.email.and_then(crate::AccountEmail::new)
        } else {
            None
        },
        daily_token_usage,
        ..usage
    })
}

fn initialize_session<T: JsonlTransport>(
    transport: &mut T,
    id: u64,
    deadline: Instant,
) -> Result<(), UsageError> {
    let initialize = Request {
        id: Some(id),
        method: "initialize",
        params: InitializeParams {
            client_info: ClientInfo {
                name: CLIENT_NAME,
                title: CLIENT_TITLE,
                version: env!("CARGO_PKG_VERSION"),
            },
        },
    };
    send_request(transport, &initialize, deadline)?;
    receive_result::<_, serde::de::IgnoredAny>(transport, id, deadline)?;
    send_notification(transport, "initialized", EmptyParams {}, deadline)?;
    Ok(())
}

#[derive(Serialize)]
struct ClientInfo<'a> {
    name: &'a str,
    title: &'a str,
    version: &'a str,
}

#[derive(Serialize)]
struct InitializeParams<'a> {
    #[serde(rename = "clientInfo")]
    client_info: ClientInfo<'a>,
}

#[derive(Serialize)]
struct EmptyParams {}

#[derive(Serialize)]
struct AccountParams {
    #[serde(rename = "refreshToken")]
    refresh_token: bool,
}

#[derive(Serialize)]
struct ChatGptLoginParams {
    #[serde(rename = "type")]
    login_type: &'static str,
}

#[derive(Deserialize)]
struct ChatGptLoginResult {
    #[serde(rename = "type")]
    login_type: String,
    #[serde(rename = "loginId")]
    login_id: String,
    #[serde(rename = "authUrl")]
    auth_url: String,
}

#[derive(Deserialize)]
struct LoginCompletedNotification {
    method: String,
    params: LoginCompletedParams,
}

#[derive(Deserialize)]
struct LoginCompletedParams {
    #[serde(rename = "loginId")]
    login_id: String,
    success: bool,
}

fn login_with_chatgpt_until<T: JsonlTransport, F>(
    transport: &mut T,
    deadline: Instant,
    open_browser: F,
) -> Result<bool, UsageError>
where
    F: FnOnce(&str) -> std::io::Result<()>,
{
    let mut next_id = 1;
    initialize_session(transport, next_id, deadline)?;
    next_id += 1;
    send_request(
        transport,
        &Request {
            id: Some(next_id),
            method: "account/login/start",
            params: ChatGptLoginParams {
                login_type: "chatgpt",
            },
        },
        deadline,
    )?;
    let login = receive_result::<_, ChatGptLoginResult>(transport, next_id, deadline)?;
    if login.login_type != "chatgpt" || login.login_id.is_empty() || login.auth_url.is_empty() {
        return Err(UsageError::InvalidResponse);
    }
    open_browser(&login.auth_url).map_err(|_| UsageError::RequestFailed)?;
    wait_for_login_completion(transport, &login.login_id, deadline)
}

fn logout_until<T: JsonlTransport>(transport: &mut T, deadline: Instant) -> Result<(), UsageError> {
    initialize_session(transport, 1, deadline)?;
    send_request(
        transport,
        &Request {
            id: Some(2),
            method: "account/logout",
            params: EmptyParams {},
        },
        deadline,
    )?;
    receive_result::<_, serde::de::IgnoredAny>(transport, 2, deadline).map(|_| ())
}

fn wait_for_login_completion<T: JsonlTransport>(
    transport: &mut T,
    login_id: &str,
    deadline: Instant,
) -> Result<bool, UsageError> {
    loop {
        check_deadline(deadline)?;
        let Some(line) = transport.read_line().map_err(map_transport_error)? else {
            return Err(UsageError::InvalidResponse);
        };
        if line.len() >= MAX_JSONL_FRAME_BYTES {
            return Err(UsageError::InvalidResponse);
        }
        let Ok(notification) = serde_json::from_str::<LoginCompletedNotification>(&line) else {
            continue;
        };
        if notification.method == "account/login/completed"
            && notification.params.login_id == login_id
        {
            return Ok(notification.params.success);
        }
    }
}

fn read_account<T: JsonlTransport>(
    transport: &mut T,
    id: u64,
    refresh_token: bool,
    deadline: Instant,
) -> Result<Option<AccountDto>, UsageError> {
    send_request(
        transport,
        &Request {
            id: Some(id),
            method: "account/read",
            params: AccountParams { refresh_token },
        },
        deadline,
    )?;
    let account = receive_result::<_, AccountResult>(transport, id, deadline)?.account;
    match account {
        None => Ok(None),
        Some(account) if account.account_type.is_empty() => Err(UsageError::InvalidResponse),
        Some(account) => Ok(Some(account)),
    }
}

fn read_rate_limits<T: JsonlTransport>(
    transport: &mut T,
    id: u64,
    deadline: Instant,
) -> Result<CodexUsage, UsageError> {
    send_request(
        transport,
        &NoParamsRequest {
            id: Some(id),
            method: "account/rateLimits/read",
        },
        deadline,
    )?;
    let RateLimitsResult {
        rate_limits: dto,
        reset_credits,
    } = receive_result::<_, RateLimitsResult>(transport, id, deadline)?;
    let primary = dto
        .primary
        .map(|window| into_usage_window(window, WindowKind::Primary))
        .transpose()?;
    let secondary = dto
        .secondary
        .map(|window| into_usage_window(window, WindowKind::Secondary))
        .transpose()?;
    if primary.is_none() && secondary.is_none() {
        return Err(UsageError::RateLimitUnavailable);
    }
    Ok(CodexUsage {
        primary,
        account_email: None,
        secondary,
        reset_credits: reset_credits.and_then(into_reset_credits),
        fetched_at: SystemTime::now(),
        daily_token_usage: Vec::new(),
    })
}

fn read_daily_token_usage<T: JsonlTransport>(
    transport: &mut T,
    id: u64,
    deadline: Instant,
) -> Result<Vec<DailyTokenUsage>, UsageError> {
    send_request(
        transport,
        &NoParamsRequest {
            id: Some(id),
            method: "account/usage/read",
        },
        deadline,
    )?;
    let result = receive_result::<_, TokenUsageResult>(transport, id, deadline)?;
    Ok(normalize_daily_token_usage(
        result.daily_usage_buckets.unwrap_or_default(),
    ))
}

fn normalize_daily_token_usage(buckets: Vec<TokenUsageBucketDto>) -> Vec<DailyTokenUsage> {
    let mut by_date: BTreeMap<String, u64> = BTreeMap::new();
    for bucket in buckets {
        if bucket.start_date.is_empty()
            || bucket.start_date.len() > 64
            || bucket.start_date.chars().any(char::is_control)
            || bucket.tokens < 0
        {
            continue;
        }
        let tokens = u64::try_from(bucket.tokens).unwrap_or_default();
        by_date
            .entry(bucket.start_date)
            .and_modify(|total| *total = total.saturating_add(tokens))
            .or_insert(tokens);
    }
    let mut recent = by_date
        .into_iter()
        .rev()
        .take(MAX_DAILY_TOKEN_USAGE_DAYS)
        .collect::<Vec<_>>();
    recent.reverse();
    recent
        .into_iter()
        .map(|(start_date, tokens)| DailyTokenUsage::new(start_date, tokens))
        .collect()
}

fn into_usage_window(dto: UsageWindowDto, kind: WindowKind) -> Result<UsageWindow, UsageError> {
    let resets_at = dto
        .resets_at
        .filter(|seconds| *seconds >= 0)
        .and_then(|seconds| UNIX_EPOCH.checked_add(Duration::from_secs(seconds as u64)));
    UsageWindow::new(kind, dto.used_percent, dto.window_duration_mins, resets_at)
}

/// DTO 리셋권 정보를 도메인 모델로 변환합니다.
///
/// 서버가 리셋권 필드를 제공하면 개수가 0이어도 보존합니다. 만료 시각은 보유 리셋권 중 가장 빠른
/// 시각 하나만 보존하며, 음수이거나 변환할 수 없는 값은 무시합니다.
fn into_reset_credits(dto: ResetCreditsDto) -> Option<ResetCredits> {
    let nearest_expiry = dto
        .credits
        .unwrap_or_default()
        .into_iter()
        .filter_map(|credit| credit.expires_at)
        .filter_map(reset_credit_expiry_time)
        .min();
    Some(ResetCredits {
        available_count: dto.available_count,
        nearest_expiry,
    })
}

/// 리셋권 만료 시각을 `SystemTime`으로 변환합니다.
///
/// 숫자 Unix 초와 `YYYY-MM-DDTHH:MM:SS[.fraction]Z` 형식만 허용합니다. 잘못된 날짜, UTC가
/// 아닌 오프셋, Unix epoch 이전 값은 표시하지 않기 위해 `None`으로 처리합니다.
fn reset_credit_expiry_time(value: ResetCreditExpiryDto) -> Option<SystemTime> {
    match value {
        ResetCreditExpiryDto::UnixSeconds(seconds) if seconds >= 0 => {
            UNIX_EPOCH.checked_add(Duration::from_secs(seconds as u64))
        }
        ResetCreditExpiryDto::Rfc3339Utc(value) => parse_rfc3339_utc_seconds(&value)
            .and_then(|seconds| UNIX_EPOCH.checked_add(Duration::from_secs(seconds))),
        ResetCreditExpiryDto::UnixSeconds(_) => None,
    }
}

/// RFC 3339 UTC 시각을 Unix epoch 초로 변환합니다.
///
/// 리셋권 만료 시각에 사용하는 고정 UTC 형식만 처리하며, 시간대 오프셋·윤년 오류·범위를 벗어난
/// 달력 값은 `None`으로 반환합니다.
fn parse_rfc3339_utc_seconds(value: &str) -> Option<u64> {
    let (date, time) = value.strip_suffix('Z')?.split_once('T')?;
    let mut date = date.split('-');
    let year = date.next()?.parse::<i64>().ok()?;
    let month = date.next()?.parse::<u32>().ok()?;
    let day = date.next()?.parse::<u32>().ok()?;
    if date.next().is_some() || !(1970..=9_999).contains(&year) || !(1..=12).contains(&month) {
        return None;
    }
    let mut time = time.split(':');
    let hour = time.next()?.parse::<u64>().ok()?;
    let minute = time.next()?.parse::<u64>().ok()?;
    let second = time.next()?.split('.').next()?.parse::<u64>().ok()?;
    if time.next().is_some()
        || hour >= 24
        || minute >= 60
        || second >= 60
        || day == 0
        || day > days_in_month(year, month)
    {
        return None;
    }

    let days = (1970..year)
        .try_fold(0_u64, |total, current| {
            total.checked_add(days_in_year(current))
        })?
        .checked_add((1..month).try_fold(0_u64, |total, current| {
            total.checked_add(u64::from(days_in_month(year, current)))
        })?)?
        .checked_add(u64::from(day - 1))?;
    days.checked_mul(24)?
        .checked_add(hour)?
        .checked_mul(60)?
        .checked_add(minute)?
        .checked_mul(60)?
        .checked_add(second)
}

/// 지정 연도의 일수를 반환합니다.
fn days_in_year(year: i64) -> u64 {
    if is_leap_year(year) {
        366
    } else {
        365
    }
}

/// 지정한 연도와 월의 일수를 반환합니다.
fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// 그레고리력 윤년 여부를 반환합니다.
fn is_leap_year(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn send_request<T: JsonlTransport, P: Serialize>(
    transport: &mut T,
    request: &P,
    deadline: Instant,
) -> Result<(), UsageError> {
    check_deadline(deadline)?;
    let request = serde_json::to_string(request).map_err(|_| UsageError::RequestFailed)?;
    transport.write_line(&request).map_err(map_transport_error)
}

fn send_notification<T: JsonlTransport, P: Serialize>(
    transport: &mut T,
    method: &str,
    params: P,
    deadline: Instant,
) -> Result<(), UsageError> {
    send_request(
        transport,
        &Request {
            id: None,
            method,
            params,
        },
        deadline,
    )
}

fn receive_result<T: JsonlTransport, R: for<'de> Deserialize<'de>>(
    transport: &mut T,
    expected_id: u64,
    deadline: Instant,
) -> Result<R, UsageError> {
    loop {
        check_deadline(deadline)?;
        let Some(line) = transport.read_line().map_err(map_transport_error)? else {
            return Err(UsageError::InvalidResponse);
        };
        if line.len() >= MAX_JSONL_FRAME_BYTES {
            return Err(UsageError::InvalidResponse);
        }
        check_deadline(deadline)?;
        let header: ResponseHeader =
            serde_json::from_str(&line).map_err(|_| UsageError::InvalidResponse)?;
        if header.id != Some(expected_id) {
            continue;
        }
        if let Some(error) = header.error {
            return Err(map_rpc_error(error.code));
        }
        return serde_json::from_str::<ResultEnvelope<R>>(&line)
            .map(|response| response.result)
            .map_err(|_| UsageError::InvalidResponse);
    }
}

fn check_deadline(deadline: Instant) -> Result<(), UsageError> {
    if Instant::now() >= deadline {
        Err(UsageError::RpcTimeout)
    } else {
        Ok(())
    }
}

fn map_transport_error(error: TransportError) -> UsageError {
    match error {
        TransportError::Failed => UsageError::RequestFailed,
        TransportError::Invalid => UsageError::InvalidResponse,
    }
}

fn map_rpc_error(code: i64) -> UsageError {
    match code {
        -32601 => UsageError::UnsupportedCli,
        -32001 => UsageError::RpcOverloaded,
        _ => UsageError::RequestFailed,
    }
}

#[cfg(test)]
struct ScriptedTransport {
    responses: VecDeque<Result<String, TransportError>>,
    requests: Vec<String>,
}

#[cfg(test)]
impl ScriptedTransport {
    fn new<const N: usize>(responses: [&str; N]) -> Self {
        Self {
            responses: responses
                .into_iter()
                .map(|line| Ok(line.to_owned()))
                .collect(),
            requests: Vec::new(),
        }
    }

    fn ready_and_logged_in(rate_limits: &str) -> Self {
        Self::new([
            r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
            r#"{"jsonrpc":"2.0","id":2,"result":{"account":{"type":"chatgpt"}}}"#,
            &format!(r#"{{"jsonrpc":"2.0","id":3,"result":{{"rateLimits":{rate_limits}}}}}"#),
        ])
    }

    fn requests(&self) -> &[String] {
        &self.requests
    }
}

#[cfg(test)]
impl JsonlTransport for ScriptedTransport {
    fn write_line(&mut self, line: &str) -> Result<(), TransportError> {
        self.requests.push(line.to_owned());
        Ok(())
    }

    fn read_line(&mut self) -> Result<Option<String>, TransportError> {
        self.responses.pop_front().transpose()
    }
}

#[cfg(test)]
struct DelayedRateLimitTransport {
    responses: VecDeque<String>,
    reads: usize,
}

#[cfg(test)]
impl DelayedRateLimitTransport {
    fn new() -> Self {
        Self {
            responses: [
                r#"{"id":1,"result":{}}"#,
                r#"{"id":2,"result":{"account":{"type":"chatgpt"}}}"#,
                r#"{"id":3,"result":{"rateLimits":{"primary":{"usedPercent":1.0,"windowDurationMins":60,"resetsAt":1},"secondary":null}}}"#,
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            reads: 0,
        }
    }
}

#[cfg(test)]
impl JsonlTransport for DelayedRateLimitTransport {
    fn write_line(&mut self, _line: &str) -> Result<(), TransportError> {
        Ok(())
    }

    fn read_line(&mut self) -> Result<Option<String>, TransportError> {
        self.reads += 1;
        if self.reads == 3 {
            thread::sleep(Duration::from_millis(10));
        }
        Ok(self.responses.pop_front())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::Arc,
        thread,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    use super::{
        login_with_chatgpt_until, logout_until, run_bounded_operation, run_jsonl_session,
        run_serialized_operation, DelayedRateLimitTransport, ScriptedTransport,
        MAX_JSONL_FRAME_BYTES,
    };
    use crate::{CodexUsage, ResetCredits, UsageError};

    const INITIALIZE_REQUEST: &str = concat!(
        r#"{"id":1,"method":"initialize","params":{"clientInfo":{"name":"codex_usage_monitor","title":"Codex Usage Monitor","version":""#,
        env!("CARGO_PKG_VERSION"),
        r#""}}}"#
    );

    #[test]
    fn logout_initializes_then_sends_account_logout() {
        let mut transport = ScriptedTransport::new([
            r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
            r#"{"jsonrpc":"2.0","id":2,"result":{}}"#,
        ]);

        logout_until(&mut transport, Instant::now() + Duration::from_secs(1)).unwrap();

        assert_eq!(
            transport.requests()[2],
            r#"{"id":2,"method":"account/logout","params":{}}"#
        );
    }

    #[test]
    fn operation_cancellation_is_clone_shared() {
        let cancellation = super::OperationCancellation::default();
        let observer = cancellation.clone();

        cancellation.cancel();

        assert!(observer.is_cancelled());
    }

    #[test]
    fn profile_request_preempts_lookup_and_waits_for_both_owners_to_release() {
        use super::{FlightGate, Operation, OperationCancellation};
        let gate = Arc::new(FlightGate::default());
        let deadline = Instant::now() + Duration::from_secs(3);
        let token = OperationCancellation::default();
        let owner = gate
            .acquire(Operation::LatestTurns, deadline, &token)
            .unwrap();
        let worker = owner.clone();
        thread::scope(|scope| {
            let profile = scope.spawn(|| gate.acquire(Operation::Profile, deadline, &token));
            while !gate.profile_waiting() {
                assert!(Instant::now() < deadline);
                thread::yield_now();
            }
            drop(owner);
            assert!(gate.profile_waiting());
            assert!(!token.is_cancelled());
            assert!(matches!(
                gate.acquire(Operation::LatestTurns, deadline, &token),
                Err(UsageError::RpcOverloaded)
            ));
            drop(worker);
            let _active = profile.join().unwrap().unwrap();
            assert!(!gate.profile_waiting());
            assert!(matches!(
                gate.acquire(Operation::Profile, deadline, &token),
                Err(UsageError::RpcOverloaded)
            ));
        });
        assert!(gate
            .acquire(Operation::LatestTurns, deadline, &token)
            .is_ok());
    }

    #[test]
    fn pre_cancelled_profile_operation_releases_the_single_flight_gate() {
        let provider = super::AppServerUsageProvider::new();
        let provider: &dyn super::ProfileAccountProvider = &provider;
        let profile = crate::ProfileExecutionContext::system();

        for _ in 0..2 {
            let cancellation = super::OperationCancellation::default();
            cancellation.cancel();
            assert_eq!(
                provider.fetch_profile(&profile, false, cancellation),
                Err(UsageError::RequestFailed)
            );
        }
    }

    #[test]
    fn session_keeps_only_a_valid_chatgpt_email_and_redacts_debug_output() {
        for (account, expected) in [
            (
                r#"{"type":"chatgpt","email":"work@example.invalid","id":"never retain","accessToken":"never retain"}"#,
                Some("work@example.invalid"),
            ),
            (r#"{"type":"chatgpt"}"#, None),
            (r#"{"type":"chatgpt","email":null}"#, None),
            (r#"{"type":"chatgpt","email":"not an email"}"#, None),
            (r#"{"type":"chatgpt","email":"a@example.invalid\n"}"#, None),
            (r#"{"type":"apiKey","email":"work@example.invalid"}"#, None),
        ] {
            let response = format!(r#"{{"id":2,"result":{{"account":{account}}}}}"#);
            let mut transport = ScriptedTransport::new([
                r#"{"id":1,"result":{}}"#,
                &response,
                r#"{"id":3,"result":{"rateLimits":{"primary":{"usedPercent":25},"secondary":null}}}"#,
            ]);
            let usage = run_jsonl_session(&mut transport, false, Duration::from_secs(1)).unwrap();
            assert_eq!(
                usage
                    .account_email
                    .as_ref()
                    .map(crate::AccountEmail::as_str),
                expected
            );
            assert!(!format!("{usage:?}").contains("example.invalid"));
            assert!(!format!("{usage:?}").contains("never retain"));
        }
    }

    #[test]
    fn session_ignores_sensitive_extra_fields_and_interleaved_notifications() {
        let mut transport = ScriptedTransport::new([
            r#"{"jsonrpc":"2.0","id":1,"result":{"serverInfo":{"name":"codex"},"accessToken":"never retain"}}"#,
            r#"{"jsonrpc":"2.0","method":"codex/event","params":{"refreshToken":"never retain"}}"#,
            r#"{"jsonrpc":"2.0","id":2,"result":{"account":{"type":"chatgpt","email":"never retain","id":"never retain"}}}"#,
            r#"{"jsonrpc":"2.0","id":3,"result":{"rateLimits":{"primary":{"usedPercent":125.5,"windowDurationMins":300,"resetsAt":1700000000,"accessToken":"never retain"},"secondary":{"usedPercent":25.0,"windowDurationMins":10080,"resetsAt":1700003600,"refreshToken":"never retain"}}}}"#,
            r#"{"jsonrpc":"2.0","id":4,"result":{"summary":{},"dailyUsageBuckets":[{"startDate":"2026-08-18","tokens":12345,"accessToken":"never retain"}]}}"#,
        ]);

        let usage = run_jsonl_session(&mut transport, false, Duration::from_secs(1)).unwrap();

        assert_eq!(usage.primary.unwrap().used_percent, 125.5);
        assert_eq!(usage.secondary.unwrap().window_duration_mins, Some(10_080));
        assert!(
            usage
                .fetched_at
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs()
                > 0
        );
        assert_eq!(
            transport.requests(),
            [
                INITIALIZE_REQUEST,
                r#"{"method":"initialized","params":{}}"#,
                r#"{"id":2,"method":"account/read","params":{"refreshToken":false}}"#,
                r#"{"id":3,"method":"account/rateLimits/read"}"#,
                r#"{"id":4,"method":"account/usage/read"}"#,
            ]
        );
    }

    #[test]
    fn session_parses_daily_token_buckets_and_keeps_the_latest_fourteen_days() {
        let mut buckets = String::new();
        for day in 1..=16 {
            if day > 1 {
                buckets.push(',');
            }
            buckets.push_str(&format!(
                r#"{{"startDate":"2026-08-{day:02}","tokens":{day}}}"#
            ));
        }
        let token_response = format!(
            r#"{{"id":4,"result":{{"summary":{{}},"dailyUsageBuckets":[{}]}}}}"#,
            buckets
        );
        let mut transport = ScriptedTransport::new([
            r#"{"id":1,"result":{}}"#,
            r#"{"id":2,"result":{"account":{"type":"chatgpt"}}}"#,
            r#"{"id":3,"result":{"rateLimits":{"primary":{"usedPercent":1.0,"windowDurationMins":60,"resetsAt":1},"secondary":null}}}"#,
            token_response.as_str(),
        ]);

        let usage = run_jsonl_session(&mut transport, false, Duration::from_secs(1)).unwrap();

        assert_eq!(usage.daily_token_usage.len(), 14);
        assert_eq!(usage.daily_token_usage[0].start_date, "2026-08-03");
        assert_eq!(usage.daily_token_usage[0].tokens, 3);
        assert_eq!(usage.daily_token_usage[13].start_date, "2026-08-16");
        assert_eq!(usage.daily_token_usage[13].tokens, 16);
    }

    #[test]
    fn daily_token_normalization_merges_duplicates_and_discards_invalid_buckets() {
        let daily = super::normalize_daily_token_usage(vec![
            super::TokenUsageBucketDto {
                start_date: "2026-08-18".to_owned(),
                tokens: 10,
            },
            super::TokenUsageBucketDto {
                start_date: "2026-08-18".to_owned(),
                tokens: 5,
            },
            super::TokenUsageBucketDto {
                start_date: "2026-08-17".to_owned(),
                tokens: -1,
            },
            super::TokenUsageBucketDto {
                start_date: "2026-08-16\n".to_owned(),
                tokens: 99,
            },
        ]);

        assert_eq!(daily.len(), 1);
        assert_eq!(daily[0].start_date, "2026-08-18");
        assert_eq!(daily[0].tokens, 15);
    }

    #[test]
    fn session_accepts_primary_or_secondary_alone_and_rejects_both_null() {
        let mut primary_only = ScriptedTransport::ready_and_logged_in(
            r#"{"primary":{"usedPercent":1.0,"windowDurationMins":60,"resetsAt":1},"secondary":null}"#,
        );
        let usage = run_jsonl_session(&mut primary_only, false, Duration::from_secs(1)).unwrap();
        assert!(usage.primary.is_some());
        assert!(usage.secondary.is_none());

        let mut secondary_only = ScriptedTransport::ready_and_logged_in(
            r#"{"primary":null,"secondary":{"usedPercent":2.0,"windowDurationMins":120,"resetsAt":2}}"#,
        );
        let usage = run_jsonl_session(&mut secondary_only, false, Duration::from_secs(1)).unwrap();
        assert!(usage.primary.is_none());
        assert!(usage.secondary.is_some());

        let mut neither =
            ScriptedTransport::ready_and_logged_in(r#"{"primary":null,"secondary":null}"#);
        assert_eq!(
            run_jsonl_session(&mut neither, false, Duration::from_secs(1)),
            Err(UsageError::RateLimitUnavailable)
        );
    }

    #[test]
    fn session_rejects_invalid_percent_but_preserves_window_on_invalid_timestamp() {
        let mut invalid_percent = ScriptedTransport::ready_and_logged_in(
            r#"{"primary":{"usedPercent":-1.0,"windowDurationMins":60,"resetsAt":1},"secondary":null}"#,
        );
        assert_eq!(
            run_jsonl_session(&mut invalid_percent, false, Duration::from_secs(1)),
            Err(UsageError::InvalidResponse)
        );

        let mut invalid_timestamp = ScriptedTransport::ready_and_logged_in(
            r#"{"primary":{"usedPercent":1.0,"windowDurationMins":60,"resetsAt":-1},"secondary":null}"#,
        );
        let usage =
            run_jsonl_session(&mut invalid_timestamp, false, Duration::from_secs(1)).unwrap();
        assert_eq!(usage.primary.unwrap().resets_at, None);
    }

    #[test]
    fn session_maps_malformed_json_eof_login_and_rpc_errors() {
        let mut malformed = ScriptedTransport::new(["not json"]);
        assert_eq!(
            run_jsonl_session(&mut malformed, false, Duration::from_secs(1)),
            Err(UsageError::InvalidResponse)
        );

        let mut eof = ScriptedTransport::new([] as [&str; 0]);
        assert_eq!(
            run_jsonl_session(&mut eof, false, Duration::from_secs(1)),
            Err(UsageError::InvalidResponse)
        );

        let mut missing_login = ScriptedTransport::new([
            r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
            r#"{"jsonrpc":"2.0","id":2,"result":{"account":null}}"#,
        ]);
        assert_eq!(
            run_jsonl_session(&mut missing_login, false, Duration::from_secs(1)),
            Err(UsageError::NotLoggedIn)
        );

        let mut method_missing =
            ScriptedTransport::new([r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601}}"#]);
        assert_eq!(
            run_jsonl_session(&mut method_missing, false, Duration::from_secs(1)),
            Err(UsageError::UnsupportedCli)
        );

        let mut overloaded =
            ScriptedTransport::new([r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32001}}"#]);
        assert_eq!(
            run_jsonl_session(&mut overloaded, false, Duration::from_secs(1)),
            Err(UsageError::RpcOverloaded)
        );
    }

    #[test]
    fn session_rejects_an_account_without_a_string_type_before_rate_limit_call() {
        let mut transport = ScriptedTransport::new([
            r#"{"id":1,"result":{}}"#,
            r#"{"id":2,"result":{"account":{"type":42}}}"#,
        ]);

        assert_eq!(
            run_jsonl_session(&mut transport, false, Duration::from_secs(1)),
            Err(UsageError::InvalidResponse)
        );
        assert_eq!(
            transport.requests(),
            [
                INITIALIZE_REQUEST,
                r#"{"method":"initialized","params":{}}"#,
                r#"{"id":2,"method":"account/read","params":{"refreshToken":false}}"#,
            ]
        );
    }

    #[test]
    fn chatgpt_login_opens_the_returned_url_and_waits_for_completion() {
        let mut transport = ScriptedTransport::new([
            r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
            r#"{"jsonrpc":"2.0","id":2,"result":{"type":"chatgpt","loginId":"login-1","authUrl":"https://chatgpt.com/auth/login?state=opaque"}}"#,
            r#"{"jsonrpc":"2.0","method":"account/login/completed","params":{"loginId":"login-1","success":true,"error":null}}"#,
        ]);
        let mut opened_url = None;

        let completed = login_with_chatgpt_until(
            &mut transport,
            Instant::now() + Duration::from_secs(1),
            |url| {
                opened_url = Some(url.to_owned());
                Ok(())
            },
        )
        .unwrap();

        assert!(completed);
        assert_eq!(
            opened_url.as_deref(),
            Some("https://chatgpt.com/auth/login?state=opaque")
        );
        assert_eq!(
            transport.requests(),
            [
                INITIALIZE_REQUEST,
                r#"{"method":"initialized","params":{}}"#,
                r#"{"id":2,"method":"account/login/start","params":{"type":"chatgpt"}}"#,
            ]
        );
    }

    #[test]
    fn session_rejects_an_account_with_an_empty_or_missing_type() {
        for response in [
            r#"{"id":2,"result":{"account":{"type":""}}}"#,
            r#"{"id":2,"result":{"account":{}}}"#,
        ] {
            let mut transport = ScriptedTransport::new([r#"{"id":1,"result":{}}"#, response]);
            assert_eq!(
                run_jsonl_session(&mut transport, false, Duration::from_secs(1)),
                Err(UsageError::InvalidResponse)
            );
        }
    }

    #[test]
    fn session_times_out_when_a_real_transport_read_crosses_the_deadline() {
        let mut transport = DelayedRateLimitTransport::new();

        assert_eq!(
            run_jsonl_session(&mut transport, false, Duration::from_millis(1)),
            Err(UsageError::RpcTimeout)
        );
    }

    #[test]
    fn bounded_operation_returns_before_a_blocking_pre_rpc_step_finishes() {
        let started = Instant::now();
        let result = run_bounded_operation(Instant::now() + Duration::from_millis(10), || {
            thread::sleep(Duration::from_millis(100));
            Err(UsageError::RequestFailed)
        });

        assert_eq!(result, Err(UsageError::RpcTimeout));
        assert!(started.elapsed() < Duration::from_millis(60));
    }

    #[test]
    fn serialized_bounded_operation_rejects_in_flight_work_and_resets_after_completion() {
        let in_flight = Arc::new(super::FlightGate::default());
        let first = run_serialized_operation(
            in_flight.clone(),
            Instant::now() + Duration::from_millis(10),
            || {
                thread::sleep(Duration::from_millis(30));
                Err(UsageError::RequestFailed)
            },
        );
        assert_eq!(first, Err(UsageError::RpcTimeout));
        assert_eq!(
            run_serialized_operation(
                in_flight.clone(),
                Instant::now() + Duration::from_millis(10),
                || unreachable!()
            ),
            Err(UsageError::RpcOverloaded)
        );
        thread::sleep(Duration::from_millis(40));
        assert_eq!(
            run_serialized_operation(in_flight, Instant::now() + Duration::from_secs(1), || {
                Ok(CodexUsage {
                    account_email: None,
                    primary: None,
                    secondary: None,
                    reset_credits: None,
                    fetched_at: SystemTime::now(),
                    daily_token_usage: Vec::new(),
                })
            })
            .map(|_| ()),
            Ok(())
        );
    }

    #[test]
    fn session_rejects_oversized_and_unterminated_jsonl_frames() {
        for line in [
            "x".repeat(MAX_JSONL_FRAME_BYTES + 1),
            "x".repeat(MAX_JSONL_FRAME_BYTES),
        ] {
            let mut transport = ScriptedTransport::new([line.as_str()]);
            assert_eq!(
                run_jsonl_session(&mut transport, false, Duration::from_secs(1)),
                Err(UsageError::InvalidResponse)
            );
        }
    }

    #[test]
    fn rate_limit_method_errors_and_malformed_results_do_not_trigger_refresh() {
        let cases = [
            (
                r#"{"jsonrpc":"2.0","id":3,"error":{"code":-32601}}"#,
                UsageError::UnsupportedCli,
            ),
            (
                r#"{"jsonrpc":"2.0","id":3,"error":{"code":-32001}}"#,
                UsageError::RpcOverloaded,
            ),
            ("not json", UsageError::InvalidResponse),
        ];
        for (rate_limit_response, expected) in cases {
            let mut transport = ScriptedTransport::new([
                r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
                r#"{"jsonrpc":"2.0","id":2,"result":{"account":{"type":"chatgpt"}}}"#,
                rate_limit_response,
            ]);

            assert_eq!(
                run_jsonl_session(&mut transport, true, Duration::from_secs(1)),
                Err(expected)
            );
            assert_eq!(
                transport.requests(),
                [
                    INITIALIZE_REQUEST,
                    r#"{"method":"initialized","params":{}}"#,
                    r#"{"id":2,"method":"account/read","params":{"refreshToken":false}}"#,
                    r#"{"id":3,"method":"account/rateLimits/read"}"#,
                ]
            );
        }
    }

    #[test]
    fn session_forces_one_refresh_then_retries_rate_limits_once() {
        let mut transport = ScriptedTransport::new([
            r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
            r#"{"jsonrpc":"2.0","id":2,"result":{"account":{"type":"chatgpt","email":"old@example.invalid"}}}"#,
            r#"{"jsonrpc":"2.0","id":3,"error":{"code":-32099}}"#,
            r#"{"jsonrpc":"2.0","id":4,"result":{"account":{"type":"chatgpt","email":"new@example.invalid"}}}"#,
            r#"{"jsonrpc":"2.0","id":5,"result":{"rateLimits":{"primary":{"usedPercent":9.0,"windowDurationMins":60,"resetsAt":1},"secondary":null}}}"#,
        ]);

        let usage = run_jsonl_session(&mut transport, true, Duration::from_secs(1)).unwrap();

        assert_eq!(usage.primary.unwrap().used_percent, 9.0);
        assert_eq!(usage.account_email.unwrap().as_str(), "new@example.invalid");
        assert_eq!(
            transport.requests(),
            [
                INITIALIZE_REQUEST,
                r#"{"method":"initialized","params":{}}"#,
                r#"{"id":2,"method":"account/read","params":{"refreshToken":false}}"#,
                r#"{"id":3,"method":"account/rateLimits/read"}"#,
                r#"{"id":4,"method":"account/read","params":{"refreshToken":true}}"#,
                r#"{"id":5,"method":"account/rateLimits/read"}"#,
                r#"{"id":6,"method":"account/usage/read"}"#,
            ]
        );
    }

    #[test]
    fn session_parses_reset_credits_from_rate_limits_response() {
        let mut transport = ScriptedTransport::ready_and_logged_in(
            r#"{"primary":{"usedPercent":1.0,"windowDurationMins":60,"resetsAt":1},"secondary":null},"rateLimitResetCredits":{"availableCount":2,"credits":[{"expiresAt":100},{"expiresAt":50}]}"#,
        );

        let usage = run_jsonl_session(&mut transport, false, Duration::from_secs(1)).unwrap();

        let credits = usage.reset_credits.expect("reset credits parsed");
        assert_eq!(credits.available_count, 2);
        assert_eq!(
            credits.nearest_expiry,
            Some(UNIX_EPOCH + Duration::from_secs(50))
        );
    }

    #[test]
    fn session_parses_rfc3339_reset_credit_expiry_without_rejecting_rate_limits() {
        let mut transport = ScriptedTransport::ready_and_logged_in(
            r#"{"primary":{"usedPercent":1.0,"windowDurationMins":60,"resetsAt":1},"secondary":null},"rateLimitResetCredits":{"availableCount":1,"credits":[{"expiresAt":"1970-01-01T00:00:01Z"}]}"#,
        );

        let usage = run_jsonl_session(&mut transport, false, Duration::from_secs(1)).unwrap();

        assert_eq!(
            usage.reset_credits,
            Some(ResetCredits {
                available_count: 1,
                nearest_expiry: Some(UNIX_EPOCH + Duration::from_secs(1)),
            })
        );
    }

    #[test]
    fn session_ignores_malformed_rfc3339_reset_credit_expiry() {
        let mut transport = ScriptedTransport::ready_and_logged_in(
            r#"{"primary":{"usedPercent":1.0,"windowDurationMins":60,"resetsAt":1},"secondary":null},"rateLimitResetCredits":{"availableCount":1,"credits":[{"expiresAt":"invalid"}]}"#,
        );

        let usage = run_jsonl_session(&mut transport, false, Duration::from_secs(1)).unwrap();

        assert_eq!(
            usage.reset_credits,
            Some(ResetCredits {
                available_count: 1,
                nearest_expiry: None,
            })
        );
    }

    #[test]
    fn session_treats_missing_reset_credits_as_none() {
        let mut transport = ScriptedTransport::ready_and_logged_in(
            r#"{"primary":{"usedPercent":1.0,"windowDurationMins":60,"resetsAt":1},"secondary":null}"#,
        );

        let usage = run_jsonl_session(&mut transport, false, Duration::from_secs(1)).unwrap();

        assert_eq!(usage.primary.unwrap().used_percent, 1.0);
        assert_eq!(usage.reset_credits, None);
    }

    #[test]
    fn session_preserves_zero_available_reset_credit_count() {
        let mut transport = ScriptedTransport::ready_and_logged_in(
            r#"{"primary":{"usedPercent":1.0,"windowDurationMins":60,"resetsAt":1},"secondary":null},"rateLimitResetCredits":{"availableCount":0,"credits":[]}"#,
        );

        let usage = run_jsonl_session(&mut transport, false, Duration::from_secs(1)).unwrap();

        assert_eq!(
            usage.reset_credits,
            Some(ResetCredits {
                available_count: 0,
                nearest_expiry: None,
            })
        );
    }

    #[test]
    fn session_keeps_reset_credit_count_when_expiry_details_are_null() {
        let mut transport = ScriptedTransport::ready_and_logged_in(
            r#"{"primary":{"usedPercent":1.0,"windowDurationMins":60,"resetsAt":1},"secondary":null},"rateLimitResetCredits":{"availableCount":1,"credits":null}"#,
        );

        let usage = run_jsonl_session(&mut transport, false, Duration::from_secs(1)).unwrap();

        assert_eq!(
            usage.reset_credits,
            Some(ResetCredits {
                available_count: 1,
                nearest_expiry: None,
            })
        );
    }

    #[test]
    fn session_ignores_negative_and_missing_expiry_in_reset_credits() {
        let mut transport = ScriptedTransport::ready_and_logged_in(
            r#"{"primary":{"usedPercent":1.0,"windowDurationMins":60,"resetsAt":1},"secondary":null},"rateLimitResetCredits":{"availableCount":1,"credits":[{"expiresAt":-5},{},{"expiresAt":200}]}"#,
        );

        let usage = run_jsonl_session(&mut transport, false, Duration::from_secs(1)).unwrap();

        let credits = usage.reset_credits.expect("reset credits parsed");
        assert_eq!(credits.available_count, 1);
        assert_eq!(
            credits.nearest_expiry,
            Some(UNIX_EPOCH + Duration::from_secs(200))
        );
    }

    #[test]
    fn session_ignores_a_response_with_an_unexpected_numeric_id() {
        let mut transport = ScriptedTransport::new([
            r#"{"id":99,"result":{"account":{"type":"other"}}}"#,
            r#"{"id":1,"result":{}}"#,
            r#"{"id":2,"result":{"account":{"type":"chatgpt"}}}"#,
            r#"{"id":3,"result":{"rateLimits":{"primary":{"usedPercent":1.0,"windowDurationMins":60,"resetsAt":1},"secondary":null}}}"#,
        ]);

        let usage = run_jsonl_session(&mut transport, false, Duration::from_secs(1)).unwrap();

        assert_eq!(usage.primary.unwrap().used_percent, 1.0);
    }

    #[test]
    fn missing_account_after_forced_refresh_is_authentication_expired() {
        let mut transport = ScriptedTransport::new([
            r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
            r#"{"jsonrpc":"2.0","id":2,"result":{"account":{"type":"chatgpt"}}}"#,
            r#"{"jsonrpc":"2.0","id":3,"error":{"code":-32099}}"#,
            r#"{"jsonrpc":"2.0","id":4,"result":{"account":null}}"#,
        ]);

        assert_eq!(
            run_jsonl_session(&mut transport, true, Duration::from_secs(1)),
            Err(UsageError::AuthenticationExpired)
        );
    }
}
