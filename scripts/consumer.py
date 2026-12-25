"""Exercise the Rust quick start from a newly created consumer."""
from pathlib import Path
import json
import re
import subprocess
import tempfile

root=Path(__file__).resolve().parents[1]

with tempfile.TemporaryDirectory() as folder:
    target=Path(folder)
    (target/"Cargo.toml").write_text(
        '[package]\nname="indicator-consumer"\nversion="0.0.0"\nedition="2021"\npublish=false\n'
        '[dependencies]\nlocus-formula={path='+json.dumps(root.as_posix())+'}\n',encoding="utf-8")
    (target/"src").mkdir()
    for doc in ("README.md", "docs/rust.md"):
        example=re.search(r"```rust\n(.*?)\n```", (root/doc).read_text(encoding="utf-8"), re.S)
        assert example
        (target/"src/main.rs").write_text(example[1]+"\n", encoding="utf-8")
        subprocess.run(["cargo","run","--offline","--quiet"],cwd=folder,check=True)
