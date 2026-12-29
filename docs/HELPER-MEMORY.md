# Memory rules for helper programs and the OOM order of guests

Why: on 2026-12-28 a nightly vulnerability scan (`grype`, started by horcrux-api) grew to 6.4 GB on a 31 GB hypervisor whose RAM was
full of guests and whose zram swap was full. The kernel had to do a *global* OOM. The next victim could have been a router guest.

## Helpers (`horcrux_common::helper_guard`)
* **Admission** (scanner, detection tools): the helper does not start when `MemAvailable` minus a reserve (a tenth of RAM, at least
  1 GiB) is too small, when swap is more than 80% used, or when memory pressure (PSI some avg10) is above 20%. A scan then ends as
  `skipped`: "not scanned: too little memory ...". It never keeps an older "ok" on the page.
* **Limits** (every guarded helper): own cgroup `horcrux-helpers/<class>` with a hard `memory.max` (a small share of RAM, a class
  ceiling, never more than half of what is spare), `memory.swap.max=0`, `memory.oom.group=1`, CPU weight 10, IO weight 10,
  `oom_score_adj` +1000, nice 15, idle IO class. The parent cgroup holds all helpers together (a tenth of RAM, no swap).
* Classes: scanner 5% of RAM / 2 GiB, probe 4% / 1.5 GiB, archive 5% / 1.5 GiB, convert 3% / 1 GiB. Archivers (backup, restore) are
  limited but never refused.
* **Backstop**: the manager's own cgroup gets `memory.max` = a quarter of RAM (2 to 16 GiB) every 30 s, so a helper nobody wrapped
  is stopped by the cgroup OOM killer, never the global one. Guests live in their own cgroups (`horcrux-vms/<id>`, `horcrux.lxc`).
* **Tests**: a debug build (never a release build) reads the host's memory numbers from the directory named by `HORCRUX_HELPER_TEST_MEMDIR`
  (files `meminfo`, `pressure_memory`) instead of /proc, so a test does not depend on the load of the build host; a release build
  ignores the variable. `security_tests` uses healthy numbers and, in the opposite test, azkaban's numbers of 1:24 AM (scan is
  `skipped`: "not scanned: too little memory").
* **Inventory**: `horcrux-common/tests/helper_inventory.rs` lists every program the product starts with its memory rule; a new
  helper without a rule fails the build.
* Scanner fails: "memory limit reached" (stopped at its limit) or "not scanned: too little memory" (not started). Setting:
  `vuln_scan.max_memory_mb` (lowers the limit). Scans run one at a time.

## OOM order (`oom_score_adj`, applied every 30 s to guests and containers)
helpers +1000, expendable lab guests +500 (`expendable_guests` in /etc/horcrux/memory.conf), every other guest or container +100,
host programs 0, critical guests -900 (`critical_guests`: router and DNS guests are the last thing the kernel kills).

Real-effect test: `ci/cgroup-limit-e2e.sh` (a scanner bigger than its limit in a small privileged container: the scan fails, a
stand-in guest lives).
