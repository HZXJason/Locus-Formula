"""Run one isolated process per native benchmark. Stdout is JSON Lines."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

os.chdir(Path(__file__).resolve().parents[1])
build = subprocess.check_output(["cargo", "bench", "--locked", "--bench", "engine", "--no-run", "--message-format=json"], text=True)
binaries = [v["executable"] for v in map(json.loads, build.splitlines()) if v.get("executable") and v.get("target", {}).get("name") == "engine"]
exe, = binaries
for size in [1_000, 10_000, 100_000, 1_000_000]:
    for case in ["simple", "multi", "complex", "clock"]:
        with tempfile.TemporaryFile() as output:
            proc = subprocess.Popen([exe], stdout=output, env=dict(os.environ, CASE=case, BARS=str(size)))
            peak = None
            if hasattr(os, "wait4"):
                _, status, usage = os.wait4(proc.pid, 0)
                proc.returncode = os.waitstatus_to_exitcode(status)
                if sys.platform in ("linux", "darwin"):
                    peak = usage.ru_maxrss * (1024 if sys.platform == "linux" else 1)
            if proc.wait():
                raise SystemExit(f"{case} {size} failed ({proc.returncode})")
            output.seek(0)
            result = json.load(output)
            result["peak_rss_bytes"] = peak
            print(json.dumps(result), flush=True)
