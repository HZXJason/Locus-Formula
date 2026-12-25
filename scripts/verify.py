"""Run the public verification suite. Optional platform checks need their local tools."""
import argparse
from pathlib import Path
import subprocess
import sys

root = Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--all", action="store_true", help="also exercise installed Python and rebuild the browser SDK")
options = parser.parse_args()


def run(*args):
    print("+", *args, flush=True)
    subprocess.run(args, cwd=root, check=True)


run("cargo", "test", "--locked", "-p", "locus-formula", "--features", "cli", "--", "--nocapture")
for script in ("examples.py", "consumer.py", "agent_demo.py"):
    run(sys.executable, str(root / "scripts" / script))
if options.all:
    run(sys.executable, "-I", "-m", "unittest", "discover", "-s", "python/tests", "-v")
    for script in ("python_stream.py", "python_chart.py"):
        run(sys.executable, "-I", str(root / "examples" / script))
    run("sh", "web/build.sh")
    run("node", "--test", "web/test.mjs")
    run("node", "web/browser.mjs")
print("All selected checks completed.")
