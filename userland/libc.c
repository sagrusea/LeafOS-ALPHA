#include <stdarg.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>
#include "leafos.h"

int errno = 0;

/* -------------------------------------------------------------------------
 * Internal helpers
 * ------------------------------------------------------------------------- */

static long long set_errno_from_leafos(leafos_result_t result) {
    if (result < 0) {
        errno = (int)(-result);
        return -1;
    }
    return result;
}

static int is_space(int c) {
    return c == ' ' || c == '\t' || c == '\n' || c == '\r' || c == '\v' || c == '\f';
}

static int to_lower_ascii(int c) {
    if (c >= 'A' && c <= 'Z') {
        return c + ('a' - 'A');
    }
    return c;
}

static int digit_value(int c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'z') return c - 'a' + 10;
    if (c >= 'A' && c <= 'Z') return c - 'A' + 10;
    return -1;
}

/* -------------------------------------------------------------------------
 * string.h
 * ------------------------------------------------------------------------- */

size_t strlen(const char *s) {
    size_t len = 0;
    while (s && s[len] != '\0') {
        len++;
    }
    return len;
}

size_t strnlen(const char *s, size_t maxlen) {
    size_t len = 0;
    while (s && len < maxlen && s[len] != '\0') {
        len++;
    }
    return len;
}

int strcmp(const char *s1, const char *s2) {
    while (*s1 && *s1 == *s2) {
        s1++;
        s2++;
    }
    return (int)((unsigned char)*s1) - (int)((unsigned char)*s2);
}

int strncmp(const char *s1, const char *s2, size_t n) {
    while (n > 0) {
        unsigned char c1 = (unsigned char)*s1++;
        unsigned char c2 = (unsigned char)*s2++;
        if (c1 != c2) {
            return (int)c1 - (int)c2;
        }
        if (c1 == '\0') {
            return 0;
        }
        n--;
    }
    return 0;
}

int strcasecmp(const char *s1, const char *s2) {
    while (*s1 && to_lower_ascii((unsigned char)*s1) == to_lower_ascii((unsigned char)*s2)) {
        s1++;
        s2++;
    }
    return to_lower_ascii((unsigned char)*s1) - to_lower_ascii((unsigned char)*s2);
}

int strncasecmp(const char *s1, const char *s2, size_t n) {
    while (n > 0) {
        int c1 = to_lower_ascii((unsigned char)*s1++);
        int c2 = to_lower_ascii((unsigned char)*s2++);
        if (c1 != c2) {
            return c1 - c2;
        }
        if (c1 == '\0') {
            return 0;
        }
        n--;
    }
    return 0;
}

char *strcpy(char *dst, const char *src) {
    char *ret = dst;
    while ((*dst++ = *src++) != '\0') {
    }
    return ret;
}

char *strncpy(char *dst, const char *src, size_t n) {
    size_t i = 0;
    while (i < n && src[i] != '\0') {
        dst[i] = src[i];
        i++;
    }
    while (i < n) {
        dst[i++] = '\0';
    }
    return dst;
}

char *strcat(char *dst, const char *src) {
    char *ret = dst;
    while (*dst != '\0') {
        dst++;
    }
    while ((*dst++ = *src++) != '\0') {
    }
    return ret;
}

char *strncat(char *dst, const char *src, size_t n) {
    char *ret = dst;
    while (*dst != '\0') {
        dst++;
    }
    while (n > 0 && *src != '\0') {
        *dst++ = *src++;
        n--;
    }
    *dst = '\0';
    return ret;
}

char *strchr(const char *s, int c) {
    char target = (char)c;
    while (*s != '\0') {
        if (*s == target) {
            return (char *)s;
        }
        s++;
    }
    return target == '\0' ? (char *)s : NULL;
}

char *strrchr(const char *s, int c) {
    char target = (char)c;
    const char *last = NULL;
    while (*s != '\0') {
        if (*s == target) {
            last = s;
        }
        s++;
    }
    if (target == '\0') {
        return (char *)s;
    }
    return (char *)last;
}

char *strstr(const char *haystack, const char *needle) {
    if (*needle == '\0') {
        return (char *)haystack;
    }
    size_t nlen = strlen(needle);
    while (*haystack != '\0') {
        if (*haystack == *needle && strncmp(haystack, needle, nlen) == 0) {
            return (char *)haystack;
        }
        haystack++;
    }
    return NULL;
}

char *strdup(const char *s) {
    size_t len = strlen(s) + 1;
    char *copy = (char *)malloc(len);
    if (!copy) {
        errno = ENOMEM;
        return NULL;
    }
    memcpy(copy, s, len);
    return copy;
}

char *strndup(const char *s, size_t n) {
    size_t len = strnlen(s, n);
    char *copy = (char *)malloc(len + 1);
    if (!copy) {
        errno = ENOMEM;
        return NULL;
    }
    memcpy(copy, s, len);
    copy[len] = '\0';
    return copy;
}

void *memcpy(void *dst, const void *src, size_t n) {
    unsigned char *d = (unsigned char *)dst;
    const unsigned char *s = (const unsigned char *)src;
    for (size_t i = 0; i < n; i++) {
        d[i] = s[i];
    }
    return dst;
}

void *memmove(void *dst, const void *src, size_t n) {
    unsigned char *d = (unsigned char *)dst;
    const unsigned char *s = (const unsigned char *)src;
    if (d < s) {
        for (size_t i = 0; i < n; i++) {
            d[i] = s[i];
        }
    } else if (d > s) {
        for (size_t i = n; i > 0; i--) {
            d[i - 1] = s[i - 1];
        }
    }
    return dst;
}

void *memset(void *dst, int c, size_t n) {
    unsigned char *d = (unsigned char *)dst;
    unsigned char v = (unsigned char)c;
    for (size_t i = 0; i < n; i++) {
        d[i] = v;
    }
    return dst;
}

int memcmp(const void *s1, const void *s2, size_t n) {
    const unsigned char *a = (const unsigned char *)s1;
    const unsigned char *b = (const unsigned char *)s2;
    for (size_t i = 0; i < n; i++) {
        if (a[i] != b[i]) {
            return (int)a[i] - (int)b[i];
        }
    }
    return 0;
}

void *memchr(const void *s, int c, size_t n) {
    const unsigned char *p = (const unsigned char *)s;
    unsigned char target = (unsigned char)c;
    for (size_t i = 0; i < n; i++) {
        if (p[i] == target) {
            return (void *)(p + i);
        }
    }
    return NULL;
}

char *strerror(int errnum) {
    if (errnum == 0) {
        return (char *)"Success";
    }
    if (errnum == EBADF) {
        return (char *)"Bad file descriptor";
    }
    if (errnum == ENOMEM) {
        return (char *)"Out of memory";
    }
    if (errnum == EACCES) {
        return (char *)"Permission denied";
    }
    if (errnum == EISDIR) {
        return (char *)"Is a directory";
    }
    return (char *)leafos_strerror(-(leafos_result_t)errnum);
}

/* -------------------------------------------------------------------------
 * stdlib.h
 * ------------------------------------------------------------------------- */

#define MAX_ATEXIT_HANDLERS 32

static void (*atexit_handlers[MAX_ATEXIT_HANDLERS])(void);
static int atexit_count = 0;
static unsigned int rng_state = 1;

void *malloc(size_t size) {
    return leafos_malloc(size);
}

void free(void *ptr) {
    leafos_free(ptr);
}

void *calloc(size_t nmemb, size_t size) {
    if (nmemb != 0 && size > ((size_t)-1) / nmemb) {
        errno = ENOMEM;
        return NULL;
    }
    size_t total = nmemb * size;
    void *ptr = leafos_malloc(total);
    if (!ptr) {
        errno = ENOMEM;
        return NULL;
    }
    memset(ptr, 0, total);
    return ptr;
}

void *realloc(void *ptr, size_t size) {
    return leafos_realloc(ptr, size);
}

int atexit(void (*func)(void)) {
    if (!func || atexit_count >= MAX_ATEXIT_HANDLERS) {
        return -1;
    }
    atexit_handlers[atexit_count++] = func;
    return 0;
}

void exit(int status) {
    while (atexit_count > 0) {
        atexit_count--;
        atexit_handlers[atexit_count]();
    }
    leafos_exit((leafos_u64)(unsigned int)status);
}

void abort(void) {
    leafos_exit(134);
}

unsigned long long strtoull(const char *s, char **endptr, int base) {
    const char *p = s;
    while (is_space((unsigned char)*p)) {
        p++;
    }

    int neg = 0;
    if (*p == '-') {
        neg = 1;
        p++;
    } else if (*p == '+') {
        p++;
    }

    if ((base == 0 || base == 16) && p[0] == '0' && (p[1] == 'x' || p[1] == 'X')) {
        base = 16;
        p += 2;
    } else if (base == 0 && p[0] == '0') {
        base = 8;
    } else if (base == 0) {
        base = 10;
    }

    unsigned long long acc = 0;
    int any = 0;
    while (*p != '\0') {
        int d = digit_value((unsigned char)*p);
        if (d < 0 || d >= base) {
            break;
        }
        acc = acc * (unsigned long long)base + (unsigned long long)d;
        any = 1;
        p++;
    }

    if (endptr) {
        *endptr = (char *)(any ? p : s);
    }
    return neg ? (0ULL - acc) : acc;
}

long long strtoll(const char *s, char **endptr, int base) {
    const char *p = s;
    while (is_space((unsigned char)*p)) {
        p++;
    }
    int neg = 0;
    if (*p == '-') {
        neg = 1;
        p++;
    } else if (*p == '+') {
        p++;
    }
    char *end = NULL;
    unsigned long long mag = strtoull(p, &end, base);
    if (endptr) {
        *endptr = (end == p) ? (char *)s : end;
    }
    return neg ? -(long long)mag : (long long)mag;
}

unsigned long strtoul(const char *s, char **endptr, int base) {
    return (unsigned long)strtoull(s, endptr, base);
}

long strtol(const char *s, char **endptr, int base) {
    return (long)strtoll(s, endptr, base);
}

int atoi(const char *s) {
    return (int)strtol(s, NULL, 10);
}

long atol(const char *s) {
    return strtol(s, NULL, 10);
}

long long atoll(const char *s) {
    return strtoll(s, NULL, 10);
}

int abs(int x) {
    return x < 0 ? -x : x;
}

long labs(long x) {
    return x < 0 ? -x : x;
}

char *getenv(const char *name) {
    (void)name;
    return NULL;
}

int system(const char *command) {
    (void)command;
    errno = ENOSYS;
    return -1;
}

static void swap_bytes(unsigned char *a, unsigned char *b, size_t size) {
    for (size_t i = 0; i < size; i++) {
        unsigned char tmp = a[i];
        a[i] = b[i];
        b[i] = tmp;
    }
}

static void qsort_range(unsigned char *base, size_t lo, size_t hi, size_t size,
                        int (*compar)(const void *, const void *)) {
    while (lo < hi) {
        size_t i = lo;
        size_t j = hi;
        size_t mid = lo + (hi - lo) / 2;
        swap_bytes(base + mid * size, base + hi * size, size);
        unsigned char *pivot = base + hi * size;

        while (i < j) {
            while (i < j && compar(base + i * size, pivot) < 0) {
                i++;
            }
            while (j > i && compar(base + j * size, pivot) >= 0) {
                j--;
            }
            if (i < j) {
                swap_bytes(base + i * size, base + j * size, size);
            }
        }
        swap_bytes(base + i * size, base + hi * size, size);

        if (i - lo < hi - i) {
            if (i > lo) {
                qsort_range(base, lo, i - 1, size, compar);
            }
            lo = i + 1;
        } else {
            if (i + 1 < hi) {
                qsort_range(base, i + 1, hi, size, compar);
            }
            if (i == 0) {
                break;
            }
            hi = i - 1;
        }
    }
}

void qsort(void *base, size_t nmemb, size_t size,
           int (*compar)(const void *, const void *)) {
    if (!base || !compar || nmemb < 2 || size == 0) {
        return;
    }
    qsort_range((unsigned char *)base, 0, nmemb - 1, size, compar);
}

void *bsearch(const void *key, const void *base, size_t nmemb, size_t size,
              int (*compar)(const void *, const void *)) {
    const unsigned char *bytes = (const unsigned char *)base;
    size_t lo = 0;
    size_t hi = nmemb;
    while (lo < hi) {
        size_t mid = lo + (hi - lo) / 2;
        const void *elem = bytes + mid * size;
        int cmp = compar(key, elem);
        if (cmp < 0) {
            hi = mid;
        } else if (cmp > 0) {
            lo = mid + 1;
        } else {
            return (void *)elem;
        }
    }
    return NULL;
}

void srand(unsigned int seed) {
    rng_state = seed ? seed : 1;
}

int rand(void) {
    rng_state = rng_state * 1103515245U + 12345U;
    return (int)((rng_state >> 16) & 0x7fffU);
}

/* -------------------------------------------------------------------------
 * fcntl.h
 * ------------------------------------------------------------------------- */

int open(const char *path, int flags, ...) {
    if (!path) {
        errno = EFAULT;
        return -1;
    }
    leafos_u64 leaf_flags = (leafos_u64)(flags & (O_ACCMODE | O_CREAT | O_TRUNC));
    leafos_result_t fd = leafos_open(path, strlen(path), leaf_flags);
    if (fd < 0) {
        return (int)set_errno_from_leafos(fd);
    }
    if (flags & O_APPEND) {
        (void)leafos_seek((leafos_u64)fd, 0, LEAFOS_SEEK_END);
    }
    return (int)fd;
}

int creat(const char *path, mode_t mode) {
    (void)mode;
    return open(path, O_WRONLY | O_CREAT | O_TRUNC, mode);
}

int fcntl(int fd, int cmd, ...) {
    (void)fd;
    (void)cmd;
    errno = ENOSYS;
    return -1;
}

/* -------------------------------------------------------------------------
 * sys/stat.h
 * ------------------------------------------------------------------------- */

static void convert_stat(const leafos_stat_t *src, struct stat *dst) {
    memset(dst, 0, sizeof(*dst));
    if (src->kind == LEAFOS_FILE_TYPE_DIRECTORY) {
        dst->st_mode = S_IFDIR | 0755;
    } else {
        dst->st_mode = S_IFREG | 0644;
    }
    dst->st_nlink = 1;
    dst->st_size = (off_t)src->size;
    dst->st_blksize = 4096;
    dst->st_blocks = (blkcnt_t)((src->size + 511) / 512);
}

int stat(const char *path, struct stat *buf) {
    if (!path || !buf) {
        errno = EFAULT;
        return -1;
    }
    leafos_stat_t lst;
    leafos_result_t r = leafos_stat(path, strlen(path), &lst, sizeof(lst));
    if (r < 0) {
        return (int)set_errno_from_leafos(r);
    }
    convert_stat(&lst, buf);
    return 0;
}

int fstat(int fd, struct stat *buf) {
    if (fd < 0) {
        errno = EBADF;
        return -1;
    }
    if (!buf) {
        errno = EFAULT;
        return -1;
    }
    leafos_stat_t lst;
    leafos_result_t r = leafos_fstat((leafos_u64)fd, &lst, sizeof(lst));
    if (r < 0) {
        return (int)set_errno_from_leafos(r);
    }
    convert_stat(&lst, buf);
    return 0;
}

int mkdir(const char *path, mode_t mode) {
    (void)mode;
    if (!path) {
        errno = EFAULT;
        return -1;
    }
    return (int)set_errno_from_leafos(leafos_mkdir(path, strlen(path)));
}

int chmod(const char *path, mode_t mode) {
    if (!path) {
        errno = EFAULT;
        return -1;
    }
    return (int)set_errno_from_leafos(leafos_chmod(path, strlen(path), (leafos_u64)mode));
}

mode_t umask(mode_t mask) {
    return (mode_t)leafos_umask((leafos_u64)mask);
}

/* -------------------------------------------------------------------------
 * unistd.h
 * ------------------------------------------------------------------------- */

ssize_t read(int fd, void *buf, size_t count) {
    if (fd < 0) {
        errno = EBADF;
        return -1;
    }
    if (count == 0) {
        return 0;
    }
    if (!buf) {
        errno = EFAULT;
        return -1;
    }
    return (ssize_t)set_errno_from_leafos(leafos_fd_read((leafos_u64)fd, buf, count));
}

ssize_t write(int fd, const void *buf, size_t count) {
    if (fd < 0) {
        errno = EBADF;
        return -1;
    }
    if (count == 0) {
        return 0;
    }
    if (!buf) {
        errno = EFAULT;
        return -1;
    }
    return (ssize_t)set_errno_from_leafos(leafos_fd_write((leafos_u64)fd, buf, count));
}

int close(int fd) {
    if (fd < 0) {
        errno = EBADF;
        return -1;
    }
    return (int)set_errno_from_leafos(leafos_close((leafos_u64)fd));
}

off_t lseek(int fd, off_t offset, int whence) {
    if (fd < 0) {
        errno = EBADF;
        return -1;
    }
    return (off_t)set_errno_from_leafos(
        leafos_seek((leafos_u64)fd, (long long)offset, (leafos_u64)whence)
    );
}

int dup2(int oldfd, int newfd) {
    if (oldfd < 0 || newfd < 0) {
        errno = EBADF;
        return -1;
    }
    leafos_result_t r = leafos_dup2((leafos_u64)oldfd, (leafos_u64)newfd);
    if (r < 0) {
        return (int)set_errno_from_leafos(r);
    }
    return newfd;
}

int pipe(int fds[2]) {
    if (!fds) {
        errno = EFAULT;
        return -1;
    }
    leafos_u64 rfd = 0;
    leafos_u64 wfd = 0;
    leafos_result_t r = leafos_pipe(&rfd, &wfd);
    if (r < 0) {
        return (int)set_errno_from_leafos(r);
    }
    fds[0] = (int)rfd;
    fds[1] = (int)wfd;
    return 0;
}

int chdir(const char *path) {
    if (!path) {
        errno = EFAULT;
        return -1;
    }
    return (int)set_errno_from_leafos(leafos_chdir(path, strlen(path)));
}

char *getcwd(char *buf, size_t size) {
    if (!buf || size == 0) {
        errno = EINVAL;
        return NULL;
    }
    leafos_result_t len = leafos_getcwd(buf, size - 1);
    if (len < 0) {
        set_errno_from_leafos(len);
        return NULL;
    }
    buf[len] = '\0';
    return buf;
}

int unlink(const char *path) {
    if (!path) {
        errno = EFAULT;
        return -1;
    }
    return (int)set_errno_from_leafos(leafos_remove(path, strlen(path), 0));
}

int rmdir(const char *path) {
    if (!path) {
        errno = EFAULT;
        return -1;
    }
    return (int)set_errno_from_leafos(leafos_remove(path, strlen(path), 1));
}

int access(const char *path, int mode) {
    (void)mode;
    struct stat st;
    return stat(path, &st);
}

int isatty(int fd) {
    return (fd == STDIN_FILENO || fd == STDOUT_FILENO || fd == STDERR_FILENO) ? 1 : 0;
}

int fsync(int fd) {
    if (fd < 0) {
        errno = EBADF;
        return -1;
    }
    return (int)set_errno_from_leafos(leafos_sync());
}

void sync(void) {
    (void)leafos_sync();
}

unsigned int sleep(unsigned int seconds) {
    leafos_result_t r = leafos_sleep_seconds((leafos_u64)seconds);
    return (r < 0) ? seconds : 0;
}

void _exit(int status) {
    leafos_exit((leafos_u64)(unsigned int)status);
}

int getpagesize(void) {
    return 4096;
}

/* -------------------------------------------------------------------------
 * stdio.h
 * ------------------------------------------------------------------------- */

struct _leafos_file {
    int fd;
    int eof;
    int err;
    int has_unget;
    unsigned char unget_char;
    int is_static;
};

static struct _leafos_file _stdin_file  = { STDIN_FILENO,  0, 0, 0, 0, 1 };
static struct _leafos_file _stdout_file = { STDOUT_FILENO, 0, 0, 0, 0, 1 };
static struct _leafos_file _stderr_file = { STDERR_FILENO, 0, 0, 0, 0, 1 };

FILE *stdin  = &_stdin_file;
FILE *stdout = &_stdout_file;
FILE *stderr = &_stderr_file;

static int parse_fopen_mode(const char *mode, int *flags_out) {
    if (!mode || mode[0] == '\0') {
        errno = EINVAL;
        return -1;
    }
    int base = 0;
    int extra = 0;
    int plus = 0;
    for (int i = 1; mode[i] != '\0'; i++) {
        if (mode[i] == '+') {
            plus = 1;
        }
    }
    switch (mode[0]) {
        case 'r':
            base = plus ? O_RDWR : O_RDONLY;
            break;
        case 'w':
            base = plus ? O_RDWR : O_WRONLY;
            extra = O_CREAT | O_TRUNC;
            break;
        case 'a':
            base = plus ? O_RDWR : O_WRONLY;
            extra = O_CREAT | O_APPEND;
            break;
        default:
            errno = EINVAL;
            return -1;
    }
    *flags_out = base | extra;
    return 0;
}

FILE *fdopen(int fd, const char *mode) {
    (void)mode;
    if (fd < 0) {
        errno = EBADF;
        return NULL;
    }
    FILE *f = (FILE *)calloc(1, sizeof(FILE));
    if (!f) {
        errno = ENOMEM;
        return NULL;
    }
    f->fd = fd;
    return f;
}

FILE *fopen(const char *path, const char *mode) {
    int flags = 0;
    if (parse_fopen_mode(mode, &flags) < 0) {
        return NULL;
    }
    int fd = open(path, flags, 0644);
    if (fd < 0) {
        return NULL;
    }
    FILE *f = fdopen(fd, mode);
    if (!f) {
        close(fd);
        return NULL;
    }
    return f;
}

FILE *freopen(const char *path, const char *mode, FILE *stream) {
    if (!stream) {
        return fopen(path, mode);
    }
    int flags = 0;
    if (parse_fopen_mode(mode, &flags) < 0) {
        return NULL;
    }
    int fd = open(path, flags, 0644);
    if (fd < 0) {
        return NULL;
    }
    if (dup2(fd, stream->fd) < 0) {
        close(fd);
        return NULL;
    }
    if (fd != stream->fd) {
        close(fd);
    }
    stream->eof = 0;
    stream->err = 0;
    stream->has_unget = 0;
    return stream;
}

int fclose(FILE *stream) {
    if (!stream) {
        errno = EINVAL;
        return EOF;
    }
    int rc = close(stream->fd);
    if (!stream->is_static) {
        free(stream);
    }
    return rc < 0 ? EOF : 0;
}

int fflush(FILE *stream) {
    (void)stream;
    return 0;
}

size_t fread(void *ptr, size_t size, size_t nmemb, FILE *stream) {
    if (!ptr || !stream || size == 0 || nmemb == 0) {
        return 0;
    }
    size_t total = size * nmemb;
    unsigned char *out = (unsigned char *)ptr;
    size_t done = 0;

    if (stream->has_unget && total > 0) {
        out[done++] = stream->unget_char;
        stream->has_unget = 0;
    }

    while (done < total) {
        ssize_t n = read(stream->fd, out + done, total - done);
        if (n < 0 && stream->fd == STDIN_FILENO && errno == EAGAIN) {
            if (done) break;
            leafos_yield();
            continue;
        }
        if (n < 0) {
            stream->err = 1;
            break;
        }
        if (n == 0) {
            stream->eof = 1;
            break;
        }
        done += (size_t)n;
    }
    return done / size;
}

size_t fwrite(const void *ptr, size_t size, size_t nmemb, FILE *stream) {
    if (!ptr || !stream || size == 0 || nmemb == 0) {
        return 0;
    }
    size_t total = size * nmemb;
    const unsigned char *in = (const unsigned char *)ptr;
    size_t done = 0;

    while (done < total) {
        ssize_t n = write(stream->fd, in + done, total - done);
        if (n <= 0) {
            stream->err = 1;
            break;
        }
        done += (size_t)n;
    }
    return done / size;
}

int fgetc(FILE *stream) {
    unsigned char c = 0;
    if (fread(&c, 1, 1, stream) != 1) {
        return EOF;
    }
    return (int)c;
}

int getc(FILE *stream) {
    return fgetc(stream);
}

int getchar(void) {
    return fgetc(stdin);
}

int ungetc(int c, FILE *stream) {
    if (!stream || c == EOF || stream->has_unget) {
        return EOF;
    }
    stream->has_unget = 1;
    stream->unget_char = (unsigned char)c;
    stream->eof = 0;
    return (unsigned char)c;
}

char *fgets(char *s, int size, FILE *stream) {
    if (!s || size <= 0 || !stream) {
        return NULL;
    }
    int i = 0;
    while (i < size - 1) {
        int c = fgetc(stream);
        if (c == EOF) {
            break;
        }
        s[i++] = (char)c;
        if (c == '\n') {
            break;
        }
    }
    if (i == 0) {
        return NULL;
    }
    s[i] = '\0';
    return s;
}

int fputc(int c, FILE *stream) {
    unsigned char ch = (unsigned char)c;
    if (fwrite(&ch, 1, 1, stream) != 1) {
        return EOF;
    }
    return (int)ch;
}

int putc(int c, FILE *stream) {
    return fputc(c, stream);
}

int putchar(int c) {
    return fputc(c, stdout);
}

int fputs(const char *s, FILE *stream) {
    size_t len = strlen(s);
    if (len == 0) {
        return 0;
    }
    return fwrite(s, 1, len, stream) == len ? (int)len : EOF;
}

int puts(const char *s) {
    if (fputs(s, stdout) == EOF || fputc('\n', stdout) == EOF) {
        return EOF;
    }
    return 0;
}

int fseek(FILE *stream, long offset, int whence) {
    if (!stream) {
        errno = EINVAL;
        return -1;
    }
    off_t target = (off_t)offset;
    if (whence == SEEK_CUR && stream->has_unget) {
        target -= 1;
    }
    off_t pos = lseek(stream->fd, target, whence);
    if (pos < 0) {
        stream->err = 1;
        return -1;
    }
    stream->has_unget = 0;
    stream->eof = 0;
    return 0;
}

long ftell(FILE *stream) {
    if (!stream) {
        errno = EINVAL;
        return -1L;
    }
    off_t pos = lseek(stream->fd, 0, SEEK_CUR);
    if (pos < 0) {
        return -1L;
    }
    if (stream->has_unget && pos > 0) {
        pos -= 1;
    }
    return (long)pos;
}

void rewind(FILE *stream) {
    if (!stream) {
        return;
    }
    (void)fseek(stream, 0, SEEK_SET);
    clearerr(stream);
}

int feof(FILE *stream) {
    return stream ? stream->eof : 0;
}

int ferror(FILE *stream) {
    return stream ? stream->err : 0;
}

void clearerr(FILE *stream) {
    if (!stream) {
        return;
    }
    stream->eof = 0;
    stream->err = 0;
}

int fileno(FILE *stream) {
    if (!stream) {
        errno = EINVAL;
        return -1;
    }
    return stream->fd;
}

int remove(const char *path) {
    if (!path) {
        errno = EFAULT;
        return -1;
    }
    leafos_result_t r = leafos_remove(path, strlen(path), 0);
    if (r < 0) {
        r = leafos_remove(path, strlen(path), 1);
    }
    return (int)set_errno_from_leafos(r);
}

int rename(const char *oldpath, const char *newpath) {
    if (!oldpath || !newpath) {
        errno = EFAULT;
        return -1;
    }
    return (int)set_errno_from_leafos(
        leafos_rename(oldpath, strlen(oldpath), newpath, strlen(newpath))
    );
}

/* -------------------------------------------------------------------------
 * Formatted output (vsnprintf / vfprintf / printf family)
 * ------------------------------------------------------------------------- */

struct fmt_buf {
    char *dst;
    size_t cap;
    size_t pos;
};

static void fmt_emit(struct fmt_buf *fb, char c) {
    if (fb->dst && fb->cap > 0 && fb->pos < fb->cap - 1) {
        fb->dst[fb->pos] = c;
    }
    fb->pos++;
}

static void fmt_emit_repeat(struct fmt_buf *fb, char c, int count) {
    for (int i = 0; i < count; i++) {
        fmt_emit(fb, c);
    }
}

static void fmt_emit_uint(struct fmt_buf *fb, unsigned long long value, unsigned int base,
                          int upper, int neg, int plus, int space, int alt,
                          int width, int precision, int zero_pad, int left_align) {
    char digits[64];
    const char *alphabet = upper ? "0123456789ABCDEF" : "0123456789abcdef";
    int n = 0;

    if (value == 0) {
        if (precision != 0) {
            digits[n++] = '0';
        }
    } else {
        while (value > 0 && n < (int)sizeof(digits)) {
            digits[n++] = alphabet[value % base];
            value /= base;
        }
    }

    int zeros = (precision > n) ? (precision - n) : 0;
    const char *prefix = "";
    int prefix_len = 0;
    if (neg) {
        prefix = "-";
        prefix_len = 1;
    } else if (plus) {
        prefix = "+";
        prefix_len = 1;
    } else if (space) {
        prefix = " ";
        prefix_len = 1;
    } else if (alt && base == 16 && (n > 0 || precision > 0)) {
        prefix = upper ? "0X" : "0x";
        prefix_len = 2;
    } else if (alt && base == 8 && zeros == 0 && (n == 0 || digits[n - 1] != '0')) {
        prefix = "0";
        prefix_len = 1;
    }

    int body_len = prefix_len + zeros + n;
    int pad = (width > body_len) ? (width - body_len) : 0;

    if (!left_align && !(zero_pad && precision < 0)) {
        fmt_emit_repeat(fb, ' ', pad);
    }
    for (int i = 0; i < prefix_len; i++) {
        fmt_emit(fb, prefix[i]);
    }
    if (!left_align && zero_pad && precision < 0) {
        fmt_emit_repeat(fb, '0', pad);
    }
    fmt_emit_repeat(fb, '0', zeros);
    for (int i = n - 1; i >= 0; i--) {
        fmt_emit(fb, digits[i]);
    }
    if (left_align) {
        fmt_emit_repeat(fb, ' ', pad);
    }
}

int vsnprintf(char *buf, size_t size, const char *fmt, va_list ap) {
    struct fmt_buf fb = { buf, size, 0 };

    while (*fmt != '\0') {
        if (*fmt != '%') {
            fmt_emit(&fb, *fmt++);
            continue;
        }
        fmt++;

        int left_align = 0;
        int zero_pad = 0;
        int plus = 0;
        int space = 0;
        int alt = 0;
        for (;;) {
            if (*fmt == '-') left_align = 1;
            else if (*fmt == '0') zero_pad = 1;
            else if (*fmt == '+') plus = 1;
            else if (*fmt == ' ') space = 1;
            else if (*fmt == '#') alt = 1;
            else break;
            fmt++;
        }

        int width = 0;
        if (*fmt == '*') {
            width = va_arg(ap, int);
            if (width < 0) {
                left_align = 1;
                width = -width;
            }
            fmt++;
        } else {
            while (*fmt >= '0' && *fmt <= '9') {
                width = width * 10 + (*fmt++ - '0');
            }
        }

        int precision = -1;
        if (*fmt == '.') {
            fmt++;
            if (*fmt == '*') {
                precision = va_arg(ap, int);
                fmt++;
            } else {
                precision = 0;
                while (*fmt >= '0' && *fmt <= '9') {
                    precision = precision * 10 + (*fmt++ - '0');
                }
            }
        }

        /* Length modifier: 0=default, 1=l, 2=ll, 3=z, 4=h, 5=hh */
        int len_mod = 0;
        if (*fmt == 'l') {
            fmt++;
            if (*fmt == 'l') {
                len_mod = 2;
                fmt++;
            } else {
                len_mod = 1;
            }
        } else if (*fmt == 'z') {
            len_mod = 3;
            fmt++;
        } else if (*fmt == 'h') {
            fmt++;
            if (*fmt == 'h') {
                len_mod = 5;
                fmt++;
            } else {
                len_mod = 4;
            }
        }

        char spec = *fmt++;
        if (spec == '\0') {
            break;
        }

        switch (spec) {
            case '%':
                fmt_emit(&fb, '%');
                break;
            case 'c': {
                char c = (char)va_arg(ap, int);
                if (!left_align && width > 1) fmt_emit_repeat(&fb, ' ', width - 1);
                fmt_emit(&fb, c);
                if (left_align && width > 1) fmt_emit_repeat(&fb, ' ', width - 1);
                break;
            }
            case 's': {
                const char *s = va_arg(ap, const char *);
                if (!s) s = "(null)";
                size_t slen = (precision >= 0) ? strnlen(s, (size_t)precision) : strlen(s);
                int pad = (width > (int)slen) ? (width - (int)slen) : 0;
                if (!left_align) fmt_emit_repeat(&fb, ' ', pad);
                for (size_t i = 0; i < slen; i++) fmt_emit(&fb, s[i]);
                if (left_align) fmt_emit_repeat(&fb, ' ', pad);
                break;
            }
            case 'd':
            case 'i': {
                long long v = 0;
                if (len_mod == 2) v = va_arg(ap, long long);
                else if (len_mod == 1) v = va_arg(ap, long);
                else if (len_mod == 3) v = (long long)va_arg(ap, ssize_t);
                else if (len_mod == 4) v = (short)va_arg(ap, int);
                else if (len_mod == 5) v = (signed char)va_arg(ap, int);
                else v = va_arg(ap, int);
                int neg = v < 0;
                unsigned long long mag = neg ? (0ULL - (unsigned long long)v) : (unsigned long long)v;
                fmt_emit_uint(&fb, mag, 10, 0, neg, plus, space, 0,
                              width, precision, zero_pad, left_align);
                break;
            }
            case 'u':
            case 'o':
            case 'x':
            case 'X': {
                unsigned long long v = 0;
                if (len_mod == 2) v = va_arg(ap, unsigned long long);
                else if (len_mod == 1) v = va_arg(ap, unsigned long);
                else if (len_mod == 3) v = (unsigned long long)va_arg(ap, size_t);
                else if (len_mod == 4) v = (unsigned short)va_arg(ap, unsigned int);
                else if (len_mod == 5) v = (unsigned char)va_arg(ap, unsigned int);
                else v = va_arg(ap, unsigned int);
                unsigned int base = (spec == 'o') ? 8U : ((spec == 'u') ? 10U : 16U);
                fmt_emit_uint(&fb, v, base, spec == 'X', 0, 0, 0, alt,
                              width, precision, zero_pad, left_align);
                break;
            }
            case 'p': {
                unsigned long long addr = (unsigned long long)(size_t)va_arg(ap, void *);
                fmt_emit_uint(&fb, addr, 16, 0, 0, 0, 0, 1,
                              width, precision, zero_pad, left_align);
                break;
            }
            default:
                fmt_emit(&fb, '%');
                fmt_emit(&fb, spec);
                break;
        }
    }

    if (fb.dst && fb.cap > 0) {
        size_t end = (fb.pos < fb.cap) ? fb.pos : (fb.cap - 1);
        fb.dst[end] = '\0';
    }
    return (int)fb.pos;
}

int vsprintf(char *buf, const char *fmt, va_list ap) {
    return vsnprintf(buf, (size_t)-1, fmt, ap);
}

int snprintf(char *buf, size_t size, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    int n = vsnprintf(buf, size, fmt, ap);
    va_end(ap);
    return n;
}

int sprintf(char *buf, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    int n = vsprintf(buf, fmt, ap);
    va_end(ap);
    return n;
}

int vfprintf(FILE *stream, const char *fmt, va_list ap) {
    char stack_buf[BUFSIZ];
    va_list ap_copy;
    va_copy(ap_copy, ap);
    int needed = vsnprintf(stack_buf, sizeof(stack_buf), fmt, ap_copy);
    va_end(ap_copy);
    if (needed < 0) {
        return -1;
    }
    if ((size_t)needed < sizeof(stack_buf)) {
        return (fwrite(stack_buf, 1, (size_t)needed, stream) == (size_t)needed) ? needed : -1;
    }
    char *heap_buf = (char *)malloc((size_t)needed + 1);
    if (!heap_buf) {
        errno = ENOMEM;
        return -1;
    }
    int n = vsnprintf(heap_buf, (size_t)needed + 1, fmt, ap);
    int ok = (n >= 0 && fwrite(heap_buf, 1, (size_t)n, stream) == (size_t)n);
    free(heap_buf);
    return ok ? n : -1;
}

int vprintf(const char *fmt, va_list ap) {
    return vfprintf(stdout, fmt, ap);
}

int fprintf(FILE *stream, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    int n = vfprintf(stream, fmt, ap);
    va_end(ap);
    return n;
}

int printf(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    int n = vfprintf(stdout, fmt, ap);
    va_end(ap);
    return n;
}

void perror(const char *s) {
    if (s && s[0] != '\0') {
        fprintf(stderr, "%s: %s\n", s, strerror(errno));
    } else {
        fprintf(stderr, "%s\n", strerror(errno));
    }
}
