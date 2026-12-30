# horcrux-api: splitting the crate along its borders (2026-12-30)

## Why
`horcrux_api` is one crate of ~108k lines (86k of them HTTP handlers). rustc needs its memory for the type check and the LLVM
codegen of ~245k monomorphized axum/serde items, and that grows with every feature: 4.9 GB at 2723454c (2026-12-29), 5.4 GB (dev) to
5.8 GB (release, Build-1) on the rw-man x86 runners after the storage/network helper landed, 6.5 GiB on a HOGSMEADE guest, in job
containers of 6-7 GiB (main run 69561, Build-1: "job memory limit: horcrux_api, 6.5 GiB"). The job memory is not raised; the crate is cut.

What was measured (arm64, 2 CPUs, `ci/rustc-peak.py`, rustc process tree; x86 is ~14 % higher for the same code):
| compile | before | after landing 1 |
|---|---|---|
| dev lib | 4.38 GiB | 3.35 GiB |
| test lib | 4.98 GiB | 4.43-4.66 GiB |
| release (workspace, Build-1) | 4.62 GiB | 3.62 GiB (job 4.06) |
Per-profile levers that were tried and are NOT the cause: opt-level (z/s/1), codegen-units (4/16/32/64), lto off, CARGO_BUILD_JOBS
(2 vs 8): all within 0.2 GiB of each other, except fewer codegen units, which raise it. `debug=0` saves 0.24 GiB. The release profile of the
crate costs ~0.25 GiB over dev; the time series on x86 shows +0.3-0.4 GiB since e5ed37b6 and +0.8 GiB on a guest.

## What landing 1 did
New crate `crates/horcrux-api-handlers` (module path `horcrux_api_handlers::handlers::<module>`; `horcrux_api::api::<module>` keeps
working through `pub use`). It holds `AppState` (`state`), `init`, and the handler modules that need nothing else of horcrux-api:
auth, tls, occlumency_policy, occlumency_domains, metric_servers, node_memory, tasks, unavailable, config_merge, system_admin, ceph_install,
ceph_admin, net_dhcp, sdn_zones, security, access_log, vm_import, storage_volumes, vm_hw, protection, storage_content, peer (the peer-call
helpers of drain.rs). ~36k lines, 33 % of the crate. The two places where the moved code called back into horcrux-api are function
pointers on `AppState` (`vm_starter`, `ws_side_channel_factory`), set where the state is built (app/mod.rs).
Tests of the moved modules now run as `handlers::...` in the same "Unit tests" job (ci.yml: `-p horcrux-api -p horcrux-api-handlers`);
ci/test-names.txt records the 466 renamed executions.

## Check
`ci/rustc-peak.py` (every compile of horcrux_api, horcrux_api_handlers, horcrux_ui, in every job via ci/rustc-big-lock.sh) now FAILS the job
when the rustc process tree needed more than `RW_PEAK_FAIL_GB` (6.0 GB): `::error title=rustc-peak-budget::` in the branch that grew the crate.
The 0.5 GiB headroom warning to the job limit stays. Self-test: ci/test-rustc-big-lock.sh.

## Next landings (each one compiles and tests on its own)
1. drain + guest_state + sandbox + ct_move + vm_migration + migration_peer (~9k): they call each other in a ring; move them together.
2. hx_console, hx_console_ask, hx_cluster (~3.5k), then ha_loop/ha_fence_agent/idle_power (~3.6k).
3. proxmox_import, libvirt_import, ovf, import_cleanup (~12k): need vm_hw (moved) and guest_state (step 1).
4. app/ (13k): the router itself stays; app/routes/* are one-line registrations.
Rule for every step: a module moves only when everything it calls moves with it or is reached through AppState, never a back-edge crate dependency.
