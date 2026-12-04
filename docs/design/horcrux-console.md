# Horcrux Console: one remote display for every VM, container and host

Status (2026-12-03): C1, C2 (incl. C2b-C2d) and C3 are built; C2c (Windows
guest drivers: virtual display, virtual gamepad) landed 2026-12-03; C4
(cluster endpoint, redirect to the guest's node, resume after failover and
migration) is built; C7 steps
1-3 (mobile web client, Android app, iOS/iPadOS app) are built, the iOS app
up to the App Store upload, which waits for the Apple Developer Program
enrollment. Section 11 lists what each phase delivered and what is still
open.

## 1. Why one component

The gaming VM (docs/design/gaming-vm.md) needs a low-latency viewer and
streaming. Every other VM and container needs a good console too, and today
Horcrux has several unrelated ones (noVNC, a SPICE relay, a serial WebSocket,
the LXD console). Horcrux Console is a single remote-display stack used for all
of them, with profiles on the same core:

| Profile | For | Priorities |
|---|---|---|
| `desktop` | office/desktop VMs, remote host desktop | crisp text (4:4:4, lossless refinement of static areas), damage-based updates, low bandwidth when idle, clipboard/files/USB/audio, resize and multi-monitor |
| `gaming` | gaming VMs | fixed high frame rate (up to 240-360 Hz), lowest latency rate control, raw/relative mouse, gamepads, HDR |
| `console` | servers, installers, firmware/BIOS screens, guests without tools | text/serial channel plus framebuffer; works before any OS runs |

The profile is a per-session setting (default chosen from the guest: gaming VMs
`gaming`, VMs with a desktop `desktop`, everything else `console`), and every
knob inside a profile is a typed config key with a default (section 9).

Scope, in order of phases: VMs (Linux and Windows guests), the gaming profile,
WAN access, system containers with a desktop, the Horcrux host's own desktop
(remote into a Horcrux desktop machine), then mobile/TV clients. A standalone
Horcrux machine (one box, no cluster, no shared storage, no separate relay) is
a first-class target in every phase: it runs the broker, the relay and the
clients' endpoint itself. A cluster adds placement and failover, nothing more.

Nothing regresses: VNC, SPICE and serial stay as fallbacks for guests without
tools and for pre-OS screens (installers, OVMF setup, boot menus), reachable
from the same viewer.

## 2. Prior art (ideas only, clean-room)

Horcrux is GPL-3.0. Licences below were read from each project's own
licence file or source headers on 2026-11-18. No code is copied from any of
them; where a library is used as a dependency it is listed in section 10.

| Project | Licence | Best at | Weak at | Borrow (Horcrux feature, phase) | Avoid |
|---|---|---|---|---|---|
| SPICE (server, spice-gtk) + spice-vdagent | LGPL-2.1 (server); vdagent GPL-3.0 | guest agent model: clipboard, auto-resize to the window, multi-monitor, USB redirection (usbredir), works pre-OS through QXL/VGA | 3D and high frame rates; video detection heuristics; TCP only | guest agent over virtio-serial for clipboard/resize/monitor layout (C2); USB redirection over a channel (C5); one viewer that falls back to the emulated display pre-OS (C1) | QXL as the main path; per-region lossy heuristics |
| RDP (MS-RDPBCGR, MS-RDPEGFX, MS-RDPEDYC, MS-RDPECLIP, MS-RDPEDISP, MS-RDPEMT); FreeRDP | Microsoft Open Specifications; FreeRDP Apache-2.0 | text quality via AVC444 (4:4:4 carried as two 4:2:0 H.264 streams) and progressive codecs; dynamic virtual channels; clipboard incl. files; drive/printer/audio redirection; resize | complex, decades of extensions; latency is not its goal | progressive "lossy first, lossless refinement" for static regions (C1 `desktop`); channel multiplexing with per-channel priorities (C1); display-control resize (C2); drive/printer redirection (C5) | implementing RDP itself as the main protocol (huge surface); we may later offer an RDP gateway for standard clients |
| VNC/RFB (RFC 6143); noVNC | RFC; noVNC MPL-2.0 | universal, simple, pre-OS | client-pull framebuffer updates round-trip per frame, so latency grows with RTT; no audio; pixel encodings not video codecs | keep as the `console` fallback (C1) | as the primary path |
| Amazon DCV (NICE DCV) | proprietary | GPU-encoded H.264/HEVC, QUIC (UDP) transport, lossless build-up for text, multi-monitor, USB, web client | closed | QUIC/UDP transport with TCP fallback idea; lossless build-up (C1/C3) | n/a |
| HP Anyware (Teradici PCoIP) | proprietary | build-to-lossless, pixel-perfect text for CAD/media pros | closed, needs its agents | build-to-lossless as an explicit `desktop` setting (C1) | n/a |
| Parsec | proprietary | low-latency UDP streaming, hardware encode on all vendors, 4:4:4 mode, Windows virtual display driver, virtual gamepad driver | closed, third-party service for NAT | virtual display driver for headless GPUs and a virtual gamepad in the guest tools (C2); 4:4:4 toggle in `gaming` (C2) | dependence on an external service |
| Moonlight + Sunshine (GameStream-compatible) | GPL-3.0 (both, and moonlight-common-c) | proven game streaming: RTP video with Reed-Solomon FEC, HEVC/AV1/HDR, PIN pairing with client certificates, controller support | its own protocol (no browser client), pairing per host | FEC on video frames (C3); pairing-free since Horcrux accounts authenticate (C1) | copying code (licence would be compatible, but it is a third-party viewer path the owner ruled out) |
| NVIDIA GameStream | proprietary, discontinued in 2023 | | | | |
| Steam Remote Play | proprietary | relay network for NAT, guest players | closed | shared input for a second player (later) | |
| GeForce NOW / Xbox Cloud Gaming | proprietary | WebRTC in the browser at high frame rates, low-latency pacing (Reflex) | needs data centres near the player | proof that browser WebRTC carries 1440p240-class streams; frame pacing to the client display (C3) | |
| Looking Glass (KVMFR) | GPL-2.0-or-later | same-host shared memory frames (ivshmem), zero encode, very low latency | same host only, its own client | ivshmem frame ring for the same-host path (C2), designed from scratch | its client/host apps in the user path (owner rule); no code copied even though the licence would allow it |
| Chrome Remote Desktop | proprietary service; libwebrtc BSD-3-Clause | WebRTC end to end, works through NAT, browser client | Google relay service | WebRTC transport, ICE/TURN (C1/C3) with a self-hosted relay | external relay/identity |
| RustDesk | AGPL-3.0 | self-hosted rendezvous + relay servers, NAT hole punching, cross-platform clients | its own protocol, AGPL | self-hosted relay integrated in Horcrux (C3) | AGPL code |
| Apple Screen Sharing | proprietary | HEVC high-performance mode (macOS 14+, Apple silicon), virtual displays, audio | Apple only | per-session virtual display sized to the client (C2) | |
| PipeWire ScreenCast + xdg-desktop-portal RemoteDesktop | PipeWire MIT; portal LGPL-2.1 | dmabuf zero-copy capture on Wayland, standard input injection with user consent | needs a desktop session | Linux guest tools capture and host-desktop remote access (C2, C6) | |
| gnome-remote-desktop | GPL-2.0-or-later | RDP server on Wayland with the graphics pipeline and GPU encode, headless remote login | RDP only | headless login sessions for the host desktop (C6) | |
| xrdp | Apache-2.0 | RDP for X11 sessions | X11 | | |
| Apache Guacamole | Apache-2.0 | clientless HTML5 gateway for VNC/RDP/SSH, session recording | adds a translation hop, latency | session recording for audit (C5, opt-in) | translation gateway in the hot path |

## 3. Architecture

```
 guest (VM)                      Horcrux node                       client
 ----------                      ------------                       ------
 [Horcrux guest tools]           [console broker]                   [web UI (browser WebRTC)]
   capture + encode  --vsock--->   session/auth/RBAC/audit  --WebRTC--> [Horcrux desktop app]
   input/clipboard   <-vserial-    frame source selection      ^        [native viewer, same host]
   virtual display                 relay (TURN) on the node    |
 (no tools: QEMU display) ------> [host capture + encode] -----+
 (same host, gaming) --ivshmem--> [native viewer, no encode]
```

- **Frame sources**, picked per session by the broker:
  1. QEMU's D-Bus display (`-display dbus`, QEMU 7.0+): scanouts (incl. dmabuf
     for virtio-gpu/virgl), cursor, keyboard/mouse, audio and clipboard
     interfaces. Needs no guest tools, works pre-OS, encoded on the host. This is
     the C1 path and the fallback for every VM.
     In p2p mode QEMU serves these objects on only its newest client
     connection (each `add_client` replaces and closes the previous one), so
     all viewer sessions of a VM share one control connection for keyboard
     and mouse, and one audio listener fanned out to every session (QEMU
     takes a single audio-out listener per VM in p2p mode); each session
     registers its own display listener. A connection lost to another D-Bus
     client is re-opened on the next input event.
  2. Guest tools capture and encode inside the guest (the guest owns the GPU in
     the gaming case): Windows DXGI Desktop Duplication or the Indirect Display
     Driver swap chain, NVENC/AMF/QSV via Media Foundation or vendor SDKs;
     Linux PipeWire ScreenCast or KMS, VA-API/NVENC. Encoded packets cross to
     the host over virtio-vsock; the host forwards them without transcoding.
  3. Same-host raw frames over a Horcrux-managed ivshmem device into the native
     viewer (no encode at all).
  4. Fallbacks: VNC (noVNC client code stays for the console page), SPICE relay,
     serial, LXD console.
- **Transport**: WebRTC everywhere (browser constraint; the native app uses the
  same stack so there is one protocol). Video/audio on SRTP; input, clipboard,
  cursor, control and file channels on SCTP data channels with their own
  reliability (input unordered/unreliable with sequence numbers for mouse
  motion, reliable for keys and clipboard). ICE with host candidates for LAN,
  STUN-style reflexive candidates and a Horcrux-hosted TURN relay for NAT. No
  third-party service.
- **Signalling**: the existing Horcrux API WebSocket (authenticated). The broker
  runs in horcrux-api on the node that hosts the guest; in a cluster the client
  talks to the cluster name/VIP and is redirected to the owning node (the node
  it reached forwards the ticket and the offer there; the media goes straight
  to the owning node); after a failover or a migration the client re-signals
  with its resume grant and reconnects on the guest's new node (C4, see "C4
  status").
- **Input**: QMP `input-send-event` / virtio-input for the no-tools path; guest
  tools inject via SendInput and a virtual HID gamepad (Windows) or uinput
  (Linux). Pointer lock + raw relative motion in the client for `gaming`.
- **Audio**: QEMU audiodev (dbus/PipeWire) without tools; WASAPI loopback or
  PipeWire capture with tools; Opus in both directions (microphone opt-in).
- **Profiles** set rate control (CBR/low-delay, no B-frames, intra refresh for
  `gaming`; quality-based with lossless refinement for `desktop`), chroma
  (4:2:0 or 4:4:4), frame-rate policy (fixed vs damage-driven) and which
  channels are on.

Containers: system containers with a desktop use the Linux guest tools inside
the container (PipeWire capture); shells keep the text console channel.

Host desktop (C6): the same agent runs on a Horcrux desktop and captures through
the xdg-desktop-portal ScreenCast/RemoteDesktop portals (consent on first use)
or a headless login session.

Patronus can reuse the protocol later for its web console (text + framebuffer
profile); noted here so the wire format stays product-neutral.

## 4. Wire format (C1)

One WebRTC peer connection per session. Data channels:

| Channel | Reliability | Payload |
|---|---|---|
| `ctl` | reliable, ordered | JSON: hello (versions, codecs, profile), layout (monitors, sizes, refresh), resize requests, bitrate/keyframe requests, stats, bye |
| `input` | unordered, maxRetransmits=0 for motion; separate reliable channel `keys` | compact binary events (seq, timestamp, kind, data) |
| `cursor` | reliable | cursor shape (ARGB, hotspot) + position for client-side rendering |
| `clip` | reliable | clipboard offers/requests (text, images; files in C5), size-limited |
| `console` | reliable | serial/text bytes for the `console` profile |

Video: H.264, HEVC and AV1 (negotiated by client support and encoder
capability), 8- or 10-bit, 4:2:0 or 4:4:4 where both ends support it.
Every message carries a version; unknown fields are ignored.

## 4.1 Guest tools port (C2)

The node and the Horcrux guest tools talk over one byte stream per VM: a
virtio-serial port named by `[console] guest_tools_port` (default
`org.horcrux.console.0`; QEMU `virtserialport` on its own
`virtio-serial-pci`, host end `<disk>.hxgt.sock`). The crate
`crates/horcrux-guest-proto` is the whole wire format: `len u32 LE`,
`kind u8`, payload; JSON for control (`Hello` with probed capabilities,
`HostHello`, `StartVideo`, `VideoStatus`, `Clipboard`, `SetLayout`/`Layout`,
`StartAudio`), binary for media and input (`Video` = one encoded access unit
with keyframe flag, capture time and capture-to-port time; `Audio` = one
Opus packet; `Input` = key (QEMU qnum), button, raw relative motion,
absolute position, wheel, full gamepad state). Unknown kinds and fields are
skipped, so either side can be newer. The broker connects when a viewer
opens, sends `HostHello` and waits `guest_tools_wait_ms` (default 1500 ms)
for `Hello`; without an answer the session uses the node's capture, so
nothing needs the tools. Only one session holds the port at a time; other
viewers of the same VM use the node's capture.

What flows where in a session with tools:

| Data | Path |
|---|---|
| video | guest capture + encode (H.264 Annex B) -> port -> str0m RTP, no transcoding; the node's encoder rests while the guest stream runs and takes over if the tools stop or report an error; keyframe requests (PLI, new viewer) go to the guest |
| keyboard, buttons, absolute pointer | QEMU D-Bus input (works with and without tools, and pre-OS) |
| raw relative mouse (pointer lock, `gaming`) | client `input` channel kind 2 -> tools (uinput / SendInput) |
| gamepads | client `pad` channel (W3C standard mapping) -> tools (uinput gamepad on Linux; Windows needs the virtual HID gamepad driver, see 11) |
| clipboard | client `clip` channel <-> tools, only with VM.Console.Clipboard, size-limited (`clipboard_max_bytes`) |
| files, print jobs | client `files` channel <-> tools (`FILE_*`), only with VM.Console.Files, windowed, audited (C5) |
| resize / layout | client `ctl` `resize` -> tools (`xrandr` with CVT-RB modes on Linux, ChangeDisplaySettingsEx on Windows) -> `guest_layout` back |
| audio | tools capture (PulseAudio/PipeWire via FFmpeg on Linux; WASAPI shared-mode loopback of the default render endpoint -> libopus in the agent on Windows) -> Opus -> str0m audio track |
| serial text | client `console` channel <-> the VM's serial socket (input needs VM.Console.Input) |

Delivery: every console VM run gets the guest tools CD (`guest_tools_iso`,
label `HXTOOLS`, on its own virtio-scsi controller) when the node has the
image. When a viewer opens, no tools answer and the QEMU guest agent runs,
the node installs them (`guest_tools_auto_install`): Windows guests get the
MSI from the CD through `guest-exec` (Windows Installer, removable like any
package). Linux guests install the package for their distribution from the CD:
`linux/x86_64/horcrux-guest-tools.{deb,rpm,apk}` (built with nfpm by
`ci/build-guest-tools-pkgs.sh`; each holds the static agent, the config file
kept on upgrade, the systemd unit and the OpenRC script; depends on `ffmpeg`;
not enabled by the package, the node does that; removal stops and disables
it under either init). Gentoo uses the `app-emulation/horcrux-guest-tools`
ebuild. The CD also carries the loose static agent and service files
(`linux/`) for other distributions.

## 4.2 Same-host frame ring (C2d)

When the viewer runs on the node that runs the VM, frames skip encode and
decode: the guest tools write raw pixels into shared memory and the native
viewer copies them out. Designed from first principles for Horcrux; no code
or layout is taken from any other shared-memory frame transport
(`crates/horcrux-guest-proto/src/ring.rs`).

- Device: every console VM gets `-object memory-backend-file,id=hxfbmem,
  size=<shm_frames_size_mib>M,mem-path=<shm_frames_dir>/horcrux-frames-<vm>,
  share=on` and `-device ivshmem-plain,memdev=hxfbmem,id=hxframes` when
  `[console] shm_frames` is on (default on; size a power of two, default
  128 MiB = three 3840x2160 frames; `shm_frames_slots` 2-8, default 3;
  directory default `/dev/shm`, a hugetlbfs mount works too). The node
  creates the file root-only (0600) and writes the header before QEMU
  starts, removes it when the VM stops, and never touches it otherwise.
- Layout: 4 KiB header (magic `HXFRAME1`, version, region size, slot count,
  wanted fps, slot offset/stride, cursor offset, `latest = seq << 8 | slot`,
  reader clock, reader slot, reader fps, writer heartbeat/state/info), a
  cursor slot (256-byte header + up to 256x256 BGRA) and the frame slots
  (256-byte header: `seq_begin`, `seq_end`, size, stride, DRM fourcc, flags,
  capture/publish times and the reader clock copied at publish, then the
  pixels). Little-endian, every shared field a 32/64-bit atomic.
- Consistency: the writer sets `seq_begin = n`, writes pixels and fields,
  `seq_end = n`, then `latest`; the reader accepts a copy only when both
  sequence numbers equal `n` before and after it. The writer never reuses
  the slot named by `latest` or `reader_slot`, so with three slots a reader
  that keeps up never retries.
- Demand-driven: the viewer stamps its CLOCK_MONOTONIC into the header on
  every poll; the guest tools capture only while that stamp moves
  (`shm_reader_timeout_ms`, default 2 s) and stop otherwise, so an idle
  ring costs nothing. A stamp left behind by a viewer that went away does
  not count.
- Guest side: Linux maps BAR 2 through sysfs (`resource2_wc`,
  write-combined, `shm_write_combine`: through the uncached mapping a
  1280x800 frame took 65 ms to write on an AMD host, write-combined 2.7 ms) and captures with FFmpeg kmsgrab
  or x11grab as raw BGRX; Windows uses the virtio-win IVSHMEM driver
  (`IOCTL_IVSHMEM_REQUEST_MMAP`, write-combined) and DXGI Desktop
  Duplication. Capabilities report `shm_frames`.
- Trust: each side checks every size the other wrote against the slot
  before copying, so a hostile guest can only produce wrong pixels.

## 4.3 Local viewer socket (C2d)

The native viewer (`horcrux-viewer`, `crates/horcrux-viewer`, USE flag
`viewer` of app-emulation/horcrux) signs in with a Horcrux account and asks
for a local ticket: `POST /api/console/<vm>/hxc/local-ticket {uid, profile?}`
(same RBAC as any console ticket: VM.Console, input only with
VM.Console.Input). The ticket is single use, short lived and bound to the
viewer's Unix uid. The viewer connects to `[console] local_socket` (default
`/run/horcrux/console.sock`); the node reads the peer's uid (SO_PEERCRED),
redeems the ticket and answers `WELCOME` with the frame ring's file
descriptor attached (SCM_RIGHTS), so the ring file itself stays root-only.
Framing is the guest-tools framing (`len u32 LE`, `kind u8`, payload;
`crates/horcrux-guest-proto/src/local.rs`); input uses the WebRTC data
channel encodings (`keys` JSON, `input` binary motion, `pad` 16-byte
gamepad, `ctl` ping), cursor and layout come back as JSON. Keyboard and
absolute pointer go through QEMU's D-Bus input like the WebRTC path; raw
relative motion and gamepads go to the guest tools. Sessions appear in the
console session list with `video_source = shm` and are audited (start, end,
refused tickets).

The viewer window (winit + softbuffer, Wayland or X11, no GPU needed) shows
the newest ring frame scaled to fit, sends keyboard and mouse, grabs the
pointer for raw relative motion (Ctrl+Alt+`grab_key`, on by default for
the `gaming` profile), toggles fullscreen (Ctrl+Alt+`fullscreen_key`) and
forwards up to four evdev gamepads in the W3C standard layout. Every value
is a setting (`~/.config/horcrux/viewer.conf`, flags override).
`horcrux-viewer measure` is the same reader without a window (tests and
latency runs).

## 5. Security model

- Only authenticated Horcrux users (password + 2FA/SSO per account policy)
  obtain a **console ticket**: single guest, single session, short lifetime
  (default 60 s to redeem), bound to the user and the client's signalling
  connection.
- RBAC privileges: `VM.Console` (view), `VM.Console.Input`,
  `VM.Console.Clipboard`, `VM.Console.Files`, `VM.Console.USB`,
  `VM.Console.Audio.Mic`; container and host-desktop equivalents. Clipboard,
  file and USB redirection are per-guest settings, default off for shared
  guests and on for a user's own desktop/gaming VM (configurable).
- Media and data are encrypted with DTLS-SRTP/DTLS; the certificate
  fingerprint travels over the authenticated signalling channel, so a relay
  sees ciphertext only.
- Audit events: session start/stop (user, source address, path direct/relay),
  clipboard/file transfers (sizes, not content), USB attach, privilege denials.
- Guest tools talk to the host only over virtio-vsock/virtio-serial with a
  per-guest key provisioned by Horcrux; they never receive host or user
  credentials. A compromised guest can only affect its own session.
- The relay (TURN) authenticates with short-lived credentials minted per
  session; it is off by default on a standalone machine until WAN access is
  enabled, and it never decrypts.
- Optional session recording (C5) is opt-in per guest and audited.
- Cluster (C4): a session carries a **resume grant** (who, which guest,
  which rights, which node signed the user in), signed with a key derived
  from the cluster's service secret (never usable as an API token), valid for
  `cluster.resume_window_secs` and renewed over `ctl` while the session runs.
  It buys a new ticket on whichever node runs the guest after a failover or
  migration, without a new sign-in (the node that signed the user in may be
  the one that failed). The serving node never grants more than its own
  view of the user (disabled account or no VM.Console there = refused). A
  session an administrator stops has its grant revoked on every member;
  forged, expired and revoked grants are refused and audited.

## 6. Latency budget and targets

| Path | Target | Budget (gaming profile, 240 Hz) | Measured (2026-11-20, unloaded node, details below) |
|---|---|---|---|
| Same host, raw frames (ivshmem) | < 8 ms frame-to-viewer | capture 1-2 ms, copy 1 ms, present up to 1 frame | **met**: median 2.0 ms, p95 4.0 ms at 120 fps; median 2.7-2.8 ms, p95 3.7 ms at 60 fps (1280x800, without window present) |
| LAN, encoded | < 20 ms click-to-photon | input 1 ms, game frame 4 ms, capture 1 ms, encode 2-4 ms, network 1-2 ms, decode 2-4 ms, present 4 ms | guest half only: keystroke to encoded frame at the node median 16.5 ms (60 fps, software x264 in a 2-vCPU guest); full path needs GPU hardware |
| WAN | LAN + RTT + jitter buffer | adaptive bitrate fits the uplink; FEC instead of retransmission when RTT is high | C3 |
| Desktop profile, LAN | < 50 ms, text lossless within 500 ms of last change | | **met**: keystroke to picture in the browser on an idle 4-core, 8-thread laptop (load ~1) median 43.4 / 47.3 / 47.2 ms in three runs, p90 48.7-50.0 ms, max 56 ms, none of 90 keystrokes held; on a shared build host (load 3-7) median 41.6-45.7 ms, p90 51-61 ms, none of 150 over 500 ms (was 64.6 / 66.0 ms before the QEMU display poll fix, and 7-20 % of keystrokes at ~1 s before the settle frame); QEMU display poll 120 Hz, frame bursts of 2, settle frame, host software encode, no tools (details: "Measured: QEMU display poll rate" and "Measured: settle frame") |

Measured numbers per path go into this table and into the GeForce NOW
comparison in docs/design/gaming-vm.md section 14 as phases land. Tests measure
with a colour-flip probe in the guest and the client's frame timestamps.

### Measured in C1 (no guest tools, software x264, headless Chromium client)

Source: `horcrux-api/tests/hx_console_e2e.sh` (CI workflow `hx-console-e2e.yml`)
and `crates/horcrux-vm/tests/hxc_dbus_e2e.rs`, single standalone node, QEMU 10.2
with KVM, client and node on the same host (loopback ICE). Input-to-picture is
the time from the client sending an input event until a decoded frame whose
pixels changed (more than 3 pixels moved by more than 64 levels, so lossy
re-encoding does not count) reaches the page; pointer and click samples watch
the whole picture at full resolution.

| Measurement | Result | Conditions |
|---|---|---|
| Data-channel round trip | 2-7 ms | every run |
| Server encode, 1024x768 / 1280x800 software x264 (`ultrafast`, `zerolatency`, no B-frames) | median 14-31 ms on a lightly loaded host; 108 ms when the 8-core host ran at load 22-30 | `encode_ms_avg`, last 60 frames |
| Standalone FFmpeg probe, same settings, 1024x768 | median 15.3 ms | same host, idle-ish |
| Keystroke to picture, boot loader (pre-OS, 640x480) | median 104-168 ms (min 75 ms) | shared CI host, load 12-30 on 8 cores |
| Keystroke to picture, Linux console (1280x800) | median 73-147 ms (min 66 ms) | same |
| Pointer move / click to picture, Linux | median 85-375 ms (min 51 ms); seconds when the host was saturated | same; includes the guest kernel and `od` printing the event |
| Keystroke / absolute pointer to picture, Windows Setup (1024x768, no tools) | median 571 / 259 ms | same host at load 17-20 while Windows Setup itself was busy |
| Keyframe/noise false positives | 0 (view-only user's input: 0 picture changes, server counters `keys_in = pointer_in = 0`) | after the pixel-delta detector |

Reading: the transport (2-7 ms) is not the problem; the measured totals on the
shared CI host are dominated by host CPU contention (software encode and
headless software decode compete with other CI jobs). The desktop-profile LAN
target (< 50 ms) is NOT yet shown: it needs a run on an unloaded node and
hardware encode (VA-API/NVENC, code paths present, untested without a GPU
runner). These rows are rewritten when the C2 latency run on dedicated
hardware lands.

### Measured in C2 part 1 (guest tools, in-guest encode, port level)

Source: `crates/horcrux-guest-tools/tests/linux_guest_e2e.py` (CI workflow
`guest-tools.yml`), Alpine 3.24 guest with 2 vCPUs under KVM (QEMU 8.2), the
static agent from the tools CD, the test acting as the node on the
`<disk>.hxgt.sock` socket. No WebRTC and no client decode in this row: it
measures the guest half of the path (input injection, guest reaction,
capture, encode, virtio-serial) that the guest-tools session forwards
without transcoding.

| Measurement | Result | Conditions |
|---|---|---|
| Keystroke (tools' uinput keyboard) to an encoded frame carrying the guest's reaction (whole-screen reverse video), at the node | median 15.6 ms, p95 29.4 ms, 40/40 keystrokes | 1280x800, 60 fps fixed rate, software x264 in the guest (`ultrafast`, `zerolatency`, CBR 2 Mbit/s), 0 detector hits in 2 s without input |
| In-guest encode time per frame (agent-reported) | median 2.1 ms, p95 2.3 ms | same; mostly-static console content |
| Keyframe on request | 430-490 ms | the FFmpeg CLI encoder restarts for an IDR (hardware MF/NVENC encoders force one in-stream) |

Reading: at 60 fps half a frame period (8.3 ms) is the expected average wait
for the next capture, so the guest half costs about one frame period.
240 Hz gaming capture, hardware encode in the guest and the browser half
(decode, present) of this path are measured in C2b with a Windows guest and
on GPU hardware.

### Measured in C2b (guest tools, full path: guest encode -> node -> WebRTC -> browser)

Source: `horcrux-api/tests/hx_console_guest_e2e.{sh,py}` (CI workflow
`hx-console-guest-e2e.yml`), VMs created through the API on a single node,
QEMU 10.2 with KVM, headless Chromium on the same host, software decode.
Keystroke to picture = from the client sending the key until a decoded frame
whose pixels changed. No GPU anywhere: the guests encode in software.

| Measurement | Result | Conditions |
|---|---|---|
| Keystroke to picture, Debian 13 console, guest tools (FFmpeg kmsgrab + x264 in the guest) | median 76-101 ms, p90 151-178 ms (16/16 per run, 2 runs) | 2 vCPUs, 1280x800, shared rw-man host with other CI jobs |
| Keystroke to picture, Windows 11 text field (Notepad / Run box), guest tools (DXGI duplication + Media Foundation software H.264) | median 189-195 ms, p90 231-614 ms, fastest 3.5-29 ms (every keystroke seen, 3 runs) | 4 vCPUs, 1280x800, a minute after the tools were installed (Windows still busy: search indexing, first-logon tasks), same shared host |
| In-guest encode time per frame, Windows (agent-reported) | 24-64 ms |
| Absolute pointer + button to picture (QEMU tablet, desktop selection rectangle) | 497-617 ms | same Windows guest |
| Guest audio | ~100 Opus packets/s received by the browser (getStats), non-zero audio energy | HDA sound card, WASAPI loopback | Media Foundation's software MFT on 4 vCPUs |
| Data-channel round trip | 2 ms | |

Reading: the fastest samples (a few ms to 29 ms) show the path itself
adds little; the
medians are dominated by software encode inside a 4-vCPU guest and by the
shared CI host, not by the transport. The < 20 ms LAN gaming target needs a
GPU encoder in the guest (NVENC/AMF/QSV, code present, untested without GPU
hardware) and an unloaded node.

### Measured in C3 (WAN paths under netem, software x264, headless Chromium)

Source: `horcrux-api/tests/hx_console_wan_e2e.{sh,py}` (CI job
`hx-console-wan-e2e` in `hx-console-e2e.yml`), Alpine guest under KVM
(QEMU 10.2), the browser in its own network namespace behind a veth link
shaped with netem on both ends (half the RTT each way, loss each way, rate on
the video direction with a ~100 ms queue). Keystroke to picture as in C1
(Linux console, 1280x800, 14 keystrokes per path). Run on a shared 8-core
build host (load 4-6) on 2026-11-20; 85/85 checks passed.

| Path (netem) | Keystroke to picture median / min / p90 | ICE RTT | Lost / NACKed packets | Jitter buffer | Link estimate -> target |
|---|---|---|---|---|---|
| LAN direct, link adaptation off | 66 / 46 / 85 ms | 1 ms | 0 / 0 | 4 ms | fixed 4 Mbit/s |
| LAN direct, adaptation on | 86 / 71 / 477 ms | 1 ms | 0 / 0 | 24 ms | 4.4 Mbit/s -> 3.8 Mbit/s 1280x800@30 |
| Relay (TURN/UDP), 20 ms RTT | 110 / 89 / 120 ms | 21 ms | 0 / 0 | 33 ms | 4.3 -> 3.6 Mbit/s |
| Relay UDP, 50 ms RTT, 1% loss | 160 / 108 / 297 ms | 51 ms | 7 / 8 | 37 ms | 4.1 -> 3.9 Mbit/s |
| Relay UDP, 100 ms RTT, 2% loss | 273 / 176 / 862 ms | 101 ms | 9 / 10 | 52 ms | 4.6 -> 3.7 Mbit/s |
| Direct UDP blocked -> automatic relay fallback, 40 ms | 170 / 106 / 727 ms | 41 ms | 0 / 0 | 24 ms | 4.5 -> 4.2 Mbit/s |
| All UDP blocked -> relay over TCP, 40 ms | 130 / 98 / 680 ms | 41 ms | 0 / 0 | 20 ms | 4.2 -> 4.0 Mbit/s |
| Relay, 3 Mbit/s link, 40 ms, screen flooded | 168 / 89 / 872 ms | 42 ms | 1 / 1 | 69 ms | 0.4-2.6 Mbit/s -> 2.3 Mbit/s, 6 fps decoded |
| Relay, uplink setting 1 Mbit/s, 20 ms | 311 / 96 / 895 ms | 22 ms | 0 / 0 | 14 ms | capped at 1.0 Mbit/s 1280x800@19 (limit `uplink`) |

Reading:
- Every path works end to end, including UDP-blocked networks (TURN over TCP)
  and automatic fallback; the relay forwards ciphertext only and its
  per-session allocations are gone 0.5 s after the page closes (client `bye`).
- Total = LAN total + the added RTT + a larger jitter buffer; loss is
  repaired by NACK/RTX (`nack_history_packets`) at the cost of one RTT.
- Link adaptation costs latency today: the host encoder is the FFmpeg CLI,
  which cannot change bitrate, size or frame rate in-stream, so a new target
  restarts it (with hysteresis: new size/fps, or bitrate -30% / +50%) and the
  restart costs a keyframe and a few hundred ms; the p90 spikes in the table
  are mostly those restarts plus software encode under host load. In-stream
  rate control (encoder library API instead of the CLI; guest tools already
  restart their own encoder in place) is the fix, listed under C3 open items.
- The TWCC estimate is conservative when software encode is CPU-bound and the
  screen is flooded (estimate swings 0.15-2.6 Mbit/s): decoded frame rate
  drops to about 6 fps rather than the picture freezing. Not a GPU-encoder
  number; GPU encode and a real WAN (not netem) remain to be measured.
- FEC is not in place yet: str0m 0.25 has no ULPFEC/FlexFEC sender, so loss
  costs a retransmission RTT (see C3 open items).
- Superseded by the C3b rows below (in-stream encoder rate, FlexFEC,
  playout delay, pacer timing).

### Measured in C3b (in-process encoder, FlexFEC, desktop client)

Same harness and host as C3 (`hx_console_wan_e2e.{sh,py}`, KVM, Chromium in a
netns behind netem), run on 2026-11-20; every check passed.

| Path (netem) | Keystroke to picture median / min / p90 | Notes |
|---|---|---|
| LAN direct, link adaptation off (fixed 4 Mbit/s) | 64.8 / 42.3 / 83.1 ms | libx264 in process |
| LAN direct, adaptation on | 66.8 / 37.8 / 74.8 ms | 1 encoder for the session, rate changed in-stream (C3: 86 / 71 / 477 ms) |
| LAN direct, adaptation on, FFmpeg CLI encoder (`x264_in_process = false`) | 92.0 / 57.7 / 113.1 ms | 4 encoder restarts in the same run |
| LAN direct, browser jitter buffer (`low_latency_playout = false`) | 111.9 / 76.8 / 778.5 ms | 4 of 14 keystrokes wait 560-780 ms in the browser |
| Relay UDP, 100 ms RTT, 2% loss, no FEC | 171.6 / 136.2 / 294.6 ms | 16 lost, 18 NACKs, jitter buffer 57 ms |
| Relay UDP, 100 ms RTT, 2% loss, FlexFEC | 162.5 / 133.6 / 185.1 ms | 121 repair packets (~4%), jitter buffer 9 ms |
| Relay UDP, 100 ms RTT, 5% loss, no FEC | 240.4 / 132.1 / 469.1 ms | 34 lost, 42 NACKs, jitter buffer 107 ms |
| Relay UDP, 100 ms RTT, 5% loss, FlexFEC | 157.4 / 139.3 / 577.8 ms | 142 repair packets, 28 packets rebuilt by the browser over both FEC runs, jitter buffer 9 ms |
| Desktop client, LAN direct | 42.4 / 30.7 / 53.5 ms | headless `horcrux-console`, libavcodec decode, 1280x800 (before the pacer fix: 58.6 / 42.5 / 68 ms) |
| Desktop client, relay, 50 ms RTT | 96.5 / 70.1 / 104.5 ms | (before the pacer fix: 111 / 102 / 123 ms) |

Reading:
- Link adaptation no longer costs latency: the median with adaptation is
  within 2 ms of the fixed rate (target was 5 ms) and the p90 spikes are gone.
  Three causes were found and fixed: the FFmpeg CLI restart per bitrate change
  (now libx264 through its library API, `x264_encoder_reconfig`, rate and IDR
  in-stream; only a new picture size restarts it), the browser's jitter
  buffer (the RTP playout-delay extension 0/0 makes it render each frame on
  decode, setting `low_latency_playout` per profile) and str0m's pacer
  needing one timeout per released packet, which cost a ~1 ms tokio timer
  tick each (a 15-packet frame left ~15 ms late); due timeouts are now
  handled inline.
- FlexFEC turns most single losses into no-wait repairs: the browser's
  jitter buffer stays at ~9 ms instead of 57-107 ms and the 2% p90 drops from
  295 to 185 ms. A second run of the FEC paths gave 161.9 / 192.8 ms (2%, 11
  packets rebuilt) and 162.2 / 191.4 ms (5%, 22 rebuilt). When two losses hit
  one repair set a retransmission is still needed (the 578 ms p90 of the
  first 5% run); a higher `fec_overhead_percent` (default 25) trades
  bandwidth for that tail. The wire format is
  `flexfec-03` (draft-ietf-payload-flexible-fec-scheme-03), which is what
  browsers parse under that name; the e2e reads the browser's own WebRTC log
  and fails if a repair packet is discarded or nothing is rebuilt.
- Sample sizes are small (14-30 keystrokes per path on a shared host): read
  differences under ~10 ms as noise. A full run of every path the same day
  gave LAN 58.6 (adaptive) / 54.3 ms (fixed), 2% loss 180.4 -> 165.0 ms with
  FEC (p90 289 -> 239), 5% loss 168.4 -> 156.1 ms (p90 461 -> 276).
- The desktop client's numbers drop when the host is loaded right after the
  screen-flood paths (one run: 159 / 287 ms medians at a reduced 850x532
  target); the rows above are from a run on a quieter host.

### Measured in C2d (same host and host encode, unloaded node)

Conditions: one x86 laptop-class node (12 threads, 15 GiB), idle apart from
the test (load average 0.5-1.6 during every run); tests in an Ubuntu 24.04
container with KVM, QEMU 8.2.2; Alpine
3.24 guest with 2 vCPUs, 1280x800 console. Sources:
`crates/horcrux-viewer/tests/shm_guest_e2e.py` (ring path, guest tools
writer, `horcrux-viewer measure` reader), `crates/horcrux-guest-tools/tests/
linux_guest_e2e.py` (guest encode) and `horcrux-api/tests/hx_console_e2e.sh`
(host encode, real horcrux-api, headless Chromium client). All three also
run in CI (`guest-tools.yml`, `hx-console-e2e.yml`) on the shared runners,
whose numbers are higher under load.

Frame-to-viewer = guest capture-to-publish (guest clock) + publish-to-seen
(host clock: the guest copies the reader's clock stamp into each slot) +
the viewer's copy out of the ring. Keystroke-to-frame = QMP key event to
the first frame in the viewer with more than 3 pixels changed by more than
64 levels (the C1 detector); the stimulus switches the whole console to
reverse video, and 3 s without input before each series produced 0
changed frames.

| Measurement | Result | Conditions |
|---|---|---|
| Ring frame-to-viewer, 120 fps | median 1.99 ms, p95 3.97 ms (capture->publish 1.26, publish->seen 0.25, copy 0.42) | 930 frames in 8 s (119.8 fps), virtio-vga, write-combined BAR |
| Ring frame-to-viewer, 60 fps | median 2.84 / 2.73 ms, p95 3.65 / 3.72 ms | std VGA / virtio-vga, 59.2 fps |
| Keystroke to raw frame in the viewer (QEMU keyboard, no encode) | median 24.4 ms (min 15.6, p95 28.7) at 120 fps; 32.6-34.2 ms (min 23.8) at 60 fps | includes the guest's own reaction (shell + console redraw) and on average half a capture period |
| Keystroke to encoded frame at the node (guest tools: uinput keyboard, in-guest kmsgrab + x264) | median 16.5 ms, p95 19.8 ms, 40/40 | 60 fps, CBR 2 Mbit/s, encode median 2.1 ms |
| Keystroke to picture in the browser, host encode (no tools) | median 95.3 ms (min 64.5, max 197.7), 10/10 | QEMU D-Bus display, software x264 encode 13.3 ms average, data-channel RTT 2.8 ms, headless Chromium software decode |
| Keystroke to picture in the browser, host encode, per stage (C2d follow-up probe, 30-40 keystrokes per run, 4 runs) | median 54-73 ms total: node input -> QEMU 1.4-2.7 ms, QEMU injected -> first display update 26-36 ms (spread 3-50 ms), update -> encoder 0.9-1.9 ms, encode 5.4-10.8 ms, encoded -> sent 0.1-0.2 ms, sent -> last packet in the browser 4-5 ms typical (half RTT 0.5-1.6 ms), decode 0.8-1.8 ms, compositor hand-off 1-4 ms, frame callback 5-11 ms after presentation | shared 16-core runner host (load 5-11, test capped at 4-6 CPUs), QEMU 10.2.1, std VGA, Alpine console; pacing off vs on made no difference (median 60.4 vs 63.4 ms); the 95 ms row above was a 10-keystroke run without the probe |
| Keystroke to raw frame in the viewer, QEMU keyboard vs guest tools' uinput keyboard (same run) | median 36.3 vs 35.8 ms (min 25.1 vs 24.8, p95 45.8 vs 89.1), 30/30 each | 120 fps ring capture (111 fps delivered), release viewer, same shared host (load 6-8, 6 CPUs) |
| Guest sound to the browser (QEMU D-Bus audio, no tools) | 778-779 Opus packets in 8 s while the guest played a 440 Hz tone, browser `totalAudioEnergy` +0.54-0.59 (0 before), audio level 0.27-0.30 | Alpine + alsa-utils `speaker-test`, intel-hda, 10 ms Opus frames |
| Pre-OS keystroke / pointer move / click to picture, host encode | median 127 / 446 / 370 ms | boot loader 640x480; pointer and click include the guest kernel and `od` printing the event |
| Windows ring writer, ring frame-to-viewer (Server 2022 eval guest, virtio-win IVSHMEM driver 100.76.104.16100, DXGI duplication, `horcrux-viewer measure`) | median 6.5 ms, p95 11.9 ms (capture->publish 5.5, publish->seen 0.32, copy 0.67); 592 frames in 14 s (42 fps, desktop redrawn by a ~56 fps GDI animation; idle desktop ~2 fps) | 1024x768 raw BGRX, 2 vCPUs, std VGA, guest in a container with KVM; writer 0.5-2.7 ms per frame to the BAR (write-combined and uncached mappings showed no difference here) |

Reading:
- The ring path meets its target with room to spare: at 120 fps a frame
  reaches the viewer about 2 ms after the guest captured it. Window
  presentation adds up to one display refresh on top (not in these
  numbers: the measuring reader has no window).
- Keystroke-to-picture on the ring path is dominated by the guest, not the
  transport: after half a capture period (4-8 ms) the remaining 16-26 ms
  are the input path, the guest shell and the console redraw. Keys now go
  through the guest tools' uinput keyboard while the tools run (QEMU input
  before they start, and always for the Windows secure desktop); measured
  side by side on the same guest the two input paths are equal (36.3 vs
  35.8 ms median). The earlier 16.5 ms tools figure counts to an encoded
  frame at a different detector and is not comparable.
- Host encode, per stage (probe: the node stamps input, injection, the first
  display update, encode and send and sends them with the frame; the page
  adds receive, decode and presentation from requestVideoFrameCallback):
  the largest single stage is QEMU injected -> first display update,
  26-36 ms median with a 3-50 ms spread. That is the guest's own reaction
  (~15-20 ms, see the ring rows) plus 0-30 ms waiting for QEMU's display
  refresh timer: `ui/console.c` polls a std VGA/cirrus/qxl display every
  30 ms (GUI_REFRESH_INTERVAL_DEFAULT) unless a listener asks for another
  interval, and the D-Bus listener never does. Encode (5-11 ms software),
  network (4-5 ms on loopback), decode (1-2 ms) and the node's own steps
  (~3 ms) add ~15-20 ms; the browser's frame callback lands 5-11 ms after
  presentation (headless Chromium's frame clock, not seen by a user).
  Zero playout delay (`playout-delay` extension, `jitterBufferTarget = 0`)
  was already on; pacing off changed nothing on a LAN. On a busy shared host
  the medians were 54-73 ms; the QEMU display poll fix and the settle frame
  (next two subsections) brought them under the 50 ms target.
- Write-combining matters on AMD hosts (guest memory types honoured): an
  uncached BAR mapping took 65 ms per 1280x800 frame (14 fps), write-
  combined 2.7 ms. kmsgrab does not hold its frame rate once copy-out is
  faster than the frame period (376 frames/s asked for 120 starved the
  guest), so raw capture caps its output with `-fpsmax`.

### Measured: QEMU display poll rate (2026-11-21)

Where the host-encode time went (per-stage probe of `hx_console_e2e.sh`,
`HXC_LAT_SAMPLES=30`, std VGA, Alpine 1280x800 text console, desktop
profile at 30 fps): of 60-66 ms keystroke-to-picture, 31-35 ms was "QEMU
injected the key -> first D-Bus display update". QEMU polls display devices
that do not report their own changes (std VGA, cirrus, QXL in VGA mode,
virtio-vga before its driver loads) from its gui timer, every 30 ms for a
D-Bus listener (`GUI_REFRESH_INTERVAL_DEFAULT`; only the GTK, SDL, VNC and
SPICE displays set their own interval), so on top of the guest's own ~15 ms
reaction a change waited 0-30 ms. No QEMU release or master (checked
v11.1.3 and master 2026-11-20) lets a D-Bus client change it; the `UIInfo`
refresh rate on master is guest-facing (EDID) and refuses exactly these
devices.

Fix, two parts:
- QEMU: an optional `RefreshRate` property (millihertz) on the client's
  `org.qemu.Display1.Listener`, read when the listener registers and
  followed on PropertiesChanged, turned into that listener's update
  interval like the GTK display does. Carried as a patch in the Horcrux
  overlay (`gentoo/app-emulation/qemu`, ::gentoo 11.1.3 ebuild + patch,
  revision -r100; the binhost builds it). QEMU builds without it ignore the
  property, so nothing else changes on them.
- Node: the listener offers `display_poll_hz` of the session's profile
  (desktop 120, gaming 240, console 60; 0 = QEMU's default). The faster
  poll then exposed a second wait: when a poll catches the guest mid-draw,
  that partial frame used up the 30 fps slot and the completing frame
  waited a whole frame interval. The encoder's cap is now a token bucket
  (`frame_burst`, desktop/console 2, gaming 1): same average rate, but the
  completing frame leaves at once.

Same host (shared 16-thread build host, load 5-11 during the runs; Ubuntu
24.04 container with KVM, 4 CPUs; QEMU 11.1.3 built from the release
tarball, stock vs patched), interleaved, 30 keystrokes per run:

| Setup | Keystroke to picture, median (min-max) | QEMU injected -> display update, median | Node total (input -> frame sent) |
|---|---|---|---|
| Before: stock QEMU, `frame_burst` 1 (two runs) | 66.0 (40.8-107.5) / 64.6 (44.4-94.0) ms | 33.9 / 34.1 ms | 45.0 / 45.5 ms |
| Stock QEMU, `frame_burst` 2 (two runs) | 65.5 / 65.4 ms | 32.6 / 33.1 ms | 43.5 / 44.5 ms |
| Patched QEMU, `display_poll_hz` 0 (= QEMU default, two runs) | 58.5 / 59.9 ms | 31.2 / 35.0 ms | 41.2 / 44.0 ms |
| Patched QEMU, 120 Hz, `frame_burst` 1 (two runs) | 49.0 / 50.2 ms | 18.6 / 16.8 ms | 28.0 / 27.4 ms |
| **After (defaults): patched QEMU, 120 Hz, `frame_burst` 2 (two runs)** | **47.6 (31.7-1050.8) / 49.9 (31.5-1135.1) ms** | **17.1 / 16.4 ms** | **27.2 / 29.2 ms** |
| Patched QEMU, 120 Hz, `max_fps` 60 / 120 (strict gap) | 45.2 / 44.1 ms | 17.9 / 17.0 ms | 27.0 / 27.1 ms |

Reading:
- QEMU injected -> display update drops by 16-18 ms (median), and the
  keystroke-to-picture median by 15-17 ms, to just under the 50 ms desktop
  target. 240 Hz polls gave nothing over 120 Hz (14.1 vs 13.7 ms in the
  same series): the rest is the guest's own reaction.
- The bucket matters for the samples whose first update came within 12 ms
  of the key (the guest still drawing): with a strict 30 fps gap they took
  65-75 ms median, with `frame_burst` 2 44-55 ms. How often that happens
  varies by run (0-14 of 30 samples): in the interleaved series above the
  median gain was about 1 ms; an earlier series of strict-gap 120 Hz runs
  with many such samples had medians of 57-61 ms.
- The ~1.1 s maxima in some runs were a browser rendering effect, found and
  fixed afterwards: see "Measured: settle frame".
- Remaining budget at the median: guest reaction ~15 ms, encode 6 ms, node
  bookkeeping ~3 ms, network + decode ~7 ms, browser present and frame
  callback ~8 ms.

### Measured: settle frame (2026-11-22)

With the poll fix, 2-6 of every 30 keystrokes (7-20 %) still took ~1.05 s,
so p90 was up to 1049 ms while the median looked fine. A frame trace (trace
target `hxc_frames`: input, display update, submit, send) lined up with the
page's stages showed the same picture every time: the node sent the frame
that caught the guest mid-draw and the frame that completed it 6-18 ms
apart, 25-60 ms after the key, the browser received both at once
(`first_receive_ms` 16-48 ms), and the change appeared only with the next
frame the node sent, the idle refresh one second later (with
`idle_refresh_fps` 4 the outliers became ~300 ms). The FFmpeg program
encoder showed it as well, so it is not the in-process encoder. Chromium's
WebRTC renderer holds a frame that arrives sooner than the stream's recent
pace until a newer one comes; after a still screen two frames a few ms
apart are exactly that. Two frames back to back became common once QEMU
polled at 120 Hz and the frame cap allowed bursts, which is why the earlier
30 ms poll with a strict gap never showed it.

Fix (node, every browser): `settle_frame` (per profile, default on;
fixed-rate profiles send every frame anyway): one frame interval after the
last frame
of a change the picture goes out once more, so a held frame is always
pushed out at once. Costs one small frame (~1 KB on a text console) per
change. The page now reports `first_receive_ms`, `frames_after_input` and
`timing_age_ms` (how long the node's answering frame sat in the browser
before its picture showed), and `hx_console_e2e` fails when any keystroke
picture waited more than `HXC_HELD_MS` (400 ms) in the browser; with the
setting off that check failed on the 10-key series.

Same shared 16-thread build host (load 3-7 from other jobs during the
runs), Ubuntu 24.04 container with KVM and 4 CPUs, QEMU 11.1.3 built from
the release tarball, `HXC_LAT_SAMPLES=30`, node built from main 2026-11-22:

| Setup | Keystroke to picture, median | p90 | max | Samples > 500 ms |
|---|---|---|---|---|
| Stock QEMU, defaults before the fix (3 runs) | 59.1 / 59.8 / 57.3 ms | 68-71 ms | 75-236 ms | 0 / 90 |
| Patched QEMU, defaults before the fix (6 runs) | 43.2-49.5 ms | 53-1049 ms | 1053-1133 ms | 20 / 180 |
| Patched QEMU, `frame_burst` 1 (2 runs) | 50.5 / 45.2 ms | 70 / 77 ms | 76 / 96 ms | 0 / 60 |
| **Patched QEMU, settle frame (defaults, 5 runs)** | **41.6 / 42.9 / 44.3 / 45.7 / 45.2 ms** | **51-61 ms** | **91-129 ms** | **0 / 150** |
| Patched QEMU, settle frame, `max_fps` 60 strict gap (2 runs) | 40.0 / 48.7 ms | 58-60 ms | 75-79 ms | 0 / 60 |
| Stock QEMU, settle frame (2 runs) | 55.1 / 53.4 ms | 66-69 ms | 78-80 ms | 0 / 60 |

Reading: the desktop target (< 50 ms) is met at the median in every run
with the patched QEMU and the settle frame, and the second-long stalls are
gone (0 of 210 keystrokes over 500 ms with the fix, 20 of 180 without).
A stock QEMU stays around 55 ms (its 30 ms display poll). The host was
not idle: no lab machine was free, so these are shared-host numbers, which
only flatter the idle case. The first three settle runs repeated the
picture only after bursts (frames closer than one interval); the released
rule repeats it after every change, because a 60 fps strict-gap stream
showed the same hold once in 30 keys before the fix.

Idle rerun (2026-11-22): an otherwise idle 4-core, 8-thread laptop (load ~1 during
the runs), same container image, binaries and settings, container capped
at 6 CPUs:

| Setup | Keystroke to picture, median | p90 | max | Samples > 500 ms |
|---|---|---|---|---|
| **Patched QEMU, settle frame (defaults, 3 runs)** | **43.4 / 47.3 / 47.2 ms** | **48.7-50.0 ms** | **51-56 ms** | **0 / 90** |
| Patched QEMU, settle frame off (3 runs) | 47.6 / 47.3 / 47.2 ms | 50.7-51.0 ms | 53-65 ms | 0 / 90 |
| Stock QEMU, settle frame (3 runs) | 53.5 / 53.4 / 50.2 ms | 65-66 ms | 69-82 ms | 0 / 90 |

Per stage (median of the settle runs): node 28-30 ms (QEMU injected ->
display update 19-20 ms, which is the guest's own reaction plus at most one
8 ms poll, encode 4.8 ms, everything else < 1 ms each), network ~3 ms,
decode 0.6 ms, frame callback 10-14 ms after presentation. No keystroke
picture waited in the browser in any run, with the setting on or off: the
hold needs the frame pacing a loaded host produces, so on an idle node the
settle frame costs nothing and changes nothing. The stock QEMU adds its
fixed 30 ms display poll (QEMU injected -> update 30-35 ms).

The pre-OS series (ISOLINUX "boot:" prompt) used to report one median over
letters and Backspace. Letters answer in 23-146 ms; Backspace takes
1.04-1.19 s with QEMU 10.2.1 and 11.1.3 alike, and the node's frame trace
shows QEMU's own display changing ~1 s after the key was injected, so it is
the boot loader's redraw, not the console path (Backspace on the Alpine
console answers like a letter). The e2e now reports the two apart
(`preos_key_input_to_picture`, `preos_backspace_input_to_picture`).

## 7. Standalone machine

One box runs everything: the guest, the broker, the encoder and, if WAN access
is turned on, the TURN relay on a configurable port (UPnP/NAT-PMP mapping is
opt-in; manual port forwarding documented). One GPU: the gaming VM uses
single-GPU hand-over (gaming-vm.md section 2) and the player connects from
another device; two GPUs: the host desktop keeps one and the native viewer shows
the VM locally. No shared storage or second node is assumed anywhere.

## 8. Fallbacks and compatibility

- Pre-OS screens and guests without tools: QEMU D-Bus display source (C1) or
  VNC; nothing requires guest tools to see a guest.
- Browsers without WebRTC H.264/HEVC/AV1 decode get the codec they support or
  VNC.
- Existing console URLs keep working until the new viewer covers them; the UI
  offers "classic console (VNC/SPICE/serial)" as a switch.
- A QEMU without the D-Bus listener `RefreshRate` patch (any distribution
  build) ignores the node's `display_poll_hz` and keeps its 30 ms poll:
  the console works the same, about 16 ms slower per change on polled
  display devices.

## 9. Settings (all with defaults; `[console]` in /etc/horcrux/config.toml, API, UI)

Default profile per guest type; per-profile codec preference order, chroma,
max resolution/refresh, bitrate floor/ceiling, keyframe interval, lossless
refinement delay, QEMU display poll rate (`display_poll_hz`), frame
burst (`frame_burst`) and the repeat after a change (`settle_frame`); ticket lifetime; relay enabled/port/realm/credential
lifetime; UPnP mapping on/off; cluster endpoint (`cluster`: floating
address, interface, DNS name, ARP announcements, holder check interval,
resume window, grant renewal); clipboard/file/USB/mic defaults for own vs
shared guests; audit of clipboard sizes on/off; recording on/off and retention;
native viewer default (window vs fullscreen, vsync); phones and tablets
(`mobile`: touch mode, trackpad speed, tap/drag/scroll thresholds, largest
zoom, key bar, virtual gamepad, data saver caps). No value is baked into
code (owner rule: everything definable).

## 10. Libraries (licence-checked before use)

Candidates, to be confirmed with `cargo deny`/the licence inventory job when
added: webrtc-rs (MIT/Apache-2.0) or libwebrtc (BSD-3-Clause) for transport;
FFmpeg libraries (LGPL-2.1+ build, no non-free) or vendor SDK headers for
encode/decode; Opus (BSD-3-Clause); QEMU D-Bus display interfaces (consumed
over D-Bus, no linking); PipeWire (MIT). Windows guest tools: Windows Driver
Kit APIs (IddCx, HID) are used from Microsoft's documentation; the
Windows-driver-samples repository is MS-PL, which the FSF lists as
GPL-incompatible, so its sample code is not copied into GPL-3.0 guest tools.

Chosen for the Windows guest agent's audio (C2b, checked 2026-11-20 on
crates.io): `opus` 0.4 (MIT OR Apache-2.0, maintained, release 2026-08) over
`opusic-sys` 0.7 (BSD-3-Clause, maintained, release 2026-11), which builds
its bundled libopus 1.6.1 (BSD-3-Clause, Xiph.Org) with cmake and links it
statically, so the agent stays one self-contained exe. Windows-only
dependency: the Linux agent keeps encoding with FFmpeg and the static musl
build does not pull it in. libopus is built without `-fstack-protector` and
`_FORTIFY_SOURCE` (opusic-sys features `no-stack-protector`,
`no-fortify-source`) because their runtime lives in GCC's libssp on
mingw-w64 runtimes before v11; the encoder only reads PCM the agent produced
itself. Rejected: `audiopus_sys` (ISC, last release 2021), `magnum-opus`
(last release 2020). Licence texts: THIRD-PARTY-LICENSES.txt (opusic-sys's
LICENSE is libopus's).

## 11. Phases

| Phase | Content | Proof |
|---|---|---|
| C1 | Console broker in horcrux-api (tickets, RBAC, audit), QEMU D-Bus display source with host encode (VA-API/NVENC/software), WebRTC transport, web client in the Horcrux UI, native viewer window on a Horcrux desktop, input + audio + cursor, `desktop` and `console` profiles, VNC/SPICE/serial fallback switch | e2e in CI on a nested KVM runner: a Linux desktop VM and a Windows VM without tools viewed through a headless browser client; latency probe numbers published; standalone single node |
| C2 | Guest tools (Windows MSI + Linux package): clipboard, resize, multi-monitor, IDD virtual display for headless GPUs, in-guest capture/encode, virtual gamepad, raw input; `gaming` profile; same-host ivshmem raw-frame path | Windows guest in CI with tools installed automatically; same-host latency measured; real-GPU encode listed until a GPU runner exists |
| C3 | WAN: Horcrux TURN relay (standalone node or cluster), adaptive bitrate/resolution fitted to the link, FEC/NACK, Horcrux desktop app (Linux/Windows/macOS) | netem tests at fixed RTT/loss; numbers per path in section 6 |
| C4 | Cluster: endpoint on the cluster name/VIP, redirect to the owning node, reconnect after failover | vmtest HA scenario with a forced failover |
| C5 | File/drive/printer redirection, USB redirection, opt-in session recording | e2e per channel |
| C6 | System containers with desktops; the Horcrux host's own desktop (portals, headless login) | e2e on a desktop edition image |
| C7 | Android/Android TV, iOS/Apple TV clients, touch overlay (required platform since 2026-11-29: every console feature must work on mobile too) | step 1 mobile web client: Chromium Android + WebKit iPhone/iPad emulation in CI against a real guest, plus a real Android phone; steps 2-3 native apps: emulator / iOS Simulator in CI + device |

Mapping to the gaming plan: gaming phase 3 = C1 + C2, gaming phase 4 = C3,
gaming phase 5 includes C4.

### C1 status

Done (on main with this phase): console broker in horcrux-api (60 s tickets
bound to the user and the signalling WebSocket connection, single use;
privileges VM.Console, VM.Console.Input, VM.Console.Clipboard,
VM.Console.Audio.Mic; audit events for session start/end and refused tickets);
signalling on the API WebSocket, which any authenticated user may open while
its broadcast event topics need Sys.Audit on `/`; QEMU D-Bus display source
(`-display dbus,p2p=yes` on every VM, VNC kept alongside); FFmpeg child-process
encoder (VA-API, NVENC, software; H.264 and VP8); str0m WebRTC transport with
the `ctl`, `keys`, `input` and `cursor` channels; web client page and the
"Horcrux Console" choice on the VM console page (`?classic=1` opens the classic
console); `[console]` settings with defaults in config.toml, the API, the
declarative config and System > Horcrux Console in the UI; `desktop` and
`console` profiles; ffmpeg in the ebuilds and package sets (OpenRC and systemd
images alike).

Proven in CI (`hx-console-e2e.yml`, kvm-x86_64 runner, standalone node): first
frame before any OS runs, keyboard at the boot loader, keyboard, pointer moves
and all three mouse buttons reaching a Linux guest kernel without guest tools,
Windows Setup rendering and answering keyboard and absolute pointer input
without tools, ticket binding (wrong connection refused, single use),
view-only user (picture yes, input refused server-side and nothing changes in
the guest), user without VM.Console (403), audit entries, classic noVNC page
next to a live session, settings API and UI. `hxc_dbus_e2e.rs` proves the D-Bus
source alone (frames, keyboard, absolute pointer through vmmouse or USB
tablet, buttons).

Moved to C2: native viewer window on a Horcrux desktop (Wayland), audio
forwarding to the client (QEMU audio is received but not sent), the `clip` and
`console` data channels, and a latency run on an unloaded node. Needs real GPU
hardware: VA-API and NVENC encode (code paths present, only software x264 ran).

### C2 status (part 1, 2026-11-19)

Done:
- Guest tools wire protocol (`crates/horcrux-guest-proto`, section 4.1) and
  the guest-tools port on every console VM (`[console] guest_tools`,
  `guest_tools_port`; virtio-serial, host end `<disk>.hxgt.sock`).
- Broker: connects to the tools when a viewer opens (`guest_tools_wait_ms`),
  asks for in-guest capture + encode with the profile's settings
  (`StartVideo`: fps, CBR low delay, no B-frames, GOP, fixed rate, chroma,
  HDR, intra refresh) and forwards the guest's H.264 access units into the
  WebRTC track without transcoding; its own encoder rests meanwhile and takes
  over again if the tools stop or fail. Keyframe requests go to the guest.
  Re-sends the stream requests when the tools reopen their end.
- Data channels `clip` (VM.Console.Clipboard, `clipboard_max_bytes`), `pad`
  (W3C standard gamepad -> tools), `console` (the VM's serial console; input
  needs VM.Console.Input), `ctl` `resize` (-> tools layout), raw relative
  mouse through the tools under pointer lock, guest Opus audio on a WebRTC
  audio track. The web client has pointer lock for `gaming`, gamepad polling,
  paste -> guest clipboard, guest clipboard -> browser, window-size resize,
  audio playback, the serial text channel.
- `gaming` profile: 120 fps fixed rate by default (up to 360), CBR, no
  B-frames, 2 s GOP; per-profile `fixed_rate`, `chroma` (420/444), `hdr`,
  `intra_refresh`, `guest_capture` settings (config.toml, API, declarative
  config, System > Horcrux Console).
- Linux guest tools (`horcrux-guest-agent`, static musl build; package
  `app-emulation/horcrux-guest-tools` with OpenRC and systemd services):
  FFmpeg kmsgrab (console or any KMS desktop) or x11grab capture, NVENC /
  VA-API / libx264 encode, uinput keyboard + relative mouse + absolute
  pointer + up to 4 gamepads, clipboard (wl-clipboard/xclip) and layout
  (xrandr with CVT-RB modes for any size and refresh) through the active
  graphical session, PulseAudio/PipeWire -> Opus.
- Windows guest tools (same binary for x86_64-pc-windows-gnu, MSI built with
  wixl, service `HorcruxGuestTools` that starts the agent in the active
  console session): DXGI Desktop Duplication (GDI fallback) -> Media
  Foundation H.264 (hardware MFTs = NVENC/AMF/QSV first, Microsoft software
  MFT fallback; low-latency CBR, no B-frames, forced keyframes), SendInput
  keyboard/mouse (scancodes, extended keys, absolute over the virtual
  desktop, raw relative), CF_UNICODETEXT clipboard with a change listener,
  display modes through ChangeDisplaySettingsEx, overlapped I/O on the
  virtio-serial port.
- Delivery: the guest tools CD (`guest_tools_iso`, label HXTOOLS, virtio-scsi)
  is attached to console VMs; with `guest_tools_auto_install` the node installs
  the MSI through the QEMU guest agent when a viewer opens and no tools answer
  (Windows). CI builds the MSI, the static Linux agent and the CD image
  (`guest-tools.yml`, ci/build-guest-tools-{msi,iso}.sh).

Proven:
- Linux, real VM through the virtio-serial guest-tools port
  (`crates/horcrux-guest-tools/tests/linux_guest_e2e.py`, CI `guest-tools.yml`,
  Alpine 3.24 guest with the tools CD, KVM): probed capabilities (kmsgrab,
  software encoder, gamepad, relative mouse; no clipboard/resize claimed
  without a graphical session), in-guest kmsgrab + x264 stream that ffprobe
  decodes at the guest's mode (1280x800, every packet a frame, first packet
  an IDR), keyframe on request, a shell command typed through the tools'
  uinput keyboard, a uinput gamepad and raw relative motion reaching
  /dev/input/mice, keystroke-to-encoded-frame latency (section 6).
- Windows Server 2022 (Windows eval VM, real desktop session, harness
  `crates/horcrux-guest-tools/tests/win_harness.py` speaking the protocol over
  TCP): Hello/caps, 1280x720 30 fps Media Foundation software H.264 that
  ffprobe decodes (181/181 frames, Main profile, no B-frames), keyframe 29 ms
  after the request, damage-only mode (0 packets idle), native size, SendInput
  keyboard incl. extended keys, absolute pointer to the exact pixel, raw
  relative motion (moves the cursor; Windows pointer acceleration scales it,
  which games reading raw input do not see), Unicode
  clipboard both ways without echo, display mode change and restore, MSI
  install -> service in session 0 + agent in session 1, clean uninstall.

### C2b status (2026-11-20)

Done and proven in CI (`hx-console-guest-e2e.yml`, KVM runner):
- Test images: `ci/windows-test-image.py` installs Windows 11 (evaluation
  ISO) unattended with Secure Boot, TPM 2.0, virtio-win drivers and the QEMU
  guest agent but WITHOUT the Horcrux tools (40-60 min once); the image is
  cached per runner in the Docker volume `hxc-win-img`, keyed by both ISOs,
  the answer file and its first-logon script (`IMAGE_VERSION`), so later runs
  only import it. `ci/linux-test-image.py` makes a Debian 13 image (official
  nocloud image + FFmpeg + qemu-guest-agent, no Horcrux tools) in about a
  minute.
- Windows end to end: VM created through the API (q35, OVMF Secure Boot,
  TPM, guest agent, HDA sound, virtio video), disk imported with
  `/vms/:id/import-disk`; the node attaches the tools CD; opening a viewer
  makes the node install the MSI through the guest agent (automatic install,
  recorded as `by: auto`) and the OPEN session links to the tools without a
  reconnect (`guest_tools_retry_secs`); the browser then gets the
  guest-encoded stream (`video_source: guest`, `guest_encoder:
  mediafoundation-software`) over the real virtio-serial port; keyboard into
  the Run box's text field, absolute pointer + button (desktop selection rectangle), raw
  relative motion through the tools, clipboard guest -> browser and browser
  -> guest, the guest's Opus audio track in the browser (getStats audio
  packetsReceived grows ~100/s), resize through the tools (Windows switches
  modes; the stream follows).
- Linux end to end: Debian VM created through the API; `POST
  /api/vms/:id/console/guest-tools/install` (VM.Config; a VM.Console-only user
  gets 403 but can read `GET .../guest-tools`) installs the .deb from the CD
  with apt and starts the systemd unit; audit events for request and
  result; the browser gets the guest-encoded stream (FFmpeg kmsgrab + x264)
  and keystrokes come back in it; the VM console page shows the guest tools
  bar with the Install button.
- deb/rpm/apk packages of the Linux tools (nfpm, `ci/build-guest-tools-pkgs.sh`,
  install-tested in Debian, Fedora and Alpine containers in `guest-tools.yml`)
  on the tools CD under `linux/<arch>/`, next to the Gentoo ebuild.
- New settings: `guest_tools_retry_secs` (in-session re-check, default 5 s),
  `guest_tools_install_timeout_secs` (default 600 s),
  `guest_tools_auto_install_retry_secs` (default 600 s); Windows agent:
  `port_write_max`, `port_busy_wait_ms`, `port_busy_tries`,
  `port_write_timeout_ms`, `port_handle` (set by the service).

Found and fixed by running it on real Windows (the C2 part 1 Windows tests
spoke TCP and ran as an administrator):
- The virtio-serial port admits only administrators and SYSTEM, so the agent
  the service starts as the logged-on user could never open it ("Access is
  denied"). The service now opens the port and hands the agent an inherited
  handle (PROC_THREAD_ATTRIBUTE_HANDLE_LIST, only that handle).
- While the node's end is not connected QEMU throttles the port: writes never
  complete and reads fail with ERROR_NO_SYSTEM_RESOURCES. The agent's writer
  blocked forever and the agent never noticed the node connecting. Writes
  now time out (`port_write_timeout_ms`) and a throttled read counts as "node
  not connected"; large writes are split (`port_write_max`).
- The node's port reader outlived a connection attempt to a silent guest and
  kept QEMU's only chardev connection, so later sessions could not reach the
  tools; the reader now ends with the link.
- msiexec through the guest agent: the quoted MSI path did not survive the
  agent's command line (1619); Debian: `systemctl enable` handed the OpenRC
  script to update-rc.d, which refused it without an LSB header.
- The guest agent pauses for seconds while the MSI installs; the install
  wait now retries until its deadline instead of failing on the first
  timeout.
- With std VGA under UEFI Windows' Basic Display Adapter is fixed to the
  firmware's mode, so resize cannot work; the test VM uses virtio video
  (virtio-win's display driver). Resize on std VGA needs the Horcrux virtual
  display (C2c).
- The browser client kept the old guest size after a guest-side mode change
  (pointer mapping); it now follows the decoded size.

### C2b: Windows guest audio (2026-11-20)

The Windows agent captures the default render endpoint (or the endpoint
named by `audio_source`: an endpoint ID or part of its name) with WASAPI
shared-mode loopback on its own COM thread, converts any mix format (float
or PCM, 8-32 bit, any channel count with speaker-mask downmix, any rate
through a windowed-sinc resampler) to the requested Opus rate and channels,
and encodes CBR Opus (`audio_opus_application`, default restricted low
delay; `audio_bitrate_kbps` when StartAudio leaves the bitrate at 0) in 5-60
ms frames. Loopback delivers nothing while nothing plays, so the stream is
clocked by the wall clock: after `audio_idle_ms` without samples the agent
encodes silence for the elapsed time (at most `audio_max_fill_ms` at once)
and wakes when the next idle frame is due, so the WebRTC track keeps its
cadence. A vanished endpoint or a new default device is reported with a
`Log` message and reopened (`audio_retry_ms`, `audio_device_check_ms`).
`caps.audio` is probed at Hello (an endpoint exists). The conversion logic
is platform-independent and unit-tested on Linux (`src/audio.rs`).

Proven on Windows Server 2022 (eval VM with a QEMU HDA sound card,
`win_harness.py --tests audio,audio-recover`): first packet 97 ms after
StartAudio; 300 packets in 3 s while silent with capture times exactly
10 ms apart (arrival median 10.0 ms, p95 14 ms); every packet 160 bytes
(128 kbit/s CBR); a 1 kHz tone played in the guest session decodes to
1000.0 Hz at -5.97 dBFS (played at -6.02 dBFS) with digital silence before
it; 20 ms frames; nothing after StopAudio; the Windows Audio service
stopped under a running stream -> Log + silence at full cadence, restarted
-> capture resumes.

Still open in C2 (queued as C2c-C2d):
- C2c: done, see "C2c status" below (XInput and attestation signing open).
- C2d: done, see "C2d status" below.
- Needs real GPU hardware: NVENC/AMF/QSV inside a Windows guest, VA-API/NVENC
  inside a Linux guest, HDR, 4:4:4 in hardware encoders, 240 Hz capture.

Driver signing (C2c): the IddCx virtual display and a virtual HID gamepad
are user-mode (UMDF 2) drivers. On x64 Windows a UMDF driver package installs
without test mode when its catalog is signed with a code-signing certificate
the guest trusts (Horcrux can add its own publisher certificate to the
guest's TrustedPublisher/Root stores during the MSI install, guest by guest).
Installing without that per-guest trust, on Windows on Arm, and with
stricter Code Integrity policies needs Microsoft's attestation signing
through Partner Center (Hardware Dev Center), which requires an EV
code-signing certificate. Test-signing mode (bcdedit testsigning) is not an
option for gaming VMs: it needs Secure Boot off, which anti-cheat refuses.
Sources: learn.microsoft.com driver signing policy and code-signing
attestation pages.

### C2c status (Windows guest drivers, 2026-11-20; on main 2026-12-03)

Landed on main 2026-12-03 (a877ff36..d81ff7ce, rebased onto C2b-C2d: the
guest-tools retry link and the same-host viewer ask for virtual monitors by
the same hand-off rule as a browser session). CI before landing:
`guest-tools.yml` run 9765 built both drivers with clang-cl + lld-link
against the pinned WDK (hxidd 23552 bytes, hxpad 10752 bytes), checked the
MSI tables (agent, both .inf/.dll, the `--drivers install|remove` custom
actions) and both DLLs' imports (`FxDriverEntryUm`, no CRT); the same run's
viewer-window job passed again (its e2e asks for a 32 MiB frame ring, which a
CI container's 64 MiB /dev/shm holds); `hx-console-guest-e2e.yml` run 9907
installed that MSI automatically in the Windows 11 test guest through the
guest agent and passed every Windows check (guest-encoded stream, keys,
clipboard both ways, pointer, raw motion, resize, audio). The CI Windows
guest has no passed-through GPU, so `auto` never asks it for virtual
monitors; the three driver tests below ran on the eval VM.

Two user-mode drivers in the Windows guest tools, written from Microsoft's
IddCx, UMDF 2 and HID documentation and the WDK header declarations only
(GPL-3.0-or-later; no Windows-driver-samples code):
`crates/horcrux-guest-tools/drivers/windows/{hxidd,hxpad,include,common}`.

- **hxidd, Horcrux virtual display** (IddCx 1.4, UMDF 2.25, Windows 10 1903+ /
  Server 2022 / Windows 11). One software display adapter (`SWD\HorcruxEnum\HxIdd0`,
  Display class) with 1-16 monitors that exist only while the guest tools ask
  for them. A private control interface (`include/hxdrv.h`, mirrored in
  `src/hxdrv.rs`, size-checked on both sides) sets the monitors and their mode
  lists (any WxH, refresh in millihertz, 240+ Hz) and reports the committed
  mode, swap-chain frames and errors. Monitors can persist across reboots
  (driver setting); the agent puts them back in their requested mode at start
  because Windows picks its own mode for a returning monitor without EDID.
  With `capture = idd` every swap-chain frame is copied on the GPU into a
  named keyed-mutex texture (`Global\HorcruxIdd{id}Frame{generation}`, readable
  by SYSTEM, administrators, interactive and local-service users) that the
  agent opens directly: an alternative to Desktop Duplication.
- **hxpad, Horcrux virtual gamepad** (UMDF 2 HID minidriver under the inbox
  MsHidUmdf.sys). Report 1 is a standard Game Pad collection (16 buttons, 11 used in
  Xbox-style order; hat, 16-bit sticks, 8-bit triggers); report 2 is a vendor
  output collection the agent writes `Msg::Input Gamepad` states to. Vendor/
  product id default to 0 (Horcrux owns no USB vendor id; no vendor's ids are
  borrowed) and, like the strings, are settings in the device's hardware key.
- **Agent**: `virtual_display = auto|on|off` (auto = when the node's
  `HostHello.virtual_display` asks), the mode list, default rate, monitor cap,
  persistence, primary-display choice and timeouts are guest-tools settings;
  `SetLayout` sizes the virtual monitors and the `Layout` reply marks them
  (`Monitor.virtual_display`). `Caps.virtual_display`/`Caps.gamepad` are probed
  (driver present), not assumed. `--drivers install|remove|status`,
  `--layout WxH@HZ[,...]` and `--gamepad-test` are one-shot commands.
- **Node**: `[console] virtual_display = auto|always|never` (API, declarative
  config, UI). `auto` asks for virtual monitors when the GPU hand-off record
  (`crates/horcrux-vm/src/vm/handoff.rs`, new `gpu_outputs`: DRM connectors and
  attached monitors per handed-off GPU, read from sysfs before the hand-off)
  shows a GPU without outputs or without a monitor.
- **Build** (`ci/build-guest-drivers.sh`): clang-cl + lld-link on Linux against
  Microsoft's WDK/SDK nuget packages (pinned versions and sha256, downloaded at
  build time, never shipped); no Windows build host and no use of the
  Rustinion Windows runner. The MSI (`ci/build-guest-tools-msi.sh`) carries
  both packages; CI (`guest-tools.yml`) checks the MSI tables and that both
  DLLs only import system DLLs and export `FxDriverEntryUm`.
- **Signing v1**: at install the MSI runs the agent's `--drivers install` as
  SYSTEM: a code-signing certificate is generated for that guest, its public
  part goes to LocalMachine Root + TrustedPublisher, both catalogs are signed,
  and the private key is deleted at once (nothing else can be signed with it).
  Works on x64 with Secure Boot on and without test mode. Uninstall removes
  the devices, packages and certificate. `HXDRIVERS=0` skips the drivers.

Proof on the Windows Server 2022 eval VM (`tests/win_harness.py`, new tests
`virtual-display`, `video-virtual`, `gamepad`; harness flags
`--virtual-display --expect-gamepad [--expect-capture idd]`):
- MSI install from the customer path: both devices OK, catalogs `Valid`,
  certificate in Root/TrustedPublisher without a private key, service running.
- A virtual monitor at 2560x1440@240 becomes the primary display (EnumDisplaySettings
  and Win32_VideoController report 2560x1440@240; mode list incl. 3840x2160@120
  and 1920x1080@240) and comes back at 2560x1440@240 after a guest restart.
- Capture + encode of it at 2560x1440, 60 fps, software H.264 (no GPU in the
  VM): Desktop Duplication 294 frames in 6 s (encode median 18.6 ms), IDD
  swap-chain capture 350 of 360 frames (encode median 12.6 ms, p95 15.6 ms);
  both streams decode cleanly with ffprobe (294/294 and 350/350 frames,
  2560x1440, no B-frames), IDR 31-37 ms after a keyframe request.
- Gamepad states sent as `Msg::Input` reach the game-controller API joy.cpl and
  DirectInput games use (winmm `joyGetPosEx`): buttons, hat (45 degree
  up-right = 4500), both sticks and both analog triggers, for every state.
- Bugs found and fixed by these runs: UMDF queues refuse an internal-IOCTL
  callback (hxpad did not start, code 10); a monitor re-plug with the swap
  thread still running hit an IddCx verifier stop (the thread is now stopped
  before the departure); software devices lost after a hard power-off are
  re-created by the service at start.

Open:
- **XInput**: XInput only lists Xbox-class (XUSB) devices; the HID pad shows in
  joy.cpl/DirectInput/raw HID; `XInputGetState` answers
  ERROR_DEVICE_NOT_CONNECTED. XInput support needs a kernel-mode XUSB-class
  Horcrux driver (never Microsoft's ids), which needs attestation signing.
- **Attestation signing** (Partner Center + EV code-signing certificate):
  needed for kernel drivers (XInput), Windows on Arm, and guests whose Code
  Integrity policy refuses a self-trusted publisher. Owner decision.
- **CI Windows guest**: `hx-console-guest-e2e.yml` (C2b) installs the MSI with
  both drivers on every run, but its checks do not yet include the three
  harness tests (virtual monitor mode, capture of it, gamepad); they ran on
  the eval VM only.
- **Real GPU hardware**: 240 Hz with a hardware encoder (NVENC/AMF/QSV) on a
  passed-through GPU without outputs, the zero-copy encode from the shared
  texture (today the agent maps it to system memory for the software encoder),
  and the `auto` decision on a real headless GPU (`gpu_outputs` is unit-tested
  against sysfs fixtures only).

### C3 status (2026-11-20, C3b and C3c same day)

Done:
- `crates/horcrux-turn`: STUN (RFC 8489) / TURN (RFC 8656) relay and client,
  clean-room from the RFCs (RFC 5769 test vectors), long-term credentials with nonces, channels,
  permissions; UDP and TCP transport to the relay (RFC 8656 framing). It is not an open relay: peers are limited to the node's own
  console media sockets (`PeerRule`), and it never terminates DTLS/SRTP.
- Relay built into every node (`[console] wan`, off by default): starts when
  WAN access is enabled, also on a standalone machine; per-session
  TURN-REST-style credentials (`<expiry>:<session tag>`, HMAC-SHA1 of a
  0600 node secret `console-relay.key`) carried in the console ticket's ICE
  servers, revoked when the session ends (allocations dropped at once); a
  relay restart only when a listening setting changes.
- Optional router mapping (opt-in `upnp`): NAT-PMP (RFC 6886) first, then
  UPnP IGD (SSDP + SOAP AddPortMapping, UDP and TCP), renewed at half the
  lease, removed when WAN access is turned off.
- `force_relay` (clients only use the relay), automatic fallback when direct
  UDP is blocked, the session's path (direct/relay) in its stats.
- Link adaptation (`adaptive`, default on): str0m TWCC bandwidth estimate ->
  bitrate, resolution and frame rate (quality floor in bits per pixel,
  minimum bitrate and fps, fast step-down / slow step-up), capped by the
  profile, by the node uplink setting for relayed sessions and by the
  client's display refresh (frame pacing to the client display); the limit
  in force (`link`, `uplink`, `profile`, `floor`) and the numbers are sent to
  the client, which shows what the link allows. NACK/RTX history is a
  setting (`nack_history_packets`).
- `GET /api/console/relay` (Sys.Audit on /): relay listen/public address,
  allocations, auth failures, forbidden peers, late requests of ended
  sessions, bytes, router mapping. Every WAN value is a setting with a
  default in `[console] wan`, the console settings API, the declarative
  config (console kind) and System > Horcrux Console > WAN access.
- WAN e2e under netem (section 6) in CI on the KVM runner.
- TURN over TLS on the HTTPS port (2026-12-04): networks that pass only
  HTTPS (enterprise proxies, hotel and guest Wi-Fi, public hosts whose
  provider firewall drops UDP) still reach the relay. The node's HTTPS
  listener (`crates/horcrux-auth/src/tls/server.rs`) hands a TLS
  connection to the relay when it negotiated ALPN `stun.turn` (RFC 7443,
  what the native clients offer) or, without ALPN, when its first byte is
  below 0x40 (a STUN message; every HTTP request starts with a letter, so
  browsers' `turns:` connections work too). Same port(s) and certificate as
  the web UI, no extra listener or firewall rule; the relayed address is
  still UDP on the node. The ticket's ICE servers add
  `turns:<the host the client used>:<its HTTPS port>?transport=tcp` while
  `wan.relay_tls` is on (default) and the node terminates HTTPS itself (a
  proxy in front must pass TLS through by SNI; `wan.relay_tls_public_port`
  when it maps another port). The native core
  (`crates/horcrux-console-client`, so desktop, Android and iOS) speaks
  TURN over UDP, TCP and TLS (`horcrux_turn::client::Transport`), tries
  every advertised transport at once and keeps UDP when it answers within
  1.5 s of a working TCP/TLS allocation, else TCP, else TLS; the TLS
  connection trusts exactly what the API connection trusts (node CA or the
  pinned certificate). The desktop client's report names the transport
  (`relay_transport`). Tests: relay unit tests over TCP and over TLS handed
  over by a shared listener (odd-length ChannelData padding, refresh,
  deallocate, untrusted certificate refused), the HTTPS listener's hand-over
  (ALPN, sniffed STUN, plain HTTP and h2 unaffected), and the WAN e2e
  conditions `desktop_relay_tcp_rtt40` (all UDP dropped) and
  `desktop_relay_tls_rtt40` (all UDP and TCP 3478 dropped: only the HTTPS
  port passes).
- Relay replies come from the address the request reached (found by the
  C3c Windows QA: a client inside a container on the node itself sent to the
  node's LAN address and the relay, bound to 0.0.0.0, answered from the
  Docker bridge address, which the client's NAT dropped). With the relay on
  the unspecified address, `crates/horcrux-turn/src/pktinfo.rs` reads the
  destination address of every UDP datagram (Linux: `IP_PKTINFO`, and
  `IPV6_RECVPKTINFO` on `[::]`, where IPv4 clients of the dual-stack socket
  arrive as IPv4-mapped peers with an `IP_PKTINFO` message) with `recvmsg`,
  keeps it with the client's allocation, and sends every answer and every
  relayed ChannelData/Data from that address through `sendmsg` with the
  same ancillary data. Link-local IPv6 replies also carry the arrival
  interface; other replies leave the interface to the routing table. A
  relay on a specific address already answers correctly and keeps the plain
  path, as does a platform without the socket options (only Linux is a relay
  platform; the desktop client uses the same crate without it). TCP needs
  nothing (connected sockets). The setting
  `wan.relay_reply_from_request_address` (default on; System > Horcrux
  Console > WAN access) turns it off for comparison. Tests: unit tests of
  the socket layer (reply source set through the ancillary data, dual
  stack) and `tests/pktinfo_netns.rs`, which puts the relay in a network
  namespace with a route-back address (10.99.1.1) different from the
  address the client sends to (10.99.2.1, a dummy interface), shows that the
  answers leave from the route's address with the setting off, and from the
  request's address with it on (STUN Binding, Allocate challenge, and a
  Data indication relayed from a peer).
  Landed on main 2026-12-02 (18198d72). The netns test needs root and
  `ip netns`, which the unprivileged CI Test container lacks (it printed
  SKIP), so the Test job runs its binary in a privileged sibling with
  `HX_TURN_REQUIRE_NETNS=1` (`tests/pktinfo_netns.sh`, landing run 9755:
  `ok - pktinfo: replies from 10.99.2.1 (without it: 10.99.1.1)`); the
  Data-indication ping is retried (one lost datagram on a loaded runner
  failed a landing once). The WAN e2e (`hx-console-e2e.yml` run 9749) ran
  every relay path with the relay on 0.0.0.0; the Windows desktop client e2e
  no longer pins the relay to one address when the node answers from the
  request's address (it sends the node's default listen address).

C3b (2026-11-20):
- In-process H.264 encoder (`crates/horcrux-media/src/x264.rs`): the system
  libx264 loaded at run time (no build-time link, GPL-2+ library used through
  its C API), baseline profile, zero-latency tuning, no reordering (POC type
  2), bitrate/VBV and frame-rate budget changed between two frames, IDR on
  request without a restart. Setting `x264_in_process` (default on; off =
  the FFmpeg CLI path).
- FlexFEC (`crates/horcrux-media/src/flexfec.rs`, `hxc/fec.rs`): clean-room
  from draft-ietf-payload-flexible-fec-scheme-03 (the `flexfec-03` format
  browsers parse); negotiated only when the client offers `flexfec-03`
  (Chromium: behind its FlexFEC field trial), repair stream announced as an
  `FEC-FR` SSRC group, per-frame interleaved repair sets, used while the RTT
  is at least `fec_min_rtt_ms`. Settings `fec` (default on),
  `fec_overhead_percent`, `fec_min_rtt_ms` in `[console] wan`. str0m matches
  RID `None` against every stream of a MID, so with a repair stream the media
  stream carries an internal RID.
- Low-latency playout (`low_latency_playout` per profile, default on),
  `pace_video` (frames paced by str0m's pacer, default on), due pacer
  timeouts handled inline.
- Horcrux desktop client for Linux (`horcrux-desktop`, binary
  `horcrux-console`): the web client's ticket + WebSocket signalling +
  WebRTC (str0m, direct or through the node's relay via `horcrux-turn`),
  H.264 decode through the system libavcodec loaded at run time, winit +
  softbuffer window, raw relative mouse while captured, gamepads via evdev,
  display refresh reported to the node, headless mode for CI (`--headless
  --trials N --exercise-input`, WAN e2e paths `desktop_direct` and
  `desktop_relay_rtt50`). Settings in `~/.config/horcrux/console.toml`
  (`horcrux-console --print-defaults`, packaged example
  `packaging/linux/horcrux-console.toml`), ebuild
  `gentoo/app-emulation/horcrux-console`.

C3c (2026-11-20): the desktop client on Windows and macOS, connection window.
- Per-OS H.264 decoder behind one interface (`crates/horcrux-media/src/decoder.rs`,
  setting `decoder` = auto | avcodec | mediafoundation | videotoolbox, and
  `hardware_decode`): Linux/Unix the system libavcodec (run-time loaded, as in
  C3b), Windows the Media Foundation H.264 decoder MFT (`mfdec.rs`; DXVA through
  a D3D11 device manager when `hardware_decode` is on and the GPU offers it,
  the software MFT otherwise), macOS VideoToolbox (`vtdec.rs`, AVCC samples from
  the Annex B stream, NV12 out). No codec library is shipped on any OS. A
  shared test stream (`tests/data/gray-128x96.h264`) is decoded by each
  backend; `HX_REQUIRE_DECODER=1` makes a missing decoder a test failure.
- Gamepads: evdev (Linux), XInput (Windows, `xinput1_4.dll` loaded at run
  time, Guide button where the system exposes it), GameController.framework
  (macOS, extended gamepad profile), all polled into the same 16-byte pad
  state. Raw relative mouse while captured comes from winit's device events on
  every OS (WM_INPUT on Windows), with the cursor confined/locked by winit.
- Connection window (all OSes, `horcrux-desktop/src/ui.rs`, drawn in the same
  software surface, no toolkit): node URL, user, password, certificate
  fingerprint check with "Trust certificate" (stored per node in the recent
  file next to the settings), VM list from `GET /api/vms` filtered to running
  QEMU VMs whose Horcrux Console is available, profile, Open. Starting the
  program without `--node`/`--vm` (Start menu, Applications, desktop menu)
  opens it.
- `horcrux-console://HOST[:PORT]/VM?profile=P&user=U` links: the web UI's
  console page offers "Open in the desktop app" when the Horcrux Console is
  available; the app fills its connection window from the link and asks for
  the password (nothing secret in the link). Handlers: the MSI's
  `HKCR\horcrux-console`, the Linux `.desktop` file
  (`x-scheme-handler/horcrux-console`), `CFBundleURLTypes` in the macOS bundle.
- Settings per OS: `$XDG_CONFIG_HOME/horcrux/console.toml` (Linux/Unix),
  `%APPDATA%\horcrux\console.toml` (Windows), `~/Library/Application
  Support/horcrux/console.toml` (macOS); the packaged example is still
  `horcrux-console --print-defaults`.
- Packages: Windows MSI (`ci/build-console-msi.sh`, wixl,
  `packaging/windows/horcrux-console.wxs`: program, Start menu entry, link
  handler, settings example), macOS `.pkg` with a universal
  `Horcrux Console.app` (`ci/build-console-pkg.sh`, pkgbuild/productbuild,
  runs on macOS only), Gentoo ebuild with the `.desktop` file.
- CI (`.forgejo/workflows/console-desktop.yml`): Linux tests; Windows and
  macOS (aarch64 + x86_64) clippy from Linux (mingw-w64; zig cc for the C
  parts of the macOS check); MSI built and its tables checked; on the Windows
  Server 2022 runner native MSVC unit tests with Media Foundation decoding the
  test stream, then MSI install / check / removal.
- Proven on a Windows Server 2022 VM (QEMU, software MFT) against a real node
  (debug `horcrux-api` with an Alpine VM): headless runs decoded 1280x800 at
  0 decode errors over the direct path (58-83 frames, keystroke-to-picture
  median 51-75 ms on a busy CI host) and through the node's relay with
  `force_relay` (66 frames, median 50 ms); typed text logged in on the guest's
  console (snapshot of the decoded picture shows the shell); the node counted
  the client's gamepad states (`gamepad_rx` = 2; `gamepad_in` stays 0 because
  that guest has no guest tools to hand them to). The MSI installed with
  msiexec, created the Start menu entry and the link handler; opening a
  `horcrux-console://` link showed the connection window with node and user
  filled in, the certificate fingerprint check, and after "Trust certificate"
  the VM console at ~34 fps.
- New session stat `gamepad_rx` (pad states received from the client), next to
  `gamepad_in` (handed to the guest tools); the WAN e2e checks it for the
  desktop client paths.

C3c follow-ups (2026-11-21):
- Windows build of the desktop client against a real node in CI
  (`.forgejo/workflows/console-desktop-win-e2e.yml`,
  `horcrux-api/tests/hx_console_desktop_win_e2e.{sh,py}`): a node with an
  Alpine console VM, and the cached Windows 11 test image of the guest-tools
  e2e (C2b; now fetched by the shared `ci/windows-test-image-cached.sh`) booted
  as the CLIENT machine with QEMU user-mode networking. The release
  `horcrux-console.exe` (x86_64-pc-windows-gnu) goes in through the QEMU guest
  agent (`guest-file-write`, SHA-256 checked in the guest) and runs there
  headless (`guest-exec`): `--exercise-input --type-text ... --snapshot`,
  direct and with WAN access + `force_relay` (the relay is pinned to the
  node address the guest uses while the node lacks
  `wan.relay_reply_from_request_address`; with it, the relay stays on every
  address). Checks, as for the WAN e2e desktop paths: at least 10
  frames decoded by Media Foundation with 0 decode errors, the path seen by
  the node and by the client, `keys_in` >= 24, `gamepad_rx` >= 2, and the
  decoded snapshot copied back (PNG artifact) and not blank. Run like CI
  (act-26.04, 6 GiB / 4 CPUs, KVM; Windows 11 24H2 client, build 26100,
  software Media Foundation MFT): direct 89 frames 1280x800, 0 decode errors,
  keystroke-to-picture median 62 ms (p90 87), 12/12 keystrokes answered;
  relay 96 frames, 0 errors, median 49 ms (p90 63); both `keys_in` 98,
  `gamepad_rx` 2; the snapshot shows the typed login and command output.
- macOS links: Launch Services hands a clicked `horcrux-console://` link to
  the app as an Apple Event (`kInternetEventClass`/`kAEGetURL`), never on the
  command line, and winit has no handler for it. `horcrux-desktop/src/macos_link.rs`
  registers one with `NSAppleEventManager` (objc2) before the event loop runs;
  the URL goes through the same strict `config::parse_link` and fills the
  connection window (password always asked; a running console keeps going).
  Compile-checked only (clippy for aarch64 and x86_64-apple-darwin in
  console-desktop.yml): there is no macOS runner for this repo, so link
  opening, the VideoToolbox decoder, GameController and the `.pkg` build have
  never been executed on a Mac.
- Connection window, found in Windows QA and fixed: a new window larger than
  the monitor is shrunk to 90 % and, when the system placed it partly off the
  monitor (Windows cascades new windows), centred on it; keyboard focus on a
  button is a ring clear of the button (the outline drawn on the button was
  nearly invisible against its fill); status lines wrap to five lines before
  an ellipsis (the certificate check's advice was cut at three); VM names in
  the list sit at the list's edge (they were indented by the whole list's
  padding). Re-checked on the Windows Server 2022 eval VM (1024x768): link ->
  window wholly on screen with node and user filled in, Tab -> focus ring on
  Connect, Enter -> certificate advice and the full fingerprint inside the
  window, Enter on "Trust certificate" -> the link's VM opened.
- Screenshot review: a unit test (`ui::connection_window_screenshots`) draws
  the window's states with the app's own renderer (empty, from a link with
  focus on Connect, untrusted certificate, VM list with focus on Open, small
  window) and checks focus ring, wrapping and the whole fingerprint;
  console-desktop.yml uploads them as PNGs (artifact
  `console-desktop-connection-window`) for the UX screenshot review.

Distribution (2026-12-03): the desktop app is published for users, see
docs/CONSOLE-DESKTOP.md. `.forgejo/workflows/console-desktop-release.yml`
builds per platform, installs on clean systems and publishes signed packages
(.sha256 + OpenPGP .asc, SHA256SUMS-console-daily) to the public GitHub
release `console-daily` behind https://horcrux.errant.solutions/#console:
Linux x86_64/aarch64 tarball, .deb and .rpm (`ci/build-console-linux.sh`,
built on Ubuntu 22.04 = glibc 2.35 baseline, apt/dnf installs in clean Debian
12/13, Ubuntu 22.04/24.04, Fedora 42/43 containers by
`ci/test-console-linux-install.sh`), the Windows MSI (icon, publisher,
same-version reinstall; installed on the Windows runner and, in
console-desktop-win-e2e.yml, in a fresh Windows 11 VM whose INSTALLED program
then runs against a real node), the macOS universal .pkg + .dmg (built and
installed in a throwaway macOS VM on the `macos-arm64` lane), and the Gentoo
package `app-emulation/horcrux-console-bin` cut from each build's stamped
tarball. `horcrux-console --self-test` decodes a built-in H.264 stream with
the system decoder (Linux falls back to libavcodec's `libopenh264` decoder,
which is what Fedora's ffmpeg-free offers). The web UI's console page links
"Get the desktop app" next to "Open in the desktop app". Not yet: Developer ID
signing + notarization (needs the Apple Developer Program), Authenticode (no
paid certificate), an apt/dnf repository (packages install from the
downloaded file).

Open:
- macOS: the VideoToolbox decoder and the link registration run in the
  release workflow's install test (self-test, Launch Services); a real-node
  session on a Mac is still to be shown.
- FlexFEC receive in the desktop client (str0m has no FEC receiver).
- Cluster: shared relay secret across nodes (the relay on the cluster
  address landed with C4: the answering node's relay).
- Needs real GPU hardware / a real WAN: GPU-encode numbers per path,
  click-to-photon with a photodiode or high-speed camera, a real residential
  uplink instead of netem.
  Checked 2026-12-04 for a GPU to run the VA-API/NVENC paths on: no CI
  runner has a GPU (the kvm, cross and arm64 runners are cloud or nested
  VMs without /dev/dri); the Intel-GPU lab laptops are offline for their
  reinstall (no lab samples since 2026-12-01) and afterwards only usable
  under the home/AC/idle gate; the one NVIDIA GPU is in the owner's desktop,
  whose agent guest has no GPU passthrough. So VA-API and NVENC encode are
  still unexecuted on real hardware; the next run belongs on a lab laptop
  (VA-API) once it is back, and NVENC once a guest with a passed-through
  GPU exists.

### C4 status (cluster console, 2026-12-03)

Done:
- **Cluster endpoint**: `[console.cluster]` (`ClusterConsoleSettings`:
  floating address with prefix, interface, DNS name, gratuitous ARP count,
  holder check interval, resume window, grant renewal), set on any member
  with `PUT /api/cluster/console-endpoint` and pushed to every online member
  (`/api/ha/peer/console/endpoint`, cluster-ha token); System > Horcrux
  Console > "Cluster console endpoint" in the UI (with "Apply to every
  node"). One node of the majority partition holds the address
  (`api/hx_cluster.rs`, `should_hold`): sticky (a holder keeps it; a node
  that returns never takes it back, so a failback does not cut sessions that
  came in through it), the lowest-named online node takes it when no online
  node holds it, a node without a majority drops it, a healed partition
  keeps the lower name. Holders are known from the cluster heartbeat
  (`NodeUsage::console_vip`). Taking it adds the address (`ip addr`) and
  sends gratuitous ARP; shutdown releases it. Same code under OpenRC and
  systemd (in-process, no init script involved).
- **One certificate**: `share_certificate` on the PUT issues a certificate
  from the node's local CA for the floating address, its DNS name and every
  member's name and address, and installs it on every member (hot reload):
  a browser exception or a pinned fingerprint stays valid when the address
  moves.
- **Redirect to the owning node**: the node a client reaches finds the
  guest's node (this node, the HA placement, else the members:
  `/api/ha/peer/console/locate`) and gets the ticket there with a resume
  grant it signs for the user it authenticated; the SDP offer is forwarded
  the same way; the owning node runs the session, so the media goes
  straight to it (its own candidates; the floating address is never a
  candidate) or through the answering node's relay when WAN access is on
  there. `GET .../hxc/status` names the node (`node`); the UI's console
  page of a VM that runs on another member opens the console page served
  by this node.
- **Resume after failover/migration**: every session carries a resume grant
  (`horcrux-auth` `console_grant`, section 5), renewed over `ctl`
  (`{"t":"grant"}`, `grant_renew_secs`). A session whose QEMU is gone ends
  at once (pidfile check; the QMP socket file can outlive a migrated-away
  QEMU). The web client (`client.html`, desktop and phone browsers) and the
  client core (`horcrux-console-client`: desktop app, Android, iOS) detect
  the loss and post the grant to `POST /api/console/resume/ticket` and
  `.../offer` on the same address, backing off to 5 s, until it works or the
  window ends; 403 (refused/revoked), 404 (guest gone) and 409 (guest
  stopped) end it with the reason; 503 while HA restarts the guest keeps it
  trying. The core reports `ctl` `reconnecting` / `resumed {node}`; the
  desktop app, Android and iOS show it in their status line. Resumed
  sessions are audited as "console session resumed" (with the node the
  user signed in on); refused resumes as access denied.

Proven (`hx-console-cluster.yml`, `horcrux-api/tests/hx_console_cluster_e2e.*`:
three Horcrux nodes and a client in sibling containers on one network,
shared storage, real QEMU guests with the D-Bus display, real HA failover;
the clients only ever use the floating address): one holder, visible in
`ip addr` and in every node's endpoint view, the client resolving it to the
holder's MAC; one certificate on all members; a guest on node2 opened
through node1 runs its sessions on node2 (direct media). **node2 killed**:
HA restarts the guest on node1 and both clients (the desktop client headless
and the web client in Chromium as a Pixel 7 phone) come back by themselves,
pictures 27-30 s after the kill (detection + self-fence wait + guest start;
the web client's loss-to-resumed 15-20 s). **node1 (address holder and
guest's node) killed**: node2 takes the address (9.6 s), HA restarts the
guest on node2, both clients resume there - a node the user never signed
in to - 27-30 s after the kill; the returning node1 does not take the
address back and runs no second copy. **Live migration** of another guest
node1 -> node3: the client follows it to node3. A session an administrator
stops cannot be resumed (grant revoked on every member, the web client
stops with the reason); a forged grant is refused.

Deviation from the phase table: the proof runs on the docker-sibling HA
harness (the one `ha-failover.yml` uses: three real Horcrux nodes with real
QEMU and real HA), not as a `tools/vmtest` scenario (installed nodes in
QEMU); the guests would run nested a third level deep there.

Open:
- The relay secret is still per node: a WAN client gets the answering
  node's relay (the floating address), which forwards to the guest's node
  on the LAN; a member without WAN access on keeps its own relay.

### C5 status (redirection and recording; started 2026-12-04)

Done - session recording (opt-in per VM):
- `VmDisplay::record_console` (VM display settings, VM.Config; it travels
  with the VM through migration and HA): every Horcrux Console session of
  that VM is recorded by the node that runs it (`hxc/record.rs`): the H.264
  access units the session sends (host- or guest-encoded, exactly what the
  viewer saw), remuxed by the node's FFmpeg without transcoding into
  Matroska with wall-clock time, plus a JSON sidecar (VM, user, session,
  start/end, frames, bytes) in `[console.recording] dir` (0700). A session
  that must be recorded and cannot (no H.264 in the client, FFmpeg fails)
  ends instead of showing anything unrecorded.
- Notice: `hello` carries `recording: true`; the web client shows a red
  "REC" mark in its toolbar for the whole session (desktop browsers and
  phones), the desktop app puts "[REC: this session is recorded]" in its
  window title, Android a REC label in its toolbar, iOS "REC" in its status
  line.
- RBAC and audit: listing and downloading recordings need Sys.Audit on `/`,
  deleting Sys.Modify (`GET /api/console/recordings`,
  `GET|DELETE /api/console/recordings/:id`,
  `POST /api/console/recordings/sweep`); "console session recorded",
  "... recording finished", "... downloaded", "... deleted" and "...
  removed (retention)" are always audited (independent of
  `audit_sessions`).
- Retention: `retention_days` (default 30) and `max_total_mib` (default
  20 GiB, oldest first), applied at start and hourly; recordings still
  being written are never removed.
- UI: "Record Horcrux Console sessions" in the VM's display settings;
  System > Horcrux Console > "Session recording" (directory, retention,
  size cap, the recordings with download and delete).

Proven (`hx-console-e2e.yml` step "Session recording",
`horcrux-api/tests/hx_console_record_e2e.py`, real QEMU guest, headless
Chromium): an unrecorded VM shows no REC mark and leaves no file; a
recorded VM's viewer gets `recording: true` and the REC mark from start to
end; the recording is listed while running, closed at session end, an
H.264 Matroska file as long as the session that decodes and changes over
time; a console user without Sys.Audit gets 403 on list, download and
delete; a path in the id is refused; every audit event is there; the sweep
removes a recording past retention.

Done - file and drive transfer, the guest printer (2026-12-04):
- Wire: guest-proto kinds `FILE_LIST`..`FILE_CANCEL` (0x70-0x76, section
  4.1 framing) and the client's `files` data channel (ordered, reliable;
  JSON control + binary data `id u32 LE, offset u64 LE, bytes`, the same
  layout end to end). The node relays (`hxc/files.rs`); the receiver
  acknowledges every data message (`status.bytes`) and a sender keeps at
  most `[console.files] window_kib` (default 1024) in flight in
  `chunk_kib` messages (default 32), so a transfer never queues more than
  the window anywhere and the picture keeps flowing. Ids below 2^31 are
  the client's (uploads, downloads), above are the guest's (print jobs).
- Guest tools (`files.rs`, the same on Linux and Windows): a file root
  (`files_root = auto`: Linux the graphical session user's home, else the
  first regular user's, else root's; Windows the signed-in user's
  profile, Public at the sign-in screen). Every request path is checked
  part by part and the resolved folder must stay under the canonical root
  (a link out of it is refused); names with separators, `..`, control or
  Windows-reserved characters are refused everywhere. Uploads go to a
  hidden part file, are renamed to a free name when complete (never
  overwrite: `name (1).ext`) and get the root owner's uid/gid on Linux.
  Caps `files` and `print`; `HostHello.files/print` say what the session
  may do (nothing is answered otherwise).
- The Horcrux printer: Linux - a CUPS queue the agent adds with
  `lpadmin` when CUPS runs (`print_printer_name`, default `Horcrux`) on
  the tools' backend `horcrux:/` (`/usr/lib/cups/backend/horcrux`, 0700
  so CUPS runs it as root) with a PPD whose only filter output is PDF
  (cups-filters converts every job), the backend stores each job in
  `print_spool`. Windows - the service adds a printer on Windows' own
  "Microsoft Print To PDF" driver whose port is a file in the spool
  (no Save dialog); the agent claims each finished job by renaming it
  (the spooler holds it open while writing). Finished jobs go to the
  viewer one at a time and leave the spool once delivered; jobs printed
  while nobody watches wait for the next viewer.
- Node: VM.Console.Files (new privilege, also VM.Console.USB; both in the
  VMAdmin and VMUser roles and in cluster resume grants) and
  `[console.files] enabled/print`; `max_file_mib` (default 4096, 0 = no
  limit); every finished or failed transfer is audited
  (`ConsoleFileTransfer`: direction, name, path, bytes, never content;
  `files.audit`); session numbers `files_in/out`, `file_bytes_in/out`.
- Web client (desktop and phone browsers): Files button (only when the
  session allows files), a panel with the guest folder, breadcrumb, list
  (tap/click a folder to open, a file to download), Upload (file chooser)
  and drag and drop on the picture, transfers with progress and cancel,
  full screen with finger-sized rows on phones; a print job shows a notice
  with Open and Save. Touches on the panel never reach the guest.
- Client core (`horcrux-console-client/src/files.rs`, FFI
  `files_list/upload/download/cancel/print_dir` + `on_files`): the same
  protocol for the desktop app and the Android and iOS apps.

Proof: `hx-console-guest-e2e.yml` (Debian guest with CUPS, Windows 11
guest), `horcrux-api/tests/hx_console_guest_e2e.py` `files_e2e`: the Files
panel lists the guest's root, a 3 MiB upload through the file chooser is
byte-identical in the guest (sha256 through the guest agent), the same
name again lands as `(1)`, clicking a file downloads it byte-identical, a
path out of the root and an upload named `../evil.txt` are refused, a job
printed in the guest (`lp` / `Out-Printer`) reaches the browser as PDF
with the notice, the numbers and the audit log carry every transfer; a
user without VM.Console.Files gets no Files button and is refused; the
panel on a phone (Pixel 7, dark); the desktop client run headless
(`hx_console_files_native.py`: `--files-list`, `--upload`, `--download`,
`--wait-print`) lists the root, uploads 2 MiB and downloads 1 MiB
byte-identical and receives the print job as a PDF.

Desktop app: Ctrl+Alt+F opens a Files window over the picture (keys and
mouse stay out of the guest while it is open), dropping files on the
window uploads them, print jobs are saved to `print_dir` (default the
Downloads folder) and opened (`open_print_jobs`); settings `download_dir`,
`upload_dir`, `files_key`, `files_notice_secs` (docs/CONSOLE-DESKTOP.md).

Done - USB redirection, browser client (2026-12-04):
- The viewer's client is the usbredir *host* (it owns the device), QEMU's
  `usb-redir` device the usbredir *guest*; no guest tools are needed, the
  guest's own drivers bind the device. Per attached device the node
  hot-plugs (QMP) a unix-socket chardev next to the VM's QMP socket and a
  `usb-redir` device on the VM's USB bus, and relays the usbredir byte
  stream between that socket and the session's `usb` data channel
  unchanged (`hxc/usb.rs`; JSON `attach`/`detach` -> `attached`/`detached`
  with a reason, binary `dev u8` + bytes). The node never drops a piece of
  the stream: what the channel does not take now waits, and the device's
  socket is not read while 64 messages wait. Detaching, the session
  ending, the VM stopping and a live migration (the target has no such
  devices: `release_vm` before `migrate`, the viewer is told to attach
  again) unplug the device and remove the chardev.
- Rights and audit: VM.Console.USB (VMAdmin, VMUser, resume grants),
  `[console.usb] enabled` (default on), `max_devices` (default 4, 1-16),
  `audit` (default on): every attach, detach and refusal is audited
  (`ConsoleUsb`, vendor/product id and name as the client reported them);
  session numbers `usb_devices`, `usb_bytes_in/out`. System > Horcrux
  Console > "Files, printer and USB" holds the file, printer and USB
  settings.
- Web client (Chrome, Edge, Opera on computers and Android; WebUSB): USB
  button when the session allows it, a panel (full screen on phones) with
  Add device (the browser's device chooser), the devices in the guest and
  Detach; unplugging the device detaches it. The usbredir host is in the
  page: hello (caps connect_device_version, ep_info_max_packet_size,
  32bits_bulk_length, 64bits_ids; 64-bit ids when negotiated), interface and endpoint info and the
  device descriptor from the device's own descriptors, control, bulk and
  interrupt transfers (interrupt IN polled while the guest receives),
  configuration and alternate settings, reset, clear-halt, cancel (data a
  cancelled read brings goes to the next read of that endpoint).
  Browsers without WebUSB (Safari, Firefox) show the panel with what to use
  instead.
- Limits, by the platform: browsers keep keyboards, mice, storage, audio,
  video and smart cards to themselves (WebUSB's protected classes: the
  claim is refused and the panel says so); isochronous endpoints (webcams,
  USB audio) and bulk streams are refused to the guest; the device's speed
  is inferred from its descriptors (WebUSB does not tell it).

Proof: `hx-console-guest-e2e.yml`, `hx_console_guest_e2e.py` `usb_e2e`
(Debian and Windows 11 guests, headless Chromium with a test WebUSB device
injected by the test: a CDC-ACM serial adapter, pid.codes test id
1209:0001, whose data endpoint answers each line upper-cased): the USB
button and Add device put it into the guest, the guest enumerates it with
its own driver (Linux `cdc_acm` /dev/ttyACM, Windows `usbser` COM port), a
line written to the port in the guest reaches the device and the
device's answer is read back in the guest; the session numbers show it;
Detach takes it out of the guest; attach and detach are audited; a user
without VM.Console.USB has no USB button and the node refuses an attach;
the panel on a phone (Pixel 7, dark) with the device going in.

Done - USB redirection, native clients (2026-12-04): desktop app (Linux,
Windows, macOS) and Android; the client core is shared.
- Protocol: `horcrux-console-client/src/usb.rs` is the Rust twin of the
  browser's usbredir host and behaves the same (12-byte header, our hello
  only after `attached`, QEMU's hello possibly before it, interface info,
  endpoint info and device connect once both hellos are in, capabilities
  `connect_device_version`, `ep_info_max_packet_size`, `32bits_bulk_length`,
  and `64bits_ids` (QEMU's xHCI refuses a redirected device without the last
  three; once both sides have `64bits_ids` the header is 16 bytes with a u64
  id, which is QEMU's packet pointer and must be echoed whole; the browser
  client had lacked the cap and was fixed the same way),
  configuration/alternate settings (re-selecting the active configuration is
  answered without touching the device), reset, clear halt, isochronous and bulk
  streams refused, cancel answered at once with the data a cancelled read
  brings kept for the next read of that endpoint). `Host` is a state
  machine over a `UsbBackend` trait (raw descriptors, speed, control, bulk
  and interrupt transfers with timeouts, set configuration/alternate
  setting, reset, clear halt), so it is unit-tested with a fake device
  (hello ordering both ways, info/connect bytes with and without the
  optional capabilities, control/bulk round trips, stall, cancel and orphan
  data, interrupt receiving, any split of the stream).
- Concurrency: transfers block, so each endpoint has a worker thread
  (transfers of one endpoint stay in order) and control has one; a pending
  bulk IN never holds up another endpoint. Blocking reads run in 250 ms
  slices so a cancel, a detach or the session ending is noticed without
  losing data. Interrupt IN endpoints get a polling thread while the guest
  has interrupt receiving started. Speed comes from libusb.
- The session (`ToSession::Usb(UsbCmd)`, `FromSession::Usb(UsbEvent)`, the
  `usb` channel, ordered and reliable) never drops stream bytes: str0m's
  `Channel::write` returns `Ok(false)` when its buffer is full, so
  messages wait in a queue and are retried every turn (5 ms while
  anything waits); data messages are at most 16 KiB; transfer completions
  are not taken from the workers while 512 messages wait. Attach requests
  that come before the node's hello wait for it; the lowest free device
  number is used; `usb_max` and `hello.usb` are honoured.
- libusb: cargo feature `usb` (rusb, system libusb-1.0 through pkg-config,
  dynamic) and `usb-vendored` (libusb built from source, linked
  statically). Licences: rusb and libusb1-sys are MIT; libusb itself is
  LGPL-2.1-or-later. Horcrux is GPL-3.0, and LGPL-2.1+ code may be used
  under the GPL, so linking libusb statically is allowed; the LGPL's
  relink right is kept anyway: distribution packages for Linux build
  `--no-default-features --features usb` against the system libusb (the
  user can replace the library), and the source of the vendored libusb is
  the crate's, unmodified. The desktop app defaults to `usb-vendored` (one
  file with nothing to install: Windows, macOS, the static CI binary); the
  Android core always uses the vendored build (Android has no libusb); iOS
  has no USB API for apps and the feature is off there (the FFI says so).
- Linux: the kernel driver of a redirected device is detached while it is
  in the guest (libusb auto-detach, given back on release) and the USB
  window says so; opening a device needs permission (a udev rule or root).
  Windows: libusb needs the WinUSB driver on the device (Zadig); devices
  with their own driver are refused with a message. macOS: libusb through
  IOKit (not exercised here, see below).
- Desktop app: Ctrl+Alt+U (`usb_key`) opens a USB window over the picture
  (keys and mouse stay out of the guest while it is open) listing this
  computer's USB devices with their state; Enter or a second click
  attaches or detaches, R refreshes. `usb_auto = ["vid:pid", ...]` and the
  repeatable `--usb VID:PID` put devices in at connect (when the node's
  hello offers USB). Headless: `--usb` attaches, waits until QEMU's
  usb-redir announces each device (`--usb-timeout-secs`) and reports it
  under `usb` in the JSON (`allowed`, `devices[]` with `connected`,
  `peer`, `error`, `events`); `--no-decode` runs without a video decoder
  and `--hold-stop-file` ends `--hold-secs` early (the test's helper
  machine has no FFmpeg).
- Android: a USB button in the console bar (when the node offers USB and
  the device is a USB host) lists `UsbManager` devices, asks for the
  permission and opens the device. The Rust backend owns a duplicate of
  the file descriptor (`Session.usbAttachFd`) until after the libusb
  handle closes. Device discovery is disabled for that context as Android
  requires. The picker can detach a redirected device, and unplugging it
  takes it out of the guest. Toasts report attach, detach and refusal
  (`on_usb`). FFI: `usb_list` (desktop systems),
  `usb_attach(vid, pid, bus, addr)`, `usb_attach_fd(fd, name)`,
  `usb_detach(dev)`, listener `on_usb(json)`.

Proof (`hx-console-guest-e2e.yml`, `hx_console_usb_native.py`
`desktop_usb_e2e`, called from `linux()`): a runner has no USB device, so a
second QEMU, the helper machine, boots a snapshot of the Debian test image
with an xHCI controller and QEMU's emulated FTDI adapter (`usb-serial`,
0403:6001) whose serial line is a unix socket the test reads and writes;
the helper's kernel and libusb see a real device. The static (musl) build
of the desktop client is copied into the helper through its guest agent
and run headless with `--usb 0403:6001` against the node (the runner's
address, through QEMU's NAT). Checked: the target VM enumerates 0403:6001
and `ftdi_sio` makes /dev/ttyUSB0; bytes written to /dev/ttyUSB0 in the
target arrive on the helper's chardev socket and bytes sent into that
socket are read from /dev/ttyUSB0 in the target; 1.5 KiB arrives complete
and in order; the node counts the device; when the client ends the node
takes the device out of the target. Unit tests: `usb::tests` (the fake
device), `usbui::tests`.

Open - native USB hardware coverage: an Android USB-host device needs a
permission, attach, transfer, detach and unplug test with a real peripheral.
Run the same transfer and release checks on macOS and Windows. The macOS
cross-check builds without USB, and Windows has compile and clippy coverage.
iOS exposes no general-purpose USB host API to this app. Isochronous
endpoints are refused. Device sets larger than the four default slots
remain untested.

### LXC runtime proof for container desktop hosts

Open:
- Exercise LXC container startup and CRIU save/restore on installed Gentoo
  images under both OpenRC and systemd. The main CI harness exercises both
  cgroup layouts in privileged siblings and can skip checkpoint/restore
  when the runner lacks usable CRIU. The separate guest-power workflow
  requires real CRIU in a Debian test VM.

### C7 status (phones and tablets; step 1 = mobile web, 2026-11-29)

C7 was last in the phase order and is now pulled forward: the supported
client set is the web client (desktop browsers and mobile Safari/Chrome),
the desktop app (Linux, Windows, macOS), Android and iOS. Step 1 makes
phones and tablets work today in the browser; the native apps (steps 2-3)
share the desktop client's Rust core.

Done (step 1, the web client page `client.html` on a touch device):
- Touch input with two modes (setting `mobile.touch_mode`, switch on the
  page, remembered per browser): **touch** (the finger is the pointer: tap
  = click where it lands, touch-and-hold or touch-and-move = drag) and
  **trackpad** (one finger moves a client-drawn pointer by the finger's
  travel x `trackpad_speed_pct`; tap = click at the pointer; tap, then touch
  and move within `double_tap_ms` = drag; on a gaming session with raw
  mouse it sends relative motion). Both: two-finger tap = right click,
  three-finger tap = middle click, two-finger drag = scroll wheel (natural
  direction, one step per `scroll_step_px`), pinch = zoom and pan of the
  remote screen up to `max_zoom_pct` (a CSS transform; pointer mapping
  reads the transformed box, so a tap lands on the guest pixel under the
  finger; "Fit" undoes it). Thresholds `tap_max_ms`, `tap_slop_px`. Touches
  never scroll or zoom the page, open a long-press menu or produce made-up
  mouse events.
- On-screen keyboard: a hidden text field the "Keyboard" button focuses
  inside the tap (phones only open the keyboard then). Its value is diffed
  against the previous one, which covers every phone keyboard (Android
  composes without key codes; autocorrect replaces whole words): inserted
  characters become key codes of the US layout (+ Shift), deletions become
  Backspace; phone "smart" punctuation is mapped to ASCII. A hardware
  keyboard (Bluetooth, iPad keyboard) sends its real codes. Key bar
  (`mobile.key_bar`) above the keyboard: Esc, Tab, sticky Ctrl/Alt/Shift/Win
  (tap = next key, tap twice = locked), arrows, Home/End/PgUp/PgDn,
  Ins/Del, Backspace, Enter, F1-F12, Ctrl+Alt+Del; it scrolls sideways with
  a fade on the side that has more keys and sits above the keyboard (iOS
  overlays it: placed from the visual viewport). Characters outside the US
  layout are counted and not sent (needs the guest tools' clipboard path;
  follow-up).
- Virtual gamepad (`mobile.virtual_gamepad`: auto = gaming sessions whose
  guest takes gamepads, while no physical gamepad is connected; on; off;
  "Gamepad" button): two sticks (tap = L3/R3), D-pad, A/B/X/Y, LB/RB/LT/RT,
  Back/Guide/Start, multi-touch, sent as the same 16-byte standard-mapping
  state on the `pad` channel at the first free pad index. Physical
  Bluetooth gamepads keep going through the Gamepad API.
- Data saver (`mobile.data_saver`: auto = cellular connection or the
  device's save-data request where the browser tells (Chrome on Android;
  iOS Safari does not), on, off; "Data saver" button): the page sends ctl
  `{"t":"limits","max_kbps":K,"max_fps":F}` (`data_saver_max_kbps` 2500,
  `data_saver_max_fps` 30); the node caps link adaptation (new limit
  `client`, shown as "limited by the data saver") and the frame rate
  (lowest of profile, display refresh and client cap), and lifts both on
  `{"t":"limits","max_kbps":0,"max_fps":0}`. Session stats
  `client_max_kbps`, `client_max_fps`. With adaptation off the fixed
  profile rate is capped instead.
- Orientation and size: rotation and window resizes re-lay the page out
  and ask the guest for the new size through ctl `resize` (guest tools);
  the on-screen keyboard opening does not resize the guest. Safe areas
  (`viewport-fit=cover`, `env(safe-area-inset-*)`), 44 px touch targets,
  no sticky hover, `100dvh`. Full screen uses the standard or Safari's
  prefixed API; iPhone Safari has none for pages, so the button is hidden
  there and "Add to Home Screen" opens the console without browser bars
  (`apple-mobile-web-app-capable`). The page's bar follows the device's
  light/dark setting live.
- Settings: `[console] mobile` (config.toml, `PUT /api/console/settings`,
  declarative `console:`, System > Horcrux Console > Phones and tablets);
  the session hello carries them as `hello.mobile`, so the native apps use
  the same values.
- Horcrux UI console page: "Full page" (the console on its own page)
  everywhere; "Open in the desktop app" only on desktops (Android, iPhone,
  iPad, also an iPad reporting a Mac user agent, get the browser client
  until the native apps ship).

Proven in CI (`hx-console-e2e.yml` job "Horcrux Console on phones and
tablets", `horcrux-api/tests/hx_console_mobile_e2e.py`, real Alpine guest,
`od` on /dev/input/mice in the guest prints every pointer event), each in
Chromium as a Pixel 7, WebKit as an iPhone 14 and as an iPad Pro 11 in
landscape (84 checks, run 2026-11-29 in CI's image on a shared runner host): login on
the guest through the on-screen keyboard; typed text echoed by the shell
(10/10 characters); IME-style Backspace and a hardware Backspace; key bar
Ctrl + c sends Ctrl+C and interrupts `sleep`; a tap clicks at the finger
(guest x within 2 px); a two-finger tap right-clicks; a two-finger drag
sends wheel steps the node counts; pinch to 3x, then a tap lands on the
guest pixel under the finger; a trackpad drag moves the pointer by the
finger travel x speed and a trackpad tap clicks at the pointer; the
virtual gamepad's A + left stick reach the node (`gamepad_rx`); the data
saver caps the session on the node (`client_max_kbps` 2500, adaptation
`limit: client` at 2500 kbit/s) and lifts; a cellular connection turns it
on by itself; rotating re-lays out and the node answers the resize request
("no Horcrux guest tools in this VM"); the bar follows light/dark; the UI's
console page on a phone shows "Full page" and no desktop-app link and opens
the client; the Phones-and-tablets settings save through the UI.
Screenshots per device and state are the artifact
`hx-console-mobile-screenshots`. On-screen-keyboard character to guest
picture in emulation: median 114 ms, max 225 ms (a loaded shared host, and
the time includes the test driver's own round trip; not a device number).

A real Android phone (`HXC_ANDROID_REAL=1`: Chrome on the phone driven
through Playwright's Android support, OS-level taps and swipes from
`adb shell input`, real rotation and real night mode; the node reached
through `adb reverse` and its relay over TCP) runs the same checks: see
"Real device" below.

Step 2 (native Android app) is below. Step 3, the iOS/iPadOS app
(VideoToolbox, GameController, built and tested on the macOS runner's iOS
Simulator), is on main since 2026-12-03 (see "C7 step 3"). iOS distribution: free provisioning plus the mobile web client
until the Apple Developer Program is enrolled (planned at the first
customer payment); the app is kept App Store-ready (see the Apple
enrollment checklist, added by step 3).

### C7 step 2: Android app (2026-11-30)

Native client for Android phones, tablets and Android TV
(`horcrux-mobile-android/`, application id `solutions.errant.horcrux`,
minSdk 26, targetSdk 36). The protocol exists once outside the browser:

- `crates/horcrux-console-client`: the desktop client's core moved into a
  library that horcrux-desktop uses unchanged (login, certificate pinning
  or node CA, tickets, API WebSocket signalling, the str0m WebRTC session
  with direct UDP and/or the node's relay, input encoding, the 16-byte pad
  state, `horcrux-console://` links) plus the web client's touch gesture
  model ported to Rust (`touch.rs`: tap, hold-drag, trackpad mode,
  two/three-finger taps, two-finger scroll, pinch zoom and pan), driven by
  the node's `hello.mobile` values (no defaults duplicated in the apps).
- `crates/horcrux-console-ffi`: uniffi 0.29 bindings (MPL-2.0, used as a
  library; Kotlin through JNA 5.19.1, Apache-2.0). `build-native.sh`
  cross-builds it with the NDK for arm64-v8a, armeabi-v7a and x86_64
  (16 KB page aligned) and generates the Kotlin sources; the APK carries
  only those ABIs.
- The app: connection screen (node, user, password, profile; the node's
  certificate is shown as a SHA-256 to trust, kept per node; passwords are
  never stored), the node's console-capable VMs, and the console:
  MediaCodec hardware H.264 decode into a SurfaceView (low-latency flags),
  Opus audio, the web client's touch model with the same toolbar (Keyboard,
  Touch/Trackpad, Gamepad, Data saver, Paste, Fit), key bar and soft
  keyboard (InputConnection, IME text diffed like the web client), Bluetooth
  and USB keyboards and mice, physical gamepads (standard mapping) and an
  on-screen gamepad, data saver on metered networks (ConnectivityManager;
  the same ctl `limits`), light/dark following the system live,
  `horcrux-console://` links, Android TV (leanback launcher, banner,
  D-pad navigation; MENU shows the console bar and focuses it). Hardware
  keys always go to the guest on phones and tablets: the bar is touched and
  never takes key focus.
- Release build: R8 shrinking with keep rules for JNA and the generated
  bindings (`proguard-rules.pro`); CI tests that APK too, not only the
  debug build.
- Horcrux UI console page: on Android, "Open in the Android app" next to
  "Full page" (an `intent://` link; without the app installed Chrome opens
  this VM's browser console instead).

Proven:
- CI (`console-android.yml`, kvm-x86_64; `hx_console_android_e2e.sh`): core
  and binding unit tests, NDK builds, Gradle unit tests and lint, then the
  debug APK and the R8 release APK on an Android 14 emulator against a real
  node with a real Alpine guest.
- A real Android 13 phone (Qualcomm hardware decoder) on Wi-Fi against a
  node on the same LAN, same driver (`HXA_DEVICE_NODE`, `HXA_CANDIDATE`):
  debug build: hardware decode (`OMX.qcom.video.decoder.avc`, 1280x800),
  direct path, the connection screen following light/dark live, keys
  reaching the guest shell (node `keys_in`), a tap clicking in the guest
  (`od` on /dev/input/mice), a trackpad drag moving the pointer, the
  on-screen pad's A and gamepad-source key events reaching the node
  (`gamepad_rx`), the data saver capping the session on the node (2500
  kbit/s, 30 fps). Release build (R8, upload-key signed) through the app's
  own screens: login, the certificate dialog showing the node's real
  fingerprint, trust, VM list, streaming on the direct path, keys, tap,
  gamepad events, no crash.
- Input to picture on that phone (time from the input leaving the app to
  the first decoded picture that differs from the one shown at that
  moment, compared with PixelCopy probes like the web client's canvas
  probe; the guest console's cursor blink switched off; software x264 on
  the node): median 92 ms, p90 128 ms, max 131 ms (9 keys).

- Files and the guest printer (C5, Android): a "Files" toolbar button when
  `hello.files`; a files sheet (bottom sheet on phones, centred panel up to
  640 dp on tablets; light/dark live) with breadcrumb, Up, Refresh, folders
  first with sizes, a tap opens a folder or downloads a file into the app
  cache (`cache/hxfiles/down/<id>/`, FileProvider-shared), Upload through
  the document picker (ACTION_OPEN_DOCUMENT, multiple; each file is copied
  to `cache/hxfiles/up/<id>/` and sent by the core into the shown folder),
  a transfers list (progress, Cancel, error text, Save through
  ACTION_CREATE_DOCUMENT, Share). The core's `print` jobs land in
  `cache/hxfiles/print/` (`files_print_dir` is set when the session and the
  hello are there) and a notice over the console offers Open (PDF viewer),
  Print (PrintManager over the PDF), Save and Dismiss. Leaving to a picker,
  the print service or a viewer keeps the session: the picture is
  re-attached with a new decoder on return. Everything in `hxfiles/` is
  removed at activity start and end, an upload copy when its transfer ends.
  Settings (Prefs): hidden entries shown, largest upload, free space kept,
  widest sheet. Event parsing and state are unit-tested
  (`FilesStateTest`); the emulator e2e runs the Debian guest with the guest
  tools (`HXA_TOOLS_ISO`, `HXA_LINUX_IMAGE`).

In the code but not yet exercised by a test: the soft keyboard (IME) path
and key bar, two/three-finger gestures and pinch zoom on a device (the
gesture model itself is unit-tested in the core), Opus audio, mice, and an
Android TV device or emulator.

Google Play (2026-12-03): app "Horcrux Console" (`solutions.errant.horcrux`),
Play app signing (upload key and app-signing certificate as in the agent
notes), automatic protection (installer check) off so Play's universal APK
can be sideloaded for tests. Managed publishing is off.
- Tracks: internal 0.1.1 (4) completed (testers: the License testers list);
  closed testing (alpha) 0.1.1 (4) as a draft. The app has never been
  reviewed, so the API only accepts draft releases outside internal testing
  ("Only releases with status draft may be created on draft app") until the
  Console's "Send app for review" goes through.
- 0.1.1: the connection screen links the privacy policy
  (https://errant.solutions/privacy.html#horcrux-console, required by Play
  inside the app); that section of the Errant privacy policy describes
  exactly what the app keeps (node address, user, trusted certificate
  fingerprints, console choices; never the password; nothing sent to us).
- App content done: privacy policy URL, ads (none), advertising ID (no),
  content rating (IARC, All Other App Types, all No: ESRB Everyone, PEGI 3),
  government (no), financial features (none), health (none), trader status;
  data safety drafted as "no data collected or shared" (data goes only to the
  user's own node, which is neither us nor a third party).
- Blocked: "Sign in details" (App access). Reviewers need a reachable node
  and an account. The native core needs UDP to the node (direct, or the
  node's relay over UDP), and there is no safe public UDP path: Cloudflare
  Tunnel carries HTTP/WebSocket only, public services never run on the home
  LAN, and the public host's provider firewall passes only two UDP ports,
  both in use. Target audience (18+) and data safety cannot be submitted
  before Sign in details, so the closed release cannot be sent for review
  yet. Unblocked by TURN over TCP/TLS in the native core behind the public
  HTTPS front, or by one more UDP port on the public host.
- Release proof: Play's generated universal APK (Play-signed) for vc4 on the
  real phone (SM-N986U, Android 13) with `hx_console_android_e2e.py`
  HXA_RELEASE=1 against a LAN node (an azkaban QA VM, own throwaway
  account via HXA_USER/HXA_PASSWORD): login through the app's screens,
  certificate dialog, VM list, direct-path stream, keys, tap, gamepad, no
  crash.

Open: the Play review blockers above (TURN over TCP/TLS in the native core
is done, see C3 status; the reviewer demo node follows), the guest tools' clipboard path for characters outside the US layout (as in the
web client).

Open, node database on a slow disk (CI run 39089, 2026-12-04): the node's
SQLite pool (`horcrux-core/src/db/mod.rs`: 32 connections, WAL,
`synchronous=NORMAL`, `busy_timeout` 30 s via `HORCRUX_DB_BUSY_TIMEOUT_MS`,
the database at `$DATA/horcrux.db` in the e2e and `/var/lib/horcrux/` in a
product install) logged `acquired connection ... exceeded slow threshold`
2-10 s per call, and a `PRAGMA journal_mode = WAL` statement of several
seconds, for ten minutes while the CI job read ~210 MB/s from the same disk.
So yes: one saturated disk can make any API call wait seconds, in three
places: opening a new pooled connection (each runs the WAL pragma against
the disk), a writer that waits for the single SQLite write lock (up to the
30 s busy timeout), and sqlx's own 30 s acquire timeout. The worst case
for one call is therefore about 60 s. The clients are bounded below that
(HTTP 30 s, opening a console 45 s), so a slow node now gives the user an
error and a Retry button, not a hang. Not changed: the pool size and
timeouts (no evidence yet which is right; the reader that saturated the
disk is still being identified, see `cgroup.log` of the e2e artifact).

### C2d status (2026-11-20)

Done:
- Same-host frame ring (section 4.2): the node adds the ivshmem-plain device
  over a root-only file under `[console] shm_frames_dir` to every console VM
  (`shm_frames`, `shm_frames_size_mib`, `shm_frames_slots`; config.toml,
  API, declarative config, System > Horcrux Console), writes the ring header
  before QEMU starts and removes the file when the VM stops. Clean-room ring
  protocol in `crates/horcrux-guest-proto/src/ring.rs`.
- Guest tools write raw frames only while a viewer reads: Linux through the
  write-combined sysfs BAR mapping with FFmpeg kmsgrab/x11grab raw BGRX
  (`-fpsmax` holds the asked rate), Windows through the virtio-win IVSHMEM
  driver with DXGI Desktop Duplication (compiled and clippy-clean for
  x86_64-pc-windows-gnu; not yet run on a Windows guest with the device).
  New guest settings `shm_frames`, `shm_poll_ms`, `shm_reader_timeout_ms`,
  `shm_pci_dir`, `shm_device`, `shm_write_combine`.
- Local viewer socket and local tickets (section 4.3):
  `POST /api/console/<vm>/hxc/local-ticket`, `[console] local_socket`, ring
  descriptor over SCM_RIGHTS, tickets bound to the viewer's uid, single use,
  same RBAC and audit as the WebRTC console; sessions listed with
  `video_source = shm`.
- Native viewer `horcrux-viewer` (`crates/horcrux-viewer`, USE flag `viewer`
  in app-emulation/horcrux, on by default with `qemu`): Wayland/X11 window
  (winit + softbuffer, no GPU needed), keyboard, mouse, pointer lock with raw
  relative motion, fullscreen, up to four evdev gamepads, every value a
  setting; `horcrux-viewer measure` for tests and latency runs.
- QEMU D-Bus audio without guest tools: console VMs with a sound card get
  `-audiodev dbus`; the broker registers an AudioOutListener (bounded: a VM
  without D-Bus audio no longer stalls the console connect), encodes the PCM
  with an FFmpeg libopus child (low delay, one packet per Ogg page,
  `audio_frame_ms` 5/10/20/40/60) and sends it on the WebRTC audio track;
  guest-tools audio takes priority when it arrives.
- Latency run on an unloaded node (section 6, "Measured in C2d").
- Follow-ups (2026-11-21): per-stage latency probe (node stamps sent with
  the frame as a ctl `timing` message, client stages from
  requestVideoFrameCallback, `window.hxc.stages`, STAGES lines in
  `hx_console_e2e`); keys, buttons, wheel and absolute pointer through the
  guest tools' uinput devices while the tools run and offer them (caps
  `keyboard`/`absolute_pointer`, guest setting `offer_input`, node setting
  `input_via_guest_tools`, default on, API + UI; QEMU input pre-OS, after
  the tools stop and for the Windows secure desktop; a key is released
  through the path that pressed it), WebRTC and local socket sessions;
  `-display dbus` now names the audiodev (without it QEMU exports no Audio
  object and the guest's sound never reached the console).
- Follow-ups (2026-11-21/22): QEMU display poll rate per profile
  (`display_poll_hz`, Horcrux QEMU patch) and the frame-cap token bucket
  (`frame_burst`); the settle frame (`settle_frame`, default on) after a
  browser renderer was found holding the last frame of a change until the
  next idle refresh (~1 s for 7-20 % of keystrokes); `hx_console_e2e`
  checks that no keystroke picture waits in the browser (section 6).

Proven:
- Ring path in a real VM (`shm_guest_e2e.py`, CI `guest-tools.yml`, std VGA
  and virtio-vga): the tools find the ring on the ivshmem BAR, capture nothing
  without a reader, deliver 1280x800 raw frames at the asked 60/120 fps,
  stop when the reader leaves; frame-to-viewer and keystroke-to-frame times
  in section 6.
- Windows ring writer on a real Server 2022 guest (`tests/win_ring.py`,
  `tests/win_ring_anim.ps1`): virtio-win IVSHMEM driver installed with
  `pnputil`, the agent mapped the device with `IOCTL_IVSHMEM_REQUEST_MMAP`,
  captured with DXGI Desktop Duplication in the logged-in session and
  `horcrux-viewer measure --dump` read 1024x768 frames from the ring file
  (the dumped frame is the Windows desktop). Found and fixed: the frame
  time was taken after the capture wait returned (a frame then looked
  ~20 ms newer than it was; it now counts from `LastPresentTime`), the
  viewer's measure reported a bogus publish-to-seen time for a frame an
  earlier reader left in the ring, and the writer had no way to report its
  own rate (`shm_stats_secs`). `shm_write_combine=false` now also selects
  the driver's uncached mode on Windows.
- Node half end to end (`hx_local_viewer_e2e.sh`, CI `hx-console-e2e.yml`,
  real horcrux-api + QEMU + Alpine): ring device and D-Bus audio in the VM's
  argv, root-only ring file with the node's header, 403 without VM.Console,
  view-only tickets, a ticket bound to another uid refused, `horcrux-viewer`
  signing in and mapping the ring received over the socket (same inode as the
  root-only file), keys over the local socket running a command in the
  guest, a view-only session's keys refused and counted, single use, audit
  entries, ring file removed at VM stop. The host-encode console e2e still
  passes with the audio change.
- Viewer window on a real Wayland compositor (`viewer_window_e2e.sh` /
  `.py`, CI `guest-tools.yml` job `viewer-window`): headless sway (pixman,
  no GPU) with the real `horcrux-viewer --vm` signed in to a real
  `horcrux-api` over the local socket, VM booted with the tools CD and the
  ring. The window opens as an xdg_shell toplevel with keyboard focus; the
  guest paints red/green/blue/magenta bands and a `grim` screenshot of the
  compositor matches QMP `screendump` of the guest on the whole sampled grid
  (aspect-fit, per-channel tolerance) while the ring sequence advances; keys
  typed into the compositor through the virtual-keyboard protocol (real evdev
  codes, `wl_keys.py`) reach the window, go over the local socket to the
  guest, and run a command there (marker on the guest's serial port, console
  turns red in the next screenshot; the comparison is shown to discriminate).
  Screenshots are uploaded as an artifact (best effort).
- Guest sound to the browser (`hx_console_e2e`, CI `hx-console-e2e.yml`):
  an Alpine guest with a sound card and alsa-utils (packages from the
  mirror on a data CD, `alpine_apks.py`) plays a 440 Hz tone; the browser's
  inbound audio stream counts ~780 Opus packets in 8 s and audio energy
  (0 before the guest plays).
- Input through the guest tools (`shm_guest_e2e.py` series
  `latency_tools`): the tools report keyboard/absolute pointer in their
  Hello and 30/30 keystrokes sent as tool input changed the guest's
  screen, timed next to the QEMU keyboard (section 6).
- Unit tests: ring layout/consistency/hostile sizes/stale reader stamps,
  local protocol framing, uid-bound tickets, frame-ring/local-socket/audio
  settings validation, QEMU argv, FFmpeg PCM -> Opus packets with the real
  FFmpeg, evdev -> standard gamepad mapping, viewer settings.

Not proven yet:
- The viewer window on a real Horcrux desktop session with a GPU (the CI
  proof above uses a headless compositor with the pixman renderer).
- The Windows ring writer's write-combined mapping on AMD hardware, and
  its behaviour with a GPU-driven desktop (it ran on a QEMU std VGA guest;
  see the Windows row in section 6). The agent's virtio-serial path on
  Windows was not part of that run (no port was given to the VM).
- Proven (2026-11-22, lab laptop with an installed Horcrux amd64 OpenRC
  node): the binhost's `app-emulation/qemu-11.1.3-r100` binary (both amd64
  lanes publish it; USE has no `-dbus` switch, `-display help` lists `dbus`,
  the installed binary carries the RefreshRate property, owned by the
  package per `equery b`) installed with `--usepkgonly` from
  ctg-binhost/amd64/openrc after a ZFS snapshot, no reboot. `hx_console_e2e`
  against a node built from main and that QEMU, headless Chromium, 30
  keystrokes into Alpine: QEMU injected -> display update median 18.9 ms
  (11.1-24.5); keystroke to picture median 43.9 ms, p90 53.3, max 77.1, none
  held in the browser. Same laptop and e2e with the stock QEMU 10.2.3 it ran
  before: 26.6 ms (12.3-46.8) and 60.0 ms median, p90 81.9. The laptop was
  idle apart from the test. The laptop was restored to its own QEMU after
  the run. A desktop-USE host (gtk, sdl, opengl) does not match the lane's
  binary (`use flag configuration mismatch`): servers built from the Horcrux
  profile do; the test set the lane's USE for qemu on the laptop.
- Needs real GPU hardware: 240 Hz capture of a GPU-rendered desktop into the
  ring, hardware encode in the guest and on the host.

### C7 step 3: iOS/iPadOS app (2026-11-30)

`horcrux-ios/` (build guide in its README): a SwiftUI app for iPhone and
iPad, iOS 17 or newer, bundle id `solutions.errant.horcrux.console`.
- **Session:** the shared Rust client core (`crates/horcrux-console-ffi`,
  the desktop app's login, ticket, signalling and WebRTC session as a
  library) as the app's `HorcruxClientCore` module: `ci/ios/build-core.sh`
  builds it for devices (aarch64-apple-ios) and the Apple-silicon simulator
  (aarch64-apple-ios-sim) and generates the uniffi Swift bindings;
  `CoreTransport` hands the app's channel payloads (the web client's wire
  format) to the core and gets H.264 access units, Opus packets and channel
  messages back. Sign-in, second factor, VM list and console status use the
  node API over HTTPS from Swift (`NodeClient`).
- **Trust:** a node certificate the system does not trust is shown by its
  SHA-256 fingerprint and trusted once the user confirms it; the decision is
  kept in the app's own Keychain item (this device only, not synced) and the
  core pins the same fingerprint. A changed certificate is refused.
- **Picture and sound:** VideoToolbox (`VTDecompressionSession`) into an
  `AVSampleBufferDisplayLayer`; Opus decoded by AudioToolbox (no codec
  library in the app) into `AVAudioEngine`.
- **Input:** the web client's touch model (touch and trackpad modes, tap,
  two- and three-finger taps, two-finger scroll, pinch zoom and pan, the
  node's `hello.mobile` thresholds), soft keyboard through `UIKeyInput` with
  the key bar, hardware keyboards and iPad pointers/trackpads, on-screen
  gamepad, physical gamepads through GameController.framework (W3C standard
  mapping on the `pad` channel).
- **Data saver:** `NWPathMonitor` (cellular or Low Data Mode) with the
  node's `mobile.data_saver*` settings, sent as ctl `limits`.
- Light/dark follows the system; `horcrux-console://HOST[:PORT]/VM` links
  open the app with the node and user filled in (the password is always
  asked). No analytics, no third-party SDK; privacy manifest
  `PrivacyInfo.xcprivacy` and docs/PRIVACY.md say "Data Not Collected".
- **Store material:** `horcrux-ios/fastlane/` (fastlane deliver layout:
  name, subtitle, description, keywords, URLs, age rating, review notes,
  App Privacy answers, export options); the App Store screenshots come from
  CI (iPhone 6.9" and iPad 13", light and dark).
- Web UI: on iPhone/iPad the console page keeps "Full page" and shows no
  "Open in the iOS app" link while the app cannot be installed from the
  App Store (a link to an app nobody can install would only fail).

**CI** (`.forgejo/workflows/ios-app.yml`; `main` pushes touching the app,
the core or the node's keymap, or dispatch on a branch): static checks
(`ci/ios/check-ios.py`: key codes the node maps, version, privacy manifest,
store metadata limits, the upload switch, the core wiring) and the Kit's
tests on Linux; on the macOS lane (`macos-xcode-arm64`, a throwaway macOS VM
with Xcode; the lane opens only when its host Mac is free, so a run may wait
for it): the core for iOS, the Kit's tests on the iPhone simulator (incl. a
VideoToolbox decode round trip), then the UI journeys in the **Release**
configuration on an iPhone and an iPad simulator against a **real node**
with a running VM (`ci/ios/qa-node.py` creates and starts the VM, a Tiny
Core Linux desktop, when missing): sign in, the trust prompt with the
node's real fingerprint, the VM list, the console through the core with
frames decoded and the node's own session stats counting the input (tap,
two-finger tap, typed keys, data saver cap and lift, on-screen gamepad),
the trust kept across a restart; the gesture model against the synthetic
node (where a tap lands, pinch is not a click, trackpad moves without
clicking, typed text, key bar); console links. Then the App Store
screenshots from the Release app against the node, an unsigned Release
archive for devices, and the upload lane (skips while the switch is off).
The test node is any Horcrux node the lane can reach: prepared with
`ci/ios/qa-node-provision.sh` (a PAM user and the guest ISO), named by the
repository secrets HXC_QA_NODE, HXC_QA_USER, HXC_QA_PASSWORD; the job maps
it to a neutral name so logs and screenshots of this public repository do
not show its address.

First green macOS run (ios-app.yml run 8937, 2026-11-30; Xcode 27.2, iOS
27.2 simulators iPhone 18 Pro Max and iPad Pro 13-inch (M5); Release build;
the shared core from the Android step's branch, as it was not on main yet):
3 of 3 UI tests passed on each device. Against the real node (a daily build
from before the phones-and-tablets settings, so no `hello.mobile`) with a
Tiny Core Linux VM: sign-in, the trust prompt with the node's real
fingerprint, the VM list, the console through the core on the direct path
(H.264 from the node's libx264 at 1024x768, VideoToolbox decode 1.3-1.5 ms
per frame, 0 decode errors, data-channel round trip about 1 ms), typed keys
counted by the node (`keys_in` 4), the older node named in the status line
and no touch input sent to it, the trust kept across a restart. Against the
synthetic node: a tap lands on the touched guest pixel, two-finger tap =
right click, pinch zooms without a click, Fit, a trackpad drag moves the
pointer without a click, typed text, the data saver sends `limits` 2500
kbit/s / 30 fps, the on-screen gamepad's A reaches the pad channel; input to
picture 8-18 ms (one sample of 400-460 ms right after the pinch). App Store
screenshots: 12 from the real node (iPhone 1320x2868, iPad 2064x2752, light
and dark). Unsigned device archive: arm64, privacy manifest valid; the
upload lane skipped (switch off). The touch journey against a real node that
sends `hello.mobile` runs when the core is on main (the QA node then gets a
build with those settings).

On main (2026-12-03, 62ef1b9f..86924197; branch run 9786, main run 9851):
the first runs against a node WITH the phones-and-tablets settings (a node
built from main: `hello.mobile` present, `node_mobile: true`), so the touch
journey on a real node ran for the first time, on iPhone 18 Pro Max and iPad
Pro 13-inch (M5), Release build, 3 of 3 UI tests on each: tap and two-finger
tap counted by the node as pointer input, typed keys, the data saver cap
(`client_max_kbps` 2500) and its lift, the on-screen gamepad's state on the
node, the trust kept across a restart; then 12 App Store screenshots, the
unsigned device archive (arm64, `solutions.errant.horcrux.console` 0.1.5,
privacy manifest valid) and the upload lane skipped (switch off). Two bugs
this found, fixed before landing: the UI tests inherited the data saver
switch the synthetic-node test left on (each journey now starts with it
off), and since iOS 26 a drag anywhere on the console popped back to the VM
list (the content swipe-back gesture; the console screen now turns it and
the edge swipe off while it is shown). The earlier QA node is no longer
available; the secrets now name a throwaway node in a container, which only
lives as long as that container: a lasting QA node (a capped Horcrux guest
on an always-on host the lane can reach) is still to be set up.

App Store: everything up to the upload is done and green in CI; the upload
itself needs the Apple Developer Program enrollment (owner payment, steps
below), then only the secrets and the `IOS_UPLOAD` switch.

What can be distributed today, without the paid program: nothing through
the App Store or TestFlight. A developer can build it with a free Apple ID
("Personal Team", own bundle id) onto their own device, where it runs for
7 days per install. Everyone else uses the mobile web client.

### Apple enrollment checklist

The day the Apple Developer Program account is wanted (planned at the first
customer payment). Owner-only steps (an Apple ID, payment, legal
agreements):
1. Enroll at developer.apple.com/programs/enroll with the owner's Apple ID
   (two-factor on). Individual enrollment needs no D-U-N-S number; an
   organization enrollment (Errant Solutions as a legal entity) does. The
   seller name on the store is the enrolled name.
2. App Store Connect > Business (Agreements, Tax, and Banking): accept the
   Free Apps agreement (the app is free; the Paid Apps agreement, tax and
   bank forms only if it is ever sold).
3. App Store Connect > Apps > New App: platform iOS, name "Horcrux Console"
   (`fastlane/metadata/en-US/name.txt`), primary language English (U.S.),
   bundle id `solutions.errant.horcrux.console` (register it first under
   Certificates, Identifiers & Profiles > Identifiers > App IDs, explicit,
   no extra capabilities, if the form does not offer it), SKU
   `horcrux-console-ios`, full access.
4. App Store Connect > Users and Access > Integrations > App Store Connect
   API > Team Keys: generate a key with the Admin role (automatic signing
   in CI creates the distribution certificate and profile with it), download
   the .p8 once. Put the team id (Membership details), the key id, the issuer
   id and the .p8 contents into the drop folder for the agents.

Then (agents): store them as the repository secrets APPLE_TEAM_ID,
ASC_KEY_ID, ASC_ISSUER_ID, ASC_KEY_P8; set the repository variable
IOS_UPLOAD=testflight (or testflight+metadata to also send the listing and
screenshots; the lane never submits for review); dispatch ios-app.yml and
check the build in TestFlight (internal testers need no review). Before
the first App Store submission: answer App Privacy per
`fastlane/app-privacy.md` ("Data Not Collected"), the export compliance
question for the first build (the app's only encryption is TLS/DTLS to the
user's own node, but the shared Rust core carries its own rustls/aws-lc, so the
answer is the owner's attestation: see "Export compliance" in
`fastlane/app-privacy.md`; the `ITSAppUsesNonExemptEncryption` key stays unset
until he decides), and give App Review a demo node:
a Horcrux node reachable from the internet with a VM and a review account,
entered in the review information fields (the review notes in
`fastlane/metadata/review_information/notes.txt` refer to them), and the
App Transport Security answer if asked: ATS is off
(`NSAllowsArbitraryLoads`) because the app connects only to the user's own
nodes, which mostly use their self-signed certificate under a DNS name; the
app refuses plain HTTP and accepts a certificate only when iOS trusts it or
its SHA-256 is the one the user confirmed. Submitting for review is the
owner's call.

Without the program none of this can happen: no App Store, no TestFlight,
no provisioning profile longer than 7 days, no distribution to other
people's devices.
