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

The Gentoo package `horcrux-console-bin` is cut by the same workflow for each
daily build from that build's stamped tarballs (`horcrux-console-<version>_p<stamp>-linux-<arch>.tar.gz`,
kept on the release for the three newest builds), with Manifest checksums.

## Remove

- Windows: Settings > Apps > Horcrux Console > Uninstall.
- macOS: delete *Horcrux Console* from Applications (and `sudo pkgutil --forget solutions.errant.horcrux.desktop` after a .pkg install).
- Debian/Ubuntu: `sudo apt remove horcrux-console`; Fedora: `sudo dnf remove horcrux-console`;
  Gentoo: `emerge --depclean app-emulation/horcrux-console-bin`; tarball: `./install.sh --uninstall`.

# Horcrux Console desktop client

`horcrux-console` (crate `horcrux-desktop`) shows a VM's Horcrux Console in a
native window on Linux, Windows and macOS. Settings live in
`~/.config/horcrux/console.toml` (Linux), `%APPDATA%\horcrux\console.toml`
(Windows) or `~/Library/Application Support/horcrux/console.toml` (macOS);
every key has a default and can be overridden on the command line
(`horcrux-console --help`, `--print-defaults`). The design is in
`docs/design/horcrux-console.md`.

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

## USB redirection

When the node allows USB (`hello.usb`) the title shows `USB: Ctrl+Alt+U`.
That key (`usb_key`, a W3C key code) opens a window that lists the USB
devices of this computer; Up/Down select, Enter redirects or releases one.
Redirected devices disappear from this computer and appear in the VM.

- `usb_auto = ["0403:6001"]` (or `--usb VID:PID`, repeatable) redirects
  matching devices as soon as the session is up.
- Linux: a kernel driver bound to the device is detached for the session and
  re-attached afterwards (a notice says so); udev rules must let the user
  open the device. Windows: devices need a WinUSB driver. macOS: the device
  must not be claimed by the system.
- Headless: the JSON report has a `usb` section (devices, state, events);
  `--usb-timeout-secs` (60) is how long to wait for the attach.
- Build: feature `usb-vendored` (default, static libusb); `usb` uses the
  system libusb; `--no-default-features` builds without USB.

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
