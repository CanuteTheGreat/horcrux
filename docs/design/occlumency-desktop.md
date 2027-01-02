# Occlumency desktop: one screen, every window in the colour of its domain

Status: design with a decision, 2027-01-02. Nothing in this page is built yet; the build is sliced (see the end) and each slice's
own page will say what a run shows. Today (OCCLUMENCY-FRAMES.md) there is one viewer per domain that shows a whole guest screen
inside a frame the host draws. This page decides how **one window** of a guest gets to the host's screen.

## The constraints that decide it

The host side is Rust, runs without root as the desktop user, one process per domain, under seccomp (plus Landlock), and sees only
**finished pictures, sizes and titles**: never guest drawing commands, never GPU buffers, never file descriptors from the guest.
The guest is untrusted: whatever runs in it may be hostile, so the guest side may be as large as it likes; the host side must be
small enough to read in an afternoon. The border, label and title prefix are drawn by the host from the signed domain record
(FRAMES.md: colour by name from a fixed palette), into pixels the host owns.

## The options

| | A. Wayland proxy over vsock | B. One picture stream per window (guest compositor + finished pictures) | C. RDP RAIL |
|---|---|---|---|
| What crosses vsock | The guest's Wayland protocol, forwarded (requests, shm pools, dmabuf, subsurfaces, popups, data offers) | Fixed-size messages: create, title, size, popup offset, damage rectangle with raw pixels, destroy | RDP PDUs: bitmap codecs, RAIL orders, virtual channels |
| Host code that reads guest data | Large: a Wayland server or client-side translator for a guest-controlled protocol with fds and shared memory (Sommelier and wayland-proxy-virtwl are of this kind and want GPU buffers for speed) | Small: one parser of about 6 message types, every length capped before allocation, no fds, no nesting (estimate 600 lines of Rust) | Large: an RDP client with RemoteFX/H.264/RLE decoders (a full client is a large crate; codecs are classic memory-safety targets, and H.264 means a C library) |
| Language / rights of that code | Rust or C, Wayland socket plus shm mapping | Rust, no `unsafe` in the parser, rights: the desktop user, AF_UNIX + AF_VSOCK only | Rust plus C codec libraries |
| X11 programs in the guest | Only through Xwayland in the guest | Same: Xwayland inside the guest compositor; the host never sees X11 | Xrdp/RAIL is weak on Linux (no real per-window RAIL for Wayland; xrdp's is X11-only and fragile) |
| Speed without a GPU in the guest | Needs dmabuf/virtio-gpu for video, otherwise shm copies | Software rendering in the guest (pixman/llvmpipe), damage rectangles, raw pixels: the VM is on the same host, and vsock moves well over 1 GB/s. 720p at 30 fps raw is 110 MB/s | Codecs cost CPU on both sides; best on a slow link, worse on one machine |
| GNOME, KDE, XFCE hosts | Host windows are ordinary xdg_toplevel clients | Same | Same, if the host client draws its own windows |
| Windows guests later | Needs a Wayland compositor that does not exist on Windows | A Windows agent captures each window (Windows.Graphics.Capture) and speaks the same six messages | The natural fit, and the reason to keep C on the list for Windows |
| Guest agent size | Small proxy | Large (a compositor), but in the guest, so it is not part of the trusted base | Off the shelf (xrdp, Windows) |

## Decision

**Option B.** The guest runs `hx-guest-windows`: a small Wayland compositor (smithay, software rendering) with Xwayland, started in
the guest user's session. It composes guest applications itself, so the guest's own applications, popups and menus are its clients.
For each toplevel and each popup it sends the **finished pixels of that surface** plus a few integers over one vsock connection.
The host runs `horcrux-occ-win`, one process per domain. It maps each guest surface to one host window and draws everything that
makes the window trustworthy itself.

Reasons, in order of weight:
1. **Least host code on guest data.** The whole host-side input is six message types with hard caps (below). A is a protocol with
   a shared-memory and fd model the guest controls; C brings in codecs. B moves that complexity into the guest, where it costs nothing
   in trust.
2. **The host never sees drawing commands or GPU buffers.** Only finished BGRX rectangles; the guest's GPU or lack of one is its own matter.
3. **X11 programs work** without the host knowing X11 exists.
4. **Fast enough without a GPU,** because the transport is the same machine. If a 720p video measures badly (task step 6), the fix is
   damage tracking and a host-side memcpy budget, not a codec on the host.
5. **Windows later** speaks the same messages; RAIL stays the fallback for Windows guests that cannot run an agent.

Costs we accept: the guest agent is a real compositor (window management, clipboard and drag-and-drop translation, input method);
no GPU acceleration in guest windows; pictures are raw, so a busy window costs memory bandwidth (measured in slice 6).

## The host side

* **Process**: `horcrux-occ-win --domain NAME`, started by `horcrux desktop start` (or by the app menu) as the owner, not root.
  It gets its label (text, colour **name**, verified flag) from the launcher through an inherited pipe; the launcher got it from the
  node's signed record. The process has no network and no access to the node. It cannot read a colour from the guest, ever.
* **Sandbox**: after setup, Landlock (nothing except `$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY`) and a seccomp allow-list (read/write/recvmsg/
  sendmsg, mmap/munmap, memfd_create, futex, poll; `socket` only for AF_UNIX and AF_VSOCK, `connect` done before the filter). A violation kills
  the process and with it only that domain's windows. One process per domain means a bug in one parser cannot draw in another domain's frame.
* **Transport**: the guest connects to the host on vsock port 4110 (next to 4100-4102 of the policy services); the peer CID must equal
  the domain's signed CID, checked at `accept()`. One connection, one window table.
* **Messages, guest to host** (all little-endian, 8-byte header `len:u32 type:u8 pad`, `len` capped at 16 MiB and checked before any
  allocation; an unknown type or a malformed one closes the connection): `CREATE(id, kind toplevel|popup|tooltip, parent, x, y)`,
  `TITLE(id, utf8)` (at most 256 bytes), `RESIZE(id, w, h)`, `FRAME(id, x, y, w, h, w*h*4 bytes)`, `DESTROY(id)`, `APPID(id, ascii)`.
  **Host to guest**: `FOCUS(id, bool)`, `KEY`, `POINTER`, `CONFIGURE(id, w, h)`, `CLOSE(id)`, `PING`. Nothing of the host's screen or of
  other windows is ever sent: the guest learns window sizes only from its own requests and input only for the focused window.
* **Drawing**: the host's window is an `xdg_toplevel` (popups and tooltips: `xdg_popup` with no grab, parented to the toplevel).
  Its `wl_shm` buffer belongs to the host: a border of 4 px in the label colour, a label bar with text and colour **name**, and the guest's rectangle
  **copied into the inner rectangle only**, clipped. The guest's picture can never reach the border pixels, by construction (the same
  compose tests as FRAMES.md `hostile_*`, headless). Title: `[WORK] ` plus the cleaned title, set by the host through `xdg_toplevel.set_title`.
* **Rules the host enforces, not the guest**: limits on windows per domain (default 32), size (16 to 8192 per side, 64 Mpixel), rate
  (windows created per second and frames per second per window; excess frames are dropped, excess creates refused); titles stripped of C0/C1 control, bidi
  (U+202A-202E, 2066-2069, 200E/F, 061C) and line separators, and cut at 120 characters; fullscreen and maximise only from the owner's action on the host window,
  with the bar and border kept and an always-visible "leave full screen" button; key events go only to the window that has `wl_keyboard` focus
  on the host; the host never requests activation (`xdg_activation` is not bound) and never binds layer-shell, so it cannot be above the panel or the lock screen.
* **Desktops**: the same client code on GNOME (mutter), KDE (kwin) and XFCE. XFCE has a Wayland session only through a wlroots compositor (labwc) and is
  experimental; slice 1 is tested on all three but a plain X11 session is **not** supported (backlog file). Server-side decorations are refused
  (`zxdg_decoration` asks for client-side) so the host draws exactly one bar everywhere. Stacking, placement and focus-stealing prevention for windows that
  carry no activation token belong to the host compositor; the guest cannot raise a window, place one or take focus. We rely on that, and the
  hostile test records, per desktop, what the compositor actually did.
* **Questions and clipboard**: copy, paste and files still go through the policy engine (FRAMES.md). The question box is drawn by `horcrux-occ-win`
  inside the window that asked, over the guest's pixels, and that window takes no input until answered; only a click in the box answers, and the node checks the owner.

## Known limits (stated now, so nobody is surprised)

* The guest can draw a fake border inside its own picture; the real one is at the window edge. Same limit as FRAMES.md.
* Another domain's window or a host window can overlap a question box; the order is the host compositor's, not ours. A guest cannot cause the overlap by itself.
* The host compositor is in the trust base. A compositor bug or a host-side screenshot tool sees every window.
* Guest applications in the same domain can see each other's windows (they share the guest compositor); isolation is per domain, as in Qubes.

## Slices

1. Linux guest agent package + `horcrux-occ-win` + border/label/title, move/resize/focus/close, several windows, popups (slice 1, usable alone).
2. The hostile-guest lab (extends FRAMES.md tests): every rule above with a hostile agent.
3. Clipboard and files through the existing policy and the host-drawn question.
4. Application menu per domain, web page and command line, plain help texts.
5. Measurements (key to picture, CPU, against today's viewer), pictures of three desktops, positioning.json.

Backlog (not built here, sized in `docs/backlog/`): Windows guests, sound per window, more than one monitor, X11 host session.
