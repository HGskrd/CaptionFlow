#!/bin/bash
set -euo pipefail

image=$(realpath "$1")
edition=${2:-light}
test -x "$image"
if [ "$edition" = light ] && command -v python3 >/dev/null; then
    echo "Run the AppImage check in a desktop test container without Python" >&2
    exit 1
fi
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
cd "$scratch"
export HOME="$scratch/home"
export XDG_DATA_HOME="$scratch/data"
export XDG_RUNTIME_DIR="$scratch/runtime"
export CAPTIONFLOW_SMOKE_EVIDENCE="$scratch/smoke.json"
export VK_ICD_FILENAMES
VK_ICD_FILENAMES=$(find /usr/share/vulkan/icd.d -name '*lvp*' -print -quit)
test -n "$VK_ICD_FILENAMES"
mkdir -m 700 "$HOME" "$XDG_RUNTIME_DIR"

# Start the real AppImage in a clean container with an X11 Qt platform and
# the host's software Vulkan driver. Exercise the FUSE-free launch path.
export QT_QPA_PLATFORM=xcb
dbus-run-session -- xvfb-run -a timeout 180 "$image" --appimage-extract-and-run --smoke-test || {
    cat "$XDG_DATA_HOME"/captionflow*/CaptionFlow-engine.log >&2 || true
    exit 1
}
test ! -d "$XDG_DATA_HOME/captionflow/python"

# Verify the bundled interpreter and the same archives used by model setup.
"$image" --appimage-extract > /dev/null
app="$PWD/squashfs-root"
if [ "$edition" = offline ]; then
    test ! -e "$app/python"
    test ! -d "$XDG_DATA_HOME/captionflow-offline/models"
    python3 -c 'import json,sys; v=json.load(open(sys.argv[1])); assert v["offline_only"] and v["speech"]=="cohere-nano" and v["target_count"]==0 and v["preview"] and v["shutdown_received"],v; print(v)' "$CAPTIONFLOW_SMOKE_EVIDENCE"
    LD_LIBRARY_PATH="$app/usr/lib" python3 "$3" --worker "$app/CaptionFlowWorker" \
        --assets "$app/portable/data" --fixture "$4" --backend cpu
    exit
fi
LD_LIBRARY_PATH="$app/usr/lib" "$app/python/bin/python3" -I - "$app" <<'PY'
import ctypes
from importlib.metadata import version
import json
import os
from pathlib import Path
import subprocess
import sys

import cffi
import cryptography
import numpy
import psutil
import rapidfuzz

evidence = json.loads(Path(os.environ["CAPTIONFLOW_SMOKE_EVIDENCE"]).read_text())
assert evidence["preview"] and evidence["shutdown_received"] and evidence["original_characters"] > 0, evidence
app = Path(sys.argv[1])
ctypes.CDLL(str(app / "portable/caption_audio.so"))
cffi.FFI().dlopen("libpulse.so")
ctypes.CDLL("libvulkan.so.1")
assert version("SoundCard")
sys.path.insert(0, str(app / "portable"))
from common import seed_bundled_data
from runtime_assets import LLAMA_ASSETS, LLAMA_TAG, NEMO_HASHES, NEMO_VERSION, download, extract

data = Path(os.environ["XDG_DATA_HOME"]) / "captionflow"
seed_bundled_data(data)
cache = data / "downloads"
for backend in ("cpu", "vulkan"):
    key = "linux-x86_64-" + backend
    nemo = download(None, cache / f"nemo-speech-{NEMO_VERSION}-{key}.tar.gz",
                    NEMO_HASHES[key], allow_network=False)
    sdk = extract(nemo, Path.cwd() / f"nemo-{backend}")
    result = subprocess.run([sdk / "bin/nemo-speech", "doctor", "--json"],
                            stdout=subprocess.PIPE, text=True, timeout=30)
    report = json.loads(result.stdout)
    # Software Vulkan renders GPUI, while NeMo needs a compatible hardware GPU.
    expected_status = int(backend == "vulkan" and not report["accelerator_available"])
    assert result.returncode == expected_status, report
    features = report["features"]
    assert features["backend_cuda"] is False and features["backend_vulkan"] == (backend == "vulkan"), features
    suffix, digest = LLAMA_ASSETS[key]
    archive = download(None, cache / f"llama-{LLAMA_TAG}-bin-{suffix}", digest, allow_network=False)
    llama = extract(archive, Path.cwd() / f"llama-{backend}")
    subprocess.run([next(llama.rglob("llama-server")), "--version"], check=True, timeout=30)
print(evidence)
PY
