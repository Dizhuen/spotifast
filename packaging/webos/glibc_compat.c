/*
 * glibc 2.12.2 (LG webOS 3.5 / Linux 3.10) compatibility shims for Rust std,
 * ring, getrandom, and tokio on armv7-unknown-linux-gnueabi.
 *
 * Note: recvmmsg@@GLIBC_2.12 is already provided by libc-2.12.2.so in the
 * webOS 3.5 sysroot, so it is intentionally not overridden here.
 */

#define _GNU_SOURCE

#include <elf.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/select.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <unistd.h>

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

unsigned long getauxval(unsigned long type) {
    int fd = open("/proc/self/auxv", O_RDONLY | O_CLOEXEC);
    if (fd < 0) {
        if (type == AT_PAGESZ) {
            long pagesize = sysconf(_SC_PAGESIZE);
            if (pagesize > 0) {
                return (unsigned long)pagesize;
            }
        }
        errno = ENOENT;
        return 0;
    }

    Elf32_auxv_t entry;
    for (;;) {
        size_t total = 0;
        char *dst = (char *)&entry;
        while (total < sizeof(entry)) {
            ssize_t n = read(fd, dst + total, sizeof(entry) - total);
            if (n < 0) {
                if (errno == EINTR) {
                    continue;
                }
                close(fd);
                errno = ENOENT;
                return 0;
            }
            if (n == 0) {
                close(fd);
                errno = ENOENT;
                return 0;
            }
            total += (size_t)n;
        }
        if (entry.a_type == AT_NULL) {
            break;
        }
        if (entry.a_type == type) {
            close(fd);
            return (unsigned long)entry.a_un.a_val;
        }
    }

    close(fd);
    errno = ENOENT;
    return 0;
}

pid_t gettid(void) {
    return (pid_t)syscall(SYS_gettid);
}

ssize_t getrandom(void *buf, size_t buflen, unsigned int flags) {
#ifdef WEBOS_SYS_getrandom
    long ret = syscall(WEBOS_SYS_getrandom, buf, buflen, flags);
    if (ret >= 0 || errno != ENOSYS) {
        return (ssize_t)ret;
    }
#else
    (void)flags;
#endif

    int fd = open("/dev/urandom", O_RDONLY | O_CLOEXEC);
    if (fd < 0) {
        return -1;
    }

    size_t total = 0;
    unsigned char *out = (unsigned char *)buf;
    while (total < buflen) {
        ssize_t n = read(fd, out + total, buflen - total);
        if (n < 0) {
            if (errno == EINTR) {
                continue;
            }
            int saved = errno;
            close(fd);
            errno = saved;
            return total > 0 ? (ssize_t)total : -1;
        }
        if (n == 0) {
            break;
        }
        total += (size_t)n;
    }

    close(fd);
    return (ssize_t)total;
}

int sendmmsg(int sockfd, struct mmsghdr *msgvec, unsigned int vlen, int flags) {
#ifdef SYS_sendmmsg
    long ret = syscall(SYS_sendmmsg, sockfd, msgvec, vlen, flags);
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
    long ret = syscall(WEBOS_SYS_renameat2, olddirfd, oldpath, newdirfd, newpath, flags);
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
    return (ssize_t)syscall(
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
    return (int)syscall(WEBOS_SYS_statx, dirfd, pathname, flags, mask, statxbuf);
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
