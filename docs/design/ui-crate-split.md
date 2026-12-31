# horcrux-ui: splitting the web UI crate (2026-12-31)

## Why
`horcrux_ui` (horcrux-api/horcrux-ui, ~99k lines of Leptos `view!` pages) needed 6.16 GB of rustc memory in the dev wasm build of
incus-vm-console.yml (run 72855, budget 6.0 GB: `rustc-peak-budget`), 5.5-5.8 GB in ci.yml's release build (Build Web UI) and 4.3 GB in the
dev unit-test build. The crate grew 1.3 MB of source in one day (the v2 UI, 2026-12-23 .. 12-25: 3.30 MB -> 4.60 MB of .rs between 12-21 and
12-25; 4.68 MB now); the peak followed it (rustc tree, `RUSTC-PEAK horcrux_ui (rlib)` in the Incus VM console job: 5.61 GiB on 12-29 22:24
(69436), 5.82 GiB on 12-30 03:58 (69860), 5.67 GiB 12-30 12:10 (70724), 5.73 GiB = 6.16 GB on 12-31 13:18 (72855)). Before 12-29 the
line did not exist in the logs. The job memory is not raised; the crate is cut.

## What costs memory
Not one module: the type check and the LLVM codegen of ~100k lines of `view!` macro output (every page expands to a few thousand
monomorphized closures) in ONE rustc, so it scales with lines. Per directory (lines): classic pages 57.5k (system 7.2k, kubernetes 7.2k,
ha 4.4k, monitoring 4.0k, auth 4.0k, nas 3.6k, backup 3.1k, storage 2.2k, top-level pages 20k), v2 pages 26k, api client + serde types 12k
(`api.rs` alone is 9.3k lines of derives), shared components 1.7k. No big static table and no generic-heavy module stands out; the fix is
the crate border, not a function.

## The split (all three layers compile on their own, in this order)
| crate (path) | holds | depends on |
|---|---|---|
| `horcrux-ui-base` (`crates/base`) | `api`, `components`, `features`, `poll`, `titles`, `utils`, `webauthn`, `websocket` | - |
| `horcrux-ui-pages` (`crates/pages`) | `pages` (classic UI) | base |
| `horcrux-ui-v2` (`crates/v2`) | `ui2` (v2 world) | base, pages |
| `horcrux-ui` (`src/lib.rs`, `src/main.rs`) | `App`, routes, the wasm entry point | all three |

All under `horcrux-api/horcrux-ui/crates/`. Files moved with `git mv` and were not edited, so history, blame and open branches follow
(`git mv` of whole directories: `src/pages` -> `crates/pages/src/pages`, `src/ui2` -> `crates/v2/src/ui2`, `src/api*`, `src/components`,
... -> `crates/base/src/`). Every new crate re-exports the layers below it under the old names (`pub use horcrux_ui_base::{api, components,
...}`), so `crate::api::..`, `crate::components::..`, `crate::pages::..` inside moved files, and `horcrux_ui::api`, `horcrux_ui::pages`,
`horcrux_ui::ui2` for tests/api_contract.rs and main.rs, all resolve unchanged. Test names are unchanged (`pages::..`, `api::..`, `ui2::..`).
What had to change in code: `api.rs` called two helpers in pages (`nic_speed_label`, `split_command`): the functions now live in
`utils` and pages re-exports them; four `pub(crate)` functions of `pages::login` that ui2 uses became `pub`.

## Measured
See the table in the landing's result and the commit message (arm64, 2 CPUs, CARGO_INCREMENTAL=0, rustc tree, same flags as CI).

## Rules for new code
- A page goes where its dependencies are: classic pages in `crates/pages`, v2 in `crates/v2`, a type or helper two pages share in `crates/base`.
  Never a dependency from a lower crate to a higher one (api.rs must not call a page: move the function down).
- `ci/rustc-peak.py` checks every compile of the five big crates in every job (via ci/rustc-big-lock.sh, which also serialises them): a
  warning from 80 % of the budget (4.8 GB of 6.0), failure above it. The UI crates have a lower budget of 4.5 GB (`ci/mem-budget.json`,
  "rustc_peak_gb"): from 3.6 GB the compile warns, above 4.5 GB it fails. ci.yml's Build Web UI (release wasm) and the unit/test builds
  run on every push that touches Rust, so a branch that grows a crate shows the warning in its own run weeks before it blocks.
- When `horcrux-ui-pages` warns, split it along `pages/system`, `pages/kubernetes`, `pages/ha` (they only use base and each other through
  `pages::mod`'s re-exports); when `horcrux-ui-v2` warns, `ui2/pages/*` is the border (storage, network, backups, guests, console).
