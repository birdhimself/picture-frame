#!/usr/bin/env python3
"""Prints the licence notices for plane-kiosk's dependencies.

Usage: cargo metadata ... | plane-kiosk-notices.py <target dir in metadata> <the same dir here>
The build runs in a container, so its paths have to be translated.
"""

import json
import pathlib
import sys

inside, here = sys.argv[1:]
metadata = json.load(sys.stdin)
packages = {package["id"]: package for package in metadata["packages"]}
nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}

# Everything linked in: normal dependencies, from the program down.
root = metadata["resolve"]["root"]
linked, queue = set(), [root]
while queue:
    package_id = queue.pop()
    if package_id in linked:
        continue
    linked.add(package_id)
    for dep in nodes[package_id]["deps"]:
        if any(kind["kind"] is None for kind in dep["dep_kinds"]):
            queue.append(dep["pkg"])

rule = "-" * 80
print("THIRD-PARTY NOTICES: plane-kiosk\n")
print("plane-kiosk is distributed under Apache-2.0. It contains the components below.")
missing = []
for package in sorted((packages[i] for i in linked - {root}), key=lambda p: (p["name"], p["version"])):
    folder = pathlib.Path(package["manifest_path"].replace(inside, here, 1)).parent
    texts = sorted(
        path
        for path in folder.rglob("*")
        if path.is_file() and path.stem.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE"))
    )
    print(f"\n{rule}\n## {package['name']} {package['version']} ({package['license']})")
    print(f"{package.get('repository') or ''}\n{rule}\n")
    if not texts:
        missing.append(package["name"])
        print("(The package comes without a licence text; see its repository.)")
    for path in texts:
        print(path.read_text(errors="replace").strip() + "\n")

assets = pathlib.Path(__file__).parent.parent / "plane-kiosk" / "assets"
for title, path in [
    ("Schibsted Grotesk (OFL-1.1)", assets / "SchibstedGrotesk-OFL.txt"),
    ("Meteocons (MIT)", assets / "icons" / "LICENSE"),
]:
    print(f"\n{rule}\n## {title}\n{rule}\n\n{path.read_text().strip()}")
print(f"{len(linked) - 1} packages, without a licence text: {missing or 'none'}", file=sys.stderr)
