#!/usr/bin/env python3
"""Generate docs/PROXMOX-PARITY.md from docs/parity/function-ledger.json (+ leads.json). Usage: python3 docs/parity/gen.py"""
import json, os, collections
HERE = os.path.dirname(os.path.abspath(__file__))
led = json.load(open(os.path.join(HERE, 'function-ledger.json')))
leads = json.load(open(os.path.join(HERE, 'leads.json')))
it = led['items']
LABEL = {'pve': 'PVE', 'pbs': 'PBS', 'pdm': 'PDM'}
def rv(r): return ', '.join(LABEL.get(x, x.replace('addon:', '')) for x in r)
cnt = collections.Counter(i['status'] for i in it)
hi = [i for i in it if i['weight'] >= 4]
ch = collections.Counter(i['status'] for i in hi)
L = ['# Horcrux and Proxmox: function parity', '',
 '> Generated from `docs/parity/function-ledger.json` by `docs/parity/gen.py`. Do not edit by hand. Measured ' + led['measured'] + '.', '',
 'This page lists what an administrator can do in Proxmox VE, Proxmox Backup Server, Proxmox Datacenter Manager and their commonly used add-ons, and whether Horcrux does the same today. Each row was tried on a running install of the newest published Horcrux package rather than read from code. It replaces the earlier comparison documents, which mixed plans with facts.', '',
 '## Versions compared', '']
L += [f'- {k}: {v}' for k, v in led['rivals'].items()]
L += ['', '## How the status was decided', '',
 '- **works**: tried on a running install and the real effect was seen (the QEMU command line, a file on disk, a firewall rule in the kernel, a guest that boots).',
 '- **partial**: present, but part of the Proxmox function is missing; the note says what.',
 '- **broken**: present but fails when used.',
 '- **missing**: not present (no API route, no page, no command).',
 '- **not-applicable**: does not apply to Horcrux; the note says why.',
 '- **unproven**: could not be tried.',
 '- **Weight** (1-5): how likely an administrator moving from Proxmox needs the function (5: cannot switch without it).', '',
 '## Summary', '',
 f'{len(it)} functions: works {cnt["works"]}, partial {cnt["partial"]}, broken {cnt["broken"]}, missing {cnt["missing"]}, not-applicable {cnt["not-applicable"]}, unproven {cnt["unproven"]}.', '',
 f'Weight 4-5 ({len(hi)} functions): works {ch["works"]}, partial {ch["partial"]}, broken {ch["broken"]}, missing {ch["missing"]}, not-applicable {ch["not-applicable"]}, unproven {ch["unproven"]}.', '',
 '| area | functions | works | partial | broken | missing | other |', '|---|---|---|---|---|---|---|']
by = collections.defaultdict(list)
for i in it: by[i['area']].append(i)
for a in sorted(by):
    c = collections.Counter(x['status'] for x in by[a])
    L.append(f"| {a} | {len(by[a])} | {c['works']} | {c['partial']} | {c['broken']} | {c['missing']} | {c['not-applicable'] + c['unproven']} |")
if leads:
    L += ['', '## Where Horcrux does more', '']
    L += [f"- **{x['function']}**: {x['why']}" for x in leads]
L += ['', '## All functions by area', '', 'Sorted by weight within each area.', '']
for a in sorted(by):
    L += [f'### {a}', '', '| function | in | Horcrux | w | note |', '|---|---|---|---|---|']
    for i in sorted(by[a], key=lambda x: (-x['weight'], x['id'])):
        L.append(f"| {i['function'].replace('|', '/')[:110]} | {rv(i['rivals'])} | {i['status']} | {i['weight']} | {i['gap'].replace('|', '/')} |")
    L.append('')
open(os.path.join(HERE, '..', 'PROXMOX-PARITY.md'), 'w').write('\n'.join(L))
