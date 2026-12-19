# Conversion framework (`horcrux-convert`)

Milestone M0 of [docs/design/occlumency-and-patronus-vm.md](design/occlumency-and-patronus-vm.md) (section 12). One engine for every
`<product> convert <target>` command, with per-target adapters. **M0 ships no adapter that changes a host**: the framework is a
library plus test doubles, and the first real use is the read-only preflight of the Occlumency role (M1).

| Part | Where | What it does |
|---|---|---|
| Preflight library | `crates/horcrux-convert/src/preflight.rs` | Read-only checks returning `{id, status ok/warn/block, evidence, fix_hint}`: CPU virtualisation, IOMMU and interrupt remapping, TPM 2.0, UEFI/Secure Boot, kernel config against a fragment, ZFS root, boot environments, `/boot` space, encryption, RAM, cluster membership, host listeners, guests with host-device dependencies, per-device IOMMU group isolatability, self-cut risk of the session's own network path. Firmware settings are reported, never changed. |
| Probe | `probe.rs` | Reads everything under a root directory, so the same checks run on `/` and on synthetic hosts (golden tests). |
| Dry-run report | `plan.rs` | Verdict `GO` / `GO-WITH-WARNINGS` / `NO-GO`, blockers, exact change list, expected downtime, rollback, and the hash of the inputs. Apply refuses when the machine changed since. |
| State file | `state.rs` | `/var/lib/<product>/convert/<id>/state.json` (`schema_version, from, to, host, inputs_hash, stages[{name,status,ts}], be_names, claims, reboot_needed`), written atomically; `report.json` beside it. |
| Engine and adapter trait | `engine.rs` | `preflight -> plan -> snapshot -> stage -> apply stages -> awaiting-reboot -> verify -> done`, with the rollback contract below. |

## Rollback contract (enforced by the engine, tested with a crash and a failure injected after every stage)

* A stage writes a `running` marker before it runs and `done` after, so a crash is visible; stages must be idempotent and `resume` re-runs the one left `running`.
* A failed or aborted run always has `rollback` available until `done`; rollback runs the inverse of every stage that ran (or may have), newest first, and can be repeated after a failure.
* The tool never reboots: it stops at `awaiting-reboot` and records `reboot_needed`; the owner approves the reboot per host and `resume` continues.
* One active conversion per host; `NO-GO` and stale plans are refused.
* Nothing deletes the old boot environment for seven days (`state::be_deletable`).

## Not done yet (honest list)

Quorum margin and HA-group checks need the live cluster API (M3); the guest/hostdev and listener checks are heuristics over
files and `/proc`; no check measures real VFIO or TPM behaviour (that needs the lab-hardware lane, design 11.7).
