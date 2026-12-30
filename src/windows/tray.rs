//! 알림 영역 아이콘과 메뉴의 Windows 구현입니다.

#[cfg(windows)]
mod platform;

#[cfg(windows)]
pub(crate) use platform::{AsyncTrayIcon, TrayIcon, TRAY_CALLBACK};

use crate::{
    localization::{session_menu_label, SessionMenuLabel},
    Language, LanguagePreference, ProjectDisplay, SessionOptions, StartupView, TaskbarDisplayMode,
    TooltipOptions,
};

use super::{
    menu_action, UiAction, UiSettings, MENU_AUTH_REFRESH, MENU_AUTOSTART, MENU_AUTO_AUTH_REFRESH,
    MENU_DIAGNOSTICS, MENU_EXIT, MENU_INTERVAL_1, MENU_INTERVAL_10, MENU_INTERVAL_15,
    MENU_INTERVAL_30, MENU_INTERVAL_5, MENU_LANGUAGE_ARABIC, MENU_LANGUAGE_AUTO,
    MENU_LANGUAGE_ENGLISH, MENU_LANGUAGE_FRENCH, MENU_LANGUAGE_GERMAN, MENU_LANGUAGE_HINDI,
    MENU_LANGUAGE_INDONESIAN, MENU_LANGUAGE_JAPANESE, MENU_LANGUAGE_KOREAN,
    MENU_LANGUAGE_PORTUGUESE_BRAZIL, MENU_LANGUAGE_RUSSIAN, MENU_LANGUAGE_SPANISH,
    MENU_LANGUAGE_TURKISH, MENU_LANGUAGE_VIETNAMESE, MENU_LOGIN, MENU_MANAGE_USAGE_PROFILES,
    MENU_REFRESH, MENU_SHOW_REMAINING, MENU_STARTUP_TRAY, MENU_STARTUP_WIDGET, MENU_TASKBAR_ALL,
    MENU_TASKBAR_PRIMARY, MENU_UPDATE_CHECK, MENU_USAGE_FORECAST_CLEAR_HISTORY,
    MENU_USAGE_FORECAST_TOGGLE, MENU_WIDGET_VISIBLE,
};

const PROFILE_COMMAND_START: u16 = 1000;
const PROFILE_COMMAND_END: u16 = 1007;

/// 트레이 메뉴에 표시할 순수 항목 모델입니다.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrayMenuEntry {
    /// 선택 가능한 명령 항목입니다.
    Command(TrayMenuCommand),
    /// 한 단계 아래에 표시할 하위 메뉴입니다.
    Submenu(TraySubmenu),
    /// 메뉴 구획을 나누는 구분선입니다.
    Separator,
}

/// Win32 팝업 메뉴에 연결할 하위 메뉴의 표시 정보입니다.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraySubmenu {
    /// 상위 메뉴에 표시할 지역화 문구입니다.
    pub label: String,
    /// 하위 메뉴에 순서대로 표시할 항목입니다.
    pub entries: Vec<TrayMenuEntry>,
}

/// Win32 메뉴에 추가할 명령 항목의 표시 정보입니다.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayMenuCommand {
    /// 플랫폼 메뉴 명령 식별자입니다.
    pub id: u16,
    /// 사용자에게 표시할 지역화 문구입니다.
    pub label: String,
    /// 메뉴 체크 표시 여부입니다.
    pub checked: bool,
}

/// 한 번 열린 트레이 팝업의 메뉴 트리와 고정된 형식화 동작 매핑입니다.
///
/// 모델을 만든 뒤에는 팝업이 닫힐 때까지 같은 값을 유지해야 하며, 변경 가능한 런타임
/// 설정에서 다시 만들면 안 됩니다.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayMenuModel {
    /// Win32 팝업 메뉴에 추가할 순수 메뉴 트리입니다.
    pub entries: Vec<TrayMenuEntry>,
    actions: Vec<(u16, UiAction)>,
}

impl TrayMenuModel {
    /// 팝업이 반환한 명령 식별자를 모델 생성 시 고정한 동작으로 변환합니다.
    ///
    /// 알 수 없는 식별자는 `None`을 반환합니다. 프로필 목록이 이후 변경되어도 이 모델의
    /// 프로필 식별자 매핑은 바뀌지 않습니다.
    pub fn action(&self, id: u16) -> Option<UiAction> {
        self.actions
            .iter()
            .find_map(|(candidate, action)| (*candidate == id).then(|| action.clone()))
    }
}

/// 현재 설정에 맞는 트레이 메뉴 항목을 순서대로 반환합니다.
pub fn tray_menu_entries(settings: &UiSettings) -> Vec<TrayMenuEntry> {
    tray_menu_model(settings).entries
}

/// 현재 설정으로 한 팝업의 메뉴 트리와 명령 매핑을 함께 만듭니다.
///
/// 프로필 선택 명령은 최대 여덟 개의 예약 ID `1000..=1007`에 목록 순서대로 연결됩니다.
/// 반환 모델은 `TrackPopupMenu`가 끝날 때까지 보관해야 합니다.
pub fn tray_menu_model(settings: &UiSettings) -> TrayMenuModel {
    let language = settings.resolved_language;
    let mut entries = Vec::new();
    let mut actions = Vec::new();
    let mut profile_entries = Vec::new();
    for (offset, profile) in settings.usage_profiles.iter().take(8).enumerate() {
        let id = PROFILE_COMMAND_START + u16::try_from(offset).expect("profile offset is bounded");
        debug_assert!(id <= PROFILE_COMMAND_END);
        push_command(
            &mut profile_entries,
            id,
            profile_menu_label(&profile.label, &profile.summary),
            profile.selected,
        );
        actions.push((id, UiAction::SelectUsageProfile(profile.id)));
    }
    push_command(
        &mut profile_entries,
        MENU_MANAGE_USAGE_PROFILES,
        crate::localized_text(crate::LocalizationKey::MenuManageUsageProfiles, language),
        false,
    );
    if settings.login_required {
        profile_entries.push(TrayMenuEntry::Separator);
        push_command(
            &mut profile_entries,
            MENU_LOGIN,
            crate::localized_text(crate::LocalizationKey::MenuLogin, language),
            false,
        );
    }
    push_submenu(
        &mut entries,
        crate::localized_text(crate::LocalizationKey::MenuUsageProfiles, language),
        profile_entries,
    );

    let mut refresh_entries = Vec::new();
    push_command(
        &mut refresh_entries,
        MENU_REFRESH,
        crate::localized_text(crate::LocalizationKey::MenuRefreshNow, language),
        false,
    );
    for (id, minutes) in [
        (MENU_INTERVAL_1, 1),
        (MENU_INTERVAL_5, 5),
        (MENU_INTERVAL_10, 10),
        (MENU_INTERVAL_15, 15),
        (MENU_INTERVAL_30, 30),
    ] {
        push_command(
            &mut refresh_entries,
            id,
            crate::localization::localized_refresh_interval_choice_text(minutes, language),
            settings.refresh_interval_minutes == minutes,
        );
    }
    refresh_entries.push(TrayMenuEntry::Separator);
    if !settings.login_required {
        push_command(
            &mut refresh_entries,
            MENU_AUTH_REFRESH,
            crate::localized_text(crate::LocalizationKey::MenuAuthRefreshNow, language),
            false,
        );
    }
    push_command(
        &mut refresh_entries,
        MENU_AUTO_AUTH_REFRESH,
        crate::localized_text(crate::LocalizationKey::MenuAuthRefresh, language),
        settings.auto_auth_refresh,
    );
    push_submenu(
        &mut entries,
        crate::localized_text(crate::LocalizationKey::MenuRefresh, language),
        refresh_entries,
    );

    let mut settings_entries = Vec::new();
    let widget_key = if settings.widget_visible {
        crate::LocalizationKey::MenuHideWidget
    } else {
        crate::LocalizationKey::MenuShowWidget
    };
    push_command(
        &mut settings_entries,
        MENU_WIDGET_VISIBLE,
        crate::localized_text(widget_key, language),
        settings.widget_visible,
    );
    let mut widget_placement_entries = Vec::new();
    push_command(
        &mut widget_placement_entries,
        MENU_TASKBAR_ALL,
        crate::localized_text(crate::LocalizationKey::MenuTaskbarAllChoice, language),
        settings.taskbar_display_mode == TaskbarDisplayMode::All,
    );
    push_command(
        &mut widget_placement_entries,
        MENU_TASKBAR_PRIMARY,
        crate::localized_text(crate::LocalizationKey::MenuTaskbarPrimaryChoice, language),
        settings.taskbar_display_mode == TaskbarDisplayMode::Primary,
    );
    push_submenu(
        &mut settings_entries,
        crate::localized_text(crate::LocalizationKey::MenuWidgetPlacement, language),
        widget_placement_entries,
    );
    push_command(
        &mut settings_entries,
        MENU_SHOW_REMAINING,
        usage_mode_menu_text(settings.show_remaining_percent, language),
        false,
    );
    let mut forecast_entries = Vec::new();
    push_command(
        &mut forecast_entries,
        MENU_USAGE_FORECAST_TOGGLE,
        crate::localized_text(crate::LocalizationKey::MenuUsageForecastToggle, language),
        settings.usage_forecast_enabled,
    );
    push_command(
        &mut forecast_entries,
        MENU_USAGE_FORECAST_CLEAR_HISTORY,
        crate::localized_text(
            crate::LocalizationKey::MenuUsageForecastClearHistory,
            language,
        ),
        false,
    );
    push_submenu(
        &mut settings_entries,
        crate::localized_text(crate::LocalizationKey::MenuUsageForecast, language),
        forecast_entries,
    );
    append_display_options(settings, &mut settings_entries, &mut actions);
    settings_entries.push(TrayMenuEntry::Separator);
    push_command(
        &mut settings_entries,
        MENU_AUTOSTART,
        crate::localized_text(crate::LocalizationKey::MenuAutostart, language),
        settings.start_with_windows,
    );
    let mut startup_view_entries = Vec::new();
    push_command(
        &mut startup_view_entries,
        MENU_STARTUP_WIDGET,
        crate::localized_text(crate::LocalizationKey::MenuStartupWidget, language),
        settings.startup_view == StartupView::Widget,
    );
    push_command(
        &mut startup_view_entries,
        MENU_STARTUP_TRAY,
        crate::localized_text(crate::LocalizationKey::MenuStartupTrayOnly, language),
        settings.startup_view == StartupView::TrayOnly,
    );
    push_submenu(
        &mut settings_entries,
        crate::localized_text(crate::LocalizationKey::MenuStartupView, language),
        startup_view_entries,
    );
    let mut language_entries = Vec::new();
    push_command(
        &mut language_entries,
        MENU_LANGUAGE_AUTO,
        crate::localized_text(
            crate::LocalizationKey::MenuLanguageAutomaticChoice,
            language,
        ),
        settings.language == LanguagePreference::Auto,
    );
    for (id, preference) in LANGUAGE_MENU_OPTIONS {
        push_command(
            &mut language_entries,
            *id,
            language_menu_choice_label(*preference, language),
            settings.language == *preference,
        );
    }
    push_submenu(
        &mut settings_entries,
        crate::localized_text(crate::LocalizationKey::MenuLanguage, language),
        language_entries,
    );
    push_submenu(
        &mut entries,
        crate::localized_text(crate::LocalizationKey::MenuSettings, language),
        settings_entries,
    );
    entries.push(TrayMenuEntry::Separator);
    push_command(
        &mut entries,
        MENU_DIAGNOSTICS,
        crate::localized_text(crate::LocalizationKey::MenuDiagnostics, language),
        false,
    );
    push_command(
        &mut entries,
        MENU_UPDATE_CHECK,
        update_menu_text(settings.update_status, language),
        false,
    );
    entries.push(TrayMenuEntry::Separator);
    push_command(
        &mut entries,
        MENU_EXIT,
        crate::localized_text(crate::LocalizationKey::MenuExit, language),
        false,
    );
    collect_static_actions(&entries, &mut actions);
    TrayMenuModel { entries, actions }
}

/// 메뉴를 열 때 선택한 값으로 다음 설정을 고정합니다. 프로필 명령과 겹치지 않는
/// 1100번대 ID만 이 팝업 안에서 사용합니다.
fn append_display_options(
    settings: &UiSettings,
    entries: &mut Vec<TrayMenuEntry>,
    actions: &mut Vec<(u16, UiAction)>,
) {
    use SessionMenuLabel as Label;
    let label = |key| session_menu_label(key, settings.resolved_language);
    let current = settings.sessions;
    let mut sessions = Vec::new();
    let mut session_option = |menu: &mut Vec<TrayMenuEntry>, id, title: &str, checked, next| {
        push_command(menu, id, title, checked);
        actions.push((id, UiAction::SetSessionOptions(next)));
    };
    session_option(
        &mut sessions,
        1100,
        label(Label::Monitor),
        current.enabled,
        SessionOptions {
            enabled: !current.enabled,
            ..current
        },
    );
    if current.enabled {
        sessions.push(TrayMenuEntry::Separator);
        session_option(
            &mut sessions,
            1101,
            label(Label::Names),
            current.names,
            SessionOptions {
                names: !current.names,
                ..current
            },
        );
        if current.names {
            let mut display = Vec::new();
            for (id, key, projects) in [
                (1120, Label::Group, ProjectDisplay::Auto),
                (1121, Label::Flat, ProjectDisplay::Flat),
                (1122, Label::Hide, ProjectDisplay::Hidden),
            ] {
                session_option(
                    &mut display,
                    id,
                    label(key),
                    current.projects == projects,
                    SessionOptions {
                        projects,
                        ..current
                    },
                );
            }
            push_submenu(&mut sessions, label(Label::Projects), display);
        }
        let mut sizes = Vec::new();
        for max_rows in 2..=5 {
            session_option(
                &mut sizes,
                1100 + u16::from(max_rows),
                &max_rows.to_string(),
                current.max_rows == max_rows,
                SessionOptions {
                    max_rows,
                    ..current
                },
            );
        }
        push_submenu(&mut sessions, label(Label::MaxRows), sizes);
        session_option(
            &mut sessions,
            1106,
            label(Label::Recent),
            current.recent,
            SessionOptions {
                recent: !current.recent,
                ..current
            },
        );
        session_option(
            &mut sessions,
            1107,
            label(Label::LatestFirst),
            current.latest_first,
            SessionOptions {
                latest_first: !current.latest_first,
                ..current
            },
        );
    }
    push_submenu(entries, label(Label::Sessions), sessions);

    let tooltip = tooltip_options_menu(settings, actions);
    push_submenu(entries, label(Label::Tooltip), tooltip);
}

/// 사용 중인 영역 아래에만 세부 설정을 표시하고 마지막 기간이나 지표의 해제를 막습니다.
fn tooltip_options_menu(
    settings: &UiSettings,
    actions: &mut Vec<(u16, UiAction)>,
) -> Vec<TrayMenuEntry> {
    use SessionMenuLabel as Label;
    let label = |key| session_menu_label(key, settings.resolved_language);
    let options = settings.tooltip;
    let mut toggle =
        |menu: &mut Vec<TrayMenuEntry>, id, key, field: fn(&mut TooltipOptions) -> &mut bool| {
            let mut next = options;
            let flag = field(&mut next);
            push_command(menu, id, label(key), *flag);
            *flag = !*flag;
            if next != next.with_fallback(settings.sessions.enabled) {
                next = options;
            }
            actions.push((id, UiAction::SetTooltipOptions(next)));
        };
    let mut menu = Vec::new();
    toggle(&mut menu, 1110, Label::Limits, |o| &mut o.limits);
    toggle(&mut menu, 1111, Label::Pace, |o| &mut o.pace);
    toggle(&mut menu, 1112, Label::Graph, |o| &mut o.graph);
    if options.limits || options.pace || options.graph {
        menu.push(TrayMenuEntry::Separator);
    }
    if options.limits {
        let mut limits = Vec::new();
        toggle(&mut limits, 1130, Label::FiveHours, |o| &mut o.five_hours);
        toggle(&mut limits, 1131, Label::SevenDays, |o| &mut o.seven_days);
        toggle(&mut limits, 1132, Label::ResetTime, |o| &mut o.reset_time);
        push_submenu(&mut menu, label(Label::LimitDetails), limits);
    }
    if options.pace {
        let mut pace = Vec::new();
        toggle(&mut pace, 1140, Label::Speed, |o| &mut o.speed);
        toggle(&mut pace, 1141, Label::Forecast, |o| &mut o.forecast);
        toggle(&mut pace, 1142, Label::Basis, |o| &mut o.basis);
        push_submenu(&mut menu, label(Label::PaceDetails), pace);
    }
    if options.graph {
        let mut details = Vec::new();
        toggle(&mut details, 1152, Label::TokenTotal, |o| {
            &mut o.token_total
        });
        toggle(&mut details, 1153, Label::Dates, |o| &mut o.dates);
        let mut graph = Vec::new();
        for (id, key, graph_week) in [(1150, Label::Week, true), (1151, Label::Fortnight, false)] {
            push_command(&mut graph, id, label(key), options.graph_week == graph_week);
            actions.push((
                id,
                UiAction::SetTooltipOptions(TooltipOptions {
                    graph_week,
                    ..options
                }),
            ));
        }
        graph.push(TrayMenuEntry::Separator);
        graph.extend(details);
        push_submenu(&mut menu, label(Label::GraphDetails), graph);
    }
    menu
}

fn profile_menu_label(label: &str, summary: &str) -> String {
    if summary.is_empty() {
        label.to_string()
    } else {
        format!("{label}    {summary}")
    }
}

fn collect_static_actions(entries: &[TrayMenuEntry], actions: &mut Vec<(u16, UiAction)>) {
    for entry in entries {
        match entry {
            TrayMenuEntry::Command(command) => {
                if let Some(action) = menu_action(command.id) {
                    actions.push((command.id, action));
                }
            }
            TrayMenuEntry::Submenu(submenu) => collect_static_actions(&submenu.entries, actions),
            TrayMenuEntry::Separator => {}
        }
    }
}

fn push_command(
    entries: &mut Vec<TrayMenuEntry>,
    id: u16,
    label: impl Into<String>,
    checked: bool,
) {
    entries.push(TrayMenuEntry::Command(TrayMenuCommand {
        id,
        label: label.into(),
        checked,
    }));
}

fn push_submenu(
    entries: &mut Vec<TrayMenuEntry>,
    label: impl Into<String>,
    submenu_entries: Vec<TrayMenuEntry>,
) {
    entries.push(TrayMenuEntry::Submenu(TraySubmenu {
        label: label.into(),
        entries: submenu_entries,
    }));
}

/// 업데이트 검사 상태에 맞는 트레이 메뉴 문구를 반환합니다.
pub fn update_menu_text(
    status: crate::UpdatePresentationStatus,
    language: crate::Language,
) -> &'static str {
    let key = match status {
        crate::UpdatePresentationStatus::Idle => crate::LocalizationKey::MenuUpdateCheck,
        crate::UpdatePresentationStatus::Checking => crate::LocalizationKey::UpdateChecking,
        crate::UpdatePresentationStatus::Available => crate::LocalizationKey::UpdateAvailable,
        crate::UpdatePresentationStatus::Current => crate::LocalizationKey::UpdateCurrent,
        crate::UpdatePresentationStatus::Failed => crate::LocalizationKey::UpdateFailed,
        crate::UpdatePresentationStatus::Downloading => crate::LocalizationKey::UpdateDownloading,
        crate::UpdatePresentationStatus::Installing => crate::LocalizationKey::UpdateInstalling,
    };
    crate::localized_text(key, language)
}

fn usage_mode_menu_text(show_remaining: bool, language: crate::Language) -> &'static str {
    let key = if show_remaining {
        crate::LocalizationKey::MenuShowWeekly
    } else {
        crate::LocalizationKey::MenuShowRemaining
    };
    crate::localized_text(key, language)
}

/// 언어 선택 메뉴 항목의 문구를 반환합니다.
///
/// 각 언어 이름은 현재 UI 언어와 무관하게 항상 해당 언어의 고유 표기(endonym)로
/// 표시합니다. 예를 들어 한국어 항목은 영어 모드에서도 "한국어"로, 영어 항목은
/// 한국어 모드에서도 "English"로 표시됩니다. 이렇게 하면 현재 UI 언어를 읽지
/// 못하는 사용자도 자기 언어 항목을 찾아 전환할 수 있습니다.
///
/// 접두어("언어:"/"Language:")와 "자동" 문구는 현재 UI 언어를 따릅니다.
///
/// `option`은 메뉴 항목이 나타내는 언어 설정이고, `resolved`는 현재 적용된
/// UI 언어입니다. 결과 메뉴 문구를 반환합니다.
pub fn language_menu_label(option: LanguagePreference, resolved: Language) -> String {
    match option {
        LanguagePreference::Auto => auto_language_menu_label(resolved).to_string(),
        LanguagePreference::Korean => language_menu_endonym_label(resolved, "한국어"),
        LanguagePreference::English => language_menu_endonym_label(resolved, "English"),
        LanguagePreference::Spanish => language_menu_endonym_label(resolved, "Español"),
        LanguagePreference::PortugueseBrazil => {
            language_menu_endonym_label(resolved, "Português (Brasil)")
        }
        LanguagePreference::Indonesian => language_menu_endonym_label(resolved, "Bahasa Indonesia"),
        LanguagePreference::Japanese => language_menu_endonym_label(resolved, "日本語"),
        LanguagePreference::Hindi => language_menu_endonym_label(resolved, "हिन्दी"),
        LanguagePreference::German => language_menu_endonym_label(resolved, "Deutsch"),
        LanguagePreference::French => language_menu_endonym_label(resolved, "Français"),
        LanguagePreference::Vietnamese => language_menu_endonym_label(resolved, "Tiếng Việt"),
        LanguagePreference::Turkish => language_menu_endonym_label(resolved, "Türkçe"),
        LanguagePreference::Arabic => language_menu_endonym_label(resolved, "العربية"),
        LanguagePreference::Russian => language_menu_endonym_label(resolved, "Русский"),
    }
}

fn language_menu_choice_label(option: LanguagePreference, resolved: Language) -> &'static str {
    match option {
        LanguagePreference::Auto => crate::localized_text(
            crate::LocalizationKey::MenuLanguageAutomaticChoice,
            resolved,
        ),
        LanguagePreference::Korean => "한국어",
        LanguagePreference::English => "English",
        LanguagePreference::Spanish => "Español",
        LanguagePreference::PortugueseBrazil => "Português (Brasil)",
        LanguagePreference::Indonesian => "Bahasa Indonesia",
        LanguagePreference::Japanese => "日本語",
        LanguagePreference::Hindi => "हिन्दी",
        LanguagePreference::German => "Deutsch",
        LanguagePreference::French => "Français",
        LanguagePreference::Vietnamese => "Tiếng Việt",
        LanguagePreference::Turkish => "Türkçe",
        LanguagePreference::Arabic => "العربية",
        LanguagePreference::Russian => "Русский",
    }
}

const LANGUAGE_MENU_OPTIONS: &[(u16, LanguagePreference)] = &[
    (MENU_LANGUAGE_KOREAN, LanguagePreference::Korean),
    (MENU_LANGUAGE_ENGLISH, LanguagePreference::English),
    (MENU_LANGUAGE_SPANISH, LanguagePreference::Spanish),
    (
        MENU_LANGUAGE_PORTUGUESE_BRAZIL,
        LanguagePreference::PortugueseBrazil,
    ),
    (MENU_LANGUAGE_INDONESIAN, LanguagePreference::Indonesian),
    (MENU_LANGUAGE_JAPANESE, LanguagePreference::Japanese),
    (MENU_LANGUAGE_HINDI, LanguagePreference::Hindi),
    (MENU_LANGUAGE_GERMAN, LanguagePreference::German),
    (MENU_LANGUAGE_FRENCH, LanguagePreference::French),
    (MENU_LANGUAGE_VIETNAMESE, LanguagePreference::Vietnamese),
    (MENU_LANGUAGE_TURKISH, LanguagePreference::Turkish),
    (MENU_LANGUAGE_ARABIC, LanguagePreference::Arabic),
    (MENU_LANGUAGE_RUSSIAN, LanguagePreference::Russian),
];

fn auto_language_menu_label(resolved: Language) -> &'static str {
    match resolved {
        Language::Korean => "언어: 자동",
        Language::English => "Language: automatic",
        Language::Spanish => "Idioma: automático",
        Language::PortugueseBrazil => "Idioma: automático",
        Language::Indonesian => "Bahasa: otomatis",
        Language::Japanese => "言語: 自動",
        Language::Hindi => "भाषा: स्वतः",
        Language::German => "Sprache: automatisch",
        Language::French => "Langue : automatique",
        Language::Vietnamese => "Ngôn ngữ: tự động",
        Language::Turkish => "Dil: otomatik",
        Language::Arabic => "اللغة: تلقائي",
        Language::Russian => "Язык: автоматически",
    }
}

fn language_menu_endonym_label(resolved: Language, endonym: &'static str) -> String {
    format!("{} {endonym}", language_menu_prefix(resolved))
}

fn language_menu_prefix(resolved: Language) -> &'static str {
    match resolved {
        Language::Korean => "언어:",
        Language::English => "Language:",
        Language::Spanish | Language::PortugueseBrazil => "Idioma:",
        Language::Indonesian => "Bahasa:",
        Language::Japanese => "言語:",
        Language::Hindi => "भाषा:",
        Language::German => "Sprache:",
        Language::French => "Langue :",
        Language::Vietnamese => "Ngôn ngữ:",
        Language::Turkish => "Dil:",
        Language::Arabic => "اللغة:",
        Language::Russian => "Язык:",
    }
}

#[cfg(test)]
mod tests {
    use super::{
        language_menu_label, tray_menu_entries, usage_mode_menu_text, TrayMenuEntry,
        LANGUAGE_MENU_OPTIONS,
    };
    use crate::windows::{
        UiSettings, UsageProfileView, MENU_LANGUAGE_ARABIC, MENU_LANGUAGE_AUTO,
        MENU_LANGUAGE_ENGLISH, MENU_LANGUAGE_FRENCH, MENU_LANGUAGE_GERMAN, MENU_LANGUAGE_HINDI,
        MENU_LANGUAGE_INDONESIAN, MENU_LANGUAGE_JAPANESE, MENU_LANGUAGE_KOREAN,
        MENU_LANGUAGE_PORTUGUESE_BRAZIL, MENU_LANGUAGE_RUSSIAN, MENU_LANGUAGE_SPANISH,
        MENU_LANGUAGE_TURKISH, MENU_LANGUAGE_VIETNAMESE,
    };
    use crate::{
        Language, LanguagePreference, StartupView, TaskbarDisplayMode, UpdatePresentationStatus,
        UsageProfileId,
    };

    #[test]
    fn session_options_require_separate_opt_in_for_names_and_project_grouping() {
        use super::{tray_menu_model, UiAction};
        let mut settings = tray_settings(LanguagePreference::Korean, Language::Korean);
        let initial = tray_menu_model(&settings);
        let Some(UiAction::SetSessionOptions(enabled)) = initial.action(1100) else {
            panic!("missing enable action");
        };
        assert!(enabled.enabled && !enabled.names);
        assert_eq!(initial.action(1101), None);
        settings.sessions = enabled;
        let anonymous = tray_menu_model(&settings);
        assert_eq!(anonymous.action(1120), None);
        let Some(UiAction::SetSessionOptions(named)) = anonymous.action(1101) else {
            panic!("missing name action");
        };
        assert!(named.names);
        settings.sessions = named;
        let named_menu = tray_menu_model(&settings);
        for (id, projects) in [
            (1120, crate::ProjectDisplay::Auto),
            (1121, crate::ProjectDisplay::Flat),
            (1122, crate::ProjectDisplay::Hidden),
        ] {
            assert_eq!(
                named_menu.action(id),
                Some(UiAction::SetSessionOptions(crate::SessionOptions {
                    projects,
                    ..named
                }))
            );
        }
        for max_rows in 2..=5 {
            assert_eq!(
                named_menu.action(1100 + u16::from(max_rows)),
                Some(UiAction::SetSessionOptions(crate::SessionOptions {
                    max_rows,
                    ..named
                }))
            );
        }
        assert_eq!(
            initial.action(1100),
            Some(UiAction::SetSessionOptions(enabled))
        );
    }

    #[test]
    fn detail_choices_preserve_other_options_and_reject_empty_ranges() {
        let mut settings = tray_settings(LanguagePreference::Korean, Language::Korean);
        let choose = |settings: &mut UiSettings, id| {
            let Some(super::UiAction::SetTooltipOptions(options)) =
                super::tray_menu_model(settings).action(id)
            else {
                panic!("missing tooltip action {id}");
            };
            settings.tooltip = options;
        };
        for id in [1130, 1131, 1132, 1141, 1140, 1142, 1150, 1152, 1153] {
            choose(&mut settings, id);
        }
        let options = settings.tooltip;
        assert!(!options.five_hours && options.seven_days && !options.reset_time);
        assert!(options.speed && !options.forecast && !options.basis);
        assert!(options.graph_week && options.token_total && !options.dates);
        choose(&mut settings, 1112);
        assert_eq!(super::tray_menu_model(&settings).action(1150), None);
        choose(&mut settings, 1112);
        assert_eq!(settings.tooltip, options);
        choose(&mut settings, 1151);
        assert!(!settings.tooltip.graph_week);
    }

    #[test]
    fn the_last_tooltip_section_stays_visible_unless_sessions_are_enabled() {
        let mut settings = tray_settings(LanguagePreference::English, Language::English);
        settings.tooltip.pace = false;
        settings.tooltip.graph = false;
        assert_eq!(
            super::tray_menu_model(&settings).action(1110),
            Some(super::UiAction::SetTooltipOptions(settings.tooltip))
        );
        settings.sessions.enabled = true;
        assert_eq!(
            super::tray_menu_model(&settings).action(1110),
            Some(super::UiAction::SetTooltipOptions(crate::TooltipOptions {
                limits: false,
                ..settings.tooltip
            }))
        );
    }

    #[test]
    fn usage_mode_menu_describes_the_available_switch() {
        assert_eq!(
            usage_mode_menu_text(false, Language::Korean),
            "남은 사용량으로 표시"
        );
        assert_eq!(
            usage_mode_menu_text(true, Language::Korean),
            "주간 사용량 표시"
        );
        assert_eq!(
            usage_mode_menu_text(false, Language::English),
            "Show remaining usage"
        );
        assert_eq!(
            usage_mode_menu_text(true, Language::English),
            "Show weekly usage"
        );
    }

    #[test]
    fn language_menu_options_include_all_preferences_once_in_order() {
        let settings = tray_settings(LanguagePreference::Turkish, Language::English);
        let commands = language_commands(&settings);
        let expected = expected_language_options();

        assert_eq!(
            LANGUAGE_MENU_OPTIONS,
            &expected[1..],
            "Auto stays separate and concrete language order stays stable"
        );
        assert_eq!(
            commands.iter().map(|command| command.0).collect::<Vec<_>>(),
            expected.iter().map(|option| option.0).collect::<Vec<_>>()
        );
        assert_eq!(
            commands
                .iter()
                .map(|command| command.1.as_str())
                .collect::<Vec<_>>(),
            [
                "Automatic",
                "한국어",
                "English",
                "Español",
                "Português (Brasil)",
                "Bahasa Indonesia",
                "日本語",
                "हिन्दी",
                "Deutsch",
                "Français",
                "Tiếng Việt",
                "Türkçe",
                "العربية",
                "Русский",
            ]
        );
        assert_eq!(
            commands
                .iter()
                .filter_map(|command| command.2.then_some(command.0))
                .collect::<Vec<_>>(),
            vec![MENU_LANGUAGE_TURKISH]
        );
    }

    #[test]
    fn language_menu_check_state_follows_each_preference() {
        for (id, preference) in expected_language_options() {
            let settings = tray_settings(preference, Language::Korean);
            let checked = language_commands(&settings)
                .into_iter()
                .filter_map(|command| command.2.then_some(command.0))
                .collect::<Vec<_>>();

            assert_eq!(checked, vec![id], "{preference:?}");
        }
    }

    #[test]
    fn auto_language_menu_label_uses_the_resolved_language() {
        let cases = [
            (Language::Korean, "언어: 자동"),
            (Language::English, "Language: automatic"),
            (Language::Spanish, "Idioma: automático"),
            (Language::PortugueseBrazil, "Idioma: automático"),
            (Language::Indonesian, "Bahasa: otomatis"),
            (Language::Japanese, "言語: 自動"),
            (Language::Hindi, "भाषा: स्वतः"),
            (Language::German, "Sprache: automatisch"),
            (Language::French, "Langue : automatique"),
            (Language::Vietnamese, "Ngôn ngữ: tự động"),
            (Language::Turkish, "Dil: otomatik"),
            (Language::Arabic, "اللغة: تلقائي"),
            (Language::Russian, "Язык: автоматически"),
        ];

        for (language, expected) in cases {
            assert_eq!(
                language_menu_label(LanguagePreference::Auto, language),
                expected,
                "{language:?}"
            );
        }
    }

    fn expected_language_options() -> [(u16, LanguagePreference); 14] {
        [
            (MENU_LANGUAGE_AUTO, LanguagePreference::Auto),
            (MENU_LANGUAGE_KOREAN, LanguagePreference::Korean),
            (MENU_LANGUAGE_ENGLISH, LanguagePreference::English),
            (MENU_LANGUAGE_SPANISH, LanguagePreference::Spanish),
            (
                MENU_LANGUAGE_PORTUGUESE_BRAZIL,
                LanguagePreference::PortugueseBrazil,
            ),
            (MENU_LANGUAGE_INDONESIAN, LanguagePreference::Indonesian),
            (MENU_LANGUAGE_JAPANESE, LanguagePreference::Japanese),
            (MENU_LANGUAGE_HINDI, LanguagePreference::Hindi),
            (MENU_LANGUAGE_GERMAN, LanguagePreference::German),
            (MENU_LANGUAGE_FRENCH, LanguagePreference::French),
            (MENU_LANGUAGE_VIETNAMESE, LanguagePreference::Vietnamese),
            (MENU_LANGUAGE_TURKISH, LanguagePreference::Turkish),
            (MENU_LANGUAGE_ARABIC, LanguagePreference::Arabic),
            (MENU_LANGUAGE_RUSSIAN, LanguagePreference::Russian),
        ]
    }

    fn tray_settings(language: LanguagePreference, resolved_language: Language) -> UiSettings {
        UiSettings {
            widget_visible: true,
            refresh_interval_minutes: 15,
            start_with_windows: false,
            startup_view: StartupView::Widget,
            auto_auth_refresh: false,
            language,
            resolved_language,
            taskbar_offset: 0,
            taskbar_display_mode: TaskbarDisplayMode::All,
            update_status: UpdatePresentationStatus::Idle,
            show_remaining_percent: false,
            usage_forecast_enabled: true,
            sessions: Default::default(),
            tooltip: Default::default(),
            login_required: false,
            usage_profiles: vec![UsageProfileView {
                account_email: None,
                id: UsageProfileId::System,
                label: crate::localized_text(
                    crate::LocalizationKey::UsageProfileSystem,
                    resolved_language,
                )
                .to_string(),
                summary: crate::localized_text(
                    crate::LocalizationKey::UsageProfileDisplayed,
                    resolved_language,
                )
                .to_string(),
                details: String::new(),
                selected: true,
                login_required: false,
                used_percent: None,
                usage_status: None,
                managed: false,
            }],
            usage_profile_mutation_pending: false,
        }
    }

    fn language_commands(settings: &UiSettings) -> Vec<(u16, String, bool)> {
        let ids = expected_language_options()
            .into_iter()
            .map(|option| option.0)
            .collect::<Vec<_>>();

        fn collect(
            entries: &[TrayMenuEntry],
            ids: &[u16],
            commands: &mut Vec<(u16, String, bool)>,
        ) {
            for entry in entries {
                match entry {
                    TrayMenuEntry::Command(command) if ids.contains(&command.id) => {
                        commands.push((command.id, command.label.clone(), command.checked));
                    }
                    TrayMenuEntry::Submenu(submenu) => {
                        collect(&submenu.entries, ids, commands);
                    }
                    _ => {}
                }
            }
        }

        let entries = tray_menu_entries(settings);
        let mut commands = Vec::new();
        collect(&entries, &ids, &mut commands);
        commands
    }
}
