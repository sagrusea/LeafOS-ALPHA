Phase 1: Critical Fixes to Existing Syscalls

[x] Clamp sys_fd_read & sys_fd_write buffer sizes: Change if frame.rdx > MAX_SYSCALL_BUFFER from returning SYS_ERR_EINVAL to clamping let length = (frame.rdx as usize).min(MAX_SYSCALL_BUFFER); so standard fread/fwrite calls larger than 4 KB work properly.
[x] Expand SYS_OPEN flags: Add support for LEAFOS_O_WRONLY, LEAFOS_O_RDWR, LEAFOS_O_CREAT, and LEAFOS_O_TRUNC in sys_open and leafos.h (currently only O_RDONLY is allowed).
[x] Increase LEAFOS_MAX_FDS: Raise the per-task file descriptor limit from 16 to at least 64 or 128 so compilers parsing nested #include headers don't hit LEAFOS_EMFILE.
[x] Verify SYS_PIPE ABI consistency: Ensure leafos_pipe in userland properly unpacks the two 32-bit FDs from RAX (or have sys_pipe write them directly to the rdi/rsi user pointers it already validates).

Phase 2: Core Syscalls Needed for Self-Hosting (Compiler Support)

[x] SYS_STAT & SYS_FSTAT: Return file metadata (at least file size and type: regular file vs. directory) by path and by open file descriptor.
[x] SYS_CHDIR & SYS_GETCWD: Store a per-task current working directory in the scheduler, resolve relative paths against it in copy_user_path, and expose syscalls to read/change it.
[x] SYS_RENAME: Allow atomic renaming/moving of files on ext2 (used by compilers and linkers when replacing output binaries).
[x] SYS_SYNC / SYS_FSYNC: Flush dirty ext2 blocks to disk so compiled binaries persist cleanly across reboots.
[x] Environment variables (envp): Extend SYS_SPAWN_WITH_ARGUMENTS (or add SYS_GETENV/SYS_SETENV support) so build tools can pass PATH, TMPDIR, and CPATH to compiler stages.
[x] Wall-clock time (SYS_CLOCK_GETTIME / SYS_GETTIMEOFDAY): Read the x86_64 CMOS RTC so make timestamps and compiler __DATE__/__TIME__ macros work.

Phase 3: Security Hardening (Before Enabling Networking)

[x] Per-task privilege / capability model: Add a uid or capability bitmask to every task so unprivileged processes cannot call privileged syscalls.
[x] Lock down SYS_SHUTDOWN: Require root (uid == 0) or a CAP_SYS_BOOT capability before allowing ACPI S5 shutdown.
[x] Restrict SYS_KILL: Prevent arbitrary tasks from killing unrelated processes; restrict termination to self, child tasks, or privileged tasks.
[x] Scope SYS_TASK_LIST & SYS_SYSINFO: Hide other users'/privileged processes and kernel heap telemetry from unprivileged tasks.
[x] Harden SYS_MEMORY_LIMIT: Ensure a task can only lower its own memory limit, never raise it above the limit granted by its parent/kernel.
[x] Enforce W^X in SYS_MMAP & add SYS_MPROTECT: Reject mappings that request both PROT_WRITE and PROT_EXEC simultaneously, and add mprotect so loaders can mark code pages read-only after relocation.
[x] SYS_GETRANDOM: Expose hardware entropy (RDRAND/RDSEED) for stack canaries (-fstack-protector), ASLR, and secure temporary filenames (mkstemp).
[x] File permissions (SYS_CHMOD / SYS_UMASK): Enforce read/write/execute permission checks on ext2 inodes so unprivileged processes cannot overwrite /bin or kernel files.
[x] Path canonicalization hardening: Ensure .. resolution in copy_user_path cannot traverse above / when relative paths and chdir are introduced.
[x] Kernel stack guard pages: Verify guard pages protect against stack overflow from 4 KB stack buffers (sys_fd_read/sys_fd_write) during deep filesystem/scheduler call chains.
[x] Protect kernel tasks from SYS_KILL: Reject terminating non-user kernel threads (!target.is_user) with EPERM even when called by root.

Phase 4: Userland C Runtime (libc Shim)

[x] POSIX libc wrapper layer: Wrap leafos.h functions into standard C headers (stdio.h, stdlib.h, unistd.h, string.h, fcntl.h, sys/stat.h) so an off-the-shelf compiler like TinyCC (TCC) can compile directly on LeafOS.

Phase 5: Hardware Compatibility, Polish & Build Cleanup

[x] make sd save etc... and a shutting down screen or smth like that (implemented in src/kernel/src/lib.rs & src/kernel/src/gui/shutdown.rs)
[x] MOVE WALLPAPER GEN AND OTHER FUNCTIONS TO A SEPARATE FILE from compositor to another one!! (moved to src/kernel/src/gui/wallpaper_manager.rs)
[x] Dynamic kernel allocation / higher-half mapping in boot_main.c: Replace the hardcoded AllocateAddress at 0x200000 with AllocateAnyPages + virtual mapping (and reserve 0x9000 for the SMP trampoline) so the kernel boots reliably on real UEFI PCs where 0x200000 is occupied by firmware.
[x] Add USB/xHCI + GPT partition driver so ext2 can be mounted from the LEAFOS-EXT2 partition on a single USB drive (currently only raw ATA primary slave at LBA 0 is supported in src/kernel/src/drivers/ata.rs and src/kernel/src/fs/ext2.rs).
[ ] Move build-ls-app.ps1 from the repo root into tools\ (it expects $PSScriptRoot to be tools\ via Split-Path -Parent $PSScriptRoot) and include it in build-release.ps1.
[] ability to add app shortcuts to the desktop and eventually even to the dock
[] first time setup, settings and with that saving settings
[] first boot show hey there in diffrent languages
[] images and videos
[x] port a compiler
[] start up screen
[] make tasks mainly kernel tasks have a name
[] add EFI_ALLOCATE_MAX_ADDRESS (MaxAddr = 0xFFFFFFFFULL) or verify KernelPhysBase stays below the 512 GiB physical map
[] Remember to also enable EferFlags::NO_EXECUTE_ENABLE on secondary CPUs (APs) in src/kernel/src/arch/smp.rs if your AP trampoline doesn't already copy IA32_EFER from the BSP—otherwise when CPU 1 and CPU 2 come online and touch 0xFFFF8000xxxxxxxx or W^X user pages, they will hit the same NXE == 0 reserved-bit #PF!
[] make the touchpad and mouse feel better and less buggy
[] • Tap-to-click / scroll: Map two-finger vertical movement (or right-edge drag) to scroll wheel events if your driver reads multi-contact or wheel bytes.
[x] battery
[] and other misc drivers
[x] lock shortcut
[] can you fix the elan touchpad it still feels really bad, try to look how linux does it and copy it so its better
[] boot to a lockscree!
[] make apps be able to have their own icons
[] make the dock show unpinned apps too
[] when plugging in a charger it takes quite a while for it to show in the icon
[x] terminal supports ANSI escape sequences (colors, cursor movement, and erase commands)
[] make edit app use the new land when resizing, increase limit(preferably infinite), make the design better and ideally make it use the antialised font
[] make apps be able to choose font
[] volume control
[] shut down sometimes hangs on saving changes to disk, dont know how to reproduce

Phase 7
[] notifications
[] Test and improve RTL8168 (rev 15, XID 541) DHCP startup. Compare Ethernet directly to the router with Ethernet through a PC sharing Wi-Fi on cold boot and cable reconnect. Measure link, first RX, Offer and lease times against "ip dhcp" on a stable link. Observed ~11.5 s after link vs 330 ms on an established link. Check when the PC starts forwarding before tuning retries.
[] Replace smoltcp with LeafOS's own TCP/IP stack behind the NetworkStack interface. Keep NetDevice and the detached network service independent of the stack implementation.
