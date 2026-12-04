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
