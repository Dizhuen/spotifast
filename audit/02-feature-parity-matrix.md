# Полная матрица стопроцентного функционального паритета `spotifast` (v0.18.0) для LG webOS 3.5

**Эталон апстрима:** `https://github.com/crmne/spotifast` @ `8ded37c6c07a41f2639e957a45b5d454eafee6e6` (`v0.18.0`)  
**Принцип:** 100% функциональный паритет без единой утраченной функции, заглушки или скрытого упрощения. Каждая десктопная возможность (многооконность, Drag-and-Drop, системные диалоги, горячие клавиши, OAuth-браузер) отображается на полноценный нативный механизм LG webOS 3.5.

---

## 1. Верхнеуровневые режимы, все 16 маршрутов `Page` и правые панели

### 1.1. Верхнеуровневые режимы (`src/ui/mod.rs`, `src/app.rs`)
| ID | Апстрим-модуль(и) | Точное поведение | Стратегия 100% паритета на LG webOS 3.5 |
| :--- | :--- | :--- | :--- |
| `Mode::SignedOut` | `src/ui/mod.rs`, `src/ui/login.rs` | Экран входа при `!app.signed_in()`, индикатор подключения, Personal Web API Client ID, `update::show`, `toasts` | Полноэкранный `egui` surface (SDL2 + GLES). Вход через LAN Companion Flow: QR-код + локальный HTTP-сервер на IP ТВ (`:8898` / `:8989`) + опция вставки redirect URL |
| `SoloistView::Loading` / `Setup` | `src/app.rs:1913-1925`, `src/ui/soloist.rs` | Экран загрузки Soloist (`SOLOIST_LOADING_GRACE = 10s`) и 8-шаговый онбординг (`Welcome`, `Key`, `Starting`, `Downloading`, `Pairing`, `Verifying`, `Ready`, `Failed`) | `soloist::install::supported()` возвращает `false` на `webos` (нет ARMv7 `softfp` бинарника Spotify Soloist); сразу активен `SoloistView::App`, 100% воспроизведения, EQ, limiter, визуализаторов и Connect обеспечивает встроенный `librespot` |
| `Mode::ImmersiveMilkdrop` | `src/ui/mod.rs`, `src/app.rs:424-432`, `src/ui/lyrics.rs` | Полноэкранный MilkDrop с автоскрываемым `player_bar::show`, `devices::popup`, `dialogs::show`, `toasts` | Внутрипроцессный рендер `libprojectM` (`ENABLE_GLES=ON`) в FBO-текстуру `egui_glow` (zero-copy) + автопоказ `player_bar` по движению Magic Remote / нажатию D-pad; fallback на 75-полосный спектр при GPU без GLES 3.0 |
| `Mode::LyricsFullscreen` | `src/ui/mod.rs`, `src/ui/lyrics.rs` | 3 адаптивных раскладки (`narrow`, `>=900px` side-by-side / centered), колонка `queue::fullscreen_column` (240–380pt), фон обложки или MilkDrop | Полный паритет в полноэкранном TV-режиме с учётом overscan safe-area (`3.5%`) |
| `Mode::MainDesktopShell` | `src/ui/mod.rs`, `sidebar.rs`, `topbar.rs`, `player_bar.rs` | Нижний `player_bar` (88pt), левый `sidebar`, правая взаимоисключающая панель (`Queue`/`Lyrics`/`Friends`), `topbar`, баннеры, активная `Page` | Полный паритет с TV `zoom` (по умолчанию `1.5x`), D-pad фокусом и отключением CSD `caption_buttons` |
| `Mode::WinampWmpMiniPlayer` | `src/ui/winamp/*`, `src/winamp.rs` | Безрамочное прозрачное окно Winamp `.wsz` (Main/Shade/EQ/Playlist/Docked MilkDrop) или WMP `.wmz` (+ `others` sub-views) | In-app floating/overlay слой (`egui::Area`) поверх единого полноэкранного canvas LSM с целым масштабом `skin_scale`, перетаскиванием по `(x, y)` и отображением WMP `others` как вложенных `egui::Area` |

### 1.2. Все 16 маршрутов `Page` (`src/model.rs`) и 3 правые панели
| ID | Апстрим-модуль(и) | Точное поведение | Стратегия 100% паритета на webOS 3.5 |
| :--- | :--- | :--- | :--- |
| `Page::Home` | `src/ui/home.rs`, `made_for_you.rs`, `new_releases.rs` | Quick access, Made For You, New Releases, Recently Played, Podcasts, Top Artists, Top Tracks (`TopPeriod`) | 2D D-pad фокус по полкам и карточкам + колесо Magic Remote |
| `Page::TopSongs` | `src/ui/collection.rs` | Таблица топ-треков с переключением периода | Полный паритет + D-pad навигация по строкам |
| `Page::NewReleases` | `src/ui/new_releases.rs`, `prerelease.rs` | Новые релизы подписанных артистов и карточки пре-релизов | Полный паритет |
| `Page::Search` | `src/ui/search.rs` | Поиск с дебаунсом `280ms` (`MAX_SEARCH_OFFSET=1000`), фильтрами и прямыми `spotify:` ссылками | Фокус на строке поиска вызывает нативный webOS VKB (`SDL_StartTextInput`) |
| `Page::LikedSongs` | `src/ui/collection.rs`, `src/liked.rs` | Виртуализированная таблица `LIKED_SONGS_KEY` с фильтром, сортировкой и мультивыделением | Полный паритет + LRU-ограничение `TableRowsCache` под RAM ТВ |
| `Page::Albums` | `src/ui/library.rs` | Сетка сохранённых альбомов | Полный паритет + D-pad сетка |
| `Page::Artists` | `src/ui/library.rs` | Курсорная сетка отслеживаемых артистов | Полный паритет с автодогрузкой по курсору |
| `Page::Podcasts` | `src/ui/library.rs` | Сетка сохранённых подкастов (исключая `audiobook_shows`) | Полный паритет |
| `Page::Episodes` | `src/ui/collection.rs` | Таблица сохранённых эпизодов с прогрессом `resume_ms` | Полный паритет |
| `Page::Playlist(id)` | `src/ui/collection.rs` | Шапка, обложка, редактирование/удаление (для своих), скрытые треки, перестановка, кэш префикса | Полный паритет; перестановка треков через пункты меню «Move up / Move down» + D-pad вместо только мышиного DnD |
| `Page::Album(id)` | `src/ui/collection.rs`, `ui/prerelease.rs` | Треклист, счётчики прослушиваний, копирайты, пре-релиз и таймер | Полный паритет |
| `Page::Artist(id)` | `src/ui/artist.rs`, `ui/prerelease.rs` | Follow/Unfollow, Popular, Upcoming prerelease, Discography, Related artists, Artist Radio | Полный паритет |
| `Page::Show(id)` | `src/ui/show.rs` | Подкаст, описание, эпизоды с `resume_ms` | Полный паритет |
| `Page::Radio(seed)` | `src/ui/radio.rs`, `src/app/radio.rs` | Seeded radio mix, обновление, Save as playlist | Полный паритет |
| `Page::Queue` | `src/ui/queue.rs`, `src/history.rs` | Вкладки `Queue` и `Recents` (слияние локальной и удалённой истории), очистка, сохранение как плейлист | Полный паритет |
| `Page::Settings` | `src/ui/settings.rs`, `src/settings.rs` | Поиск по настройкам + 11 секций + очистка кэшей | Полный паритет (desktop-only опции вроде Tray/Autostart скрыты на `webos`, добавлены TV Overscan и VKB) |
| `Panel::Queue` / `Lyrics` / `Friends` | `queue.rs`, `lyrics.rs`, `friends.rs` | Взаимоисключающие правые панели (`Queue`, синхронизированные `Lyrics` с перемоткой по клику, `Friends` activity) | Полный паритет; переключение кнопками `player_bar` или цветными кнопками пульта |

---

## 2. Все 8 модальных диалогов `Dialog`, плавающие окна, контекстные меню и Drag-and-Drop

| ID | Апстрим-модуль(и) | Точное поведение | Стратегия 100% паритета на webOS 3.5 |
| :--- | :--- | :--- | :--- |
| `Dialog::CoverArt` | `src/ui/dialogs.rs` | Полноразмерный просмотр обложки | Полный паритет; закрытие по `Back`/`OK` |
| `Dialog::CreatePlaylist` | `src/ui/dialogs.rs` | Имя (`TextEdit::singleline`) + `Public` + `add_uris` | Полный паритет + webOS VKB |
| `Dialog::EditPlaylist` | `src/ui/dialogs.rs`, `playlist_cover.rs` | Имя, описание (`multiline`), `Public`, загрузка/очистка обложки (до 640px JPEG <= 256 KB base64) | Полный паритет; выбор файла обложки через встроенный in-app файловый браузер `/media/usb*` и `<app_data>` вместо `rfd` |
| `Dialog::ConfirmDeletePlaylist` | `src/ui/dialogs.rs` | Подтверждение удаления / отписки | Полный паритет |
| `Dialog::ConfirmPlaylistDuplicates` | `src/ui/dialogs.rs` | Очередь подтверждений дубликатов (`duplicate_prompts`) | Полный паритет |
| `Dialog::Shortcuts` | `src/ui/dialogs.rs`, `ui/keys.rs` | Справочник горячих клавиш | Дополнен разделом кнопок LG Magic Remote / D-pad |
| `Dialog::PremiumNeeded` | `src/ui/dialogs.rs` | Одноразовое уведомление о требовании Spotify Premium | Полный паритет |
| `Dialog::PersonalAppIntro` | `src/ui/dialogs.rs` | Онбординг персонального Spotify Web API Client ID | Полный паритет + QR-код на Spotify Developer Dashboard |
| `devices::popup` | `src/ui/devices.rs` | Список устройств: локальный плеер, Connect, Google Cast, Sonos, выходы | Полный паритет с D-pad выбором |
| `update::show` | `src/ui/update.rs`, `updates.rs` | Уведомление о новой версии с GitHub Releases | Режим read-only уведомления со ссылкой/QR на `.ipk` релиз (без самоперезаписи бинарника) |
| `PlaylistChecks` + `toasts` | `player_bar.rs`, `widgets.rs`, `ui/mod.rs` | Чеклист плейлистов на кнопке «сердечко» + всплывающие тосты | Полный паритет |
| Контекстные меню | `widgets.rs`, `sidebar.rs`, `player_bar.rs`, `winamp/mod.rs`, `milkdrop/child.rs` | Правый клик на карточках, строках треков/эпизодов, `player_bar`, мини-плеере, MilkDrop | Открываются кнопкой **Red** на пульте, долгим нажатием `OK` или правым кликом (где поддерживается) |
| Drag-and-Drop (`DragTrack`, `DragEntry`, file drops) | `widgets.rs`, `collection.rs`, `queue.rs`, `sidebar.rs`, `winamp/mod.rs` | Перетаскивание треков в плейлист/очередь, сортировка пинов в сайдбаре, дроп `.wsz`/`.wmz` | Все действия дублируются пунктами меню (Move Up/Down, Add to Playlist, Queue, Play Next, Pin/Unpin) + установка скинов через встроенный файловый браузер |

---

## 3. Полная таблица горячих клавиш и 100% маппинг на LG Magic Remote + D-pad

### 3.1. Главное окно (`src/ui/keys.rs`, `src/app.rs:4855`)
| Контекст | Десктопная клавиша | Действие (`Action`) | Маппинг на LG webOS 3.5 (Magic Remote + D-pad + USB/BT-клавиатура) |
| :--- | :--- | :--- | :--- |
| Всегда (`soloist_view != App` и `App`) | `Cmd/Ctrl + Q` / `Cmd/Ctrl + W` | `Quit` / `CloseWindow` | Долгое нажатие `Back` (`EXIT`), кнопка `Exit` на пульте, USB/BT-клавиатура |
| Всегда (`App`) | `Cmd/Ctrl + Shift + A` / `Shift + B` | Переход к артисту / альбому текущего трека | Контекстное меню `player_bar` (кнопка `Red` на `player_bar`) + клавиатура |
| Всегда | `Cmd + U` / `Ctrl + Shift + Q` / `Q` | `ToggleQueuePanel` | Кнопка **Green** на пульте + иконка в `player_bar` + клавиатура |
| Всегда | `Cmd/Ctrl + F` / `/` | `FocusSearch` | Кнопка **Blue** (или фокус на Search в `topbar`) + клавиатура |
| Всегда | `Cmd/Ctrl + B` | `ToggleSidebar` | Иконка в `topbar` + клавиатура |
| Всегда | `Cmd/Ctrl + ,` | `Open(Page::Settings)` | Иконка Settings в `sidebar`/`topbar` + клавиатура |
| Всегда | `Cmd+Shift+H` / `Ctrl+H`, `Cmd/Ctrl+L` | `Open(Page::Home)`, `Open(Page::LikedSongs)` | Пункты `sidebar` + клавиатура |
| Всегда | `Cmd+Shift+M` / `Ctrl+M` | `ToggleWinampWindow` | Долгое нажатие **Blue** / кнопка в `player_bar` и Settings + клавиатура |
| Всегда | `Cmd/Ctrl + Shift + K` | `ToggleWinampMilkdrop` | Кнопка в мини-плеере / Settings + клавиатура |
| Всегда | `Cmd/Ctrl + /` / `?` / `Shift + ?` | `ShowDialog(Dialog::Shortcuts)` | Settings -> About -> Shortcuts + клавиатура |
| Всегда (`keep_zoom`) | `Ctrl/Cmd + Plus / Minus / 0` | Масштаб `settings.zoom` (`0.5..=2.5`) | Settings -> Appearance -> Zoom + клавиатура |
| `!editing_text` | `Space` | `TogglePlay` | Аппаратные кнопки **Play / Pause** (`SDLK_AUDIOPLAY`/`PAUSE`) + `OK` на `player_bar` |
| `!editing_text` | `Alt + ArrowLeft / ArrowRight`, Mouse `Extra1/2` | `Back` / `Forward` | Кнопка **Back** (`SDL_SCANCODE_WEBOS_BACK = 482`) -> `Back`; `topbar` Back/Forward |
| `!editing_text` | `Cmd/Ctrl + ArrowLeft / ArrowRight` | `Previous` / `Next` | Аппаратные кнопки **Prev / Next** (`AUDIOPREV`/`AUDIONEXT`) или `Ch-/Ch+` |
| `!editing_text` | `Cmd/Ctrl + ArrowUp / ArrowDown` | `VolumeBy(5)` / `VolumeBy(-5)` | Системные кнопки громкости ТВ + слайдер громкости в `player_bar` |
| `!editing_text && dialog.is_none()` | `Shift + ArrowLeft / ArrowRight` | `SeekBy(-10_000)` / `SeekBy(10_000)` | Аппаратные кнопки **REW / FF** (`SDLK_AUDIOREWIND`/`AUDIOFASTFORWARD`) |
| `!editing_text && dialog.is_none()` | `M`, `S`, `R`, `B` | `ToggleMute`, `ToggleShuffle`, `CycleRepeat`, `ToggleSaved` | Кнопки `player_bar` + контекстное меню + клавиатура |
| `!editing_text && dialog.is_none()` | `L`, `F` | `ToggleLyricsPanel`, `SetLyricsFullscreen`/`MilkdropFullscreen` | Кнопка **Yellow** (цикл: Lyrics Panel -> Lyrics Fullscreen -> Immersive MilkDrop -> Off) |
| Fullscreen Lyrics + MilkDrop | `V`, `N`, `P` | `ToggleLyricsMilkdrop`, `MilkdropEffect(+1/-1)` | Кнопки `Ch+/Ch-` или `ArrowRight/Left` в полноэкранном режиме |
| Любой контекст | `Escape` | Закрыть `dialog` -> `devices::popup` -> `lyrics_fullscreen` | Кнопка **Back** (`482`) |
| Прокрутка | `PageUp`, `PageDown`, `Home`, `End` | Прокрутка страницы (`scroll_page`) | Колесо Magic Remote + `Ch+/Ch-` на списках |

### 3.2. Таблица треков, виджеты, MilkDrop и WMP
- **Таблица треков (`src/ui/collection.rs`):** `ArrowUp`/`ArrowDown` (фокус), `Shift+Up/Down` (диапазон), `Enter`/`Space` (воспроизвести), `Cmd/Ctrl+A` (выбрать все), `Cut`/`Copy`/`Paste`, `Delete`/`Backspace` (удалить из своего плейлиста), `Shift+Q` (в очередь), `Shift+N` (Play next), `Escape` (сброс выделения) — на webOS D-pad `Up/Down` + `OK` (воспроизвести) + **Red** (меню: Select, Play Next, Add to Queue, Move Up/Down, Remove).
- **Виджеты (`src/ui/widgets.rs`):** `ArrowUp`/`ArrowDown`/`Enter` в меню/пикере, `ArrowLeft`/`ArrowRight` на слайдерах — 100% нативно с D-pad.
- **Docked MilkDrop (`src/ui/winamp/milkdrop.rs`) и MilkDrop (`src/milkdrop/child.rs`):** `Esc`, `N`/`Right` (next), `P`/`Left` (prev), `H` (hard cut), `L` (lock), `R` (random/order), `Space`, `M`, `B`, `S`, `F`/`Alt+Enter`/dblclick (fullscreen), `?`/`F1` (help), `I`/`T`/`D` (углы оверлея), right-click (next) — на webOS в in-process MilkDrop доступны через D-pad, `OK`, `Back`, `Ch+/Ch-` и экранную панель управления.
- **WMP Skins (`src/ui/winamp/wmp.rs:311-320`):** проброс `Enter(13)`, `Escape(27)`, `Backspace(8)`, `Tab(9)`, `Space(32)`, `Left/Up/Right/Down(37-40)`, `Delete(46)` в JScript-скрипты скинов — сохраняется полностью (с трансляцией `WEBOS_BACK` -> `27`).

---

## 4. Полная матрица настроек (`src/settings.rs`, `src/ui/settings.rs`)

Все **11 секций Settings** и все **24 поля `SessionState`** сохраняются в JSON через `fastframe_file::write`:
1. **Spotify Soloist (`ui/soloist.rs`)**: на `webos` скрыта установка внешнего бинарника, отображается статус встроенного `librespot`-плеера.
2. **Account**: Sign out, Personal Web API Client ID (с VKB / Companion), Setup guide, Authorize.
3. **Playback / Application**: `device_name`, `bitrate` (96/160/320), `normalisation`, `autoplay`, `gapless`, `audio_cache` + размер (на webOS: 64 / 128 / 256 MB вместо 512 MB / 1 GB / 4 GB), Apply & restart, Local files folder (in-app file browser на `/media/usb*` и `<app_data>`). Опции `keep_playing_in_background`, `tray_icon`, `autostart`, `audio_buffer_ms` (Windows), `mac_notch_widget`, `mac_show_in_dock` скрыты за `cfg(feature = "desktop")`.
4. **Appearance**: `ThemeChoice` (System/Light/Dark + custom JSON + `theme_pair`), `LanguageChoice` (System + 17 локалей), `accent_from_art`, `player_bar_vis` (Off/Spectrum/Waveform), `player_bar_vis_click`, `visualizer_fps`, `sidebar_compact`, `tracklist_compact`, `zoom` (0.5–2.5, дефолт `1.5` на webOS), плюс новая настройка `tv_overscan_pct` (`0..=6%`, дефолт `3.5%`). Опции `middle_click_autoscroll` и `custom_titlebar` скрыты на `webos`.
5. **Proxy**: `ProxyMode` (Off/System/HTTP/SOCKS5) + Host/Port/User/Pass.
6. **Mini player**: переключение в Winamp/WMP overlay-режим, выбор встроенных и пользовательских `.wsz`/`.wmz`, `random_skin`, `skin_scale`. Опции `winamp_on_top` и `winamp_show_taskbar` скрыты на `webos`.
7. **MilkDrop**: включение, счётчик и загрузка паков пресетов (`presets-milkdrop-original`, `presets-cream-of-the-crop`), `milkdrop_seconds` (2–300s), `milkdrop_fps`, `milkdrop_scale` (1/2/4, дефолт `2` на webOS).
8. **Equalizer**: `eq_on`, встроенные и пользовательские пресеты, кривая АЧХ, `eq_preamp_db`, 10 ползунков `eq_bands_db`.
9. **Storage**: размеры и очистка кэша обложек, аудиокэша и истории прослушиваний.
10. **Updates**: на `webos` только проверка новых версий (`check_for_updates`), без автоперезаписи бинарника.
11. **About**: версия, релиз-ноты, Shortcuts, исходный код, ссылка на `fastframe`.
- **`SessionState` (24 поля):** `soloist_onboarding`, `soloist_output_volume`, `soloist_volume`, `device_history`, `last_page`, `recent_contexts`, `last_context`, `last_track`, `last_position_ms`, `last_added_queue`, `last_queue_rows`, `collapsed_folders`, `rootlist`, `shuffle_on`, `repeat`, `sorts`, `window_size`, `window_pos`, `window_maximized`, `queue_open`, `queue_tab`, `winamp_pos`, `milkdrop_pos`, `lyrics_fullscreen_from` — сохраняются без потери совместимости формата.

---

## 5. Аудио, DSP, локальные файлы и Spotify Soloist

| Подсистема | Апстрим-модуль(и) | Точное поведение | Паритет на webOS 3.5 |
| :--- | :--- | :--- | :--- |
| **`librespot` ядро** | `src/player.rs`, `src/sink.rs` | Vorbis/local decode, 96/160/320 kbps, gapless, `NormalisationType::Auto` + `normalisation_report`, prefetch следующего трека, `AudioKeyUnavailable` backoff, `KeptPlayer` + `set_session` reconnect, `Watch` stall (7s), `NoOpVolume` + post-limiter `VolumeRamp` (30ms, cubic) | 100% сохраняется; `fastframe_audio` заменяется на `WebOsAudioOutput` (SDL2/PulseAudio `s16le` 48 kHz, `SDL_PauseAudioDevice(1)` на паузе -> 0% CPU) |
| **10-полосный EQ** | `src/eq.rs` | Полосы `60, 170, 310, 600, 1k, 3k, 6k, 12k, 14k, 16k` Hz, ±12 dB, 6 итераций 10×10 Gaussian overlap solver, preamp, mono, balance | 100% АЧХ-паритет; `f32` тракт + FPSCR Flush-to-Zero на ARMv7 для исключения VFPv3 subnormal traps |
| **Look-ahead Limiter** | `src/limiter.rs` | Soft-knee (`-1 dB`, knee `2 dB`), attack `1.5ms`, release `100ms`, look-ahead `8ms` (353 фрейма @ 44.1 kHz) | 100% паритет (`f32` тракт + FTZ на ARMv7) |
| **Polyphase Resampler** | `src/resample.rs` | 64-tap Blackman windowed-sinc (`f32`, `LANES = 8`), точное рациональное `up/down` | 100% паритет; также ресемплит `44.1 -> 48 kHz` для PulseAudio на ТВ |
| **PCM Tap и FFT** | `src/vis.rs` | `AudioTap` (`22 050` mono сэмплов, `LAG = 8 820`), 512-pt radix-2 FFT (Hann), 19/75 полос + осциллограф @ 60 Hz | 100% паритет |
| **Локальные файлы** | `src/local_tags.rs`, `symphonia` | Декодирование MP3/FLAC любой частоты и канальности, встроенные обложки и теги текстов, `.lrc` sidecar | 100% паритет с доступом к `/media/usb*` и `<app_data>/music` |
| **Spotify Soloist** | `src/soloist/*` | Внешний бинарник Spotify (5 таргетов: Linux x64/arm64/arm32-hf, macOS arm64, Windows x64), PipeWire-мост, macOS/Windows native taps | На webOS 3.5 бинарник несовместим (ARMv7 `softfp`, нет PipeWire/RTKit) — честно отключается через `supported() == false`; весь функционал воспроизведения покрыт `librespot` |

---

## 6. Сеть, авторизация, Connect/Cast/Sonos, хранилище и кэш

| Подсистема | Апстрим-модуль(и) | Точное поведение | Паритет на webOS 3.5 |
| :--- | :--- | :--- | :--- |
| **HTTP и TLS** | `src/http.rs`, `Cargo.toml` | `reqwest 0.13` + `rustls 0.23` + `ring 0.17`, HTTP/SOCKS5 прокси, `hyper-proxy2` для `librespot` | Включается `webpki-roots` в `reqwest` и `librespot` (обход просроченного `DST Root CA X3` в `/etc/ssl/certs` webOS 3.5) |
| **Web API / Gateway / `spclient`** | `src/api/*`, `src/session_reads.rs`, `src/backend.rs` | `api.spotify.com/v1`, Pathfinder v2, `spclient`, лимит параллельных запросов (`6`/`4`), `Retry-After` | 100% паритет без изменений |
| **PKCE OAuth (2 гранта)** | `src/auth.rs`, `src/backend.rs` | `Grant::playback` (`65b70807...`, `:8898`, `streaming`) + `Grant::personal_web_api` (`:8989`, 15 scopes), `S256` PKCE, `LOGIN_TIMEOUT = 10m` | LAN Companion Flow: QR-код + `http://<tv-ip>:8898/start` (и `:8989`) + ручная вставка callback URL при необходимости |
| **Хранилище секретов** | `src/credentials.rs` | 5 слотов (`Shared`, `Personal`, `Playback`, `Proxy`, `Soloist`), выделенный поток, маркеры отзыва, `SealedFiles` (`AES-256-GCM` + `HKDF-SHA256`) | `WebOsSealedFiles`: тот же формат `spotifast-sealed-grant-1`, ключ привязан к device ID из LS2 + приватной соли (`0o600`) в `<app_data>/credential-storage/` |
| **Spotify Connect / Zeroconf** | `src/zeroconf.rs`, `src/device_history.rs` | `mdns-sd` (`_spotify-connect._tcp.local.`), HTTP `getInfo`, `addUser` (TLV + AES-192-ECB + DH + AES-128-CTR + HMAC-SHA1) | 100% паритет с выбором активного интерфейса (`wlan0`/`eth0`) и безопасным fallback при ошибке multicast |
| **Google Cast v2** | `src/cast.rs`, `assets/cast/*.der` | mDNS `_googlecast._tcp.local.`, TLS (`AnyCertificate` + проверка 4-дневного окна), Cast v2 `DeviceAuthMessage` + `rustls-webpki` + `RsaPkcs1Sha1`, `CC32E753`, `spclient /device-auth/v1/refresh` | 100% паритет (требуется системное NTP-время ТВ) |
| **Sonos** | `src/sonos.rs` | Обнаружение через mDNS (`port 1400`, `CPath = "/spotifyzc"`), управление исключительно через `spclient` Connect endpoints (без UPnP/SOAP) | 100% паритет |
| **Тексты песен** | `src/lyrics.rs` | Spotify `spclient /color-lyrics/v2/track/...`, fallback LRCLIB (`lrclib.net/api`), кэш `30d`/`7d` | 100% паритет + перевод записи кэша на атомарный `fastframe_file::write` |
| **Пути и кэши** | `src/paths.rs`, `storage.rs`, `images.rs`, `account_cache.rs`, `history.rs` | XDG dirs, обложки (`64 MiB`), `account_cache`, `history.json` (`500` записей) | `AppDirs` -> `/media/developer/apps/usr/palm/applications/<appId>/data` + `/tmp/<appId>/cache`; сжатые RAM-лимиты и реакция на `memchute` |

---

## 7. Темы, шрифты, иконки, i18n, Winamp/WMP, MilkDrop и CLI/IPC

- **Темы (`src/theme.rs`, `look.rs`, `contrib/omarchy/*`):** 18-польная `Palette` (Dark/Light + custom JSON + `theme_pair`), Omarchy-хук остаётся на Linux desktop; на webOS дефолт — тёмная TV-тема.
- **Шрифты, иконки, Emoji, BiDi, i18n:** встроенные `Inter` + `NotoEmoji.ttf`, скан `/usr/share/fonts` webOS, все **92** варианта `Icon` (**57** SVG), `unicode-bidi`, все **17 локалей** (**804** непустых `msgid`).
- **Winamp 2 `.wsz` (`src/skin/*`, `src/ui/winamp/*`):** все **17** спрайт-листов (`Main`, `CButtons`, `TitleBar`, `ShufRep`, `PosBar`, `Volume`, `Balance`, `MonoSter`, `PlayPaus`, `Numbers`, `NumsEx`, `Text`, `PlEdit`, `EqMain`, `EqEx`, `Gen`, `GenEx`), `region.txt`, `pledit.txt`, `viscolor.txt`, `text.bmp`, `harfrust` + `skrifa` + `tiny-skia` pixel text, `spotifast.wsz` — 100% паритет в in-app overlay.
- **WMP `.wmz` + JScript VM (`src/skin/wmp/*`, `src/skin/script/*`):** XML-парсер, все predefined-теги, анимации, GIF/chroma-key, песочный JScript-интерпретатор (`Limits: 400k steps, 16 MiB heap`), встроенные `spotifast-ribbon.wmz` и `spotifast-wide.wmz` — 100% паритет с адаптацией RAM-лимитов под `#[cfg(feature = "webos")]` (в апстриме: `MAX_WMP_TEXTURES = 192 MiB` в `src/winamp.rs:107` и `MAX_DECODED = 256 MiB` в `src/skin/wmp/picture.rs:19`; на webOS 3.5 целевые лимиты: `48 MiB` и `64 MiB`).
- **MilkDrop (`src/milkdrop/*`):** пресеты `.milk`, загрузка паков пресетов, оверлеи, 60/30 fps, блокировка пресета — 100% паритет через in-process GLES 3.0 FBO (без child-процесса и 42.2 MiB SHM).
- **CLI / Single-Instance IPC (`src/entrypoint.rs`, `src/single_instance.rs`, `src/link.rs`):** все **21** глагол управления (`enum Control`, `src/entrypoint.rs:107-180`) (`play-pause`, `play`, `pause`, `next`, `previous`, `seek`, `seek-to`, `volume`, `volume-up`, `volume-down`, `mute`, `shuffle`, `repeat`, `like`, `play-uri`, `play-search`, `devices`, `transfer`, `now-playing`, `show`, `reload-themes`) и deep links `spotify:` / `open.spotify.com` — на webOS single-instance гарантируется LSM, а deep links и команды управления принимаются через `argv[1]` JSON (`handlesRelaunch: true`) и локальный Unix-сокет в `/tmp/<appId>/ipc.sock`.

---

## 8. Стратегия тестирования (2 119 тестов: 2 105 unit + 14 integration в 9 файлах)

| Группа тестов | Файлы | Стратегия для десктопа и webOS 3.5 |
| :--- | :--- | :--- |
| **Unit-тесты ядра, DSP, протоколов, скинов, BiDi, UI-логики (2 105: 2 003 `#[test]` + 102 `#[tokio::test]` в 121 файле)** | `src/**/*.rs` (`app.rs` 525, `demo.rs` 179, `backend.rs` 105, `collection.rs` 60, `session_reads.rs` 55, `soloist/audio.rs` 53, `settings.rs` 49, `images.rs` 45, `skin/wmp/tests.rs` 44, `player.rs` 39 и др.) | 100% запускаются на хосте в CI (`cargo test` для `desktop` и `cargo test --no-default-features --features webos` для платформо-независимых модулей + `WebOsSealedFiles`, `TvInputAdapter`, `f32` EQ/limiter) |
| **Кроссплатформенные интеграционные тесты (6 функций в 3 файлах)** | `tests/localization.rs` (1), `tests/packaging_icons.rs` (1), `tests/branding.rs` (4) | `localization` и `packaging_icons` работают для обоих профилей; `branding` проверяет CLI на `desktop` |
| **Desktop-only интеграционные тесты (8 функций в 6 файлах)** | `tests/tray.rs` (1), `tests/startup_diagnostics.rs` (1), `tests/update_launch.rs` (2), `tests/omarchy.rs` (1), `tests/packaging_macos.rs` (1), `tests/milkdrop_frames.rs` (2) | Гейтятся под `#[cfg(feature = "desktop")]` / `#[cfg(feature = "milkdrop")]` — остаются на 100% зелёными в десктопном CI |
| **Новые webOS-проверки CI** | `packaging/webos/check-elf.sh` + `.github/workflows/webos-check.yml` | Проверка кросс-компиляции `armv7-unknown-linux-gnueabi`, `readelf -V` (нет символов новее `GLIBC_2.12`), отсутствие `DT_NEEDED` на `libpipewire`/`libX11`/`libGL`/`libstdc++`, валидация структуры `.ipk` и `appinfo.json` |
