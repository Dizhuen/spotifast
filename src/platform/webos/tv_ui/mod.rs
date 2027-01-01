//! 10-foot LG webOS 3.5 TV user interface matching upstream Spotifast's
//! dark palette, left library sidebar, top-right player droplet tab, all 8
//! application pages, and smooth slide-up gradient full-screen player.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use egui::epaint::{ColorImage, Mesh, Vertex};
use egui::{Align2, Color32, CornerRadius, Pos2, Rect, Stroke, TextureHandle, Vec2};

use crate::platform::webos::assets::{
    WEBOS_COVER_TEXTURE, WebOsShowcaseInfo, generate_sample_album_art,
};
use crate::platform::webos::input::{KeymapConfig, RemoteKey, TvAction};
use crate::platform::webos::live_bridge::{
    LiveCardItem, LiveCatalogSnapshot, LiveCommand, LiveItemKind, LiveLibrarySection,
    LiveSearchResults, LiveTrackItem, SleepSettings,
};
use crate::platform::webos::player_engine::RepeatMode;
use crate::platform::webos::tv_auth::{
    AUTH_SERVER_PORT, AuthUiSnapshot, QrMatrix, TvAuthCommand, detect_lan_ip_or_loopback,
};
use crate::theme::{self, Icon, Palette};

use crate::platform::webos::audio;
use crate::platform::webos::visualizer;

mod chrome;
#[cfg(test)]
mod crossfade_visual_100_tests;
mod layout;
pub use layout::TvLayoutMetrics;
mod droplet;
mod lyrics;
mod nav;
mod overlays;
mod pages;
mod paint;
mod player;
mod player_panels;
mod reachability;
mod search;
mod settings;
mod state;
#[cfg(test)]
mod tests;
mod timeline;
mod types;
mod vinyl;

use chrome::*;
use droplet::*;
use lyrics::*;
use overlays::*;
use pages::*;
pub use paint::extract_cover_gradient_colors;
use paint::*;
use player::*;
use player_panels::*;
pub use reachability::{ReachabilityProof, verify_reachability};
use search::*;
use settings::*;
pub use state::TvUiState;
use timeline::*;
use types::*;
pub use types::{
    CoverTextureMap, GRID_COLS, GRID_COUNT, LIB_ITEM_COUNT, LIBRARY_ENTRIES, LibraryChip,
    LibraryEntry, SAMPLE_TRACKS, ScheduledTrackTimer, TOTAL_FOCUS_ELEMENTS, TV_FOCUS_GREEN,
    TrackMenuAction, TrackMenuState, TrackMenuSubmodal, TvFocusId, TvPage, TvTrackItem,
};
use vinyl::*;

/// Renders the complete 10-foot LG webOS 3.5 TV UI:
/// - Original Spotifast left library sidebar (`#121417`, NO logo, clean to the bottom).
/// - Clean bottom edge (NO key legend, NO GLES/URL debug footer, NO bottom player bar).
/// - Top bar with `<` `>` nav, search pill, `Settings` gear, and top-right `TopPlayerDroplet`.
/// - All 7 browse pages (`Home`, `Search`, `Library`, `Playlist`, `Album`, `Artist`, `Settings`)
///   plus the smooth slide-up full-screen gradient `Player` sheet.
pub fn render_tv_ui(
    ui: &mut egui::Ui,
    palette: &Palette,
    _info: &WebOsShowcaseInfo<'_>,
    state: &mut TvUiState,
) {
    let screen = ui.max_rect();

    // Sleep Mode blanking fast path: 1 solid black quad, zero background overdraw.
    if state.sleep.screen_blanked {
        ui.painter()
            .rect_filled(screen, CornerRadius::ZERO, Color32::BLACK);
        return;
    }

    begin_deferred_covers();
    let modal_layer: u8 = if state.keymap_ui.capture_action.is_some() {
        3
    } else if let Some(ref menu) = state.track_menu {
        match menu.submodal {
            TrackMenuSubmodal::None => 1,
            TrackMenuSubmodal::PlaylistPicker { .. } => 2,
            _ => 3,
        }
    } else {
        0
    };
    begin_fluid_focus_frame(state.page, state.player_open, modal_layer);
    let covers = tv_cover_textures(ui.ctx(), state.is_live_active());
    let current_track = state.current_track();
    let current_cover = covers[state.current_track_idx % covers.len()].clone();

    let player_opaque = state.player_sheet_progress >= 0.999;

    // Only render the browse UI behind the player when the fullscreen player sheet is not opaque.
    if !player_opaque {
        // 1. Original Spotifast Left Sidebar (242px wide, #121417, clean to bottom).
        let sidebar_w = TvLayoutMetrics::from_rect(screen).sidebar_w;
        let sidebar_rect = Rect::from_min_max(
            screen.min,
            Pos2::new(screen.left() + sidebar_w, screen.bottom()),
        );
        render_original_sidebar(ui, palette, state, &covers, sidebar_rect);

        // 2. Main Area (TopBar + Active Page, clean to bottom edge).
        let main_rect = Rect::from_min_max(
            Pos2::new(sidebar_rect.right() + 22.0, screen.top() + 14.0),
            Pos2::new(screen.right() - 22.0, screen.bottom() - 14.0),
        );
        render_top_bar(ui, palette, state, &current_cover, main_rect);

        let raw_content_rect = Rect::from_min_max(
            Pos2::new(main_rect.left(), main_rect.top() + 68.0),
            main_rect.max,
        );
        let page_t = ease_out_cubic(state.page_trans_progress.clamp(0.0, 1.0));
        let slide_y = if state.page_trans_progress < 0.999 {
            16.0 * state.page_trans_dir * (1.0 - page_t)
        } else {
            0.0
        };
        let content_rect = raw_content_rect.translate(Vec2::new(0.0, slide_y));
        let mut content_ui =
            ui.new_child(egui::UiBuilder::new().max_rect(raw_content_rect.expand(8.0)));
        if state.page_trans_progress < 0.999 {
            content_ui.multiply_opacity(0.25 + 0.75 * page_t);
        }
        match state.page {
            TvPage::Home => {
                render_page_home(&mut content_ui, palette, state, &covers, content_rect)
            }
            TvPage::Playlist => {
                render_page_playlist(&mut content_ui, palette, state, &covers, content_rect)
            }
            TvPage::Album => {
                render_page_album(&mut content_ui, palette, state, &covers, content_rect)
            }
            TvPage::Artist => {
                render_page_artist(&mut content_ui, palette, state, &covers, content_rect)
            }
            TvPage::Search => {
                render_page_search(&mut content_ui, palette, state, &covers, content_rect)
            }
            TvPage::Library => {
                render_page_library(&mut content_ui, palette, state, &covers, content_rect)
            }
            TvPage::Settings => render_page_settings(&mut content_ui, palette, state, content_rect),
        }
        // Flush all browse covers in a single TextureId-sorted batch before player sheet.
        flush_deferred_covers(ui.painter());
    }

    // 3. Slide-Up Full-Screen Player Sheet.
    if state.player_sheet_progress > 0.001 {
        let eased = ease_out_cubic(state.player_sheet_progress);
        let y_offset = if player_opaque {
            0.0
        } else {
            screen.height() * (1.0 - eased)
        };
        // Only dim the exposed strip above the opaque sliding sheet (avoids fullscreen overdraw on Mali-400).
        if !player_opaque && y_offset > 0.5 {
            let exposed_top = Rect::from_min_max(
                screen.min,
                Pos2::new(screen.right(), screen.top() + y_offset),
            );
            let backdrop_alpha = (190.0 * eased).round().clamp(0.0, 255.0) as u8;
            ui.painter()
                .rect_filled(exposed_top, 0.0, Color32::from_black_alpha(backdrop_alpha));
        }

        let sheet_rect = Rect::from_min_size(
            Pos2::new(screen.left(), screen.top() + y_offset),
            screen.size(),
        );
        render_player_sheet(
            ui,
            palette,
            state,
            current_track,
            &current_cover,
            sheet_rect,
            44.0,
            26.0,
        );
        flush_deferred_covers(ui.painter());
    }

    // 4. When a modal overlay is open, suppress any background screen focus ring so it
    //    NEVER leaks over the backdrop or modal card; the modal itself registers fluid focus.
    let modal_active = modal_layer != 0;
    if modal_active {
        clear_fluid_focus_target();
    }

    // 5. Keymap button capture modal overlay (when user is binding a remote button).
    if let Some(target_action) = state.keymap_ui.capture_action {
        let fg = ui.ctx().layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("tv_keymap_capture_overlay"),
        ));
        fg.rect_filled(screen, 0.0, Color32::from_black_alpha(190));
        let card = Rect::from_center_size(screen.center(), Vec2::new(620.0, 210.0));
        fg.rect_filled(
            card,
            CornerRadius::same(18),
            Color32::from_rgb(0x18, 0x1B, 0x22),
        );
        fg.rect_stroke(
            card,
            CornerRadius::same(18),
            Stroke::new(2.0, TV_FOCUS_GREEN),
            egui::StrokeKind::Inside,
        );
        fg.text(
            Pos2::new(card.center().x, card.top() + 48.0),
            Align2::CENTER_CENTER,
            "Нажмите любую кнопку на пульте",
            theme::bold(24.0),
            palette.text,
        );
        fg.text(
            Pos2::new(card.center().x, card.center().y + 2.0),
            Align2::CENTER_CENTER,
            format!("Действие: «{}»", target_action.label_ru()),
            theme::semibold(18.0),
            TV_FOCUS_GREEN,
        );
        fg.text(
            Pos2::new(card.center().x, card.bottom() - 42.0),
            Align2::CENTER_CENTER,
            "Можно назначать несколько кнопок на одно действие",
            theme::regular(14.5),
            palette.secondary,
        );
    }

    // 5b. Track Context Menu overlay (long-press OK on active track / player).
    if state.track_menu.is_some() {
        render_track_context_menu_overlay(ui, palette, state, screen);
    }

    // 5c. Top-most Fluid Focus Ring (above browse/player, or above modal on Order::Tooltip).
    paint_fluid_focus_overlay(ui.ctx(), screen, modal_active);

    // 6. Floating status toast pill (timer armed/fired, key bound, etc.).
    if let Some((ref msg, rem)) = state.status_toast {
        let toast_wait = if rem < 0.5 { 66 } else { 250 };
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(toast_wait));
        let alpha = (rem / 0.45).clamp(0.0, 1.0);
        let a = (alpha * 235.0).round() as u8;
        let fg = ui.ctx().layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("tv_status_toast"),
        ));
        let pill_w = (msg.chars().count() as f32 * 9.6 + 44.0).clamp(240.0, 740.0);
        let pill = Rect::from_center_size(
            Pos2::new(screen.center().x, screen.top() + 42.0),
            Vec2::new(pill_w, 42.0),
        );
        fg.rect_filled(
            pill,
            CornerRadius::same(21),
            Color32::from_rgba_unmultiplied(18, 22, 28, a),
        );
        fg.rect_stroke(
            pill,
            CornerRadius::same(21),
            Stroke::new(1.5, Color32::from_rgba_unmultiplied(29, 185, 84, a)),
            egui::StrokeKind::Inside,
        );
        fg.text(
            pill.center(),
            Align2::CENTER_CENTER,
            truncate_chars(msg, 64),
            theme::semibold(15.5),
            Color32::from_white_alpha(a),
        );
    }
}
