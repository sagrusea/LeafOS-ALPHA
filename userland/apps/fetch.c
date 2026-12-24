#include "net.h"

// The app handles one response at a time. Keep these off the small user stack.
static char input[LEAFOS_MAX_SYSCALL_BUFFER], output[LEAFOS_MAX_SYSCALL_BUFFER];
static char line[4096];
enum { MAX_REDIRECTS = 5 };
static char url[4096], location[4096];
static leafos_size_t pos, end, used;
static leafos_u64 saved;
static unsigned body_crc;

static int equal(const char *a, const char *b) {
    while (*a && *a == *b) { ++a; ++b; }
    return *a == *b;
}

static char lower(char c) {
    return c >= 'A' && c <= 'Z' ? c + ('a' - 'A') : c;
}

static int matches(const char *s, const char *lowercase) {
    while (*s && lower(*s) == *lowercase) { ++s; ++lowercase; }
    return *s == *lowercase;
}

// Return 1 for available data, 0 for EOF, or a negative errno.
static leafos_result_t fill(leafos_u64 fd) {
    if (pos < end) return 1;
    leafos_u64 start = leafos_get_ticks();
    for (;;) {
        leafos_result_t n = leafos_fd_try_read(fd, input, sizeof(input));
        if (n == LEAFOS_EAGAIN) {
            if (leafos_get_ticks() - start >= 30 * LEAFOS_TICKS_PER_SECOND)
                return LEAFOS_ETIMEDOUT;
            leafos_sleep(1);
            continue;
        }
        if (n <= 0) return n;
        pos = 0;
        end = n;
        return 1;
    }
}

static leafos_result_t read_line(leafos_u64 fd) {
    leafos_size_t n = 0;
    for (;;) {
        leafos_result_t result = fill(fd);
        if (result <= 0) return result ? result : LEAFOS_EPIPE;
        char c = input[pos++];
        if (c == '\n') {
            if (!n || line[n - 1] != '\r') return LEAFOS_EINVAL;
            line[n - 1] = 0;
            return 0;
        }
        if (!c || (n && line[n - 1] == '\r')) return LEAFOS_EINVAL;
        if (n == sizeof(line)) return LEAFOS_E2BIG;
        line[n++] = c;
    }
}

static int parse_size(const char *s, unsigned base, leafos_u64 *value) {
    *value = 0;
    const char *start = s;
    while (*s) {
        char c = lower(*s);
        unsigned digit;
        if (c >= '0' && c <= '9') digit = c - '0';
        else if (base == 16 && c >= 'a' && c <= 'f') digit = c - 'a' + 10;
        else break;
        if (*value > (~0ULL - digit) / base) return 0;
        *value = *value * base + digit;
        ++s;
    }
    return s != start && (!*s || (base == 16 && *s == ';'));
}

enum framing { UNTIL_CLOSE, LENGTH, CHUNKED };
struct response {
    enum framing mode;
    leafos_u64 size;
};

// On a redirect, collect Location and discard the response body. In raw
// mode only consume the status line of the final response.
static leafos_result_t headers(leafos_u64 fd, struct response *response) {
    leafos_result_t result = read_line(fd);
    if (result) return result;
    if (string_length(line) < 12 || line[8] != ' ' || (line[12] && line[12] != ' '))
        return LEAFOS_EINVAL;
    line[8] = 0;
    if (!equal(line, "HTTP/1.0") && !equal(line, "HTTP/1.1")) return LEAFOS_EINVAL;
    line[8] = ' ';
    char separator = line[12];
    line[12] = 0;
    const char *code = &line[9];
    unsigned status;
    if (!decimal(&code, 599, &status) || *code || status < 100) return LEAFOS_EINVAL;
    line[12] = separator;
    int redirect = status == 301 || status == 302;
    if (!redirect) {
        if (!response) return 0;
        if (status < 200 || status >= 300 || status == 206) return status;
    }
    location[0] = 0;

    for (unsigned count = 0; count < 128; ++count) {
        result = read_line(fd);
        if (result) return result;
        if (!line[0]) {
            if (redirect) return status;
            if (status == 204 || status == 205) {
                if (response->size || response->mode == CHUNKED) return LEAFOS_EINVAL;
                response->mode = LENGTH;
            }
            return 0;
        }
        char *value = line;
        while (*value && *value != ':') {
            if ((unsigned char)*value <= 32) return LEAFOS_EINVAL;
            ++value;
        }
        if (!*value || value == line) return LEAFOS_EINVAL;
        *value++ = 0;
        while (*value == ' ' || *value == '\t') ++value;
        char *tail = value + string_length(value);
        while (tail > value && (tail[-1] == ' ' || tail[-1] == '\t')) *--tail = 0;
        if (redirect) {
            if (matches(line, "location")) {
                if (*location || !*value) return LEAFOS_EINVAL;
                for (leafos_size_t i = 0; i <= (leafos_size_t)(tail - value); ++i)
                    location[i] = value[i];
            }
        } else if (matches(line, "content-encoding")) {
            if (!matches(value, "identity")) return LEAFOS_EINVAL;
        } else if (matches(line, "content-length")) {
            if (response->mode != UNTIL_CLOSE || !parse_size(value, 10, &response->size))
                return LEAFOS_EINVAL;
            response->mode = LENGTH;
        } else if (matches(line, "transfer-encoding")) {
            if (response->mode != UNTIL_CLOSE || !matches(value, "chunked"))
                return LEAFOS_EINVAL;
            response->mode = CHUNKED;
        }
    }
    return LEAFOS_E2BIG;
}

// Compare the de-framed response with the closed file before publishing it.
static unsigned crc32_update(unsigned crc, const char *bytes, leafos_size_t size) {
    while (size--) {
        crc ^= (unsigned char)*bytes++;
        for (unsigned bit = 0; bit < 8; ++bit)
            crc = (crc >> 1) ^ ((0u - (crc & 1u)) & 0xedb88320u);
    }
    return crc;
}

static leafos_result_t verify_file(const char *path, leafos_size_t length) {
    leafos_result_t file = leafos_open(path, length, LEAFOS_O_RDONLY);
    if (file < 0) return file;
    leafos_stat_t info;
    leafos_result_t result = leafos_fstat(file, &info, sizeof(info));
    if (result >= 0 && (info.kind != LEAFOS_FILE_TYPE_REGULAR || info.size != saved))
        result = LEAFOS_EIO;
    unsigned crc = ~0u;
    leafos_u64 left = saved;
    while (result >= 0 && left) {
        leafos_result_t n = leafos_fd_read(file, output, sizeof(output));
        if (n <= 0 || (leafos_u64)n > left) {
            result = n < 0 ? n : LEAFOS_EIO;
            break;
        }
        crc = crc32_update(crc, output, n);
        left -= n;
    }
    leafos_result_t closed = leafos_close(file);
    if (result < 0) return result;
    return crc == body_crc ? closed : LEAFOS_EIO;
}

static leafos_result_t flush(leafos_u64 file) {
    if (!used) return 0;
    leafos_result_t result = write_all(file, output, used);
    if (!result) {
        saved += used;
        used = 0;
    }
    return result;
}

static leafos_result_t copy_body(leafos_u64 fd, leafos_u64 file, leafos_u64 left, int until_close) {
    while (until_close || left) {
        leafos_result_t result = fill(fd);
        if (result < 0) return result;
        if (!result) return until_close ? 0 : LEAFOS_EPIPE;
        leafos_size_t n = end - pos;
        if (!until_close && n > left) n = left;
        if (n > sizeof(output) - used) n = sizeof(output) - used;
        if (!until_close) left -= n;
        body_crc = crc32_update(body_crc, input + pos, n);
        while (n--) output[used++] = input[pos++];
        if (used == sizeof(output) && (result = flush(file))) return result;
    }
    return 0;
}

static leafos_result_t body(leafos_u64 fd, leafos_u64 file, struct response response) {
    if (response.mode != CHUNKED)
        return copy_body(fd, file, response.size, response.mode == UNTIL_CLOSE);
    for (;;) {
        leafos_result_t result = read_line(fd);
        if (result) return result;
        leafos_u64 size;
        if (!parse_size(line, 16, &size)) return LEAFOS_EINVAL;
        if (!size) {
            // A zero chunk is followed by optional trailers and a blank line.
            for (unsigned i = 0; i < 128; ++i) {
                result = read_line(fd);
                if (result || !line[0]) return result;
            }
            return LEAFOS_E2BIG;
        }
        result = copy_body(fd, file, size, 0);
        if (result) return result;
        result = read_line(fd);
        if (result) return result;
        if (line[0]) return LEAFOS_EINVAL;
    }
}

// Both paths live on ext2, so the final rename can replace the file atomically.
static leafos_result_t download(leafos_u64 fd, const char *path, struct response response) {
    leafos_result_t result;
    char temp[] = "/var/tmp/.fetch-0000000000000000";
    leafos_size_t length = string_length(path), prefix = sizeof(temp) - 1 - 16;
    if (!length || path[length - 1] == '/') return LEAFOS_EINVAL;
    if (length > LEAFOS_MAX_SYSCALL_PATH) return LEAFOS_E2BIG;
    leafos_u64 random;
    result = leafos_getrandom(&random, sizeof(random), 0);
    if (result < 0) return result;
    for (unsigned i = 0; i < 16; ++i) {
        temp[prefix++] = "0123456789abcdef"[random & 15];
        random >>= 4;
    }
    temp[prefix] = 0;
    leafos_stat_t info;
    result = leafos_stat(temp, prefix, &info, sizeof(info));
    if (result != LEAFOS_ENOENT) return result ? result : LEAFOS_EEXIST;
    leafos_result_t file = leafos_open(temp, prefix, LEAFOS_O_CREAT | LEAFOS_O_WRONLY);
    if (file < 0) return file;
    saved = used = 0;
    body_crc = ~0u;
    result = body(fd, file, response);
    if (!result) result = flush(file);
    leafos_result_t closed = leafos_close(file);
    if (!result) result = closed;
    if (!result && response.mode == LENGTH && saved != response.size) result = LEAFOS_EPIPE;
    if (!result) result = verify_file(temp, prefix);
    if (!result) result = leafos_rename(temp, prefix, path, length);
    if (result) leafos_remove(temp, prefix, LEAFOS_FILE_TYPE_REGULAR);
    return result;
}

// Merge a URI reference into the current URL. The next request validates
// the scheme, host, port and request target again before opening a socket.
static int redirect_url(const char *path) {
    if (!*location || *location == '#') return 0;
    const char *p = location;
    while (*p && *p != ':' && *p != '/' && *p != '?' && *p != '#') ++p;
    leafos_size_t keep = path - url;
    if (*p == ':') keep = 0;
    else if (location[0] == '/' && location[1] == '/') keep = 5; // "http:"
    else if (*location != '/') {
        while (url[keep] && url[keep] != '?' && url[keep] != '#') ++keep;
        if (*location != '?') {
            while (keep > (leafos_size_t)(path - url) && url[keep - 1] != '/') --keep;
            if (keep == (leafos_size_t)(path - url)) {
                if (keep + 1 >= sizeof(url)) return 0;
                url[keep++] = '/';
            }
        }
    }
    leafos_size_t n = string_length(location);
    if (keep + n >= sizeof(url)) return 0;
    for (leafos_size_t i = 0; i <= n; ++i) url[keep + i] = location[i];
    return 1;
}

// Remove literal dot segments without rewriting the query or encoded bytes.
static void normalize_path(char *path) {
    char *out = path, *p = path;
    while (*p == '/') {
        char *segment = p++;
        while (*p && *p != '/' && *p != '?' && *p != '#') ++p;
        if ((p - segment == 2 && segment[1] == '.') ||
            (p - segment == 3 && segment[1] == '.' && segment[2] == '.')) {
            if (p - segment == 3)
                while (out > path && *--out != '/') {}
            if (*p != '/') *out++ = '/';
        } else {
            while (segment < p) *out++ = *segment++;
        }
    }
    while ((*out++ = *p++)) {}
}

static const char usage[] = "usage: fetch http://host[:port][/path] [-o file]";

// Return -1 to continue with the next URL, otherwise the app exit code.
static int request(const char *file, unsigned redirects) {
    pos = end = 0;

    const char *cursor = url;
    for (const char *scheme = "http://"; *scheme; ++scheme)
        if (lower(*cursor++) != *scheme) return fail("fetch: only http:// URLs are supported", 0);
    const char *host = cursor;
    while (*cursor && *cursor != ':' && *cursor != '/' && *cursor != '?' && *cursor != '#')
        ++cursor;
    leafos_size_t host_len = cursor - host;
    if (!host_len) return fail(usage, 0);
    unsigned port = 80;
    if (*cursor == ':') {
        ++cursor;
        if (!decimal(&cursor, 65535, &port) || !port) return fail(usage, 0);
    }
    if (*cursor && *cursor != '/' && *cursor != '?' && *cursor != '#') return fail(usage, 0);
    const char *path = cursor;
    if (redirects) normalize_path(url + (cursor - url));
    while (*cursor && *cursor != '#') {
        if ((unsigned char)*cursor <= 32 || *cursor == 127) return fail(usage, 0);
        ++cursor;
    }

    leafos_result_t ip = leafos_resolve(host, host_len);
    if (ip < 0) return fail("fetch: host", ip);
    leafos_result_t fd = tcp_socket();
    if (fd < 0) return fail("socket", fd);
    leafos_result_t result = leafos_connect(fd, ip, port);
    if (!result) result = text(fd, *path == '/' ? "GET " : "GET /");
    if (!result) result = write_all(fd, path, cursor - path);
    if (!result) result = text(fd, file ? " HTTP/1.1\r\nHost: " : " HTTP/1.0\r\nHost: ");
    if (!result) result = write_all(fd, host, path - host);
    if (!result && file) result = text(fd, "\r\nAccept-Encoding: identity");
    if (!result) result = text(fd, "\r\nConnection: close\r\n\r\n");
    struct response response = {UNTIL_CLOSE, 0};
    if (!result) result = headers(fd, file ? &response : NULL);
    if (!result && file) result = download(fd, file, response);
    else if (!result) {
        result = text(1, line);
        if (!result) result = text(1, "\r\n");
        if (!result) result = write_all(1, input + pos, end - pos);
        if (!result) result = receive_stream(fd);
    }
    leafos_close(fd);
    if (result == 301 || result == 302) {
        if (redirects >= MAX_REDIRECTS) return fail("fetch: too many redirects", 0);
        if (!redirect_url(path)) return fail("fetch: invalid redirect location", 0);
        return -1;
    }
    if (result == LEAFOS_EPIPE) return fail("fetch: connection closed before transfer completed", 0);
    if (result == LEAFOS_EINVAL) return fail("fetch: invalid HTTP response or output path", 0);
    if (result < 0) return fail("fetch", result);
    if (result > 0) {
        text(2, "fetch: HTTP ");
        char code[] = {'0' + result / 100, '0' + result / 10 % 10, '0' + result % 10, '\n'};
        write_all(2, code, sizeof(code));
        return 1;
    }
    if (file) {
        number(saved); text(1, " bytes saved to "); text(1, file); text(1, "\n");
    }
    return 0;
}

int main(int argc, char **argv) {
    const char *source, *file = NULL;
    if (argc == 2) source = argv[1];
    else if (argc == 4 && equal(argv[2], "-o")) { source = argv[1]; file = argv[3]; }
    else if (argc == 4 && equal(argv[1], "-o")) { source = argv[3]; file = argv[2]; }
    else return fail(usage, 0);
    char destination[LEAFOS_MAX_SYSCALL_PATH + 1] = "/home/user/Downloads/";
    if (file) {
        leafos_size_t length = 0;
        while (file[length] && file[length] != '/') ++length;
        if (!file[length]) {
            if (!length || equal(file, ".") || equal(file, "..")) return fail(usage, 0);
            leafos_size_t start = string_length(destination);
            if (start + length >= sizeof(destination)) return fail("fetch", LEAFOS_E2BIG);
            for (leafos_size_t i = 0; i <= length; ++i) destination[start + i] = file[i];
            file = destination;
        }
    }
    leafos_size_t n = string_length(source);
    if (n >= sizeof(url)) return fail("fetch", LEAFOS_E2BIG);
    for (leafos_size_t i = 0; i <= n; ++i) url[i] = source[i];
    for (unsigned redirects = 0; ; ++redirects) {
        int status = request(file, redirects);
        if (status >= 0) return status;
    }
}
