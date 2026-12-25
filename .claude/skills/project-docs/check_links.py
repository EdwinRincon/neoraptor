"""Check relative links and heading anchors in docs and code comments.

Run from anywhere in the repository. Read-only. Exits 1 if a link is broken.
External URLs are not checked.
"""

import re
import subprocess
import sys
from pathlib import Path


def git(*args, cwd=None):
    return subprocess.run(
        ["git", *args], cwd=cwd, capture_output=True, text=True, check=True
    ).stdout


def anchors(path):
    """GitHub-style heading anchors in a Markdown file."""
    found, fenced = set(), False
    for line in path.read_text(encoding="utf-8").splitlines():
        if line.startswith("```"):
            fenced = not fenced
        heading = re.match(r"#{1,6} (.*)", line)
        if heading and not fenced:
            text = re.sub(r"\[([^]]*)\]\([^)]*\)", r"\1", heading[1]).lower()
            slug = re.sub(r"[^\w\- ]", "", text).replace(" ", "-")
            name, n = slug, 1
            while name in found:
                name, n = f"{slug}-{n}", n + 1
            found.add(name)
    return found


def links(path, root):
    """Yield (base directory, target) for each relative link in a file."""
    text = path.read_text(encoding="utf-8")
    if path.suffix == ".md":
        for target in re.findall(r"\]\(([^)\s]+)\)", text):
            if not re.match(r"[a-z]+:", target):
                yield path.parent, target
    else:
        for target in re.findall(r"docs/[\w./-]+\.md(?:#[\w-]+)?", text):
            yield root, target


def main():
    root = Path(git("rev-parse", "--show-toplevel").strip())
    listed = git(
        "ls-files", "-z", "-co", "--exclude-standard",
        "--", "*.md", "*.rs", "*.sql", "*.dbml", cwd=root,
    )
    files = [root / name for name in listed.split("\0") if name]
    checked, broken = 0, []
    for source in filter(Path.exists, files):
        for base, target in links(source, root):
            checked += 1
            name, _, anchor = target.partition("#")
            dest = (base / name).resolve() if name else source
            if not dest.exists():
                broken.append(f"{source.relative_to(root)}: missing file {target}")
            elif anchor and dest.suffix == ".md" and anchor not in anchors(dest):
                broken.append(f"{source.relative_to(root)}: missing heading {target}")
    print("\n".join([*broken, f"{checked} links checked, {len(broken)} broken"]))
    return 1 if broken else 0


if __name__ == "__main__":
    sys.exit(main())
