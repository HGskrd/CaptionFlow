"""Prepare the Windows offline installer payload and its adjacent model folder."""

import argparse
import shutil
import sys
from pathlib import Path
from urllib.request import urlopen

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "Sources/CaptionFlow/Resources/worker"))

from diarization import MODEL_ID, MODEL_REVISION, resolve_model
from runtime_assets import LLAMA_ASSETS, LLAMA_TAG, MODELS, NEMO_VERSION, download, extract, windows_llama_dependencies
from small_models import SPEECH_MODELS, install_model


def stage(app, kit):
    data = app / "portable/data"
    downloads = data / "downloads"
    runtimes = data / "runtimes"
    for backend in ("cpu", "vulkan"):
        key = f"windows-x86_64-{backend}"
        nemo = extract(downloads / f"nemo-speech-{NEMO_VERSION}-{key}.zip", runtimes / f"nemo-{key}")
        suffix, _ = LLAMA_ASSETS[key]
        llama = extract(downloads / f"llama-{LLAMA_TAG}-bin-{suffix}", runtimes / f"llama-{key}")
        (server,) = llama.rglob("llama-server.exe")
        windows_llama_dependencies(server, nemo)
    shutil.rmtree(downloads)
    shutil.copy2(ROOT / "packaging/windows/offline-firewall.ps1", app)
    (app / "offline-edition").touch()
    (app / "Start CaptionFlow.cmd").unlink()
    (app / "README.txt").write_text(
        "CaptionFlow Offline for Windows x64\n\n"
        "Use CaptionFlow Offline from the Start menu. Select Models > Verify bundled models, then start listening.\n"
        "CPU is selected initially. Vulkan requires a compatible graphics driver.\n"
        "Downloads, diagnostics uploads, and automatic updates are disabled. Install newer offline kits manually.\n",
        encoding="utf-8",
    )

    models = kit / "models"
    for spec in MODELS.values():
        download(f"https://huggingface.co/{spec['repo']}/resolve/{spec['revision']}/{spec['file']}",
                 models / spec["file"], spec["sha256"])
    resolve_model(MODEL_ID, models, True, print)
    install_model("phonon", models, allow_network=True)
    notices = models / "Notices"
    notices.mkdir(exist_ok=True)
    phonon = SPEECH_MODELS["phonon"]
    for repo, revision, filenames in (
        *((spec["repo"], spec["revision"], ("README.md",)) for spec in MODELS.values()),
        (MODELS["hy-mt3"]["repo"], MODELS["hy-mt3"]["revision"], ("LICENSE.txt",)),
        (MODEL_ID, MODEL_REVISION, ("README.md",)),
        (phonon["repo"], phonon["revision"], ("NOTICE", "LICENSE-WEIGHTS-CC-BY-4.0.txt")),
    ):
        for name in filenames:
            with urlopen(f"https://huggingface.co/{repo}/resolve/{revision}/{name}", timeout=45) as response:
                (notices / (repo.split("/")[-1] + "-" + name)).write_bytes(response.read())
    with urlopen("https://raw.githubusercontent.com/OpenMDW/OpenMDW/main/1.1/LICENSE.OpenMDW-1.1", timeout=45) as response:
        (notices / "LICENSE.OpenMDW-1.1").write_bytes(response.read())
    (kit / "INSTALL.txt").write_text(
        "Keep the models folder next to CaptionFlow-Setup-Offline.exe.\n"
        "Run Setup as an administrator so it can install the Windows Firewall rules.\n"
        "Open CaptionFlow Offline from Start and select Models > Verify bundled models.\n",
        encoding="utf-8",
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", type=Path, required=True)
    parser.add_argument("--kit", type=Path, required=True)
    args = parser.parse_args()
    stage(args.app.resolve(), args.kit.resolve())
