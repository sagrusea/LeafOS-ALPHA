
Phase 1: Critical Fixes to Existing Syscalls

[ ] Clamp sys_fd_read & sys_fd_write buffer sizes: Change if frame.rdx > MAX_SYSCALL_BUFFER from returning SYS_ERR_EINVAL to clamping let length = (frame.rdx as usize).min(MAX_SYSCALL_BUFFER); so standard fread/fwrite calls larger than 4 KB work properly.
[x] Expand SYS_OPEN flags: Add support for LEAFOS_O_WRONLY, LEAFOS_O_RDWR, LEAFOS_O_CREAT, and LEAFOS_O_TRUNC in sys_open and leafos.h (currently only O_RDONLY is allowed).
[ ] Increase LEAFOS_MAX_FDS: Raise the per-task file descriptor limit from 16 to at least 64 or 128 so compilers parsing nested #include headers don't hit LEAFOS_EMFILE.
[ ] Verify SYS_PIPE ABI consistency: Ensure leafos_pipe in userland properly unpacks the two 32-bit FDs from RAX (or have sys_pipe write them directly to the rdi/rsi user pointers it already validates).

Phase 2: Core Syscalls Needed for Self-Hosting (Compiler Support)

[ ] SYS_STAT & SYS_FSTAT: Return file metadata (at least file size and type: regular file vs. directory) by path and by open file descriptor.
[ ] SYS_CHDIR & SYS_GETCWD: Store a per-task current working directory in the scheduler, resolve relative paths against it in copy_user_path, and expose syscalls to read/change it.
[ ] SYS_RENAME: Allow atomic renaming/moving of files on ext2 (used by compilers and linkers when replacing output binaries).
[ ] SYS_SYNC / SYS_FSYNC: Flush dirty ext2 blocks to disk so compiled binaries persist cleanly across reboots.
[ ] Environment variables (envp): Extend SYS_SPAWN_WITH_ARGUMENTS (or add SYS_GETENV/SYS_SETENV support) so build tools can pass PATH, TMPDIR, and CPATH to compiler stages.
[ ] Wall-clock time (SYS_CLOCK_GETTIME / SYS_GETTIMEOFDAY): Read the x86_64 CMOS RTC so make timestamps and compiler __DATE__/__TIME__ macros work.

Phase 3: Security Hardening (Before Enabling Networking)

[ ] Per-task privilege / capability model: Add a uid or capability bitmask to every task so unprivileged processes cannot call privileged syscalls.
[ ] Lock down SYS_SHUTDOWN: Require root (uid == 0) or a CAP_SYS_BOOT capability before allowing ACPI S5 shutdown.
[ ] Restrict SYS_KILL: Prevent arbitrary tasks from killing unrelated processes; restrict termination to self, child tasks, or privileged tasks.
[ ] Scope SYS_TASK_LIST & SYS_SYSINFO: Hide other users'/privileged processes and kernel heap telemetry from unprivileged tasks.
[ ] Harden SYS_MEMORY_LIMIT: Ensure a task can only lower its own memory limit, never raise it above the limit granted by its parent/kernel.
[ ] Enforce W^X in SYS_MMAP & add SYS_MPROTECT: Reject mappings that request both PROT_WRITE and PROT_EXEC simultaneously, and add mprotect so loaders can mark code pages read-only after relocation.
[ ] SYS_GETRANDOM: Expose hardware entropy (RDRAND/RDSEED) for stack canaries (-fstack-protector), ASLR, and secure temporary filenames (mkstemp).
[ ] File permissions (SYS_CHMOD / SYS_UMASK): Enforce read/write/execute permission checks on ext2 inodes so unprivileged processes cannot overwrite /bin or kernel files.
[ ] Path canonicalization hardening: Ensure .. resolution in copy_user_path cannot traverse above / when relative paths and chdir are introduced.
[ ] Kernel stack guard pages: Verify guard pages protect against stack overflow from 4 KB stack buffers (sys_fd_read/sys_fd_write) during deep filesystem/scheduler call chains.

Phase 4: Userland C Runtime (libc Shim)

[ ] POSIX libc wrapper layer: Wrap leafos.h functions into standard C headers (stdio.h, stdlib.h, unistd.h, string.h, fcntl.h, sys/stat.h) so an off-the-shelf compiler like TinyCC (TCC) can compile directly on LeafOS.

[ ] make sd save etc... and a shutting down screen or smth like that

[ ] MOVE WALLPAPER GEN AND OTHER FUNCTIONS TO A SEPARATE FILE from compositor to another one!!