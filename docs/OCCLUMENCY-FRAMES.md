# Occlumency frames (milestone M4): the frame a guest cannot fake

The Console viewer of a domain shows a coloured frame and a label **drawn by the node** from the signed domain record
(DOMAINS.md), outside the guest's picture. This page says what the guest can and cannot do to it, what moves between the
owner's screen and a domain, and what is proven by which test.

## Who draws what

| Part | Drawn by | From | The guest can |
|---|---|---|---|
| Bar above the picture: label **text**, colour **name** and domain name | the node's page (`hxc/page.rs`) | the signed record (`domain::label_for_viewer`); the colour comes from the fixed palette, never from a stored string | nothing |
| Frame around the whole window, 5 px, in the label colour | the page, a fixed element above everything | same | nothing |
| The picture | the guest | the guest | draw anything inside the picture area, including a fake bar and a fake frame |
| The question "may this copy/send?" | the page, in its own box between the bar and the picture | the node's message (host-computed sentence + a marked preview) | nothing |

A VM that is **not** a domain, on a host that has domains, gets a grey bar `NO DOMAIN LABEL` (it never shows a domain colour). A
domain whose record fails its signature shows red `UNVERIFIED LABEL` and no forged name or colour (DOMAINS.md). An adopted
guest (its VM id differs from the domain id) is found by the VM it backs, so a migrated installation gets the frame too.

What this does **not** stop: a guest can draw something that looks like a frame *inside its own picture*. It cannot replace
the real one, and the real one is always at the window edge and above the picture. Look at the edge and the bar, not at the picture.

## Limits on everything a guest controls

| Guest input | Limit | Where |
|---|---|---|
| Cursor image | at most 64x64 in a domain (256 for other VMs), data length must equal w x h x 4, hot spot inside the image; otherwise the plain arrow. At most 30 images a second. Within 64 px of the picture's edge the plain arrow is used (an image could reach over the bar). | node (`frame_guard.rs`) and page (`client.html`), both |
| Picture size | each side 16 to 16384 and at most 64 Mpixel; anything else is not shown, the last good picture stays, and the page says so | node |
| Copy from the guest | at most 5 a second (burst 10), then the owner's question | node |
| Paste, upload | same | node |
| Questions | at most 4 open per VM and 16 per host, 120 s, then a no | gate and page |
| Messages in the page | refusal list and status line are bounded, a malformed question id is dropped | page |

The page also checks once a second that its own frame is drawn over the whole window in the label colour, 4 px or more; if not
(a style was changed, an element removed) the **picture is hidden** and says so.

## Clipboard and files only through the policy engine

The owner's screen is a party of the policy, named `desktop` (`/etc/horcrux/occlumency/policy.toml`, see
OCCLUMENCY-POLICY.md):

```toml
[[rule]]            # out of the domain, onto the owner's screen
from = "work"
to = "desktop"
clipboard = "ask"   # allow | deny | ask      (file works the same way)

[[rule]]            # into the domain
from = "desktop"
to = "work"
clipboard = "allow"
```

* Not named = **deny**, in each direction. No policy file = deny. A policy file that does not parse = deny.
* `*` and `label:` never include `desktop`; `from = "*", to = "desktop"` means every domain.
* A vault takes nothing in; only the clipboard may leave it. `url` is not something the viewer moves.
* `desktop` may not appear in network rules; a domain cannot be named `desktop`. `apply` refuses such files.
* `ask`: the node holds the copy / file request and sends a question to the viewer. **Only a click on Allow in the node's own box
  delivers it**, once. The policy is checked again when the answer arrives, so a policy tightened meanwhile wins over the click.
  Deny, Escape, no answer in 120 s, a closed viewer: nothing is delivered. A click on an "Allow" the guest drew in its picture is a
  click into the guest, never an answer.
* Files: list, download and upload are each a request; an upload waits (the page sends no data) until the answer; a print job
  that the guest pushes needs an explicit `allow` (nobody is there to be asked).
* The audit chain (`horcrux policy audit --verify`) gets one line per decision and per question; **never the content**.

Not covered here: copying between two domains (OCCLUMENCY-POLICY.md, the vsock services).

## Who may answer a question

What leaves a domain is that domain's data, so only the owner of the domain (the right VM.Config on it) may answer
(`POST /api/console/:vm/hxc/asks/:id`). A console-only grant, a user of the screen (VMUser) and the owner of another domain get
403; the page then says that only the owner may answer and the question stays a no. Test: `console_right_tests`.

## Existing installations

Everything arrives with the normal update of `horcrux-api`; nothing needs a new image or a recreated guest. A host without
domains is unchanged (no gate, no grey bar). The first domain turns the gate on. `horcrux role migrate` does not yet write a signed
domain record for an adopted guest (`domain::adopt` does not exist), so until it does the viewer reads the owner's choice of class and
label from the migrate manifest (`/var/lib/horcrux/migrate/manifest.json`, root-only, read-only for the viewer) and draws that; a signed
record, when there is one, wins. After `migrate back` the label is gone.

## What is proven, by which test

`cargo test -p horcrux-vm --features qemu --lib console::hxc` (limits, relay gate, the guest copy path with a fake gate),
`cargo test -p horcrux-policy` (desktop party, decisions, agreement with the compiler), `cargo test -p horcrux-api --lib hx_console_ask`
(policy file, questions, answers, caps, audit, the manifest labels), `console_right_tests` (who may answer), `frames_e2e.sh` (the real
page of a real domain in Chromium with a hostile picture: fake frame, full screen, cursor, wrong size, flood, fail closed),
`frames_guest_e2e.sh` (a real Alpine guest in a real domain over the node's WebRTC console: it paints a fake full-screen banner, writes
/dev/fb0 and floods its console; pixels of the host frame and the bar read from screenshots, with a positive control that the guest drew),
and `tools/vmtest/scenarios/migrate_old_install.py --arg api=...` (a published OLD image installed on ZFS, a branch-built `horcrux-api` put
on it like an update, guests migrated: the adopted guests' console pages carry the owner's label and colour, a non-adopted guest says NO
DOMAIN LABEL, after the way back the pages are plain; the data of every guest is identical throughout).
Limits: the migrated-install run used a binary built from the branch as a stand-in for the package (the binhost has no such package yet), without
the emerge update and without power cuts (`update=0 cuts=0`); the guest's cursor-image and clipboard paths are tested with the page and with a
fake gate, not with a real guest agent; nothing was run on real hardware or with a native (non-browser) viewer.
