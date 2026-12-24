# Update policy proofs (docs/UPDATE-POLICY.md)

* `portage_proof.py`: real Portage in a throwaway `gentoo/stage3` container, a synthetic overlay, every policy on every available track,
  series edges (0.2.4 to 0.3.0, 1.9 to 2.0), track change without downgrade, the oldest version in use, None, a hand-run world update, the
  real `horcrux-autoupdate` (cron and manual), the cluster gate.

      docker create --name hx-portage gentoo/portage >/dev/null
      docker run --rm --volumes-from hx-portage -v "$PWD/../..:/src:ro" gentoo/stage3:amd64-openrc \
          python3 /src/tools/update-policy-proof/portage_proof.py /src/gentoo/sys-apps/horcrux-autoupdate/files
