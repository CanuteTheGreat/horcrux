# Clone IDs

A clone gets the next free ID; the caller can choose it.

- `GET /api/vms/next-id` returns `{"id": "vm-104"}`: one above the highest numbered VM
  (`vm-<N>` or a bare `<N>`), never below `vm-100`. Old `vm-<unix time>` IDs and non-numeric
  IDs do not move the counter. The clone dialog shows this as the hint of its optional ID field.
- `POST /api/vms/:id/clone` takes an optional `id`. Empty or absent = the next free ID.
  A bare number means `vm-<number>` (`"250"` becomes `vm-250`). The ID must be letters, digits and
  hyphens (400 otherwise). An ID that is taken in either spelling (`vm-250` or `250`), or whose disk
  image `<id>.qcow2` is left over from a deleted VM, is refused with 409 before any disk is written;
  the message names the next free ID.
- A template clone and a cross-node clone with no ID use the same rule.
