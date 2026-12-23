# ui-kit: shared UI kit for Horcrux and Patronus (v0.1)

`kit.css` (tokens + component styles) and `kit.js` (behaviour for server-rendered pages) are the ONE master copy.
Patronus vendors them under `crates/patronus-web/ui-kit/` with `kit.pin` (commit + sha256) and a CI check; edit here, copy, re-pin.
`components.html` shows every component in every state (open it from a checkout, add `?theme=light`).
Owners: `kit.css` = horcrux-ui2-foundation; `kit.js` and `components.html` = patronus-ui2-foundation. Append a line to `~/.ctg/state/ui-kit-log.md` when you change the other's file.
Budget: kit.js <= 48 KB, kit.css <= 48 KB as served (`python3 ui-kit/check.py`).
`kit.css` v2 (horcrux-ui2-foundation) is unscoped and id/class based on the contract below; Horcrux serves it at `/ui-kit/kit.css`. It carries the tokens (dark, light, device-light), the shared components and the Horcrux overview layout. Rules that only the Patronus interim pages used (hero, sentcard, ov-grid, ...) moved to `patronus-interim.css`: load it after `kit.css` until Patronus folds them into its own stylesheet. Phone breakpoint 820 px; compact density = `html[data-density=compact]` or a screen shorter than 820 px.

## Stable interface (do not rename; add only)
Global `PK`. Markup contract = the class names of kit.css (`#app > #top #rail #tree #main #dock #tabbar`, `.card .tw table .tabs .ph .chip .seg .toggle .st .banner .empty .errbox .modal .drawer .menu .toast .pal`).
Same shape whether Leptos or a template renders it. Token names: `--accent --accent-ink --accent-soft --accent-text`, `--flame*` (Patronus only).

| Area | API |
|---|---|
| html | `PK.ic(name,cls) PK.esc PK.pill(kind,text,icon) PK.pageHead PK.tabs PK.empty PK.errorState PK.banner PK.kv PK.bar PK.toggle` |
| theme | `PK.theme.init/get/set/toggle` (stored in localStorage `pk-theme`; follows the system until chosen), `PK.density()` |
| overlays | `PK.toast(msg,{undo,kind:'bad',html})  PK.menu(items,anchor)  PK.modal(html,{drawer,wide,pal,label,sticky,onclose,testid}) -> {el,close}  PK.confirm({title,body,ok,danger}) -> Promise<bool>  PK.closeModal PK.closeMenu` |
| palette | `PK.palette.register({group:'Pages'|'Actions',title,sub,icon,href|run,words})  PK.palette.provider(q=>entries|Promise)  PK.palette.open()`; every page/action registers itself |
| keys | `PK.shortcuts.go(letter,label,href)  PK.shortcuts.add(keys,label,fn,{g,group})  PK.shortcuts.sheet()` (per product list in the ? sheet) |
| tree | `PK.tree.render(el,{groups:[{key,title,rows:[{href,name,right,dot,swatch,icon,active,words}],empty}],chips,onchip,placeholder})` |
| table | `PK.table.label(root)` (phone card labels), `PK.table.selectable(table,bulkBar,onchange)` |
| charts | `PK.chart(el,{kind:'area'|'line',series:[{name,col,vals,dash}],labels,unit,aria,when})`, `PK.spark(vals,col,w,h)`; real samples only, fewer than 2 shows an empty state |
| live | `PK.live.start({url,every,onData,onLost,onBack})` drives `.livedot` and `#pk-offline` from real answers (two misses = offline; 401 = back to /login) |
| api | `PK.api.json(url,{method,body}) -> {ok,status,data,retry,network}` never throws for HTTP errors |
| staged | `PK.pending.mount(adapter,{reviewHref})`, `PK.pending.refresh()`, `PK.review.render()` into `[data-pk-review]`, `PK.review.keepDialog(confirm)`. Hidden until `adapter.status()` answers. Adapter: `status() -> {staged:[{id,title,detail,risky,reason,lines:[{op,text}]}],confirm:null|{deadline,total_secs,items,checks:[{name,ok}]},last:{when,what,href}|null,safety_secs}`, `discard(id|null)`, `apply({safety})`, `keep()`, `rollback()` |
| shell | `PK.shell.init()` wires `[data-pk=palette|help|theme|toggletree|menu]`, Ctrl K, ?, /, [, g-then-letter |

Server-rendered shell hooks: elements with `data-pk="palette"` etc. need no inline script. `data-testid` is set on kit components so e2e tests survive restyling.
