# LG webOS 3.5 Port — Hardware Constraints, Pitfalls & Verification Rules

> **Read this before modifying any webOS code, shaders, packaging, or CI workflow.**
> Every constraint below was verified directly on real **LG webOS 3.5** TV hardware (`ARM Mali-400 MP`, `glibc 2.12.2`, `EGL 1.4`, `Wayland`) and encoded into automated CI gates.

---

## 1. Verified Target Hardware & Runtime Profile

| Parameter | Verified Real-TV Value |
|---|---|
| CPU / Rust Target | ARMv7-A (Cortex-A9), `armv7-unknown-linux-gnueabi` (softfp EABI, `+vfp3,+neon`) |
| OS / libc | LG webOS 3.5, `glibc 2.12.2` (`openlgtv/buildroot-nc4` `2026.11-webos`) |
| Max Allowed GLIBC Symbol | `GLIBC_2.12` (current binary achieves `GLIBC_2.4` via `packaging/webos/glibc_compat.c`) |
| GPU | `ARM` / `Mali-400 MP` |
| Graphics API | **OpenGL ES 2.0** (`GLSL ES 1.00`, `EGL 1.4`, `SRGB framebuffer Support: false`) |
| Display Resolution | `1280x720` fullscreen (`resolution: "1280x720"` in `appinfo.json`) |
| Executable Path | `/media/developer/apps/usr/palm/applications/rocks.spotifast.app/spotifast` |
| `HOME` / Writable Dir | `/media/developer/apps/usr/palm/applications/rocks.spotifast.app` |
| System `LD_LIBRARY_PATH` | `/mnt/bsppart/bsp/lib:/mnt/bsppart/bsp/usr/lib:/mnt/license/usr/lib:/usr/lib:<app>/lib` |
| Wayland / EGL Env | `EGL_PLATFORM=wayland`, `WAYLAND_DISPLAY=wayland-0`, `XDG_RUNTIME_DIR=/tmp/xdg`, `XKB_CONFIG_ROOT=/usr/share/X11/xkb` |

### Verified `GL_EXTENSIONS` on Target TV (`ARM Mali-400 MP`)
```text
GL_OES_texture_npot GL_OES_vertex_array_object GL_OES_compressed_ETC1_RGB8_texture
GL_EXT_compressed_ETC1_RGB8_sub_texture GL_OES_standard_derivatives GL_OES_EGL_image
GL_OES_depth24 GL_ARM_rgba8 GL_ARM_mali_shader_binary GL_OES_depth_texture
GL_OES_packed_depth_stencil GL_EXT_texture_format_BGRA8888 GL_OES_vertex_half_float
GL_EXT_blend_minmax GL_OES_EGL_image_external GL_OES_EGL_sync GL_OES_rgb8_rgba8
GL_EXT_multisampled_render_to_texture GL_EXT_discard_framebuffer GL_OES_get_program_binary
GL_ARM_mali_program_binary GL_EXT_shader_texture_lod GL_EXT_robustness
GL_OES_depth_texture_cube_map GL_KHR_debug GL_ARM_shader_framebuffer_fetch
GL_ARM_shader_framebuffer_fetch_depth_stencil GL_OES_mapbuffer GL_KHR_no_error
```
**Critical absences:**
- **`GL_OES_element_index_uint` is NOT supported.**
- **`GL_FRAGMENT_PRECISION_HIGH` is NOT defined** in fragment shaders.
- **OpenGL ES 3.0 / `#version 300 es` is NOT supported.**

---

## 2. Critical Runtime & Graphics Pitfalls (Never Re-Introduce)

### 2.1. SDL2: Always Load System `/usr/lib/libSDL2-2.0.so.0` First
- **Failure mode:** Bundled `buildroot-nc4` `libSDL2-2.0.so.0` fails `SDL_Init(SDL_INIT_VIDEO)` on stock webOS 3.5 with `wayland not available`.
- **Rule:** `dlopen` candidate order MUST try LG's native `/usr/lib/libSDL2-2.0.so.0` first. Treat non-essential SDL2 functions as `Option<...>` (`opt_sym!`).
- **Rule:** Initialize with `SDL_Init(SDL_INIT_VIDEO)` only (not `SDL_INIT_EVERYTHING`). Set Wayland env vars with `setenv(..., overwrite = 0)` so host E2E tests (`EGL_PLATFORM=x11`) can override them.
- **Rule:** Apply webOS SDL hints before `SDL_Init`:
  - `SDL_WEBOS_ACCESS_POLICY_KEYS_BACK=true`
  - `SDL_WEBOS_ACCESS_POLICY_KEYS_EXIT=true`
  - `SDL_WEBOS_ACCESS_POLICY_RIBBON=false`

### 2.2. EGL 1.4: Never Resolve Core GLES2 Functions via `SDL_GL_GetProcAddress`
- **Failure mode:** On webOS 3.5 EGL 1.4, `eglGetProcAddress` / `SDL_GL_GetProcAddress` returns `NULL` for core GLES2 symbols (`glGetString`, `glShaderSource`, etc.), causing an instant `SIGSEGV` before anything renders.
- **Rule:** `dlopen("libGLESv2.so.2")` and resolve symbols with `dlsym` **first**; use `SDL_GL_GetProcAddress` only as a fallback when `dlsym` returns `NULL`.
- **Rule:** Request GLES context version **`2.0` first** (`[(2, 0), (3, 0)]`).

### 2.3. Mali-400 MP GLSL ES 1.00 Preprocessor Bug (`P0001`)
- **Failure mode:** `egui_glow::Painter::new` fails with:
  `OpenGL: 0:18: P0001: Error parsing constant expression`
  because Mali-400 MP's preprocessor does **not** short-circuit `#if defined(GL_FRAGMENT_PRECISION_HIGH) && GL_FRAGMENT_PRECISION_HIGH == 1` when `GL_FRAGMENT_PRECISION_HIGH` is undefined.
- **Do NOT fix with `#define GL_FRAGMENT_PRECISION_HIGH 0`:** `GL_*` macro names are reserved by GLSL ES 1.00 spec §3.3 and rejected by strict compilers.
- **Rule:** Keep the `glShaderSource` shim (`sanitize_gles100_shader_for_mali400` in `src/platform/webos/gles_renderer.rs`) rewriting that condition to `#ifdef GL_FRAGMENT_PRECISION_HIGH`.

### 2.4. OpenGL ES 2.0 Texture Format (`GL_RGBA8` vs `GL_RGBA`)
- **Failure mode:** On non-WebGL ES 2.0, `egui_glow` passes `internalformat = GL_RGBA8 (0x8058)` with `format = GL_RGBA (0x1908)`. OpenGL ES 2.0 spec §3.7.1 requires `internalformat == format`, so Mali-400 MP rejects font atlases and textures with `GL_INVALID_VALUE` (black/invisible text & icons).
- **Rule:** Keep the `glTexImage2D` shim in `src/platform/webos/gles_renderer.rs` translating `GL_RGBA8` (`0x8058`) and `GL_SRGB8_ALPHA8` (`0x8C43`) to `format` (`GL_RGBA`) on GLES 2.0 contexts.

### 2.5. Missing `GL_OES_element_index_uint` (`u32` -> `u16` Indices)
- **Failure mode:** `egui_glow` uploads `u32` index buffers and calls `glDrawElements(..., GL_UNSIGNED_INT, 0)`. Because Mali-400 MP lacks `GL_OES_element_index_uint`, every draw call fails with `GL_INVALID_ENUM` (blank screen).
- **Rule:** Keep the `glBufferData(GL_ELEMENT_ARRAY_BUFFER, ...)` and `glDrawElements` shims in `src/platform/webos/gles_renderer.rs` that automatically downcast `u32` -> `u16` (`GL_UNSIGNED_SHORT`) whenever `GL_OES_element_index_uint` is absent. Keep per-mesh vertex counts under `65535`.

### 2.6. Sandboxed `jailer`: Missing `/dev/urandom` (`ENOENT`) & Linux 3.10 Missing `SYS_getrandom` (`ENOSYS`)
- **Failure mode:** On real LG webOS 3.5 TVs running Linux 3.10.19 inside the webOS app `jailer`, `SYS_getrandom` returns `ENOSYS` and `/dev/urandom` may be absent (`ENOENT`, os error 2). `rand-0.9` / `getrandom-0.3` (`ThreadRng`, e.g., `tv_auth::generate_lan_token`) panics on boot with `could not initialize ThreadRng: No such file or directory (os error 2)`, and `getrandom-0.2` (`ring` / `rustls` / `librespot`) hits the same failure path.
- **Rule:** `packaging/webos/glibc_compat.c` MUST provide an exported `getrandom()` shim (via `-Wl,--dynamic-list=webos_dynsym.list` so `dlsym(RTLD_DEFAULT, "getrandom")` finds it) and `__wrap_syscall` (`-DWEBOS_WRAP_SYSCALL` + `-Wl,--wrap=syscall`) intercepting `SYS_getrandom` (`384` on ARM). When kernel `SYS_getrandom`, `/dev/urandom`, and `/dev/random` are unavailable, it falls back to a thread-safe RFC 8439 ChaCha20 CSPRNG seeded from kernel `AT_RANDOM` (`getauxval`), `/proc/sys/kernel/random/uuid`, `/proc/sys/kernel/random/boot_id`, `/proc/uptime`, `/proc/self/stat`, `/etc/machine-id`, `gettimeofday()` (`GLIBC_2.4`), PID/PPID/TID, and ASLR addresses, ratcheting the key after every call.

### 2.7. LG webOS 3.5 `libSDL2-2.0.so.0` `SDL_KeyboardEvent` +4-Byte ABI Shift & Real Remote Scancodes
- **Failure mode:** LG's system `/usr/lib/libSDL2-2.0.so.0` on webOS 3.5 inserts a 4-byte field at offset 12 of `SDL_KeyboardEvent` before `state`/`repeat`/`keysym`. Reading `scancode` at standard offset 16 yields `0x80800001`/`0x80800000`/`0x00000001` (`state` + padding), causing all remote buttons to fail mapping (`mapped=None`).
- **Rule:** Always decode keyboard events via `DecodedSdlKey::from_sdl_event(&ev)` in `src/platform/webos/display.rs`, which auto-detects the webOS +4 ABI while preserving standard SDL2 ABI on desktop/CI hosts. Verified real-TV LG webOS 3.5 scancodes: D-pad `79/80/81/82`, OK `40`, Back `482`, Color buttons `486/487/488/489` (Red/Green/Yellow/Blue), Media `451` (Rew), `452` (Play), `72` (Pause), `120` (Stop), `453` (FF), `496/497` (CH+/CH-).

---

## 3. Packaging & Linker Constraints (`.ipk`)

- **Official Packager Required:** Always package `.ipk` via LG's official `@webos-tools/cli@3.2.6` (`ares-package`) in `packaging/webos/package-ipk.sh`. Hand-assembled `ar`/`tar` `.ipk` files fail installation on real TVs.
- **Required Package Metadata:** `Architecture: arm`, `usr/palm/packages/rocks.spotifast.app/packageinfo.json`, `cacert.pem`, verified by `packaging/webos/verify-ipk.py`.
- **`appinfo.json`:** Keep `main: "spotifast"`, `resolution: "1280x720"`, `supportGIP: false`, valid `requiredPermissions`. Do **not** add deprecated `disableBackHistoryAPI`.
- **Linker `DT_RPATH`:** `.cargo/config.toml` MUST keep `-Wl,--disable-new-dtags,-rpath,$ORIGIN/lib` so the binary emits `DT_RPATH` (required by glibc 2.12; `DT_RUNPATH` is ignored for transitive libs).
- **Zero Desktop Crates in webOS Build:** `--no-default-features --features webos` MUST NEVER pull `x11rb`, `zbus`, `pipewire`, `eframe`, `winit`, `glutin`, `rfd`, `keyring-core`, `fastframe-tray`, `projectm-sys`, or direct `open`. Enforced in CI via `cargo tree`.

---

## 4. Diagnostics & Crash Observability on Real TV

Logs cannot be pulled directly from the user's TV via SSH/CLI.
- `src/platform/webos/log_server.rs` (`0.0.0.0:8787`, endpoints `/`, `/logs.txt`, `/status.json`) MUST bind **synchronously** before any SDL2/EGL/GLES call.
- Every startup milestone MUST update atomic checkpoints (`STEP_NAMES[0..=10]`) and flush to `$HOME/spotifast-last.log` (loading the previous run's log before truncating).
- Async-signal-safe POSIX signal handlers (`SIGSEGV`, `SIGABRT`, `SIGILL`, `SIGBUS`, `SIGFPE`) pause the crashing thread so the HTTP log thread stays reachable at `http://<TV-IP>:8787/` with the exact failing checkpoint.

---

## 5. Build, CI & Emulator Testing Constraints

- **Offload Heavy Builds to GitHub Actions:** Never run heavy Rust cross-compilations inside constrained 2-vCPU sandboxes. Use `.github/workflows/webos-build.yml` (do **not** modify upstream `.github/workflows/ci.yml`).
- **`qemu-arm` + `glibc 2.12.2` Sysroot Incompatibility:** `buildroot-nc4`'s ancient `glibc 2.12.2` `ld-linux.so.3` segfaults immediately under `qemu-arm` on modern Linux 6.x hosts (even for a 3-line `hello.c`).
  - **Rule:** Compile and run ELF/ABI verification (`verify-binary.py`) against `buildroot-nc4` (`WEBOS_SYSROOT`), then execute the ARMv7 binary under `qemu-arm -cpu cortex-a9 -L /usr/arm-linux-gnueabi` (`libc6-armel-cross` + `libgcc-s1-armel-cross`), which is forward-compatible with `GLIBC <= 2.4`.
- **Versioning Scheme:** `Cargo.toml` (`0.18.0`) tracks the upstream Spotifast version, whereas `packaging/webos/appinfo.json` (`0.0.7`) defines the independent webOS port version. `build.rs` exports `appinfo.json`'s version as `SPOTIFAST_WEBOS_VERSION`, and `.github/workflows/webos-build.yml` publishes tag `webos-v<appinfo.json version>` (asset `rocks.spotifast.app_<appinfo.json version>_arm.ipk`).
- **Mandatory 4-Stage CI Gate (all must pass before auto-release to `webos-v<appinfo.json version>`):**
  1. `Desktop regression (fast)` — `check-dependency-sources.py`, `cargo fmt --all --check`, fast `cargo clippy --no-default-features --features desktop` with `lld` (~45–60s warm).
  2. `webOS Visual E2E (Mesa GLES 2.0 + Screenshots)` — runs the real `webos` shell under `Xvfb` (`1280x720`) with real `libSDL2-2.0.so.0` + `Mesa llvmpipe` (`MESA_GLES_VERSION_OVERRIDE=2.0`, `SPOTIFAST_FORCE_U16_INDICES=1`), captures `spotifast-webos-frame.png`, asserts non-blank UI pixels and `glGetError=0x0`, and uploads screenshots + full runtime logs as `webos-visual-e2e-report`.
  3. `webOS 3.5 build & verify` — forbidden-crate check, `cargo clippy -- -D warnings`, ARMv7 release build, 7-gate `verify-binary.py`, `packaging/webos/smoke-test-qemu.sh` (Khronos `glslangValidator`, Mali-400 preprocessor linter, strict `GL_RGBA` / `GL_UNSIGNED_SHORT` / `GL_OES_vertex_array_object` enforcement, `SDL_Init` failure & `SIGSEGV` survival tests), `ares-package`, and `verify-ipk.py`.
  4. `Publish webOS GitHub Release` — automatically updates rolling release `webos-v<appinfo.json version>` with `rocks.spotifast.app_<appinfo.json version>_arm.ipk` only when all 3 upstream jobs succeed.
- **Rust Toolchain Lints:** The repository pins `rust-toolchain.toml` (Rust `1.98.0`); run `cargo fmt --all --check` locally before pushing and use `as_chunks::<N>()` instead of `chunks_exact(N)` for constant sizes to satisfy `clippy -D warnings`.
