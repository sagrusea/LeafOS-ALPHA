# LeafOS ALPHA 0.2.0

LeafOS ALPHA is a 64-bit kernel-first operating system project built as a minimal x86_64 environment for learning, experimentation, and low-level software design. It is not a general-purpose desktop OS yet; it is a focused attempt to understand how a bare-metal kernel boots, initializes hardware, manages memory, and exposes a stable runtime.

The project is intentionally small, direct, and architecture-aware. At this stage, the goal is less about shiny user-facing features and more about building a sound foundation: a boot path, a usable kernel model, interrupt handling, framebuffer output, and a clear mental model of how the OS starts.

## Lock screen

On the first graphical boot, create a nonempty password of up to 32 printable
ASCII characters. Press Enter to save it and start the desktop. Use **Win+L**
to lock and **Set Password** in the launcher to change it. Esc, Ctrl+C and
60 seconds of idle time clear typed input. Failed guesses delay retries
by 1, 2, 4, 8, 16 and then 32 seconds. Restarting resets the delay.

The shell and apps require a graphical login. Headless boot, unreadable
credentials and unavailable ext2 storage block the session. Use
`build-release.ps1 -PreserveExt2` to reuse the existing data image.
Deleting the record or rebuilding the disk permits new enrollment. The
screen lock provides no disk encryption or protection against offline edits.

### Password record v1

The single local account uses a 76-byte record in `/etc/lock.password`.
After the eight bytes `LeafA2id`, five little-endian u32 fields store format
version 1, Argon2id version 19, memory cost 19456 KiB, time cost 2 and
parallelism 1. A 16-byte salt and a 32-byte tag follow. The kernel checks
all fields before allocating. Previous `LeafA2i1` records upgrade after
successful verification. A previously disabled password requires setup.

Enrollment, password changes and the first verified login per boot use
a fresh RDSEED or RDRAND salt. Login verifies the previous tag first,
then reuses the same memory budget to hash again and persist the new
record. This requires writable ext2 and hardware randomness at boot.

One native Windows release run on an Intel Core i5-14400F took 25.47 ms
to hash and 24.83 ms to verify, including workspace allocation and wiping,
excluding disk I/O. The i3-7020U has not been measured. For on-device
timings, boot with an existing password and capture both `[AUTH] Argon2id`
serial lines. Each 100 Hz tick represents 10 ms.

## Filesystem layout

The shell searches `/apps`. User documents, examples and media live in
`/home/user/Docs`, `/home/user/src` and `/home/user/Media`. The player keeps
its sample under `/music`. Shared fonts live in `/usr/share/fonts`.
`/var/log` and `/mnt` reserve space for logs and future mounts.
`/boot/manifest.txt` lists the ESP paths under `/EFI/BOOT`.

Apps can read `/etc` and `/boot`. The kernel validates privileged DNS and
IPv4 changes and saves them in `/etc/dns.conf` and `/etc/net.conf` on ext2.
Use `settings dns` or `set dns` to inspect DNS. Both accept an IPv4 address
or `dhcp`. On initrd-only boots, changes last until reboot. An I/O error
while saving leaves the live change in effect. `/etc/display.conf` records
that UEFI selects the resolution. Selecting a wallpaper from the launcher
saves its preset in `/etc/wallpaper.conf` on writable ext2. Missing or
unknown presets fall back to Aurora Slate. Mouse and color options are shell-local.

Back up and rebuild older ext2 images to install the new layout and apps.
Reusing an old disk skips the new directories required by fetch and TinyCC.

## Compile C programs in LeafOS

The LeafOS shell can run TinyCC 0.9.27 from `/apps/tcc.app`. Try the included example
on a writable ext2 disk with the updated kernel.

```sh
tcc /home/user/src/hello.c -o /hello.app
run /hello.app TinyCC
```

The program prints `Hello, TinyCC!`. The default output is `a.app`. Use `-c` for
an x86-64 ELF object, `-E` to preprocess, and `-I` or `-D` for include paths or
macros. Pass object files directly to the linker. The port supports static
LeafOS apps up to 512 KiB including BSS. Dynamic libraries and `-run` are
unsupported. The available C library is the LeafOS subset in `userland/include`.

The release and UEFI builds run `tools/build-tcc-app.ps1`. Its first run uses Git
to fetch the pinned TinyCC release into `build/tinycc`. It builds the compiler with
Clang, LLD and binutils, then installs the headers under `/usr/include` and the
runtime object and TinyCC license under `/usr/lib/tcc`. Existing persistent ext2
images retain their old files. Back up any changes before refreshing an image.

## Ethernet

LeafOS selects one adapter at boot. It probes modern VirtIO first, then
Realtek RTL8168/RTL8111 PCIe adapters with PCI ID `10ec:8168`. Both use the
same detached network service and Ring 3 utilities.

The top bar and lock-screen battery pill show a slashed globe while offline
or waiting for a default route. A wired display icon appears when Ethernet
has carrier, an IPv4 address and a gateway. This is a local check. An outage
beyond the router can leave the Ethernet icon visible. The Wi-Fi icon is
reserved for a future wireless driver.

DHCP discovery starts as soon as the link comes up. If no Offer arrives,
the first retry follows in 1.5–1.75 seconds. The next three retries are
3–3.5 seconds apart. This gives a network that starts forwarding late an
extra chance to respond around 8 seconds after the first Discover. Later
retries stay 10 seconds apart. Request and lease renewal timers are unchanged.
If the LAN has been silent for at least two Discovers, the first incoming
ARP or IPv4 frame can bring the next Discover forward once. The driver
still waits at least the initial retry interval since the last transmission.
A DHCP reply in the same poll takes precedence.

On physical hardware, run `ip` or `info -hw` to see the network status even
before DHCP succeeds. The Realtek status includes the PCI revision, silicon
ID (XID), raw PHY status and frame counters. Compare two readings about ten
seconds apart with the cable plugged in.

- `init failed` gives the driver error. `link down` means the PHY has yet to
  report carrier. Allow a few seconds for the link to negotiate after boot.
- `link up, waiting for DHCP` means there is carrier but no lease yet.
  `TX=2/3` means the NIC returned two of three submitted descriptors.
  `RX` counts valid received frames of any kind. `drop` counts rejected frames.
- While waiting, `ip` shows the MAC and a second line with DHCP counts.
  If `discover` increases and `offer=0`, no valid matching offer has reached
  the client. If `request` increases and `ack=0`, check for a negative reply
  (`nak`) or an error in parentheses. Counts reset on link loss or when
  DHCP restarts. Initial requests ask for broadcast replies and use at least
  300 bytes of UDP payload for compatibility with BOOTP relays. Retries set
  the elapsed time in seconds, and the request echoes the discovery time.
- While acquiring a lease, the `RX` line counts ARP, IPv4 and VLAN-tagged
  frames. `udp68` counts UDP packets from port 67 to 68 before DHCP validation.
  `other-client` counts those carrying a different client MAC.
  `MAC` reports latched Realtek transmit and receive events. Several frames
  can share one event between polls.
- `Ring wraps` counts returns to the start of the 32-slot receive ring.
  `bad-addr` counts changed buffer addresses. `empty` counts all-zero headers
  and `untouched` counts headers that still contain the driver's marker.
  The driver checks both again on the next poll before dropping the frame.
  `late` counts frames recovered on that second check. `gaps` counts times
  the driver found a completion beyond a slot still owned by the card.
  `ipv6` counts IPv6
  frames. `other` shows the last unclassified EtherType or length in hex.
- Once DHCP binds, `ip` shows the time from the first Discover of the
  successful exchange to the lease, along with Discover and Request counts.
  Using that same starting point, `first-rx` measures when the driver
  delivered the first frame of any kind and `offer` measures the first
  matching DHCP Offer with a server identifier. Unrelated LAN traffic can
  arrive before the first Offer. These times overlap and should not be added.
  On Realtek, `NIC start to link` runs from driver initialization through
  the first observed carrier. It includes the startup reset and any time
  spent unplugged, and stays fixed on reconnect. `last-down` measures
  the most recent loss of carrier until it returned, including unplugged
  time. `recovery` totals the time from automatic resets until carrier returns.
  Ping the gateway shown by `ip` to check the connection.

To distinguish a slow link startup from a slow lease exchange, compare a
cable reconnect with `ip dhcp` on an idle, connected machine. The command
interrupts network access. Run `ip` once the lease returns. A fast lease
on the established link narrows the delay to the period after link-up.
Include the full `ip` output in hardware reports.
Serial logs also show the PCI location, negotiated speed and duplex.

On RTL8168H rev `15`, XID `541`, startup runs a bounded internal MAC
loopback and then resets the controller and rebuilds both DMA rings.
The first activation on this revision can return receive descriptors
without writing packet data. The `Loopback` line describes that first
activation. A device reporting `1/65 bad DMA` has subsequently acquired a
lease and passed external ping after the reset. `65/65 ok` verifies two
ring wraps locally. The optional `rtl8168-loopback` feature enables the
same startup sequence on other RTL8168H variants.

While waiting for DHCP on rev `15`, XID `541`, four consecutive confirmed
missing payloads trigger a restart once pending transmissions complete.
`rx-resets` counts these additional attempts, limited to two per boot.
Packet counters start over on reset. An active lease or manual address
prevents automatic recovery. An unanswered DHCP request alone never
triggers a hardware reset.

To test the gateway independently of DHCP, root can run
`ip static <IPv4>/<prefix> <gateway>` and then `ping <gateway> 3`.
Use an address explicitly assigned or reserved for this adapter and an
on-link gateway. Prefix lengths 1 through 30 are supported. Static mode
stops DHCP and clears the advertised DNS address. `ip dhcp` clears the manual
configuration and restarts discovery. Both commands can interrupt active
connections. On boot, LeafOS reapplies the saved address when the link comes up.

The Realtek driver uses polled descriptor rings, a 1500-byte MTU and
one allocator-backed page per packet. Each page is translated independently
for DMA. The RTL8168H path (XID `541`) resets the PHY,
disables energy-efficient Ethernet, reinitializes the receive filter and
restarts autonegotiation. It does not upload vendor firmware. Register and
descriptor tests use simulated hardware. Physical results can vary by revision.

### DNS and file downloads

`ping`, `nc` and `fetch` accept IPv4 addresses or ASCII hostnames. The default
resolver is `1.1.1.1`. Run `set dns` to see the active server. Root can change
it without restarting DHCP. Use `set dns dhcp` to follow the
first DNS server in the current lease, falling back to `1.1.1.1` when absent.
If the advertised server differs from the active one, `ip` shows both.

```sh
set dns 1.1.1.1
ping example.com 2
fetch https://example.com/ -o example.html
fetch --quiet https://example.com/image.jpg -o image.jpg
fetch --resume https://example.com/image.jpg -o image.jpg
set dns dhcp
```

Without `-o`, `fetch` prints the final headers and displays text. It suppresses
binary and redirect bodies. Use
`-o file` before or after the URL to save just the binary body on ext2.
File downloads show receiving and verification progress on stderr, followed by
the saved path, byte count, elapsed time and average speed. Use `--quiet` to
hide progress and the summary. Errors remain visible.
Bare filenames go to `/home/user/Downloads`. Use `./file` for the working
directory. A verified download replaces the destination by rename.

After a timeout, connection reset or short read, retry with `--resume` and
the same URL and `-o` path. `fetch` saves progress in `file.part` and
`file.meta` beside the destination. The metadata includes the final URL
and its query string, the strong ETag and Last-Modified when available,
the expected size, saved byte count and CRC32. Only a strong ETag enables
range requests. A weak ETag or Last-Modified alone requires a fresh download.
HTTP 200, a missing or changed validator, or a mismatched range restarts
the download from zero. Disk write or verification errors trigger cleanup
of both files. The destination stays intact until verification succeeds.
Downloads without a validator use `/var/tmp` for staging. A forced exit
can leave a `.fetch-*` file there.
Both modes follow up to five 301, 302, 303, 307 or 308 redirects, including
relative locations and upgrades to HTTPS. A downgrade to HTTP, a missing
Location or a sixth redirect stops the transfer and preserves the destination.

HTTPS uses TLS 1.2 or 1.3 and verifies the server certificate against the URL
host and the guest UTC clock. It requires RDRAND for entropy. When starting
QEMU manually, expose it with `-cpu qemu64,+rdrand`. On the first build,
`tools/build-interactive-apps.ps1` uses Git to download the pinned Mbed TLS
3.6.8 C sources into `build/mbedtls`. Clang and `ar` build the client library.
The build embeds the Mozilla root certificates bundled with Node.js. Rebuild
the app with an updated Node.js installation to refresh the trust store.

### QEMU

The UEFI launchers attach one modern VirtIO Ethernet adapter. For a custom
QEMU command, use `-netdev user,id=net0 -device virtio-net-pci,netdev=net0,disable-legacy=on`.
Use `-nic none` to boot offline. The serial log shows the MAC address, IPv4
lease, gateway and first DNS server. With QEMU's default user network, try
these commands in the LeafOS shell. The last two examples assume an HTTP
server on the host's loopback port 8080 and a TCP peer on port 9000.

```sh
ip
ifconfig
ping 10.0.2.2 65
fetch http://10.0.2.2:8080/
nc 10.0.2.2 9000 hello
```

`nc` optionally sends one line and prints
incoming data until EOF. To accept one inbound connection, add
`,hostfwd=tcp:127.0.0.1:18082-:18081` to the QEMU user network argument,
then run `nc -l 18081 hello` and connect from the host to `127.0.0.1:18082`.
The app builder packages these commands under `/apps`. Existing persistent
ext2 images may need the new apps and updated SDK copied in.

The Ring 3 API in `userland/leafos.h` uses TCP/IPv4 sockets, integer ports
and IPv4 values such as `0x0a000202` for `10.0.2.2`. Use `leafos_socket`
with `LEAFOS_AF_INET`, `LEAFOS_SOCK_STREAM` and protocol 0 or 6. Call
`leafos_connect` or `leafos_bind`, `leafos_listen(fd, 1)` and `leafos_accept`.
Use the ordinary FD read, write, try-read, try-write and close calls on streams.
The last descriptor closes the stream, including during task cleanup. There
are 32 TCP slots, one pending connection per listener and one outstanding
ICMP probe. Connect times out after 10 seconds and ping after 2 seconds.
`leafos_net_info` returns the DHCP configuration once a lease is available.
`leafos_resolve` returns the first IPv4 address. The service supports four
outstanding DNS queries and expires each after eight seconds.

The detached `network` task polls once per timer tick. Drivers implement
`devices::net::NetDevice` using Ethernet frames. To replace smoltcp, implement
`NetworkStack` and construct it in `src/kernel/src/net/backend.rs` through
`new`, then remove the Cargo dependency. Keep protocol-specific types inside
the backend. The `virtio_net` integration test checks ring reuse, DHCP, ICMP,
Ring 3 utilities and listener cleanup. For the optional TCP test, build it
with `LEAFOS_TEST_HTTP_URL` set to a local HTTP URL reachable from the guest,
use the port forwarding above, and exchange a line with the guest listener
after the HTTP response finishes. Close the host connection to finish the test.

The DNS test injects an A record for `leafos.test` in the test NIC. For the
HTTP download tests, run `node tests/fixtures/fetch.js` on the host, build
both the interactive apps and `virtio_net` with `LEAFOS_TEST_DOWNLOAD=1`.
The UEFI test runner adds `build/test-root/apps/config-test.app` to the
test initrd. For manual runs include that app under `apps/` alongside
the rebuilt apps and attach a writable ext2 image as IDE index 1 with `snapshot=on`.
The guest checks that UID 1000 gets `EPERM` for protected writes, verifies
both DNS controls and checks `/var/tmp` for leftover staging files.
The guest checks binary contents and verifies that a short transfer, a 404,
conflicting headers and failed redirects leave the previous file intact.
The resume test interrupts a response after 70,001 bytes and checks the
requested range, final contents and cleanup over HTTP and optionally HTTPS.

For HTTPS tests, also set `LEAFOS_TEST_HTTPS=1` in the fixture and build
environments. Start the fixture from the repository root before building.
It uses OpenSSL 3 (set `OPENSSL` to the executable path if needed) to create a
one-day localhost test certificate for `leafos.test`. Only the test initrd's
`apps/fetch-test.app` trusts the generated CA. The regular app must reject it.
Keep the fixture running through the test, as restarting it changes the CA.
To time a large HTTPS download and check every byte, also set
`LEAFOS_TEST_FETCH_LARGE=1` when building the test kernel and running the
UEFI tests. This uses an 8 MiB test disk for a 3 MiB plus 17 byte response.

For the optional LAN test, run `node tests/fixtures/fetch.js <host-ipv4>`
from the repository root with Node 22 or newer. This also serves a generated
test file on the selected LAN interface. Build the same test with both
`LEAFOS_TEST_DOWNLOAD=1` and `LEAFOS_TEST_LAN_URL=http://<host-ipv4>:18086/start`.
After a 301 and a 302, the guest reads the saved file back from ext2 and
verifies all 65,537 bytes and CRC32 `956c6348`. Stop the server after testing.

## Audio playback

Build with `./build-release.ps1`. A fresh release includes an 8 MiB ext2
filesystem. Using `-PreserveExt2` retains the old size and installed apps.

Run `player` in the LeafOS shell to hear *First Light*, a 16-second
instrumental in `/music/first-light.wav`. Click a track or press `1`
for the song and `2` for the test chime. Space pauses or resumes playback,
`n` advances to the next track, and clicking the progress bar seeks.
To play another file, copy it into
`rootfs` before building and run `player /song.wav` for `rootfs/song.wav`.
The player accepts 16-bit PCM WAV files, mono or stereo, at 8–48 kHz.

Connecting a device to a monitored xHCI root port plays a short two-note cue
through HDA. It works with the player closed and mixes with active playback.
Devices present at startup use the separate boot enumeration path.

The Windows QEMU launch scripts enable HDA. For a custom QEMU command use
`-audiodev dsound,id=snd -device intel-hda -device hda-output,audiodev=snd`.
For headless recording replace `dsound,id=snd` with
`wav,id=snd,path=playback.wav`. Check the serial log for `[HDA]` lines
showing the codec, output pin, DAC and playback status.

The driver selects a single analog output at boot, preferring internal
speakers. It supports the Lenovo CX20751/2 codec (14F1:510F, subsystem
17AA:3878) through HDA pin discovery and external amplifier control.
Physical Lenovo playback still needs testing. There is no live jack switching.

## What LeafOS is trying to be

- a 64-bit bare-metal kernel project
- a learning platform for x86_64 operating system internals
- a minimal environment for interrupt handling and kernel startup
- a ground layer for future memory management, scheduling, and user-mode work
- a project centered on clarity over complexity

## Current direction

The current codebase focuses on the parts that matter most at the beginning of a kernel:

- booting into a usable kernel entry point
- setting up CPU and memory structures
- initialization of low-level services
- serial and graphical output for debugging
- handling early kernel panic and fault states reliably

This is the stage where a kernel proves it can stand up cleanly, not where it tries to become a full desktop environment.

## Design goals

LeafOS is built around a few simple principles:

- keep the kernel small and understandable
- prefer explicit hardware control over abstraction
- build the OS from the machine upward
- make debugging visible through serial and framebuffer output
- keep the architecture modern and 64-bit by default

## Kernel identity

LeafOS is best understood as a minimal x86_64 kernel project rather than a traditional user-facing operating system. It is designed to answer practical questions like:

- how does the CPU enter long mode?
- how are interrupt tables configured?
- how does the kernel expose output and failure states?
- what is the minimum runtime needed before user programs and services exist?

The OS is still in alpha, and that is intentional. The value is in the structure, the learning, and the disciplined approach to system design.

## Repo focus

The repository contains the core operating system components and supporting test infrastructure, including:

- bootloader and early startup code
- a Rust kernel crate
- low-level memory and interrupt setup
- framebuffer and serial debugging paths
- experimentation and OS-theory notes

## Documentation

- [wiki/Home.md](./wiki/Home.md)
- [wiki/Getting-Started.md](./wiki/Getting-Started.md)
- [wiki/Kernel-Architecture.md](./wiki/Kernel-Architecture.md)
- [wiki/Creating-Apps.md](./wiki/Creating-Apps.md)
- [wiki/App-Format.md](./wiki/App-Format.md)

## Notes

LeafOS is an alpha kernel project, not a polished end-user system. Its purpose is to explore and refine the fundamentals of operating-system design in a compact, readable form.
