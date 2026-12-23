#ifndef _LEAFOS_FCNTL_H
#define _LEAFOS_FCNTL_H

#include <sys/types.h>
#include "leafos.h"

#define O_RDONLY    LEAFOS_O_RDONLY
#define O_WRONLY    LEAFOS_O_WRONLY
#define O_RDWR      LEAFOS_O_RDWR
#define O_ACCMODE   3

#define O_CREAT     LEAFOS_O_CREAT
#define O_EXCL      0x80
#define O_TRUNC     LEAFOS_O_TRUNC
#define O_APPEND    0x400
#define O_CLOEXEC   0x80000
#define O_BINARY    0

#define F_DUPFD     0
#define F_GETFD     1
#define F_SETFD     2
#define F_GETFL     3
#define F_SETFL     4
#define FD_CLOEXEC  1

int open(const char *path, int flags, ...);
int creat(const char *path, mode_t mode);
int fcntl(int fd, int cmd, ...);

#endif /* _LEAFOS_FCNTL_H */
