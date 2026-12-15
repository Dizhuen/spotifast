# План точной адаптации каждого системного контракта `spotifast` (v0.18.0) под LG webOS 3.5

**Эталон апстрима:** `https://github.com/crmne/spotifast` @ `8ded37c6c07a41f2639e957a45b5d454eafee6e6` (`v0.18.0`)  
**Главный инвариант:** десктопные сборки Linux (`x86_64`/`aarch64`), macOS (`universal`) и Windows (`x64`/`arm64`), их тесты (`2 119` тестов: `2 105` unit в `src/` + `14` integration в `9` файлах `tests/`) и CI (`.github/workflows/ci.yml`, включая `--all-features`) остаются на **100% нетронутыми и рабочими по умолчанию** (`default` features). Вся специфика webOS 3.5 изолируется за feature-флагом `webos` и модулями `src/platform/webos/`.

---

## 1. Стратегия Cargo features, таргета и кросс-компиляции

### 1.1. Feature-флаги `Cargo.toml`
Вводится feature `desktop` (включён в `default`), гарантирующий полную обратную совместимость десктопа, и аддитивный профиль `webos` (совместимый с `--all-features` в CI):

```toml
[features]
default = ["desktop", "milkdrop", "soloist-native-audio"]

desktop = [
    "dep:eframe", "dep:rfd", "dep:open", "dep:keyring-core",
    "dep:fastframe-tray", "dep:fastframe-shell", "dep:fastframe-graphics",
    "dep:fastframe-titlebar", "dep:fastframe-update", "dep:fastframe-power",
    "dep:fastframe-audio", "dep:fastframe-autostart", "dep:fastframe-instance",
    "dep:fastframe-now-playing", "dep:fastframe-desktop",
    "dep:pipewire", "dep:zbus", "dep:zbus-secret-service-keyring-store", "dep:x11rb",
    "librespot-core/rustls-tls-native-roots",
    "librespot-playback/rustls-tls-native-roots",
]

# Собирается строго с `--no-default-features --features webos` (или `webos,webos-milkdrop`)
webos = [
    "dep:glow", "dep:egui_glow", "dep:webpki-roots", "dep:qrcode",
    "librespot-core/rustls-tls-webpki-roots",
    "librespot-playback/rustls-tls-webpki-roots",
]

# Внутрипроцессный MilkDrop (libprojectM с ENABLE_GLES=ON) без child-процесса и SHM
webos-milkdrop = ["webos", "dep:projectm-sys"]

soloist-native-audio = ["dep:cc"]
soloist-preview = ["soloist-native-audio"]
demo = []
milkdrop = ["dep:projectm-sys", "dep:winit", "dep:glutin", "dep:glutin-winit"]
```

**Совместимость с `--all-features` в `.github/workflows/ci.yml:121,125,181,188`:**
`compile_error!` при одновременном включении `desktop` и `webos` **не используется**, так как апстримный CI безусловно запускает `clippy --all-features`, `doc --all-features` и `test --all-features`. Вместо этого:
- В `src/lib.rs` проверяется только наличие хотя бы одного бэкенда: `#[cfg(not(any(feature = "desktop", feature = "webos")))] compile_error!("Either `desktop` or `webos` feature must be enabled.");`.
- Когда включены обе фичи (`--all-features` на хосте CI), активным рантаймом и бинарным entrypoint остаётся `desktop` (`#[cfg(feature = "desktop")]`), а чистые Rust-модули `src/platform/webos/{input,sealed_files,oauth,memory_budget}` компилируются и прогоняют свои unit-тесты на хосте; нативная линковка `libSDL2` / `libluna-service2` гейтится под `#[cfg(all(feature = "webos", not(feature = "desktop")))]`.
- Релизная кросс-сборка под ТВ всегда запускается с `--no-default-features --features webos` (или `--features webos,webos-milkdrop`).
- В `src/spotifast.rs:7` безусловная сигнатура `fn main() -> eframe::Result<()>` разделяется: `#[cfg(feature = "desktop")] fn main() -> eframe::Result<()> { entrypoint::run() }` и `#[cfg(all(feature = "webos", not(feature = "desktop")))] fn main() -> Result<(), Box<dyn std::error::Error>> { entrypoint::run_webos() }`.

### 1.2. Вынос Linux-desktop зависимостей без нарушения синтаксиса Cargo
1. В `[target.'cfg(target_os = "linux")'.dependencies]` зависимости `pipewire`, `zbus`, `zbus-secret-service-keyring-store`, `x11rb` помечаются `optional = true` (включаются только через `desktop`).
2. В `[dependencies]` помечаются `optional = true`: `eframe`, `rfd`, `open`, `keyring-core`, `fastframe-{tray,shell,graphics,titlebar,update,power,audio,autostart,instance,now-playing,desktop}`, и добавляются 4 новых опциональных крейта с `crates.io` (`optional = true`, проходят `.github/scripts/check-dependency-sources.py`): `glow`, `egui_glow`, `webpki-roots`, `qrcode`.
3. Безусловно остаются кроссплатформенные pure-Rust крейты: `egui`, `egui_extras`, `fastframe-{text,fonts,icons,theme,emoji,ui,i18n,log,file,dirs,scroll}`, `skrifa`, `harfrust`, `tiny-skia`, `image`, `flate2`, `rodio`, `symphonia`, `reqwest`, `rustls`, `ring`, `tokio`, `mdns-sd`, `unicode-bidi`, `librespot-*`.
4. Из базовых `librespot-core`/`librespot-playback` убирается `rustls-tls-native-roots` — она переносится в `desktop`, а `webos` включает `rustls-tls-webpki-roots`.
5. Все desktop-only `#[cfg(target_os = "linux")]` (`src/lib.rs`: `appearance`, `hyprland`; `src/window.rs`: `skip_x11_taskbar`; `src/credentials.rs`; `src/soloist/*`; `src/entrypoint.rs`; `src/app.rs`) и `tests/tray.rs:3` (тестирует опциональный `fastframe-tray`) сужаются до `#[cfg(all(target_os = "linux", feature = "desktop"))]`. В `src/motion.rs:120,147,157` существующий `#[cfg(not(any(windows, target_os = "macos")))]` сужается до `#[cfg(all(feature = "desktop", not(any(windows, target_os = "macos"))))]`.

### 1.3. Кросс-компиляция, glibc 2.12.2 шим и упаковка `.ipk`
- **Rust target:** `armv7-unknown-linux-gnueabi` (`softfp` ABI для совместимости с `buildroot-nc4` и webOS 3.5) с аппаратными VFPv3/NEON инструкциями внутри функций:
  ```toml
  # .cargo/config.toml (дополнительно к существующим Windows-секциям)
  [target.armv7-unknown-linux-gnueabi]
  linker = "arm-webos-linux-gnueabi-gcc"
  rustflags = [
    "-C", "target-feature=+neon,+vfp3,-soft-float",
    "-C", "link-arg=-static-libstdc++",
    "-C", "link-arg=-Wl,-rpath,$ORIGIN/lib",
  ]
  ```
- **Sysroot:** `webosbrew/native-toolchain` (`buildroot-nc4`, glibc `2.12.2`). Для `ring 0.17.14` выставляются `CC_armv7_unknown_linux_gnueabi=arm-webos-linux-gnueabi-gcc` и `CFLAGS_armv7_unknown_linux_gnueabi="-march=armv7-a -mfpu=neon-vfpv3 -mfloat-abi=softfp"`.
- **C-шим совместимости (`packaging/webos/glibc_compat.c`):** реализует `getauxval` (чтение `/proc/self/auxv` `AT_HWCAP`), `gettid` (`syscall(SYS_gettid)`), `sendmmsg`/`recvmmsg` (fallback-цикл `sendmsg`/`recvmsg`) и `getrandom` (fallback `/dev/urandom`). Линкуется **после** `libstd` через `cargo:rustc-link-arg` в `build.rs` при `feature = "webos"`.
- **Бандл `SDL-webOS`:** `libSDL2-2.0.so.0` (собранный из `webosbrew/SDL-webOS` `webOS-2.30.x` с динамической загрузкой Wayland `libwayland-egl.so.0` + `wl_webos_shell` + PulseAudio) упаковывается в `lib/libSDL2-2.0.so.0`. **Запрещено** бандлить `libstdc++.so.6` (линкуется строго статически `-static-libstdc++`).
- **Упаковка `.ipk` (`packaging/webos/package-ipk.sh`):** `appinfo.json` (`id: "rocks.spotifast.app"`, `type: "native"`, `main: "spotifast"`, `handlesRelaunch: true`, `icon: "icon80.png"`, `largeIcon: "icon130.png"`) + `spotifast` (stripped ELF) + `lib/libSDL2-2.0.so.0`. Проверка перед упаковкой: `readelf -V spotifast` (ни одного символа новее `GLIBC_2.12`) и `readelf -d` (нет `libpipewire`, `libX11`, `libGL`, `libstdc++`).

---

## 2. Контракт оконного и графического стека (`PlatformShell` + `GraphicsBackend`)

### 2.1. Десктопный путь (0 изменений поведения)
На `feature = "desktop"` `src/entrypoint.rs` продолжает вызывать `fastframe_shell::Shell`, `fastframe_graphics::Graphics::run_native`, `eframe::App` и `fastframe_titlebar` без каких-либо изменений.

### 2.2. webOS 3.5 Shell (`src/platform/webos/shell.rs`)
1. До `SDL_Init(SDL_INIT_VIDEO | SDL_INIT_AUDIO | SDL_INIT_EVENTS)` выставляются hints:
   - `SDL_WEBOS_ACCESS_POLICY_KEYS_BACK = "true"` (перехват кнопки Back вместо выхода LSM).
   - `SDL_WEBOS_ACCESS_POLICY_RIBBON = "false"`.
   - `SDL_GL_CONTEXT_PROFILE_MASK = SDL_GL_CONTEXT_PROFILE_ES`: сначала запрашивается **OpenGL ES 3.0** (`MAJOR=3, MINOR=0`), при отказе — автоматический fallback на **OpenGL ES 2.0** (`MAJOR=2, MINOR=0`) с фиксацией `GraphicsCapabilities { gl_es_version }`.
2. Создаётся единственное полноэкранное окно `SDL_WINDOW_OPENGL | SDL_WINDOW_FULLSCREEN_DESKTOP` (`1920x1080` или `1280x720`), `SDL_GL_SetSwapInterval(1)`.
3. Создаётся `glow::Context::from_loader_function(SDL_GL_GetProcAddress)` и `egui_glow::Painter::new(gl, "", None, false)` без `eframe`/`winit`.
4. Фоновые потоки (`backend.rs`, `player.rs`) будят цикл ожидания (`SDL_WaitEventTimeout`) через `SDL_PushEvent` с зарегистрированным `SDL_RegisterEvents(1)` user-event.
5. События жизненного цикла SDL (`APP_WILLENTERBACKGROUND`, `APP_DIDENTERFOREGROUND`, `APP_TERMINATING`, `APP_LOWMEMORY`) маршрутизируются в `App::background_frame`, сброс кэшей и `App::save_state`.

### 2.3. Однооконный режим `MiniWindow`, Winamp `.wsz` и WMP `.wmz` (`WOS-GFX-04`)
- Вводится абстракция `WindowDrag` / `SubWindowHost`:
  - `desktop`: существующие `MiniWindow` (`src/entrypoint.rs:770-794, 914-940`), `ViewportCommand::StartDrag` (`src/ui/winamp/{mod,equalizer,playlist,milkdrop,wmp}.rs`) и `ctx.show_viewport_immediate` (`src/ui/winamp/wmp.rs:87`).
  - `webos`: `MiniWindow` (компактный мини-плеер, переключаемый через долгое нажатие Blue или меню View), Winamp (Main, Shade, EQ, Playlist, MilkDrop pane) и WMP (основной view + все `others` sub-views) рендерятся как in-app floating/overlay `egui::Area` поверх единого fullscreen canvas без создания вторичных OS-окон. Перетаскивание обновляет логические координаты `(x, y)` по `pointer.delta()` с клампингом по safe-area экрана.

### 2.4. Внутрипроцессный MilkDrop (`feature = "webos-milkdrop"`)
- Модули `child.rs`, `host.rs`, `frames.rs`, `offscreen.rs`, `shm.rs` исключаются на `webos` (0 дочерних процессов, 0 `42.2 MiB` SHM-буферов, 0 `glReadPixels`).
- `libprojectM` кросс-компилируется для `arm-webos-linux-gnueabi` с CMake toolchain-файлом (`CMAKE_TOOLCHAIN_FILE`, `PKG_CONFIG_SYSROOT_DIR`, `-DENABLE_GLES=ON`, `-DENABLE_OPENGL_ES=ON`) и статическим `-static-libstdc++`; в `projectm-sys/build.rs` при `CARGO_CFG_TARGET_ARCH == "arm"` + `feature = "webos"` исключается линковка десктопного `-lGL` в пользу `-lGLESv2 -lEGL`. С учётом `.github/scripts/check-dependency-sources.py:24-36` (разрешает git-патчи только из `https://github.com/crmne/*` в апстримном CI), правка `projectm-sys` либо оформляется PR в `crmne/projectm-rs`, либо активируется на ветке `webos-3.5-port` через локальный вендоринг / обновление allowlist для форка `Dizhuen/*`.
- Рендер кадра (`projectm_opengl_render_frame_fbo`) идёт напрямую в текстурный FBO-attachment (`<= 1280x720`, даже на 1080p UI), зарегистрированный через `egui_glow::Painter::register_native_texture` (zero-copy).
- `src/milkdrop/overlay.rs:402,412`: заголовок шейдера генерируется условно — `#version 330 core` на `desktop`, `#version 300 es\nprecision mediump float;\n` на `webos`.
- Если GPU телевизора предоставляет только OpenGL ES 2.0 (`gl_es_version < (3, 0)`), `webos-milkdrop` прозрачно переключает панель визуализации на встроенный 75-полосный спектр/осциллограф (`src/vis.rs`).

---

## 3. Контракт аудиоподсистемы (`AudioOutputBackend`) и DSP-оптимизация

### 3.1. Адаптер `WebOsAudioOutput` (`src/sink.rs`)
- На `desktop` сохраняется `fastframe-audio` (`cpal`) + `rodio` без изменений.
- На `webos` реализуется `WebOsAudioOutput` поверх `SDL_OpenAudioDevice` (PulseAudio backend `SDL-webOS`):
  - Формат: `AUDIO_S16SYS`, **48 000 Hz**, 2 канала, буфер `1024–2048` сэмплов (~21–42 мс, гарантированно >= 512 quantum webOS PulseAudio).
  - Ресемплинг `44.1 kHz -> 48 kHz` выполняется существующим полифазным ресемплером `crate::resample::Resampler::new(44_100, 48_000, 2)` (`src/resample.rs`), с последующей конверсией `f32 -> i16` с насыщением.
  - Lock-free кольцевой буфер (или `try_lock` с zero-fill fallback) в `SDL_AudioCallback` исключает блокировки аудиопотока.
  - На паузе/остановке вызывается `SDL_PauseAudioDevice(dev, 1)` -> **0% CPU** (полное соблюдение контракта `#636`).

### 3.2. ARMv7 NEON DSP-оптимизация (`src/eq.rs`, `src/limiter.rs`)
- На `webos` (ARMv7 без `f64` NEON SIMD) добавляется `f32` тракт обработки биквадов `src/eq.rs` и look-ahead лимитера `src/limiter.rs` (расчёт коэффициентов остаётся в `f64` для точной АЧХ, обработка сэмплов в `f32` с включением бита `FZ` — Flush-to-Zero — в регистре `FPSCR` на аудиопотоке, что полностью устраняет VFPv3 subnormal traps и снижает нагрузку CPU в 2–4 раза).

### 3.3. Честная интеграция Spotify Soloist
- `src/soloist/install.rs::supported()` возвращает `false` при `cfg!(feature = "webos")`.
- `src/soloist/audio.rs` (PipeWire) и `src/soloist/priority.rs` (RTKit D-Bus) исключаются за `feature = "desktop"`.
- Весь функционал локального воспроизведения, EQ, лимитера, визуализаторов и Spotify Connect на webOS 3.5 работает через встроенный `librespot`.

---

## 4. Контракт сети, TLS, OAuth, хранилища и бюджетов памяти

### 4.1. TLS без зависимости от устаревшего `/etc/ssl/certs`
- В `src/http.rs` при `feature = "webos"` `reqwest::ClientBuilder` конфигурируется с `rustls::ClientConfig` на корневом хранилище `webpki_roots::TLS_SERVER_ROOTS` + `ring::default_provider()`.
- `librespot-core` и `librespot-playback` собираются с `rustls-tls-webpki-roots`. Просроченный `DST Root CA X3` в rootfs webOS 3.5 полностью обходится.

### 4.2. OAuth без десктопного браузера (`src/auth.rs`, `src/ui/login.rs`)
Реализуется **LAN Companion Flow** для обоих грантов (`Grant::playback` `:8898` и `Grant::personal_web_api` `:8989`):
1. `TcpListener` биндится на `0.0.0.0:{8898|8989}` (при наличии LAN IP ТВ) с одноразовым криптостойким PKCE `verifier` и CSRF `state`.
2. Экран входа (`src/ui/login.rs`) генерирует и рисует **QR-код** (`qrcode`) и короткий URL `http://<tv-ip>:8898/start` (для телефона в той же Wi-Fi сети).
3. Телефон открывает `/start`, переходит на `accounts.spotify.com/authorize`, а после подтверждения callback приходит на ТВ (либо, если Spotify Developer App разрешает только `http://127.0.0.1:8989/login`, страница `/start` на телефоне даёт одношаговую форму вставки итогового redirect URL из адресной строки обратно на ТВ).
4. После получения `code` цикл обмена токена (`POST /api/token`) остаётся полностью идентичным `src/auth.rs`.

### 4.3. Защищённое хранилище учётных данных (`src/credentials.rs`)
- На `webos` вместо `zbus-secret-service-keyring-store` и `org.freedesktop.portal.Secret` подключается `WebOsSealedFiles` поверх уже существующего в `src/credentials.rs` формата `spotifast-sealed-grant-1` (`ring::hkdf::HKDF_SHA256` + `ring::aead::AES_256_GCM`, 12-байтный случайный nonce, AAD `rocks.spotifast.Spotifast\n<key>`, права `0o600`).
- Мастер-ключ деривируется из аппаратного идентификатора ТВ (через LS2 `luna://com.webos.service.tv.systemproperty/getSystemInfo` `nduid`/MAC) + 32-байтной случайной соли в `<app_data>/credential-storage/.salt` (`0o600`). **Fallback при запрете ACG в `jailer -t native_devmode`:** если вызов LS2 `getSystemInfo` отклоняется политикой песочницы, ключ деривируется из `/etc/machine-id` (если доступен на чтение) + `appId` + 32-байтного локального ключевого материала `<app_data>/credential-storage/.device_key` (`0o600`), генерируемого криптостойким CSPRNG (`ring::rand::SystemRandom`) при первом запуске.

### 4.4. Пути, кэши, mDNS и атомарная запись (`paths.rs`, `settings.rs`, `images.rs`, `lyrics.rs`, `zeroconf.rs`)
- **`src/paths.rs`:** на `webos` `AppDirs` использует `$HOME/data` (`/media/developer/apps/usr/palm/applications/rocks.spotifast.app/data`) для `config`/`state` и `/tmp/rocks.spotifast.app/cache` для эфемерного кэша.
- **Сжатые бюджеты RAM/eMMC (`#[cfg(feature = "webos")]`):**
  - `settings.rs`: `audio_cache_mb = 128` (опции UI: 64 / 128 / 256 MB).
  - `images.rs`: `HELD_BYTES = 24 MiB` (вместо 64 MiB), `MAX_ART_BYTES = 2 MiB`.
  - `playlist_cover.rs`: `max_alloc = 32 MiB` (вместо 128 MiB).
  - `src/winamp.rs:107,427`: `MAX_WMP_TEXTURES = 48 MiB` (вместо 192 MiB).
  - `skin/wmp/picture.rs`: `MAX_DECODED = 64 MiB` (вместо 256 MiB).
  - `src/model.rs:17-31` / `src/app.rs:709` (`TableRowsCache`): добавляется LRU-вытеснение при превышении `8 MiB` (`table_rows_retained_bytes()`).
- **`src/lyrics.rs:768`:** замена `std::fs::write` на атомарный `fastframe_file::write` (защита от битого JSON при выключении ТВ из розетки).
- **`src/winamp.rs`:** `SkinWatch` (`notify`) пропускается, если папка скинов недоступна для записи.
- **`src/zeroconf.rs`:** при ошибке `ServiceDaemon::new()` (ограничения multicast в `jailer`) возвращается безопасный пустой список без паники, с явным выбором активного сетевого интерфейса (`wlan0`/`eth0`).

---

## 5. Контракт системных сервисов (LS2 вместо D-Bus / Portals / Tray / MPRIS / Updater)

| Контракт | Десктоп (`feature = "desktop"`) | LG webOS 3.5 (`feature = "webos"`) |
| :--- | :--- | :--- |
| **`AppearanceProvider`** | `src/appearance.rs` (`zbus` `org.freedesktop.portal.Settings`) | Тёмная TV-тема по умолчанию (`dark = Some(true)`), без D-Bus |
| **`PowerProvider`** | `fastframe-power` (UPower/logind/App Nap) | LS2 (`libluna-service2.so.3` через `dlopen` + `LSRegister(<appId>)`): предотвращение скринсейвера во время воспроизведения + реакция на `SDL_APP_LOWMEMORY` / `memchute` со сбросом кэша обложек и `TableRowsCache` |
| **`UrlOpener`** | `src/opener.rs` (`open::that` / `ShellExecuteW`) | Показ QR-кода в модальном диалоге + опциональный вызов LS2 `luna://com.webos.applicationManager/launch` |
| **`FilePicker`** | `rfd::AsyncFileDialog` (`src/backend.rs`) | Встроенный in-app файловый браузер по `/media/usb*`, `/media/internal` и `<app_data>` (для обложек плейлистов, локальных аудиофайлов и скинов `.wsz`/`.wmz`) |
| **`InstanceGuard`** | `fastframe-instance` (`src/single_instance.rs`) | Single-instance обеспечивается LSM нативно; `argv[1]` JSON (`handlesRelaunch: true`) передаёт deep links `spotify:` в `ControlCommand::OpenLink`, опциональный Unix-сокет `/tmp/<appId>/ipc.sock` для 21 CLI-команды (`enum Control`) |
| **`TrayHost` / `MediaSession` / `Autostart` / `Updater`** | `fastframe-{tray,now-playing,autostart,update}` | `TrayHost` и `Autostart` отключены; `MediaSession` обрабатывает аппаратные медиа-клавиши пульта через SDL2; `Updater` работает в read-only режиме (уведомление + QR на `.ipk`, без самоперезаписи) |
| **Логирование** | `fastframe-log` + stdout/stderr | `fastframe-log` пишет в `<app_data>/logs/spotifast.log` (ротация 10 MiB), так как stdout/stderr под SAM не сохраняются |

---

## 6. Контракт 10-foot UI, D-pad/Magic Remote, шрифтов и VKB (IME)

### 6.1. Единый слой `TvInputAdapter` (`src/platform/webos/input.rs`)
- **Кнопки пульта:**
  - `SDL_SCANCODE_WEBOS_BACK` (`482`) -> `Escape` / `Action::Back` (в `wmp.rs` -> keycode `27`).
  - Аппаратные медиа-клавиши `Play`/`Pause`/`Stop`/`Next`/`Prev`/`Rewind`/`FastForward` -> `TogglePlay`/`Pause`/`Next`/`Previous`/`SeekBy(±10_000)`.
  - Цветные кнопки: **Red** -> Context Menu текущего сфокусированного элемента, **Green** -> `ToggleQueuePanel`, **Yellow** -> цикл Lyrics / Fullscreen Lyrics / MilkDrop, **Blue** -> Search (короткое) / Mini-player overlay (долгое).
  - Magic Remote pointer + scroll wheel + click работают нативно через события мыши SDL2.
- **2D D-pad фокус и отказ от hover-only UX:**
  - Видимый контрастный `focus ring` на всех карточках, строках `sidebar`, кнопках `player_bar` и строках таблиц.
  - Все hover-only элементы (круглая кнопка Play на карточках, троеточие строки трека, кнопка раскрытия обложки) отображаются также при D-pad фокусе.
  - Все Drag-and-Drop сценарии (`DragTrack`, `DragEntry`) полностью доступны через пункты контекстного меню (Move Up/Down, Add to Playlist, Queue, Play Next, Pin/Unpin).

### 6.2. Overscan, масштабирование, VKB (IME) и шрифты
- **Overscan Safe-Area:** внешний отступ `tv_overscan_pct` (по умолчанию `3.5%`, настраивается в Settings `0..=6%`) вокруг всего корневого контейнера (`topbar`, `sidebar`, `player_bar`, `lyrics::fullscreen`).
- **Масштаб:** `settings.zoom` по умолчанию `1.5` на `webos` (для читаемости с 3 метров на 1080p/720p).
- **Виртуальная клавиатура (webOS VKB / IME):** при `ctx.wants_keyboard_input()` (фокус на любом из 12+ `egui::TextEdit`) вызывается `SDL_StartTextInput()` + `SDL_SetTextInputRect(...)`, при снятии фокуса — `SDL_StopTextInput()`.
- **Шрифты:** встроенные `Inter` и `NotoEmoji.ttf` гарантируют рендер интерфейса и эмодзи; `src/system_fonts.rs` на `webos` сканирует `/usr/share/fonts` (добавляя LG Smart / Noto CJK fallback для CJK/кириллицы/арабского текста).

---

## 7. Поэтапная дорожная карта реализации (Фазы 0–6) и регрессионный CI

| Фаза | Объём работ | Критерии приёмки (Definition of Done) |
| :--- | :--- | :--- |
| **Фаза 0: Аудит и фундамент** | Форк `Dizhuen/spotifast`, 5 проверенных критиком кусков аудита, живая страница `audit/index.html` + `progress.json` | 5/5 `PASS` от слепых критиков, пуш в форк GitHub |
| **Фаза 1: Toolchain, Cargo и Sysroot** | Feature `desktop` vs `webos`, `optional = true` для Linux-desktop крейтов, `glibc_compat.c`, `.cargo/config.toml`, Docker-сборка `buildroot-nc4` + `SDL-webOS` | `cargo test` на десктопе 100% зелёный; `cargo build --target armv7-unknown-linux-gnueabi --no-default-features --features webos` собирает ELF с `readelf -V <= GLIBC_2.12` |
| **Фаза 2: SDL2 + GLES Shell** | `src/platform/webos/shell.rs`, `egui_glow::Painter` на GLES 2.0/3.0, lifecycle hooks | Запуск окна Spotifast на webOS 3.5 ТВ / эмуляторе без падений |
| **Фаза 3: Audio & DSP** | `WebOsAudioOutput` (SDL2/PulseAudio 48kHz `s16le`), `f32` EQ/limiter + FTZ, отключение Soloist | Стабильное воспроизведение 320 kbps + локальных FLAC/MP3, 0% CPU на паузе, работающий 10-band EQ |
| **Фаза 4: TLS, OAuth, Credentials & Storage** | `webpki-roots`, LAN Companion QR OAuth, `WebOsSealedFiles`, `AppDirs` в `$HOME/data`, RAM-лимиты + `memchute`, атомарный `lyrics.rs` | Успешный вход без браузера, сохранение токена после перезапуска, работа Spotify Connect / Cast / Sonos |
| **Фаза 5: 10-foot UI, VKB, LS2 & i18n** | `TvInputAdapter`, 2D D-pad focus ring, VKB IME, overscan `3.5%`, in-app FilePicker, LS2 power/screen-saver | Все 16 `Page` и 8 `Dialog` управляются с пульта без мыши, все 17 локалей и 92 иконки отображаются корректно |
| **Фаза 6: Winamp/WMP, MilkDrop GLES & IPK** | In-app overlay для `.wsz`/`.wmz`, in-process MilkDrop GLES 3.0 FBO (`webos-milkdrop`), сборка `.ipk` + soak-тест | Релизный `.ipk` устанавливается через `ares-install`, работает стабильно в пределах RAM-бюджета без OOM-kill |

**Матрица регрессионного CI:**
- Существующий `.github/workflows/ci.yml` остаётся обязательным gate для всех PR (Linux/macOS/Windows `default` + `--all-features`, 2 119 тестов: 2 105 unit + 14 integration).
- Добавляется `.github/workflows/webos-check.yml`: кросс-сборка `armv7-unknown-linux-gnueabi` (`--no-default-features --features webos`), проверка `readelf -V` (`<= GLIBC_2.12`), проверка `DT_NEEDED`, сборка `.ipk`.
