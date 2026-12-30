"""Update VS Code entries for the versioned links verified by install-vscode."""

import json
import os
import sys
import tempfile

registry, version, *links = sys.argv[1:]
# All verified links share a directory. Resolve it, not the links themselves:
# a custom link can point at the same checkout under a different name.
root = os.path.realpath(os.path.dirname(links[0]))
name = os.path.basename(links[0])
link = os.path.join(root, name)
owned = {os.path.basename(path) for path in links}
with open(registry, encoding="utf-8") as source:
    entries = json.load(source)

changed = False
for item in entries:
    if not isinstance(item, dict):
        continue
    identifier = item.get("identifier")
    if not isinstance(identifier, dict) or identifier.get("id") != "dfl.dfl":
        continue
    location = item.get("location")
    if not isinstance(location, dict):
        continue
    if location.get("scheme", "file") != "file" or location.get("authority"):
        continue
    path = location.get("path")
    if not isinstance(path, str) or not os.path.isabs(path):
        continue
    parent, basename = os.path.split(path)
    if basename not in owned:
        continue
    relative = item.get("relativeLocation")
    if "relativeLocation" in item and relative != basename:
        continue
    try:
        if not os.path.samefile(parent, root):
            continue
    except (OSError, ValueError):
        # An inaccessible or malformed path cannot establish ownership.
        continue
    if path == link and item.get("version") == version and relative == name:
        continue
    location["path"] = link
    item.update(version=version, relativeLocation=name)
    changed = True

if changed:
    with tempfile.NamedTemporaryFile(
        mode="w", encoding="utf-8", dir=root, delete=False
    ) as tmp:
        json.dump(entries, tmp, separators=(",", ":"), ensure_ascii=False)
    os.replace(tmp.name, registry)
    print("Updated VS Code extension registry: " + registry)
