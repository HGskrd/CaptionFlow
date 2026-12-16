"""Exercise the GPUI preview and quit path with disposable preferences and data."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile


def preview(app):
    binary = app / "Contents/MacOS/CaptionFlowGPUI"
    with tempfile.TemporaryDirectory(prefix="captionflow-preview-") as home:
        data = Path(home) / "data"
        env = dict(os.environ, HOME=home, CFFIXED_USER_HOME=home, CAPTIONFLOW_DATA=str(data),
                   CAPTIONFLOW_FRAME_REPORT="1", CAPTIONFLOW_SMOKE_TEST="1")
        result = subprocess.run([binary, "--smoke-test"], capture_output=True, timeout=60, env=env, text=True)
        if result.returncode:
            raise RuntimeError(f"Preview exited with status {result.returncode}")
        prefix = "CaptionFlow metrics "
        stats = [json.loads(line[len(prefix):]) for line in result.stderr.splitlines() if line.startswith(prefix)]
        if len(stats) != 1 or stats[0]["updates"] < 1:
            raise RuntimeError("No preview updates reached a frame")
        if any(data.rglob("*.jsonl")) or any(data.rglob("*.journal")):
            raise RuntimeError("Preview wrote History")
        return stats[0]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("app", type=Path, nargs="+")
    for path in parser.parse_args().app:
        print(json.dumps({"app": path.name, **preview(path)}), flush=True)
