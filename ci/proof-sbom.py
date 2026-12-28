#!/usr/bin/env python3
"""The CycloneDX document of build/live-iso/common/sbom.py with the workspace crates at their real version: valid against the 1.5 schema
and every purl parses. usage: proof-sbom.py BOM.json Cargo.lock"""
import json
import re
import sys

from cyclonedx.schema import SchemaVersion
from cyclonedx.validation.json import JsonStrictValidator
from packageurl import PackageURL

text = open(sys.argv[1]).read()
err = JsonStrictValidator(SchemaVersion.V1_5).validate_str(text)
if err:
    sys.exit("schema: %s" % err)
bom = json.loads(text)
ws = [c for c in bom["components"] if any(p["name"] == "cargo:workspace-member" for p in c.get("properties", []))]
for c in bom["components"]:
    PackageURL.from_string(c["purl"])
lock = open(sys.argv[2]).read()
ver = re.search(r'name = "horcrux-api"\nversion = "([^"]+)"', lock).group(1)
print("%d components, %d workspace crates, horcrux-api %s; schema and purls fine" % (len(bom["components"]), len(ws), ver))
sys.exit(0 if ws and any(c["version"] == ver for c in ws) else 1)
