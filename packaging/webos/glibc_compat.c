/*
 * glibc 2.12.2 (LG webOS 3.5 / Linux 3.10) compatibility shims for Rust std,
 * ring, getrandom (0.2 & 0.3), rand, and tokio on armv7-unknown-linux-gnueabi.
 *
 * Note: recvmmsg@@GLIBC_2.12 is already provided by libc-2.12.2.so in the
 * webOS 3.5 sysroot, so it is intentionally not overridden here.
 *
 * Real LG webOS 3.5 TVs run Linux 3.10.19 (no SYS_getrandom -> ENOSYS) inside
 * the webOS app jailer sandbox where `/dev/urandom` may be absent (ENOENT),
 * causing `rand-0.9` / `getrandom-0.3` (`ThreadRng`) and `ring` (`getrandom-0.2`)
 * to panic on boot. Our `getrandom()` shim tries kernel SYS_getrandom, then
 * `/dev/urandom`, then `/dev/random`, and finally falls back to a thread-safe
 * RFC 8439 ChaCha20 CSPRNG seeded from kernel `AT_RANDOM` (`getauxval`),
 * `/proc/sys/kernel/random/uuid`, `gettimeofday`, PID/TID, and ASLR addresses.
 */

#define _GNU_SOURCE

#include <elf.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/select.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/types.h>
#include <unistd.h>

#ifndef AT_HWCAP2
#define AT_HWCAP2 26
#endif

#ifndef SYS_getrandom
#if defined(__arm__)
#define WEBOS_SYS_getrandom 384
#endif
#else
#define WEBOS_SYS_getrandom SYS_getrandom
#endif

#ifndef SYS_renameat2
#if defined(__arm__)
#define WEBOS_SYS_renameat2 382
#endif
#else
#define WEBOS_SYS_renameat2 SYS_renameat2
#endif

#ifndef SYS_copy_file_range
#if defined(__arm__)
#define WEBOS_SYS_copy_file_range 391
#endif
#else
#define WEBOS_SYS_copy_file_range SYS_copy_file_range
#endif

#ifndef SYS_statx
#if defined(__arm__)
#define WEBOS_SYS_statx 397
#endif
#else
#define WEBOS_SYS_statx SYS_statx
#endif

#ifdef WEBOS_WRAP_SYSCALL
extern long __real_syscall(long number, ...);
#define WEBOS_RAW_SYSCALL __real_syscall
#else
#define WEBOS_RAW_SYSCALL syscall
#endif

static pthread_mutex_t g_auxv_mutex = PTHREAD_MUTEX_INITIALIZER;
static int g_auxv_cached = 0;
static int g_has_hwcap = 0;
static unsigned long g_hwcap = 0;
static int g_has_hwcap2 = 0;
static unsigned long g_hwcap2 = 0;
static int g_has_pagesz = 0;
static unsigned long g_pagesz = 0;
static unsigned long g_fallback_pagesz = 0;

unsigned long getauxval(unsigned long type) {
    if (type == AT_HWCAP || type == AT_HWCAP2 || type == AT_PAGESZ) {
        pthread_mutex_lock(&g_auxv_mutex);
        if (g_auxv_cached) {
            int has_val = 0;
            unsigned long val = 0;
            if (type == AT_HWCAP) {
                has_val = g_has_hwcap;
                val = g_hwcap;
            } else if (type == AT_HWCAP2) {
                has_val = g_has_hwcap2;
                val = g_hwcap2;
            } else if (type == AT_PAGESZ) {
                has_val = g_has_pagesz;
                val = g_pagesz;
            }
            pthread_mutex_unlock(&g_auxv_mutex);
            if (has_val) {
                return val;
            }
            errno = ENOENT;
            return 0;
        }
        pthread_mutex_unlock(&g_auxv_mutex);
    }

    int fd = open("/proc/self/auxv", O_RDONLY | O_CLOEXEC);
    if (fd < 0) {
        if (type == AT_PAGESZ) {
            unsigned long cached = __atomic_load_n(&g_fallback_pagesz, __ATOMIC_ACQUIRE);
            if (cached != 0) {
                return cached;
            }
            long pagesize = sysconf(_SC_PAGESIZE);
            if (pagesize > 0) {
                __atomic_store_n(&g_fallback_pagesz, (unsigned long)pagesize, __ATOMIC_RELEASE);
                return (unsigned long)pagesize;
            }
        }
        errno = ENOENT;
        return 0;
    }

    unsigned char buf[512];
    size_t carry = 0;
    int found = 0;
    unsigned long found_val = 0;
    int done = 0;
    int read_error = 0;

    int local_has_hwcap = 0;
    unsigned long local_hwcap = 0;
    int local_has_hwcap2 = 0;
    unsigned long local_hwcap2 = 0;
    int local_has_pagesz = 0;
    unsigned long local_pagesz = 0;

    while (!done) {
        ssize_t n = read(fd, buf + carry, sizeof(buf) - carry);
        if (n < 0) {
            if (errno == EINTR) {
                continue;
            }
            read_error = 1;
            break;
        }
        if (n == 0) {
            break;
        }
        size_t avail = carry + (size_t)n;
        size_t offset = 0;
        while (offset + sizeof(Elf32_auxv_t) <= avail) {
            Elf32_auxv_t entry;
            memcpy(&entry, buf + offset, sizeof(entry));
            offset += sizeof(entry);
            if (entry.a_type == AT_NULL) {
                done = 1;
                break;
            }
            if (entry.a_type == AT_HWCAP) {
                local_has_hwcap = 1;
                local_hwcap = (unsigned long)entry.a_un.a_val;
            } else if (entry.a_type == AT_HWCAP2) {
                local_has_hwcap2 = 1;
                local_hwcap2 = (unsigned long)entry.a_un.a_val;
            } else if (entry.a_type == AT_PAGESZ) {
                local_has_pagesz = 1;
                local_pagesz = (unsigned long)entry.a_un.a_val;
            }
            if (entry.a_type == type) {
                found = 1;
                found_val = (unsigned long)entry.a_un.a_val;
            }
        }
        carry = avail - offset;
        if (carry > 0 && offset > 0) {
            memmove(buf, buf + offset, carry);
        }
    }

    close(fd);

    if (!read_error) {
        if (!local_has_pagesz) {
            long pagesize = sysconf(_SC_PAGESIZE);
            if (pagesize > 0) {
                local_has_pagesz = 1;
                local_pagesz = (unsigned long)pagesize;
            }
        }

        pthread_mutex_lock(&g_auxv_mutex);
        if (!g_auxv_cached) {
            g_has_hwcap = local_has_hwcap;
            g_hwcap = local_hwcap;
            g_has_hwcap2 = local_has_hwcap2;
            g_hwcap2 = local_hwcap2;
            g_has_pagesz = local_has_pagesz;
            g_pagesz = local_pagesz;
            g_auxv_cached = 1;
        }
        pthread_mutex_unlock(&g_auxv_mutex);
    }

    if (found) {
        return found_val;
    }
    if (type == AT_PAGESZ) {
        if (local_has_pagesz) {
            return local_pagesz;
        }
        unsigned long cached = __atomic_load_n(&g_fallback_pagesz, __ATOMIC_ACQUIRE);
        if (cached != 0) {
            return cached;
        }
        long pagesize = sysconf(_SC_PAGESIZE);
        if (pagesize > 0) {
            __atomic_store_n(&g_fallback_pagesz, (unsigned long)pagesize, __ATOMIC_RELEASE);
            return (unsigned long)pagesize;
        }
    }

    errno = ENOENT;
    return 0;
}

pid_t gettid(void) {
    return (pid_t)WEBOS_RAW_SYSCALL(SYS_gettid);
}

/* --- Thread-safe ChaCha20 fallback CSPRNG for sandboxed webOS 3.5 --- */

static pthread_mutex_t g_rng_mutex = PTHREAD_MUTEX_INITIALIZER;
static int g_rng_seeded = 0;
static uint32_t g_chacha_key[8];
static uint32_t g_chacha_nonce[3];
static uint64_t g_chacha_counter = 0;

static inline uint32_t rotl32(uint32_t v, int c) {
    return (v << c) | (v >> (32 - c));
}

static inline void chacha_qr(uint32_t *a, uint32_t *b, uint32_t *c, uint32_t *d) {
    *a += *b; *d ^= *a; *d = rotl32(*d, 16);
    *c += *d; *b ^= *c; *b = rotl32(*b, 12);
    *a += *b; *d ^= *a; *d = rotl32(*d, 8);
    *c += *d; *b ^= *c; *b = rotl32(*b, 7);
}

static void chacha20_block(const uint32_t key[8], uint32_t counter, const uint32_t nonce[3], uint8_t out[64]) {
    uint32_t state[16];
    uint32_t work[16];

    state[0] = 0x61707865u;
    state[1] = 0x3320646eu;
    state[2] = 0x79622d32u;
    state[3] = 0x6b206574u;
    for (int i = 0; i < 8; ++i) {
        state[4 + i] = key[i];
    }
    state[12] = counter;
    state[13] = nonce[0];
    state[14] = nonce[1];
    state[15] = nonce[2];

    memcpy(work, state, sizeof(state));
    for (int i = 0; i < 10; ++i) {
        chacha_qr(&work[0], &work[4], &work[8], &work[12]);
        chacha_qr(&work[1], &work[5], &work[9], &work[13]);
        chacha_qr(&work[2], &work[6], &work[10], &work[14]);
        chacha_qr(&work[3], &work[7], &work[11], &work[15]);
        chacha_qr(&work[0], &work[5], &work[10], &work[15]);
        chacha_qr(&work[1], &work[6], &work[11], &work[12]);
        chacha_qr(&work[2], &work[7], &work[8], &work[13]);
        chacha_qr(&work[3], &work[4], &work[9], &work[14]);
    }

    for (int i = 0; i < 16; ++i) {
        uint32_t v = work[i] + state[i];
        out[i * 4 + 0] = (uint8_t)(v & 0xffu);
        out[i * 4 + 1] = (uint8_t)((v >> 8) & 0xffu);
        out[i * 4 + 2] = (uint8_t)((v >> 16) & 0xffu);
        out[i * 4 + 3] = (uint8_t)((v >> 24) & 0xffu);
    }
}

static void mix_entropy_bytes(uint32_t key[8], const uint8_t *src, size_t len) {
    for (size_t i = 0; i < len; ++i) {
        size_t slot = i & 7u;
        uint32_t v = key[slot] ^ ((uint32_t)src[i] << ((i & 3u) * 8u));
        v = rotl32(v, 7) * 0x9e3779b1u;
        key[slot] = v;
        key[(slot + 1u) & 7u] ^= rotl32(v, 13);
    }
}

static void mix_file_entropy(uint32_t key[8], const char *path, size_t max_bytes) {
    int fd = open(path, O_RDONLY | O_NONBLOCK | O_CLOEXEC);
    if (fd < 0) {
        return;
    }
    uint8_t tmp[128];
    if (max_bytes > sizeof(tmp)) {
        max_bytes = sizeof(tmp);
    }
    ssize_t n = read(fd, tmp, max_bytes);
    close(fd);
    if (n > 0) {
        mix_entropy_bytes(key, tmp, (size_t)n);
    }
}

static void seed_fallback_rng_locked(void *caller_buf) {
    uint32_t seed_key[8] = {
        0x243f6a88u, 0x85a308d3u, 0x13198a2eu, 0x03707344u,
        0xa4093822u, 0x299f31d0u, 0x082efa98u, 0xec4e6c89u
    };

#ifdef AT_RANDOM
    /* 16 bytes of genuine Linux kernel entropy injected at execve(). */
    unsigned long at_rand = getauxval(AT_RANDOM);
    if (at_rand != 0) {
        mix_entropy_bytes(seed_key, (const uint8_t *)(uintptr_t)at_rand, 16);
    }
#endif

    /* Kernel-generated random UUIDs (available on Linux 3.10 even without /dev/urandom). */
    mix_file_entropy(seed_key, "/proc/sys/kernel/random/uuid", 64);
    mix_file_entropy(seed_key, "/proc/sys/kernel/random/boot_id", 64);
    mix_file_entropy(seed_key, "/proc/uptime", 64);
    mix_file_entropy(seed_key, "/proc/self/stat", 128);
    mix_file_entropy(seed_key, "/etc/machine-id", 64);

    struct timeval tv = {0, 0};
    if (gettimeofday(&tv, NULL) == 0) {
        mix_entropy_bytes(seed_key, (const uint8_t *)&tv, sizeof(tv));
    }

    uintptr_t addrs[4];
    addrs[0] = (uintptr_t)caller_buf;
    addrs[1] = (uintptr_t)&seed_key;
    addrs[2] = (uintptr_t)(uint64_t)getpid();
    addrs[3] = (uintptr_t)(uint64_t)getppid() ^ ((uintptr_t)(uint64_t)gettid() << 16);
    mix_entropy_bytes(seed_key, (const uint8_t *)addrs, sizeof(addrs));

    uint8_t block[64];
    uint32_t init_nonce[3] = {
        (uint32_t)tv.tv_usec,
        (uint32_t)getpid(),
        (uint32_t)gettid()
    };
    chacha20_block(seed_key, 0u, init_nonce, block);
    memcpy(g_chacha_key, block, 32);
    memcpy(g_chacha_nonce, block + 32, 12);
    g_chacha_counter = 1u;
    g_rng_seeded = 1;
}

static void webos_fill_fallback_random(void *buf, size_t buflen) {
    if (buflen == 0) {
        return;
    }

    pthread_mutex_lock(&g_rng_mutex);
    if (!g_rng_seeded) {
        seed_fallback_rng_locked(buf);
    }

    struct timeval tv;
    if (gettimeofday(&tv, NULL) == 0) {
        g_chacha_nonce[0] ^= (uint32_t)tv.tv_usec;
        g_chacha_nonce[1] ^= (uint32_t)tv.tv_sec;
    }
    g_chacha_nonce[2] ^= (uint32_t)gettid();

    uint8_t *out = (uint8_t *)buf;
    size_t offset = 0;
    uint8_t block[64];
    while (offset < buflen) {
        uint32_t ctr = (uint32_t)(g_chacha_counter & 0xffffffffu);
        uint32_t nonce[3] = {
            g_chacha_nonce[0] ^ (uint32_t)(g_chacha_counter >> 32),
            g_chacha_nonce[1],
            g_chacha_nonce[2]
        };
        chacha20_block(g_chacha_key, ctr, nonce, block);
        g_chacha_counter += 1u;

        size_t chunk = buflen - offset;
        if (chunk > sizeof(block)) {
            chunk = sizeof(block);
        }
        memcpy(out + offset, block, chunk);
        offset += chunk;
    }

    /* Forward secrecy: ratchet the key after each request. */
    chacha20_block(g_chacha_key, (uint32_t)(g_chacha_counter & 0xffffffffu), g_chacha_nonce, block);
    g_chacha_counter += 1u;
    memcpy(g_chacha_key, block, 32);
    pthread_mutex_unlock(&g_rng_mutex);
}

static ssize_t read_fd_full(int fd, void *buf, size_t buflen) {
    size_t total = 0;
    unsigned char *out = (unsigned char *)buf;
    while (total < buflen) {
        ssize_t n = read(fd, out + total, buflen - total);
        if (n < 0) {
            if (errno == EINTR) {
                continue;
            }
            return total > 0 ? (ssize_t)total : -1;
        }
        if (n == 0) {
            break;
        }
        total += (size_t)n;
    }
    return total == buflen ? (ssize_t)total : -1;
}

static ssize_t read_dev_random_path(const char *path, int extra_flags, void *buf, size_t buflen) {
    int fd = open(path, O_RDONLY | O_CLOEXEC | extra_flags);
    if (fd < 0) {
        return -1;
    }

    ssize_t n = read_fd_full(fd, buf, buflen);
    int saved = errno;
    close(fd);
    errno = saved;
    return n;
}

#ifdef WEBOS_SYS_getrandom
static int has_sys_getrandom = 1;
#endif
static pthread_once_t g_urandom_once = PTHREAD_ONCE_INIT;
static int urandom_fd = -1;
static int g_dev_random_unavailable = 0;

static void init_urandom_fd(void) {
    int opened = open("/dev/urandom", O_RDONLY | O_CLOEXEC);
    if (opened >= 0) {
        urandom_fd = opened;
    }
}

__attribute__((visibility("default")))
ssize_t getrandom(void *buf, size_t buflen, unsigned int flags) {
    if (buflen == 0) {
        return 0;
    }
    if (buf == NULL) {
        errno = EFAULT;
        return -1;
    }

#ifdef WEBOS_SYS_getrandom
    if (__atomic_load_n(&has_sys_getrandom, __ATOMIC_ACQUIRE)) {
        long ret = WEBOS_RAW_SYSCALL(WEBOS_SYS_getrandom, buf, buflen, flags);
        if (ret >= 0) {
            return (ssize_t)ret;
        }
        if (errno == ENOSYS || errno == EPERM || errno == ENOENT) {
            __atomic_store_n(&has_sys_getrandom, 0, __ATOMIC_RELEASE);
        } else {
            return (ssize_t)ret;
        }
    }
#else
    (void)flags;
#endif

    pthread_once(&g_urandom_once, init_urandom_fd);
    if (urandom_fd >= 0) {
        ssize_t n = read_fd_full(urandom_fd, buf, buflen);
        if (n == (ssize_t)buflen) {
            return n;
        }
    }

    if (!__atomic_load_n(&g_dev_random_unavailable, __ATOMIC_ACQUIRE)) {
        ssize_t n = read_dev_random_path("/dev/random", O_NONBLOCK, buf, buflen);
        if (n == (ssize_t)buflen) {
            return n;
        }
        if (n < 0 && (errno == ENOENT || errno == EACCES || errno == EPERM)) {
            __atomic_store_n(&g_dev_random_unavailable, 1, __ATOMIC_RELEASE);
        }
    }

    /* LG webOS 3.5 jailer fallback when neither SYS_getrandom nor /dev/urandom exist. */
    webos_fill_fallback_random(buf, buflen);
    return (ssize_t)buflen;
}

#ifdef WEBOS_WRAP_SYSCALL
#if defined(__arm__) && defined(WEBOS_SYS_getrandom)
/*
 * Zero-UB ARMv7 AAPCS trampoline for `-Wl,--wrap=syscall`:
 * - Avoids variadic `va_arg` over-reads on syscalls with < 6 arguments
 *   (which is C Undefined Behavior and reads past the caller's stack frame).
 * - If `r0 == 384` (`SYS_getrandom`), shifts `(r1, r2, r3)` -> `(r0, r1, r2)`
 *   and tail-branches to `getrandom(buf, buflen, flags)` (always 3 register args).
 * - For every other syscall, tail-branches directly to `__real_syscall` with
 *   `r0..r3`, `sp`, and `lr` completely untouched.
 */
typedef char webos_sys_getrandom_must_be_384[(WEBOS_SYS_getrandom == 384) ? 1 : -1];
__asm__(
    ".text\n"
    ".syntax unified\n"
    ".align 2\n"
    ".globl __wrap_syscall\n"
    ".type __wrap_syscall, %function\n"
#if defined(__thumb__)
    ".thumb\n"
    ".thumb_func\n"
#else
    ".arm\n"
#endif
    "__wrap_syscall:\n"
    "    movw ip, #384\n"
    "    cmp r0, ip\n"
    "    beq 1f\n"
    "    b __real_syscall(PLT)\n"
    "1:\n"
    "    mov r0, r1\n"
    "    mov r1, r2\n"
    "    mov r2, r3\n"
    "    b getrandom(PLT)\n"
    ".size __wrap_syscall, .-__wrap_syscall\n"
    ".previous\n"
);
#else
long __wrap_syscall(long number, ...) {
    va_list ap;
    va_start(ap, number);
#ifdef WEBOS_SYS_getrandom
    if (number == WEBOS_SYS_getrandom) {
        void *buf = va_arg(ap, void *);
        size_t buflen = va_arg(ap, size_t);
        unsigned int flags = va_arg(ap, unsigned int);
        va_end(ap);
        return (long)getrandom(buf, buflen, flags);
    }
#endif
    unsigned long a1 = va_arg(ap, unsigned long);
    unsigned long a2 = va_arg(ap, unsigned long);
    unsigned long a3 = va_arg(ap, unsigned long);
    unsigned long a4 = va_arg(ap, unsigned long);
    unsigned long a5 = va_arg(ap, unsigned long);
    unsigned long a6 = va_arg(ap, unsigned long);
    va_end(ap);
    return __real_syscall(number, a1, a2, a3, a4, a5, a6);
}
#endif
#endif

int sendmmsg(int sockfd, struct mmsghdr *msgvec, unsigned int vlen, int flags) {
#ifdef SYS_sendmmsg
    long ret = WEBOS_RAW_SYSCALL(SYS_sendmmsg, sockfd, msgvec, vlen, flags);
    if (ret >= 0 || errno != ENOSYS) {
        return (int)ret;
    }
#endif

    for (unsigned int i = 0; i < vlen; ++i) {
        ssize_t sent = sendmsg(sockfd, &msgvec[i].msg_hdr, flags);
        if (sent < 0) {
            return i > 0 ? (int)i : -1;
        }
        msgvec[i].msg_len = (unsigned int)sent;
    }
    return (int)vlen;
}

void *reallocarray(void *ptr, size_t nmemb, size_t size) {
    if (nmemb != 0 && size > SIZE_MAX / nmemb) {
        errno = ENOMEM;
        return NULL;
    }
    return realloc(ptr, nmemb * size);
}

int renameat2(
    int olddirfd,
    const char *oldpath,
    int newdirfd,
    const char *newpath,
    unsigned int flags
) {
#ifdef WEBOS_SYS_renameat2
    long ret = WEBOS_RAW_SYSCALL(WEBOS_SYS_renameat2, olddirfd, oldpath, newdirfd, newpath, flags);
    if (ret == 0 || errno != ENOSYS) {
        return (int)ret;
    }
#endif
    if (flags == 0) {
        return renameat(olddirfd, oldpath, newdirfd, newpath);
    }
    errno = ENOSYS;
    return -1;
}

ssize_t copy_file_range(
    int fd_in,
    off64_t *off_in,
    int fd_out,
    off64_t *off_out,
    size_t len,
    unsigned int flags
) {
#ifdef WEBOS_SYS_copy_file_range
    return (ssize_t)WEBOS_RAW_SYSCALL(
        WEBOS_SYS_copy_file_range, fd_in, off_in, fd_out, off_out, len, flags
    );
#else
    (void)fd_in;
    (void)off_in;
    (void)fd_out;
    (void)off_out;
    (void)len;
    (void)flags;
    errno = ENOSYS;
    return -1;
#endif
}

int statx(
    int dirfd,
    const char *pathname,
    int flags,
    unsigned int mask,
    void *statxbuf
) {
#ifdef WEBOS_SYS_statx
    return (int)WEBOS_RAW_SYSCALL(
        WEBOS_SYS_statx, dirfd, pathname, flags, mask, statxbuf
    );
#else
    (void)dirfd;
    (void)pathname;
    (void)flags;
    (void)mask;
    (void)statxbuf;
    errno = ENOSYS;
    return -1;
#endif
}

long int __fdelt_chk(long int d) {
    if (d < 0 || d >= FD_SETSIZE) {
        abort();
    }
    return d / __NFDBITS;
}
