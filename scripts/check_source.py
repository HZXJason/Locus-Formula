"""Inspect versioned files, or every file in a pristine export before building."""
from pathlib import Path
import re
import subprocess
import sys

root = Path(__file__).resolve().parents[1]
allowed = {"Cargo.toml", "Cargo.lock", "NOTICE", "LICENSE", "THIRD_PARTY_NOTICES.txt", "pyproject.toml", ".gitignore", ".gitattributes"}
packages = {".github", "src", "tests", "examples", "benches", "python", "web", "docs", "scripts"}
forbidden = {".env", ".git", "bundled", "target", "node_modules", "dist", "__pycache__", ".venv", "pkg", ".DS_Store"}
markers = re.compile(rb"(?:/(?:Users|home)/[^/\s]+/|[A-Za-z]:[\\/]Users[\\/]|-----BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY-----|gh[pousr]_[a-zA-Z0-9]{30,}|AKIA[A-Z0-9]{16}|github_pat_[a-zA-Z0-9_]{25,})")
if (root / ".git").exists():
    files = [root / n.decode() for n in subprocess.check_output(["git", "ls-files", "-z"], cwd=root).split(b"\0") if n]
else:
    files = [p for p in root.rglob("*") if not p.is_dir() or p.is_symlink()]
assert files
required = {"LICENSE", "NOTICE", "THIRD_PARTY_NOTICES.txt"}
if not required.issubset(p.name for p in files if p.parent == root):
    sys.exit("Missing license or third-party notices")
if not (root / "LICENSE").read_text(encoding="utf-8").startswith("Mozilla Public License Version 2.0"):
    sys.exit("Review project license")
for file in files:
    name = file.relative_to(root)
    if file.is_symlink() or forbidden.intersection(name.parts):
        sys.exit(f"Unexpected path {name}")
    if name.parts[0] not in packages and str(name) not in allowed and not (len(name.parts)==1 and name.suffix == ".md"):
        sys.exit(f"Review new top-level path {name}")
    if file.suffix.lower() in {".wasm", ".so", ".dylib", ".pyd", ".whl", ".db", ".sqlite", ".zip", ".tar", ".pem", ".key"}:
        sys.exit(f"Review artifact {name}")
    if file.suffix in {".pine", ".locus"} and name.parts[0] not in ("tests","examples"):
        sys.exit(f"Unexpected embedded source {name}")
    data=file.read_bytes()
    if markers.search(data) or b"\0" in data:
        sys.exit(f"Review sensitive marker or binary {name}")
    if file.suffix==".rs" and name.parts[0] in {"src", "web", "python"} and re.search(rb"\b(include_bytes|include_str|include)!\s*\(",data):
        sys.exit(f"Review compile-time embedding {name}")
    if file.name=="Cargo.toml" and "publish = false" not in data.decode():
        sys.exit(f"Publication must be disabled in {name}")
print(f"Source check passed for {len(files)} files")
