#!/usr/bin/env bash
# Automated ARMv7 QEMU user-mode runtime & Mali-400 MP GLES 2.0 audit harness
# for Spotifast (LG webOS 3.5).
#
# Executes the ACTUAL compiled ARMv7 release binary under qemu-arm and verifies:
#   0. qemu-arm + ARMv7 EABI sysroot sanity check.
#   1. Full Mali-400 MP OpenGL ES 2.0 + EGL 1.4 Happy Path:
#      - SDL_GL_GetProcAddress returns NULL for all core GLES2 symbols
#      - Real captured vertex & fragment shaders validated with Khronos glslangValidator
#      - Strict Mali-400 MP preprocessor check (no non-short-circuiting #if defined &&, no #define GL_)
#      - Strict GLES 2.0 spec 3.7.1 glTexImage2D check (internalformat == format)
#      - Strict GLES 2.0 glPixelStorei check
#      - Verifies >=2 shaders compiled, >=1 program linked, >=1 texture uploaded,
#        >=1 draw call executed, 0 GL errors, HTTP log server active, clean SDL_QUIT exit.
#   2. SDL_Init failure ("wayland not available"): verifies fatal error logging
#      and HTTP server survival.
#   3. Native C-level SIGSEGV inside SDL_GL_CreateContext: verifies POSIX signal
#      handler keeps HTTP log server alive and reports exact crash checkpoint.

set -euo pipefail

BINARY="${1:?Usage: $0 <path-to-armv7-spotifast>}"
SYSROOT="${QEMU_SYSROOT:-${WEBOS_SYSROOT:?WEBOS_SYSROOT must be set (source packaging/webos/webos-env.sh)}}"
CC_BIN="${WEBOS_CC:-arm-webos-linux-gnueabi-gcc}"

if ! command -v qemu-arm >/dev/null 2>&1; then
  echo "ERROR: qemu-arm not found in PATH (install qemu-user)" >&2
  exit 1
fi
if ! command -v glslangValidator >/dev/null 2>&1; then
  echo "ERROR: glslangValidator not found in PATH (install glslang-tools)" >&2
  exit 1
fi

WORK_DIR="$(mktemp -d)"
trap 'rm -rf "${WORK_DIR}"' EXIT

cat > "${WORK_DIR}/mock_sdl2.c" << 'EOF'
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static int frame_count = 0;
static const char *last_err = "";

int SDL_Init(uint32_t flags) {
    (void)flags;
    if (getenv("MOCK_SDL_FAIL_INIT")) {
        last_err = "wayland not available";
        return -1;
    }
    return 0;
}

void SDL_Quit(void) {}

int SDL_SetHint(const char *name, const char *value) {
    (void)name;
    (void)value;
    return 1;
}

int SDL_GL_SetAttribute(int attr, int value) {
    (void)attr;
    (void)value;
    return 0;
}

void *SDL_CreateWindow(const char *title, int x, int y, int w, int h, uint32_t flags) {
    (void)title; (void)x; (void)y; (void)w; (void)h; (void)flags;
    static int dummy_window = 1;
    return &dummy_window;
}

void SDL_DestroyWindow(void *window) {
    (void)window;
}

void *SDL_GL_CreateContext(void *window) {
    (void)window;
    if (getenv("MOCK_SDL_CRASH_IN_CONTEXT")) {
        volatile int *p = (volatile int *)0;
        *p = 42;
    }
    static int dummy_ctx = 2;
    return &dummy_ctx;
}

void SDL_GL_DeleteContext(void *ctx) {
    (void)ctx;
}

int SDL_GL_SetSwapInterval(int interval) {
    (void)interval;
    return 0;
}

void SDL_GL_SwapWindow(void *window) {
    (void)window;
}

/* Deliberately return NULL for all symbols to reproduce LG webOS 3.5 EGL 1.4! */
void *SDL_GL_GetProcAddress(const char *proc) {
    (void)proc;
    return NULL;
}

void SDL_GetWindowSize(void *window, int *w, int *h) {
    (void)window;
    if (w) *w = 1280;
    if (h) *h = 720;
}

int SDL_PollEvent(void *event) {
    frame_count++;
    if (frame_count == 12) {
        memset(event, 0, 64);
        uint32_t quit = 0x100; /* SDL_QUIT */
        memcpy(event, &quit, sizeof(quit));
        return 1;
    }
    return 0;
}

int SDL_WaitEventTimeout(void *event, int timeout) {
    (void)timeout;
    usleep(100000); /* 100ms so test runner can query HTTP :port */
    return SDL_PollEvent(event);
}

int SDL_PushEvent(void *event) {
    (void)event;
    return 1;
}

uint32_t SDL_RegisterEvents(int numevents) {
    (void)numevents;
    return 0x8000;
}

const char *SDL_GetError(void) {
    return last_err;
}
EOF

cat > "${WORK_DIR}/mock_gles2.c" << 'EOF'
#include <stdint.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static uint32_t next_id = 1;
static uint32_t shader_types[256];
static uint32_t last_gl_error = 0;
static int stat_shaders_compiled = 0;
static int stat_programs_linked = 0;
static int stat_textures_uploaded = 0;
static int stat_draw_calls = 0;
static int stat_gl_errors = 0;

static void write_stats(void) {
    const char *dir = getenv("MOCK_GLES_AUDIT_DIR");
    if (!dir) return;
    char path[512];
    snprintf(path, sizeof(path), "%s/stats.txt", dir);
    FILE *f = fopen(path, "w");
    if (!f) return;
    fprintf(f, "shaders_compiled=%d\nprograms_linked=%d\ntextures_uploaded=%d\ndraw_calls=%d\ngl_errors=%d\n",
            stat_shaders_compiled, stat_programs_linked, stat_textures_uploaded, stat_draw_calls, stat_gl_errors);
    fclose(f);
}

static void record_violation(const char *msg, uint32_t err_code) {
    stat_gl_errors++;
    last_gl_error = err_code;
    const char *dir = getenv("MOCK_GLES_AUDIT_DIR");
    if (dir) {
        char path[512];
        snprintf(path, sizeof(path), "%s/violations.txt", dir);
        FILE *f = fopen(path, "a");
        if (f) {
            fprintf(f, "%s\n", msg);
            fclose(f);
        }
    }
    write_stats();
}

const unsigned char *glGetString(uint32_t name) {
    switch (name) {
        case 0x1F00: return (const unsigned char *)"ARM";
        case 0x1F01: return (const unsigned char *)"Mali-400 MP";
        case 0x1F02: return (const unsigned char *)"OpenGL ES 2.0";
        case 0x8B8C: return (const unsigned char *)"OpenGL ES GLSL ES 1.00";
        case 0x1F03: return (const unsigned char *)"GL_OES_texture_npot GL_OES_vertex_array_object GL_OES_packed_depth_stencil GL_ARM_rgba8";
        default:     return (const unsigned char *)"";
    }
}

void glGetIntegerv(uint32_t pname, int32_t *params) {
    if (!params) return;
    switch (pname) {
        case 0x0D33: params[0] = 4096; break; /* GL_MAX_TEXTURE_SIZE */
        case 0x8B4D: params[0] = 8; break;    /* GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS */
        case 0x821D: params[0] = 0; break;    /* GL_NUM_EXTENSIONS */
        case 0x0BA2: /* GL_VIEWPORT */
        case 0x0C10: /* GL_SCISSOR_BOX */
            params[0] = 0; params[1] = 0; params[2] = 1280; params[3] = 720;
            break;
        default:
            params[0] = 1;
            break;
    }
}

void glGetBooleanv(uint32_t pname, uint8_t *params) {
    (void)pname;
    if (params) params[0] = 0;
}

uint8_t glIsEnabled(uint32_t cap) { (void)cap; return 0; }
uint32_t glGetError(void) {
    uint32_t e = last_gl_error;
    last_gl_error = 0;
    return e;
}

uint32_t glCreateShader(uint32_t type) {
    uint32_t id = next_id++;
    if (id < 256) shader_types[id] = type;
    return id;
}

void glShaderSource(uint32_t s, int32_t c, const char *const *str, const int32_t *len) {
    const char *dir = getenv("MOCK_GLES_AUDIT_DIR");
    if (!dir || c <= 0 || !str) return;
    const char *ext = (s < 256 && shader_types[s] == 0x8B31) ? "vert" : "frag";
    char path[512];
    snprintf(path, sizeof(path), "%s/shader_%u.%s", dir, s, ext);
    FILE *f = fopen(path, "w");
    if (!f) return;
    for (int32_t i = 0; i < c; i++) {
        if (!str[i]) continue;
        if (len && len[i] >= 0) {
            fwrite(str[i], 1, (size_t)len[i], f);
        } else {
            fputs(str[i], f);
        }
    }
    fclose(f);
}

void glCompileShader(uint32_t s) {
    (void)s;
    stat_shaders_compiled++;
    write_stats();
}

void glGetShaderiv(uint32_t s, uint32_t pname, int32_t *params) {
    (void)s;
    if (!params) return;
    *params = (pname == 0x8B81) ? 1 : 0; /* GL_COMPILE_STATUS = 1 */
}
void glGetShaderInfoLog(uint32_t s, int32_t max_len, int32_t *len, char *log) {
    (void)s; (void)max_len;
    if (len) *len = 0;
    if (log && max_len > 0) log[0] = '\0';
}
void glDeleteShader(uint32_t s) { (void)s; }

uint32_t glCreateProgram(void) { return next_id++; }
void glAttachShader(uint32_t p, uint32_t s) { (void)p;(void)s; }
void glDetachShader(uint32_t p, uint32_t s) { (void)p;(void)s; }
void glLinkProgram(uint32_t p) {
    (void)p;
    stat_programs_linked++;
    write_stats();
}
void glGetProgramiv(uint32_t p, uint32_t pname, int32_t *params) {
    (void)p;
    if (!params) return;
    *params = (pname == 0x8B82) ? 1 : 0; /* GL_LINK_STATUS = 1 */
}
void glGetProgramInfoLog(uint32_t p, int32_t max_len, int32_t *len, char *log) {
    (void)p; (void)max_len;
    if (len) *len = 0;
    if (log && max_len > 0) log[0] = '\0';
}
void glDeleteProgram(uint32_t p) { (void)p; }
void glUseProgram(uint32_t p) { (void)p; }
int32_t glGetUniformLocation(uint32_t p, const char *name) { (void)p;(void)name; return 0; }
int32_t glGetAttribLocation(uint32_t p, const char *name) { (void)p;(void)name; return 0; }

void glGenBuffers(int32_t n, uint32_t *bufs) { for (int32_t i = 0; i < n; i++) bufs[i] = next_id++; }
void glBindBuffer(uint32_t t, uint32_t b) { (void)t;(void)b; }
void glBufferData(uint32_t t, ptrdiff_t sz, const void *d, uint32_t u) { (void)t;(void)sz;(void)d;(void)u; }
void glDeleteBuffers(int32_t n, const uint32_t *b) { (void)n;(void)b; }

void glGenTextures(int32_t n, uint32_t *tex) { for (int32_t i = 0; i < n; i++) tex[i] = next_id++; }
void glBindTexture(uint32_t t, uint32_t id) { (void)t;(void)id; }
void glTexParameteri(uint32_t t, uint32_t p, int32_t v) { (void)t;(void)p;(void)v; }
void glGenerateMipmap(uint32_t target) { (void)target; }
void glTexImage2D(uint32_t t, int32_t l, int32_t internalformat, int32_t w, int32_t h, int32_t b, uint32_t format, uint32_t ty, const void *p) {
    (void)t;(void)l;(void)w;(void)h;(void)b;(void)ty;(void)p;
    if (internalformat != (int32_t)format) {
        char buf[256];
        snprintf(buf, sizeof(buf),
                 "GLES2_SPEC_3_7_1_VIOLATION: glTexImage2D internalformat=0x%x != format=0x%x",
                 (unsigned)internalformat, (unsigned)format);
        record_violation(buf, 0x0501 /* GL_INVALID_VALUE */);
    }
    stat_textures_uploaded++;
    write_stats();
}
void glTexSubImage2D(uint32_t t, int32_t l, int32_t x, int32_t y, int32_t w, int32_t h, uint32_t f, uint32_t ty, const void *p) {
    (void)t;(void)l;(void)x;(void)y;(void)w;(void)h;(void)f;(void)ty;(void)p;
    stat_textures_uploaded++;
    write_stats();
}
void glDeleteTextures(int32_t n, const uint32_t *tex) { (void)n;(void)tex; }
void glActiveTexture(uint32_t tex) { (void)tex; }

void glEnableVertexAttribArray(uint32_t idx) { (void)idx; }
void glDisableVertexAttribArray(uint32_t idx) { (void)idx; }
void glVertexAttribPointer(uint32_t idx, int32_t sz, uint32_t ty, uint8_t norm, int32_t st, const void *p) {
    (void)idx;(void)sz;(void)ty;(void)norm;(void)st;(void)p;
}

void glUniform1i(int32_t l, int32_t v) { (void)l;(void)v; }
void glUniform1f(int32_t l, float v) { (void)l;(void)v; }
void glUniform2f(int32_t l, float x, float y) { (void)l;(void)x;(void)y; }
void glUniformMatrix4fv(int32_t l, int32_t c, uint8_t t, const float *v) { (void)l;(void)c;(void)t;(void)v; }

void glViewport(int32_t x, int32_t y, int32_t w, int32_t h) { (void)x;(void)y;(void)w;(void)h; }
void glScissor(int32_t x, int32_t y, int32_t w, int32_t h) { (void)x;(void)y;(void)w;(void)h; }
void glEnable(uint32_t cap) { (void)cap; }
void glDisable(uint32_t cap) { (void)cap; }
void glBlendFunc(uint32_t s, uint32_t d) { (void)s;(void)d; }
void glBlendFuncSeparate(uint32_t sr, uint32_t dr, uint32_t sa, uint32_t da) { (void)sr;(void)dr;(void)sa;(void)da; }
void glBlendEquation(uint32_t m) { (void)m; }
void glBlendEquationSeparate(uint32_t mr, uint32_t ma) { (void)mr;(void)ma; }
void glClearColor(float r, float g, float b, float a) { (void)r;(void)g;(void)b;(void)a; }
void glClear(uint32_t mask) { (void)mask; }
void glDrawElements(uint32_t m, int32_t c, uint32_t t, const void *i) {
    (void)m;(void)c;(void)i;
    if (t == 0x1405 /* GL_UNSIGNED_INT */) {
        record_violation("GLES2_MALI400_VIOLATION: glDrawElements called with GL_UNSIGNED_INT without GL_OES_element_index_uint", 0x0500);
    }
    stat_draw_calls++;
    write_stats();
}
void glPixelStorei(uint32_t p, int32_t v) {
    (void)v;
    if (p != 0x0D05 /* GL_PACK_ALIGNMENT */ && p != 0x0CF5 /* GL_UNPACK_ALIGNMENT */) {
        char buf[128];
        snprintf(buf, sizeof(buf), "GLES2_VIOLATION: invalid glPixelStorei pname=0x%x", (unsigned)p);
        record_violation(buf, 0x0500 /* GL_INVALID_ENUM */);
    }
}
void glColorMask(uint8_t r, uint8_t g, uint8_t b, uint8_t a) { (void)r;(void)g;(void)b;(void)a; }
void glDepthMask(uint8_t flag) { (void)flag; }
void glFrontFace(uint32_t m) { (void)m; }
void glCullFace(uint32_t m) { (void)m; }
void glGenFramebuffers(int32_t n, uint32_t *fb) { for (int32_t i = 0; i < n; i++) fb[i] = next_id++; }
void glBindFramebuffer(uint32_t t, uint32_t fb) { (void)t;(void)fb; }
void glFramebufferTexture2D(uint32_t t, uint32_t a, uint32_t tt, uint32_t tx, int32_t l) { (void)t;(void)a;(void)tt;(void)tx;(void)l; }
uint32_t glCheckFramebufferStatus(uint32_t t) { (void)t; return 0x8CD5; }
void glDeleteFramebuffers(int32_t n, const uint32_t *fb) { (void)n;(void)fb; }
void glGenRenderbuffers(int32_t n, uint32_t *rb) { for (int32_t i = 0; i < n; i++) rb[i] = next_id++; }
void glBindRenderbuffer(uint32_t t, uint32_t rb) { (void)t;(void)rb; }
void glRenderbufferStorage(uint32_t t, uint32_t f, int32_t w, int32_t h) { (void)t;(void)f;(void)w;(void)h; }
void glDeleteRenderbuffers(int32_t n, const uint32_t *rb) { (void)n;(void)rb; }
void glReadPixels(int32_t x, int32_t y, int32_t w, int32_t h, uint32_t f, uint32_t t, void *p) { (void)x;(void)y;(void)w;(void)h;(void)f;(void)t;(void)p; }
void glGenVertexArraysOES(int32_t n, uint32_t *arr) { for (int32_t i = 0; i < n; i++) arr[i] = next_id++; }
void glBindVertexArrayOES(uint32_t arr) { (void)arr; }
void glDeleteVertexArraysOES(int32_t n, const uint32_t *arr) { (void)n;(void)arr; }
void glFinish(void) {}
void glFlush(void) {}
EOF

echo "=== [Test 0/3] Verifying qemu-arm + ARMv7 EABI sysroot ==="
cat > "${WORK_DIR}/hello.c" << 'HEOF'
#include <stdio.h>
int main(void) { puts("QEMU_ARM_SYSROOT_OK"); return 0; }
HEOF
"${CC_BIN}" -O2 -o "${WORK_DIR}/hello" "${WORK_DIR}/hello.c"
qemu-arm -cpu cortex-a9 -L "${SYSROOT}" "${WORK_DIR}/hello"

echo "=== Compiling ARMv7 mock libSDL2 & strict Mali-400 MP libGLESv2 with ${CC_BIN} ==="
"${CC_BIN}" -shared -fPIC -O2 -o "${WORK_DIR}/libSDL2-mock.so" "${WORK_DIR}/mock_sdl2.c"
"${CC_BIN}" -shared -fPIC -O2 -o "${WORK_DIR}/libGLESv2-mock.so" "${WORK_DIR}/mock_gles2.c"

wait_for_http() {
  local port="$1"
  local path="$2"
  local out_file="$3"
  local pid="$4"
  for _ in $(seq 1 40); do
    if curl -fsS "http://127.0.0.1:${port}${path}" -o "${out_file}" 2>/dev/null; then
      return 0
    fi
    if ! kill -0 "${pid}" 2>/dev/null; then
      return 2
    fi
    sleep 0.25
  done
  return 1
}

echo "=== [Test 1/3] ARMv7 QEMU Full Mali-400 MP GLES 2.0 + EGL 1.4 Happy Path ==="
HOME_1="${WORK_DIR}/home1"
AUDIT_DIR="${WORK_DIR}/gles_audit"
mkdir -p "${HOME_1}" "${AUDIT_DIR}"
HOME="${HOME_1}" \
MOCK_GLES_AUDIT_DIR="${AUDIT_DIR}" \
SPOTIFAST_LOG_PORT=18787 \
SPOTIFAST_SDL2_PATH="${WORK_DIR}/libSDL2-mock.so" \
SPOTIFAST_GLES_PATH="${WORK_DIR}/libGLESv2-mock.so" \
qemu-arm -cpu cortex-a9 -L "${SYSROOT}" "${BINARY}" > "${WORK_DIR}/t1.stdout" 2> "${WORK_DIR}/t1.stderr" &
PID1=$!

if ! wait_for_http 18787 /logs.txt "${WORK_DIR}/t1.logs.txt" "${PID1}"; then
  echo "FAIL [Test 1]: HTTP log server did not respond on :18787" >&2
  cat "${WORK_DIR}/t1.stderr" >&2 || true
  kill "${PID1}" 2>/dev/null || true
  exit 1
fi
curl -fsS http://127.0.0.1:18787/status.json -o "${WORK_DIR}/t1.status.json" || true

WAIT_OK=0
for _ in $(seq 1 80); do
  if ! kill -0 "${PID1}" 2>/dev/null; then
    WAIT_OK=1
    break
  fi
  sleep 0.25
done
if [ "${WAIT_OK}" -ne 1 ]; then
  kill "${PID1}" 2>/dev/null || true
  echo "FAIL [Test 1]: process did not exit cleanly on SDL_QUIT" >&2
  cat "${WORK_DIR}/t1.stderr" >&2 || true
  exit 1
fi
wait "${PID1}" || {
  echo "FAIL [Test 1]: non-zero exit status" >&2
  cat "${WORK_DIR}/t1.stderr" >&2 || true
  exit 1
}

grep -q "Loaded GLES library:" "${HOME_1}/spotifast-last.log"
grep -q "webOS GLES 2.0 initialized: vendor=ARM renderer=Mali-400 MP version=OpenGL ES 2.0" "${HOME_1}/spotifast-last.log"
grep -q "egui_glow::Painter initialized successfully" "${HOME_1}/spotifast-last.log"
grep -q "10:event_loop_running" "${HOME_1}/spotifast-last.log"

echo "--- Strict Mali-400 MP GLSL ES 1.00 & OpenGL ES 2.0 API Audit ---"
cat "${AUDIT_DIR}/stats.txt"
if [ -f "${AUDIT_DIR}/violations.txt" ]; then
  echo "FAIL [Test 1]: OpenGL ES 2.0 API violations detected:" >&2
  cat "${AUDIT_DIR}/violations.txt" >&2
  exit 1
fi

# shellcheck disable=SC1090
source "${AUDIT_DIR}/stats.txt"
[ "${shaders_compiled:-0}" -ge 2 ] || { echo "FAIL: shaders_compiled=${shaders_compiled:-0} < 2" >&2; exit 1; }
[ "${programs_linked:-0}" -ge 1 ] || { echo "FAIL: programs_linked=${programs_linked:-0} < 1" >&2; exit 1; }
[ "${textures_uploaded:-0}" -ge 1 ] || { echo "FAIL: textures_uploaded=${textures_uploaded:-0} < 1" >&2; exit 1; }
[ "${draw_calls:-0}" -ge 1 ] || { echo "FAIL: draw_calls=${draw_calls:-0} < 1" >&2; exit 1; }
[ "${gl_errors:-1}" -eq 0 ] || { echo "FAIL: gl_errors=${gl_errors:-1} != 0" >&2; exit 1; }

SHADER_COUNT=0
for sf in "${AUDIT_DIR}"/shader_*.vert "${AUDIT_DIR}"/shader_*.frag; do
  [ -f "${sf}" ] || continue
  SHADER_COUNT=$((SHADER_COUNT + 1))
  echo "Validating captured shader with Khronos glslangValidator: $(basename "${sf}")"
  glslangValidator "${sf}"
  if grep -Eq '#if[[:space:]]+defined\([^)]*\)[[:space:]]*&&' "${sf}"; then
    echo "FAIL: Mali-400 MP non-short-circuiting #if defined() && found in ${sf}" >&2
    exit 1
  fi
  if grep -Eq '#define[[:space:]]+GL_' "${sf}"; then
    echo "FAIL: Reserved #define GL_* macro found in ${sf}" >&2
    exit 1
  fi
  if grep -Eq '#version[[:space:]]+300' "${sf}"; then
    echo "FAIL: Unsupported #version 300 es found in ${sf}" >&2
    exit 1
  fi
done
[ "${SHADER_COUNT}" -ge 2 ] || { echo "FAIL: expected >=2 captured shaders, got ${SHADER_COUNT}" >&2; exit 1; }
echo "PASS [Test 1/3]: Mali-400 MP GLES 2.0 + Khronos glslangValidator (${SHADER_COUNT} shaders, ${textures_uploaded} textures, ${draw_calls} draws, 0 GL errors)!"

echo "=== [Test 2/3] ARMv7 QEMU SDL_Init failure survival (wayland not available) ==="
HOME_2="${WORK_DIR}/home2"
mkdir -p "${HOME_2}"
HOME="${HOME_2}" \
MOCK_SDL_FAIL_INIT=1 \
SPOTIFAST_LOG_PORT=18788 \
SPOTIFAST_SDL2_PATH="${WORK_DIR}/libSDL2-mock.so" \
SPOTIFAST_GLES_PATH="${WORK_DIR}/libGLESv2-mock.so" \
qemu-arm -cpu cortex-a9 -L "${SYSROOT}" "${BINARY}" > "${WORK_DIR}/t2.stdout" 2> "${WORK_DIR}/t2.stderr" &
PID2=$!

if ! wait_for_http 18788 /logs.txt "${WORK_DIR}/t2.logs.txt" "${PID2}"; then
  echo "FAIL [Test 2]: HTTP log server did not respond on :18788" >&2
  cat "${WORK_DIR}/t2.stderr" >&2 || true
  kill "${PID2}" 2>/dev/null || true
  exit 1
fi
sleep 0.5
curl -fsS http://127.0.0.1:18788/logs.txt -o "${WORK_DIR}/t2.logs.txt"
kill "${PID2}" 2>/dev/null || true
wait "${PID2}" 2>/dev/null || true

grep -q "wayland not available" "${WORK_DIR}/t2.logs.txt"
echo "PASS [Test 2/3]: SDL_Init failure captured and served over HTTP!"

echo "=== [Test 3/3] ARMv7 QEMU native SIGSEGV handler survival ==="
HOME_3="${WORK_DIR}/home3"
mkdir -p "${HOME_3}"
HOME="${HOME_3}" \
MOCK_SDL_CRASH_IN_CONTEXT=1 \
SPOTIFAST_LOG_PORT=18789 \
SPOTIFAST_SDL2_PATH="${WORK_DIR}/libSDL2-mock.so" \
SPOTIFAST_GLES_PATH="${WORK_DIR}/libGLESv2-mock.so" \
qemu-arm -cpu cortex-a9 -L "${SYSROOT}" "${BINARY}" > "${WORK_DIR}/t3.stdout" 2> "${WORK_DIR}/t3.stderr" &
PID3=$!

if ! wait_for_http 18789 /logs.txt "${WORK_DIR}/t3.logs.txt" "${PID3}"; then
  echo "FAIL [Test 3]: HTTP log server did not respond after SIGSEGV on :18789" >&2
  cat "${WORK_DIR}/t3.stderr" >&2 || true
  kill -9 "${PID3}" 2>/dev/null || true
  exit 1
fi
sleep 0.5
curl -fsS http://127.0.0.1:18789/logs.txt -o "${WORK_DIR}/t3.logs.txt"
kill -9 "${PID3}" 2>/dev/null || true
wait "${PID3}" 2>/dev/null || true

grep -q "FATAL SIGNAL SIGSEGV (11)" "${WORK_DIR}/t3.logs.txt"
grep -q "5:sdl_gl_create_context" "${WORK_DIR}/t3.logs.txt"
echo "PASS [Test 3/3]: Native ARMv7 SIGSEGV caught at exact checkpoint 5:sdl_gl_create_context while HTTP server stayed alive!"

echo "=== ALL 3 ARMv7 QEMU + MALI-400 MP GLES 2.0 RUNTIME TESTS PASSED ==="
