//! Centralized TV viewport layout metrics (1080p / 720p responsive scaling).

use egui::Rect;

#[derive(Debug, Clone, Copy)]
pub struct TvLayoutMetrics {
    pub sidebar_w: f32,
    pub droplet_w: f32,
    pub timeline_droplet_w: f32,
    pub album_col_x: f32,
    pub max_title_chars: usize,
    pub max_album_chars: usize,
}

impl TvLayoutMetrics {
    pub fn from_rect(rect: Rect) -> Self {
        let w = rect.width().max(640.0);
        let scale = (w / 1280.0).clamp(0.75, 1.5);
        Self {
            sidebar_w: (242.0 * scale).clamp(210.0, 290.0),
            droplet_w: (296.0 * scale).clamp(240.0, 360.0),
            timeline_droplet_w: (264.0 * scale).clamp(220.0, 320.0),
            album_col_x: rect.left() + w * 0.44,
            max_title_chars: if w >= 1200.0 { 44 } else { 32 },
            max_album_chars: if w >= 1200.0 { 32 } else { 22 },
        }
    }
}
