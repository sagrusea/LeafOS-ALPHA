#ifndef _LEAFOS_ERRNO_H
#define _LEAFOS_ERRNO_H

extern int errno;

#define EPERM       1
#define ENOENT      2
#define EIO         5
#define E2BIG       7
#define EBADF       9
#define EAGAIN      11
#define EWOULDBLOCK EAGAIN
#define ENOMEM      12
#define EACCES      13
#define EFAULT      14
#define EEXIST      17
#define ENOTDIR     20
#define EISDIR      21
#define EINVAL      22
#define EMFILE      24
#define EPIPE       32
#define ERANGE      34
#define ENOSYS      38
#define ENOTEMPTY   39

#endif /* _LEAFOS_ERRNO_H */
