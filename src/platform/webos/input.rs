//! LG webOS 3.5 TV remote, Magic Remote, D-pad, color buttons, media keys, and
//! fully user-customizable keymap engine (zero hardcoded action routing).

use std::borrow::Cow;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// SDL2 scancode emitted by webOS SDL for the Magic Remote Back button.
pub const SDL_SCANCODE_WEBOS_BACK: i32 = 482;

// Standard SDL2 scancodes for navigation, digits, and media keys.
pub const SDL_SCANCODE_1: i32 = 30;
pub const SDL_SCANCODE_2: i32 = 31;
pub const SDL_SCANCODE_3: i32 = 32;
pub const SDL_SCANCODE_4: i32 = 33;
pub const SDL_SCANCODE_5: i32 = 34;
pub const SDL_SCANCODE_6: i32 = 35;
pub const SDL_SCANCODE_7: i32 = 36;
pub const SDL_SCANCODE_8: i32 = 37;
pub const SDL_SCANCODE_9: i32 = 38;
pub const SDL_SCANCODE_0: i32 = 39;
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

/// Physical button on the LG TV remote (or keyboard). Carries zero action semantics.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RemoteKey {
    Up,
    Down,
    Left,
    Right,
    Ok,
    OkLong,
    Back,
    Play,
    Pause,
    Stop,
    Next,
    Prev,
    FastForward,
    Rewind,
    Mute,
    Red,
    Green,
    Yellow,
    Blue,
    BlueLong,
    ChannelUp,
    ChannelDown,
    Num0,
    Num1,
    Num2,
    Num3,
    Num4,
    Num5,
    Num6,
    Num7,
    Num8,
    Num9,
    /// Any other physical button on an LG remote, preserved by exact SDL scancode.
    RawScancode(i32),
}

impl RemoteKey {
    /// Decodes raw SDL2 `(scancode, sym, long_press)` into a normalized physical [`RemoteKey`].
    pub fn from_sdl(scancode: i32, sym: i32, long_press: bool) -> Option<Self> {
        let by_sc = match scancode {
            SDL_SCANCODE_WEBOS_BACK | SDL_SCANCODE_ESCAPE => Some(Self::Back),
            SDL_SCANCODE_UP => Some(Self::Up),
            SDL_SCANCODE_DOWN => Some(Self::Down),
            SDL_SCANCODE_LEFT => Some(Self::Left),
            SDL_SCANCODE_RIGHT => Some(Self::Right),
            SDL_SCANCODE_RETURN | SDL_SCANCODE_KP_ENTER => {
                Some(if long_press { Self::OkLong } else { Self::Ok })
            }
            SDL_SCANCODE_AUDIOPLAY
            | SDL_SCANCODE_WEBOS_PLAY
            | SDL_SCANCODE_WEBOS_PLAY_ALT_LOW
            | SDL_SCANCODE_WEBOS_PLAY_ALT_HIGH
            | SDL_SCANCODE_WEBOS_PLAY_ALT_5
            | SDL_SCANCODE_WEBOS_VK_PLAY => Some(Self::Play),
            SDL_SCANCODE_PAUSE => Some(Self::Pause),
            SDL_SCANCODE_AUDIOSTOP | SDL_SCANCODE_STOP => Some(Self::Stop),
            SDL_SCANCODE_AUDIONEXT | SDL_SCANCODE_WEBOS_NEXT => Some(Self::Next),
            SDL_SCANCODE_AUDIOPREV | SDL_SCANCODE_WEBOS_PREV => Some(Self::Prev),
            SDL_SCANCODE_WEBOS_CH_UP => Some(Self::ChannelUp),
            SDL_SCANCODE_WEBOS_CH_DOWN => Some(Self::ChannelDown),
            SDL_SCANCODE_AUDIOFASTFORWARD => Some(Self::FastForward),
            SDL_SCANCODE_AUDIOREWIND => Some(Self::Rewind),
            SDL_SCANCODE_AUDIOMUTE => Some(Self::Mute),
            SDL_SCANCODE_WEBOS_RED | SDL_SCANCODE_WEBOS_RED_HW => Some(Self::Red),
            SDL_SCANCODE_WEBOS_GREEN | SDL_SCANCODE_WEBOS_GREEN_HW => Some(Self::Green),
            SDL_SCANCODE_WEBOS_YELLOW | SDL_SCANCODE_WEBOS_YELLOW_HW => Some(Self::Yellow),
            SDL_SCANCODE_WEBOS_BLUE | SDL_SCANCODE_WEBOS_BLUE_HW => Some(if long_press {
                Self::BlueLong
            } else {
                Self::Blue
            }),
            SDL_SCANCODE_0 => Some(Self::Num0),
            SDL_SCANCODE_1 => Some(Self::Num1),
            SDL_SCANCODE_2 => Some(Self::Num2),
            SDL_SCANCODE_3 => Some(Self::Num3),
            SDL_SCANCODE_4 => Some(Self::Num4),
            SDL_SCANCODE_5 => Some(Self::Num5),
            SDL_SCANCODE_6 => Some(Self::Num6),
            SDL_SCANCODE_7 => Some(Self::Num7),
            SDL_SCANCODE_8 => Some(Self::Num8),
            SDL_SCANCODE_9 => Some(Self::Num9),
            _ => None,
        };
        if by_sc.is_some() {
            return by_sc;
        }
        let by_sym = match sym {
            0x4000_0105 | 0x1008_ff14 | 415 => Some(Self::Play),
            0x4000_0048 | 0x1008_ff31 | 19 => Some(Self::Pause),
            0x4000_0104 | 0x1008_ff15 | 413 => Some(Self::Stop),
            0x4000_0102 | 0x1008_ff17 => Some(Self::Next),
            0x4000_0103 | 0x1008_ff16 => Some(Self::Prev),
            _ => None,
        };
        if by_sym.is_some() {
            return by_sym;
        }
        if scancode > 0 {
            Some(Self::RawScancode(scancode))
        } else {
            None
        }
    }

    pub fn label_ru(self) -> Cow<'static, str> {
        match self {
            Self::Up => Cow::Borrowed("Вверх"),
            Self::Down => Cow::Borrowed("Вниз"),
            Self::Left => Cow::Borrowed("Влево"),
            Self::Right => Cow::Borrowed("Вправо"),
            Self::Ok => Cow::Borrowed("OK"),
            Self::OkLong => Cow::Borrowed("OK (удерж.)"),
            Self::Back => Cow::Borrowed("Назад"),
            Self::Play => Cow::Borrowed("Play ▶"),
            Self::Pause => Cow::Borrowed("Pause ⏸"),
            Self::Stop => Cow::Borrowed("Stop ⏹"),
            Self::Next => Cow::Borrowed("След. ⏭"),
            Self::Prev => Cow::Borrowed("Пред. ⏮"),
            Self::FastForward => Cow::Borrowed("Вперёд ⏩"),
            Self::Rewind => Cow::Borrowed("Назад ⏪"),
            Self::Mute => Cow::Borrowed("Mute"),
            Self::Red => Cow::Borrowed("Красная"),
            Self::Green => Cow::Borrowed("Зелёная"),
            Self::Yellow => Cow::Borrowed("Жёлтая"),
            Self::Blue => Cow::Borrowed("Синяя"),
            Self::BlueLong => Cow::Borrowed("Синяя (удерж.)"),
            Self::ChannelUp => Cow::Borrowed("CH+"),
            Self::ChannelDown => Cow::Borrowed("CH−"),
            Self::Num0 => Cow::Borrowed("0"),
            Self::Num1 => Cow::Borrowed("1"),
            Self::Num2 => Cow::Borrowed("2"),
            Self::Num3 => Cow::Borrowed("3"),
            Self::Num4 => Cow::Borrowed("4"),
            Self::Num5 => Cow::Borrowed("5"),
            Self::Num6 => Cow::Borrowed("6"),
            Self::Num7 => Cow::Borrowed("7"),
            Self::Num8 => Cow::Borrowed("8"),
            Self::Num9 => Cow::Borrowed("9"),
            Self::RawScancode(sc) => Cow::Owned(format!("Кнопка #{sc}")),
        }
    }
}

/// High-level TV input action covering every possible operation in Spotifast TV.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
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
    ToggleShuffle,
    CycleRepeat,
    ToggleLike,
    ContextMenu,
    ToggleQueue,
    ToggleLyrics,
    ToggleEqualizer,
    ToggleVisualizer,
    CycleVisualizerPreset,
    ToggleVisualizerAutoCycle,
    CycleLyricsMilkdrop,
    ToggleVinylPlayer,
    ToggleSleepScreen,
    ScheduleCurrentTrack,
    OpenHome,
    Search,
    OpenLibrary,
    OpenSettings,
    ToggleMiniPlayer,
}

impl TvAction {
    /// Complete ordered list of all user-bindable actions shown in Settings → «Управление».
    pub const ALL_BINDABLE: &'static [TvAction] = &[
        TvAction::ToggleVinylPlayer,
        TvAction::ScheduleCurrentTrack,
        TvAction::PlayPause,
        TvAction::Play,
        TvAction::Pause,
        TvAction::Stop,
        TvAction::Next,
        TvAction::Previous,
        TvAction::SeekForwardMs(10_000),
        TvAction::SeekBackwardMs(10_000),
        TvAction::MuteToggle,
        TvAction::ToggleShuffle,
        TvAction::CycleRepeat,
        TvAction::ToggleLike,
        TvAction::ToggleMiniPlayer,
        TvAction::ToggleQueue,
        TvAction::ToggleLyrics,
        TvAction::ToggleEqualizer,
        TvAction::ToggleVisualizer,
        TvAction::CycleVisualizerPreset,
        TvAction::ToggleVisualizerAutoCycle,
        TvAction::CycleLyricsMilkdrop,
        TvAction::ToggleSleepScreen,
        TvAction::ContextMenu,
        TvAction::OpenHome,
        TvAction::Search,
        TvAction::OpenLibrary,
        TvAction::OpenSettings,
        TvAction::Up,
        TvAction::Down,
        TvAction::Left,
        TvAction::Right,
        TvAction::Select,
        TvAction::Back,
    ];

    pub fn label_ru(self) -> &'static str {
        match self {
            Self::ToggleVinylPlayer => "Виниловый проигрыватель",
            Self::ScheduleCurrentTrack => "Назначить трек на таймер",
            Self::PlayPause => "Пауза / Воспроизвести",
            Self::Play => "Воспроизвести (Play)",
            Self::Pause => "Пауза (Pause)",
            Self::Stop => "Остановить (Stop)",
            Self::Next => "Следующий трек",
            Self::Previous => "Предыдущий трек",
            Self::SeekForwardMs(_) => "Перемотка вперёд (+10с)",
            Self::SeekBackwardMs(_) => "Перемотка назад (−10с)",
            Self::MuteToggle => "Выкл./вкл. звук (Mute)",
            Self::ToggleShuffle => "Перемешать (Shuffle)",
            Self::CycleRepeat => "Режим повтора (Repeat)",
            Self::ToggleLike => "Нравится / Убрать лайк",
            Self::ToggleMiniPlayer => "Открыть / свернуть плеер",
            Self::ToggleQueue => "Очередь воспроизведения",
            Self::ToggleLyrics => "Текст песни (Lyrics)",
            Self::ToggleEqualizer => "Эквалайзер",
            Self::ToggleVisualizer => "Визуализатор MilkDrop",
            Self::CycleVisualizerPreset => "След. пресет MilkDrop",
            Self::ToggleVisualizerAutoCycle => "Автосмена пресетов MilkDrop",
            Self::CycleLyricsMilkdrop => "Цикл: Плеер → Текст → MilkDrop",
            Self::ToggleSleepScreen => "Режим сна / погасить экран",
            Self::ContextMenu => "Контекстное меню / лайк",
            Self::OpenHome => "Экран «Главная»",
            Self::Search => "Экран «Поиск»",
            Self::OpenLibrary => "Экран «Медиатека»",
            Self::OpenSettings => "Экран «Настройки»",
            Self::Up => "Навигация: Вверх",
            Self::Down => "Навигация: Вниз",
            Self::Left => "Навигация: Влево",
            Self::Right => "Навигация: Вправо",
            Self::Select => "Навигация: Выбрать (OK)",
            Self::Back => "Навигация: Назад",
        }
    }
}

/// One action and all physical remote buttons bound to it (supports multiple keys per action).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyBindingEntry {
    pub action: TvAction,
    pub keys: Vec<RemoteKey>,
}

/// Complete user-customizable keymap. All remote routing goes exclusively through this struct.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeymapConfig {
    pub bindings: Vec<KeyBindingEntry>,
}

impl Default for KeymapConfig {
    fn default() -> Self {
        Self::default_preset()
    }
}

impl KeymapConfig {
    /// Default preset preserving 100% of the classic Spotifast webOS remote layout,
    /// plus `0` pre-bound to the new Vinyl Player mode (all freely rebindable/removable).
    pub fn default_preset() -> Self {
        let mut entries: Vec<KeyBindingEntry> = TvAction::ALL_BINDABLE
            .iter()
            .copied()
            .map(|action| {
                let keys = match action {
                    TvAction::Up => vec![RemoteKey::Up],
                    TvAction::Down => vec![RemoteKey::Down],
                    TvAction::Left => vec![RemoteKey::Left],
                    TvAction::Right => vec![RemoteKey::Right],
                    TvAction::Select => vec![RemoteKey::Ok],
                    TvAction::Back => vec![RemoteKey::Back],
                    TvAction::Play => vec![RemoteKey::Play],
                    TvAction::Pause => vec![RemoteKey::Pause],
                    TvAction::Stop => vec![RemoteKey::Stop],
                    TvAction::Next => vec![RemoteKey::Next, RemoteKey::ChannelUp],
                    TvAction::Previous => vec![RemoteKey::Prev, RemoteKey::ChannelDown],
                    TvAction::SeekForwardMs(_) => vec![RemoteKey::FastForward],
                    TvAction::SeekBackwardMs(_) => vec![RemoteKey::Rewind],
                    TvAction::MuteToggle => vec![RemoteKey::Mute],
                    TvAction::ContextMenu => vec![RemoteKey::OkLong, RemoteKey::Red],
                    TvAction::ToggleQueue => vec![RemoteKey::Green],
                    TvAction::CycleLyricsMilkdrop => vec![RemoteKey::Yellow],
                    TvAction::Search => vec![RemoteKey::Blue],
                    TvAction::ToggleMiniPlayer => vec![RemoteKey::BlueLong],
                    TvAction::ToggleVinylPlayer => vec![RemoteKey::Num0],
                    _ => Vec::new(),
                };
                KeyBindingEntry { action, keys }
            })
            .collect();
        // Ensure deterministic presence of every bindable action.
        entries.shrink_to_fit();
        Self { bindings: entries }
    }

    /// Resolves a physical [`RemoteKey`] strictly from user bindings (zero hardcoded fallback).
    pub fn resolve(&self, key: RemoteKey) -> Option<TvAction> {
        self.bindings
            .iter()
            .find(|e| e.keys.contains(&key))
            .map(|e| e.action)
    }

    /// Returns all physical keys currently bound to `action`.
    pub fn keys_for(&self, action: TvAction) -> &[RemoteKey] {
        self.bindings
            .iter()
            .find(|e| e.action == action)
            .map(|e| e.keys.as_slice())
            .unwrap_or(&[])
    }

    /// Formats all bound keys for `action` into a compact Russian string (e.g. `"След. ⏭, CH+"`).
    pub fn keys_label_ru(&self, action: TvAction) -> String {
        let keys = self.keys_for(action);
        if keys.is_empty() {
            return "Не назначено".to_string();
        }
        keys.iter()
            .map(|k| k.label_ru())
            .collect::<Vec<_>>()
            .join(" / ")
    }

    /// Adds `key` to `action` (allowing multiple keys per action) and removes `key` from
    /// any other action so one button does not ambiguously trigger two different actions.
    pub fn bind_key(&mut self, action: TvAction, key: RemoteKey) {
        for entry in &mut self.bindings {
            if entry.action != action {
                entry.keys.retain(|&k| k != key);
            }
        }
        if let Some(entry) = self.bindings.iter_mut().find(|e| e.action == action) {
            if !entry.keys.contains(&key) {
                entry.keys.push(key);
            }
        } else {
            self.bindings.push(KeyBindingEntry {
                action,
                keys: vec![key],
            });
        }
    }

    /// Removes all bound keys for `action`.
    pub fn clear_action(&mut self, action: TvAction) {
        if let Some(entry) = self.bindings.iter_mut().find(|e| e.action == action) {
            entry.keys.clear();
        }
    }

    /// Restores the initial default preset.
    pub fn reset_defaults(&mut self) {
        *self = Self::default_preset();
    }

    /// Loads user keymap from disk, automatically appending any newly introduced actions
    /// that didn't exist when the file was saved.
    pub fn load_or_default(path: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default_preset();
        };
        let Ok(mut cfg) = serde_json::from_str::<Self>(&raw) else {
            return Self::default_preset();
        };
        // Ensure every known action has an entry in deterministic UI order.
        for &act in TvAction::ALL_BINDABLE {
            if !cfg.bindings.iter().any(|e| e.action == act) {
                cfg.bindings.push(KeyBindingEntry {
                    action: act,
                    keys: Vec::new(),
                });
            }
        }
        // Migrate existing keymaps: if `OkLong` is not bound to any action yet,
        // attach it to `ContextMenu` so long-press OK works immediately.
        if cfg.resolve(RemoteKey::OkLong).is_none() {
            cfg.bind_key(TvAction::ContextMenu, RemoteKey::OkLong);
        }
        cfg
    }

    /// Persists user keymap atomically to disk.
    pub fn save(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, &json).is_ok() {
                let _ = std::fs::rename(&tmp, path);
            } else {
                let _ = std::fs::write(path, json);
            }
        }
    }
}

/// Maps webOS SDL2 scancodes and keysyms to Spotifast TV actions and `egui::Key`s.
#[derive(Default, Debug)]
pub struct TvInputAdapter;

impl TvInputAdapter {
    pub fn map_scancode(scancode: i32, long_press: bool) -> Option<TvAction> {
        let rk = RemoteKey::from_sdl(scancode, 0, long_press)?;
        KeymapConfig::default_preset().resolve(rk)
    }

    /// Maps an SDL2 keyboard event using `scancode` first, then `sym` fallback,
    /// resolved via the default keymap preset (runtime uses `tv_ui.keymap` directly).
    pub fn map_key(scancode: i32, sym: i32, long_press: bool) -> Option<TvAction> {
        let rk = RemoteKey::from_sdl(scancode, sym, long_press)?;
        KeymapConfig::default_preset().resolve(rk)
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

    #[test]
    fn custom_keymap_supports_multiple_keys_and_overrides_defaults() {
        let mut km = KeymapConfig::default_preset();
        assert_eq!(
            km.resolve(RemoteKey::Num0),
            Some(TvAction::ToggleVinylPlayer)
        );

        // Bind multiple buttons (Red + Num5 + RawScancode(499)) to Vinyl Player.
        km.bind_key(TvAction::ToggleVinylPlayer, RemoteKey::Red);
        km.bind_key(TvAction::ToggleVinylPlayer, RemoteKey::Num5);
        km.bind_key(TvAction::ToggleVinylPlayer, RemoteKey::RawScancode(499));
        assert_eq!(
            km.resolve(RemoteKey::Red),
            Some(TvAction::ToggleVinylPlayer)
        );
        assert_eq!(
            km.resolve(RemoteKey::Num5),
            Some(TvAction::ToggleVinylPlayer)
        );
        assert_eq!(
            km.resolve(RemoteKey::RawScancode(499)),
            Some(TvAction::ToggleVinylPlayer)
        );
        // Red was detached from ContextMenu (zero hardcoded fallback!).
        assert!(!km.keys_for(TvAction::ContextMenu).contains(&RemoteKey::Red));

        // Clearing an action removes all bindings with zero hardcoded fallback.
        km.clear_action(TvAction::ToggleVinylPlayer);
        assert_eq!(km.resolve(RemoteKey::Num0), None);
        assert_eq!(km.resolve(RemoteKey::Red), None);
    }
}
