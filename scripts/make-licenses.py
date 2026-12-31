"""Collects the licences of the Rust libraries that end up in the app.

    python scripts/make-licenses.py          writes assets/rust-libraries.txt
    python scripts/make-licenses.py --check  fails if that file is out of date

Run it after changing dependencies. The build scripts ship the file with the app.
"""
import json
import re
import subprocess
import sys
from pathlib import Path

TARGETS = ["x86_64-pc-windows-msvc", "aarch64-apple-darwin", "x86_64-apple-darwin"]
ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "assets" / "rust-libraries.txt"
MIT = """Permission is hereby granted, free of charge, to any person obtaining a copy of
this software and associated documentation files (the "Software"), to deal in the
Software without restriction, including without limitation the rights to use, copy,
modify, merge, publish, distribute, sublicense, and/or sell copies of the Software,
and to permit persons to whom the Software is furnished to do so, subject to the
following conditions:

The above copyright notice and this permission notice shall be included in all copies
or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED,
INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A
PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT
HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF
CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE
OR THE USE OR OTHER DEALINGS IN THE SOFTWARE."""
NAME = re.compile(r"(licen[cs]e|copying|copyright|notice|unlicense|ofl|ufl)", re.I)


def linked_packages():
    """Every library linked into the app on one of the targets, without build tools."""
    found = {}
    for target in TARGETS:
        cmd = ["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target]
        meta = json.loads(subprocess.run(cmd, cwd=ROOT, check=True, stdout=subprocess.PIPE).stdout)
        packages = {p["id"]: p for p in meta["packages"]}
        nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
        todo, seen = list(meta["workspace_members"]), set()
        while todo:
            node = todo.pop()
            if node in seen:
                continue
            seen.add(node)
            p = packages[node]
            if any("proc-macro" in t["kind"] for t in p["targets"]):
                continue
            if p["source"]:
                found[p["name"], p["version"]] = p
            todo += [d["pkg"] for d in nodes[node]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
    return found


def texts(package):
    folder = Path(package["manifest_path"]).parent
    files = [f for f in folder.glob("*") if f.is_file() and NAME.search(f.name)]
    files += [f for f in folder.glob("fonts/*.txt")]
    if package.get("license_file"):
        files.append(folder / package["license_file"])
    files = {f.resolve() for f in files if f.suffix.lower() not in (".rs", ".toml", ".html")}
    files = sorted(files, key=lambda f: f.as_posix().lower())
    # Where there is a choice, MIT is the shortest to pass on.
    if re.search(r"\bOR\b|/", package["license"] or ""):
        mit = [f for f in files if "mit" in f.name.lower() and f.parent == folder.resolve()]
        if mit:
            files = [f for f in files if f in mit or f.parent != folder.resolve()]
    return ["\n".join(line.rstrip() for line in f.read_text("utf-8", "replace").strip().splitlines()) for f in files]


def main():
    by_text, bare = {}, []
    for (name, version), p in sorted(linked_packages().items()):
        about = f"{name} {version} ({p['license'] or 'see below'})"
        found = texts(p)
        if not found:
            authors = ", ".join(re.sub(r"\s*<.*?>", "", a) for a in p["authors"]) or f"the {name} authors"
            bare.append(f"{about}\n    Copyright (c) {authors}\n    {p['repository'] or ''}".rstrip())
        for t in found:
            by_text.setdefault(t, []).append(about)
    line = "=" * 78
    out = ["This app contains the following Rust libraries. PDFium and its parts are listed separately."]
    for text, names in sorted(by_text.items(), key=lambda e: (e[1][0].lower(), e[0])):
        out.append(f"{line}\n" + "\n".join(names) + f"\n{line}\n\n{text}")
    if bare:
        head = "These libraries name their licence but come without its text. Those under MIT\nare used under the terms below; the Apache licence 2.0 is printed above."
        out.append(f"{line}\n{head}\n{line}\n\n" + "\n".join(bare) + f"\n\n{MIT}")
    result = "\n\n\n".join(out) + "\n"
    if "--check" in sys.argv:
        if not OUT.exists() or OUT.read_text("utf-8") != result:
            sys.exit(f"{OUT.name} is out of date: run python scripts/make-licenses.py")
    else:
        OUT.write_text(result, "utf-8", newline="\n")
        print(f"{OUT}: {len(result)} characters, {len(bare)} libraries without a licence text")


main()
