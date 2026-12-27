# Preserved-library loops from bundled binaries

`emerge @preserved-rebuild` offered `sci-misc/comfyui` for ever (2026-12-26). comfyui puts pip wheels into a private venv. One wheel plugin
(`nvshmem_bootstrap_shmem.so`) links `liboshmem.so.40` from `sys-cluster/openmpi`, which comfyui does not depend on. When openmpi stopped shipping
that library, Portage kept the old file as a preserved library and asked for a rebuild of comfyui. The rebuild installs the same wheel with the
same plugin, so the library stays preserved and the rebuild is offered again.

## Why the update tests did not see it

* `tools/vmtest/scenarios/upgrade_path.py` ended at "second pass of `emerge -uUND @world` is empty". It never ran `@preserved-rebuild` or looked at
  `/var/lib/portage/preserved_libs_registry`.
* No test image carries a package with a venv or a vendor tree that links system libraries, and a test update starts from a clean image, so no
  library was ever dropped under such a package.

## What checks it now

* `sci-misc/comfyui` removes the plugins that need system libraries after pip and `src_install` fails when any file in the venv needs a library that
  is not in the venv and not on a short allow list with reasons (`comfyui_check_needed`).
* `bundled_needed_check.py` (any installed system): every package not from `::gentoo` may need only sonames its own files provide or that a package
  in its runtime dependency closure (or @system) provides; preserved copies count as foreign. Run it on a machine: `python3 bundled_needed_check.py`.
* `upgrade_path.py`: after the update, ONE `emerge @preserved-rebuild`, then the registry is empty and a second pretend lists nothing, and the checker passes.
* `gentoo-binhost` `scripts/verify-in-container.sh`: the same checker (a copy of this file) plus an empty `@preserved-rebuild` on every lane verify.
