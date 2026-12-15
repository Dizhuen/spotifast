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
pub const SDL_SCANCODE_KP_ENTER: i32 = 88;
pub const SDL_SCANCODE_AUDIONEXT: i32 = 258;
pub const SDL_SCANCODE_AUDIOPREV: i32 = 259;
pub const SDL_SCANCODE_AUDIOSTOP: i32 = 260;
pub const SDL_SCANCODE_AUDIOPLAY: i32 = 261;
pub const SDL_SCANCODE_AUDIOMUTE: i32 = 262;
pub const SDL_SCANCODE_AUDIOREWIND: i32 = 285;
pub const SDL_SCANCODE_AUDIOFASTFORWARD: i32 = 286;

// webOS TV color button scancodes (SDL-webOS / Linux evdev-mapped).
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

/// Maps webOS SDL2 scancodes to Spotifast TV actions and `egui::Key`s.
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
            SDL_SCANCODE_AUDIOPLAY => Some(TvAction::PlayPause),
            SDL_SCANCODE_AUDIOSTOP => Some(TvAction::Stop),
            SDL_SCANCODE_AUDIONEXT => Some(TvAction::Next),
            SDL_SCANCODE_AUDIOPREV => Some(TvAction::Previous),
            SDL_SCANCODE_AUDIOFASTFORWARD => Some(TvAction::SeekForwardMs(10_000)),
            SDL_SCANCODE_AUDIOREWIND => Some(TvAction::SeekBackwardMs(10_000)),
            SDL_SCANCODE_AUDIOMUTE => Some(TvAction::MuteToggle),
            SDL_SCANCODE_WEBOS_RED => Some(TvAction::ContextMenu),
            SDL_SCANCODE_WEBOS_GREEN => Some(TvAction::ToggleQueue),
            SDL_SCANCODE_WEBOS_YELLOW => Some(TvAction::CycleLyricsMilkdrop),
            SDL_SCANCODE_WEBOS_BLUE => Some(if long_press {
                TvAction::ToggleMiniPlayer
            } else {
                TvAction::Search
            }),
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
            Some(TvAction::PlayPause)
        );
        assert_eq!(
            TvInputAdapter::map_scancode(SDL_SCANCODE_AUDIOFASTFORWARD, false),
            Some(TvAction::SeekForwardMs(10_000))
        );
        assert_eq!(
            TvInputAdapter::map_scancode(SDL_SCANCODE_AUDIOREWIND, false),
            Some(TvAction::SeekBackwardMs(10_000))
        );
    }
}
