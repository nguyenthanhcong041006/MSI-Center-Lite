use std::collections::VecDeque;

use windows::Win32::Foundation::{COLORREF, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    CreatePen, DC_BRUSH, Ellipse, GetStockObject, HDC, NULL_PEN, PS_SOLID, Polygon, Polyline,
    SetDCBrushColor,
};

use crate::ui::gdi::{GdiObjGuard, SelectGuard};

pub const HISTORY_LEN: usize = 60;

#[derive(Debug, Clone, Default)]
pub struct TelemetryHistory {
    pub cpu_temps: VecDeque<u8>,
    pub fan1_rpms: VecDeque<u16>,
    pub fan2_rpms: VecDeque<u16>,
}

impl TelemetryHistory {
    pub fn push(&mut self, cpu_temp: Option<u8>, fans: &[u16], has_ec: bool) {
        if let Some(t) = cpu_temp {
            if self.cpu_temps.len() >= HISTORY_LEN {
                self.cpu_temps.pop_front();
            }
            self.cpu_temps.push_back(t);
        }
        if has_ec {
            if self.fan1_rpms.len() >= HISTORY_LEN {
                self.fan1_rpms.pop_front();
            }
            self.fan1_rpms.push_back(fans.first().copied().unwrap_or(0));
            if self.fan2_rpms.len() >= HISTORY_LEN {
                self.fan2_rpms.pop_front();
            }
            self.fan2_rpms.push_back(fans.get(1).copied().unwrap_or(0));
        }
    }
}

pub fn compute_rpm_y_max(fan1: &VecDeque<u16>, fan2: &VecDeque<u16>) -> u32 {
    let peak = fan1
        .iter()
        .chain(fan2.iter())
        .copied()
        .max()
        .unwrap_or(0) as u32;
    let min_max = 4000u32;
    if peak <= min_max {
        return min_max;
    }
    peak.div_ceil(2000) * 2000
}

pub fn format_rpm_tick(val: u32) -> String {
    if val == 0 {
        "0".to_string()
    } else if val.is_multiple_of(1000) {
        format!("{}k", val / 1000)
    } else {
        format!("{:.1}k", val as f32 / 1000.0)
    }
}

pub fn map_series_to_points(
    values: &[f32],
    max_points: usize,
    y_min: f32,
    y_max: f32,
    plot: RECT,
) -> Vec<POINT> {
    if values.is_empty() || max_points < 2 {
        return Vec::new();
    }
    let w = (plot.right - plot.left).max(1) as f32;
    let h = (plot.bottom - plot.top).max(1) as f32;
    let span = (y_max - y_min).max(1.0);
    let step_x = w / (max_points - 1) as f32;
    let start_idx = max_points.saturating_sub(values.len());

    values
        .iter()
        .enumerate()
        .map(|(i, &val)| {
            let x = plot.left as f32 + (start_idx + i) as f32 * step_x;
            let norm = ((val - y_min) / span).clamp(0.0, 1.0);
            let y = plot.bottom as f32 - norm * h;
            POINT {
                x: (x.round() as i32).clamp(plot.left, plot.right),
                y: (y.round() as i32).clamp(plot.top, plot.bottom),
            }
        })
        .collect()
}

pub fn map_u8_deque_to_points(
    values: &VecDeque<u8>,
    max_points: usize,
    y_min: f32,
    y_max: f32,
    plot: RECT,
) -> Vec<POINT> {
    if values.is_empty() || max_points < 2 {
        return Vec::new();
    }
    let w = (plot.right - plot.left).max(1) as f32;
    let h = (plot.bottom - plot.top).max(1) as f32;
    let span = (y_max - y_min).max(1.0);
    let step_x = w / (max_points - 1) as f32;
    let start_idx = max_points.saturating_sub(values.len());

    values
        .iter()
        .enumerate()
        .map(|(i, &val)| {
            let x = plot.left as f32 + (start_idx + i) as f32 * step_x;
            let norm = ((f32::from(val) - y_min) / span).clamp(0.0, 1.0);
            let y = plot.bottom as f32 - norm * h;
            POINT {
                x: (x.round() as i32).clamp(plot.left, plot.right),
                y: (y.round() as i32).clamp(plot.top, plot.bottom),
            }
        })
        .collect()
}

pub fn map_u16_deque_to_points(
    values: &VecDeque<u16>,
    max_points: usize,
    y_min: f32,
    y_max: f32,
    plot: RECT,
) -> Vec<POINT> {
    if values.is_empty() || max_points < 2 {
        return Vec::new();
    }
    let w = (plot.right - plot.left).max(1) as f32;
    let h = (plot.bottom - plot.top).max(1) as f32;
    let span = (y_max - y_min).max(1.0);
    let step_x = w / (max_points - 1) as f32;
    let start_idx = max_points.saturating_sub(values.len());

    values
        .iter()
        .enumerate()
        .map(|(i, &val)| {
            let x = plot.left as f32 + (start_idx + i) as f32 * step_x;
            let norm = ((f32::from(val) - y_min) / span).clamp(0.0, 1.0);
            let y = plot.bottom as f32 - norm * h;
            POINT {
                x: (x.round() as i32).clamp(plot.left, plot.right),
                y: (y.round() as i32).clamp(plot.top, plot.bottom),
            }
        })
        .collect()
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub fn draw_series(
    hdc: HDC,
    plot: RECT,
    pts: &[POINT],
    stroke: COLORREF,
    area_fill: Option<COLORREF>,
    line_width: i32,
    dot_r: i32,
) {
    if pts.is_empty() {
        return;
    }
    if pts.len() >= 2 {
        if let Some(fill_col) = area_fill {
            let mut poly = Vec::with_capacity(pts.len() + 2);
            poly.push(POINT {
                x: pts[0].x,
                y: plot.bottom,
            });
            poly.extend_from_slice(pts);
            poly.push(POINT {
                x: pts[pts.len() - 1].x,
                y: plot.bottom,
            });
            let brush = unsafe { GetStockObject(DC_BRUSH) };
            let null_pen = unsafe { GetStockObject(NULL_PEN) };
            let _sb = unsafe { SelectGuard::select(hdc, brush) };
            let _sp = unsafe { SelectGuard::select(hdc, null_pen) };
            unsafe {
                let _ = SetDCBrushColor(hdc, fill_col);
                let _ = Polygon(hdc, &poly);
            }
        }
        let pen = GdiObjGuard(unsafe { CreatePen(PS_SOLID, line_width, stroke) }.into());
        let _sp = unsafe { SelectGuard::select(hdc, pen.0) };
        let _ = unsafe { Polyline(hdc, pts) };
    }

    let last = pts[pts.len() - 1];
    let brush = unsafe { GetStockObject(DC_BRUSH) };
    let null_pen = unsafe { GetStockObject(NULL_PEN) };
    let _sb = unsafe { SelectGuard::select(hdc, brush) };
    let _sp = unsafe { SelectGuard::select(hdc, null_pen) };
    unsafe {
        let _ = SetDCBrushColor(hdc, stroke);
        let _ = Ellipse(
            hdc,
            last.x - dot_r,
            last.y - dot_r,
            last.x + dot_r,
            last.y + dot_r,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_rpm_ticks_without_truncating_halves() {
        assert_eq!(format_rpm_tick(0), "0");
        assert_eq!(format_rpm_tick(1500), "1.5k");
        assert_eq!(format_rpm_tick(3000), "3k");
        assert_eq!(format_rpm_tick(4500), "4.5k");
        assert_eq!(format_rpm_tick(6000), "6k");
    }

    #[test]
    fn auto_scales_rpm_chart_axis_cleanly() {
        let empty = VecDeque::new();
        assert_eq!(compute_rpm_y_max(&empty, &empty), 4000);
        assert_eq!(
            compute_rpm_y_max(&VecDeque::from([2900]), &VecDeque::from([3000])),
            4000
        );
        assert_eq!(
            compute_rpm_y_max(&VecDeque::from([4500]), &VecDeque::from([2000])),
            6000
        );
        assert_eq!(
            compute_rpm_y_max(&VecDeque::from([7619]), &VecDeque::from([6956])),
            8000
        );
    }

    #[test]
    fn maps_history_series_and_handles_edge_cases() {
        let plot = RECT {
            left: 100,
            top: 20,
            right: 500,
            bottom: 120,
        };
        assert!(map_series_to_points(&[], 5, 25.0, 100.0, plot).is_empty());
        assert!(map_series_to_points(&[50.0], 1, 25.0, 100.0, plot).is_empty());
        let pts = map_series_to_points(&[10.0, 150.0], 5, 25.0, 100.0, plot);
        assert_eq!(pts.len(), 2);
        assert_eq!(pts[0], POINT { x: 400, y: 120 });
        assert_eq!(pts[1], POINT { x: 500, y: 20 });
    }

    #[test]
    fn history_caps_at_sixty_samples_and_records_zero_rpm_when_ec_online() {
        let mut h = TelemetryHistory::default();
        for i in 0..75u8 {
            h.push(Some(40 + (i % 20)), &[2000 + u16::from(i) * 10], true);
        }
        assert_eq!(h.cpu_temps.len(), HISTORY_LEN);
        assert_eq!(h.fan1_rpms.len(), HISTORY_LEN);
        assert_eq!(h.fan2_rpms.len(), HISTORY_LEN);
        assert_eq!(h.fan1_rpms.back().copied(), Some(2740));

        // Fans dropping to 0 RPM (empty slice with EC online) must keep plotting 0 instead of freezing.
        h.push(Some(42), &[], true);
        assert_eq!(h.fan1_rpms.back().copied(), Some(0));
        assert_eq!(h.fan2_rpms.back().copied(), Some(0));

        // When EC is offline, do not append fake 0s.
        let prev_len = h.fan1_rpms.len();
        h.push(None, &[], false);
        assert_eq!(h.fan1_rpms.len(), prev_len);
    }
}
