//! 사용량 상세 팝업의 표현 모델과 DPI 독립 레이아웃 계산입니다.

use super::{
    design::{DialogPalette, DialogTheme},
    widget::Rect,
    UsageRowView, WidgetDataState, WidgetViewModel,
};
use crate::Language;

pub(crate) const POPUP_WIDTH_LOGICAL: i32 = 400;

/// owner-draw 메뉴 항목의 시각적 역할입니다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuItemKind {
    Command,
    Submenu,
    Info,
    Separator,
}

/// 메뉴 항목 역할에 맞는 논리 픽셀 높이를 반환합니다.
pub(crate) const fn menu_item_height(kind: MenuItemKind) -> i32 {
    match kind {
        MenuItemKind::Command | MenuItemKind::Submenu => 32,
        MenuItemKind::Info => 40,
        MenuItemKind::Separator => 9,
    }
}

/// UTF-16 레이블 길이를 바탕으로 메뉴 항목의 논리 픽셀 너비를 제한해 계산합니다.
pub(crate) fn menu_item_width(text_units: usize) -> i32 {
    let estimated = text_units.saturating_mul(7).saturating_add(72);
    i32::try_from(estimated).unwrap_or(i32::MAX).clamp(220, 520)
}

/// 상세 팝업과 owner-draw 메뉴가 공유하는 색상 팔레트입니다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PopupPalette {
    pub(crate) background: u32,
    pub(crate) surface: u32,
    pub(crate) text: u32,
    pub(crate) secondary_text: u32,
    pub(crate) accent: u32,
    pub(crate) separator: u32,
    pub(crate) selection: u32,
    pub(crate) border: u32,
    pub(crate) danger: u32,
    pub(crate) success: u32,
}

/// 시스템 테마의 공통 지면 토큰을 팝업·메뉴용 불투명 COLORREF로 반환합니다.
pub(crate) const fn popup_palette(light: bool) -> PopupPalette {
    let theme = if light {
        DialogTheme::Light
    } else {
        DialogTheme::Dark
    };
    let palette = DialogPalette::for_theme(theme);
    PopupPalette {
        background: palette.background.colorref,
        surface: palette.surface.colorref,
        text: palette.text.colorref,
        secondary_text: palette.muted_text.colorref,
        accent: palette.focus.colorref,
        separator: palette.subtle_border.colorref,
        border: palette.border.colorref,
        selection: palette.elevated_surface.colorref,
        danger: if light { 0x0018_23b4 } else { 0x0090_9aff },
        success: if light { 0x0044_6b0e } else { 0x00a6_dd7f },
    }
}

/// 사용량 상세 팝업에 표시할 창별 예측 문구입니다.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PopupForecastLine {
    pub(crate) label: String,
    pub(crate) detail: String,
}

/// 네이티브 렌더러가 문자열을 해석하지 않고 소비하는 사용량 상세 표현입니다.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UsagePopupPresentation {
    pub(crate) language: Language,
    pub(crate) sessions: Option<std::sync::Arc<crate::SessionPanel>>,
    pub(crate) tooltip: crate::TooltipOptions,
    pub(crate) profile_label: String,
    pub(crate) lead_label: String,
    pub(crate) remaining: bool,
    pub(crate) lead_percent: String,
    pub(crate) rows: Vec<UsageRowView>,
    pub(crate) last_success: String,
    pub(crate) status: Option<String>,
    pub(crate) data_state: WidgetDataState,
    pub(crate) reset_label: String,
    pub(crate) reset_text: Option<String>,
    pub(crate) reset_credits_text: Option<String>,
    pub(crate) forecast_label: String,
    pub(crate) daily_usage_label: String,
    pub(crate) graph_title: String,
    pub(crate) graph_total: Option<String>,
    pub(crate) pace_title: String,
    /// 주간 관측 기준(숨김이면 빈 문자열)과 선택한 지표를 한 줄로 합친 본문입니다.
    pub(crate) compact_pace: Option<(String, String)>,
    pub(crate) pace_summary: String,
    pub(crate) pace_detail: Option<String>,
    pub(crate) forecasts: Vec<PopupForecastLine>,
    pub(crate) daily_usage: Vec<crate::DailyUsage>,
    pub(crate) daily_token_usage: Vec<crate::DailyTokenUsage>,
}

/// 주간 사용량과 선택한 지표가 유효할 때만 짧은 표시를 사용합니다.
/// 측정 중이거나 실패한 예측은 기존 설명을 유지합니다.
fn compact_weekly_pace(view: &WidgetViewModel) -> Option<(String, String)> {
    let options = view.tooltip;
    if !options.pace || view.is_stale || view.data_state != WidgetDataState::Ready {
        return None;
    }
    let weekly = view.secondary.as_ref()?;
    if options.forecast
        && !matches!(
            weekly.forecast,
            super::ForecastView::ForecastAvailable { .. }
        )
    {
        return None;
    }
    let (basis, rate, forecast) = view.consumption_pace.compact.as_ref()?;
    let body = match (options.speed, options.forecast) {
        (true, true) => format!("{rate} · {forecast}"),
        (true, false) => rate.clone(),
        (false, true) => forecast.clone(),
        (false, false) => return None,
    };
    let header = if options.basis {
        basis.clone()
    } else {
        String::new()
    };
    Some((header, body))
}

/// 현재 위젯 복사본을 상세 팝업 전용 구조로 변환합니다.
///
/// `view`는 민감 정보가 제거된 UI 복사본이어야 하며, `language`는 레이블 선택에 사용됩니다.
/// 반환값은 Win32 렌더러가 추가 문자열 파싱 없이 사용할 수 있습니다.
pub(crate) fn usage_popup_presentation(
    view: &WidgetViewModel,
    language: Language,
) -> UsagePopupPresentation {
    let options = view.tooltip;
    let primary = view
        .primary
        .as_ref()
        .filter(|_| options.limits && options.five_hours);
    let secondary = view
        .secondary
        .as_ref()
        .filter(|_| options.limits && options.seven_days);
    let row = secondary.or(primary);
    let pace =
        options.pace && (!options.limits || view.primary.is_some() || view.secondary.is_some());
    let forecast = view
        .secondary
        .as_ref()
        .filter(|_| pace && options.forecast)
        .and_then(|row| row.forecast.line())
        .map(|detail| PopupForecastLine {
            label: crate::domain::window_kind_label(crate::WindowKind::Secondary, language)
                .to_owned(),
            detail: detail.to_owned(),
        });

    // app-server 경계에서 오름차순으로 정규화된 일별 자료의 최근 구간만 유지합니다.
    let graph_days = if options.graph_week { 7 } else { 14 };
    let days = if options.graph { graph_days } else { 0 };
    let tokens = &view.daily_token_usage[view.daily_token_usage.len().saturating_sub(days)..];
    let graph_total = (options.token_total && !tokens.is_empty()).then(|| {
        let total = tokens
            .iter()
            .fold(0u64, |sum, day| sum.saturating_add(day.tokens));
        crate::localization::localized_token_sum(language, total)
    });
    let mut daily_usage_label =
        crate::localization::localized_daily_token_usage_label(language).to_owned();
    if let Some(total) = &graph_total {
        daily_usage_label.push_str(" · ");
        daily_usage_label.push_str(total);
    }

    UsagePopupPresentation {
        language,
        sessions: view.sessions.clone(),
        tooltip: options,
        profile_label: view.usage_profile_label.clone(),
        remaining: view.show_remaining_percent,
        lead_label: if view.show_remaining_percent {
            crate::app::remaining_usage_label(language)
        } else {
            crate::app::current_usage_label(language)
        }
        .to_owned(),
        lead_percent: row
            .map(|row| row.percent_text.clone())
            .unwrap_or_else(|| "—".to_owned()),
        rows: primary
            .into_iter()
            .chain(secondary)
            .cloned()
            .map(|mut row| {
                if !options.reset_time {
                    row.reset_text.clear();
                }
                row
            })
            .collect(),
        last_success: view.last_success.clone(),
        data_state: view.data_state,
        status: if view.is_stale && view.data_state != WidgetDataState::Error {
            Some(crate::localized_text(crate::LocalizationKey::Stale, language).to_owned())
        } else if view.is_stale {
            Some(format!(
                "{} · {}",
                crate::localized_text(crate::LocalizationKey::Stale, language),
                view.status
            ))
        } else {
            (view.data_state != WidgetDataState::Ready).then(|| view.status.clone())
        },
        reset_label: crate::app::reset_at_label(language).to_owned(),
        reset_text: row
            .filter(|_| options.reset_time)
            .and_then(|row| (!row.reset_text.is_empty()).then(|| row.reset_text.clone())),
        reset_credits_text: view.reset_credits_text.clone(),
        forecast_label: crate::localized_text(crate::LocalizationKey::MenuUsageForecast, language)
            .to_owned(),
        daily_usage_label,
        graph_title: crate::localization::session_graph_title(language, graph_days),
        graph_total,
        pace_title: if view.secondary.is_some() {
            crate::localization::session_pace_title(language, options.speed, options.forecast)
        } else {
            crate::localization::session_pace_fallback_title(language).to_owned()
        },
        compact_pace: compact_weekly_pace(view),
        pace_summary: if pace && options.speed {
            view.consumption_pace.summary.clone()
        } else {
            String::new()
        },
        pace_detail: view
            .consumption_pace
            .detail
            .as_ref()
            .filter(|_| pace && options.speed && options.basis)
            .cloned(),
        forecasts: forecast.into_iter().collect(),
        daily_usage: view.daily_usage[view.daily_usage.len().saturating_sub(days)..].to_vec(),
        daily_token_usage: tokens.to_vec(),
    }
}

/// 앵커와 현재 모니터 작업 영역을 기준으로 팝업의 물리 픽셀 경계를 계산합니다.
///
/// `size`는 `(너비, 높이)`, `margin`과 `gap`은 물리 픽셀 단위입니다. 가능하면 앵커 위에
/// 배치하고 공간이 부족하면 아래에 배치하며, 반환 경계는 항상 작업 영역 안에 제한됩니다.
pub(crate) fn place_popup(
    anchor: Rect,
    work_area: Rect,
    size: (i32, i32),
    margin: i32,
    gap: i32,
) -> Rect {
    let margin = margin.max(0);
    let gap = gap.max(0);
    let usable = Rect::new(
        work_area.left.saturating_add(margin),
        work_area.top.saturating_add(margin),
        work_area.right.saturating_sub(margin),
        work_area.bottom.saturating_sub(margin),
    );
    let width = size.0.max(0).min(usable.width().max(0));
    let height = size.1.max(0).min(usable.height().max(0));
    let max_left = usable.right.saturating_sub(width);
    let left = anchor.left.clamp(usable.left, max_left.max(usable.left));
    let above = anchor.top.saturating_sub(gap).saturating_sub(height);
    let below = anchor.bottom.saturating_add(gap);
    let max_top = usable.bottom.saturating_sub(height);
    let top =
        if above >= usable.top { above } else { below }.clamp(usable.top, max_top.max(usable.top));
    Rect::new(left, top, left + width, top + height)
}

/// 접근성 환경에서 커스텀 팝업을 사용할 수 있는지 나타냅니다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PopupRenderMode {
    Custom,
    Native,
}

/// 표준 툴팁 표시 요청을 커스텀 화면으로 대체할지 나타냅니다.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TooltipShowDecision {
    ShowCustomAndParkNative,
    ShowNative,
}

/// 접근성 정책과 커스텀 창 생성 결과를 조합해 표준 툴팁 억제 여부를 결정합니다.
pub(crate) const fn tooltip_show_decision(
    mode: PopupRenderMode,
    custom_render_succeeded: bool,
) -> TooltipShowDecision {
    if matches!(mode, PopupRenderMode::Custom) && custom_render_succeeded {
        TooltipShowDecision::ShowCustomAndParkNative
    } else {
        TooltipShowDecision::ShowNative
    }
}

/// Windows 기본 툴팁 종료 알림에서 커스텀 팝업도 닫을지 결정합니다.
///
/// 기본 툴팁의 자동 종료와 실제 포인터 이탈은 알림만으로 구분할 수 없으므로, 위젯의 hover 추적이
/// 유지되는 동안에는 커스텀 팝업을 보존합니다.
pub(crate) const fn should_hide_custom_popup_on_native_pop(widget_hovered: bool) -> bool {
    !widget_hovered
}

/// 고대비 또는 스크린리더 사용 시 Windows 기본 UI로 안전하게 폴백합니다.
pub(crate) const fn popup_render_mode(high_contrast: bool, screen_reader: bool) -> PopupRenderMode {
    if high_contrast || screen_reader {
        PopupRenderMode::Native
    } else {
        PopupRenderMode::Custom
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::windows::{
        ConsumptionPaceState, ConsumptionPaceView, ForecastView, UsageRowView, WidgetDataState,
    };
    use crate::{DailyUsage, UsageLevel};

    fn row(
        label: &str,
        used_percent: f64,
        display_percent: f64,
        reset_text: &str,
        forecast: ForecastView,
    ) -> UsageRowView {
        UsageRowView {
            label: label.to_owned(),
            used_percent,
            display_percent,
            percent_text: format!("{display_percent:.0}%"),
            reset_text: reset_text.to_owned(),
            level: UsageLevel::Stable,
            forecast,
        }
    }

    /// 실제 계정 없이 지면 렌더링·표현 테스트에서 재사용하는 고정 사용량입니다.
    pub(crate) fn ready_view() -> WidgetViewModel {
        WidgetViewModel {
            sessions: None,
            tooltip: Default::default(),
            usage_profile_label: "Work".to_owned(),
            primary: Some(row(
                "5h",
                12.0,
                88.0,
                "2026-08-11 15:00",
                ForecastView::Collecting {
                    line: "Collecting primary samples".to_owned(),
                },
            )),
            secondary: Some(row(
                "7d",
                34.4,
                65.6,
                "2026-08-18 10:23",
                ForecastView::ForecastAvailable {
                    line: "About 52% will remain".to_owned(),
                },
            )),
            status: "Healthy · Polling".to_owned(),
            last_success: "just now".to_owned(),
            is_stale: false,
            show_remaining_percent: true,
            taskbar_label: "7d".to_owned(),
            taskbar_tooltip: "legacy fallback".to_owned(),
            reset_credits_text: None,
            data_state: WidgetDataState::Ready,
            consumption_pace: ConsumptionPaceView {
                state: ConsumptionPaceState::Comfortable,
                compact: None,
                summary: "Usage pace: Comfortable".to_owned(),
                detail: Some("Used 2% over the last 2 hours".to_owned()),
            },
            daily_usage: vec![
                DailyUsage::from_parts(0, 5.0),
                DailyUsage::from_parts(1, 12.0),
            ],
            daily_token_usage: vec![
                crate::DailyTokenUsage::new("2026-08-17", 5_000),
                crate::DailyTokenUsage::new("2026-08-18", 12_000),
            ],
        }
    }

    /// 위젯과 팝업에서 러시아어 글꼴과 간격을 확인할 고정 사용량입니다.
    #[cfg(windows)]
    pub(crate) fn russian_ready_view() -> WidgetViewModel {
        let mut view = ready_view();
        view.usage_profile_label = "Рабочий профиль".to_owned();
        view.primary = Some(row(
            "5 ч",
            12.0,
            88.0,
            "11.08.2026 (вт) 15:00",
            ForecastView::Hidden,
        ));
        view.secondary = Some(row(
            "7 д",
            34.4,
            65.6,
            "18.08.2026 (вт) 10:23",
            ForecastView::ForecastAvailable {
                line: "К моменту сброса останется около 52%".to_owned(),
            },
        ));
        view.status = "Обновление данных".to_owned();
        view.last_success = "Данные получены 120 с назад".to_owned();
        view.consumption_pace.summary = "Темп расхода: низкий".to_owned();
        view.consumption_pace.detail =
            Some("За 2 часа использовано 2% · около 1% в час".to_owned());
        view
    }

    #[test]
    fn presentation_prefers_weekly_reset_and_forecast() {
        let presentation = usage_popup_presentation(&ready_view(), Language::English);

        assert_eq!(presentation.profile_label, "Work");
        assert_eq!(presentation.reset_text.as_deref(), Some("2026-08-18 10:23"));
        assert_eq!(presentation.reset_credits_text, None);
        assert_eq!(presentation.forecast_label, "Usage forecasting");
        assert_eq!(presentation.daily_usage_label, "Daily token usage");
        assert_eq!(presentation.daily_usage.len(), 2);
        assert_eq!(presentation.daily_usage[1].increase_percent(), 12.0);
        assert_eq!(presentation.daily_token_usage.len(), 2);
        assert_eq!(presentation.daily_token_usage[1].tokens, 12_000);
        assert_eq!(
            presentation.forecasts,
            vec![PopupForecastLine {
                label: "Weekly".to_owned(),
                detail: "About 52% will remain".to_owned(),
            }]
        );
    }

    #[test]
    fn selected_windows_and_forecast_are_independent() {
        let mut view = ready_view();
        view.tooltip.seven_days = false;
        view.tooltip.speed = false;
        let selected = usage_popup_presentation(&view, Language::English);
        assert_eq!(selected.rows.len(), 1);
        assert_eq!(selected.rows[0].label, "5h");
        assert_eq!(selected.lead_percent, "88%");
        assert_eq!(selected.reset_text.as_deref(), Some("2026-08-11 15:00"));
        assert!(selected.pace_summary.is_empty());
        assert!(selected.pace_detail.is_none());
        assert_eq!(selected.forecasts.len(), 1);

        view.tooltip.five_hours = false;
        view.tooltip.seven_days = true;
        view.tooltip.forecast = false;
        view.tooltip.speed = true;
        view.tooltip.basis = false;
        view.tooltip.reset_time = false;
        let selected = usage_popup_presentation(&view, Language::English);
        assert_eq!(selected.rows.len(), 1);
        assert_eq!(selected.rows[0].label, "7d");
        assert!(selected.rows[0].reset_text.is_empty());
        assert!(selected.reset_text.is_none());
        assert!(!selected.pace_summary.is_empty());
        assert!(selected.pace_detail.is_none());
        assert!(selected.forecasts.is_empty());
    }

    #[test]
    fn compact_weekly_pace_uses_only_enabled_parts_and_preserves_long_copy() {
        let mut view = ready_view();
        view.consumption_pace.compact =
            crate::localization::compact_pace_text(Language::Korean, "3시간", "1.2", "22", false);
        for (speed, forecast, basis, header, body) in [
            (
                true,
                true,
                true,
                "최근 3시간 기준",
                "시간당 1.2% 사용 · 초기화 시 22% 남을 전망",
            ),
            (true, false, false, "", "시간당 1.2% 사용"),
            (
                false,
                true,
                true,
                "최근 3시간 기준",
                "초기화 시 22% 남을 전망",
            ),
            (false, true, false, "", "초기화 시 22% 남을 전망"),
        ] {
            view.tooltip.speed = speed;
            view.tooltip.forecast = forecast;
            view.tooltip.basis = basis;
            let selected = usage_popup_presentation(&view, Language::Korean);
            assert_eq!(selected.compact_pace, Some((header.into(), body.into())));
            assert_eq!(!selected.pace_summary.is_empty(), speed);
            assert_eq!(selected.pace_detail.is_some(), speed && basis);
            assert_eq!(!selected.forecasts.is_empty(), forecast);
        }
    }

    #[test]
    fn compact_pace_requires_current_weekly_metrics_and_a_valid_selected_forecast() {
        let mut view = ready_view();
        let compact =
            |view: &WidgetViewModel| usage_popup_presentation(view, Language::English).compact_pace;
        assert!(compact(&view).is_none());
        view.consumption_pace.compact =
            crate::localization::compact_pace_text(Language::English, "2 hours", "1.5", "0", true);
        assert_eq!(
            compact(&view),
            Some((
                "Last 2 hours".into(),
                "1.5% used per hour · May run out before reset".into()
            ))
        );
        view.tooltip.pace = false;
        assert!(compact(&view).is_none());
        view.tooltip.pace = true;
        view.is_stale = true;
        assert!(compact(&view).is_none());
        view.is_stale = false;
        view.secondary.as_mut().unwrap().forecast = ForecastView::InsufficientActivity {
            line: "Not enough data".into(),
        };
        assert!(compact(&view).is_none());
        view.tooltip.forecast = false;
        assert!(compact(&view).is_some());
        view.secondary = None;
        assert!(compact(&view).is_none());
    }

    #[test]
    fn section_titles_follow_selected_period_and_pace_options_even_with_partial_data() {
        let mut view = ready_view();
        view.tooltip.token_total = true;
        let selected = usage_popup_presentation(&view, Language::Korean);
        assert_eq!(selected.graph_title, "최근 14일 토큰 사용량");
        assert_eq!(selected.graph_total.as_deref(), Some("17,000 토큰"));
        assert_eq!(selected.pace_title, "7일 한도 소비 속도·예측");
        assert!(selected.daily_usage_label.ends_with(" · 17,000 토큰"));

        view.tooltip.graph_week = true;
        view.daily_token_usage.clear();
        for (speed, forecast) in [(true, false), (false, true)] {
            view.tooltip.speed = speed;
            view.tooltip.forecast = forecast;
            let selected = usage_popup_presentation(&view, Language::English);
            assert_eq!(
                selected.pace_title,
                crate::localization::session_pace_title(Language::English, speed, forecast)
            );
            assert_eq!(
                selected.graph_title,
                crate::localization::session_graph_title(Language::English, 7)
            );
            assert!(selected.graph_total.is_none());
            assert_eq!(selected.daily_usage_label, "Daily token usage");
        }
    }

    #[test]
    fn graph_uses_latest_days_in_order_and_totals_only_displayed_tokens() {
        let mut view = ready_view();
        view.daily_token_usage = (1..=14)
            .map(|day| crate::DailyTokenUsage::new(format!("2026-08-{day:02}"), day))
            .collect();
        view.tooltip.graph_week = true;
        view.tooltip.token_total = true;
        let week = usage_popup_presentation(&view, Language::English);
        assert_eq!(week.graph_total.as_deref(), Some("77 tokens"));
        assert_eq!(week.daily_token_usage.len(), 7);
        assert_eq!(week.daily_token_usage[0].start_date, "2026-08-08");
        assert_eq!(week.daily_token_usage[6].start_date, "2026-08-14");
        assert!(week
            .daily_usage_label
            .ends_with(&crate::localization::localized_token_sum(
                Language::English,
                77
            )));
        view.tooltip.graph_week = false;
        view.tooltip.token_total = false;
        let all = usage_popup_presentation(&view, Language::English);
        assert_eq!(all.daily_token_usage.len(), 14);
        assert_eq!(all.daily_usage_label, "Daily token usage");
        assert!(all.graph_total.is_none());

        view.tooltip.graph = false;
        view.tooltip.token_total = true;
        let hidden = usage_popup_presentation(&view, Language::English);
        assert!(hidden.daily_token_usage.is_empty());
        assert!(hidden.graph_total.is_none());
    }

    #[test]
    fn presentation_uses_primary_reset_when_weekly_row_is_missing() {
        let mut view = ready_view();
        view.secondary = None;

        let presentation = usage_popup_presentation(&view, Language::English);

        assert_eq!(presentation.reset_text.as_deref(), Some("2026-08-11 15:00"));
        assert!(presentation.forecasts.is_empty());
    }

    #[test]
    fn allowance_header_preserves_display_mode_windows_and_stale_values() {
        let mut view = ready_view();
        let presentation = usage_popup_presentation(&view, Language::English);
        assert_eq!(presentation.lead_percent, "66%");
        assert_eq!(presentation.lead_label, "Remaining");
        assert_eq!(presentation.rows.len(), 2);
        assert_eq!(presentation.rows[0].label, "5h");
        assert_eq!(presentation.last_success, "just now");

        view.show_remaining_percent = false;
        view.secondary.as_mut().unwrap().percent_text = "34%".into();
        view.is_stale = true;
        view.data_state = WidgetDataState::Error;
        let stale = usage_popup_presentation(&view, Language::English);
        assert_eq!(stale.lead_percent, "34%");
        assert_eq!(stale.lead_label, "Current usage");
        assert!(stale.status.is_some());

        view.primary = None;
        view.secondary = None;
        let empty = usage_popup_presentation(&view, Language::English);
        assert_eq!(empty.lead_percent, "—");
        assert!(empty.rows.is_empty());
    }

    #[test]
    fn presentation_carries_reset_credit_summary_to_hover_popup() {
        let mut view = ready_view();
        view.reset_credits_text = Some("Full reset: 2 (expires 2026-08-20 10:00)".to_owned());

        let presentation = usage_popup_presentation(&view, Language::English);

        assert_eq!(
            presentation.reset_credits_text.as_deref(),
            Some("Full reset: 2 (expires 2026-08-20 10:00)")
        );
    }

    #[test]
    fn presentation_omits_reset_and_forecasts_when_no_usage_row_exists() {
        let mut view = ready_view();
        view.primary = None;
        view.secondary = None;
        view.data_state = WidgetDataState::Loading;

        let presentation = usage_popup_presentation(&view, Language::English);

        assert_eq!(presentation.reset_text, None);
        assert!(presentation.forecasts.is_empty());
    }

    #[test]
    fn popup_prefers_above_anchor_and_stays_inside_work_area() {
        let bounds = place_popup(
            Rect::new(1_800, 1_000, 1_900, 1_040),
            Rect::new(0, 0, 1_920, 1_080),
            (360, 500),
            8,
            8,
        );

        assert_eq!(bounds, Rect::new(1_552, 492, 1_912, 992));
    }

    #[test]
    fn popup_uses_below_anchor_when_above_has_insufficient_space() {
        let bounds = place_popup(
            Rect::new(20, 10, 120, 50),
            Rect::new(0, 0, 1_280, 720),
            (360, 500),
            8,
            8,
        );

        assert_eq!(bounds, Rect::new(20, 58, 380, 558));
        assert!(bounds.is_inside(Rect::new(8, 8, 1_272, 712)));
    }

    #[test]
    fn accessibility_modes_use_native_fallback() {
        assert_eq!(popup_render_mode(false, false), PopupRenderMode::Custom);
        assert_eq!(popup_render_mode(true, false), PopupRenderMode::Native);
        assert_eq!(popup_render_mode(false, true), PopupRenderMode::Native);
    }

    #[test]
    fn native_tooltip_is_parked_only_after_custom_render_succeeds() {
        assert_eq!(
            tooltip_show_decision(PopupRenderMode::Custom, true),
            TooltipShowDecision::ShowCustomAndParkNative
        );
        assert_eq!(
            tooltip_show_decision(PopupRenderMode::Custom, false),
            TooltipShowDecision::ShowNative
        );
        assert_eq!(
            tooltip_show_decision(PopupRenderMode::Native, true),
            TooltipShowDecision::ShowNative
        );
    }

    #[test]
    fn native_tooltip_autopop_keeps_custom_popup_while_widget_is_hovered() {
        assert!(!should_hide_custom_popup_on_native_pop(true));
        assert!(should_hide_custom_popup_on_native_pop(false));
    }

    #[test]
    fn light_and_dark_palettes_keep_one_accent_and_distinct_surfaces() {
        let light = popup_palette(true);
        let dark = popup_palette(false);

        assert_ne!(light.accent, dark.accent);
        assert_ne!(light.background, dark.background);
        assert_ne!(light.text, dark.text);
        assert_ne!(light.selection, dark.selection);
    }

    #[test]
    fn owner_draw_menu_uses_compact_rows_and_a_taller_info_banner() {
        assert_eq!(menu_item_height(MenuItemKind::Command), 32);
        assert_eq!(menu_item_height(MenuItemKind::Submenu), 32);
        assert_eq!(menu_item_height(MenuItemKind::Info), 40);
    }

    #[test]
    fn owner_draw_menu_width_has_readable_minimum_and_screen_safe_ceiling() {
        assert_eq!(menu_item_width(5), 220);
        assert_eq!(menu_item_width(30), 282);
        assert_eq!(menu_item_width(200), 520);
    }
}
