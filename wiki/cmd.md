
set - settings
usage:
    set col <name|#RRGGBB>
    set res <width>:<height>
    set dns [IPv4|dhcp]
    settings
    settings dns [IPv4|dhcp]

Open Settings from the dock, the LeafOS menu, or the `settings` command.
Use Up and Down to switch categories and Page Up and Page Down to scroll.
In Network, type an IPv4 address and press Enter to apply it, or select
Use DHCP for automatic DNS. Escape clears the draft.

The Info shortcut opens Settings on the Info tab. In Display, select a
wallpaper or press 1 through 4 to apply a preset. For a custom background,
select a JPEG or BMP in File Explorer and choose Set wallpaper or press W.

File Explorer opens the selected item with Enter, a second click, or Open.
Text files use Text Editor, JPEG and BMP use View, WAV uses Player, and
MJPEG, AVI and WebM use Play. Select an executable .app and choose Launch
to start it. Apps > Default apps is reserved for future customization.

Color names: default, green, white, red, yellow, cyan.
Resolution is reported but cannot be changed after UEFI boot yet.
Use `set dns` to show the active resolver. Root can save an address on
ext2 or use `set dns dhcp` to follow the lease. The default and
fallback resolver is `1.1.1.1`.

### Image viewer

    view
    view /home/user/Downloads/photo.jpg
    view --fast /home/user/Downloads/photo.jpg
    view /home/user/Media/sample.bmp

`view` opens the included 640×360 color chart. Press Q or Escape to close.
The image keeps its aspect ratio when resized. The decoder accepts uncompressed
24/32-bit Windows BMP and 8-bit Huffman JPEG, either single-scan baseline
(SOF0) or progressive (SOF2). JPEG supports grayscale and YCbCr with 1×1,
2×1, 1×2 or 2×2 luma sampling. Progressive images appear after the final scan.
RGBX pixels use red, green, blue and an opaque fourth byte.

| Decoder limit | Viewer | Boot wallpaper |
|---|---:|---:|
| Encoded bytes | 64 MiB | 16 MiB |
| Width or height | 16,384 | 8,192 |
| Total pixels | 25,165,824 | 8,847,360 |
| Progressive coefficient storage | 96 MiB | 32 MiB |

Available RAM and disk space can impose lower limits. RGBX uses four bytes per
pixel. Progressive decoding also needs about three bytes per pixel for 4:2:0
or six for 4:4:4, including padding to whole blocks.

To load an image at boot, put an absolute ext2 path in `/etc/wallpaper.conf`.
A path alone falls back to Aurora Slate. To select a different fallback,
place the preset name first, as in this two-line file.

    Blue Hour
    /home/user/Media/colors.jpg

Preset-only files still work. Cycling the wallpaper in the launcher saves
the newly selected preset in place of the path.

The viewer reads and decodes files in user space, fits the pixels to the client
area and submits them with `surface_present`. For large JPEGs, it reconstructs
each 8×8 block at full, half, quarter or eighth resolution per axis. The
smallest resolution that covers the fitted image is used. This filters out
fine detail at thumbnail sizes. The entire scan is still validated. Growing
the window past the cached resolution decodes more detail from the original
bytes. Shrinking it reuses the cache. Wallpaper decoding stays full resolution.
The interactive app builder links the shared Rust decoder into `view.app`.

`--fast` lets the viewer use the next smaller JPEG resolution when it
can fill the window with about 12.5% upscaling or less. This can soften
fine detail. For example, a 3872×2592 JPEG in a 640×360 window decodes
to 484×324 instead of 968×648. Both modes show the same field of view.

    view --bench
    view --bench /home/user/Downloads/frame.jpg
    view --bench --fast /home/user/Downloads/photo.jpg

The benchmark first reports milliseconds spent opening and reading the file,
decoding it once, and preparing and submitting the first window surface.
The total starts inside the app and ends at the first successful submission.
It excludes launching the app, final desktop composition and display scanout.
A phase shorter than one 10 ms timer tick can read as zero. Reopening the
same file can be faster because ext2 caches up to 1 MiB of file data.

Next the shell reports mean microseconds per frame for two 32-frame batches.
The first includes decoding and copying into a 640×360 RGBX buffer. The
second also submits each frame to the compositor. Inputs of other sizes
include scaling. Each timed frame decodes the original bytes at the same
resolution used by the viewer. Both exclude file reads and do not wait for scanout.
The tick resolution is 10 ms, or about 0.31 ms per frame over a batch.
Use representative footage before choosing a frame rate. For host checks,
run these commands from the repository root.

    rustc --edition 2024 --test tests/image.rs -o build/view-tests.exe
    .\build\view-tests.exe
    rustc --edition 2024 -C opt-level=3 tools/bench-image.rs -o build/view-bench.exe
    .\build\view-bench.exe
    .\build\view-bench.exe rootfs/home/user/Downloads/photo.jpg --view
    .\build\view-bench.exe rootfs/home/user/Downloads/photo.jpg --view --fast

Pass a JPEG path alone for full-resolution host measurements. Add `--view`
to measure the 640×360 window, including fitting and the background.

### WebM, Motion JPEG and AVI playback

    play -gui
    play /home/user/Media/motion.mjpg
    play /home/user/Media/sample-mjpg.avi
    play /home/user/Media/BIg_buck.webm
    play --stats --exit /home/user/Media/BIg_buck.webm
    play --stats /home/user/Media/BIG_test.webm
    play --loop /home/user/Media/motion.mjpg
    play --exit /home/user/Media/motion.mjpg

`play -gui` opens the video picker in `/home/user/Media`. Click a file or
folder, or use Up and Down followed by Enter. Backspace goes up a folder.
Click **Open** in the playback controls or press O to choose another file
in the same window.

The included six-second test clip shows a striped ball bouncing across
the screen and back. Watch the rotating stripes and scrolling hills to
check motion between bounces.

Click the video or press Space to pause or resume. R restarts the clip.
Moving the mouse shows the centered playback controls and progress bar.
AVI progress uses the declared frame count when available. Raw MJPEG
progress uses bytes consumed, excluding read-ahead. Controls hide after
two seconds of playback and stay visible while paused. The picture keeps
its aspect ratio when the window is resized.

At EOF the player holds the last frame. Click it or press Space to replay.
Use `--exit` to close at EOF or `--loop` for continuous replay.
Add `--stats` and press Q to print submission counts, average FPS and longest
gap excluding pauses. The 1080p `BIG_test.webm` runs at 24 FPS (41.7 ms per
frame). The 720p `BIg_buck.webm` runs at 25 FPS (40 ms per frame).

WebM uses the 100 Hz timer shared with audio playback. With an independent
CPU or HDA timing reference, `PIT clock` reports how many milliseconds
the system timer advanced per second of playback. A sustained value below
1000 can indicate that audio is being supplied too slowly.

On CPUs that report a timestamp
counter frequency, the player also prints the 99th percentile of intervals
between successful submissions (rounded up to milliseconds) and the number
longer than 50 ms. These measurements exclude time spent paused.

Stage times show the average and maximum in milliseconds. Decode produces
YUV for VP9. RGBX includes scaling and conversion. Submit measures the
app's synchronous surface and overlay calls. Disk timing is per uncached
4 KiB page, including read-ahead. Desktop output measures backend submission
across the whole desktop, including other windows. It can overlap playback
and excludes time waiting for the physical panel to display the frame.

Timing uses the timestamp counter with CPU frequency information, a 24 MHz
HD Audio clock reference or a guest timer estimate. On supported bare-metal
Intel CPUs the report shows HWP enablement and average active CPU speed.
The low reading is the lowest sampled interval of at least one second.
Samples spanning a CPU migration are skipped. GOP PAT WC describes the
firmware framebuffer mapping. Intel flip and VirtIO use separate scanout
buffers.
Q, Escape, Ctrl+C and window close all quit.

Raw MJPEG runs at 20 FPS. Classic RIFF AVI uses the video stream's frame
rate and supports MJPG video with optional signed 16-bit PCM audio, mono
or stereo at 8–48 kHz. The player converts PCM to 48 kHz stereo. If the
audio device is unavailable the video continues with a "No audio" indicator.
MPEG-4 and MP3 tracks require conversion before playback.

Raw MJPEG and MJPG AVI require self-contained baseline JPEGs (SOF0).
The first valid frame sets the source dimensions for the session. Each frame
must fit within 1920×1080 and 4 MiB. The included `sample-mjpg.avi` keeps
the original 960×400 resolution at 15 FPS. Frames are fitted to the
initial 640×360 viewing area with their aspect ratio preserved. The player skips expired frames and leaves
the last good picture on screen when a frame is corrupt, progressive or
changes dimensions. Empty, unreadable and unsupported files show a dark
error card for four seconds. Press Escape to dismiss it sooner.

WebM playback uses libvpx for VP9 profile 0 (8-bit 4:2:0 up to 1920×1080)
and libopus for optional mono, stereo or 5.1 audio. The player mixes 5.1 to
48 kHz stereo. Use seekable files with tracks before clusters and one
packet per block. Lacing, VP8, AV1 and Vorbis are unsupported. The first
app build fetches pinned source revisions with Git and compiles them
with Node.js and Clang. Release images include the original WebM by default.
VP9 uses one CPU thread with SSE2 and optional SSSE3 for motion compensation,
sparse inverse transforms and resized RGBX output.
When the audio queue and clock allow, the player holds one decoded frame
and starts decoding its successor. At loop filter boundaries it can present
the held frame when due. Unfiltered frames get a deadline check after decode.
The `--stats` output counts presentations during decode and expired frames
separately. Decode timings exclude time spent presenting the held frame.
To reduce disk stalls, the player caches
WebM files up to 16 MiB before the first frame if memory is available.
Larger WebM files share a 512 KiB cache between sound and video when memory permits. The default 640×360 window has
optimized scaling for 640×360, 1280×720 and 1920×1080 sources.
Rebuild the kernel as well as the apps when upgrading. The loader now accepts
1 MiB app images and gives apps above 512 KiB a 256 KiB default stack.

In QEMU, add `-device intel-hda -device hda-output` and enable an audio
backend on the host. On Windows, `-accel whpx` improves decoding speed
when Windows Hypervisor Platform is enabled.

Software emulation can be too slow to decode every VP9 reference frame
in real time. For a lower-cost version, `./build-release.ps1 -WebMFFmpeg ffmpeg`
stages WebM as 8 FPS MJPEG AVI with 16 kHz mono sound. The source files stay
unchanged. Run `./tests/play_stress.ps1` for native playback checks or add
`-FFmpeg ffmpeg` to also test the AVI import and a 1080p clip.

The interactive app builder packages `play.app` alongside `view.app`.
To prepare a clip on a host with FFmpeg, run the following command before
building the filesystem image.

    ffmpeg -i input.mp4 -an -vf "fps=20,scale=640:360:force_original_aspect_ratio=decrease:force_divisible_by=2" -c:v mjpeg -pix_fmt yuvj420p -q:v 5 -f mjpeg rootfs/home/user/Media/clip.mjpg
    ffmpeg -i input.mp4 -vf "fps=20,scale=640:360:force_original_aspect_ratio=decrease:force_divisible_by=2" -c:v mjpeg -pix_fmt yuvj420p -q:v 7 -c:a pcm_s16le -ac 2 -ar 48000 rootfs/home/user/Media/clip.avi

Run the image tests above and the playback tests from the repository root.

    clang -O2 -Iuserland tests/play_test.c -o build/play-tests.exe
    .\build\play-tests.exe
    .\tests\play_stress.ps1

### Network

    ip
    ping <host> [count]
    nc <host> <port> [text]
    fetch [--quiet] [--resume] http[s]://<host>[:port][/path] [-o file]
    fetch --quiet https://example.com/image.jpg -o image.jpg
    fetch --resume https://example.com/image.jpg -o image.jpg

Use an IPv4 address or hostname. `fetch` prints the final headers and text
by default. It suppresses binary and redirect bodies.
`fetch https://example.com/ -o example.html` saves just the body
in `/home/user/Downloads` and replaces the file on success. Use `-o ./example.html`
for the current directory. Both modes
follow up to five 301, 302, 303, 307 or 308 redirects. HTTP can upgrade to
HTTPS. Redirects from HTTPS to HTTP are refused.

File downloads show a progress bar on stderr while receiving and verifying
the file. If the server omits the length, a moving marker and the received
size replace the percentage during the download. The summary shows the
destination, bytes saved, elapsed time and average KiB/s including verification.
`--quiet` hides the bar and summary. Errors still appear on stderr, and
without `-o` the final headers and text still go to stdout.

HTTPS defaults to port 443. Certificate verification uses the URL host, the
bundled roots and the guest UTC clock. TLS requires RDRAND. Use
`-cpu qemu64,+rdrand` with QEMU. A certificate failure stops the request.

After a `timeout`, `connection reset` or `short read`, add `--resume` to the
same download command. It requires `-o`. Downloads with a strong ETag
or a valid Last-Modified date automatically save progress beside the destination in
`image.jpg.part` and `image.jpg.meta` for the example above. Keep both
files together. The metadata contains the final URL including any query
parameters, strong ETag, Last-Modified, expected size, byte offset and CRC32.
Treat it as sensitive if the URL contains a token. Ctrl+C can leave the last
buffer to download again. Without a saved partial file, `--resume` starts fresh.

The retry checks the saved prefix against its CRC32 and sends `Range` and
`If-Range` only to the same final URL with a saved strong ETag. A weak
ETag or Last-Modified alone starts a full download. HTTP 206 must return
the exact same strong ETag and a range
starting at the saved offset, with a total matching the original size when
known. Otherwise `fetch` discards the partial download and requests the whole
file once. HTTP 200 already contains the full response, so `fetch` uses it
from byte zero. A different final URL or damaged checkpoint stops the retry.
To start over manually, omit `--resume`.
The summary counts the whole file and calculates speed from the new bytes.

With `-o`, `fetch` requests identity encoding. Downloads without checkpoints
use a temporary file in `/var/tmp`. It checks HTTP framing, closes and rereads the staged file, then
compares its size and CRC32 with the received body before renaming it over
the destination. A short Content-Length response, incomplete chunked response,
unexpected content encoding or failed readback leaves the previous file intact.
For close-delimited HTTPS bodies, the server must send a TLS `close_notify`.
Disk-full and I/O failures trigger removal of the staging file and metadata.
The readback check detects local corruption. It cannot authenticate remote content.

The host staging test simulates short reads and writes, a truncated response,
and data loss or a changed byte on disk between close and rename.

    clang -O2 -Iuserland tests/fetch.c -o build/fetch-test.exe
    .\build\fetch-test.exe

cls - clear screen (`clear`, `clr`, and `dir` aliases are also accepted)

info - prints a system summary; options show a specific category
usage:
    info -os
    info -hw
    info -sw

Other commands:
    help
    shutdown / sd
    echo <text>
    mem
    uptime
    sleep <seconds>
    ps / processes
    run <path.app|path.bin>
    ls [path] / dir [path]
    cd [path]
    pwd

Shell parsing is forgiving: command names are case-insensitive and extra spaces or tabs between tokens are accepted.
    cat <path>
    diskls [path]
    diskcat <path>
    diskwrite <name> [text]
    mkdir <name>
    rm <name>
    rmdir <name>
    edit <name>

The read-only initrd supports nested directories and safe relative paths.
`cd` checks the initrd first and then the ext2 data disk, so a directory created
with `mkdir` can be entered with `cd <name>`. While inside an ext2 directory,
`ls` and `cat` use the data disk. The prompt and `pwd` identify this as `ext2:`.
Bare `cd` or `cd /` returns to the initrd root; `cd ..` at the ext2 root stays
at the ext2 root. Other absolute paths and `..` work within the currently
selected filesystem. Paths cannot escape either filesystem's root.
`cat` output is capped at 2048 bytes. Add initrd files or directories under
`rootfs/` before building the boot image.

`diskls` and `diskcat` access the separate ext2 data disk used by the QEMU
image. Ext2 reads support twelve direct blocks, one single-indirect block, and
one double-indirect block. The ext2 writer supports direct, single-indirect,
and double-indirect blocks, limited by the available blocks on the data disk.
`diskwrite <path> [text]` is limited by the shell's 256-character input line,
while `edit` is capped at 12 KiB. Omitting text from `diskwrite` creates an
empty file. Names are limited to safe ASCII letters, digits, `.`, `_`, and
`-`. These commands do not modify the initrd.
`edit`, `diskwrite`, `mkdir`, `rm`, and `rmdir` modify the ext2 data disk only
and accept paths. For example, `mkdir projects/test` creates a directory
inside `/projects`. Relative paths are based on the current ext2 directory;
from the initrd, names are relative to the ext2 root. `rm` removes files,
while `rmdir` removes empty directories only; recursive deletion is not
supported. Removed inodes and direct data blocks are returned to the allocator.

`uptime` reports elapsed time since kernel startup, using the kernel's 100 Hz
PIT timer. It is not a wall clock.
`sleep <seconds>` waits using timer ticks and accepts whole seconds from 0 to
3600. While sleeping, the CPU halts between timer interrupts rather than
spinning.

`run <path.app|path.bin>` loads a user program from the current filesystem,
starts it as a scheduled user task, and reports its exit status when it
finishes. In the initrd it loads from the read-only archive; when the current
directory is on ext2, it loads from ext2 instead.
`diskrun <path.app|path.bin>` explicitly loads from the ext2 data disk; relative
paths start at the ext2 root unless the current directory is already on ext2.
Prefer the versioned LeafOS format: `run apps/smoke.app` or
`diskrun apps/smoke.app`. Raw `.bin` programs remain supported for
compatibility. Both loaders enforce format and size limits before allocating
an image buffer or creating a user address space. The smoke `.app` is generated
from `tests/fixtures/smoke_app.S` during normal and test image builds.
See [App-Format.md](./App-Format.md) for the v1 header and packaging tool.
Apps are not started automatically at boot. The initrd remains available for
recovery and bootstrap apps.
`ps` (or `processes`) lists scheduled tasks, including user apps, with PID,
parent PID, state, exit status, task type, and program name. Bare `info` shows a summary
including the kernel version, CPU, uptime, mapped heap, scheduler capacity,
timer rate, and available filesystems. `info -os`, `info -hw`, and `info -sw`
show expanded operating-system, hardware, and software details.

In the graphical shell, drag across output or the editable command to select
text. Ctrl+Shift+C copies the selection. Ctrl+Shift+X cuts selected command
text. Ctrl+Shift+V replaces selected command text or inserts at the caret.
Ctrl+V also pastes at the shell prompt. Ctrl+C still interrupts the foreground command.

Launching `edit <path>` or `textedit` without redirection leaves the prompt
available. Select text in the editor, press Ctrl+C, focus the shell, and
press Ctrl+V or Ctrl+Shift+V. The clipboard is shared across windows
running under the same UID.

Copying preserves explicit line breaks and omits visual wraps. Pasting
converts line breaks and tabs to spaces and rejects other control bytes,
including NUL. The prompt accepts up to 255 bytes and waits for Enter.
If a foreground program is reading stdin, paste goes directly to that
program. A paste that exceeds the available input space is rejected in full.

The Ring 3 shell keeps the latest eight commands, skipping consecutive duplicates:
use Up/Down to browse,
Left/Right to move within the current command, Home/End to jump to its
boundaries, and Delete/Backspace to edit it. PageUp/PageDown scroll the
bounded 224-line output history by one visible page; Esc or any other key
returns to the live prompt. The mouse wheel scrolls output while the pointer is
over the shell; `set mouse inverse` reverses its direction. `clear` also clears
scrollback. `edit <path>` opens or creates a UTF-8 file on the
ext2 disk, including paths such as `edit test/test.txt`.
The parent directory must already exist; if it does not, the shell reports the
missing path and suggests the corresponding `mkdir` command. Use the arrow keys to move, Enter to
insert a newline, Ctrl+S to save and exit, or Ctrl+Q/Esc to quit. If there are
unsaved edits, quitting requires confirmation. The editor shows a screen-sized
viewport that follows the cursor through files up to 12 KiB, with line and
column information and a visible cursor. It scrolls horizontally for long
lines, and updates only changed screen cells to avoid the full-screen blink
while typing. UTF-8 text is preserved; characters outside the built-in ASCII
font are displayed as `?`.

The ext2 write path only supports the generated 1 KiB-block, single block-group
images and files using direct, single-indirect, and double-indirect blocks.
Replacing, shrinking, and deleting files release unused data blocks and
indirect metadata blocks. Replacements stage data and indirect blocks in fresh
allocations before switching the inode, so a data-write failure before that
switch leaves the previous file contents intact. This requires enough free
space for the old and new copies at the same time. Writes are not fully
crash-consistent: reported write failures during file creation or replacement
trigger metadata rollback, and `RecoveryFailed` means rollback itself could not
be completed. Power loss can interrupt the transaction without rollback and
leave the filesystem inconsistent. Keep backups and treat the data disk as
experimental.
