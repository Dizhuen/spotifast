# Карта несовместимостей `spotifast` (v0.18.0) с LG webOS 3.5

**Эталон апстрима:** `https://github.com/crmne/spotifast` @ `8ded37c6c07a41f2639e957a45b5d454eafee6e6` (`v0.18.0`)  
Каждая несовместимость привязана к конкретному файлу/строке/крейту апстрима, точному ограничению LG webOS 3.5 и разделу решения в `audit/04-adaptation-architecture-plan.md`.

---

## 1. Верифицированный профиль целевой платформы LG webOS TV 3.5 (2017)

| Параметр | Реальная спецификация LG webOS 3.5 | Влияние на порт Spotifast |
| :--- | :--- | :--- |
| **SoC / CPU / GPU** | LG M16+ (OLED B7/C7: 4× Cortex-A53 @ 1.0 GHz + **ARM Mali-T820 MP2** @ 650 MHz, GLES 1.1/2.0/3.0/3.1) или Realtek K3Lp (UHD LCD) | Нет `f64` NEON SIMD; нет Desktop OpenGL 2.0/3.3; жёсткий лимит GPU fillrate |
| **Архитектура и ABI** | 32-bit ARMv7-A **`softfp`** (`arm-webos-linux-gnueabi`, `armv7l` ядро и userspace); Rust target: `armv7-unknown-linux-gnueabi` с `+neon,+vfp3,-soft-float` | Бинарники `hardfp` (`gnueabihf` / `ld-linux-armhf.so.3`) несовместимы по ABI и динамическому линкеру |
| **Ядро Linux** | Linux 3.10 / 4.4 без `userns` и `seccomp` | Ограничены современные сисколы; нет user-namespace песочниц |
| **libc и C++ runtime** | Тулчейн `webosbrew/native-toolchain` (`buildroot-nc4`) таргетирует **glibc 2.12.2**; на ТВ webOS 3.5 glibc <= 2.24 (webOS 4.10 = 2.24); старый системный `libstdc++.so.6` | Символы glibc >= 2.14/2.16/2.30 (`sendmmsg`, `getauxval`, `gettid`, `statx`) отсутствуют в `buildroot-nc4`; запрещено бандлить `libstdc++.so.6` (нужен `-static-libstdc++`) |
| **RAM и `memchute`** | 1.5–2.0 GB RAM (`2.0 GB` на B7/C7 + `600 MB` `/dev/zram0`), свободно для приложения ~400–630 MB; демон `/usr/sbin/memchute` шлёт `low`/`critical` и убивает процесс по OOM | Кэши десктопного Spotifast (64 + 128 + 192 + 256 MiB + 42.2 MiB SHM + `TableRowsCache`) гарантированно приводят к OOM-kill |
| **ФС и песочница** | Read-only signed `squashfs` rootfs; каталог приложения `/media/developer/apps/usr/palm/applications/<appId>/` (он же `$HOME`); `jailer -t native_devmode` (нет `CAP_SYS_NICE`) vs rooted Homebrew | Нет записи в `/usr`/`/etc`; native services сломаны до webOS 4.x; stdout/stderr уходят в никуда без лог-файла или патча `libPmLogLib.so.3` |
| **Графика и окна** | Luna Surface Manager (LSM, QtWayland): `wl_webos_shell` / `wl_shell`, **нет `xdg-shell`**, **нет X11**, **нет `libGL.so.1`**, **`libwayland-egl.so.0`** (не `.so.1`), **нет `libSDL2-2.0.so.0`** в rootfs webOS 3.5 | Требуется бандленный `webosbrew/SDL-webOS` (`$ORIGIN/lib`), строго одно полноэкранное окно и OpenGL ES 2.0/3.0 |
| **Аудио** | Системный PulseAudio (`--system=1`, `s16le` 2ch 48 kHz, quantum >= 512 фреймов) + ALSA + `AcbService` / `luna://com.webos.service.audio`; **нет PipeWire**; **NDL v1 на webOS 3.5 не имеет audio plane** (audio offload только с webOS 5+) | Вывод PCM строго через `SDL2`/PulseAudio 48 kHz `s16le` |
| **TLS и сервисы ОС** | Устаревший `/usr/share/ca-certificates/` с просроченным **DST Root CA X3**; нет десктопного браузера OAuth, нет D-Bus session bus (MPRIS, StatusNotifier, Secret Service, FileChooser/Settings portals) | Требуются встроенные `webpki-roots`, LAN Companion OAuth, `WebOsSealedFiles`, LS2 вместо D-Bus |

---

## 2. Критические блокеры сборки и линковки (P0)

| ID | Приоритет | Файлы / строки / крейты апстрима | Точная причина отказа на LG webOS 3.5 | Решение в Куске 4 |
| :--- | :---: | :--- | :--- | :--- |
| **WOS-BLD-01** | **P0** | `Cargo.toml:267-280` (`[target.'cfg(target_os = "linux")']`: `pipewire = "0.10.1"`, `zbus-secret-service-keyring-store = "1.0.1"`, `zbus = "5"`, `x11rb = "0.13"`) | Безусловная сборка под любой Linux: `pipewire-sys`/`libspa-sys` требуют `libpipewire-0.3.so.0` (отсутствует на webOS), `zbus`/`x11rb` тянут мёртвые desktop IPC-стеки | Раздел 1.1–1.2 (`optional = true` за `feature = "desktop"`) |
| **WOS-BLD-02** | **P0** | `native-packages.yaml:71` (`libc6 >= 2.39`) и `native-packages.yaml:93` (`glibc >= 2.39` для RPM), `Cargo.lock` (`std`, `libc`, `ring`, `tokio`) | Кросс-сборка под `buildroot-nc4` (glibc 2.12.2) падает или порождает неразрешимые символы `getauxval` (2.16), `sendmmsg` (2.14), `gettid` (2.30), `statx` (2.28) | Раздел 1.3 (`packaging/webos/glibc_compat.c` шим + sysroot `buildroot-nc4`) |
| **WOS-BLD-03** | **P0** | `Cargo.lock`: `wayland-sys 0.31.11` (через `eframe`/`winit`/`glutin`) | `wayland-sys` делает `dlopen("libwayland-egl.so.1")`, а в rootfs webOS 3.5 существует только `libwayland-egl.so.0` | Раздел 1.3 и 2.2 (переход на `SDL-webOS` вместо `winit`/`wayland-sys`) |
| **WOS-BLD-04** | **P0** | Отсутствие системного `libSDL2-2.0.so.0` на webOS 3.5 (появился только в webOS 5–9) | Бинарник, слинкованный с `-lSDL2`, упадёт при старте динамического загрузчика без бандлинга SDL2 | Раздел 1.3 (бандлинг `lib/libSDL2-2.0.so.0` из `webosbrew/SDL-webOS` + `RPATH=$ORIGIN/lib`) |
| **WOS-BLD-05** | **P0** | `Cargo.toml:222`, `Cargo.lock`: `ring = "0.17.14"` | Без точных `CC`/`CFLAGS` (`-march=armv7-a -mfpu=neon-vfpv3 -mfloat-abi=softfp`) C/ASM-ядро `ring` падает при кросс-компиляции или ломает `softfp` ABI | Раздел 1.3 (`.cargo/config.toml` + env для `cc`/`ring`) |
| **WOS-BLD-06** | **P0** | `Cargo.toml:144,310,328,403`: `projectm-sys = "1.2.2"` (в `Cargo.lock` разрешается в `1.2.3` через `[patch.crates-io]` `crmne/projectm-rs` на `Cargo.toml:403`; `milkdrop` в `default`) | CMake `libprojectM` ищет Desktop `libGL.so.1` + X11 заголовки и линкует C++17 `libstdc++.so.6` (конфликт с системным `libstdc++` webOS 3.5) | Раздел 1.1, 1.3, 2.4 (`--no-default-features --features webos`, опционально `webos-milkdrop` с `ENABLE_GLES=ON` + `-static-libstdc++`) |
| **WOS-BLD-07** | **P0** | `rust-toolchain.toml:5` (`1.98.0`), `Cargo.toml:313` (`lto = "thin"`), `.cargo/config.toml` | Отсутствует секция `[target.armv7-unknown-linux-gnueabi]` с кросс-линкером `arm-webos-linux-gnueabi-gcc` и флагами `+neon,+vfp3,-soft-float` | Раздел 1.3 |

---

## 3. Критические блокеры графики и оконной подсистемы (P0)

| ID | Приоритет | Файлы / строки / крейты апстрима | Точная причина отказа на LG webOS 3.5 | Решение в Куске 4 |
| :--- | :---: | :--- | :--- | :--- |
| **WOS-GFX-01** | **P0** | `Cargo.toml:38,150,358,391` (`eframe 0.38` с фичами `wayland`, `x11`, `accesskit` -> `accesskit_unix 0.24.1` D-Bus/AT-SPI2, `clipboard` -> `arboard 3.7.0`, `links` -> `webbrowser 1.2.4`; `winit 0.30`), `src/entrypoint.rs:758-765` | `winit` требует `xdg-shell` или X11 (LSM webOS 3.5 даёт только `wl_webos_shell`/`wl_shell`), а `accesskit`/`clipboard`/`links` тянут отсутствующие на webOS D-Bus/AT-SPI2/desktop-браузер стеки | Раздел 2.2 (`src/platform/webos/shell.rs` на `SDL-webOS` + `egui_glow::Painter`) |
| **WOS-GFX-02** | **P0** | `Cargo.toml:75` (`fastframe-graphics`), `src/window.rs:58` (`OpenGL 2.0 or newer`) | Запрашивается Desktop OpenGL 2.0+, которого нет на Mali-T820 (доступны только OpenGL ES 2.0/3.0 через EGL) | Раздел 2.2 (`SDL_GL_CONTEXT_PROFILE_ES` 3.0 -> fallback 2.0) |
| **WOS-GFX-03** | **P0** | `src/milkdrop/offscreen.rs:212,221` (`Api::OPENGL`, `OpenGl(3, 3)`), `src/milkdrop/overlay.rs:402,412` (`#version 330 core`), `src/milkdrop/engine.rs:219-240,322` (`glBlitFramebuffer`, `RGBA8`) | Несовместимо с OpenGL ES 2.0/3.0: `#version 330 core` не компилируется, `glBlitFramebuffer`/`RGBA8` недоступны в ES 2.0 | Раздел 2.4 (`#version 300 es`, `ENABLE_GLES=ON`, fallback на `src/vis.rs` при ES < 3.0) |
| **WOS-GFX-04** | **P0** | `src/entrypoint.rs:770-794,914-940` (`MiniWindow`), `src/ui/winamp/wmp.rs:82-87` (`show_viewport_immediate`, `with_transparent(true)`), `src/milkdrop/child.rs:84` (`--milkdrop-child`) | LSM отображает ровно **одну** полноэкранную поверхность на `appId`; дочерние/прозрачные/фигурные окна и вторичные вьюпорты не отображаются или убиваются | Раздел 2.3–2.4 (in-app floating/overlay режим + in-process MilkDrop FBO) |
| **WOS-GFX-05** | **P0** | `fastframe-titlebar` (`entrypoint.rs:511-512`), `src/window.rs:118-184` (`x11rb` `skip_x11_taskbar`), `src/hyprland.rs:25-111`, `recover_offscreen` (`entrypoint.rs:1387`) | X11/Hyprland/CSD/offscreen-механики не существуют в полноэкранном LSM | Раздел 2.1–2.2 (изоляция за `feature = "desktop"`) |

---

## 4. Критические блокеры аудио и Spotify Soloist (P0)

| ID | Приоритет | Файлы / строки / крейты апстрима | Точная причина отказа на LG webOS 3.5 | Решение в Куске 4 |
| :--- | :---: | :--- | :--- | :--- |
| **WOS-AUD-01** | **P0** | `Cargo.toml:270` (`pipewire`), `src/soloist/audio.rs` | PipeWire полностью отсутствует на webOS 3.5 | Раздел 3.1, 3.3 |
| **WOS-AUD-02** | **P0** | `src/soloist/install.rs:21` (`soloist_release_arm32.tar.gz`), `src/soloist/priority.rs:55-56` (`org.freedesktop.RealtimeKit1`) | Внешний бинарник Soloist собран под `hardfp`/новую glibc и не запускается на `softfp` webOS 3.5; RTKit D-Bus отсутствует, `setpriority(-11)` запрещён в `jailer` | Раздел 3.3 (`supported() == false`, 100% через `librespot`) |
| **WOS-AUD-03** | **P0** | `Cargo.toml:95,396` (`fastframe-audio`, `cpal`), `src/sink.rs` | `cpal` не учитывает аудиополитику webOS/PulseAudio; NDL v1 на webOS 3.5 не имеет audio plane; нужен буфер >= 512 фреймов @ 48 kHz `s16le` | Раздел 3.1 (`WebOsAudioOutput` на `SDL_OpenAudioDevice` / PulseAudio) |
| **WOS-AUD-04** | **P0** | `src/eq.rs:24-91`, `src/limiter.rs:20-95` (`f64` обработка) | ARMv7 NEON не поддерживает `f64` SIMD; скалярный VFPv3 `f64` в 2–4 раза медленнее и подвержен subnormal traps на затухании IIR-фильтров | Раздел 3.2 (`f32` тракт + FPSCR Flush-to-Zero) |

---

## 5. Критические блокеры сети, OAuth, хранилища и TLS (P0)

| ID | Приоритет | Файлы / строки / крейты апстрима | Точная причина отказа на LG webOS 3.5 | Решение в Куске 4 |
| :--- | :---: | :--- | :--- | :--- |
| **WOS-NET-01** | **P0** | `src/opener.rs:14` (`open::that`), `src/auth.rs:35,39,107` (`127.0.0.1:8898/8989`) | На webOS 3.5 нет десктопного браузера для OAuth-редиректа на `127.0.0.1` | Раздел 4.2 (LAN Companion Flow + QR-код + ручная вставка callback URL) |
| **WOS-SEC-01** | **P0** | `Cargo.toml:33,272` (`keyring-core`, `zbus-secret-service-keyring-store`), `src/credentials.rs:285,592-637` | Отсутствуют D-Bus Secret Service (`gnome-keyring`) и `org.freedesktop.portal.Secret` | Раздел 4.3 (`WebOsSealedFiles` поверх `AES-256-GCM` + `HKDF-SHA256`) |
| **WOS-TLS-01** | **P0** | `Cargo.toml:164-165,189` (`librespot-*` с `rustls-tls-native-roots`, `reqwest` с platform verifier), `src/http.rs` | Устаревший `/usr/share/ca-certificates` с просроченным `DST Root CA X3` ломает TLS к Spotify/LRCLIB/GitHub | Раздел 4.1 (`webpki-roots` в `reqwest` и `librespot`) |
| **WOS-FS-01** | **P0** | `Cargo.toml:225` (`rfd`), `src/backend.rs:790,794,1464-1485` | Нет XDG FileChooser portal / GTK на webOS 3.5 | Раздел 5 (`FilePicker`: встроенный in-app файловый браузер `/media/usb*` и `<app_data>`) |
| **WOS-FS-02** | **P0** | `src/paths.rs`, `src/settings.rs:290,518` (`audio_cache_mb: 1024`) | XDG-пути вне песочницы; 1 GiB аудиокэша превышает свободный eMMC-бюджет ТВ | Раздел 4.4 (`$HOME/data` + `/tmp/<appId>/cache`, `audio_cache_mb = 128`) |
| **WOS-NET-02** | **P0** | `src/zeroconf.rs:175` (`mdns-sd`), `src/cast.rs`, `src/sonos.rs` | Multicast `224.0.0.251:5353` может быть ограничен на части интерфейсов в `jailer` или требовать привязки к `wlan0`/`eth0` | Раздел 4.4 (явный выбор активного интерфейса + graceful fallback) |

---

## 6. Ограничения RAM, `/tmp`/SHM и ввода-вывода (P1)

| ID | Приоритет | Файлы / строки / крейты апстрима | Точная причина отказа на LG webOS 3.5 | Решение в Куске 4 |
| :--- | :---: | :--- | :--- | :--- |
| **WOS-MEM-01** | **P1** | `src/milkdrop/frames.rs:29-39` (`44 240 896` B = `42.19 MiB`), `pane.rs:179-184` (`Vec<Color32>` ~`14.06 MiB`), `engine.rs:291` (`glReadPixels`) | Суммарно >84 MiB на кадры + stall GPU/CPU от `glReadPixels` + износ флеша при записи в `/tmp` | Раздел 2.4 (in-process FBO zero-copy, лимит `<= 720p`) |
| **WOS-MEM-02** | **P1** | `src/images.rs:31` (`HELD_BYTES = 64 MiB`), `src/playlist_cover.rs:115` (`max_alloc = 128 MiB`), `src/winamp.rs:107,427` (`MAX_WMP_TEXTURES = 192 MiB`), `src/skin/wmp/picture.rs:19` (`MAX_DECODED = 256 MiB`), `src/model.rs:17-31` и `src/app.rs:709` (`TableRowsCache` без автовытеснения) | Потолок >640 MiB превышает свободную RAM ТВ (~400–630 MiB) и провоцирует `memchute` OOM-kill | Раздел 4.4 (снижение бюджетов кэшей + LRU в `TableRowsCache` + сброс по сигналу `memchute`) |
| **WOS-IO-01** | **P1** | `src/lyrics.rs:768` (`std::fs::write`), `src/winamp.rs:195-225` (`notify::recommended_watcher`) | Неатомарная запись кэша текстов повреждается при отключении питания ТВ; `notify` тратит 30s-таймеры при read-only каталоге скинов | Раздел 4.4 (`fastframe_file::write` в `lyrics.rs`; отключение `SkinWatch` без writable-папки) |

---

## 7. Отсутствующие десктопные сервисы и 10-foot UI / IME (P1)

| ID | Приоритет | Файлы / строки / крейты апстрима | Точная причина отказа на LG webOS 3.5 | Решение в Куске 4 |
| :--- | :---: | :--- | :--- | :--- |
| **WOS-SYS-01** | **P1** | `fastframe-tray`, `fastframe-now-playing` (MPRIS2), `fastframe-autostart`, `src/appearance.rs` (portal Settings), `fastframe-power`, `src/updates.rs`, `src/single_instance.rs` | На webOS 3.5 нет трея, MPRIS2, XDG autostart, portal Settings, UPower/logind, самообновления бинарников; `stdout`/`stderr` не сохраняются при запуске через SAM | Раздел 5 (LS2-адаптеры `PowerProvider`/`InstanceGuard`, файловый лог, read-only уведомление об обновлениях) |
| **WOS-UI-01** | **P1** | `src/ui/keys.rs`, `src/ui/home.rs`, `src/ui/sidebar.rs`, `src/ui/collection.rs`, `src/ui/player_bar.rs`, `src/ui/widgets.rs` | Элементы, видимые только по `hovered()`, правый клик, Drag-and-Drop и `Cmd/Ctrl`-шорткаты недоступны с D-pad пульта | Раздел 6.1 (`TvInputAdapter`, 2D D-pad focus ring, цветные кнопки R/G/Y/B, аппаратные медиа-клавиши, `Back = 482`) |
| **WOS-UI-02** | **P1** | 12+ `egui::TextEdit` (Search, Client ID, Playlist name/desc, EQ preset, Proxy, Filters), `src/window.rs`, `src/system_fonts.rs`, `src/emoji.rs` | Нет вызова системной экранной клавиатуры webOS VKB (IME); нет overscan safe-area (3–5%); отсутствуют десктопные шрифты (`Liberation`/`DejaVu`/`Arial`) и цветные emoji-шрифты | Раздел 6.2 (`SDL_StartTextInput` при фокусе `TextEdit`, overscan `3.5%`, `zoom = 1.5x`, скан `/usr/share/fonts` + встроенные `Inter` и `NotoEmoji.ttf`) |
