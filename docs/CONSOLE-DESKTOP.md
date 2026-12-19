# Horcrux Console desktop app

The desktop app opens the consoles of the VMs on a Horcrux node in a native
window: low latency (WebRTC, direct or through the node's relay), raw mouse
capture, gamepads, high refresh. It is the same console as the web client
(design: [horcrux-console.md](design/horcrux-console.md), phase C3).

## Download

Packages are on the product site: <https://horcrux.errant.solutions/#console>
(stable URLs `https://horcrux.errant.solutions/download/horcrux-console-daily-<package>`,
redirecting to the public GitHub release `console-daily`).

| System | Package | Install |
|---|---|---|
| Windows 10/11 x64 | `horcrux-console-daily-windows-x64.msi` | run it; Start menu entry, `horcrux-console://` link handler; remove in Settings > Apps |
| macOS 11+ (Apple silicon, Intel) | `horcrux-console-daily-macos.pkg` or `.dmg` | open the .pkg, or drag the app from the .dmg to Applications |
| Debian 12+, Ubuntu 22.04+ | `horcrux-console-daily-amd64.deb` / `-arm64.deb` | `sudo apt install ./horcrux-console-daily-amd64.deb` |
| Fedora 36+, RHEL 10+ | `horcrux-console-daily-x86_64.rpm` / `-aarch64.rpm` | `sudo dnf install ./horcrux-console-daily-x86_64.rpm` |
| Gentoo, Horcrux | `app-emulation/horcrux-console-bin` (Horcrux overlay) | `emerge app-emulation/horcrux-console-bin` (source build: `app-emulation/horcrux-console`) |
| Any Linux, glibc 2.35+ | `horcrux-console-daily-linux-x86_64.tar.gz` / `-aarch64` | unpack, `./install.sh` (to `~/.local`, no root) or run `./bin/horcrux-console` |

The daily build is built from `main` on every change to the client and is
published per platform only after its install tests passed (below). A `v*`
release tag publishes the same set as `horcrux-console-<tag>-<package>` on
that tag's release.

## Verify a download

Every package has a `.sha256` and a detached OpenPGP signature `.asc` made
with the Errant Solutions release key (fingerprint on the product site,
key at <https://horcrux.errant.solutions/signing-key.asc>);
`SHA256SUMS-console-daily` (+ `.asc`) lists every package of the release.

```sh
curl -fsSLO https://horcrux.errant.solutions/signing-key.asc && gpg --import signing-key.asc
gpg --verify horcrux-console-daily-amd64.deb.asc horcrux-console-daily-amd64.deb
sha256sum -c horcrux-console-daily-amd64.deb.sha256
```

## First start

- `horcrux-console --self-test` decodes a built-in H.264 test stream with the
  system decoder and says whether the app can show pictures on this machine
  (Linux: FFmpeg's libavcodec, or OpenH264 through Fedora's ffmpeg-free;
  Windows: Media Foundation; macOS: VideoToolbox). The packages pull the
  decoder in; the tarball's `install.sh` runs the self-test.
- Start the app from the menu (connection window: node URL, user, password,
  certificate check, VM list), or use **Open in the desktop app** on a VM's
  console page in the web UI (the page also links here with **Get the desktop
  app**). The link carries no secret; the app always asks for the password.
- Settings: `~/.config/horcrux/console.toml` (Linux),
  `%APPDATA%\horcrux\console.toml` (Windows),
  `~/Library/Application Support/horcrux/console.toml` (macOS);
  `horcrux-console --print-defaults` prints every setting.
- Linux gamepads are read from `/dev/input`: add your user to the `input` group.

## Code signing status

- **OpenPGP**: every package is signed with the release key (above).
- **Windows**: the MSI and the program are not Authenticode-signed (no paid
  code-signing certificate), so SmartScreen may say the publisher is unknown:
  verify the `.asc`, then *More info > Run anyway*.
- **macOS**: the app is ad-hoc signed, not signed with a Developer ID and not
  notarized: both need the Apple Developer Program, which is not enrolled yet.
  The first start is blocked by Gatekeeper: *System Settings > Privacy &
  Security > Open Anyway* once (or Control-click the app > Open).
  `ci/build-console-pkg.sh` signs with a Developer ID and the workflow can
  notarize as soon as `APP_SIGN_IDENTITY` / `PKG_SIGN_IDENTITY` exist.

## How a build is tested before it is published

`.forgejo/workflows/console-desktop-release.yml`, per platform:

- **Linux** (x86_64 and aarch64, built on Ubuntu 22.04 so the binary needs
  only glibc 2.35): `ci/test-console-linux-install.sh` installs the .deb with
  apt in clean Debian 12, Debian 13, Ubuntu 22.04 and Ubuntu 24.04 containers
  and the .rpm with dnf in clean Fedora 42 and 43 containers (dependencies
  from the distributions' own repositories), runs `--version` and
  `--self-test`, validates the menu entry and its `x-scheme-handler`, checks
  the icon and removes the package; the tarball is installed and removed as an
  unprivileged user.
- **Windows**: the MSI is installed with msiexec on the Windows Server 2022
  runner (program, Start menu entry, link handler, Programs and Features entry
  with publisher, `--self-test` through Media Foundation, reinstall over
  itself, removal). `console-desktop-win-e2e.yml` installs the same MSI in a
  fresh Windows 11 VM and runs the installed program headless against a real
  node (direct and relay paths, typed keystrokes, gamepad, decoded snapshot).
- **macOS**: a throwaway macOS VM builds the universal app, installs the .pkg
  with `installer`, checks both architectures, the icon, the signature, the
  `horcrux-console://` registration with Launch Services and `--self-test`
  through VideoToolbox, mounts the .dmg and removes the app.

### macOS lane (native build and test)

Linux CI only clippy-checks the Apple targets (`console-desktop.yml`); the real
macOS build and tests run on a Mac that is borrowed, not dedicated:

- **Runner**: label `macos-aarch64` (also `macos-arm64`, `macos-xcode-arm64`),
  a throwaway Tart macOS VM (Apple Virtualization.framework, image with Xcode
  and its command line tools, a fresh clone per job) managed by the
  `ctg-mac-ci-runner` daemon (`CanuteTheGreat/homebrew-tap`). Rust comes from
  rustup inside the job.
- **Gate**: the daemon runs VMs only while the owner's screen is locked, the
  Mac is on the home LAN (pinned gateway MAC; a VPN does not count) and on AC
  power. When the gate closes it freezes the VM within seconds and thaws it
  when the gate opens; after 10 minutes closed it cancels the job. A job
  therefore waits in the queue while the lane is closed. **Expect a job to be
  late, not red**; a run that was cancelled after a long closure is a gate
  event: re-run it (workflow_dispatch) instead of treating it as a code failure.
- **`console-desktop-macos.yml`** (main pushes to the client paths, or
  dispatch): native `cargo test` of `horcrux-media`, `horcrux-console-client`
  and `horcrux-desktop` on `aarch64-apple-darwin` (decoder = VideoToolbox),
  the universal `.app` / `.pkg` / `.dmg` (`ci/build-console-pkg.sh`), and
  `ci/macos-smoke.sh`: `--version`, `--self-test`, `--print-defaults` of the app
  from the .dmg, plus a headless `--exercise-input --type-text --snapshot`
  run (same assertions as the Windows e2e) against a throwaway node when the
  repository variables `MACOS_SMOKE_NODE`, `MACOS_SMOKE_VM`,
  `MACOS_SMOKE_CERT_SHA256` and the secret `MACOS_SMOKE_PASSWORD` are set;
  without them that step prints a NOTICE and is skipped. The Mac VM has no
  route into the Linux e2e jobs' nodes, so the node has to be one that is
  reachable from the home network.
- **Signing**: ad-hoc only. Developer ID signing and notarization stay off
  until the secrets `APPLE_APP_SIGN_IDENTITY` / `APPLE_PKG_SIGN_IDENTITY` exist
  (no Apple account is created for this).
- The lane never gates a branch merge (`ci.yml` does); the release workflow's
  `macos` job uses the same lane.

The Gentoo package `horcrux-console-bin` is cut by the same workflow for each
daily build from that build's stamped tarballs (`horcrux-console-<version>_p<stamp>-linux-<arch>.tar.gz`,
kept on the release for the three newest builds), with Manifest checksums.

## Remove

- Windows: Settings > Apps > Horcrux Console > Uninstall.
- macOS: delete *Horcrux Console* from Applications (and `sudo pkgutil --forget solutions.errant.horcrux.desktop` after a .pkg install).
- Debian/Ubuntu: `sudo apt remove horcrux-console`; Fedora: `sudo dnf remove horcrux-console`;
  Gentoo: `emerge --depclean app-emulation/horcrux-console-bin`; tarball: `./install.sh --uninstall`.

## Cursor and stream quality

The desktop client draws the guest's cursor shape, hotspot and position over
the picture when the guest display provides them. The cursor scales with the
guest picture. While the mouse is captured, use the configured release key
to reach the quality controls.

Click **Auto** in the toolbar above the picture to switch to **Manual**.
Click the bitrate, resolution scale or frame-rate control to cycle its
values. Right-click cycles backward. In the web console, select **Manual
quality** and choose the same settings from the dropdowns. Resolution scale
changes the encoded picture size while the guest keeps its display layout.

**Auto** uses the node's link adaptation policy. **Manual** requests a
target bitrate, resolution scale and frame-rate limit for this session.
The node applies its console profile, maximum encoding size and relay
uplink caps. A data-saver cap, when enabled, also applies.

## Sound and microphone

A VM with a virtual sound card can play audio through the desktop's default
output device. Press **Ctrl+Alt+S** to mute or unmute, or **Ctrl+Alt+Up/Down**
to change the volume in 10-point steps. Set the starting level with
`audio_volume` (0–100, default 100) and `audio_muted` in `console.toml`,
or use `--volume` and `--mute`. Linux desktop audio uses ALSA.

Press **Ctrl+Alt+M** to share the desktop's default microphone. The title
shows when it is on. Sharing requires a VM sound card, audio enabled on
the node, and a ticket with both `VM.Console.Input` and
`VM.Console.Audio.Mic`. Use the guest's sound settings to select the
virtual card's capture device. Sharing starts off and turns off when
the connection ends or reconnects. Where several viewers share a microphone,
the first active source feeds the guest until it stops.

The browser console has a **Play sound** button for browsers that require a
click before playing audio. The same button mutes playback.

## Files and printing

When the session allows files (the console user has `VM.Console.Files` on the
VM, file transfer is enabled on the node and the guest tools offer files) the
window title shows `Files: Ctrl+Alt+F`.

- **Files window**: press Ctrl+Alt+F (the key is the `files_key` setting, a
  W3C key code such as `KeyF`) to open or close it. It shows the guest's
  current folder (folders first), the transfers with progress and errors,
  and takes the keyboard and the mouse: nothing goes to the guest while it is
  open (keys the guest saw pressed are released first). Up/Down select,
  Enter (or a click on the selected row) opens a folder or downloads a file,
  Backspace goes up, the mouse wheel scrolls, Esc closes. When the session
  does not allow files, the window says why (`VM.Console.Files`).
- **Download**: the file is saved in `download_dir` (default: the Downloads
  folder of the user: `XDG_DOWNLOAD_DIR` on Linux, `~/Downloads` elsewhere).
  An existing name is never overwritten (`name (1).ext`).
- **Upload**: drop files on the window. They go to `upload_dir` in the guest
  (relative to the guest's file root; default: `Downloads` if the guest's
  root has it, else the root). Folders cannot be uploaded.
- **Guest printer**: whatever the guest prints to the Horcrux printer arrives
  as a PDF in `print_dir` (default: `download_dir`) and is opened with the
  system's viewer (`xdg-open`, `open`, `explorer`) when `open_print_jobs` is
  true. A message over the picture says where it was saved.
- Progress, completed transfers and errors also show as a line over the
  picture (running transfers stay, other messages for `files_notice_secs`)
  and in the window title.

Settings (`console.toml`, or `--download-dir`, `--print-dir`, `--upload-dir`,
`--open-print-jobs true|false` on the command line):

| key | default | meaning |
| --- | --- | --- |
| `download_dir` | empty: Downloads folder | where downloads are saved |
| `print_dir` | empty: `download_dir` | where print jobs are saved |
| `open_print_jobs` | `true` | open a received print job |
| `upload_dir` | empty: `Downloads` or the root | guest folder for dropped files |
| `files_key` | `KeyF` | key that opens the Files window with Ctrl+Alt |
| `files_notice_secs` | `6` | seconds a message stays over the picture |
| `clipboard` | `true` | text clipboard sync both ways (guest tools and VM.Console.Clipboard needed) |
| `clipboard_max_bytes` | `1048576` | largest text sent to the guest |
| `follow_window` | `true` | the guest's display follows the window size (dynamic resolution) |
| `follow_window_delay_ms` | `400` | the window must keep its size this long before the guest is asked |
| `view_only` | `false` | open sessions view-only (`--view-only`): watch without input, microphone or USB |

### Headless checks (CI)

With `--headless` the client can run the same transfers without a window and
put the result in the JSON report under `files`:

```
horcrux-console --headless --node https://node:8006 --vm 101 \
  --files-list "" --upload /tmp/a.bin:Downloads --download docs/r.txt:/tmp/dl \
  --wait-print 60 [--files-timeout-secs 120] [--download-dir D] [--print-dir D]
```

`--upload LOCAL:GUESTDIR` and `--download GUESTPATH:LOCALDIR` can be given
more than once. The report:

```
"files": {"allowed": true, "print": true, "error": null,
  "listing":   {"path": "", "root": "/root", "entries": [{"name","dir","size"}], "error": null},
  "uploads":   [{"local", "guest_path", "bytes", "secs", "error"}],
  "downloads": [{"guest_path", "local", "bytes", "sha256", "secs", "error"}],
  "prints":    [{"name", "path", "size", "mime"}]}
```

`horcrux-api/tests/hx_console_files_native.py` runs this against a real guest
(`desktop_files_e2e`).

## USB devices on Linux

Press **Ctrl+Alt+U** in an interactive console window to show the local USB
devices. Select a device and press Enter to attach it to the VM. Press Enter
again to disconnect, R to refresh the list, or Esc to return to the console.
Closing the console releases the device. After a reconnect, select it again.

The session needs both `VM.Console.Input` and `VM.Console.USB`, and the VM
needs a QEMU USB controller. If the VM was started without one, enable the
USB controller in its hardware settings and restart it. Install
`sys-apps/usbredir` on Gentoo or the package providing
`libusbredirhost.so.1` on other Linux distributions. The desktop user needs
access to the selected device through the local USB device permissions.
Unmount any filesystems on a local USB drive before redirecting it.

Webcams are redirected the same way: the list marks USB video-class devices
with `webcam`, and selecting one hands the whole camera to the VM (the local
system no longer sees it until the console closes).

Smart-card readers (USB CCID) are marked `smart card`. The reader and its card
appear in the VM, so the guest needs its own PC/SC stack (`pcscd` and `libccid`
on Linux, built in on Windows); a local `pcscd` holding the reader must be
stopped first.

The headless client accepts `--usb-device BUS-ADDRESS` with `--hold-secs`.
The bus and address are shown in the picker and in the first two fields of
`lsusb`. The USB end-to-end test uses a QEMU disk local to a throwaway
desktop-client VM and checks enumeration, disk contents, and removal from
the target guest.

### Sessions

`horcrux-console --node ... --vm ID --list-sessions` prints the console sessions of the guest you may see as JSON (your own; every user's with VM.PowerMgmt on the VM), `--end-session ID` ends one (your own, or any with VM.PowerMgmt). `--view-only` opens a session that only watches, even if your account may send input (the title shows `[VIEW ONLY]`).

## Versions, tags and CI of the client

The client has its own version and tags, independent of the Horcrux (hypervisor) release:

- Version: `version` in `horcrux-desktop/Cargo.toml` (`ci/console-version.sh` prints it; the client crates `horcrux-console-client` and `horcrux-console-ffi` carry the same number). The Android `versionName/versionCode` and the iOS `MARKETING_VERSION` follow their store tracks.
- Release: `ci/release-console.sh X.Y.Z` bumps the three crates and creates the tag `console-vX.Y.Z`; pushing that tag runs `console-desktop-release.yml`. The Horcrux `v*` tags (`ci/release.sh`) no longer build the client.
- CI: a branch that touches only client paths (the desktop app, the Android and iOS apps, the client core and FFI crates, their packaging, build scripts and e2e scripts, docs) skips the hypervisor matrix in `ci.yml` (plan output `client`): Check and the "Client tests" job run instead. `iso-guard.yml` does not start for the client crates. The console workflows (`hx-console-e2e`, `console-desktop`, `console-android`, `ios-app`) run on main and by dispatch.
