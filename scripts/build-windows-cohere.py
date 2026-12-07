"""Build the single-file CaptionFlow Cohere Offline installer for Windows x64."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parents[1]
WORKER = ROOT / "Sources/CaptionFlow/Resources/worker"
sys.path.insert(0, str(WORKER))
from runtime_assets import NEMO_HASHES, NEMO_VERSION, download

MODEL = "cohere-transcribe-2.0-nano-Q4_K_M.gguf"
MODEL_REVISION = "e964315c3683c5c767418452ccce0819f455ac11"
MODEL_DIGEST = "96685bb54510d43e6cd7c729d02931a232466721cc4de3cec5d5d4f3438bcf81"
VERSION = "0.6.0"
PLATFORM = "windows-x86_64-cpu-vulkan"
ARCHIVE = f"transcribe-native-{VERSION}-{PLATFORM}.tar.gz"
RUNTIME_DIGEST = "d30604227513b5b6545544940806379b5d4e2349efd47265d4db6611cdab453f"
INSTALLER = "CaptionFlow-Setup-Cohere-Offline-x64.exe"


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
    data = payload / "portable/data"
    model = download(
        f"https://huggingface.co/handy-computer/cohere-transcribe-2.0-nano-gguf/resolve/{MODEL_REVISION}/{MODEL}",
        cache / MODEL, MODEL_DIGEST,
    )
    models = data / "models"
    models.mkdir(parents=True)
    shutil.copy2(model, models)
    archive = download(
        f"https://github.com/handy-computer/transcribe.cpp/releases/download/v{VERSION}/{ARCHIVE}",
        cache / ARCHIVE, RUNTIME_DIGEST,
    )
    runtimes = data / "runtimes"
    runtimes.mkdir()
    with tarfile.open(archive) as source:
        source.extractall(runtimes, filter="data")
    runtime = runtimes / f"transcribe-{VERSION}-{PLATFORM}"
    (runtimes / f"transcribe-native-{PLATFORM}").rename(runtime)
    (runtime / "ggml-vulkan.dll").unlink()
    if not (runtime / "transcribe.dll").is_file():
        raise ValueError("Pinned archive is missing transcribe.dll")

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

    (runtime / ".complete").write_text(ARCHIVE + "\n", encoding="utf-8")
    (data / "offline-only.json").write_text('{"offline_only": true, "cohere_only": true}\n', encoding="utf-8")
    licenses = payload / "portable/licenses"
    licenses.mkdir()
    license_path = download(
        "https://www.apache.org/licenses/LICENSE-2.0.txt", cache / "Apache-2.0.txt",
        "cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30",
    )
    shutil.copy2(license_path, licenses)
    shutil.copy2(WORKER / "MODEL-NOTICES.txt", licenses)
    shutil.copy2(ROOT / "native/CaptionAudio/vendor/COPYING", licenses / "SpeexDSP-LICENSE.txt")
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
