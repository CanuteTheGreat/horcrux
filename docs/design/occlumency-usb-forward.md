# A USB device through the USB VM to the domain the owner chose (design, slice 1 of several)

Status: **only the host's decisions exist** (policy rules, the forwarding state machine, the relay rules, fuzz targets). **No device reaches a domain yet.**
`docs/QUBES-COMPARISON.md` keeps saying so until a run on main shows otherwise.

## The path (chosen: usbip's kernel stub and virtual host controller, carried over vsock through the host's relay)

```
USB VM                               host (this repo)                         domain
hx-usb-agent  --vsock 4320 hello-->  relay: token + CID check  <--vsock 4321-- guest agent (its own CID only)
  usbip-host stub (kernel)  <=== opaque bytes, copied both ways, never parsed ===>  vhci_hcd (kernel)
```

* **Why this and not the host binding the device:** the host never binds a driver and never reads descriptors; it sees the ids and interface class
  triples the USB VM's agent reports (already the case for the gate) and moves opaque bytes. A compromised USB VM can still see and alter the
  data of the devices behind its controller (see THREAT-MODEL.md); it cannot reach the host or a domain's memory by this path except through
  the kernel USB/IP parser inside the domain (vhci_hcd), which is the remaining attack surface on the domain side.
* **Why vsock through the host and not VM to VM:** vhost-vsock routes guest to host only. The relay is also where the rules live: who may connect
  (CID), which token, how long, and that a dead end ends the other.
* Hand-over uses the kernel's own interface: the agent writes the connected socket to `usbip_sockfd` of the stub, the guest agent writes
  `port sockfd devid speed` to vhci's `attach`. The USB/IP import handshake is replaced by one header line `HXD1 <devid> <speed>` that the
  guest agent validates.

## What exists in this slice

| Piece | Where | Shown by |
|---|---|---|
| `[[usb]]`, `[[mic]]` rules, default deny, specificity, input refused at parse and at decision, preview/undo as loosening | `crates/horcrux-policy` (`devices.rs`, `parse.rs`, `compile.rs`, `diff.rs`) | `tests/devices.rs` |
| Forwarding state machine: owner-started only, host-drawn ask, identity cut-off, unplug / domain stop / USB VM restart, bounds | `crates/horcrux-svcvm/src/forward.rs` | `tests/forward.rs` |
| Relay: strict hello, CID-checked pairing, opaque pump | `crates/horcrux-svcvm/src/relay.rs` | `tests/forward.rs` |
| Fuzz targets | `fuzz/fuzz_targets/svcvm_hello.rs`, `svcvm_usb_report.rs` (and `policy_parse`, which now covers the new tables) | 30 to 40 s smoke runs, not the 60 minutes |

## What is not built (the next slices, in this order)

1. **Daemon glue:** `Gate` over the compiled policy, the listeners on 4320/4321 (CID checked against `domains.json`), `request/answer/stop` in `ops`, the `horcrux secure svcvm forward|forwards|stop|answer` commands and API routes (RBAC area `occlumency`), a status file.
2. **USB VM:** `export`/`unexport` ops in `hx-usb-agent` (bind to `usbip-host`, connect to the host, header line, `usbip_sockfd`); the `usbvm` kernel profile needs `CONFIG_USBIP_CORE`, `CONFIG_USBIP_HOST` built in (no modules in that VM). New image package.
3. **Domain:** the guest agent side (`vhci_hcd` loaded on demand, `attach`/`detach`), in `horcrux-guest-tools`; a domain kernel without `vhci_hcd` gets a plain message.
4. **Disposable domain, one action:** "open this stick in a disposable domain" = create the disposable domain, ask (policy), forward, in one owner action; web page and command line.
5. **Microphone:** `capture` in the audio VM agent, vsock port 4312 opened only when `[[mic]]` says allow, or ask (host-drawn question) and a visible sign while recording (frame/label bar of the console viewer and a line in `status`).
6. **Hostile lab** (nested KVM): an emulated bad device (wrong lengths, endless descriptors, identity change, thousands of plug events), a hostile domain and a hostile USB VM that send garbage on 4320/4321; the host, the other domains and the net VM stay up.
7. **Both inits, fresh and migrated install, 60 minutes of fuzzing, positioning.json and THREAT-MODEL.md** updated with the run ids that show it.
