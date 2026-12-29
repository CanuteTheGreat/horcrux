# The USB VM and the audio VM (Occlumency M7, slice "svcvm")

USB controllers and the sound chip are DMA-capable, driver-heavy hardware. On an Occlumency host the host kernel has neither driver: the role claims the PCI
function with `vfio-pci` (`vfio-claim`, the same script as for the network card), and a small service VM owns it. **Opt-in:** a host with no
`/etc/horcrux/occlumency/svcvm.toml` is not changed in any way by installing the package (`gentoo/sys-apps/horcrux-svcvm`); it keeps its own USB and sound.

## What it is

* **USB VM** (CID 11): owns the xHCI controller. Its kernel boots with `usbcore.authorized_default=0` and the agent keeps every interface unauthorized, so a device
  that is plugged in is *enumerated* but no driver binds to it. The agent lists the devices (vsock port 4300, JSON lines, size-capped; the VM is untrusted and the
  host validates every field), and the **host** decides, then tells the agent to authorize exactly the interfaces it approved.
* **Audio VM** (CID 12): owns the HDA controller and plays with ALSA (`aplay`). It has no capture node in use at all.
* **Supervisors** (`horcrux secure svcvm run`, `crates/horcrux-svcvm`): modelled on the net VM: fail closed, QEMU as its own unprivileged account under seccomp with an empty
  capability set, the VFIO group handed over as an fd, no disk, no network, no display, restart with back-off, a hung VM (no answer) is killed, a boot loop ends
  `failed` and **stays down** (no device for anybody) until `horcrux secure svcvm restart`. A restart of the service or an update of the package does not stop the VMs.
* **State** `/var/lib/horcrux/migrate/m7/svcvm/state.json` (`schema_version` 1, a newer version is refused) with `audit.jsonl` (rotated at 4 MiB): it is in the
  dataset that survives a boot-environment rollback.

## The USB rules (one engine, `usb.rs`, unit tested)

| Device | What happens |
|---|---|
| **new keyboard or pointer** (key = `vid:pid:serial@port`) | **Held.** A prompt appears (`horcrux secure svcvm pending`, the UI page "USB and sound"). Nothing binds before you answer. |
| no answer within `prompt_timeout_secs` (default 120) | **Denied** (timeout = deny), audited, and it asks again the next time it is plugged in. |
| keyboard you approved | typed text goes to the **console**, never to a domain. Approving a keyboard "for a domain" is refused. |
| **storage** | Held. You choose **one** domain (and read-only or not). Never two domains at once, never the host; a second grant needs `revoke` first. |
| composite device (storage that also shows a keyboard interface: the BadUSB shape) | Held with a flag; when approved only its **storage** interfaces are authorized, the HID interface stays dead. |
| a device that changes its class after you approved it | Held again with the flag `class-changed`. |
| hubs | authorized in the USB VM only (so devices behind them can be seen), never offered to a domain. |
| anything else (printers, audio, video, wireless, unknown, vendor-specific) | Denied. |
| more than `max_devices` devices, or an invalid report | The whole report is dropped, an error is shown, nothing is authorized. At most 64 prompts are ever pending. |

CLI: `horcrux secure svcvm status|pending|allow ID [--domain NAME] [--read-only]|deny ID|forget KEY|revoke KEY|audio list|audio set DOMAIN --play true|false|audit`.
API: `/api/occlumency/svcvm` (GET, `POST restart`, `POST usb/pending/:id/allow|deny`, `DELETE usb/devices/:key`, `POST usb/devices/:key/revoke`, `PUT audio/:domain`),
RBAC area `occlumency` (read = Sys.Audit, change = Sys.Modify), answer 424 when svcvm is not configured.

## Sound

One PCM stream per domain: the domain connects to the host on vsock port 4311 (`s16le`, 48000 Hz, 2 channels only, size and rate capped at 2x real time), the host
identifies it by its vsock CID (`/run/horcrux/occlumency/domains.json`; an unknown CID gets nothing), and relays it to the audio VM (port 4310), which mixes the
streams into the one codec. Domains cannot reach each other or the audio VM directly.

* **Muted by default** for the trust colours `red` and `black` and for a domain with no colour; `blue`/`green`/`yellow`/`orange`/`gray` may play. You can change one
  domain at any time (also while it is playing); a muted domain's samples are **read and discarded at the host and never reach the audio VM**.
* **No capture.** Port 4312 is closed by the host, the audio VM never opens a capture node, `capture=true` is refused by API and CLI. There is no microphone in this
  version (a later version would need its own prompt per use).

## What the tests prove (and what they do not)

Proven in CI (workflow `occlumency-svcvm.yml`, nested KVM: L0 runner, L1 = the hardened host kernel with no USB and no sound, L2 = USB VM, audio VM and domains,
with an *emulated* xHCI controller carrying a hub, three keyboards and a disk, and an *emulated* Intel HDA codec whose output L0's QEMU records to a WAV file):

* the host has no USB/sound driver built in or loaded, no USB device, no sound card, no `/dev/snd`; the controllers are claimed by `vfio-pci`
* **nothing binds in the USB VM before the owner answers**; approved keyboard binds; denied and unanswered keyboards (also one behind a hub) stay dead; timeout = deny
* storage is refused for a keyboard target, for the host and for "nobody"; storage goes to the one chosen domain; revoke deauthorizes
* a **crashing** USB VM is restarted and remembers your answers; a **lying** one (keyboards reported as disks, invented keyboards) gets nothing authorized; a
  **flooding** one is dropped and the host stays responsive; a **hanging** one is killed and restarted; a **boot-looping** one ends `failed`, stays down and gives
  nobody a device; in every case no domain and not the audio VM was touched (pids and vsock devices compared)
* **a tone sent by an unmuted domain is found in the emulated codec's output** (Goertzel on the WAV); **a muted domain's tone is not**; an unknown CID's is not;
  unmuting takes effect; capture is closed; an audio VM crash is restarted without touching the USB VM or the domains
* the package alone changes nothing: `occlumency-svcvm-migrated.yml` installs a *published old image*, runs the normal update, adds the package files and the CLI,
  and shows the service inactive, the host's USB/sound/modules/driver bindings identical, no state written, the guest's data unchanged, also after a reboot.
  `tools/svcvm/test_package.py` checks the ebuild (it installs two inert units and enables or starts nothing).

**Not proven:**

* **Any real hardware.** Emulated xHCI and HDA are not a real controller, and an emulated IOMMU gives no real DMA isolation. Which IOMMU group a real xHCI or HDA is
  in (and whether it shares one with the console or the passphrase keyboard) is exactly what `docs/design/occlumency-svcvm-hardware-test.md` asks you to read first.
* **That a USB device reaches a domain.** This version builds the *gate*, not the pipe: the host decides what the USB VM may bind, and the test sees the kernel in
  the USB VM bind or not bind. There is no USB/IP-style forwarding of storage blocks or input events from the USB VM to a domain or to the console yet. Approving
  storage records the grant and authorizes it in the USB VM; the data path is a later step. Read the table above as the *policy* the forwarding will obey.
* **A compromised USB VM is contained from the host and the domains' memory, not from input it can fake.** Like Qubes' `sys-usb`, a USB VM that is taken over can
  inject keystrokes for devices behind its controller. That is why a new keyboard asks, why approved keyboards go only to the console, and why you should keep the
  passphrase keyboard on a controller the role did not claim.
* A real sound card's mixer, latency and format quirks; only s16le/48000/2 is accepted, other formats are refused rather than converted.
* The ebuild by an `emerge` (the package is not on the binhost yet).

## Privileges

The two service files are listed in `PRIVILEGES.md`. The unit has `CAP_SETUID/SETGID/SETPCAP` (the launcher drops QEMU to the VM's own account), `CAP_FOWNER/DAC_OVERRIDE`
(ACLs on exactly the files the QEMU command line names), `CAP_SYS_RESOURCE` (memlock for a VFIO guest), `CAP_KILL` (end a hung VM); `AF_UNIX` and `AF_VSOCK` sockets only; no
network capability. `ConditionPathExists=/etc/horcrux/occlumency/svcvm.toml` keeps it inert on a host that did not choose the role.

## Kernels

The guest kernel profile `svc` (`tools/kernel/svc.config` on top of the test-guest config) carries the USB host stack, HID, SCSI disk, input, ALSA and Intel HDA. They are
in the **guest** profile only. The host kernel fragment is unchanged, so the published kernel line count (`docs/occlumency-kernel-count.json`) is unchanged.
