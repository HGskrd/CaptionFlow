"""Prepare the Windows offline installer payload and its adjacent model folder."""

import argparse
import shutil
import subprocess
import tempfile
import sys
from pathlib import Path
from urllib.request import urlopen

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "Sources/CaptionFlow/Resources/worker"))

from diarization import MODEL_ID, MODEL_REVISION, resolve_model
from runtime_assets import LLAMA_ASSETS, LLAMA_TAG, MODELS, NEMO_VERSION, download, extract, windows_llama_dependencies
from small_models import SPEECH_MODELS, install_model


def build_launcher_and_bridge(app, compiler, source, downloads):
    launcher = app / "CaptionFlowIsolate.exe"
    subprocess.run([compiler, "-O2", "-Wall", "-Wextra", "-municode", "-static-libgcc",
                    str(source / "isolate.c"), "-o", str(launcher), "-luserenv", "-ladvapi32"], check=True)
    with tempfile.TemporaryDirectory() as scratch:
        archive = Path(scratch) / "llama-source.tar.gz"
        with urlopen(f"https://codeload.github.com/ggml-org/llama.cpp/tar.gz/refs/tags/{LLAMA_TAG}", timeout=45) as response:
            with archive.open("wb") as output:
                shutil.copyfileobj(response, output)
        checkout = extract(archive, Path(scratch) / "source")
        staging = app / "portable/data"
        for backend in ("cpu", "vulkan"):
            key = f"windows-x86_64-{backend}"
            nemo = extract(downloads / f"nemo-speech-{NEMO_VERSION}-{key}.zip", staging / "runtimes" / f"nemo-{key}")
            suffix, _ = LLAMA_ASSETS[key]
            llama = extract(downloads / f"llama-{LLAMA_TAG}-bin-{suffix}", staging / "runtimes" / f"llama-{key}")
            (server,) = llama.rglob("llama-server.exe")
            folder = server.parent
            windows_llama_dependencies(server, nemo)
            subprocess.run([compiler, "-O2", "-Wall", "-Wextra", "-shared", "-static-libgcc",
                            "-I" + str(checkout / "include"), "-I" + str(checkout / "ggml/include"),
                            str(source / "translation.c"), str(folder / "llama.dll"), str(folder / "ggml.dll"),
                            "-o", str(folder / "caption_llama.dll")], check=True)
            for binary in llama.rglob("*.exe"):
                binary.unlink()
            for plugin in llama.rglob("*rpc*.dll"):
                plugin.unlink()


def stage(app, kit, compiler):
    data = app / "portable/data"
    downloads = data / "downloads"
    build_launcher_and_bridge(app, compiler, ROOT / "native/windows-offline", downloads)
    shutil.rmtree(downloads)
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
        "Run Setup from your normal Windows account. Administrator access is not required.\n"
        "Open CaptionFlow Offline from Start and select Models > Verify bundled models.\n",
        encoding="utf-8",
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", type=Path, required=True)
    parser.add_argument("--kit", type=Path, required=True)
    parser.add_argument("--cc", default="x86_64-w64-mingw32-gcc")
    args = parser.parse_args()
    stage(args.app.resolve(), args.kit.resolve(), args.cc)
