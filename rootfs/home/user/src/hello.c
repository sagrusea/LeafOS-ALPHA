#include <stdio.h>
#include <stdint.h>
#include <stddef.h>

typedef struct {
    uint64_t a;
    uint32_t b;
    uint16_t c;
    uint8_t  d;
} SmallPacked;

typedef struct {
    uint64_t x[4];
    double   scale;
    int32_t  tag;
} LargeBlob;

static uint64_t g_bss_zeros[128];              /* .bss zero-init check */
static int g_data_init = 12345;                 /* .data init check */
static int g_static_calls = 0;

static int add_fn(int a, int b) {
    g_static_calls++;
    return a + b;
}

static int sub_fn(int a, int b) {
    g_static_calls++;
    return a - b;
}

typedef int (*binop_fn)(int, int);

typedef struct {
    const char *name;
    binop_fn fn;
} OpEntry;

static SmallPacked make_packed(uint64_t seed) {
    SmallPacked s;
    s.a = seed * 3u + 1u;
    s.b = (uint32_t)(seed & 0xFFFFFFFFu);
    s.c = (uint16_t)((seed >> 8) & 0xFFFFu);
    s.d = (uint8_t)(seed & 0xFFu);
    return s;
}

static uint64_t sum_large(LargeBlob blob, int extra) {
    uint64_t acc = (uint64_t)(int64_t)extra;
    for (int i = 0; i < 4; i++) {
        acc += blob.x[i];
    }
    acc += (uint64_t)blob.scale;
    acc += (uint64_t)(int64_t)blob.tag;
    return acc;
}

static int test_bss_and_statics(void) {
    for (size_t i = 0; i < sizeof(g_bss_zeros) / sizeof(g_bss_zeros[0]); i++) {
        if (g_bss_zeros[i] != 0) {
            printf("FAIL: .bss non-zero at %zu\n", i);
            return 1;
        }
    }
    if (g_data_init != 12345) {
        printf("FAIL: .data bad value %d\n", g_data_init);
        return 1;
    }

    static int counter = 10;
    counter += 5;
    if (counter != 15) {
        printf("FAIL: static local %d\n", counter);
        return 1;
    }
    return 0;
}

static int test_structs_and_abi(void) {
    SmallPacked p = make_packed(7);
    if (p.a != 22 || p.b != 7 || p.d != 7) {
        printf("FAIL: SmallPacked mismatch\n");
        return 1;
    }

    LargeBlob b = { {10, 20, 30, 40}, 2.5, -5 };
    uint64_t s = sum_large(b, 3);
    if (s != 100 + 2 + (uint64_t)(int64_t)-5 + 3) {
        /* Note: if your libc lacks float printf, avoid %f here */
        printf("FAIL: LargeBlob sum=%llu\n", (unsigned long long)s);
        return 1;
    }
    return 0;
}

static int test_fn_pointers(void) {
    OpEntry ops[2] = {
        { "add", add_fn },
        { "sub", sub_fn }
    };

    int r1 = ops[0].fn(20, 8);
    int r2 = ops[1].fn(20, 8);
    if (r1 != 28 || r2 != 12 || g_static_calls != 2) {
        printf("FAIL: fn ptrs r1=%d r2=%d calls=%d\n", r1, r2, g_static_calls);
        return 1;
    }
    return 0;
}

static int test_variadics_alignment(void) {
    const char *msg = "align-ok";
    int n = printf("  variadic: %s | %d | %llu | %p\n",
                   msg, -42, 9000000001ULL, (void *)msg);
    if (n <= 0) {
        printf("FAIL: printf returned %d\n", n);
        return 1;
    }
    return 0;
}

int main(int argc, char **argv) {
    printf("abi_probe: argc=%d", argc);
    if (argc > 1 && argv && argv[1]) {
        printf(" argv[1]=%s", argv[1]);
    }
    printf("\n");

    if (test_bss_and_statics() != 0) return 10;
    if (test_structs_and_abi() != 0) return 11;
    if (test_fn_pointers() != 0) return 12;
    if (test_variadics_alignment() != 0) return 13;

    /* Mutate .bss/.data so re-running a cached/reloaded image is obvious */
    g_bss_zeros[0] = 0xDEADBEEFULL;
    g_data_init++;

    printf("abi_probe: ALL PASS\n");
    return 42;
}
