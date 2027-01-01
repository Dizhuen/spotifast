use super::*;
use std::path::PathBuf;

#[test]
fn sdl_event_is_64_bytes() {
    assert_eq!(std::mem::size_of::<SdlEvent>(), 64);
}

#[test]
fn webos_hints_enable_back_and_exit_keys_and_disable_ribbon() {
    assert_eq!(
        webos_sdl_hints(),
        [
            ("SDL_WEBOS_ACCESS_POLICY_KEYS_BACK", "true"),
            ("SDL_WEBOS_ACCESS_POLICY_KEYS_EXIT", "true"),
            ("SDL_WEBOS_ACCESS_POLICY_RIBBON", "false"),
        ]
    );
}

#[test]
fn gles_fallback_prefers_2_0_then_3_0() {
    assert_eq!(gles_fallback_order(), [(2, 0), (3, 0)]);
}

#[test]
fn sdl2_candidate_order_prioritizes_override_then_system_then_bundled() {
    let exe =
        PathBuf::from("/media/developer/apps/usr/palm/applications/rocks.spotifast.app/spotifast");
    let with_override = sdl2_candidate_paths_with(Some("/custom/libSDL2.so"), Some(&exe));
    assert_eq!(
        with_override,
        vec![
            "/custom/libSDL2.so",
            "/usr/lib/libSDL2-2.0.so.0",
            "/usr/lib/libSDL2.so",
            "libSDL2-2.0.so.0",
            "libSDL2.so",
            "/media/developer/apps/usr/palm/applications/rocks.spotifast.app/lib/libSDL2-2.0.so.0",
        ]
    );

    let without_override = sdl2_candidate_paths_with(Some("   "), Some(&exe));
    assert_eq!(without_override[0], "/usr/lib/libSDL2-2.0.so.0");
}

#[test]
fn compute_metrics_720p_1080p_4k_native() {
    let m720 = compute_display_metrics((1280, 720), (1280, 720), None, 0.0);
    assert_eq!(m720.resolution_tier, ResolutionTier::Hd720);
    assert_eq!(m720.drawable_size, (1280, 720));
    assert_eq!(m720.logical_size, (1280, 720));
    assert!((m720.pixels_per_point - 1.0).abs() < f32::EPSILON);

    let m1080 = compute_display_metrics((1920, 1080), (1920, 1080), None, 0.0);
    assert_eq!(m1080.resolution_tier, ResolutionTier::FullHd1080);
    assert_eq!(m1080.drawable_size, (1920, 1080));
    assert_eq!(m1080.logical_size, (1280, 720));
    assert!((m1080.pixels_per_point - 1.5).abs() < f32::EPSILON);

    let m4k = compute_display_metrics((3840, 2160), (3840, 2160), None, 0.0);
    assert_eq!(m4k.resolution_tier, ResolutionTier::Uhd4K);
    assert_eq!(m4k.drawable_size, (3840, 2160));
    assert_eq!(m4k.logical_size, (1280, 720));
    assert!((m4k.pixels_per_point - 3.0).abs() < f32::EPSILON);
}

#[test]
fn compute_metrics_hidpi_4k_over_1080p_and_scale_override() {
    let hidpi = compute_display_metrics((1920, 1080), (3840, 2160), None, 0.0);
    assert_eq!(hidpi.resolution_tier, ResolutionTier::Uhd4K);
    assert_eq!(hidpi.drawable_size, (3840, 2160));
    assert_eq!(hidpi.logical_size, (1920, 1080));
    assert!((hidpi.pixels_per_point - 2.0).abs() < f32::EPSILON);

    let clamped_low = compute_display_metrics((1280, 720), (1280, 720), Some(0.1), 0.0);
    assert!((clamped_low.pixels_per_point - 0.5).abs() < f32::EPSILON);

    let clamped_high = compute_display_metrics((3840, 2160), (3840, 2160), Some(8.0), 0.0);
    assert!((clamped_high.pixels_per_point - 4.0).abs() < f32::EPSILON);
}

#[test]
fn compute_metrics_overscan_inset_and_clamp() {
    let m = compute_display_metrics((1920, 1080), (1920, 1080), None, 0.025);
    assert!((m.overscan_inset_px.0 - 48.0).abs() < 1e-4);
    assert!((m.overscan_inset_px.1 - 27.0).abs() < 1e-4);

    let clamped = compute_display_metrics((1280, 720), (1280, 720), None, 0.5);
    assert!((clamped.overscan_inset_px.0 - 192.0).abs() < 1e-4);
    assert!((clamped.overscan_inset_px.1 - 108.0).abs() < 1e-4);
}

#[test]
fn pointer_mapping_matches_egui_grid_across_resolutions() {
    let m720 = compute_display_metrics((1280, 720), (1280, 720), None, 0.0);
    assert_eq!(
        map_pointer_to_egui(640, 360, (1280, 720), &m720),
        egui::pos2(640.0, 360.0)
    );

    let m1080 = compute_display_metrics((1920, 1080), (1920, 1080), None, 0.0);
    assert_eq!(
        map_pointer_to_egui(1920, 1080, (1920, 1080), &m1080),
        egui::pos2(1280.0, 720.0)
    );

    let m4k = compute_display_metrics((3840, 2160), (3840, 2160), None, 0.0);
    assert_eq!(
        map_pointer_to_egui(1920, 1080, (3840, 2160), &m4k),
        egui::pos2(640.0, 360.0)
    );

    let hidpi = compute_display_metrics((1920, 1080), (3840, 2160), None, 0.0);
    assert_eq!(
        map_pointer_to_egui(960, 540, (1920, 1080), &hidpi),
        egui::pos2(960.0, 540.0)
    );
}

#[test]
fn gles_attr_profiles_prioritize_opaque_hw_visual_with_sw_fallback() {
    let hw = gles_attr_profiles(false);
    assert_eq!(
        hw,
        vec![
            GlesAttrProfile {
                alpha_size: 0,
                accelerated_visual: Some(1),
            },
            GlesAttrProfile {
                alpha_size: 8,
                accelerated_visual: Some(1),
            },
            GlesAttrProfile {
                alpha_size: 0,
                accelerated_visual: None,
            },
            GlesAttrProfile {
                alpha_size: 8,
                accelerated_visual: None,
            },
        ]
    );

    let sw = gles_attr_profiles(true);
    assert_eq!(
        sw,
        vec![
            GlesAttrProfile {
                alpha_size: 0,
                accelerated_visual: None,
            },
            GlesAttrProfile {
                alpha_size: 8,
                accelerated_visual: None,
            },
        ]
    );
}

#[test]
fn resolve_window_size_handles_defaults_presets_and_clamping() {
    assert_eq!(resolve_requested_window_size(None, None), (1280, 720));
    // Uses native resolution up to 1080p by default for crisp text rendering,
    // capping 4K desktops to 1080p unless SPOTIFAST_WEBOS_RESOLUTION overrides it.
    assert_eq!(
        resolve_requested_window_size(Some((1920, 1080)), None),
        (1920, 1080)
    );
    assert_eq!(
        resolve_requested_window_size(Some((3840, 2160)), None),
        (1920, 1080)
    );
    assert_eq!(
        resolve_requested_window_size(Some((1920, 1080)), Some("720p")),
        (1280, 720)
    );
    assert_eq!(
        resolve_requested_window_size(Some((1280, 720)), Some("4K")),
        (3840, 2160)
    );
    assert_eq!(
        resolve_requested_window_size(None, Some("1080p")),
        (1920, 1080)
    );
    assert_eq!(
        resolve_requested_window_size(None, Some("1920x1080")),
        (1920, 1080)
    );
    assert_eq!(
        resolve_requested_window_size(None, Some("9999x9999")),
        (3840, 2160)
    );
    assert_eq!(
        resolve_requested_window_size(Some((3840, 2160)), Some("auto")),
        (3840, 2160)
    );
    assert_eq!(
        resolve_requested_window_size(Some((1920, 1080)), Some("desktop")),
        (1920, 1080)
    );
}

#[test]
fn decodes_webos_shifted_and_standard_keyboard_events() {
    // Real LG webOS 3.5 KEY_DOWN event for Left (scancode 80) with +4 byte ABI shift:
    // bytes 16..20 = 0x80800001 (state=1, repeat=0, pad=0x8080), bytes 20..24 = 80
    let mut raw = [0u8; 64];
    raw[0..4].copy_from_slice(&SDL_KEYDOWN.to_ne_bytes());
    raw[12..16].copy_from_slice(&1u32.to_ne_bytes());
    raw[16..20].copy_from_slice(&0x8080_0001u32.to_ne_bytes());
    raw[20..24].copy_from_slice(&80i32.to_ne_bytes());
    raw[24..28].copy_from_slice(&0x4000_0050i32.to_ne_bytes());
    let ev = SdlEvent { padding: raw };
    let decoded = DecodedSdlKey::from_sdl_event_with_hint(&ev, SdlKeyAbiHint::Auto);
    assert!(decoded.webos_shifted_abi);
    assert_eq!(decoded.scancode, 80);
    assert_eq!(decoded.sym, 0x4000_0050);
    assert_eq!(decoded.state, 1);
    assert_eq!(decoded.repeat, 0);

    // First press variant from TV log: bytes 16..20 = 0x00000001, bytes 20..24 = 482 (Back)
    let mut raw_first = [0u8; 64];
    raw_first[0..4].copy_from_slice(&SDL_KEYDOWN.to_ne_bytes());
    raw_first[16..20].copy_from_slice(&1u32.to_ne_bytes());
    raw_first[20..24].copy_from_slice(&482i32.to_ne_bytes());
    let decoded_first = DecodedSdlKey::from_sdl_event_with_hint(
        &SdlEvent { padding: raw_first },
        SdlKeyAbiHint::Auto,
    );
    assert!(decoded_first.webos_shifted_abi);
    assert_eq!(decoded_first.scancode, 482);

    // Real TV log variant with 0x00ff padding bytes: bytes 16..20 = 0x00ff0001, bytes 20..24 = 80
    let mut raw_ff = [0u8; 64];
    raw_ff[0..4].copy_from_slice(&SDL_KEYDOWN.to_ne_bytes());
    raw_ff[16..20].copy_from_slice(&0x00ff_0001u32.to_ne_bytes());
    raw_ff[20..24].copy_from_slice(&80i32.to_ne_bytes());
    raw_ff[24..28].copy_from_slice(&0x4000_0050i32.to_ne_bytes());
    let decoded_ff =
        DecodedSdlKey::from_sdl_event_with_hint(&SdlEvent { padding: raw_ff }, SdlKeyAbiHint::Auto);
    assert!(decoded_ff.webos_shifted_abi);
    assert_eq!(decoded_ff.scancode, 80);

    // Standard Linux SDL2 event (scancode=40 at bytes 16..20, sym=0x0d at bytes 20..24)
    let mut raw_std = [0u8; 64];
    raw_std[0..4].copy_from_slice(&SDL_KEYDOWN.to_ne_bytes());
    raw_std[12] = 1;
    raw_std[16..20].copy_from_slice(&40i32.to_ne_bytes());
    raw_std[20..24].copy_from_slice(&0x0di32.to_ne_bytes());
    let decoded_std = DecodedSdlKey::from_sdl_event_with_hint(
        &SdlEvent { padding: raw_std },
        SdlKeyAbiHint::Auto,
    );
    assert!(!decoded_std.webos_shifted_abi);
    assert_eq!(decoded_std.scancode, 40);
    assert_eq!(decoded_std.sym, 0x0d);
}

#[test]
fn from_sdl_event_latches_webos_abi_on_first_decisive_keydown() {
    DecodedSdlKey::reset_abi_latch();

    // Decisive webOS KEY_DOWN latches webOS +4 ABI.
    let mut raw_wos = [0u8; 64];
    raw_wos[0..4].copy_from_slice(&SDL_KEYDOWN.to_ne_bytes());
    raw_wos[16..20].copy_from_slice(&0x8080_0001u32.to_ne_bytes());
    raw_wos[20..24].copy_from_slice(&79i32.to_ne_bytes());
    let first = DecodedSdlKey::from_sdl_event(&SdlEvent { padding: raw_wos });
    assert!(first.webos_shifted_abi);
    assert_eq!(first.scancode, 79);

    // Subsequent KEY_UP with ambiguous padding bytes (e.g. 0x0000_0028 == 40 at bytes 16..20)
    // stays latched to webOS +4 ABI and reads real scancode 79 at bytes 20..24.
    let mut raw_ambig = [0u8; 64];
    raw_ambig[0..4].copy_from_slice(&SDL_KEYUP.to_ne_bytes());
    raw_ambig[16..20].copy_from_slice(&40i32.to_ne_bytes());
    raw_ambig[20..24].copy_from_slice(&79i32.to_ne_bytes());
    let second = DecodedSdlKey::from_sdl_event(&SdlEvent { padding: raw_ambig });
    assert!(second.webos_shifted_abi);
    assert_eq!(second.scancode, 79);

    DecodedSdlKey::reset_abi_latch();
}
