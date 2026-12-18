use super::*;

#[inline]
pub(super) fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    1.0 - inv * inv * inv
}

pub(super) fn format_mm_ss(secs: u32) -> String {
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

pub(super) fn tinted_album_art(size: u32, accent_rgb: [u8; 3]) -> ColorImage {
    let base = generate_sample_album_art(size);
    let [w, h] = base.resolution();
    let mut pixels = base.pixels().to_vec();
    let [ar, ag, ab] = accent_rgb;
    for (idx, px) in pixels.iter_mut().enumerate() {
        let x = idx % w;
        let y = idx / w;
        let nx = x as f32 / w.max(1) as f32;
        let ny = y as f32 / h.max(1) as f32;
        let blend = 0.34 * (0.35 + 0.65 * nx * (1.0 - 0.3 * ny));
        let r = (f32::from(px.r()) * (1.0 - blend) + f32::from(ar) * blend).round() as u8;
        let g = (f32::from(px.g()) * (1.0 - blend) + f32::from(ag) * blend).round() as u8;
        let b = (f32::from(px.b()) * (1.0 - blend) + f32::from(ab) * blend).round() as u8;
        *px = Color32::from_rgba_premultiplied(r, g, b, px.a());
    }
    ColorImage::new([w, h], pixels)
}

pub(super) fn ascii_contains_ignore_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if haystack.is_ascii() && needle.is_ascii() {
        let h = haystack.as_bytes();
        let n = needle.as_bytes();
        return h.len() >= n.len() && h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n));
    }
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

pub(super) fn tv_cover_textures(ctx: &egui::Context, signed_in: bool) -> Arc<Vec<TextureHandle>> {
    let needed = if signed_in { 1 } else { GRID_COUNT };
    let id = egui::Id::unique("webos_tv_album_covers_v4_arc");
    if let Some(existing) = ctx.data(|d| d.get_temp::<Arc<Vec<TextureHandle>>>(id))
        && existing.len() >= needed
    {
        return existing;
    }
    let mut handles: Vec<TextureHandle> = ctx
        .data(|d| d.get_temp::<Arc<Vec<TextureHandle>>>(id))
        .map(|a| (*a).clone())
        .unwrap_or_else(|| Vec::with_capacity(needed));
    for (idx, item) in SAMPLE_TRACKS
        .iter()
        .enumerate()
        .take(needed)
        .skip(handles.len())
    {
        let image = tinted_album_art(256, item.accent_rgb);
        let handle = ctx.load_texture(format!("webos-tv-cover-{idx}"), image, WEBOS_COVER_TEXTURE);
        handles.push(handle);
    }
    let arc = Arc::new(handles);
    ctx.data_mut(|d| d.insert_temp(id, Arc::clone(&arc)));
    arc
}

pub(super) fn paint_liked_songs_tile(
    ui: &mut egui::Ui,
    rect: Rect,
    corner_radius: CornerRadius,
    heart_size: f32,
) {
    let painter = ui.painter();
    painter.rect_filled(rect, corner_radius, Color32::from_rgb(0x45, 0x27, 0xA0));
    let top_left = Color32::from_rgb(0x52, 0x35, 0xE8);
    let bottom_right = Color32::from_rgb(0x88, 0xB8, 0xE6);
    let mut mesh = Mesh::default();
    mesh.vertices.push(Vertex {
        pos: rect.left_top(),
        uv: Pos2::ZERO,
        color: top_left,
    });
    mesh.vertices.push(Vertex {
        pos: rect.right_top(),
        uv: Pos2::ZERO,
        color: Color32::from_rgb(0x63, 0x5B, 0xEB),
    });
    mesh.vertices.push(Vertex {
        pos: rect.left_bottom(),
        uv: Pos2::ZERO,
        color: Color32::from_rgb(0x5E, 0x6A, 0xE8),
    });
    mesh.vertices.push(Vertex {
        pos: rect.right_bottom(),
        uv: Pos2::ZERO,
        color: bottom_right,
    });
    mesh.indices.extend_from_slice(&[0, 1, 2, 1, 3, 2]);
    painter.add(egui::Shape::mesh(mesh));
    theme::paint_icon(ui, Icon::HeartFilled, rect, heart_size, Color32::WHITE);
}

pub(super) struct FluidFocusState {
    pub(super) current: Option<Rect>,
    pub(super) target: Option<Rect>,
    pub(super) target_clip: Rect,
    pub(super) cur_radius: [f32; 4],
    pub(super) tgt_radius: [f32; 4],
    pub(super) animating: bool,
    pub(super) seen_this_frame: bool,
    pub(super) last_page: Option<TvPage>,
    pub(super) last_player_open: bool,
    pub(super) last_modal_layer: u8,
    pub(super) pending_dt: f32,
}

impl Default for FluidFocusState {
    pub(super) fn default() -> Self {
        Self {
            current: None,
            target: None,
            target_clip: Rect::EVERYTHING,
            cur_radius: [0.0; 4],
            tgt_radius: [0.0; 4],
            animating: false,
            seen_this_frame: false,
            last_page: None,
            last_player_open: false,
            last_modal_layer: 0,
            pending_dt: 0.0,
        }
    }
}

thread_local! {
    static FLUID_FOCUS: std::cell::RefCell<FluidFocusState> =
        std::cell::RefCell::new(FluidFocusState::default());
}

pub(super) fn tick_fluid_focus(dt: f32) {
    FLUID_FOCUS.with(|cell| {
        let mut st = cell.borrow_mut();
        // Accumulate real dt so `paint_fluid_focus_overlay` steps immediately on the
        // same frame that `paint_focus_ring` registers the new target (zero 1-frame lag).
        st.pending_dt = (st.pending_dt + dt.max(0.0)).min(0.05);
    });
}

/// Deferred rounded-cover quad queued during UI layout and flushed in a
/// `TextureId`-sorted pass so Mali-400 MP GLES 2.0 does not thrash between the
/// FontAtlas and per-card cover textures on every single card (slashes draw calls 3x-4x).
#[derive(Clone, Copy)]
pub(super) struct DeferredCover {
    pub(super) rect: Rect,
    pub(super) clip_rect: Rect,
    pub(super) texture_id: egui::TextureId,
    pub(super) corner_radius: u8,
    pub(super) alpha: u8,
}

thread_local! {
    static DEFERRED_COVERS: std::cell::RefCell<Vec<DeferredCover>> =
        std::cell::RefCell::new(Vec::with_capacity(48));
}

pub(super) fn begin_deferred_covers() {
    DEFERRED_COVERS.with(|cell| cell.borrow_mut().clear());
}

pub(super) fn paint_tv_cover(
    ui: &mut egui::Ui,
    rect: Rect,
    texture_id: egui::TextureId,
    corner_radius: f32,
) {
    if !ui.is_rect_visible(rect) {
        return;
    }
    let clip_rect = ui.clip_rect();
    if !rect.intersects(clip_rect) {
        return;
    }
    let alpha = (ui.opacity().clamp(0.0, 1.0) * 255.0).round() as u8;
    if alpha == 0 {
        return;
    }
    let radius = corner_radius.round().clamp(0.0, 255.0) as u8;
    DEFERRED_COVERS.with(|cell| {
        cell.borrow_mut().push(DeferredCover {
            rect,
            clip_rect,
            texture_id,
            corner_radius: radius,
            alpha,
        });
    });
}

pub(super) fn flush_deferred_covers(painter: &egui::Painter) {
    DEFERRED_COVERS.with(|cell| {
        let mut list = cell.borrow_mut();
        if list.is_empty() {
            return;
        }
        // Sort by TextureId then clip_rect so identical textures & clips merge into one draw call.
        list.sort_unstable_by_key(|c| {
            (
                c.texture_id,
                c.clip_rect.min.x.to_bits(),
                c.clip_rect.min.y.to_bits(),
                c.clip_rect.max.x.to_bits(),
                c.clip_rect.max.y.to_bits(),
            )
        });
        let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        for item in list.drain(..) {
            painter.with_clip_rect(item.clip_rect).add(
                egui::epaint::RectShape::filled(
                    item.rect,
                    CornerRadius::same(item.corner_radius),
                    Color32::from_white_alpha(item.alpha),
                )
                .with_texture(item.texture_id, uv),
            );
        }
    });
}

pub(super) fn begin_fluid_focus_frame(page: TvPage, player_open: bool, modal_layer: u8) {
    FLUID_FOCUS.with(|cell| {
        let mut st = cell.borrow_mut();
        st.seen_this_frame = false;
        if st.last_page != Some(page)
            || st.last_player_open != player_open
            || st.last_modal_layer != modal_layer
        {
            st.last_page = Some(page);
            st.last_player_open = player_open;
            st.last_modal_layer = modal_layer;
            st.current = None;
            st.target = None;
            st.animating = false;
        }
    });
}

/// Clears any focus target registered by background pages before painting a modal overlay
/// so underlying focus rings NEVER bleed through or overlap modal cards.
pub(super) fn clear_fluid_focus_target() {
    FLUID_FOCUS.with(|cell| {
        let mut st = cell.borrow_mut();
        st.seen_this_frame = false;
        st.target = None;
    });
}

pub(super) fn fluid_focus_is_animating() -> bool {
    FLUID_FOCUS.with(|cell| cell.borrow().animating)
}

/// Registers the focused element's bounds for the top-most foreground focus overlay.
/// Actual drawing happens at the end of `render_tv_ui` on `Order::Foreground` so the
/// focus ring is NEVER occluded behind album covers, sibling cards, or scroll panels.
pub(super) fn paint_focus_ring(
    painter: &egui::Painter,
    rect: Rect,
    corner_radius: CornerRadius,
    focused: bool,
    _id_source: impl std::hash::Hash + std::fmt::Debug,
) {
    // Zero-cost fast path: skip all unfocused elements immediately (saves 40-60 Memory lookups/frame).
    if !focused {
        return;
    }
    let tgt_r = [
        f32::from(corner_radius.nw),
        f32::from(corner_radius.ne),
        f32::from(corner_radius.sw),
        f32::from(corner_radius.se),
    ];
    FLUID_FOCUS.with(|cell| {
        let mut st = cell.borrow_mut();
        st.target = Some(rect);
        st.target_clip = painter.clip_rect();
        st.tgt_radius = tgt_r;
        st.seen_this_frame = true;
        if let Some(cur) = st.current {
            let max_delta = (cur.min.x - rect.min.x)
                .abs()
                .max((cur.min.y - rect.min.y).abs())
                .max((cur.max.x - rect.max.x).abs())
                .max((cur.max.y - rect.max.y).abs());
            if max_delta >= 0.45 {
                st.animating = true;
            }
        }
    });
}

/// Advances and paints the single fluid focus ring strictly ABOVE all covers, cards,
/// sidebars, and panels on `egui::Order::Foreground`.
pub(super) fn paint_fluid_focus_overlay(ctx: &egui::Context, screen: Rect, above_modal: bool) {
    let fallback_dt = ctx.input(|i| i.stable_dt).clamp(1.0 / 240.0, 0.05);
    let draw_data = FLUID_FOCUS.with(|cell| {
        let mut st = cell.borrow_mut();
        let dt = if st.pending_dt > 0.0 {
            let d = st.pending_dt;
            st.pending_dt = 0.0;
            d.clamp(1.0 / 240.0, 0.05)
        } else {
            fallback_dt
        };
        if !st.seen_this_frame {
            st.animating = false;
            return None;
        }
        let tgt = st.target?;
        let cur = match st.current {
            Some(c) if (c.center() - tgt.center()).length() <= 900.0 => c,
            _ => {
                st.current = Some(tgt);
                st.cur_radius = st.tgt_radius;
                st.animating = false;
                tgt
            }
        };
        // Snappy exponential glide (~83 ms to 95%): fluid yet always keeps up with rapid D-pad navigation.
        let k = (1.0 - (-dt * 36.0).exp()).clamp(0.0, 1.0);
        let lerp = |a: f32, b: f32| a + (b - a) * k;
        let next = Rect::from_min_max(
            Pos2::new(lerp(cur.min.x, tgt.min.x), lerp(cur.min.y, tgt.min.y)),
            Pos2::new(lerp(cur.max.x, tgt.max.x), lerp(cur.max.y, tgt.max.y)),
        );
        for i in 0..4 {
            st.cur_radius[i] = lerp(st.cur_radius[i], st.tgt_radius[i]);
        }
        let max_delta = (next.min.x - tgt.min.x)
            .abs()
            .max((next.min.y - tgt.min.y).abs())
            .max((next.max.x - tgt.max.x).abs())
            .max((next.max.y - tgt.max.y).abs());
        let (final_rect, animating) = if max_delta < 0.45 {
            st.current = Some(tgt);
            st.cur_radius = st.tgt_radius;
            st.animating = false;
            (tgt, false)
        } else {
            st.current = Some(next);
            st.animating = true;
            (next, true)
        };
        let draw_r = CornerRadius {
            nw: st.cur_radius[0].round().clamp(0.0, 255.0) as u8,
            ne: st.cur_radius[1].round().clamp(0.0, 255.0) as u8,
            sw: st.cur_radius[2].round().clamp(0.0, 255.0) as u8,
            se: st.cur_radius[3].round().clamp(0.0, 255.0) as u8,
        };
        let clip = if animating {
            screen
        } else {
            st.target_clip.expand(6.0).intersect(screen)
        };
        Some((final_rect, draw_r, clip))
    });

    let Some((draw_rect, draw_r, clip_rect)) = draw_data else {
        return;
    };
    let order = if above_modal {
        egui::Order::Tooltip
    } else {
        egui::Order::Foreground
    };
    let layer_id = egui::LayerId::new(order, egui::Id::unique("tv_fluid_focus_overlay"));
    let painter = ctx.layer_painter(layer_id).with_clip_rect(clip_rect);
    painter.rect_stroke(
        draw_rect.expand(3.2),
        draw_r,
        Stroke::new(4.0, Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 68)),
        egui::StrokeKind::Outside,
    );
    painter.rect_stroke(
        draw_rect.expand(1.6),
        draw_r,
        Stroke::new(2.8, Color32::from_rgba_unmultiplied(0x1E, 0xD7, 0x60, 255)),
        egui::StrokeKind::Outside,
    );
}

pub(super) fn paint_vertical_gradient_sheet(
    painter: &egui::Painter,
    rect: Rect,
    accent: [u8; 3],
    top_radius: u8,
) {
    let top_color = Color32::from_rgb(
        (u16::from(accent[0]) / 4 + 10).min(255) as u8,
        (u16::from(accent[1]) / 4 + 28).min(255) as u8,
        (u16::from(accent[2]) / 4 + 22).min(255) as u8,
    );
    let mid_color = Color32::from_rgb(0x10, 0x1D, 0x19);
    let bottom_color = Color32::from_rgb(0x0E, 0x11, 0x17);

    painter.rect_filled(
        rect,
        CornerRadius {
            nw: top_radius,
            ne: top_radius,
            sw: 0,
            se: 0,
        },
        bottom_color,
    );

    let y0 = rect.top() + f32::from(top_radius) * 0.45;
    let y1 = rect.top() + rect.height() * 0.48;
    let y2 = rect.bottom();

    let mut mesh = Mesh::default();
    let bands = [(y0, top_color), (y1, mid_color), (y2, bottom_color)];
    for (idx, (y, col)) in bands.iter().enumerate() {
        mesh.vertices.push(Vertex {
            pos: Pos2::new(rect.left(), *y),
            uv: Pos2::ZERO,
            color: *col,
        });
        mesh.vertices.push(Vertex {
            pos: Pos2::new(rect.right(), *y),
            uv: Pos2::ZERO,
            color: *col,
        });
        if idx > 0 {
            let base = (idx as u32 - 1) * 2;
            mesh.indices.extend_from_slice(&[
                base,
                base + 1,
                base + 2,
                base + 1,
                base + 3,
                base + 2,
            ]);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// Extracts two dominant, contrast-safe colors from an album cover image for the
/// shared player and fullscreen lyrics gradient backdrop.
#[must_use]
pub fn extract_cover_gradient_colors(img: &ColorImage) -> [[u8; 3]; 2] {
    let [w, h] = img.resolution();
    if w == 0 || h == 0 || img.pixels().is_empty() {
        return [[0x24, 0x4A, 0x4E], [0x17, 0x26, 0x36]];
    }

    const BUCKETS: usize = 12;
    let mut bucket_r = [0.0_f64; BUCKETS];
    let mut bucket_g = [0.0_f64; BUCKETS];
    let mut bucket_b = [0.0_f64; BUCKETS];
    let mut bucket_w = [0.0_f64; BUCKETS];

    let mut avg_r = 0.0_f64;
    let mut avg_g = 0.0_f64;
    let mut avg_b = 0.0_f64;
    let mut avg_n = 0.0_f64;

    let step_x = (w / 24).max(1);
    let step_y = (h / 24).max(1);

    for y in (0..h).step_by(step_y) {
        for x in (0..w).step_by(step_x) {
            let px = img.pixels()[y * w + x];
            if px.a() < 128 {
                continue;
            }
            let r = f64::from(px.r()) / 255.0;
            let g = f64::from(px.g()) / 255.0;
            let b = f64::from(px.b()) / 255.0;
            avg_r += r;
            avg_g += g;
            avg_b += b;
            avg_n += 1.0;

            let max_c = r.max(g).max(b);
            let min_c = r.min(g).min(b);
            let delta = max_c - min_c;
            let sat = if max_c > 0.001 { delta / max_c } else { 0.0 };
            if max_c < 0.14 || (max_c > 0.94 && sat < 0.12) {
                continue;
            }
            let hue = if delta < 0.001 {
                0.0
            } else if (max_c - r).abs() < 1e-6 {
                60.0 * (((g - b) / delta).rem_euclid(6.0))
            } else if (max_c - g).abs() < 1e-6 {
                60.0 * (((b - r) / delta) + 2.0)
            } else {
                60.0 * (((r - g) / delta) + 4.0)
            };
            let idx = ((hue / 30.0).floor() as usize) % BUCKETS;
            let mid_val = 1.0 - (max_c - 0.55).abs();
            let weight = (0.20 + sat * 1.6) * mid_val.max(0.25);
            bucket_r[idx] += r * weight;
            bucket_g[idx] += g * weight;
            bucket_b[idx] += b * weight;
            bucket_w[idx] += weight;
        }
    }

    let bucket_rgb = |idx: usize| -> [u8; 3] {
        let w = bucket_w[idx].max(1e-6);
        [
            ((bucket_r[idx] / w) * 255.0).round().clamp(0.0, 255.0) as u8,
            ((bucket_g[idx] / w) * 255.0).round().clamp(0.0, 255.0) as u8,
            ((bucket_b[idx] / w) * 255.0).round().clamp(0.0, 255.0) as u8,
        ]
    };

    let primary_idx = (0..BUCKETS)
        .max_by(|&a, &b| bucket_w[a].total_cmp(&bucket_w[b]))
        .unwrap_or(0);

    if bucket_w[primary_idx] <= 0.05 {
        let n = avg_n.max(1.0);
        let base = [
            ((avg_r / n) * 255.0).round().clamp(0.0, 255.0) as u8,
            ((avg_g / n) * 255.0).round().clamp(0.0, 255.0) as u8,
            ((avg_b / n) * 255.0).round().clamp(0.0, 255.0) as u8,
        ];
        return fallback_cover_gradient_from_accent(base);
    }

    let c1 = clamp_backdrop_color(bucket_rgb(primary_idx), 0.78);
    let secondary_idx = (0..BUCKETS)
        .filter(|&i| {
            let d = primary_idx.abs_diff(i);
            d.min(BUCKETS - d) >= 2 && bucket_w[i] > 0.05
        })
        .max_by(|&a, &b| bucket_w[a].total_cmp(&bucket_w[b]));

    let c2 = match secondary_idx {
        Some(idx) => clamp_backdrop_color(bucket_rgb(idx), 0.66),
        None => [
            (f32::from(c1[0]) * 0.70 + 10.0).min(255.0) as u8,
            (f32::from(c1[1]) * 0.70 + 12.0).min(255.0) as u8,
            (f32::from(c1[2]) * 0.80 + 16.0).min(255.0) as u8,
        ],
    };

    [c1, c2]
}

pub(super) fn clamp_backdrop_color(rgb: [u8; 3], scale: f32) -> [u8; 3] {
    let mut r = f32::from(rgb[0]) * scale;
    let mut g = f32::from(rgb[1]) * scale;
    let mut b = f32::from(rgb[2]) * scale;
    // Gently boost chroma so the player backdrop feels vivid and expressive.
    let avg = (r + g + b) / 3.0;
    const SAT_BOOST: f32 = 1.28;
    r = (avg + (r - avg) * SAT_BOOST).max(0.0);
    g = (avg + (g - avg) * SAT_BOOST).max(0.0);
    b = (avg + (b - avg) * SAT_BOOST).max(0.0);
    let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    if lum > 142.0 {
        let k = 142.0 / lum;
        r *= k;
        g *= k;
        b *= k;
    }
    [
        r.round().clamp(16.0, 208.0) as u8,
        g.round().clamp(18.0, 208.0) as u8,
        b.round().clamp(22.0, 216.0) as u8,
    ]
}

pub(super) fn fallback_cover_gradient_from_accent(accent: [u8; 3]) -> [[u8; 3]; 2] {
    let c1 = clamp_backdrop_color(accent, 0.74);
    let c2 = clamp_backdrop_color(
        [
            accent[0].saturating_mul(3) / 4 + 14,
            accent[1].saturating_mul(3) / 4 + 16,
            accent[2].saturating_mul(4) / 5 + 24,
        ],
        0.62,
    );
    [c1, c2]
}

pub(super) fn mix_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    Color32::from_rgb(
        (f32::from(a[0]) * inv + f32::from(b[0]) * t).round() as u8,
        (f32::from(a[1]) * inv + f32::from(b[1]) * t).round() as u8,
        (f32::from(a[2]) * inv + f32::from(b[2]) * t).round() as u8,
    )
}

/// Shared gradient backdrop for both the fullscreen player and fullscreen lyrics:
/// smooth blend between the cover's two dominant colors, darkening toward the bottom
/// for crisp white-text readability.
pub(super) fn paint_cover_gradient_backdrop(
    painter: &egui::Painter,
    rect: Rect,
    colors: [[u8; 3]; 2],
) {
    let deep = [0x08, 0x0A, 0x0E];
    let bottom = [0x06, 0x08, 0x0B];
    let [c1, c2] = colors;
    let mid_top = [
        ((u16::from(c1[0]) + u16::from(c2[0])) / 2) as u8,
        ((u16::from(c1[1]) + u16::from(c2[1])) / 2) as u8,
        ((u16::from(c1[2]) + u16::from(c2[2])) / 2) as u8,
    ];

    let xs = [0.0_f32, 0.34, 0.68, 1.0];
    let ys = [0.0_f32, 0.36, 0.72, 1.0];
    // Bake the dark readability scrim (28..150 alpha) directly into the 4x4 grid vertex colors
    // so Mali-400 MP renders the entire fullscreen backdrop in 1 opaque pass (saving 921,600
    // alpha-blended fragment shader pixels per frame).
    let darken = |col: Color32, scrim_a: f32| -> Color32 {
        let keep = 1.0 - scrim_a;
        Color32::from_rgb(
            (f32::from(col.r()) * keep).round() as u8,
            (f32::from(col.g()) * keep).round() as u8,
            (f32::from(col.b()) * keep).round() as u8,
        )
    };
    let scrim_rows = [28.0 / 255.0, 72.0 / 255.0, 116.0 / 255.0, 150.0 / 255.0];
    let grid_colors: [[Color32; 4]; 4] = [
        [
            darken(mix_rgb(c1, deep, 0.02), scrim_rows[0]),
            darken(mix_rgb(c1, mid_top, 0.42), scrim_rows[0]),
            darken(mix_rgb(mid_top, c2, 0.58), scrim_rows[0]),
            darken(mix_rgb(c2, deep, 0.06), scrim_rows[0]),
        ],
        [
            darken(mix_rgb(c1, deep, 0.14), scrim_rows[1]),
            darken(mix_rgb(mid_top, deep, 0.18), scrim_rows[1]),
            darken(mix_rgb(c2, deep, 0.22), scrim_rows[1]),
            darken(mix_rgb(c2, deep, 0.26), scrim_rows[1]),
        ],
        [
            darken(mix_rgb(c1, deep, 0.42), scrim_rows[2]),
            darken(mix_rgb(mid_top, deep, 0.46), scrim_rows[2]),
            darken(mix_rgb(c2, deep, 0.50), scrim_rows[2]),
            darken(mix_rgb(c2, bottom, 0.54), scrim_rows[2]),
        ],
        [
            darken(mix_rgb(c1, bottom, 0.68), scrim_rows[3]),
            darken(mix_rgb(mid_top, bottom, 0.70), scrim_rows[3]),
            darken(mix_rgb(c2, bottom, 0.72), scrim_rows[3]),
            darken(mix_rgb(c2, bottom, 0.76), scrim_rows[3]),
        ],
    ];

    let mut mesh = Mesh::default();
    mesh.vertices.reserve(16);
    mesh.indices.reserve(54);
    for (iy, yf) in ys.iter().enumerate() {
        let y = rect.top() + rect.height() * *yf;
        for (ix, xf) in xs.iter().enumerate() {
            let x = rect.left() + rect.width() * *xf;
            mesh.vertices.push(Vertex {
                pos: Pos2::new(x, y),
                uv: Pos2::ZERO,
                color: grid_colors[iy][ix],
            });
        }
    }
    for iy in 0..3u32 {
        for ix in 0..3u32 {
            let i0 = iy * 4 + ix;
            let i1 = i0 + 1;
            let i2 = i0 + 4;
            let i3 = i2 + 1;
            mesh.indices.extend_from_slice(&[i0, i1, i2, i1, i3, i2]);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// Defense-in-depth guard ensuring raw Spotify URIs are never painted as titles.
pub(super) fn clean_track_title(title: &str) -> &str {
    let t = title.trim();
    if t.is_empty() || t.starts_with("spotify:track:") || t.starts_with("spotify:episode:") {
        crate::platform::webos::live_bridge::TRACK_LOADING_PLACEHOLDER
    } else {
        title
    }
}

pub(super) fn truncate_chars<'a>(text: &'a str, max_chars: usize) -> Cow<'a, str> {
    let mut iter = text.char_indices();
    if iter.nth(max_chars).is_none() {
        return Cow::Borrowed(text);
    }
    let cut = text
        .char_indices()
        .nth(max_chars)
        .map(|(i, _)| i)
        .unwrap_or(text.len());
    let mut out = String::with_capacity(cut + 3);
    out.push_str(&text[..cut]);
    out.push('…');
    Cow::Owned(out)
}

pub(super) fn format_ru_count_ui(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(' ');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

pub(super) fn paint_playing_eq_bars(
    painter: &egui::Painter,
    center: Pos2,
    playing: bool,
    color: Color32,
) {
    let time = painter.ctx().input(|i| i.time) as f32;
    if playing {
        painter
            .ctx()
            .request_repaint_after(std::time::Duration::from_millis(160));
    }
    let bar_w = 3.0;
    let gap = 2.5;
    let total_w = bar_w * 3.0 + gap * 2.0;
    let left = center.x - total_w * 0.5;
    let base_y = center.y + 7.0;
    for b in 0..3 {
        let h = if playing {
            let phase = time * (5.2 + b as f32 * 1.4) + b as f32 * 2.1;
            4.5 + 10.5 * (0.5 + 0.5 * phase.sin())
        } else {
            5.0 + (b % 2) as f32 * 3.0
        };
        let r = Rect::from_min_max(
            Pos2::new(left + b as f32 * (bar_w + gap), base_y - h),
            Pos2::new(left + b as f32 * (bar_w + gap) + bar_w, base_y),
        );
        painter.rect_filled(r, CornerRadius::same(1), color);
    }
}

pub(super) fn paint_rounded_cover_alpha(
    painter: &egui::Painter,
    rect: Rect,
    texture_id: egui::TextureId,
    corner_radius: f32,
    alpha: f32,
) {
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    if a == 0 {
        return;
    }
    let radius = corner_radius.round().clamp(0.0, 255.0) as u8;
    let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    painter.add(
        egui::epaint::RectShape::filled(
            rect,
            CornerRadius::same(radius),
            Color32::from_white_alpha(a),
        )
        .with_texture(texture_id, uv),
    );
}

/// Renders a rotating circular album cover texture in 1 single GLES 2.0 draw call
/// using a 36-segment triangle fan with rotated UV coordinates.
pub(super) fn paint_rotating_circular_cover(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    texture_id: egui::TextureId,
    angle_rad: f32,
) {
    const SEGS: usize = 36;
    let mut mesh = Mesh::with_texture(texture_id);
    mesh.vertices.reserve(SEGS + 1);
    mesh.indices.reserve(SEGS * 3);

    mesh.vertices.push(Vertex {
        pos: center,
        uv: Pos2::new(0.5, 0.5),
        color: Color32::WHITE,
    });
    let (sin_a, cos_a) = angle_rad.sin_cos();
    for i in 0..SEGS {
        let theta = i as f32 * (std::f32::consts::TAU / SEGS as f32);
        let (st, ct) = theta.sin_cos();
        let px = center.x + ct * radius;
        let py = center.y + st * radius;
        // Rotate UV opposite to screen angle so the label visually spins clockwise with the disc.
        let lx = ct * 0.5;
        let ly = st * 0.5;
        let u = 0.5 + (lx * cos_a + ly * sin_a);
        let v = 0.5 + (-lx * sin_a + ly * cos_a);
        mesh.vertices.push(Vertex {
            pos: Pos2::new(px, py),
            uv: Pos2::new(u.clamp(0.0, 1.0), v.clamp(0.0, 1.0)),
            color: Color32::WHITE,
        });
        let next = if i + 1 == SEGS { 1 } else { (i + 2) as u32 };
        mesh.indices.push(0);
        mesh.indices.push((i + 1) as u32);
        mesh.indices.push(next);
    }
    painter.add(egui::Shape::mesh(mesh));
}
