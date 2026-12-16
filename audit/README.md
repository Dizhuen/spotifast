# Технический аудит и Handoff-индекс порта `spotifast` на LG webOS 3.5

**Апстрим-эталон:** [`crmne/spotifast`](https://github.com/crmne/spotifast) `v0.18.0` @ `8ded37c6c07a41f2639e957a45b5d454eafee6e6`  
**Форк порта:** [`Dizhuen/spotifast`](https://github.com/Dizhuen/spotifast) (ветка `webos-3.5-port`)  
**Целевая платформа:** LG webOS TV 3.5 (`ARMv7-A softfp`, `armv7-unknown-linux-gnueabi`, `buildroot-nc4` glibc 2.12.2, Wayland `wl_webos_shell`, OpenGL ES 2.0/3.0, SDL2/PulseAudio 48 kHz `s16le`)

---

## Навигация по документам аудита

| Кусок | Файл | Содержание | Статус Critic Gate |
| :---: | :--- | :--- | :---: |
| **1** | [`01-crates-and-native-deps.md`](./01-crates-and-native-deps.md) | Инвентаризация Cargo, 810 пакетов `Cargo.lock`, 45 git-форков, feature-флагов, `build.rs`, шейдеров, C/C++/ObjC FFI и разделяемых библиотек | `PASS` (итерация 1) |
| **2** | [`02-feature-parity-matrix.md`](./02-feature-parity-matrix.md) | Полная матрица 100% функционального паритета: 16 `Page`, 8 `Dialog`, все горячие клавиши -> Magic Remote/D-pad, 11 секций настроек, DSP, сеть, скины, MilkDrop, 21 глагол CLI/IPC, 2 119 тестов (2 105 unit + 14 integration) | `PASS` (итерация 2) |
| **3** | [`03-webos35-incompatibilities.md`](./03-webos35-incompatibilities.md) | Карта всех несовместимостей с LG webOS 3.5 (22 P0 / 6 P1) с привязкой к строкам кода и реальным ограничениям платформы | `PASS` (итерация 2) |
| **4** | [`04-adaptation-architecture-plan.md`](./04-adaptation-architecture-plan.md) | План адаптации каждого системного контракта без поломки десктопных сборок (Linux/macOS/Windows) + дорожная карта Фаз 0–6 | `PASS` (итерация 2) |
| **5** | [`index.html`](./index.html) + [`progress.json`](./progress.json) | Интерактивная живая страница прогресса и машиночитаемый источник правды | `PASS` (итерация 3) |

---

## Ключевые архитектурные инварианты (Handoff для следующих сессий)

1. **Ноль регрессий на десктопе:** `default = ["desktop", "milkdrop", "soloist-native-audio"]` сохраняет 100% поведения и все 2 119 тестов апстрима (`2 105` unit + `14` integration в 9 файлах) на Linux, macOS и Windows, включая `--all-features` в `.github/workflows/ci.yml`. Профиль webOS собирается через `--no-default-features --features webos` (или `webos,webos-milkdrop`).
2. **ABI и системные библиотеки webOS 3.5:** строго `armv7-unknown-linux-gnueabi` (`softfp` с `+neon,+vfp3,-soft-float`), sysroot `buildroot-nc4` (glibc 2.12.2 + `glibc_compat.c`), `-static-libstdc++` (никогда не бандлить `libstdc++.so.6`), бандл `lib/libSDL2-2.0.so.0` из `webosbrew/SDL-webOS` с `RPATH=$ORIGIN/lib`.
3. **Однооконный GLES + нулевые копии MilkDrop:** `SDL-webOS` (`wl_webos_shell`, `SDL_WEBOS_ACCESS_POLICY_KEYS_BACK=true`) + прямой `egui_glow::Painter` на OpenGL ES 3.0/2.0; `MiniWindow`, Winamp и WMP работают как in-app overlay; MilkDrop — внутрипроцессный FBO zero-copy (`ENABLE_GLES=ON`, `#version 300 es`) без `--milkdrop-child` и 42.2 MiB SHM.
4. **Аудио и сеть без заглушек:** встроенный `librespot` + `WebOsAudioOutput` (SDL2/PulseAudio `s16le` 48 kHz, 0% CPU на паузе) + `f32`/FTZ DSP; `webpki-roots` вместо просроченного `/etc/ssl/certs`; LAN Companion QR OAuth; `WebOsSealedFiles` (`AES-256-GCM` с fallback при запрете LS2 в `jailer`); жёсткие RAM-бюджеты с реакцией на `memchute`.

---

## Журнал проверок слепых критиков (Critic Gate Log)

| Итерация | Кусок | Вердикт | Выявленный пробел и исправление |
| :---: | :---: | :---: | :--- |
| 1 | Кусок 1 | `PASS` | Все 810 пакетов `Cargo.lock`, 45 git-форков, `build.rs`, FFI, шейдеры и упаковка подтверждены по коду `8ded37c`. |
| 1 | Кусок 2 | `FAIL` | Недоучтены 102 `#[tokio::test]` (итог 2 119 вместо 2 017), 21 CLI-глагол вместо 22, не указаны апстрим-значения `MAX_WMP_TEXTURES`/`MAX_DECODED`. Исправлено. |
| 2 | Кусок 2 | `PASS` | Подтверждены все 16 `Page`, 8 `Dialog`, 11 секций Settings, 21 CLI-глагол, DSP/протоколы/скины и 2 119 тестов. |
| 1 | Кусок 3 | `FAIL` | Исправлены ссылки на `src/winamp.rs:107,427`, `src/model.rs:17-31`, `native-packages.yaml:71,93`, `projectm-sys 1.2.2 -> 1.2.3`, фичи `eframe` (`accesskit`/`clipboard`/`links`), пути `src/ui/*` и перекрёстные ссылки на Кусок 4. |
| 2 | Кусок 3 | `PASS` | Подтверждены все 22 P0 и 6 P1 несовместимостей, номера строк и перекрёстные ссылки на Кусок 4. |
| 1 | Кусок 4 | `FAIL` | Устранён `compile_error!` (ломал `--all-features` в `ci.yml`), адаптированы `src/spotifast.rs:7`, `tests/tray.rs:3`, `src/motion.rs`, добавлены опциональные `glow`/`egui_glow`/`webpki-roots`/`qrcode`, контракт `MiniWindow`, `projectm-sys` + `check-dependency-sources.py` и fallback `WebOsSealedFiles` в `jailer`. |
| 2 | Кусок 4 | `PASS` | Все 28 проблем Куска 3 покрыты контрактами без потери функций и без регрессий десктопного CI. |
| 1 | Кусок 5 | `FAIL` | Синхронизированы встроенный JSON в `index.html`, точные метрики (`191 002` LOC в `src/*.rs`, `2 119` тестов, `22 P0 / 6 P1` 1-к-1 с Куском 3). |
| 2 | Кусок 5 | `FAIL` | Внедрены XSS-безопасные `esc()`/`safeHref()` в `index.html`, заменена битая ссылка `u.total_loc` на `u.src_rs_loc`, актуализирован Critic Gate Log в `README.md`. |
| 3 | Кусок 5 | `PASS` | Подтверждены 100% синхронизация `index.html` и `progress.json`, XSS-экранирование, валидный HTML/JS и все метрики/ссылки. |
---

## Фаза 1: Кросс-сборка, Platform Abstraction, официальный `.ipk` (`ares-package`) и CI — `PASS`

- **Зелёный прогон GitHub Actions:** [`#49766089923`](https://github.com/Dizhuen/spotifast/actions/runs/49766089923) (ветка `webos-3.5-port`, коммит `3e5e505`):
  - `Desktop regression (fast)`: **`success`** (`4m 38s`, оптимизировано с `lld` + `Swatinem/rust-cache`, без тяжёлой C++ пересборки `projectM`).
  - `webOS 3.5 build & verify`: **`success`** (`9m 00s`, кросс-сборка ARMv7, `clippy -D warnings`, проверка дерева зависимостей, `verify-binary.py`, упаковка через `@webos-tools/cli@3.2.6` `ares-package`, `verify-ipk.py`).
- **Реальные метрики собранного ARMv7-бинарника и `.ipk`:**
  - Пакет: `rocks.spotifast.app_0.18.0_arm.ipk` (`4 337 152` байт, SHA256 `b3925192f2ff21d546881428d56c5b5b02eb7dce193544c5a58bd5de92457d39`, `Architecture: arm`, `webOS-Package-Format-Version: 2`, `usr/palm/packages/rocks.spotifast.app/packageinfo.json`, `cacert.pem`).
  - Бинарник `spotifast`: `4 730 620` байт (stripped), `ELF32 ARM EABI5 soft-float`, `DT_RPATH = $ORIGIN/lib` (`--disable-new-dtags`), `max GLIBC = 2.4` (`<= 2.12`), `0` `libstdc++`, `0` запрещённых desktop-библиотек, `0` неразрешённых `GLOBAL UND` символов (`7/7` гейтов `verify-binary.py`).
  - Бандл `lib/libSDL2-2.0.so.0`: `1 289 920` байт, `ELF32 ARM EABI5 soft-float`, `max GLIBC = 2.9` (`<= 2.12`), `0` `libstdc++`, `0` X11/Wayland/PulseAudio/PipeWire зависимостей (`7/7` гейтов `verify-binary.py`).
- **Critic Gate Log (Фаза 1):**
  - Кусок 1 (SDK/toolchain/`glibc_compat.c`): Iter 1 `FAIL` (SDK `bin/` в начале `PATH` перекрывал host `cmake`) → Iter 2 `PASS`.
  - Кусок 2 (Platform Abstraction + Cargo features): `PASS` (после переноса проверки в GitHub Actions и фикса `unused_mut` в `src/theme.rs:464`).
  - Кусок 3 (`.ipk` упаковка): Iter 1 `PASS` → переведено на официальный `@webos-tools/cli@3.2.6` (`ares-package`), `Architecture: arm`, `packageinfo.json`, `main: "spotifast"`, `resolution: "1280x720"`, `requiredPermissions`, `cacert.pem` по образцу `RustTube`/`SpotiRust` → повторный слепой аудит `PASS`.
  - Кусок 4 (`verify-binary.py`, 7 гейтов, 10 тестов): Iter 1 `FAIL` (`MUST_BUNDLE_LIBS` + RPATH) → Iter 2 `PASS`.
  - Кусок 5 (`.github/workflows/webos-build.yml`, `.github/workflows/ci.yml` не тронут): Iter 1 `FAIL` (`release_tag`) → Iter 2 `PASS` → оптимизация `Desktop regression (fast)` + `ares-package` `PASS`.
  - Холодный сквозной аудит реальных артефактов GitHub Actions: **`PASS`**.
