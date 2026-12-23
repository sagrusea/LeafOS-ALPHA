#ifndef _LEAFOS_STDIO_H
#define _LEAFOS_STDIO_H

#include <stdarg.h>
#include <sys/types.h>
#include "leafos.h"

#ifndef NULL
#define NULL ((void *)0)
#endif

#define EOF          (-1)
#define BUFSIZ       1024
#define FILENAME_MAX LEAFOS_MAX_SYSCALL_PATH
#define FOPEN_MAX    LEAFOS_MAX_FDS

#ifndef SEEK_SET
#define SEEK_SET LEAFOS_SEEK_SET
#define SEEK_CUR LEAFOS_SEEK_CUR
#define SEEK_END LEAFOS_SEEK_END
#endif

typedef struct _leafos_file FILE;

extern FILE *stdin;
extern FILE *stdout;
extern FILE *stderr;

FILE *fopen(const char *path, const char *mode);
FILE *fdopen(int fd, const char *mode);
FILE *freopen(const char *path, const char *mode, FILE *stream);
int fclose(FILE *stream);
int fflush(FILE *stream);

size_t fread(void *ptr, size_t size, size_t nmemb, FILE *stream);
size_t fwrite(const void *ptr, size_t size, size_t nmemb, FILE *stream);

int fgetc(FILE *stream);
int getc(FILE *stream);
int getchar(void);
int ungetc(int c, FILE *stream);
char *fgets(char *s, int size, FILE *stream);

int fputc(int c, FILE *stream);
int putc(int c, FILE *stream);
int putchar(int c);
int fputs(const char *s, FILE *stream);
int puts(const char *s);

int fseek(FILE *stream, long offset, int whence);
long ftell(FILE *stream);
void rewind(FILE *stream);

int feof(FILE *stream);
int ferror(FILE *stream);
void clearerr(FILE *stream);
int fileno(FILE *stream);

int remove(const char *path);
int rename(const char *oldpath, const char *newpath);

int vprintf(const char *fmt, va_list ap);
int vfprintf(FILE *stream, const char *fmt, va_list ap);
int vsnprintf(char *buf, size_t size, const char *fmt, va_list ap);
int vsprintf(char *buf, const char *fmt, va_list ap);
int printf(const char *fmt, ...);
int fprintf(FILE *stream, const char *fmt, ...);
int snprintf(char *buf, size_t size, const char *fmt, ...);
int sprintf(char *buf, const char *fmt, ...);

void perror(const char *s);

#endif /* _LEAFOS_STDIO_H */
