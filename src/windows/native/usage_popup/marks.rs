//! 세션과 프로젝트를 나타내는 14 논리 픽셀 크기의 선 아이콘입니다.

use super::{Rect, HDC};
use crate::SessionKind;
use windows::Win32::Graphics::Gdi::{
    GetPixel, SetDIBitsToDevice, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS,
};

/// 단색 배경 위의 정사각형에 아이콘을 그립니다. 메모리 DC의 펜·브러시는 변경하지 않습니다.
pub(super) fn paint(dc: HDC, rect: Rect, kind: Option<SessionKind>, color: u32) {
    const MAX_EDGE: usize = 14 * 6;
    let size = rect.width().min(rect.height());
    if !(1..=MAX_EDGE as i32).contains(&size) {
        return;
    }
    let left = rect.left + (rect.width() - size) / 2;
    let top = rect.top + (rect.height() - size) / 2;
    // SAFETY: 호출자가 그리기 동안 유효한 메모리 DC와 그 안의 빈 칸을 제공합니다.
    let background = unsafe { GetPixel(dc, left, top) }.0;
    if background == u32::MAX {
        return;
    }
    let mut pixels = [0u32; MAX_EDGE * MAX_EDGE];
    let scale = size as f32 / 14.0;
    for y in 0..size {
        for x in 0..size {
            let px = (x as f32 + 0.5) / scale;
            let py = (y as f32 + 0.5) / scale;
            // 선의 가장자리에서 물리 픽셀 하나의 폭만큼 배경과 섞습니다.
            let alpha = (0.5 - distance(kind, px, py) * scale).clamp(0.0, 1.0);
            let channel = |shift: u32| {
                let base = ((background >> shift) & 255) as f32;
                let ink = ((color >> shift) & 255) as f32;
                (base + (ink - base) * alpha).round() as u32
            };
            // COLORREF는 낮은 바이트가 빨강이고 32비트 DIB는 파랑입니다.
            pixels[(y * size + x) as usize] = channel(0) << 16 | channel(8) << 8 | channel(16);
        }
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let edge = size as u32;
    // SAFETY: 상한 검사로 size²개의 32비트 픽셀을 보장하고 동기 호출 동안 버퍼를 유지합니다.
    unsafe {
        SetDIBitsToDevice(
            dc,
            left,
            top,
            edge,
            edge,
            0,
            0,
            0,
            edge,
            pixels.as_ptr().cast(),
            &info,
            DIB_RGB_COLORS,
        );
    }
}

/// 윤곽선 안쪽은 음수, 바깥쪽은 양수인 거리를 논리 픽셀로 구합니다.
fn distance(kind: Option<SessionKind>, x: f32, y: f32) -> f32 {
    let stroke = |ax: f32, ay: f32, bx: f32, by: f32| {
        let (dx, dy) = (bx - ax, by - ay);
        let t = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        (x - ax - dx * t).hypot(y - ay - dy * t) - 0.58
    };
    let Some(kind) = kind else {
        return stroke(1.5, 3.5, 5.5, 3.5)
            .min(stroke(5.5, 3.5, 7.5, 5.5))
            .min(stroke(1.5, 5.5, 12.5, 5.5))
            .min(stroke(12.5, 5.5, 12.5, 11.5))
            .min(stroke(12.5, 11.5, 1.5, 11.5))
            .min(stroke(1.5, 11.5, 1.5, 3.5));
    };
    let (dx, dy) = (x - 7.0, y - 7.0);
    let circle = (dx.hypot(dy) - 5.5).abs() - 0.52;
    let mark = match kind {
        SessionKind::Running => (5.2 - x).max(0.5 * (x - 10.0) + 0.866 * dy.abs()),
        SessionKind::Checking => stroke(6.5, 4.0, 6.5, 7.0).min(stroke(6.5, 7.0, 9.0, 8.5)),
        SessionKind::Completed => stroke(4.0, 7.0, 6.0, 9.0).min(stroke(6.0, 9.0, 10.0, 5.0)),
        SessionKind::Interrupted => dx.abs().max(dy.abs()) - 2.0,
        SessionKind::Failed => stroke(7.0, 4.0, 7.0, 7.4).min(dx.hypot(y - 9.8) - 0.85),
    };
    circle.min(mark)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_marks_keep_their_color_and_stay_inside_each_slot() {
        let kinds = [
            None,
            Some(SessionKind::Running),
            Some(SessionKind::Checking),
            Some(SessionKind::Completed),
            Some(SessionKind::Interrupted),
            Some(SessionKind::Failed),
        ];
        crate::windows::test_render::surface("session-marks", 180, 46, |dc| {
            // SAFETY: 테스트 표면의 전체 범위를 해당 표면의 DC에 채웁니다.
            unsafe { super::super::fill(dc, Rect::new(0, 0, 180, 46), 0) };
            for (i, kind) in kinds.into_iter().enumerate() {
                for (top, size) in [(1, 14), (17, 28)] {
                    let left = i as i32 * 30 + 1;
                    let rect = Rect::new(left, top, left + size, top + size);
                    paint(dc, rect, kind, 0xff);
                    let mut red = 0;
                    for y in top - 1..=rect.bottom {
                        for x in left - 1..=rect.right {
                            // SAFETY: 테스트 표면에 포함된 픽셀만 DC의 수명 안에서 읽습니다.
                            let pixel = unsafe { GetPixel(dc, x, y) }.0;
                            if x < left || y < top || x == rect.right || y == rect.bottom {
                                assert_eq!(pixel, 0);
                            }
                            assert!(pixel <= 0xff);
                            red += usize::from(pixel > 127);
                        }
                    }
                    assert!(red >= 20);
                }
            }
        });
    }
}
