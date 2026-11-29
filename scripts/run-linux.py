"""Run the Linux GPUI app from a checkout using the active Python environment."""

import os
from pathlib import Path
import sys


def main():
    root = Path(__file__).resolve().parents[1]
    os.chdir(root / "gpui")
    data = Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local/share") / "captionflow"
    temporary = Path(os.environ.get("XDG_RUNTIME_DIR") or data) / "captionflow-tmp"
    temporary.mkdir(mode=0o700, parents=True, exist_ok=True)
    environment = {
        **os.environ,
        "TMPDIR": str(temporary),
        "CAPTIONFLOW_SOURCE_ROOT": str(root),
        "CAPTIONFLOW_PYTHON": sys.executable,
    }
    os.execvpe("cargo", ["cargo", "run", "--locked", "--", *sys.argv[1:]], environment)


if __name__ == "__main__":
    main()
