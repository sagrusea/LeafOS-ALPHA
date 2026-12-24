typedef void *jmp_buf[5];
#define setjmp(buf) __builtin_setjmp(buf)
#define longjmp(buf, value) __builtin_longjmp(buf, 1)
