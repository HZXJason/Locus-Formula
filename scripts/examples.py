"""Smoke test executable recipes and parse every CLI response."""
import json
from pathlib import Path
import subprocess

root=Path(__file__).resolve().parents[1]
def cargo(*args):
    return subprocess.check_output(["cargo", "run","--locked","--quiet", *args], cwd=root)
for example in sorted((root/"examples").glob("*.rs")):
    print(example.stem,flush=True)
    cargo("--example", example.stem)
def cli(*args):
    result=json.loads(cargo("--features","cli","--bin","locus-formula","--",*args))
    assert result["success"],result
    return result
for path in sorted((root/"examples/formulas").iterdir()):
    if path.suffix in {".locus",".pine"}:
        cli("verify",path)
cli("check","examples/basic.locus")
cli("run","examples/basic.locus","--input","examples/bars.csv","--params",'{"n":2}')
cli("check-repaint","examples/formulas/crossover.locus")
cli("hub","validate","examples/hub")
