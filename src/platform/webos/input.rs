//! LG webOS 3.5 TV remote, Magic Remote, D-pad, color buttons, and media key mapping.

/// SDL2 scancode emitted by webOS SDL for the Magic Remote Back button.
pub const SDL_SCANCODE_WEBOS_BACK: i32 = 482;

// Standard SDL2 scancodes for navigation and media keys.
pub const SDL_SCANCODE_RETURN: i32 = 40;
pub const SDL_SCANCODE_ESCAPE: i32 = 41;
pub const SDL_SCANCODE_RIGHT: i32 = 79;
pub const SDL_SCANCODE_LEFT: i32 = 80;
pub const SDL_SCANCODE_DOWN: i32 = 81;
pub const SDL_SCANCODE_UP: i32 = 82;
pub const SDL_SCANCODE_PAUSE: i32 = 72;
pub const SDL_SCANCODE_KP_ENTER: i32 = 88;
pub const SDL_SCANCODE_STOP: i32 = 120;
pub const SDL_SCANCODE_AUDIONEXT: i32 = 258;
pub const SDL_SCANCODE_AUDIOPREV: i32 = 259;
pub const SDL_SCANCODE_AUDIOSTOP: i32 = 260;
pub const SDL_SCANCODE_AUDIOPLAY: i32 = 261;
pub const SDL_SCANCODE_AUDIOMUTE: i32 = 262;
pub const SDL_SCANCODE_AUDIOREWIND: i32 = 285;
pub const SDL_SCANCODE_AUDIOFASTFORWARD: i32 = 286;

// Verified real-TV LG webOS 3.5 SDL2 remote scancodes.
// Hardware-verified on LG webOS 3.5 remote:
//   451 -> Next track (>>), 453 -> Previous track (<<),
//   72  -> Pause (||), 450/452/454/455/415/261 -> Play/Resume (>).
pub const SDL_SCANCODE_WEBOS_PLAY_ALT_LOW: i32 = 450;
pub const SDL_SCANCODE_WEBOS_NEXT: i32 = 451;
pub const SDL_SCANCODE_WEBOS_PLAY: i32 = 452;
pub const SDL_SCANCODE_WEBOS_PREV: i32 = 453;
pub const SDL_SCANCODE_WEBOS_PLAY_ALT_HIGH: i32 = 454;
pub const SDL_SCANCODE_WEBOS_PLAY_ALT_5: i32 = 455;
pub const SDL_SCANCODE_WEBOS_VK_PLAY: i32 = 415;
pub const SDL_SCANCODE_WEBOS_RED_HW: i32 = 486;
pub const SDL_SCANCODE_WEBOS_GREEN_HW: i32 = 487;
pub const SDL_SCANCODE_WEBOS_YELLOW_HW: i32 = 488;
pub const SDL_SCANCODE_WEBOS_BLUE_HW: i32 = 489;
pub const SDL_SCANCODE_WEBOS_CH_UP: i32 = 496;
pub const SDL_SCANCODE_WEBOS_CH_DOWN: i32 = 497;

// Backwards-compatible aliases kept for callers/tests.
pub const SDL_SCANCODE_WEBOS_REWIND: i32 = SDL_SCANCODE_WEBOS_PREV;
pub const SDL_SCANCODE_WEBOS_FASTFORWARD: i32 = SDL_SCANCODE_WEBOS_NEXT;

// Legacy Linux evdev-mapped color button scancodes (retained for compatibility).
pub const SDL_SCANCODE_WEBOS_RED: i32 = 403;
pub const SDL_SCANCODE_WEBOS_GREEN: i32 = 404;
pub const SDL_SCANCODE_WEBOS_YELLOW: i32 = 405;
pub const SDL_SCANCODE_WEBOS_BLUE: i32 = 406;

/// High-level TV input action produced by [`TvInputAdapter`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TvAction {
    Back,
    Up,
    Down,
    Left,
    Right,
    Select,
    Play,
    Pause,
    PlayPause,
    Stop,
    Next,
    Previous,
    SeekForwardMs(i64),
    SeekBackwardMs(i64),
    MuteToggle,
    ContextMenu,
    ToggleQueue,
    CycleLyricsMilkdrop,
    Search,
    ToggleMiniPlayer,
}

/// Maps webOS SDL2 scancodes and keysyms to Spotifast TV actions and `egui::Key`s.
#[derive(Default, Debug)]
pub struct TvInputAdapter;

impl TvInputAdapter {
    pub fn map_scancode(scancode: i32, long_press: bool) -> Option<TvAction> {
        match scancode {
            SDL_SCANCODE_WEBOS_BACK | SDL_SCANCODE_ESCAPE => Some(TvAction::Back),
            SDL_SCANCODE_UP => Some(TvAction::Up),
            SDL_SCANCODE_DOWN => Some(TvAction::Down),
            SDL_SCANCODE_LEFT => Some(TvAction::Left),
            SDL_SCANCODE_RIGHT => Some(TvAction::Right),
            SDL_SCANCODE_RETURN | SDL_SCANCODE_KP_ENTER => Some(TvAction::Select),
            SDL_SCANCODE_AUDIOPLAY
            | SDL_SCANCODE_WEBOS_PLAY
            | SDL_SCANCODE_WEBOS_PLAY_ALT_LOW
            | SDL_SCANCODE_WEBOS_PLAY_ALT_HIGH
            | SDL_SCANCODE_WEBOS_PLAY_ALT_5
            | SDL_SCANCODE_WEBOS_VK_PLAY => Some(TvAction::Play),
            SDL_SCANCODE_PAUSE => Some(TvAction::Pause),
            SDL_SCANCODE_AUDIOSTOP | SDL_SCANCODE_STOP => Some(TvAction::Stop),
            SDL_SCANCODE_AUDIONEXT | SDL_SCANCODE_WEBOS_NEXT | SDL_SCANCODE_WEBOS_CH_UP => {
                Some(TvAction::Next)
            }
            SDL_SCANCODE_AUDIOPREV | SDL_SCANCODE_WEBOS_PREV | SDL_SCANCODE_WEBOS_CH_DOWN => {
                Some(TvAction::Previous)
            }
            SDL_SCANCODE_AUDIOFASTFORWARD => Some(TvAction::SeekForwardMs(10_000)),
            SDL_SCANCODE_AUDIOREWIND => Some(TvAction::SeekBackwardMs(10_000)),
            SDL_SCANCODE_AUDIOMUTE => Some(TvAction::MuteToggle),
            SDL_SCANCODE_WEBOS_RED | SDL_SCANCODE_WEBOS_RED_HW => Some(TvAction::ContextMenu),
            SDL_SCANCODE_WEBOS_GREEN | SDL_SCANCODE_WEBOS_GREEN_HW => Some(TvAction::ToggleQueue),
            SDL_SCANCODE_WEBOS_YELLOW | SDL_SCANCODE_WEBOS_YELLOW_HW => {
                Some(TvAction::CycleLyricsMilkdrop)
            }
            SDL_SCANCODE_WEBOS_BLUE | SDL_SCANCODE_WEBOS_BLUE_HW => Some(if long_press {
                TvAction::ToggleMiniPlayer
            } else {
                TvAction::Search
            }),
            _ => None,
        }
    }

    /// Maps an SDL2 keyboard event using `scancode` first, then `sym` (SDL_Keycode / XKB keysym)
    /// fallback for LG remotes whose Play/Pause/Track keys emit non-standard scancodes.
    pub fn map_key(scancode: i32, sym: i32, long_press: bool) -> Option<TvAction> {
        if let Some(action) = Self::map_scancode(scancode, long_press) {
            return Some(action);
        }
        match sym {
            // SDLK_AUDIOPLAY (0x4000_0105), XF86AudioPlay (0x1008_ff14), webOS VK_PLAY (415)
            0x4000_0105 | 0x1008_ff14 | 415 => Some(TvAction::Play),
            // SDLK_PAUSE (0x4000_0048), XF86AudioPause (0x1008_ff31), webOS VK_PAUSE (19)
            0x4000_0048 | 0x1008_ff31 | 19 => Some(TvAction::Pause),
            // SDLK_AUDIOSTOP (0x4000_0104), XF86AudioStop (0x1008_ff15), webOS VK_STOP (413)
            0x4000_0104 | 0x1008_ff15 | 413 => Some(TvAction::Stop),
            // SDLK_AUDIONEXT (0x4000_0102), XF86AudioNext (0x1008_ff17)
            0x4000_0102 | 0x1008_ff17 => Some(TvAction::Next),
            // SDLK_AUDIOPREV (0x4000_0103), XF86AudioPrev (0x1008_ff16)
            0x4000_0103 | 0x1008_ff16 => Some(TvAction::Previous),
            _ => None,
        }
    }

    pub fn to_egui_key(action: TvAction) -> Option<egui::Key> {
        match action {
            TvAction::Back => Some(egui::Key::Escape),
            TvAction::Up => Some(egui::Key::ArrowUp),
            TvAction::Down => Some(egui::Key::ArrowDown),
            TvAction::Left => Some(egui::Key::ArrowLeft),
            TvAction::Right => Some(egui::Key::ArrowRight),
            TvAction::Select => Some(egui::Key::Enter),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webos_back_scancode_maps_to_back_and_escape() {
        let action = TvInputAdapter::map_scancode(SDL_SCANCODE_WEBOS_BACK, false);
        assert_eq!(action, Some(TvAction::Back));
        assert_eq!(
            TvInputAdapter::to_egui_key(action.unwrap()),
            Some(egui::Key::Escape)
        );
    }

    #[test]
    fn dpad_and_select_map_to_egui_navigation_keys() {
        assert_eq!(
            TvInputAdapter::to_egui_key(
                TvInputAdapter::map_scancode(SDL_SCANCODE_UP, false).unwrap()
            ),
            Some(egui::Key::ArrowUp)
        );
        assert_eq!(
            TvInputAdapter::to_egui_key(
                TvInputAdapter::map_scancode(SDL_SCANCODE_DOWN, false).unwrap()
            ),
            Some(egui::Key::ArrowDown)
        );
        assert_eq!(
            TvInputAdapter::to_egui_key(
                TvInputAdapter::map_scancode(SDL_SCANCODE_LEFT, false).unwrap()
            ),
            Some(egui::Key::ArrowLeft)
        );
        assert_eq!(
            TvInputAdapter::to_egui_key(
                TvInputAdapter::map_scancode(SDL_SCANCODE_RIGHT, false).unwrap()
            ),
            Some(egui::Key::ArrowRight)
        );
        assert_eq!(
            TvInputAdapter::to_egui_key(
                TvInputAdapter::map_scancode(SDL_SCANCODE_RETURN, false).unwrap()
            ),
            Some(egui::Key::Enter)
        );
    }

    #[test]
    fn color_buttons_and_media_keys_map_correctly() {
        assert_eq!(
            TvInputAdapter::map_scancode(SDL_SCANCODE_WEBOS_RED, false),
            Some(TvAction::ContextMenu)
        );
        assert_eq!(
            TvInputAdapter::map_scancode(SDL_SCANCODE_WEBOS_GREEN, false),
            Some(TvAction::ToggleQueue)
        );
        assert_eq!(
            TvInputAdapter::map_scancode(SDL_SCANCODE_WEBOS_YELLOW, false),
            Some(TvAction::CycleLyricsMilkdrop)
        );
        assert_eq!(
            TvInputAdapter::map_scancode(SDL_SCANCODE_WEBOS_BLUE, false),
            Some(TvAction::Search)
        );
        assert_eq!(
            TvInputAdapter::map_scancode(SDL_SCANCODE_WEBOS_BLUE, true),
            Some(TvAction::ToggleMiniPlayer)
        );
        assert_eq!(
            TvInputAdapter::map_scancode(SDL_SCANCODE_AUDIOPLAY, false),
            Some(TvAction::Play)
        );
        assert_eq!(
            TvInputAdapter::map_scancode(SDL_SCANCODE_PAUSE, false),
            Some(TvAction::Pause)
        );
        assert_eq!(
            TvInputAdapter::map_scancode(SDL_SCANCODE_WEBOS_NEXT, false),
            Some(TvAction::Next)
        );
        assert_eq!(
            TvInputAdapter::map_scancode(SDL_SCANCODE_WEBOS_PREV, false),
            Some(TvAction::Previous)
        );
        assert_eq!(
            TvInputAdapter::map_scancode(SDL_SCANCODE_AUDIOFASTFORWARD, false),
            Some(TvAction::SeekForwardMs(10_000))
        );
        assert_eq!(
            TvInputAdapter::map_scancode(SDL_SCANCODE_AUDIOREWIND, false),
            Some(TvAction::SeekBackwardMs(10_000))
        );
        assert_eq!(TvInputAdapter::map_key(0, 415, false), Some(TvAction::Play));
    }
}
