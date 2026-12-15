# Инвентаризация крейтов, модулей, feature-флагов, шейдеров, C/C++/ObjC FFI и нативных зависимостей `spotifast` (v0.18.0)

**Эталон апстрима:** `https://github.com/crmne/spotifast`  
**Зафиксированный коммит:** `8ded37c6c07a41f2639e957a45b5d454eafee6e6` (`v0.18.0`, «Name fastframe in About, with a link to it»)  
**Целевая платформа порта:** LG webOS TV 3.5 (`ARMv7-A softfp`, `arm-webos-linux-gnueabi` / Rust `armv7-unknown-linux-gnueabi`)

---

## 1. Паспорт репозитория и структура Cargo

| Параметр | Проверенное значение по исходному коду |
| :--- | :--- |
| **Тип Cargo-проекта** | Single-package (`[workspace]` отсутствует); `[package] name = "spotifast"`, `version = "0.18.0"`, `license = "MIT"`, `default-run = "spotifast"` |
| **Rust Edition / MSRV** | `edition = "2024"`, `rust-version = "1.98"` (`Cargo.toml:5-6`) |
| **Toolchain (`rust-toolchain.toml`)** | `channel = "1.98.0"`, `components = ["rustfmt", "clippy"]` (`mise.toml` дублирует `1.98.0` + `mr-boxington = "latest"`) |
| **`.cargo/config.toml`** | Для `x86_64-pc-windows-msvc` и `aarch64-pc-windows-msvc`: `rustflags = ["-C", "target-feature=+crt-static"]`. В `[env]`: `FASTFRAME_EGUI_BIDI = "1"` (включает BiDi-переупорядочивание в `fastframe-ui` под форк `crmne/egui`). |
| **Профиль `release`** | `lto = "thin"`, `codegen-units = 1`, `strip = true`, `panic = "abort"` (`Cargo.toml:312-316`) |
| **Профиль `dev`** | `[profile.dev.package."*"] opt-level = 2`; `[profile.dev.package.projectm-sys] opt-level = 0` (исключает рассинхрон суффикса `d` между CMake и Rust) |
| **Таргеты Cargo** | `[lib]` (`src/lib.rs`, 69 модулей), `[[bin]]` `spotifast` (`src/spotifast.rs`), **9** `examples/*.rs`, **9** `tests/*.rs` |
| **Объём кодовой базы** | **172** файла в `src/` (**154** `.rs`-файла, 191 002 LOC + **18** не-Rust файлов: `src/soloist/native/{audio.h,macos.mm,windows.cpp}`, `src/omarchy_template_v1.json.tpl`, 14 тестовых артефактов в `src/testdata/`); суммарно с `tests/` и `examples/` — **194 587** строк кода |
| **`Cargo.lock`** | Формат `version = 4`, **810** пакетов (из них **45** git-пакетов из 7 репозиториев `crmne/*`) |
| **Автотесты** | **2 017** `#[test]`-функций (`2 003` unit-теста в `src/` + `14` интеграционных тестов в `tests/`) |

### Модули `src/lib.rs` (69 модулей)
- **`#[cfg(target_os = "linux")]` (2):** `appearance`, `hyprland`.
- **`#[cfg(target_os = "macos")]` (3):** `mac_links`, `mac_notch`, `mac_touchbar_crash_guard`.
- **`#[cfg(any(test, feature = "demo"))]` (1):** `demo`.
- **Общие модули (63):** `account_cache`, `api` (`mod`, `client`, `gateway`, `models`), `app` (`app.rs`, `app/radio.rs`), `auth`, `autoscroll` (`autoscroll.rs`, `active`, `inactive`, `tests`), `backend`, `bidi`, `cast`, `credentials`, `device_history`, `emoji`, `eq`, `history`, `http`, `i18n`, `images`, `liked`, `limiter`, `link`, `local_tags`, `look`, `lyrics`, `mac_menu`, `made_for_you`, `milkdrop` (`milkdrop.rs`, `child`, `engine`, `frames`, `host`, `offscreen`, `overlay`, `pane`, `shm`), `model`, `motion`, `new_releases`, `notch`, `opener`, `paths`, `player`, `playlist_cover`, `power`, `prerelease`, `resample`, `session_reads`, `settings`, `single_instance`, `sink`, `skin` (`mod`, `config`, `font`, `generic`, `layout`, `preview`, `sprites`, `zip`, `script/*` [12 файлов], `wmp/*` [13 файлов]), `skin_previews`, `soloist` (`mod`, `audio`, `install`, `native`, `native/windows_test`, `owned`, `priority`, `protocol`, `quality`, `redact`, `volume`), `sonos`, `storage` (private), `system_fonts`, `terminate`, `theme`, `thumbbar` (`thumbbar.rs`, `win.rs`), `ui` (`mod`, `artist`, `collection`, `devices`, `dialogs`, `friends`, `home`, `keys`, `library`, `line`, `login`, `lyrics`, `new_releases`, `player_bar`, `prerelease`, `queue`, `radio`, `search`, `settings`, `show`, `sidebar`, `skin_cards`, `soloist`, `topbar`, `update`, `widgets`, `winamp/{mod,equalizer,milkdrop,pixel_text,playlist,wmp}`), `updates`, `util`, `vis`, `winamp`, `window`, `zeroconf`.

### Бинарный вход, `examples/` (9) и `tests/` (9)
- **`src/spotifast.rs` + `src/entrypoint.rs`**: `[[bin]]` вызывает `entrypoint::run() -> eframe::Result<()>`.
- **`examples/`**: `cast_probe.rs`, `connect_probe.rs`, `default_skin.rs`, `discovery_probe.rs`, `friends_probe.rs`, `ribbon_skin.rs`, `rootlist_probe.rs`, `station_probe.rs`, `updater-inspect.rs`.
- **`tests/`**: `branding.rs`, `localization.rs`, `milkdrop_frames.rs`, `omarchy.rs`, `packaging_icons.rs`, `packaging_macos.rs`, `startup_diagnostics.rs`, `tray.rs`, `update_launch.rs`.

---

## 2. Граф feature-флагов и точная логика `build.rs`

### Feature-флаги (`Cargo.toml:296-311`)
| Feature | Разворачивается в | Эффект при сборке |
| :--- | :--- | :--- |
| `default` | `["milkdrop", "soloist-native-audio"]` | Полная десктопная сборка |
| `milkdrop` | `["dep:projectm-sys", "dep:winit", "dep:glutin", "dep:glutin-winit"]` | Включает CMake-сборку `libprojectM` (C++ + `bindgen`/`libclang`) и дочерний процесс `--milkdrop-child` |
| `soloist-native-audio` | `["dep:cc"]` | Включает компиляцию `macos.mm` / `windows.cpp` в `build.rs`; на Linux `native_soloist_audio()` делает немедленный `return` |
| `soloist-preview` | `["soloist-native-audio"]` | Алиас для workflow `soloist-preview.yml` |
| `demo` | `[]` | Включает `src/demo.rs` и CLI-флаги `--demo*`; не попадает в релиз |

### Логика `build.rs`
1. **`#[cfg(feature = "soloist-native-audio")] native_soloist_audio()`**:
   - Проверяет `CARGO_CFG_TARGET_OS`: `"macos"` -> `src/soloist/native/macos.mm`, `"windows"` -> `src/soloist/native/windows.cpp`, прочие ОС -> `return`.
   - Запускает `cc::Build::new().cpp(true).std("c++17").file(source)` с `rerun-if-changed` на исходник и `src/soloist/native/audio.h`.
   - macOS: `-fobjc-arc`, frameworks `Foundation`, `CoreAudio`, `AudioToolbox`.
   - Windows: `/EHsc`, библиотеки `mmdevapi`, `ole32`, `uuid`.
   - Собирает статическую библиотеку `spotifast_soloist_audio`.
2. **Безусловно:** `fastframe_i18n::build::compile_catalogs("assets/i18n")` — компилирует 16 `.po`-файлов и gettext plural-выражения в Rust-код на этапе сборки (без `libintl` в runtime).
3. **`#[cfg(windows)]` при `CARGO_CFG_TARGET_OS == "windows"`**:
   - Встраивает `packaging/windows/spotifast.ico`, `ProductName = "Spotifast"`, `FileDescription = "Spotifast"` через `winresource`.
   - При `CARGO_FEATURE_MILKDROP`: находит статический GLEW (`glew32s`, `libglew32`, `glew32`) в `%VCPKG_INSTALLATION_ROOT%/installed/{x64|arm64}-windows-{static|static-md}/lib` и линкует `static=<name>`.

---

## 3. Полная таблица прямых зависимостей (`Cargo.toml`)

### `[dependencies]`
| Крейт | Версия / Источник | Фичи (`default-features` если `false`) | Назначение |
| :--- | :--- | :--- | :--- |
| `anyhow` | `"1"` | default | Ошибки уровня приложения |
| `thiserror` | `"2"` | default | Типизированные ошибки |
| `clap` | `"4.5"` | `["derive"]` | CLI и 22 control-команды |
| `serde`, `serde_json` | `"1"` | `serde`: `["derive"]` | Конфиги, кэши, IPC |
| `log` | `"0.4"` | default | Фасад логирования |
| `notify` | `"9"` | default | Наблюдение за папкой скинов (`src/winamp.rs`) |
| `keyring-core` | `"1"` | default | Единый API хранилища секретов |
| `eframe` | `"0.38.0"` (патч git) | `default-features = false`, `["accesskit", "clipboard", "glow", "default_fonts", "links", "wayland", "x11", "persistence"]` | Оболочка окна и `glow` OpenGL UI (без `wgpu`) |
| `egui` | `"0.38.0"` (патч git) | `["monochrome_emoji_fonts"]` | Immediate-mode UI |
| `egui_extras` | `"0.38.0"` (патч git) | `["image", "svg"]` | Декодирование обложек и SVG |
| `fastframe-*` (22 крейта) | git `crmne/fastframe` `v0.19.0` | `fastframe-update`: `["reqwest"]`, остальные default | `text`, `fonts`, `icons`, `theme`, `emoji`, `ui`, `i18n`, `log`, `tray`, `shell`, `graphics`, `titlebar`, `update`, `file`, `power`, `audio`, `scroll`, `autostart`, `instance`, `dirs`, `now-playing`, `desktop` |
| `directories` | `"6"` | default | Каталог `Downloads` и совместимость путей |
| `skrifa` | `"0.44"` | default | Контуры шрифтов для Winamp/MilkDrop |
| `memmap2` | `"0.9"` | default | `mmap` системных шрифтов и SHM MilkDrop |
| `harfrust` | `"0.12"` | default | Шейпинг текста (Arabic/лигатуры) |
| `image` | `"0.25"` | `default-features = false`, `["jpeg", "png", "bmp", "webp", "gif"]` | Обложки CDN (WebP/JPEG/PNG), Winamp BMP, WMP GIF |
| `flate2` | `"1"` | default | Распаковка `.wsz`/`.wmz` и HTTP gzip |
| `tiny-skia` | `"0.11"` | default | CPU-растеризация текста Winamp/WMP/MilkDrop и иконок thumbbar |
| `projectm-sys` | `"1.2.2"` (патч `1.2.3`) | `default-features = false`, `["static"]`, `optional = true` | Статический `libprojectM` (`milkdrop`) |
| `winit`, `glutin`, `glutin-winit` | `"0.30"` (патч), `"0.32"`, `"0.5"` | `optional = true` | Дочернее OpenGL-окно MilkDrop (`milkdrop`) |
| `raw-window-handle` | `"0.6"` | default | Определение Wayland/X11/AppKit/Win32 |
| `librespot-core`, `librespot-playback` | `"0.8"` (патч git) | `default-features = false`, `["rustls-tls-native-roots"]` | Spotify сессия, аудио-поток и декодирование |
| `librespot-connect`, `librespot-metadata`, `librespot-protocol` | `"0.8"` (патч git) | `default-features = false` | Connect, метаданные, protobuf |
| `protobuf` | `"3"` | default | Парсинг `playlist4` rootlist |
| `symphonia` | `"0.5"` | `default-features = false`, `["mp3", "flac"]` | Обложки и тексты локальных файлов (`src/local_tags.rs`) |
| `rodio` | `"0.21"` | `default-features = false` | Микшер и очередь без аудио-бэкендов rodio |
| `reqwest` | `"0.13"` | `default-features = false`, `["rustls-no-provider", "json", "gzip", "http2", "blocking", "socks", "system-proxy", "query", "form"]` | Web API, Pathfinder, обложки, LRCLIB, обновления |
| `hyper-util` | `"0.1"` | `default-features = false`, `["client-proxy", "client-proxy-system"]` | Системный HTTP-прокси для `librespot` |
| `http` | `"1"` | default | Базовые HTTP-типы |
| `tokio` | `"1"` | `["rt-multi-thread", "sync", "time", "macros", "fs", "net", "io-util", "process", "signal"]` | Async runtime, файлы, сеть, процессы, сигналы |
| `tokio-tungstenite`, `futures-util` | `"0.28"`, `"0.3"` | `futures-util`: `["sink"]` | WebSocket-клиент Soloist |
| `tar`, `zip` | `"0.4"`, `"9.1.3"` | `default-features = false` (`zip`: `["deflate-flate2"]`) | Распаковка архивов Soloist |
| `sha1`, `sha2`, `md-5` | `"0.10"` | default | Хеши кэшей, профилей, Cast ID |
| `sysinfo` | `"0.36"` | `default-features = false`, `["system"]` | Поиск зависших процессов Soloist |
| `rustls`, `rustls-webpki`, `ring` | `"0.23"`, `"0.103"`, `"0.17"` | `rustls`: `["ring", "std", "tls12"]`; `webpki`: `["ring", "std"]` | Единый TLS-стек, Cast v2 X.509/SHA-1, HKDF/AES-GCM |
| `base64`, `percent-encoding`, `urlencoding` | `"0.22"`, `"2"`, `"2"` | default | Кодирование токенов и URL |
| `rfd` | `"0.17.2"` | default | Нативные диалоги выбора файлов (порталы на Linux) |
| `rand`, `open`, `jiff`, `mdns-sd`, `unicode-bidi` | `"0.9"`, `"5"`, `"0.2"`, `"0.21"`, `"0.3"` | default | ГПСЧ, браузер, даты, mDNS, BiDi |
| `hmac`, `pbkdf2`, `aes`, `ctr` | `"0.12"`, `"0.12"`, `"0.8"`, `"0.9"` | default | Криптография Spotify Connect Zeroconf `addUser` (`src/zeroconf.rs`) |

### Таргет-зависимые, `[build-dependencies]` и `[dev-dependencies]`
| Секция | Крейт | Версия / Источник | Фичи | Назначение |
| :--- | :--- | :--- | :--- | :--- |
| `cfg(unix)` | `libc` | `"0.2"` | default | Сигналы, `openpty`, `PR_SET_PDEATHSIG`, `getppid` |
| `cfg(target_os = "macos")` | `fastframe-dock` | git `crmne/fastframe` `v0.19.0` | default | Иконка Dock |
| `cfg(target_os = "macos")` | `apple-native-keyring-store` | `"1.0.2"` | `["keychain"]` | macOS Keychain |
| `cfg(target_os = "macos")` | `objc2`, `objc2-app-kit`, `objc2-foundation` | `"0.6"`, `"0.3"`, `"0.3"` | `exception`, 24 фичи AppKit, 11 фич Foundation | Меню, Notch, `GURL` links, Touch Bar guard |
| `cfg(windows)` | `windows-native-keyring-store`, `windows-sys` | `"1.1"`, `"0.60"` | 14 фич `Win32_*` | Credential Manager, DPAPI, Job Objects, ThumbBar |
| `cfg(target_os = "linux")` | `pipewire` | `"0.10.1"` | default | Приватный PipeWire-мост аудио Soloist |
| `cfg(target_os = "linux")` | `zbus-secret-service-keyring-store` | `"1.0.1"` | `["rt-tokio-crypto-rust"]` | D-Bus Secret Service без OpenSSL |
| `cfg(target_os = "linux")` | `zbus` | `"5"` | `default-features = false`, `["tokio"]` | `appearance.rs`, `credentials.rs` portal, `soloist/priority.rs` RTKit |
| `cfg(target_os = "linux")` | `x11rb` | `"0.13"` | `default-features = false` | `_NET_WM_STATE_SKIP_TASKBAR` (`src/window.rs`) |
| `build-dependencies` | `cc` (`optional`), `fastframe-i18n` (`["build"]`) | `"1"`, git `v0.19.0` | — | Сборка `macos.mm`/`windows.cpp` и `.po`-каталогов |
| `cfg(windows)` build | `winresource` | `"0.1"` | default | Ресурсы `.exe` |
| `dev-dependencies` | `polib`, `tokio` (`["test-util"]`) | `"0.3"`, `"1"` | — | Проверка `.po` против `.pot`, виртуальные часы |

---

## 4. Все git-зависимости и `[patch.crates-io]` форки (`Cargo.lock`)

Политика `.github/scripts/check-dependency-sources.py` разрешает только `crates.io` и `https://github.com/crmne/*`. В `Cargo.lock` зафиксировано **45** git-пакетов:

| Репозиторий | Тег / `rev` | Крейтов | Состав и причина форка |
| :--- | :--- | :---: | :--- |
| `crmne/fastframe` | `tag = "v0.19.0"` (`f90acaa23b41f928b700d18d07e6cc9b6ea40ecd`) | **23** | `audio`, `autostart`, `desktop`, `dirs`, `dock`, `emoji`, `file`, `fonts`, `graphics`, `i18n`, `icons`, `instance`, `log`, `now-playing`, `power`, `scroll`, `shell`, `text`, `theme`, `titlebar`, `tray`, `ui`, `update` |
| `crmne/egui` (`apps-0.38`) | `rev = "b6bb69b899a7dac61bda919a47aa95aa10def5c0"` | **10** | `ecolor`, `eframe`, `egui`, `egui-wgpu`, `egui-winit`, `egui_extras`, `egui_glow`, `emath`, `epaint`, `epaint_default_fonts` (`0.38.0`): фиксы BiDi, Wayland `Occluded`, общего data device, DwmFlush, AccessKit |
| `crmne/winit` (`apps-0.30`) | `rev = "87de1de06e4561e7a77a1f05ab337fbaac4adbb9"` | **2** | `winit` (`0.30.13`), `dpi` (`0.1.1`): Wayland `Occluded`, общий data device для clipboard/DnD, фиксы macOS/Windows |
| `crmne/cpal` | `rev = "fcd8b6ebee9d822426fa8d6839cdd89af6e0d491"` | **1** | `cpal` (`0.18.2`): имена потоков и роли для PipeWire/PulseAudio (`RustAudio/cpal#1409`), патчит также транзитивный `rodio 0.21` |
| `crmne/projectm-rs` | `rev = "93852ff7299e5a63ed1315437593fc70915c0863"` | **1** | `projectm-sys` (`1.2.3`): `CMAKE_GENERATOR`, vcpkg ARM64, сабмодуль `crmne/projectm` ветка `spotifast` (проверка длины HLSL-идентификаторов) |
| `crmne/hyper-proxy2` | `rev = "efca4811371ddae81c06be168de54194938d70b1"` | **1** | `hyper-proxy2` (`0.1.0`): перевод с `rustls 0.22` на `rustls 0.23` |
| `crmne/librespot` (`spotifast-dev`) | `rev = "46053103d75932e3fa66250d794d4dd827e67c93"` | **7** | `audio`, `connect`, `core`, `metadata`, `oauth`, `playback`, `protocol` (`0.8.0`): 22 PR-патча (`normalisation_report`, `AudioKeyUnavailable`, `set_session` reconnect, prefetch, локальные файлы любой частоты/каналов, friend activity, скрытые треки) |

---

## 5. Инвентаризация C/C++/ObjC/ASM/FFI файлов и `-sys`/`dlopen` крейтов

### Собственные C/C++/ObjC файлы в репозитории
1. `src/soloist/native/audio.h` — C ABI (`extern "C" int spotifast_soloist_audio(uint32_t pid, void *context, Control, Process, Event)`).
2. `src/soloist/native/macos.mm` — Objective-C++17 CoreAudio Process Tap (`CATapDescription`, macOS 14.2+).
3. `src/soloist/native/windows.cpp` — C++17 WASAPI process loopback (`ActivateAudioInterfaceAsync`).
4. `packaging/check-runtime-libs.c` — C99-зонд `dlopen` для 13 Linux GUI-библиотек (CI `packaging/test-install.sh`).
5. `packaging/windows/running-copy.c` и `packaging/windows/update-leftovers.c` — Win32 MSI Custom Action DLL (WiX 5.0.2).

### Внешние `#[link]` / `extern "C"` точки в Rust-коде
- `src/soloist/native.rs` (`spotifast_soloist_audio`, `cfg(any(macos, windows))`).
- `src/soloist/mod.rs:967` (`extern "C" fn stop_child()` для `atexit`).
- `src/milkdrop/engine.rs` (`glewInit` на Windows, callbacks `projectm_sys`).
- `src/mac_notch.rs` (`CoreGraphics`, `CoreText`), `src/thumbbar/win.rs` (`#[link(name = "user32")]`).

### `-sys`, `dlopen` и ASM-крейты в `Cargo.lock`
- **Присутствуют:** `projectm-sys 1.2.3` (CMake + C++17 + `bindgen`), `pipewire-sys 0.10.1` + `libspa-sys 0.10.1` (`bindgen` + `system-deps`), `alsa-sys 0.4.0` (`pkg-config`), `ring 0.17.14` (C + ASM), `wayland-sys 0.31.11` (`dlib` `dlopen`), `x11-dl 2.21.0` + `xkbcommon-dl 0.4.2` (`dlopen`), `glutin_{egl,glx,wgl}_sys` (`libloading`), `objc2-exception-helper 0.1.1` (macOS C), `linux-raw-sys`, `inotify-sys`, `dirs-sys`.
- **Проверенно ОТСУТСТВУЮТ в `Cargo.lock`:** `openssl-sys`, `aws-lc-sys`, `freetype-sys`, `fontconfig-sys`, `libdbus-sys`, `sqlite3-sys`, `gtk-sys`, `glib-sys`, `ashpd`, `zstd-sys`, `expat-sys`, `libz-sys`, `bzip2-sys`. (D-Bus — чистый Rust `zbus`; SVG/шрифты — чистый Rust `resvg`/`tiny-skia`/`skrifa`/`harfrust`; zlib — `miniz_oxide`/`zlib-rs`).

---

## 6. Шейдеры и встроенные графические / языковые активы

| Категория | Файлы в репозитории | Технические детали и влияние на webOS 3.5 |
| :--- | :--- | :--- |
| **Шейдеры MilkDrop overlay** | `src/milkdrop/overlay.rs:402,412` | Хардкод `#version 330 core` (Desktop GL 3.3). На webOS 3.5 требуется `#version 300 es` + `precision mediump float;` (или `#version 100` для ES 2.0). |
| **Шейдеры `libprojectM`** | `crmne/projectm` (внешний сабмодуль `projectm-sys`) | HLSL-to-GLSL транспилятор. По умолчанию собирается под Desktop GL 3.3; для webOS 3.5 нужна кросс-сборка CMake с `-DENABLE_GLES=ON` (GLES 3.0). |
| **Шейдеры `egui_glow`** | `crmne/egui` (`egui_glow 0.38.0`) | Поддерживает и Desktop GL, и OpenGL ES 2.0/3.0 (`#version 100` / `#version 300 es`) при передаче GLES-контекста `glow`. |
| **Иконки SVG** | `assets/icons/*.svg` (**57** файлов), `src/theme.rs` (**92** варианта `Icon`: 39 Lucide + 53 локальных SVG; 4 неиспользуемых файла: `bookmark-check.svg`, `flame.svg`, `list-start.svg`, `monitor-cog.svg`), `packaging/icons/spotifast.svg` | Растеризуются через pure-Rust `resvg`/`tiny-skia` — полностью переносимы на ARMv7. |
| **Шрифты** | `assets/fonts/NotoEmoji.ttf` (монохромный fallback), `Inter` (встроен через `fastframe-fonts`/`epaint_default_fonts`) | Переносимы; системный скан `src/system_fonts.rs` требует адаптации под `/usr/share/fonts` webOS. |
| **Встроенные скины** | `assets/skins/spotifast.wsz` (19 BMP/TXT), `assets/skins/spotifast-ribbon.wmz` (`240x420`, 56 записей), `assets/skins/spotifast-wide.wmz` (`460x180`, 56 записей) + исходники `ribbon/*`, `wide/*` | Декодируются чистым Rust (`flate2`, `image`, `src/skin/*`) — полностью переносимы. |
| **Сертификаты Google Cast** | `assets/cast/cast-root-ca.der` (969 B), `assets/cast/eureka-root-ca.der` (967 B) | Вшиты через `include_bytes!`; проверяются через `rustls-webpki` + `ring` (включая legacy SHA-1). |
| **Локализация (i18n)** | `assets/i18n/spotifast.pot` + **16** `.po` (`de-DE`, `es`, `fr`, `it`, `ja`, `ko`, `nl`, `pl`, `pt-BR`, `pt-PT`, `ru`, `sv`, `tr`, `uk`, `zh-Hans`, `zh-Hant`) + English = **17** локалей (**804** непустых `msgid`, **887** строк `msgid "` с учётом многострочных/заголовка, 0 fuzzy) | Компилируются в Rust в `build.rs` — 0 runtime-зависимостей. |
| **Ключ обновлений** | `assets/update-public-key.hex` | Ed25519 ключ для `fastframe-update` (десктоп). |

---

## 7. Разделяемые библиотеки Linux Desktop (`DT_NEEDED` / `dlopen`) vs Sysroot LG webOS 3.5

| Тип | Библиотека (Linux Desktop: `native-packages.yaml`, `check-runtime-libs.c`, `flake.nix`) | Статус на LG webOS 3.5 (ARMv7 `softfp`, `buildroot-nc4` glibc 2.12.2 / TV <= 2.24) |
| :--- | :--- | :--- |
| `DT_NEEDED` | `libc.so.6` (`>= 2.39` в десктоп-релизах) | **НЕ СОВМЕСТИМО:** на webOS 3.5 glibc <= 2.24 (тулчейн `buildroot-nc4` — glibc 2.12.2); нужны C-шимы (`getauxval`, `gettid`, `sendmmsg`). |
| `DT_NEEDED` | `libpipewire-0.3.so.0` | **ОТСУТСТВУЕТ:** PipeWire нет на webOS 3.5 (нужно исключить из зависимостей). |
| `DT_NEEDED` | `libasound.so.2` | Присутствует (`libasound.so.2.0.0`), но прямой ALSA обходит аудиополитику ТВ; вывод должен идти через `SDL2`/PulseAudio. |
| `DT_NEEDED` | `libstdc++.so.6`, `libgcc_s.so.1` | Системный `libstdc++.so.6` слишком стар для C++17; **обязательно `-static-libstdc++`** и запрет бандлинга `libstdc++.so.6` в IPK. |
| `dlopen` | `libwayland-egl.so.1` | **НЕ СОВМЕСТИМО по soname:** на webOS 3.5 библиотека называется **`libwayland-egl.so.0`**. |
| `dlopen` | `libwayland-client.so.0`, `libEGL.so.1`, `libGLESv2.so.2` | Присутствуют (через LSM + `wl_webos_shell`, без `xdg-shell`). |
| `dlopen` | `libGL.so.1`, `libX11.so.6`, `libX11-xcb.so.1`, `libXcursor.so.1`, `libXi.so.6`, `libXrandr.so.2`, `libxkbcommon-x11.so.0`, `libwayland-cursor.so.0` | **ОТСУТСТВУЮТ:** нет X11 и Desktop OpenGL; только OpenGL ES 2.0/3.0 + Wayland LSM. |
| `dlopen` | `libdbus-1.so.3` | Присутствует внутренне, но **нет desktop session bus**, MPRIS, StatusNotifier и Secret Service. |
| `dlopen` (Soloist) | `libpulse.so.0` | Присутствует на webOS 3.5 (системный PulseAudio daemon), но сам бинарник Soloist (`hardfp`) несовместим. |
| Требуется для webOS | `libSDL2-2.0.so.0` (`webosbrew/SDL-webOS`) | **ОТСУТСТВУЕТ в rootfs webOS 3.5** (появилась только в webOS 5+); **обязательно бандлить** в `lib/libSDL2-2.0.so.0` с `RPATH=$ORIGIN/lib`. |

---

## 8. Сводка CI/CD и упаковки

- **`.github/workflows/ci.yml`**: `policy` (`check-dependency-sources.py`, `check-review-evidence.py`, `test-policy-checks.py`, `check-new-settings.py`), `scope` (`ci-scope.py`), `quality` (`cargo fmt --check`, `test-metainfo.py`, `test-launchers.py`, `test-release-names.py`, `mbx clippy --locked --all-targets -- -D warnings`, `mbx doc`), `test` (Linux, Windows x64/ARM64 с проверкой `dumpbin` на отсутствие `MSVCP*.dll`/`VCRUNTIME*.dll`, macOS), `nix` (`nix build .#default`).
- **`.github/workflows/release.yml` + `native-packages.yaml`**: сборки `x86_64`/`aarch64` Linux (`.tar.gz`, `.deb`, `.rpm`, Arch, `.AppImage`+`.zsync`, `.flatpak`), `x64`/`arm64` Windows (`.zip`, `.msi` WiX 5.0.2), `universal` macOS (`.dmg`), подписанные `checksums.txt.sig`, публикация через `packaging.yml` в `pkgs.plenty.is`, AUR и Homebrew.
- **`Dockerfile` / `flake.nix`**: `ubuntu:26.04` для Takt-сборок (Clang >= 19, `cargo-xwin`); `flake.nix` патчит `projectm-sys` (`CMAKE_INSTALL_LIBDIR=lib`) и пробрасывает `LD_LIBRARY_PATH` для runtime-библиотек и `libpulseaudio`.
