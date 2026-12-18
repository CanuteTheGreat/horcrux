# Horcrux Console parity matrix

Scope (Ron, 2026-12-17): the Horcrux Console is the remote-access client for Horcrux guests and nodes. It is not a standalone
remote-desktop product: rows that only make sense for connecting to arbitrary non-Horcrux machines (a standalone host agent,
shadowing a physical desktop, Active Directory/LDAP single sign-on to a foreign server, RemoteApp-style published apps,
NoMachine Cloud Server gateways) are left out. The bar still comes from NoMachine Enterprise Desktop and Microsoft RDP
(MS-RDPBCGR and the Windows App / Remote Desktop clients), judged on the features that matter when the other end is a Horcrux guest.

Sources for the reference columns (read 2026-12-17): NoMachine Enterprise Desktop product and knowledge-base pages
(USB forwarding in both directions, multi-monitor with switch view, microphone/webcam sharing, printer export both ways,
session recording, web access) and Microsoft Learn "Configure device redirections" / "Compare the clients: redirections"
(clipboard, drives, printers, USB, camera, microphone, audio, multi-monitor, smart card, dynamic resolution).

How cells were judged: from the code and its tests in this repository at the commit named below, not from the design doc.

| mark | meaning |
|---|---|
| **T** | works, and a test exercises the real effect (named in the notes) |
| **P** | implemented but not tested end to end on that platform, or only part of the feature |
| **-** | missing |
| n/a | not applicable to the platform |

Platforms: **Web** (browser client served by the node, `crates/horcrux-vm/src/console/hxc/client.html`), **Lin / Win / Mac**
(`horcrux-desktop`, binary `horcrux-console`; one Rust code base on winit + the OS decoder), **And** (`horcrux-mobile-android`,
Kotlin over the Rust core), **iOS** (`horcrux-ios`, Swift over the same core).

## Matrix

| Feature | NoMachine Ent. | MS RDP | Web | Lin | Win | Mac | And | iOS | Notes |
|---|---|---|---|---|---|---|---|---|---|
| **Display** | | | | | | | | | |
| Video decode (H.264) | yes | yes | T | T | T | P | T | P | Web: hx_console_e2e. Lin: hx_console_files_native / hx_local_viewer_e2e (libavcodec). Win: hx_console_desktop_win_e2e (Media Foundation, decoded frames asserted). Mac: VideoToolbox, install + `--self-test` in the release workflow only. And: hx_console_android_e2e (decoded count). iOS: HorcruxConsoleKit H264DecoderTests, app test on a Mac runner only. |
| Dynamic resolution (guest follows window) | yes | yes | T | - | - | - | T | P | Node `ctl resize` -> guest tools (hx_console_guest_e2e, Windows and Linux guests). Web sends it on window resize. Android and iOS send debounced viewport sizes when the guest advertises resize. Mobile guest-side checks run in hx_console_android_e2e and ios-app. Android: hx_console_android_e2e shrinks the display (`wm size`) and asserts the guest X11 mode (xrandr) becomes the app's console area while the picture keeps decoding. |
| Multi-monitor (several guest displays, client shows them) | yes | yes | - | - | - | - | - | - | The node accepts `resize` with `monitors[]` and Windows IDD / Linux xrandr report layouts back (`guest_layout`; unit tests in guest-tools `linux/session.rs`), but capture streams the first monitor only (`linux/video.rs`), and no client draws more than one. Missing end to end. |
| High refresh / low latency pacing | yes | partial | T | P | P | P | P | P | Latency measured in hx_console_e2e (web) and the Windows e2e; desktop sends `display` refresh. |
| Adaptive bitrate / link adaptation | yes | yes | T | P | P | P | T | P | Node: TWCC-driven `abr.rs` (WAN e2e hx_console_wan_e2e, netem). Mobile data saver caps kbps/fps (hx_console_mobile_e2e, android e2e). |
| Manual stream quality | yes | yes | T | T | P | P | - | - | Web and desktop can set target bitrate, resolution scale and frame rate or return to Auto (hx_console_e2e measures the decoded resolution change on web and on the Linux desktop under Xvfb). The existing data-saver caps still apply. |
| Client-side cursor shape | yes | yes | T | T | P | P | P | P | Desktop composites the guest's shape and hotspot at the guest position (hx_console_e2e: a guest drives the virtio-gpu cursor plane, the Xvfb desktop framebuffer shows it drawn, moved, hidden). Mobile draws a trackpad pointer from cursor positions only. |
| Full screen | yes | yes | T | P | P | P | n/a | n/a | Desktop `fullscreen` setting, no e2e. |
| **Input** | | | | | | | | | |
| Keyboard (incl. pre-OS screens) | yes | yes | T | T | T | P | T | P | hx_console_e2e (before and after OS), desktop win e2e (keystrokes echoed), android e2e (20+ keys). |
| Pointer, buttons, wheel | yes | yes | T | T | T | P | T | P | Same suites; mobile gestures in hx_console_mobile_e2e. |
| Raw / relative mouse, pointer lock | yes | partial | T | P | P | P | n/a | n/a | Node route to guest tools tested in guest e2e; desktop grab code has no e2e. |
| Gamepad | no | no | T | P | T | P | T | P | Windows virtual HID pad: Win e2e `gamepad_rx`. Android e2e `gamepad_rx`. Desktop Linux (evdev) / macOS (GameController) not run in CI. |
| Touch / trackpad modes | n/a | yes | T | n/a | n/a | n/a | T | P | hx_console_mobile_e2e (web + Android emulation); iOS TouchModelTests. |
| **Redirection** | | | | | | | | | |
| Clipboard (text, both ways) | yes | yes | T | - | - | - | T | P | Web: hx_console_guest_e2e both directions. Android and iOS copy guest text to the system clipboard and send local text on request. Desktop drops `Clip` (main.rs `FromSession::Clip(_) => {}`) and never sends `ToSession::Clip`. Clipboard images/files: none. Android: hx_console_android_e2e checks both directions against the guest X11 clipboard (xclip). |
| File transfer (upload, download, browse) | yes | yes (drives) | T | T | P | P | T | P | Web + Lin: hx_console_guest_e2e / hx_console_files_native. Android: files sheet in the android e2e. iOS: guest folders, document picker uploads, and downloads with Save or Share. Win/Mac: shared code, no e2e. |
| Printing (guest printer -> client) | yes | yes | T | T | P | P | P | - | Guest virtual PDF printer, job delivered over `files` (guest e2e, native files e2e). Android hands the PDF to the system print UI (PrintNotice/PdfPrintAdapter), not tested. |
| Audio out (guest -> client) | yes | yes | T | - | - | - | T | P | Web: hx_console_e2e packets>50; Android AudioPlayer. Desktop client sets `audio: false` and drops `Audio`. iOS decodes Opus with AudioToolbox, no test. |
| Audio in (client microphone -> guest) | yes | yes | - | - | - | - | - | - | The `VM.Console.Audio.Mic` privilege and `allow_mic` flag exist; nothing carries microphone audio. |
| USB device redirection | yes | yes | - | T | - | - | - | - | Linux desktop (picker Ctrl+Alt+U, headless `--usb-device`) bridges usbredir over a `usb` data channel to a hot-plugged `usb-redir` device. Needs `VM.Console.Input` + `VM.Console.USB` (view-only gets none). hx_console_usb_e2e: a QEMU USB disk local to a client VM enumerates in the guest, bytes read, gone after close; the picker UI itself is not UI-tested. |
| Webcam redirection | yes | yes | - | T | - | - | - | - | A webcam is a USB video-class device: the Linux desktop picker labels it `webcam` and redirects it through the USB channel (same `VM.Console.USB` + `VM.Console.Input` gate). hx_console_usb_e2e: a virtual camera in the client VM (dummy_hcd + FunctionFS, video-class interfaces) reaches the guest with its video interfaces and is gone after close. Not covered: real UVC frames (QEMU and dummy_hcd cannot model a streaming UVC camera). |
| Smart card | yes | yes | - | T | - | - | - | - | A CCID reader is a USB smart-card-class device: the Linux desktop picker labels it `smart card` and redirects the reader through the USB channel, so the guest's own pcscd/PC/SC stack talks to the real reader and card (same `VM.Console.USB` + `VM.Console.Input` gate). hx_console_usb_e2e: a QEMU usb-ccid reader with an emulated card in the client VM; the guest's `pcsc_scan` reports the reader with a card inserted, and the reader is gone after close. Not covered: a physical reader, and PIN/certificate use from guest applications. |
| **Sessions** | | | | | | | | | |
| Reconnect / resume after link loss, failover, migration | yes | yes | T | T | P | P | P | P | Cluster resume grant (hx_console_cluster_e2e, web browser + desktop `--hold-until-resumes`). Android/iOS show "reconnecting" from `ctl`; no e2e of a drop. |
| Session list (who is connected to this guest) | yes | yes | - | - | - | - | T | P | Android and iOS list sessions through the core for the selected VM. The node shows other users’ sessions to accounts with VM.PowerMgmt. Android: hx_console_android_e2e lists the live session (user, profile, state) in the app. |
| End another session | yes | yes | - | - | - | - | P | P | The Android and iOS session lists offer End session with confirmation. The node applies VM.PowerMgmt when ending another user’s session. Android e2e ends the account's own live session from the list (the session closes on the node and in the app); ending another user's needs a second account and is not run. |
| View-only / shadow (watch without input) | yes | yes | T | - | - | - | T | P | Enforced by the node when the user lacks VM.Console.Input (hx_console_e2e: input_denied, nothing changes). Android and iOS can request view-only even when the user has input permission. The node enforces the requested mode. Android: hx_console_android_e2e connects view only as an account that may type and asserts no key or pointer input reaches the node. |
| Several users on one guest | yes | restricted | T | T | T | T | T | T | Broker shares one QEMU D-Bus control; hx_console_e2e opens two sessions (admin + view-only user). |
| Session recording (audit) | yes | no | T | n/a | n/a | n/a | n/a | n/a | Node-side, opt-in; hx_console_record_e2e; clients show a REC marker (iOS, web). |
| **Connection & security** | | | | | | | | | |
| TLS pinning / CA, login, SSO via node (PAM/OIDC) | yes | yes | T | T | T | P | T | P | Certificate fingerprint dialog tested on Android and desktop connection window. |
| WAN through relay (UDP, TCP, TLS 443) | yes | yes | T | T | P | P | T | P | hx_console_wan_e2e; `horcrux-turn` relay; Android demo-node run via TURN-over-TLS. |
| Links `horcrux-console://` + app registration | n/a | n/a | T | T | T | P | T | P | MSI/pkg install tests in console-desktop-release. |
| **Delivery** | | | | | | | | | |
| Packages / stores | yes | yes | n/a | T | T | P | P | P | Linux deb/rpm/tar, Windows MSI (install test on the Windows runner), macOS pkg (Tart VM install test; not notarised), Android closed testing track, iOS waits for Apple enrollment. |

## Reading the matrix

The platform that matters most for the "compete with NoMachine/RDP" bar is the desktop client, and it is the thinnest: it has no clipboard,
no audio and no dynamic resolution, although the node, the web client and the mobile apps already have most of them.
Multi-monitor, microphone, webcam and smart card are missing everywhere.

## Gaps in order of user value (plan)

1. Desktop client: clipboard (text, both ways) and dynamic resolution. Small, client-only, protocol exists.
2. Desktop client: audio playback; microphone path (client capture -> `audio_in` channel -> guest tools virtual source) once for the core, then per platform.
3. Session management in the core: list and end sessions, request a view-only session, exposed in the desktop client and FFI (Android/iOS call the same core).
4. Multi-monitor: capture of every monitor in the guest tools (one stream per monitor or a composited layout), `monitors` in the ticket hello, desktop: one window per monitor or span; web/mobile: monitor switcher.
5. USB redirection: node-side usbredir bridge on the VM (QEMU `usb-redir` over a chardev bridged to a `usb` data channel), client side per platform (libusb on desktop, UsbManager on Android; iOS has no raw USB access).
6. Webcam, smart card: after USB (both ride on it or on dedicated channels).

Each landed feature adds its real-effect check to the existing harness (`hx_console_e2e`, `hx_console_guest_e2e`, `hx_console_files_native`,
the Windows desktop e2e, `hx_console_android_e2e`) and a row update here.
