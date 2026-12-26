# LeafOS Roadmap & Checklist

## Phase 1–4: Foundations (Completed)

* \[x\] Clamp `sys_fd_read` & `sys_fd_write` buffer sizes (`length = (frame.rdx as usize).min(MAX_SYSCALL_BUFFER)`).
* \[x\] Expand `SYS_OPEN` flags (`LEAFOS_O_WRONLY`, `LEAFOS_O_RDWR`, `LEAFOS_O_CREAT`, `LEAFOS_O_TRUNC`).
* \[x\] Increase `LEAFOS_MAX_FDS` (64–128 per task).
* \[x\] Verify `SYS_PIPE` ABI consistency.
* \[x\] `SYS_STAT` & `SYS_FSTAT` (size and regular file vs. directory).
* \[x\] `SYS_CHDIR` & `SYS_GETCWD` with relative path resolution.
* \[x\] `SYS_RENAME` for atomic moves on ext2.
* \[x\] `SYS_SYNC` / `SYS_FSYNC` for dirty ext2 block flushing.
* \[x\] Environment variables (`envp` / `SYS_GETENV` / `SYS_SETENV`).
* \[x\] Wall-clock time (`SYS_CLOCK_GETTIME` / `SYS_GETTIMEOFDAY` via x86_64 CMOS RTC).
* \[x\] Per-task privilege / capability model.
* \[x\] Lock down `SYS_SHUTDOWN` (root / `CAP_SYS_BOOT`).
* \[x\] Restrict `SYS_KILL` to self, children, or privileged tasks.
* \[x\] Scope `SYS_TASK_LIST` & `SYS_SYSINFO`.
* \[x\] Harden `SYS_MEMORY_LIMIT` (monotonic lowering only).
* \[x\] Enforce W^X in `SYS_MMAP` & add `SYS_MPROTECT`.
* \[x\] `SYS_GETRANDOM` hardware entropy (`RDRAND`/`RDSEED`).
* \[x\] File permissions (`SYS_CHMOD` / `SYS_UMASK`).
* \[x\] Path canonicalization hardening (`..` cannot escape `/`).
* \[x\] Kernel stack guard pages.
* \[x\] Protect kernel tasks from `SYS_KILL`.
* \[x\] POSIX libc wrapper layer (`stdio.h`, `stdlib.h`, `unistd.h`, `string.h`, `fcntl.h`, `sys/stat.h`) and compiler port.

## Phase 5: Hardware, Boot & Core Drivers

* \[x\] Save state on shutdown + shutdown screen (`src/kernel/src/lib.rs`, `src/kernel/src/gui/shutdown.rs`).
* \[x\] Move wallpaper generation out of compositor (`src/kernel/src/gui/wallpaper_manager.rs`).
* \[x\] Dynamic kernel allocation / higher-half mapping in `boot_main.c` (reserve `0x9000` for SMP trampoline).
* \[x\] USB/xHCI + GPT partition driver for mounting `LEAFOS-EXT2`.
* \[x\] Battery driver.
* \[x\] Terminal ANSI escape sequences (colors, cursor movement, erase).
* \[ \] Add `EFI_ALLOCATE_MAX_ADDRESS` (`MaxAddr = 0xFFFFFFFFULL`) or verify `KernelPhysBase` stays below 512 GiB physical map.
* \[ \] Enable `EferFlags::NO_EXECUTE_ENABLE` on secondary CPUs (APs) in `src/kernel/src/arch/smp.rs`.
* \[ \] Name tasks (especially kernel tasks).
* \[ \] Misc drivers.
* \[ \] Move `build-ls-app.ps1` into `tools\` and wire into `build-release.ps1`.
* \[ \] Fix shutdown hang on saving changes to disk (reproduce and resolve).

## Phase 6: Input, Desktop & Core App Polish

* \[ \] Touchpad & mouse stability (fix ELAN touchpad feel/scrolling; tap-to-click / two-finger or right-edge scroll).
* \[ \] **Buggy** — Text selection intermittently resets mid-drag on the ELAN touchpad. Preserve the original selection anchor until release. Verify long drags across lines in both editors and the shell on hardware. Mouse selection works.
* \[x] Lock shortcut.
* \[x\] Boot into lockscreen (fix auto-login/desktop bypass; keep `Ctrl+C` out of unlock paths).
* \[x\] Require first-boot password setup and persist a salted Argon2id record on ext2.
* \[ \] Verify password replacement stays atomic across a power loss and measure login on the 7020U.
* \[x\] Compositor-backed copy/paste (UTF-8 text + MIME tag, size cap, `Ctrl+C`/`Ctrl+V` in GUI, `Ctrl+Shift+C`/`V` in shell without breaking `SIGINT`).
* \[ \] Desktop & dock: add app shortcuts to desktop/dock; show unpinned apps in dock.
* \[ \] App icons & per-app `help` messages.
* \[ \] First-time setup, settings persistence, and multilingual "hey there" on first boot.
* \[ \] Volume control & faster charger plug-in icon updates.
* \[ \] `edit` app: handle resize layout cleanly, raise/remove line/size limits, improve UI, support antialiased font.
* \[ \] Per-app font selection.
* \[ \] File metadata (creation/modified fields where VFS/ext2 supports it; document RTC dependency).
[] ipconfig is typoed as ifconfig
[] lockscreen should be the most power efficient state

## Phase 7: Networking Stack & Memory Hygiene

* \[ \] RTL8168 (rev 15, XID 541) DHCP startup investigation & tuning (compare direct router vs. shared Wi-Fi PC).
* \[ \] Replace `smoltcp` with LeafOS TCP/IP stack behind `NetworkStack` (keep `NetDevice` and detached network service decoupled).
* \[ \] Memory usage & leak audit:
  * \[ \] Cap/trim page, ext2, and USB read caches with LRU/pressure eviction.
  * \[ \] Verify compositor surface teardown on normal close and `SIGINT` (exit `137`).
  * \[ \] Audit allocator fragmentation/high-water marks (`Heap mapped`) and TLS/staging buffer reuse.

## Phase 8: Userland Media Pipeline (`view.app`, `fetch.app`, `play.app`)

### Architecture & Stills (`view.app`)

* \[ \] Keep all image/video codecs in userland `no_std` Rust (present via `SYS_SURFACE_PRESENT`; no ring-0 codec syscalls).
* \[ \] Baseline (`SOF0`) & progressive (`SOF2`) JPEG + BMP decoding up to 25 MP, 16,384 px/axis, 64 MiB encoded, with clean reclamation on close.
* \[ \] Keep `--fast` / scaled decode opt-in for video/resize previews rather than sacrificing default still sharpness.
* \[ \] Custom wallpaper support with preset fallback.
* \[ \] `image-bench` / `--bench` phase timing for repeatable hardware checks.
* \[ \] Optional codecs: evaluate QOI for fast local/UI assets; defer PNG/VP8 unless needed.

### Downloads (`fetch.app`)

* \[ \] Plain `http://` and `https://` support (userland TLS; no ring-0 TLS/X.509).
* \[ \] Stage to temp file with size + CRC32 verification before atomic rename; preserve existing destination on failure.
* \[ \] Resume via `<dest>.part` + `<dest>.meta` (URL, strong ETag, `Last-Modified`, expected size, saved offset, running CRC32).
* \[ \] Verify `.part` prefix against running CRC32, overwrite unverified tail bytes, require exact strong ETag match, reject weak `W/"..."` ETags, disable `Last-Modified`-only resume, and restart from 0 on HTTP 200 or range/validator mismatch.
* \[ \] Remove `.part` and `.meta` on `ENOSPC` / `I/O` errors (predictable cleanup on disconnect/interrupt).
* \[ \] Shell hygiene: suppress raw binary/redirect bodies; add throttled progress bar and concise status/error output.

### Video Playback (`play.app`) & Stress Gates

* \[ \] Baseline MJPEG playback at 20 FPS up to 640×360.
* \[ \] One reusable `RGBX` surface and decoder scratch buffer.
* \[ \] 64 KiB read-ahead ring with `CLOCK_MONOTONIC` pacing and late-frame skipping.
* \[ \] Skip corrupt/unsupported frames without updating the compositor.
* \[ \] Clean exit on EOF, window close, `Ctrl+C`, `Q`, or `Esc`.
* \[ \] Stress test: truncated JPEG, bad `FF D9`, `SOF2`, oversized (>640×360) frames, dense/heavy 20 FPS clip, >64 KiB and wrap-around frames.
* \[ \] Teardown & `mem` soak: repeated EOF/`Q`/`Esc`/close/`Ctrl+C` exits with flat `Heap mapped` and task counts.
* \[ \] Integration check: `fetch` → `view` → `play` flow with interrupted-download resume + cleanup.
* \[ \] Follow-on: audio playback/sync via `SYS_AUDIO_WRITE` and merging/renaming audio player with `play.app` (or `audio.app`).

## Phase 9: Post-Media UX & Future App Model

* \[ \] Notifications system.
* \[ \] Minimal auto-hiding HUD and error cards for `view` and `play`.
* \[ \] Deferred: evaluate shared userland plugin/extension format (`.add`-style modules) and shell scripts only after media pipeline & core apps are solid.
