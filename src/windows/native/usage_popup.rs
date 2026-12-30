//! 작업 표시줄 사용량 상세 팝업의 Win32 렌더링입니다.

use std::io;

mod marks;

use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{COLORREF, HINSTANCE, HWND, POINT, RECT, SIZE},
        Graphics::Gdi::{
            CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DeleteDC,
            DeleteObject, DrawTextW, FillRect, GetDC, GetMonitorInfoW, MonitorFromWindow,
            ReleaseDC, SelectObject, SetBkMode, SetTextColor, BITMAPINFO, BITMAPINFOHEADER,
            BLENDFUNCTION, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
            DIB_RGB_COLORS, DRAW_TEXT_FORMAT, DT_CALCRECT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT,
            DT_NOPREFIX, DT_RIGHT, DT_RTLREADING, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK,
            FF_SWISS, FW_NORMAL, FW_SEMIBOLD, HDC, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST,
            OUT_DEFAULT_PRECIS, TRANSPARENT,
        },
        UI::{
            HiDpi::GetDpiForWindow,
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowRect, LoadCursorW,
                RegisterClassW, ShowWindow, UpdateLayeredWindow, CS_DROPSHADOW, IDC_ARROW,
                SW_SHOWNA, ULW_ALPHA, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
                WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
            },
        },
    },
};

use crate::windows::{
    popup::{
        place_popup, popup_palette, PopupPalette, UsagePopupPresentation, POPUP_WIDTH_LOGICAL,
    },
    widget::{logical_to_physical, Rect},
};

const USAGE_POPUP_CLASS: PCWSTR = w!("CodexUsageMonitor.UsagePopup.v1");
const DAILY_USAGE_CHART_HEIGHT_LOGICAL: i32 = 38;
const DAILY_USAGE_DATE_GAP_LOGICAL: i32 = 4;
const DAILY_USAGE_DATE_HEIGHT_LOGICAL: i32 = 16;
const DAILY_USAGE_DATE_WIDTH_LOGICAL: i32 = 44;
const WRAPPED_TEXT_FALLBACK_HEIGHT_LOGICAL: i32 = 80;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextStyle {
    Meta,
    Label,
    Body,
    Headline,
    Side,
    Elapsed,
    Period,
    Error,
    Project,
    SessionName,
    SessionStatus(crate::SessionKind),
}

impl TextStyle {
    fn size(self) -> i32 {
        match self {
            Self::Meta
            | Self::Project
            | Self::SessionStatus(_)
            | Self::Side
            | Self::Elapsed
            | Self::Period => 12,
            Self::Label => 14,
            Self::Body | Self::Error | Self::SessionName => 13,
            Self::Headline => 18,
        }
    }

    fn weight(self) -> i32 {
        if matches!(
            self,
            Self::Label | Self::Headline | Self::Project | Self::SessionStatus(_)
        ) {
            FW_SEMIBOLD.0 as i32
        } else {
            FW_NORMAL.0 as i32
        }
    }

    fn single_line(self) -> bool {
        matches!(
            self,
            Self::Project
                | Self::SessionName
                | Self::SessionStatus(_)
                | Self::Elapsed
                | Self::Side
                | Self::Headline
        )
    }
}

struct TextBlockLayout {
    text: String,
    rect: Rect,
    style: TextStyle,
}

struct UsageMeterLayout {
    rect: Rect,
    fraction: f64,
    risk: crate::windows::ProfileUsageStatus,
}

struct PopupLayout {
    width: i32,
    height: i32,
    blocks: Vec<TextBlockLayout>,
    icons: Vec<(Rect, Option<crate::SessionKind>)>,
    rules: Vec<Rect>,
    meters: Vec<UsageMeterLayout>,
    daily_usage: Option<Rect>,
}

/// 두 한도 기간을 같은 너비로 나누고 좁은 화면에서는 세로로 쌓습니다.
fn popup_columns(width: i32, dpi: u32, rtl: bool) -> (Rect, Rect, bool) {
    let padding = logical_to_physical(20, dpi);
    let full = Rect::new(padding, 0, width - padding, 0);
    if width < logical_to_physical(340, dpi) {
        return (full, full, false);
    }
    let gap = logical_to_physical(20, dpi);
    let column = (full.width() - gap) / 2;
    let (a, b) = split_end(full, column, full.width() - column * 2, rtl);
    (a, b, true)
}

/// 읽기 방향의 끝에서 고정 폭을 예약합니다. 이름이 길어도 시간과 상태를 덮지 않습니다.
fn split_end(area: Rect, side: i32, gap: i32, rtl: bool) -> (Rect, Rect) {
    if rtl {
        let edge = area.left + side;
        (
            Rect::new(edge + gap, 0, area.right, 0),
            Rect::new(area.left, 0, edge, 0),
        )
    } else {
        let edge = area.right - side;
        (
            Rect::new(area.left, 0, edge - gap, 0),
            Rect::new(edge, 0, area.right, 0),
        )
    }
}

/// 팝업에서 실제로 켜진 영역 사이에만 구분선을 넣습니다. 긴 번역과 좁은 화면은 줄을 바꿉니다.
/// compact에서는 설명·그래프를 줄이되 세션의 상태와 시각, 한도와 초기화 정보는 보존합니다.
fn allowance_layout(
    presentation: &UsagePopupPresentation,
    width: i32,
    dpi: u32,
    rtl: bool,
    compact: bool,
    mut measure: impl FnMut(&str, i32, TextStyle) -> i32,
) -> PopupLayout {
    use crate::localization as text;
    let scale = |v| logical_to_physical(v, dpi);
    let full = Rect::new(scale(20), 0, width - scale(20), 0);
    let mut blocks = Vec::new();
    let mut icons = Vec::new();
    let mut meters = Vec::new();
    let mut rules = Vec::new();
    let mut add = |s: &str, area: Rect, y: &mut i32, style: TextStyle| {
        if s.is_empty() {
            return;
        }
        let h = if style.single_line() {
            match style {
                TextStyle::Side => scale(20),
                TextStyle::Headline => scale(24),
                TextStyle::Project => scale(20),
                _ => scale(if compact { 20 } else { 26 }),
            }
        } else {
            measure(s, area.width().max(1), style).max(scale(style.size() + 6))
        };
        blocks.push(TextBlockLayout {
            text: s.to_owned(),
            rect: Rect::new(area.left, *y, area.right, *y + h),
            style,
        });
        *y += h;
    };
    let mut first = true;
    let mut section = |y: &mut i32| {
        if !first {
            *y += scale(if compact { 5 } else { 9 });
            rules.push(Rect::new(full.left, *y, full.right, *y + scale(1)));
            *y += scale(if compact { 6 } else { 10 });
        }
        first = false;
    };
    let header = |title: &str,
                  detail: &str,
                  y: &mut i32,
                  put: &mut dyn FnMut(&str, Rect, &mut i32, TextStyle)| {
        if detail.is_empty() || width < scale(300) {
            put(title, full, y, TextStyle::Label);
            put(detail, full, y, TextStyle::Side);
        } else {
            let (main, side) = split_end(full, scale(136).min(full.width() * 2 / 5), scale(8), rtl);
            let mut other = *y;
            put(title, main, y, TextStyle::Label);
            put(detail, side, &mut other, TextStyle::Side);
            *y = (*y).max(other);
        }
    };
    let mut top = scale(12);
    let options = presentation.tooltip;
    if let Some(panel) = &presentation.sessions {
        section(&mut top);
        header(&panel.heading, &panel.more, &mut top, &mut add);
        if !panel.lines.is_empty() {
            top += scale(4);
        }
        for line in &panel.lines {
            let offset = if line.nested { scale(17) } else { 0 };
            let icon_left = if rtl {
                full.right - offset - scale(14)
            } else {
                full.left + offset
            };
            let line_height = if line.kind.is_none() || compact {
                20
            } else {
                26
            };
            let icon_top = top + (scale(line_height) - scale(14)) / 2;
            icons.push((
                Rect::new(
                    icon_left,
                    icon_top,
                    icon_left + scale(14),
                    icon_top + scale(14),
                ),
                line.kind,
            ));
            let mut row = full;
            if rtl {
                row.right = icon_left - scale(7);
            } else {
                row.left = icon_left + scale(21);
            }
            if let Some(kind) = line.kind {
                let stacked = row.width() < scale(196);
                let (name, info) = if stacked {
                    (row, full)
                } else {
                    split_end(row, scale(130), scale(6), rtl)
                };
                let (status, time) = split_end(info, scale(51), scale(5), rtl);
                let mut baseline = top;
                add(&line.label, name, &mut top, TextStyle::SessionName);
                if stacked {
                    baseline = top;
                }
                let mut time_top = baseline;
                add(
                    &line.status,
                    status,
                    &mut baseline,
                    TextStyle::SessionStatus(kind),
                );
                add(&line.elapsed, time, &mut time_top, TextStyle::Elapsed);
                top = top.max(baseline).max(time_top);
            } else {
                add(&line.label, row, &mut top, TextStyle::Project);
            }
        }
    }
    let account = options.limits || options.pace || options.graph;
    if account && !options.limits {
        section(&mut top);
        add(&presentation.profile_label, full, &mut top, TextStyle::Meta);
    }
    if options.limits {
        section(&mut top);
        let title = text::popup_limit_title(
            presentation.language,
            presentation.remaining,
            &presentation.lead_label,
        );
        header(title, &presentation.profile_label, &mut top, &mut add);
    }
    if let Some(status) = presentation.status.as_ref().filter(|_| account) {
        top += scale(3);
        let style = if presentation.data_state == crate::windows::WidgetDataState::Error {
            TextStyle::Error
        } else {
            TextStyle::Body
        };
        add(status, full, &mut top, style);
        add(&presentation.last_success, full, &mut top, TextStyle::Meta);
    }
    if options.limits {
        top += scale(3);
        if presentation.rows.is_empty() {
            add(
                &presentation.lead_percent,
                full,
                &mut top,
                TextStyle::Headline,
            );
        }
        let (leading, trailing, wide) = popup_columns(width, dpi, rtl);
        let pair = wide && presentation.rows.len() == 2;
        let mut bottom = top;
        for (index, row) in presentation.rows.iter().enumerate() {
            let area = if !pair {
                full
            } else if index == 0 {
                leading
            } else {
                trailing
            };
            let (label, value) = split_end(area, scale(63), scale(4), rtl);
            let mut left = top + scale(3);
            let mut right = top;
            add(&row.label, label, &mut left, TextStyle::Period);
            add(&row.percent_text, value, &mut right, TextStyle::Headline);
            let y = left.max(right) + scale(3);
            let track = Rect::new(area.left, y, area.right, y + scale(4));
            meters.push(UsageMeterLayout {
                rect: track,
                fraction: if row.display_percent.is_finite() {
                    row.display_percent.clamp(0.0, 100.0) / 100.0
                } else {
                    0.0
                },
                risk: crate::windows::ProfileUsageStatus::from_used_percent(row.used_percent),
            });
            let mut end = track.bottom;
            if !row.reset_text.is_empty() {
                end += scale(4);
                let reset = text::popup_reset(
                    presentation.language,
                    &presentation.reset_label,
                    &row.reset_text,
                );
                add(&reset, area, &mut end, TextStyle::Meta);
            }
            bottom = bottom.max(end);
            if !pair {
                top = bottom + scale(6);
            }
        }
        top = bottom;
        if let Some(credits) = &presentation.reset_credits_text {
            top += scale(3);
            add(credits, full, &mut top, TextStyle::Meta);
        }
    }
    let has_pace = !presentation.pace_summary.is_empty()
        || !presentation.forecasts.is_empty()
        || !options.limits;
    if options.pace && has_pace {
        section(&mut top);
        if let Some((basis, detail)) = &presentation.compact_pace {
            header(&presentation.pace_title, basis, &mut top, &mut add);
            top += scale(4);
            add(detail, full, &mut top, TextStyle::Period);
        } else {
            add(&presentation.pace_title, full, &mut top, TextStyle::Label);
            top += scale(3);
            add(
                &presentation.pace_summary,
                full,
                &mut top,
                TextStyle::Period,
            );
            if let Some(detail) = presentation.pace_detail.as_ref().filter(|_| !compact) {
                add(detail, full, &mut top, TextStyle::Meta);
            }
            for forecast in &presentation.forecasts {
                if forecast.detail != presentation.pace_summary {
                    add(&forecast.detail, full, &mut top, TextStyle::Period);
                }
            }
            if presentation.pace_summary.is_empty() && presentation.forecasts.is_empty() {
                add(
                    crate::localized_text(
                        crate::LocalizationKey::Unavailable,
                        presentation.language,
                    ),
                    full,
                    &mut top,
                    TextStyle::Meta,
                );
            }
        }
    }
    let daily_usage = if options.graph && !compact && !presentation.daily_token_usage.is_empty() {
        section(&mut top);
        header(
            &presentation.graph_title,
            presentation.graph_total.as_deref().unwrap_or_default(),
            &mut top,
            &mut add,
        );
        top += scale(7);
        let chart = Rect::new(
            full.left,
            top,
            full.right,
            top + daily_usage_chart_height(dpi),
        );
        top = chart.bottom;
        if options.dates {
            top += scale(DAILY_USAGE_DATE_GAP_LOGICAL + DAILY_USAGE_DATE_HEIGHT_LOGICAL);
        }
        Some(chart)
    } else {
        if options.graph && !options.limits && presentation.daily_token_usage.is_empty() {
            section(&mut top);
            add(
                &format!(
                    "{} · {}",
                    presentation.daily_usage_label,
                    crate::localized_text(
                        crate::LocalizationKey::Unavailable,
                        presentation.language
                    )
                ),
                full,
                &mut top,
                TextStyle::Meta,
            );
        }
        None
    };
    if !account && presentation.sessions.is_none() {
        add(
            crate::localized_text(crate::LocalizationKey::Unavailable, presentation.language),
            full,
            &mut top,
            TextStyle::Meta,
        );
    }
    PopupLayout {
        width,
        height: top + scale(12),
        blocks,
        icons,
        rules,
        meters,
        daily_usage,
    }
}

fn daily_usage_chart_height(dpi: u32) -> i32 {
    logical_to_physical(DAILY_USAGE_CHART_HEIGHT_LOGICAL, dpi)
}

fn daily_date_indices(count: usize) -> Vec<usize> {
    match count {
        0 => Vec::new(),
        1..=3 => (0..count).collect(),
        count => vec![0, count / 2, count - 1],
    }
}

fn daily_date_text_format(rtl: bool) -> DRAW_TEXT_FORMAT {
    let direction = if rtl {
        DT_RTLREADING
    } else {
        DRAW_TEXT_FORMAT(0)
    };
    DT_CENTER | DT_SINGLELINE | DT_VCENTER | direction | DT_NOPREFIX
}

fn daily_usage_bar_height(value: u64, maximum: u64, chart_height: i32) -> i32 {
    if value == 0 || maximum == 0 || chart_height <= 0 {
        return 0;
    }
    let ratio = value.min(maximum) as f64 / maximum as f64;
    ((f64::from(chart_height) * ratio).round() as i32).max(1)
}

/// 날짜 인덱스에 대응하는 물리 픽셀 열을 계산해 막대와 날짜가 같은 위치를 사용하게 합니다.
///
/// `area`를 `count`개로 나누고 `rtl`이면 순서를 뒤집습니다. 잘못된 인덱스나 면적이 없는
/// 열은 `None`을 반환하며, 나눗셈 나머지를 분산해 마지막 열까지 영역 안에 배치합니다.
fn daily_usage_slot(area: Rect, index: usize, count: usize, rtl: bool) -> Option<Rect> {
    if index >= count || area.width() <= 0 || area.height() <= 0 {
        return None;
    }
    let count = i64::from(i32::try_from(count).ok()?);
    let index = i64::try_from(index).ok()?;
    let visual_index = if rtl { count - 1 - index } else { index };
    let width = i64::from(area.width());
    let left = area.left + (width * visual_index / count) as i32;
    let right = area.left + (width * (visual_index + 1) / count) as i32;
    (left < right).then_some(Rect::new(left, area.top, right, area.bottom))
}

fn daily_date_bounds(area: Rect, slot: Rect, count: usize, dpi: u32) -> Rect {
    let width = logical_to_physical(DAILY_USAGE_DATE_WIDTH_LOGICAL, dpi)
        .min(area.width() / count.clamp(1, 3) as i32);
    let center = slot.left + slot.width() / 2;
    let left = (center - width / 2).clamp(area.left, area.right - width);
    Rect::new(left, area.top, left + width, area.bottom)
}

fn popup_render_size(requested: (i32, i32), bounds: Rect) -> Option<(i32, i32)> {
    (requested.0 > 0
        && requested.1 > 0
        && requested.0 <= bounds.width()
        && requested.1 <= bounds.height())
    .then_some(requested)
}

/// 상세 팝업 전용 창 클래스를 현재 프로세스에 등록합니다.
///
/// `instance`는 앱 모듈 인스턴스여야 합니다. 등록 실패 시 운영체제 오류를 반환하며 다른 UI
/// 클래스나 전역 상태는 변경하지 않습니다.
pub(super) unsafe fn register_class(instance: HINSTANCE) -> io::Result<()> {
    let class = WNDCLASSW {
        style: CS_DROPSHADOW,
        lpfnWndProc: Some(popup_proc),
        hInstance: instance,
        hCursor: LoadCursorW(None, IDC_ARROW).map_err(win_error)?,
        lpszClassName: USAGE_POPUP_CLASS,
        ..Default::default()
    };
    if RegisterClassW(&class) == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// 위젯에 고정된 비활성 상세 팝업을 만들고 렌더링합니다.
///
/// `owner`와 `widget`은 호출 동안 유효한 창이어야 합니다. 반환된 창은 호출자가
/// `destroy`로 닫아야 하며, 함수는 포커스를 이동하거나 UI 스레드 밖 I/O를 수행하지 않습니다.
pub(super) unsafe fn show(
    instance: HINSTANCE,
    owner: HWND,
    widget: HWND,
    presentation: &UsagePopupPresentation,
    light: bool,
    rtl: bool,
) -> io::Result<HWND> {
    let dpi = GetDpiForWindow(widget).max(96);
    let mut anchor = RECT::default();
    GetWindowRect(widget, &mut anchor).map_err(win_error)?;
    let monitor = MonitorFromWindow(widget, MONITOR_DEFAULTTONEAREST);
    let mut monitor_info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !GetMonitorInfoW(monitor, &mut monitor_info).as_bool() {
        return Err(io::Error::last_os_error());
    }
    let margin = logical_to_physical(12, dpi);
    let available_width = (monitor_info.rcWork.right - monitor_info.rcWork.left)
        .saturating_sub(margin.saturating_mul(2))
        .max(0);
    let width = logical_to_physical(POPUP_WIDTH_LOGICAL, dpi).min(available_width);
    if width < logical_to_physical(200, dpi) {
        return Err(io::Error::other("popup work area is too narrow"));
    }
    let height_limit = if presentation.sessions.is_some() {
        720
    } else {
        560
    };
    let max_height = logical_to_physical(height_limit, dpi).min(
        (monitor_info.rcWork.bottom - monitor_info.rcWork.top)
            .saturating_sub(margin.saturating_mul(2)),
    );
    let measure = |text: &str, width, style: TextStyle| {
        measure_wrapped_text_height(text, width, style.size(), style.weight(), dpi, rtl)
    };
    let mut layout = allowance_layout(presentation, width, dpi, rtl, false, measure);
    if layout.height > max_height {
        layout = allowance_layout(presentation, width, dpi, rtl, true, measure);
    }
    if layout.height > max_height {
        return Err(io::Error::other("popup content exceeds readable work area"));
    }
    let bounds = place_popup(
        Rect::new(anchor.left, anchor.top, anchor.right, anchor.bottom),
        Rect::new(
            monitor_info.rcWork.left,
            monitor_info.rcWork.top,
            monitor_info.rcWork.right,
            monitor_info.rcWork.bottom,
        ),
        (layout.width, layout.height),
        margin,
        logical_to_physical(8, dpi),
    );
    let render_size =
        popup_render_size((layout.width, layout.height), bounds).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "popup content does not fit the monitor work area",
            )
        })?;
    let title: Vec<u16> = presentation
        .profile_label
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let hwnd = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_TRANSPARENT,
        USAGE_POPUP_CLASS,
        PCWSTR(title.as_ptr()),
        WS_POPUP,
        bounds.left,
        bounds.top,
        bounds.width(),
        bounds.height(),
        Some(owner),
        None,
        Some(instance),
        None,
    )
    .map_err(win_error)?;
    if let Err(error) = render(
        hwnd,
        presentation,
        popup_palette(light),
        dpi,
        rtl,
        &layout,
        render_size,
    ) {
        let _ = DestroyWindow(hwnd);
        return Err(error);
    }
    let _ = ShowWindow(hwnd, SW_SHOWNA);
    Ok(hwnd)
}

/// 표시 중인 상세 팝업을 닫습니다. 이미 닫힌 기본 핸들은 무시합니다.
pub(super) unsafe fn destroy(hwnd: HWND) {
    if hwnd != HWND::default() {
        let _ = DestroyWindow(hwnd);
    }
}

unsafe extern "system" fn popup_proc(
    hwnd: HWND,
    message: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    DefWindowProcW(hwnd, message, wparam, lparam)
}

/// 줄바꿈 문구를 현재 DPI와 글꼴로 측정해 필요한 실제 높이를 반환합니다.
///
/// `value`는 표시할 문구이고 `text_width`는 물리 픽셀 단위의 최대 너비입니다. 빈 문구는 0을
/// 반환합니다. 화면 DC 또는 글꼴 측정이 실패하면 문구가 잘리지 않도록 보수적인 4줄 높이를
/// 사용하며, 생성한 GDI 객체와 DC는 호출 안에서 정리합니다.
unsafe fn measure_wrapped_text_height(
    value: &str,
    text_width: i32,
    font_size: i32,
    font_weight: i32,
    dpi: u32,
    rtl: bool,
) -> i32 {
    if value.is_empty() {
        return 0;
    }
    let fallback = logical_to_physical(WRAPPED_TEXT_FALLBACK_HEIGHT_LOGICAL, dpi);
    let dc = GetDC(None);
    if dc == HDC::default() {
        return fallback;
    }

    let font = popup_font(value, font_size, font_weight, dpi);
    let old_font = SelectObject(dc, font);
    let mut text: Vec<u16> = value.encode_utf16().collect();
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: text_width.max(1),
        bottom: 0,
    };
    let measured = DrawTextW(
        dc,
        &mut text,
        &mut rect,
        wrapped_text_format(rtl) | DT_CALCRECT,
    );
    SelectObject(dc, old_font);
    let _ = DeleteObject(font);
    let _ = ReleaseDC(None, dc);

    if measured > 0 {
        measured
    } else {
        fallback
    }
}

unsafe fn render(
    hwnd: HWND,
    presentation: &UsagePopupPresentation,
    palette: PopupPalette,
    dpi: u32,
    rtl: bool,
    layout: &PopupLayout,
    render_size: (i32, i32),
) -> io::Result<()> {
    let pixel_count = usize::try_from(render_size.0)
        .ok()
        .and_then(|width| {
            usize::try_from(render_size.1)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid popup bitmap size"))?;
    let screen_dc = GetDC(None);
    if screen_dc.is_invalid() {
        return Err(io::Error::last_os_error());
    }
    let memory_dc = CreateCompatibleDC(Some(screen_dc));
    if memory_dc.is_invalid() {
        let _ = ReleaseDC(None, screen_dc);
        return Err(io::Error::last_os_error());
    }
    let bitmap_info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: render_size.0,
            biHeight: -render_size.1,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    let bitmap = match CreateDIBSection(
        Some(memory_dc),
        &bitmap_info,
        DIB_RGB_COLORS,
        &mut bits,
        None,
        0,
    ) {
        Ok(bitmap) => bitmap,
        Err(error) => {
            let _ = DeleteDC(memory_dc);
            let _ = ReleaseDC(None, screen_dc);
            return Err(win_error(error));
        }
    };
    if bitmap.is_invalid() || bits.is_null() {
        if !bitmap.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
        }
        let _ = DeleteDC(memory_dc);
        let _ = ReleaseDC(None, screen_dc);
        return Err(io::Error::last_os_error());
    }
    let old_bitmap = SelectObject(memory_dc, HGDIOBJ(bitmap.0));
    paint_content(
        memory_dc,
        presentation,
        palette,
        dpi,
        rtl,
        layout,
        render_size,
    );
    apply_surface_alpha(
        std::slice::from_raw_parts_mut(bits.cast::<u32>(), pixel_count),
        render_size.0,
        render_size.1,
        logical_to_physical(8, dpi),
    );
    let source = POINT { x: 0, y: 0 };
    let size = SIZE {
        cx: render_size.0,
        cy: render_size.1,
    };
    let blend = BLENDFUNCTION {
        BlendOp: 0,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: 1,
    };
    let result = UpdateLayeredWindow(
        hwnd,
        Some(screen_dc),
        None,
        Some(&size),
        Some(memory_dc),
        Some(&source),
        COLORREF(0),
        Some(&blend),
        ULW_ALPHA,
    )
    .map_err(win_error);
    SelectObject(memory_dc, old_bitmap);
    let _ = DeleteObject(HGDIOBJ(bitmap.0));
    let _ = DeleteDC(memory_dc);
    let _ = ReleaseDC(None, screen_dc);
    result
}

unsafe fn paint_content(
    dc: HDC,
    presentation: &UsagePopupPresentation,
    palette: PopupPalette,
    dpi: u32,
    rtl: bool,
    layout: &PopupLayout,
    render_size: (i32, i32),
) {
    let width = render_size.0;
    let height = render_size.1;
    fill(dc, Rect::new(0, 0, width, height), palette.background);
    let border = logical_to_physical(1, dpi).max(1);
    for rect in [
        Rect::new(0, 0, width, border),
        Rect::new(0, height - border, width, height),
        Rect::new(0, 0, border, height),
        Rect::new(width - border, 0, width, height),
    ] {
        fill(dc, rect, palette.border);
    }
    for &(rect, kind) in &layout.icons {
        marks::paint(dc, rect, kind, session_color(kind, palette));
    }
    for meter in &layout.meters {
        fill(dc, meter.rect, palette.separator);
        let fill_width = (f64::from(meter.rect.width()) * meter.fraction).round() as i32;
        let color = match meter.risk {
            crate::windows::ProfileUsageStatus::Healthy => palette.accent,
            crate::windows::ProfileUsageStatus::Warning => 0x0023_a6f5,
            crate::windows::ProfileUsageStatus::Critical => 0x005c_5cff,
        };
        let rect = if rtl {
            Rect::new(
                meter.rect.right - fill_width,
                meter.rect.top,
                meter.rect.right,
                meter.rect.bottom,
            )
        } else {
            Rect::new(
                meter.rect.left,
                meter.rect.top,
                meter.rect.left + fill_width,
                meter.rect.bottom,
            )
        };
        fill(dc, rect, color);
    }
    for rule in &layout.rules {
        fill(dc, *rule, palette.separator);
    }
    for block in &layout.blocks {
        let color = match block.style {
            TextStyle::Meta | TextStyle::Elapsed | TextStyle::Side | TextStyle::Project => {
                palette.secondary_text
            }
            TextStyle::Error => palette.danger,
            TextStyle::SessionStatus(kind) => session_color(Some(kind), palette),
            _ => palette.text,
        };
        draw_formatted_text(
            dc,
            &block.text,
            block.rect,
            popup_font(&block.text, block.style.size(), block.style.weight(), dpi),
            color,
            if block.style.single_line() {
                let trailing = matches!(
                    block.style,
                    TextStyle::Side | TextStyle::Elapsed | TextStyle::Headline
                );
                let align = if rtl != trailing { DT_RIGHT } else { DT_LEFT };
                let format = align | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX;
                if rtl {
                    format | DT_RTLREADING
                } else {
                    format
                }
            } else {
                wrapped_text_format(rtl)
            },
        );
    }
    if let Some(chart) = layout.daily_usage {
        paint_daily_usage(
            dc,
            &presentation.daily_token_usage,
            chart,
            palette,
            dpi,
            rtl,
        );
        if presentation.tooltip.dates {
            let date_top = chart.bottom + logical_to_physical(DAILY_USAGE_DATE_GAP_LOGICAL, dpi);
            paint_daily_dates(
                dc,
                &presentation.daily_token_usage,
                Rect::new(
                    chart.left,
                    date_top,
                    chart.right,
                    date_top + logical_to_physical(DAILY_USAGE_DATE_HEIGHT_LOGICAL, dpi),
                ),
                palette,
                dpi,
                rtl,
                presentation.language,
            );
        }
    }
}

fn session_color(kind: Option<crate::SessionKind>, palette: PopupPalette) -> u32 {
    use crate::SessionKind::*;
    match kind {
        Some(Running) => palette.accent,
        Some(Completed) => palette.success,
        Some(Failed) => palette.danger,
        Some(Checking) => {
            if palette.background == popup_palette(true).background {
                0x0000_598d
            } else {
                0x0070_c1ff
            }
        }
        _ => palette.secondary_text,
    }
}

unsafe fn paint_daily_usage(
    dc: HDC,
    daily_usage: &[crate::DailyTokenUsage],
    chart: Rect,
    palette: PopupPalette,
    dpi: u32,
    rtl: bool,
) {
    if daily_usage.is_empty() || chart.width() <= 0 || chart.height() <= 0 {
        return;
    }
    let maximum = daily_usage
        .iter()
        .map(|daily| daily.tokens)
        .max()
        .unwrap_or(0);
    let baseline_height = logical_to_physical(1, dpi).max(1);
    fill(
        dc,
        Rect::new(
            chart.left,
            chart.bottom.saturating_sub(baseline_height),
            chart.right,
            chart.bottom,
        ),
        palette.separator,
    );
    let gap = logical_to_physical(4, dpi).max(1);
    for (index, daily) in daily_usage.iter().enumerate() {
        let Some(slot) = daily_usage_slot(chart, index, daily_usage.len(), rtl) else {
            continue;
        };
        let gap = gap.min(slot.width() - 1);
        let height = daily_usage_bar_height(daily.tokens, maximum, chart.height());
        if height == 0 {
            continue;
        }
        let bar = Rect::new(
            slot.left + gap / 2,
            chart.bottom.saturating_sub(height),
            slot.right - (gap - gap / 2),
            chart.bottom,
        );
        let color = if index + 1 == daily_usage.len() {
            palette.accent
        } else if palette.background == popup_palette(true).background {
            0x00c9_9d75
        } else {
            0x00b4_8860
        };
        fill(dc, bar, color);
    }
}

unsafe fn paint_daily_dates(
    dc: HDC,
    daily_usage: &[crate::DailyTokenUsage],
    area: Rect,
    palette: PopupPalette,
    dpi: u32,
    rtl: bool,
    language: crate::Language,
) {
    let indices = daily_date_indices(daily_usage.len());
    if indices.is_empty() || area.width() <= 0 || area.height() <= 0 {
        return;
    }
    for index in indices {
        let Some(slot) = daily_usage_slot(area, index, daily_usage.len(), rtl) else {
            continue;
        };
        let label = crate::localization::localized_daily_date_label(
            &daily_usage[index].start_date,
            language,
        );
        draw_formatted_text(
            dc,
            &label,
            daily_date_bounds(area, slot, daily_usage.len(), dpi),
            number_font(11, dpi),
            palette.secondary_text,
            daily_date_text_format(rtl),
        );
    }
}

fn wrapped_text_format(rtl: bool) -> DRAW_TEXT_FORMAT {
    let alignment = if rtl {
        DT_RIGHT | DT_RTLREADING
    } else {
        DT_LEFT
    };
    alignment | DT_WORDBREAK | DT_NOPREFIX
}

unsafe fn fill(dc: HDC, rect: Rect, color: u32) {
    let brush = CreateSolidBrush(COLORREF(color));
    FillRect(
        dc,
        &RECT {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        },
        brush,
    );
    let _ = DeleteObject(HGDIOBJ(brush.0));
}

unsafe fn popup_font(text: &str, size: i32, weight: i32, dpi: u32) -> HGDIOBJ {
    let face = if text.chars().any(|c| ('가'..='힣').contains(&c)) {
        w!("Malgun Gothic")
    } else {
        w!("Segoe UI Variable")
    };
    HGDIOBJ(
        CreateFontW(
            -logical_to_physical(size, dpi),
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            u32::from(DEFAULT_PITCH.0 | FF_SWISS.0),
            face,
        )
        .0,
    )
}

unsafe fn number_font(size: i32, dpi: u32) -> HGDIOBJ {
    HGDIOBJ(
        CreateFontW(
            -logical_to_physical(size, dpi),
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            u32::from(DEFAULT_PITCH.0 | FF_SWISS.0),
            w!("Segoe UI"),
        )
        .0,
    )
}

unsafe fn draw_formatted_text(
    dc: HDC,
    value: &str,
    rect: Rect,
    font: HGDIOBJ,
    color: u32,
    format: DRAW_TEXT_FORMAT,
) {
    let old_font = SelectObject(dc, font);
    let _ = SetBkMode(dc, TRANSPARENT);
    let _ = SetTextColor(dc, COLORREF(color));
    let mut value: Vec<u16> = value.encode_utf16().collect();
    let mut rect = RECT {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    };
    let _ = DrawTextW(dc, &mut value, &mut rect, format);
    SelectObject(dc, old_font);
    let _ = DeleteObject(font);
}

fn rounded_surface_alpha(x: i32, y: i32, width: i32, height: i32, radius: i32) -> u8 {
    let radius = radius.max(1);
    let px = f64::from(x) + 0.5;
    let py = f64::from(y) + 0.5;
    let center_x = if x < radius {
        f64::from(radius)
    } else if x >= width - radius {
        f64::from(width - radius)
    } else {
        px
    };
    let center_y = if y < radius {
        f64::from(radius)
    } else if y >= height - radius {
        f64::from(height - radius)
    } else {
        py
    };
    let distance = ((px - center_x).powi(2) + (py - center_y).powi(2)).sqrt();
    ((f64::from(radius) + 0.5 - distance).clamp(0.0, 1.0) * 255.0).round() as u8
}

fn apply_surface_alpha(pixels: &mut [u32], width: i32, height: i32, radius: i32) {
    for y in 0..height {
        for x in 0..width {
            let index = y as usize * width as usize + x as usize;
            let pixel = pixels[index];
            let coverage = rounded_surface_alpha(x, y, width, height, radius);
            if coverage == 0 {
                pixels[index] = 0;
                continue;
            }
            let alpha = coverage;
            let blue = (pixel & 0xff) * u32::from(alpha) / 255;
            let green = ((pixel >> 8) & 0xff) * u32::from(alpha) / 255;
            let red = ((pixel >> 16) & 0xff) * u32::from(alpha) / 255;
            pixels[index] = (u32::from(alpha) << 24) | (red << 16) | (green << 8) | blue;
        }
    }
}

fn win_error(_: windows::core::Error) -> io::Error {
    io::Error::last_os_error()
}

#[cfg(test)]
mod tests {
    use windows::Win32::Graphics::Gdi::{
        DT_CENTER, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_RTLREADING, DT_SINGLELINE, DT_VCENTER,
        DT_WORDBREAK,
    };

    use super::{
        allowance_layout, apply_surface_alpha, daily_date_bounds, daily_date_indices,
        daily_date_text_format, daily_usage_bar_height, daily_usage_slot, popup_columns,
        popup_render_size, rounded_surface_alpha, wrapped_text_format, TextStyle,
    };
    use crate::windows::widget::Rect;

    #[test]
    fn rounded_surface_keeps_center_opaque_and_corners_transparent() {
        assert_eq!(rounded_surface_alpha(50, 50, 100, 100, 14), 255);
        assert_eq!(rounded_surface_alpha(0, 0, 100, 100, 14), 0);
        assert!(rounded_surface_alpha(4, 4, 100, 100, 14) > 0);
    }

    #[test]
    fn long_detail_text_wraps_without_ellipsis_in_ltr_and_rtl() {
        assert_eq!(
            wrapped_text_format(false),
            DT_LEFT | DT_WORDBREAK | DT_NOPREFIX
        );
        assert_eq!(
            wrapped_text_format(true),
            DT_RIGHT | DT_RTLREADING | DT_WORDBREAK | DT_NOPREFIX
        );
    }

    #[test]
    fn allowance_columns_stack_on_narrow_screens_and_mirror_at_every_dpi() {
        for dpi in [96, 120, 144, 168, 192] {
            let scale = |value| crate::windows::widget::logical_to_physical(value, dpi);
            let (main, side, columns) = popup_columns(scale(440), dpi, false);
            assert!(columns);
            assert!(main.right < side.left);
            let (rtl_main, rtl_side, _) = popup_columns(scale(440), dpi, true);
            assert_eq!(main.width(), rtl_main.width());
            assert_eq!(side.width(), rtl_side.width());
            assert!(rtl_side.right < rtl_main.left);
            let (main, side, columns) = popup_columns(scale(280), dpi, false);
            assert!(!columns);
            assert_eq!(main, side);
        }
    }

    #[test]
    fn allowance_surface_is_opaque_even_on_colored_dark_paper() {
        let mut pixels = vec![0x00181a1b; 100 * 100];
        apply_surface_alpha(&mut pixels, 100, 100, 2);
        assert_eq!(pixels[50 * 100 + 50], 0xff181a1b);
        assert!(pixels[0] >> 24 < 255);
    }

    #[test]
    fn allowance_measured_layout_and_render_keep_content_inside_paper() {
        use crate::windows::popup::{
            popup_palette,
            tests::{ready_view, russian_ready_view},
            usage_popup_presentation,
        };
        for (language, rtl) in [
            (crate::Language::Korean, false),
            (crate::Language::English, false),
            (crate::Language::Arabic, true),
            (crate::Language::Russian, false),
        ] {
            let mut view = if language == crate::Language::Russian {
                russian_ready_view()
            } else {
                ready_view()
            };
            if language == crate::Language::Korean {
                view.usage_profile_label = "개인 프로필".into();
                view.consumption_pace.summary = "사용 속도 여유 · 최근 관측 기준".into();
                view.consumption_pace.detail =
                    Some("최근 2시간 동안 2% 사용 · 시간당 약 1%".into());
                view.secondary.as_mut().unwrap().forecast =
                    crate::windows::ForecastView::Collecting {
                        line: "예측에 필요한 표본을 수집하고 있습니다".into(),
                    };
                view.last_success = "마지막 성공 120초 전".into();
            }
            view.daily_token_usage = (1..=14)
                .map(|day| {
                    crate::DailyTokenUsage::new(
                        format!("2026-09-{day:02}"),
                        (day * 7919 % 25000) as u64,
                    )
                })
                .collect();
            let presentation = usage_popup_presentation(&view, language);
            for dpi in [96, 120, 144, 168, 192] {
                for logical_width in [280, 320, 400] {
                    let width = crate::windows::widget::logical_to_physical(logical_width, dpi);
                    for compact in [false, true] {
                        // SAFETY: 측정 함수는 자체 DC·글꼴을 소유하며 외부 계정이나 창을 사용하지 않습니다.
                        let layout = allowance_layout(
                            &presentation,
                            width,
                            dpi,
                            rtl,
                            compact,
                            |text, width, style: TextStyle| unsafe {
                                super::measure_wrapped_text_height(
                                    text,
                                    width,
                                    style.size(),
                                    style.weight(),
                                    dpi,
                                    rtl,
                                )
                            },
                        );
                        let paper = Rect::new(0, 0, width, layout.height);
                        for (index, block) in layout.blocks.iter().enumerate() {
                            assert!(block.rect.is_inside(paper));
                            assert!(layout.blocks[index + 1..]
                                .iter()
                                .all(|other| !block.rect.intersects(other.rect)));
                            assert!(layout
                                .rules
                                .iter()
                                .all(|rule| !block.rect.intersects(*rule)));
                        }
                        assert!(layout
                            .blocks
                            .iter()
                            .any(|block| block.text == presentation.lead_percent));
                        if dpi == 96 && logical_width == 400 && !compact {
                            for light in [true, false] {
                                crate::windows::test_render::surface(
                                    &format!("popup-{language:?}-{light}"),
                                    width,
                                    layout.height,
                                    |dc| unsafe {
                                        super::paint_content(
                                            dc,
                                            &presentation,
                                            popup_palette(light),
                                            dpi,
                                            rtl,
                                            &layout,
                                            (width, layout.height),
                                        );
                                    },
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn session_rows_are_bounded_mirrored_and_independent_of_usage_sections() {
        use crate::windows::popup::{popup_palette, tests::ready_view, usage_popup_presentation};
        use crate::{SessionKind, SessionLine, SessionPanel};

        let mut view = ready_view();
        view.usage_profile_label = "기본 계정".into();
        view.primary.as_mut().unwrap().label = "5시간".into();
        let week = view.secondary.as_mut().unwrap();
        week.label = "7일".into();
        week.forecast = crate::windows::ForecastView::ForecastAvailable {
            line: "초기화 시점에 약 52% 남을 전망".into(),
        };
        view.consumption_pace.summary = "소비 속도 여유".into();
        view.consumption_pace.detail = Some("최근 2시간 동안 2% 사용".into());
        view.last_success = "방금 업데이트".into();
        let mut lines = Vec::new();
        for (index, (name, status, kind)) in [
            ("툴팁 설정 개선", "진행 중", SessionKind::Running),
            ("메뉴 동작 확인", "완료", SessionKind::Completed),
            ("통합 테스트", "상태 미확인", SessionKind::Checking),
            ("목록 내보내기", "중단", SessionKind::Interrupted),
            (
                "문서 검토 및 프로젝트별 세션 그룹의 레이아웃과 간격 조정",
                "진행 중",
                SessionKind::Running,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            if index == 0 || index == 2 {
                lines.push(SessionLine {
                    label: if index == 0 { "CodexPeek" } else { "자료실" }.into(),
                    status: String::new(),
                    elapsed: String::new(),
                    kind: None,
                    nested: false,
                });
            }
            lines.push(SessionLine {
                label: name.into(),
                status: status.into(),
                elapsed: if index == 2 { "15분 전" } else { "방금" }.into(),
                kind: Some(kind),
                nested: index < 4,
            });
        }
        view.sessions = Some(std::sync::Arc::new(SessionPanel {
            heading: "이 PC의 세션 5개".into(),
            more: "2개 더 있음".into(),
            lines,
            badge: None,
        }));
        for flags in 0..8 {
            view.tooltip.limits = flags & 1 != 0;
            view.tooltip.pace = flags & 2 != 0;
            view.tooltip.graph = flags & 4 != 0;
            let presentation = usage_popup_presentation(&view, crate::Language::Korean);
            for (dpi, logical_width) in [(96, 400), (120, 200), (144, 280), (192, 320)] {
                let width = crate::windows::widget::logical_to_physical(logical_width, dpi);
                for rtl in [true, false] {
                    let layout =
                        allowance_layout(&presentation, width, dpi, rtl, false, |_, _, _| 0);
                    assert_eq!(layout.blocks[0].text, "이 PC의 세션 5개");
                    assert_eq!(!layout.meters.is_empty(), view.tooltip.limits);
                    assert_eq!(layout.icons.len(), 7);
                    assert_eq!(layout.daily_usage.is_some(), view.tooltip.graph);
                    let has_text = |s: &str| layout.blocks.iter().any(|block| block.text == s);
                    assert_eq!(has_text("남은 한도"), view.tooltip.limits);
                    assert_eq!(has_text(&presentation.pace_title), view.tooltip.pace);
                    assert_eq!(has_text(&presentation.pace_summary), view.tooltip.pace);
                    assert_eq!(has_text(&presentation.graph_title), view.tooltip.graph);
                    assert_eq!(has_text(&presentation.profile_label), flags != 0);
                    let paper = Rect::new(0, 0, width, layout.height);
                    let mut pairs = 0;
                    for (i, block) in layout.blocks.iter().enumerate() {
                        assert!(block.rect.is_inside(paper));
                        assert!(layout.blocks[i + 1..]
                            .iter()
                            .all(|other| !block.rect.intersects(other.rect)));
                        if matches!(block.style, TextStyle::SessionStatus(_)) {
                            let name = &layout.blocks[i - 1];
                            assert_eq!(name.style, TextStyle::SessionName);
                            let time = &layout.blocks[i + 1];
                            assert_eq!(time.style, TextStyle::Elapsed);
                            assert_eq!(time.rect.top, block.rect.top);
                            assert_eq!(time.rect.left < block.rect.left, rtl);
                            if logical_width == 200 {
                                assert_eq!(name.rect.bottom, block.rect.top);
                            } else {
                                assert_eq!(name.rect.top, block.rect.top);
                                assert_eq!(name.rect.left > block.rect.left, rtl);
                            }
                            pairs += 1;
                        }
                    }
                    assert_eq!(pairs, 5);
                    if dpi == 96 && !rtl && (flags == 0 || flags == 7) {
                        crate::windows::test_render::surface(
                            &format!("popup-sessions-{flags}"),
                            width,
                            layout.height,
                            |dc| unsafe {
                                super::paint_content(
                                    dc,
                                    &presentation,
                                    popup_palette(flags == 0),
                                    dpi,
                                    rtl,
                                    &layout,
                                    (width, layout.height),
                                );
                            },
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn grouped_activity_and_quota_card_render_in_both_themes() {
        use crate::windows::popup::{popup_palette, tests::ready_view, usage_popup_presentation};
        use crate::{Language, SessionKind, SessionLine, SessionPanel};
        let mut view = ready_view();
        view.usage_profile_label = "기본 Codex 계정".into();
        view.tooltip.token_total = true;
        let a = view.primary.as_mut().unwrap();
        a.label = "5시간".into();
        a.used_percent = 32.;
        a.display_percent = 68.;
        a.percent_text = "68%".into();
        a.reset_text = "오후 5:30".into();
        let b = view.secondary.as_mut().unwrap();
        b.label = "7일".into();
        b.used_percent = 58.;
        b.display_percent = 42.;
        b.percent_text = "42%".into();
        b.reset_text = "내일 오전 9시".into();
        view.consumption_pace.compact =
            crate::localization::compact_pace_text(Language::Korean, "3시간", "1.2", "22", false);
        view.daily_token_usage = [7, 14, 5, 13, 10, 21, 3, 2, 17, 9, 14, 20, 16, 11]
            .into_iter()
            .enumerate()
            .map(|(i, n)| crate::DailyTokenUsage::new(format!("2026-12-{}", 17 + i), n * 1000))
            .collect();
        let lines = [
            ("다온 2개", "", "", None, false),
            (
                "로그인 개선",
                "진행 중",
                "방금",
                Some(SessionKind::Running),
                true,
            ),
            (
                "검색 화면 수정",
                "최근 활동",
                "21초 전",
                Some(SessionKind::Checking),
                true,
            ),
            (
                "배포 문서 정리",
                "완료",
                "1분 전",
                Some(SessionKind::Completed),
                false,
            ),
        ]
        .into_iter()
        .map(|(name, status, elapsed, kind, nested)| SessionLine {
            label: name.into(),
            status: status.into(),
            elapsed: elapsed.into(),
            kind,
            nested,
        })
        .collect();
        view.sessions = Some(std::sync::Arc::new(SessionPanel {
            heading: "이 PC의 세션 6개".into(),
            more: "3개 더 있음".into(),
            badge: Some("진행 1".into()),
            lines,
        }));
        let p = usage_popup_presentation(&view, Language::Korean);
        for dpi in [96, 120, 144, 192] {
            let width = crate::windows::widget::logical_to_physical(400, dpi);
            // SAFETY: 아래의 메모리 DC와 테스트용 표면은 고정 예시 데이터만 사용합니다.
            let layout = allowance_layout(&p, width, dpi, false, false, |text, w, s| unsafe {
                super::measure_wrapped_text_height(text, w, s.size(), s.weight(), dpi, false)
            });
            assert_eq!(layout.rules.len(), 3);
            assert_eq!(layout.meters[0].rect.top, layout.meters[1].rect.top);
            assert!(layout
                .blocks
                .iter()
                .any(|b| Some(&b.text) == p.graph_total.as_ref()));
            assert!(layout.blocks.iter().any(|b| b.text == "최근 3시간 기준"));
            assert!(layout
                .icons
                .iter()
                .all(|(r, _)| layout.blocks.iter().all(|b| !b.rect.intersects(*r))));
            assert!(layout.height <= crate::windows::widget::logical_to_physical(460, dpi));
            for light in [true, false] {
                crate::windows::test_render::surface(
                    &format!("sessions-card-{dpi}-{light}"),
                    width,
                    layout.height,
                    |dc| unsafe {
                        super::paint_content(
                            dc,
                            &p,
                            popup_palette(light),
                            dpi,
                            false,
                            &layout,
                            (width, layout.height),
                        );
                    },
                );
            }
        }
    }

    #[test]
    fn graph_dates_release_space_and_forecast_can_stand_alone() {
        use crate::windows::popup::{tests::ready_view, usage_popup_presentation};
        let mut view = ready_view();
        view.tooltip.speed = false;
        view.tooltip.basis = false;
        view.tooltip.seven_days = false;
        view.tooltip.reset_time = false;
        let with_dates = usage_popup_presentation(&view, crate::Language::English);
        let before = allowance_layout(&with_dates, 400, 96, false, false, |_, _, _| 0);
        assert_eq!(before.meters.len(), 1);
        assert!(before
            .blocks
            .iter()
            .any(|block| block.text == with_dates.forecasts[0].detail));
        assert!(before
            .blocks
            .iter()
            .all(|block| block.text != view.consumption_pace.summary
                && !block.text.contains("2026-08-11")));
        view.tooltip.dates = false;
        let no_dates = usage_popup_presentation(&view, crate::Language::English);
        let after = allowance_layout(&no_dates, 400, 96, false, false, |_, _, _| 0);
        assert_eq!(before.daily_usage, after.daily_usage);
        assert_eq!(
            before.height - after.height,
            super::DAILY_USAGE_DATE_GAP_LOGICAL + super::DAILY_USAGE_DATE_HEIGHT_LOGICAL
        );
    }

    #[test]
    fn empty_graph_without_limits_does_not_invent_a_usage_row() {
        use crate::windows::popup::{tests::ready_view, usage_popup_presentation};
        let mut view = ready_view();
        view.tooltip.limits = false;
        view.tooltip.pace = false;
        view.daily_token_usage.clear();
        let presentation = usage_popup_presentation(&view, crate::Language::English);
        let layout = allowance_layout(&presentation, 400, 96, false, false, |_, _, _| 0);
        assert!(layout.meters.is_empty());
        assert!(layout.daily_usage.is_none());
        assert!(layout
            .blocks
            .iter()
            .any(|block| block.text.contains(&presentation.daily_usage_label)));
        assert!(!layout
            .blocks
            .iter()
            .any(|block| block.text == presentation.lead_percent));
    }

    #[test]
    fn daily_usage_bar_height_preserves_zero_and_scales_positive_values() {
        assert_eq!(daily_usage_bar_height(50, 100, 80), 40);
        assert_eq!(daily_usage_bar_height(0, 0, 80), 0);
        assert_eq!(daily_usage_bar_height(0, 100, 80), 0);
        assert_eq!(daily_usage_bar_height(1, u64::MAX, 80), 1);
        assert_eq!(daily_usage_bar_height(u64::MAX, u64::MAX, 80), 80);
        assert_eq!(daily_usage_bar_height(200, 100, 80), 80);
        assert_eq!(daily_usage_bar_height(50, 0, 80), 0);
        assert_eq!(daily_usage_bar_height(50, 100, 0), 0);
        assert_eq!(daily_usage_bar_height(50, 100, -1), 0);
    }

    #[test]
    fn allowance_keeps_each_reset_beside_its_window_and_risk_independent_of_display_mode() {
        use crate::windows::popup::{tests::ready_view, usage_popup_presentation};
        use crate::windows::ProfileUsageStatus;
        for remaining in [true, false] {
            let mut view = ready_view();
            view.show_remaining_percent = remaining;
            let row = view.secondary.as_mut().unwrap();
            row.used_percent = 95.0;
            row.display_percent = if remaining { 5.0 } else { 95.0 };
            row.percent_text = if remaining { "5%" } else { "95%" }.into();
            let presentation = usage_popup_presentation(&view, crate::Language::English);
            let layout = allowance_layout(&presentation, 400, 96, false, false, |_, _, style| {
                style.size() + 6
            });
            assert_eq!(layout.meters.len(), 2);
            assert_eq!(layout.meters[1].risk, ProfileUsageStatus::Critical);
            assert_eq!(
                layout.meters[1].fraction,
                if remaining { 0.05 } else { 0.95 }
            );
            for (index, row) in presentation.rows.iter().enumerate() {
                let value = layout
                    .blocks
                    .iter()
                    .find(|block| block.text == row.percent_text)
                    .unwrap();
                let reset = layout
                    .blocks
                    .iter()
                    .find(|block| block.text.ends_with(&row.reset_text))
                    .unwrap();
                assert!(value.rect.bottom <= layout.meters[index].rect.top);
                assert!(layout.meters[index].rect.bottom <= reset.rect.top);
                if let Some(next) = presentation.rows.get(index + 1) {
                    let next_value = layout
                        .blocks
                        .iter()
                        .find(|block| block.text == next.percent_text)
                        .unwrap();
                    assert_eq!(value.rect.top, next_value.rect.top);
                    assert!(layout.meters[index].rect.right < layout.meters[index + 1].rect.left);
                }
            }
        }
    }

    #[test]
    fn loading_and_error_surfaces_preserve_status_without_inventing_usage() {
        use crate::windows::popup::{tests::ready_view, usage_popup_presentation};
        use crate::windows::WidgetDataState;
        for state in [WidgetDataState::Loading, WidgetDataState::Error] {
            let mut view = ready_view();
            view.primary = None;
            view.secondary = None;
            view.daily_token_usage.clear();
            view.data_state = state;
            view.status = if state == WidgetDataState::Loading {
                "불러오는 중"
            } else {
                "사용량을 조회하지 못했습니다"
            }
            .into();
            let presentation = usage_popup_presentation(&view, crate::Language::Korean);
            let layout = allowance_layout(&presentation, 400, 96, false, false, |_, _, style| {
                style.size() + 6
            });
            assert!(layout.meters.is_empty());
            assert!(!layout
                .blocks
                .iter()
                .any(|b| b.text == presentation.pace_title));
            assert!(layout.daily_usage.is_none());
            let status = layout
                .blocks
                .iter()
                .find(|block| block.text == view.status)
                .unwrap();
            assert_eq!(
                status.style == TextStyle::Error,
                state == WidgetDataState::Error
            );
            for light in [true, false] {
                crate::windows::test_render::surface(
                    &format!("popup-{state:?}-{light}"),
                    400,
                    layout.height,
                    |dc| unsafe {
                        super::paint_content(
                            dc,
                            &presentation,
                            crate::windows::popup::popup_palette(light),
                            96,
                            false,
                            &layout,
                            (400, layout.height),
                        );
                    },
                );
            }
        }
    }

    #[test]
    fn daily_chart_columns_and_dates_stay_aligned_across_dpi_and_direction() {
        for dpi in [96, 120, 144, 192] {
            let width = crate::windows::widget::logical_to_physical(272, dpi);
            let area = Rect::new(20, 0, 20 + width, 28);
            let chart = area;
            for count in [1, 2, 3, 5, 14] {
                for rtl in [false, true] {
                    let mut labels = Vec::new();
                    for index in 0..count {
                        let slot = daily_usage_slot(chart, index, count, rtl).unwrap();
                        let mirrored =
                            daily_usage_slot(chart, count - 1 - index, count, !rtl).unwrap();
                        assert_eq!(slot, mirrored);
                        assert!(slot.is_inside(area));
                        if daily_date_indices(count).contains(&index) {
                            let label = daily_date_bounds(area, slot, count, dpi);
                            assert!(label.is_inside(area));
                            let center = slot.left + slot.width() / 2;
                            assert!(label.left <= center && center <= label.right);
                            // 첫날·마지막 날은 날짜가 영역 밖으로 나가지 않도록 안쪽으로 붙입니다.
                            assert!(
                                label.left == area.left
                                    || label.right == area.right
                                    || label.left + label.width() / 2 == center
                            );
                            assert!(labels.iter().all(|other| !label.intersects(*other)));
                            labels.push(label);
                        }
                    }
                }
            }
        }
        let tiny = Rect::new(0, 0, 5, 10);
        for rtl in [false, true] {
            let slots: Vec<_> = (0..14)
                .filter_map(|index| daily_usage_slot(tiny, index, 14, rtl))
                .collect();
            assert_eq!(slots.len(), 5);
            assert!(slots.iter().all(|slot| slot.is_inside(tiny)));
        }
        assert_eq!(daily_usage_slot(tiny, 0, 0, false), None);
        assert_eq!(daily_usage_slot(tiny, 14, 14, false), None);
        assert_eq!(daily_usage_slot(Rect::new(0, 0, 0, 10), 0, 1, false), None);
    }

    #[test]
    fn daily_date_labels_choose_at_most_three_evenly_spaced_days() {
        assert_eq!(daily_date_indices(0), Vec::<usize>::new());
        assert_eq!(daily_date_indices(1), vec![0]);
        assert_eq!(daily_date_indices(2), vec![0, 1]);
        assert_eq!(daily_date_indices(5), vec![0, 2, 4]);
    }

    #[test]
    fn daily_date_label_keeps_month_and_day_compact() {
        use crate::{localization::localized_daily_date_label, Language};

        assert_eq!(
            localized_daily_date_label("2026-08-19", Language::English),
            "08/19"
        );
        assert_eq!(
            localized_daily_date_label("2026-08-19T00:00:00Z", Language::Russian),
            "19.08"
        );
        assert_eq!(
            localized_daily_date_label("invalid", Language::Russian),
            "invalid"
        );
    }

    #[test]
    fn daily_date_text_is_centered_and_transparent() {
        assert_eq!(
            daily_date_text_format(false),
            DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX
        );
        assert_eq!(
            daily_date_text_format(true),
            DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_RTLREADING | DT_NOPREFIX
        );
    }

    #[test]
    fn oversized_content_uses_the_native_fallback_instead_of_clipping() {
        assert_eq!(
            popup_render_size((360, 800), Rect::new(0, 0, 360, 480)),
            None
        );
        assert_eq!(
            popup_render_size((360, 480), Rect::new(0, 0, 360, 480)),
            Some((360, 480))
        );
    }
}
