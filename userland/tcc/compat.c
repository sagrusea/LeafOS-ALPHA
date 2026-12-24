/* Private support for TinyCC's lexer and predefined macros. */
#include <stdlib.h>
#include <time.h>
#include "leafos.h"

int parse_version(const char *text, const char *format, int *a, int *b, int *c) {
    (void)format;
    char *end;
    *a = strtol(text, &end, 10);
    *b = strtol(end + 1, &end, 10);
    *c = atoi(end + 1);
    return 3;
}

static long double scale(long double value, int base, int exponent) {
    long double factor = exponent < 0 ? 1.L / base : base;
    unsigned n = exponent < 0 ? 0u - exponent : exponent;
    while (n) {
        if (n & 1) value *= factor;
        n >>= 1;
        factor *= factor;
    }
    return value;
}

double ldexp(double value, int exponent) { return scale(value, 2, exponent); }

/* TinyCC passes the unsigned decimal token after handling hex and binary. */
long double strtold(const char *p, char **end) {
    long double value = 0;
    int exponent = 0, fraction = 0;
    while ((*p >= '0' && *p <= '9') || (*p == '.' && !fraction)) {
        if (*p == '.') fraction = 1;
        else {
            value = value * 10 + (*p - '0');
            exponent -= fraction;
        }
        p++;
    }
    if (*p == 'e' || *p == 'E') {
        int negative = *++p == '-';
        if (*p == '+' || negative) p++;
        int n = 0;
        while (*p >= '0' && *p <= '9') {
            if (n < 10000) n = 10 * n + (*p - '0');
            p++;
        }
        exponent += negative ? -n : n;
    }
    if (end) *end = (char *)p;
    return value ? scale(value, 10, exponent) : 0;
}

double strtod(const char *p, char **end) { return strtold(p, end); }
float strtof(const char *p, char **end) { return strtold(p, end); }

time_t time(time_t *out) {
    leafos_timeval_t tv = {0};
    leafos_gettimeofday(&tv, NULL);
    if (out) *out = tv.tv_sec;
    return tv.tv_sec;
}

static int leap(int y) { return !(y % 4) && (y % 100 || !(y % 400)); }

struct tm *localtime(const time_t *stamp) {
    static struct tm result;
    static const int months[] = {31,28,31,30,31,30,31,31,30,31,30,31};
    time_t days = *stamp / 86400;
    int y = 1970, m = 0;
    while (days >= 365 + leap(y)) {
        days -= 365 + leap(y);
        y++;
    }
    while (days >= months[m] + (m == 1 && leap(y))) {
        days -= months[m] + (m == 1 && leap(y));
        m++;
    }
    result = (struct tm){y - 1900, m, days + 1, *stamp / 3600 % 24,
                         *stamp / 60 % 60, *stamp % 60};
    return &result;
}
