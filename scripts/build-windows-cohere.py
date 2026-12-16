"""Build the single-file CaptionFlow Cohere Offline installer for Windows x64."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parents[1]
WORKER = ROOT / "Sources/CaptionFlow/Resources/worker"
sys.path.insert(0, str(WORKER))
from runtime_assets import NEMO_HASHES, NEMO_VERSION, download
from offline_assets import stage as stage_offline_assets

from release_matrix import PACKAGES, verify_tree
INSTALLER = "CaptionFlow-Setup-Cohere-Offline-x64.exe"
PLATFORM = PACKAGES[INSTALLER].runtime


def stage(payload, binaries, cache):
    for name in ("CaptionFlowGPUI.exe", "CaptionFlowWorker.exe", "CaptionFlowAudio.exe"):
        shutil.copy2(binaries / name, payload / name)

    resources = payload / "portable/resources"
    resources.mkdir(parents=True)
    shutil.copy2(ROOT / "portable/resources/CaptionFlow.ico", resources)
    compiler = os.environ.get("WINDOWS_CC", "gcc" if os.name == "nt" else "x86_64-w64-mingw32-gcc")
    subprocess.run(
        [sys.executable, str(ROOT / "scripts/build-audio.py"), "--cc", compiler,
         "--output", str(payload / "portable/caption_audio.dll")],
        check=True,
    )
    stage_offline_assets(payload / "portable/data", PLATFORM, cache)

    verify_tree(payload, INSTALLER)

    # Use the same redistributable DLLs as the standard Windows bundle.
    # Only the Microsoft DLLs are copied from this build-time source.
    crt_key = "windows-x86_64-cpu"
    crt_name = f"nemo-speech-{NEMO_VERSION}-{crt_key}.zip"
    crt = download(
        f"https://github.com/NVIDIA/NeMo-Speech.cpp/releases/download/v{NEMO_VERSION}/{crt_name}",
        cache / crt_name, NEMO_HASHES[crt_key],
    )
    with zipfile.ZipFile(crt) as source:
        for member in source.namelist():
            name = Path(member).name.lower()
            if name in {"msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll", "vcomp140.dll"}:
                # The native app and helpers need the CRT before runtime loading.
                (payload / name).write_bytes(source.read(member))
    if any(not (payload / name).is_file()
           for name in ("msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll")):
        raise ValueError("Pinned build-time source lacks the Microsoft Visual C++ redistributables")

    (payload / "README.txt").write_text(
        "CaptionFlow Cohere Offline for Windows x64\n\n"
        "Open CaptionFlow Cohere Offline from the Start menu and click Start listening. "
        "The app verifies the bundled Cohere Transcribe 2 Nano model on first launch. "
        "Transcription runs locally on the CPU. This edition has no translation, "
        "model downloads, diagnostics uploads, or automatic updates.\n",
        encoding="utf-8",
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binaries", type=Path, default=ROOT / "gpui/target/release")
    parser.add_argument("--cache", type=Path, default=ROOT / "dist/windows-downloads")
    parser.add_argument("--output", type=Path, default=ROOT / "dist/windows-cohere-offline")
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    nsis = shutil.which("makensis")
    if not nsis:
        nsis = str(Path(os.environ["ProgramFiles(x86)"]) / "NSIS/makensis.exe")
    version = json.loads((WORKER / "release.json").read_text(encoding="utf-8"))["version"]
    define = "/D" if os.name == "nt" else "-D"
    with tempfile.TemporaryDirectory(prefix="cohere-stage-", dir=args.output) as directory:
        payload = Path(directory).resolve()
        stage(payload, args.binaries, args.cache)
        output = args.output.resolve() / INSTALLER
        subprocess.run(
            [nsis, f"{define}COHERE_OFFLINE", f"{define}VERSION={version}",
             f"{define}PAYLOAD={payload}", f"{define}PAYLOAD_GLOB={payload / '*'}",
             f"{define}OUTPUT={output}", str(ROOT / "packaging/windows.nsi")],
            check=True,
        )


if __name__ == "__main__":
    main()
