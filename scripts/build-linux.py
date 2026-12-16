"""Assemble Linux x86_64 release packages from a native GPUI build.

Build the Arch/EndeavourOS archive on Arch or the AppImage on Ubuntu 24.04.
Both packages include pinned CUDA-free CPU and Vulkan inference runtimes.
"""
import argparse
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "Sources/CaptionFlow/Resources/worker"))
from runtime_assets import NEMO_HASHES, NEMO_VERSION, LLAMA_ASSETS, LLAMA_TAG, MODELS, download, sha256


def stage_app(staging, offline_models, gpui_binary, *, offline=False):
    downloads = ROOT / "dist/linux-downloads"
    downloads.mkdir(parents=True, exist_ok=True)
    if offline:
        from offline_assets import stage as stage_offline_assets

        stage_offline_assets(staging / "portable/data", "linux-x86_64-cpu-vulkan", ROOT / "dist/offline-downloads")
        resources = Path("Sources/CaptionFlow/Resources/worker")
        (staging / resources).mkdir(parents=True)
        for name in ("release.json", "languages.json", "catalog.json"):
            shutil.copy2(ROOT / resources / name, staging / resources / name)
    else:
        for source in ("portable", "Sources/CaptionFlow/Resources/worker", "docs/fixtures"):
            shutil.copytree(ROOT / source, staging / source,
                            ignore=shutil.ignore_patterns("__pycache__", "data", "*.pyc", "caption_audio.*", "results"))
    binary = Path(gpui_binary or ROOT / "gpui/target/release/CaptionFlowGPUI")
    if not binary.is_file() or not is_elf(binary):
        raise ValueError("Build the GPUI executable on Linux first, or supply --gpui-binary")
    shutil.copy2(binary, staging / "CaptionFlowGPUI")
    (staging / "CaptionFlowGPUI").chmod(0o755)
    for extra_name in ("CaptionFlowWorker", "CaptionFlowAudio"):
        extra_binary = binary.with_name(extra_name)
        if extra_binary.is_file() and is_elf(extra_binary):
            shutil.copy2(extra_binary, staging / extra_name)
            (staging / extra_name).chmod(0o755)
        elif offline:
            raise ValueError(f"The offline AppImage requires {extra_name}")
    audio_library = staging / "portable/caption_audio.so"
    subprocess.run([sys.executable, str(ROOT / "scripts/build-audio.py"),
                    "--output", str(audio_library)], check=True)
    if not is_elf(audio_library):
        raise ValueError("Audio library must be built on Linux")
    if offline:
        return
    shutil.copy2(ROOT / "native/CaptionAudio/vendor/COPYING", staging / "portable/SpeexDSP-LICENSE.txt")
    cache = staging / "portable/data/downloads"
    cache.mkdir(parents=True)
    for backend in ("cpu", "vulkan"):
        key = "linux-x86_64-" + backend
        name = f"nemo-speech-{NEMO_VERSION}-{key}.tar.gz"
        download(f"https://github.com/NVIDIA/NeMo-Speech.cpp/releases/download/v{NEMO_VERSION}/{name}",
                 downloads / name, NEMO_HASHES[key])
        shutil.copy2(downloads / name, cache / name)
        suffix, digest = LLAMA_ASSETS[key]
        name = f"llama-{LLAMA_TAG}-bin-{suffix}"
        download(f"https://github.com/ggml-org/llama.cpp/releases/download/{LLAMA_TAG}/{name}",
                 downloads / name, digest)
        shutil.copy2(downloads / name, cache / name)
    if offline_models:
        for model in MODELS.values():
            source = ROOT / "dist/portable-data/models" / model["file"]
            if not source.exists() or sha256(source) != model["sha256"]:
                raise ValueError("Missing or invalid offline model: " + str(source))
            target = staging / "portable/data/models" / source.name
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(source, target)
        (staging / "portable/data/offline-only.json").write_text(
            json.dumps({"offline_only": True}, indent=2) + "\n", encoding="utf-8"
        )
        (staging / "portable/data/network-consent.json").write_text(
            json.dumps({"consent": False, "consent_version": 1}, indent=2) + "\n", encoding="utf-8"
        )


def is_elf(path):
    with path.open("rb") as stream:
        return stream.read(4) == b"\x7fELF"


def build(output, offline_models=False, python_version="3.14", gpui_binary=None, appimage=False, *, offline=False):
    output = Path(output).resolve()
    output.parent.mkdir(parents=True, exist_ok=True)
    dist = ROOT / "dist"
    dist.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="linux-staging-", dir=dist) as temporary:
        staging = Path(temporary) / ("CaptionFlow.AppDir" if appimage else "CaptionFlow")
        stage_app(staging, offline_models, gpui_binary, offline=offline)
        if not offline_models:
            from release_matrix import verify_tree
            verify_tree(staging, "CaptionFlow-Linux-x86_64" + ("-Offline" if offline else "") + (".AppImage" if appimage else ".tar.gz"))
        if appimage:
            from linux_appimage import package_appimage
            package_appimage(staging, output, ROOT, offline=offline)
            print(json.dumps({"artifact": str(output), "sha256": sha256(output), "size": output.stat().st_size}))
            return

        (staging / "scripts").mkdir()
        shutil.copy2(ROOT / "scripts/setup-linux.py", staging / "scripts/setup-linux.py")
        shutil.copy2(ROOT / "docs/linux.md", staging / "README.md")
        (staging / "setup-arch.sh").write_text(
            '#!/bin/sh\nset -eu\napp_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)\n'
            'exec python3 "$app_dir/scripts/setup-linux.py" "$@"\n', encoding="utf-8")
        (staging / "start-captionflow.sh").write_text(
            '#!/bin/sh\nset -eu\napp_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)\n'
            'data_dir="${XDG_DATA_HOME:-$HOME/.local/share}/captionflow"\n'
            'export TMPDIR="${XDG_RUNTIME_DIR:-$data_dir}/captionflow-tmp"\n'
            'mkdir -p -m 700 "$TMPDIR"\n'
            'exec python3 "$app_dir/portable/linux_launcher.py" "$@" >> "$data_dir/launcher.log" 2>&1\n', encoding="utf-8")
        for launcher in ("setup-arch.sh", "start-captionflow.sh"):
            (staging / launcher).chmod(0o755)
        wheels = staging / "wheels"
        subprocess.run([sys.executable, "-m", "pip", "download", "-r", str(ROOT / "portable/requirements-linux.txt"),
                        "--dest", str(wheels), "--only-binary=:all:",
                        "--platform", "manylinux_2_34_x86_64", "--platform", "manylinux_2_28_x86_64",
                        "--platform", "manylinux_2_27_x86_64", "--platform", "manylinux2014_x86_64",
                        "--python-version", python_version, "--implementation", "cp"], check=True)
        manifest = {str(p.relative_to(staging)): sha256(p) for p in sorted(staging.rglob("*")) if p.is_file()}
        (staging / "dependency-sha256.json").write_text(json.dumps(manifest, indent=2) + "\n")
        with tarfile.open(output, "w:gz") as archive:
            archive.add(staging, arcname="CaptionFlow")
    print(json.dumps({"artifact": str(output), "sha256": sha256(output), "size": output.stat().st_size,
                      "python_wheels": python_version, "hardware_verified": False}))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--appimage", action="store_true", help="Bundle a standalone x86_64 AppImage on Ubuntu 24.04")
    parser.add_argument("--output")
    parser.add_argument("--offline-models", action="store_true")
    parser.add_argument("--offline", action="store_true", help="Build the transcription-only Cohere Nano AppImage")
    parser.add_argument("--gpui-binary", help="GPUI ELF executable built from this candidate on Linux")
    parser.add_argument("--python-version", default="3.14", help="CPython minor version on the target Arch installation")
    args = parser.parse_args()
    if args.offline and (not args.appimage or args.offline_models):
        parser.error("--offline requires --appimage and replaces --offline-models")
    extension = "AppImage" if args.appimage else "tar.gz"
    edition = "-Offline" if args.offline else ""
    output = args.output or ROOT / f"dist/CaptionFlow-Linux-x86_64{edition}.{extension}"
    build(output, args.offline_models, args.python_version, args.gpui_binary, args.appimage, offline=args.offline)
