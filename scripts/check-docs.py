"""Check local Markdown references and plugin argument tables without network access."""

import json
import re
import sys
from pathlib import Path
from urllib.parse import unquote

ROOT = Path(__file__).resolve().parents[1]


def prose(text):
    return re.sub(r"^```.*?^```[^\n]*$", "", text, flags=re.M | re.S)


def local_links(path):
    for target in re.findall(r"\]\(([^)\s]+)\)", prose(path.read_text())):
        if re.match(r"\w+:|/", target):
            continue
        name, _, anchor = unquote(target).partition("#")
        file = path.parent / name if name else path
        if not file.exists():
            yield f"missing local link {target}"
        elif anchor and file.suffix == ".md":
            headings = re.findall(r"^#+\s+(.+)$", prose(file.read_text()), re.M)
            ids = {re.sub(r"[^\w -]", "", h.lower()).replace(" ", "-") for h in headings}
            if anchor not in ids:
                yield f"missing section {target}"


def plugin_tables(path, tools):
    text = path.read_text()
    rows = re.findall(r"^\| `((?:app|swarm)_\w+)` \| ([^|]+) \|", text, re.M)
    names = {name for name in tools if path.parent.name != "antigravity" or name.startswith("swarm_")}
    if len(rows) != len(names) or set(dict(rows)) != names:
        yield f"check MCP tool rows {sorted(names ^ set(dict(rows)))}"
    for name, required in rows:
        if name in tools and set(re.findall(r"`(\w+)`", required)) != set(tools[name].get("required", [])):
            yield f"check required arguments for {name}"
    for name in ("swarm_goal", "swarm_start"):
        section = text.partition(f"**`{name}` inputs**\n\n")[2].split("\n\n")[0]
        actual = re.findall(r"`(\w+)`", section)
        expected = set(tools[name]["properties"])
        if set(actual) != expected or len(actual) != len(expected):
            yield f"check {name} inputs {sorted(expected ^ set(actual))}"


def check():
    tools = json.loads((ROOT / "crates/swarm-queue/src/tools.json").read_text())["tools"]
    schemas = {t["name"]: t["inputSchema"] for t in tools}
    for pattern in ("*.md", "docs/*.md", "docs/design/*.md", "plugins/*.md", "plugins/*/README.md",
                    "bench/README.md", "bench/campaign/README.md"):
        for path in sorted(ROOT.glob(pattern)):
            errors = list(local_links(path))
            if pattern == "plugins/*/README.md":
                errors.extend(plugin_tables(path, schemas))
            for error in errors:
                yield f"{path.relative_to(ROOT)}: {error}"


if __name__ == "__main__":
    errors = list(check())
    if errors:
        sys.exit("\n".join(errors))
