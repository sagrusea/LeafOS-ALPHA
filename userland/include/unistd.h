#ifndef _LEAFOS_UNISTD_H
#define _LEAFOS_UNISTD_H

#include <sys/types.h>
#include "leafos.h"

#ifndef NULL
#define NULL ((void *)0)
#endif

#define STDIN_FILENO  LEAFOS_STDIN
#define STDOUT_FILENO LEAFOS_STDOUT
#define STDERR_FILENO LEAFOS_STDERR

#ifndef SEEK_SET
#define SEEK_SET LEAFOS_SEEK_SET
#define SEEK_CUR LEAFOS_SEEK_CUR
#define SEEK_END LEAFOS_SEEK_END
#endif

#define F_OK 0
#define X_OK 1
#define W_OK 2
#define R_OK 4

ssize_t read(int fd, void *buf, size_t count);
ssize_t write(int fd, const void *buf, size_t count);
int close(int fd);
off_t lseek(int fd, off_t offset, int whence);
int dup2(int oldfd, int newfd);
int pipe(int fds[2]);
int chdir(const char *path);
char *getcwd(char *buf, size_t size);
int unlink(const char *path);
int rmdir(const char *path);
int access(const char *path, int mode);
int isatty(int fd);
int fsync(int fd);
void sync(void);
unsigned int sleep(unsigned int seconds);
void _exit(int status) __attribute__((noreturn));
int getpagesize(void);

#endif /* _LEAFOS_UNISTD_H */
