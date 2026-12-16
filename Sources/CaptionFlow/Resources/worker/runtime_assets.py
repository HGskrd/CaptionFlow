"""Pinned CUDA-free native runtimes and models. Downloads are explicit and hashed."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import tarfile
import tempfile
import urllib.error
import urllib.request
import zipfile

CATALOG = json.loads(Path(__file__).with_name("catalog.json").read_text(encoding="utf-8"))
NEMO_VERSION = CATALOG["nemo_version"]
LLAMA_TAG = CATALOG["llama_tag"]
NEMO_HASHES = CATALOG["nemo_hashes"]
LLAMA_ASSETS = CATALOG["llama_assets"]
# Only these two artifacts belong to the legacy portable bundle.
MODELS = {key: CATALOG["models"][key] for key in ("nemotron", "hy-mt2")}


def sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for data in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(data)
    return digest.hexdigest()


def download(url, path, expected, progress=print, allow_network=True):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    if path.exists():
        progress(f"Verifying {path.name}…")
        if sha256(path) == expected:
            return path
        if not allow_network:
            raise PermissionError(f"Local-only mode: {path.name} failed checksum verification; re-extract or replace the offline file")
    elif not allow_network:
        raise PermissionError(f"Local-only mode: supply {path.name} offline, or enable online participation")
    partial = path.with_suffix(path.suffix + ".partial")
    offset = partial.stat().st_size if partial.exists() else 0
    headers = {"User-Agent": "CaptionFlow"}
    if offset:
        headers["Range"] = f"bytes={offset}-"
    request = urllib.request.Request(url, headers=headers)
    progress(f"Downloading {path.name}…")
    try:
        response = urllib.request.urlopen(request, timeout=60)
    except urllib.error.HTTPError as error:
        if not offset or error.code != 416:
            raise
        # Nothing remains past the partial: an earlier run stopped after the
        # last byte but before verification. Verify it, or discard and restart.
        if sha256(partial) == expected:
            partial.replace(path)
            return path
        partial.unlink()
        return download(url, path, expected, progress, allow_network)
    with response:
        resume = offset and response.status == 206
        with partial.open("ab" if resume else "wb") as handle:
            last_report = 0
            for chunk in iter(lambda: response.read(1024 * 1024), b""):
                handle.write(chunk)
                if handle.tell() - last_report >= 32 * 1024 * 1024:
                    last_report = handle.tell()
                    progress(f"{path.name}: {last_report / 1e6:.0f} MB")
    if sha256(partial) != expected:
        partial.unlink(missing_ok=True)
        raise ValueError(f"Checksum mismatch for {path.name}; nothing was installed.")
    partial.replace(path)
    return path


def extract(archive, destination):
    destination = Path(destination)
    if (destination / ".complete").exists():
        return destination
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=destination.parent) as temporary:
        root = Path(temporary)
        if str(archive).endswith(".zip"):
            with zipfile.ZipFile(archive) as handle:
                for item in handle.infolist():
                    if not (root / item.filename).resolve().is_relative_to(root.resolve()):
                        raise ValueError("Unsafe archive path")
                handle.extractall(root)
        else:
            with tarfile.open(archive) as handle:
                handle.extractall(root, filter="data")
        directories = list(root.iterdir())
        payload = directories[0] if len(directories) == 1 and directories[0].is_dir() else root
        if destination.exists():
            shutil.rmtree(destination)  # Only this setup-owned incomplete install.
        shutil.copytree(payload, destination, symlinks=True)
        (destination / ".complete").write_text(Path(archive).name)
    return destination


def platform_key():
    system = {"Darwin": "macos", "Windows": "windows", "Linux": "linux"}[platform.system()]
    machine = platform.machine().lower()
    arch = "aarch64" if machine in ("arm64", "aarch64") else "x86_64" if machine in ("amd64", "x86_64") else machine
    return f"{system}-{arch}"


def install(root, backend, translation=True, progress=print, allow_network=True, speech="nemotron"):
    if speech not in ("nemotron", "phonon"):
        raise ValueError("Unknown speech model: " + speech)
    root = Path(root).expanduser().resolve()
    key = f"{platform_key()}-{backend}"
    if key not in NEMO_HASHES:
        raise ValueError(f"No pinned CUDA-free NeMo runtime for {key}")
    extension = "zip" if key.startswith("windows") else "tar.gz"
    name = f"nemo-speech-{NEMO_VERSION}-{key}.{extension}"
    archive = download(f"https://github.com/NVIDIA/NeMo-Speech.cpp/releases/download/v{NEMO_VERSION}/{name}",
                       root / "downloads" / name, NEMO_HASHES[key], progress, allow_network)
    sdk = extract(archive, root / "runtimes" / f"nemo-{key}")
    selected_models = {}
    for identity in ((["nemotron"] if speech == "nemotron" else []) + (["hy-mt2"] if translation else [])):
        spec = MODELS[identity]
        path = download(f"https://huggingface.co/{spec['repo']}/resolve/{spec['revision']}/{spec['file']}",
                        root / "models" / spec["file"], spec["sha256"], progress, allow_network)
        selected_models[identity] = str(path)
    if speech != "nemotron":
        from small_models import install_model
        selected_models[speech] = install_model(speech, root / "models", progress, allow_network)
    config = {"type": "configure", "speech_backend": "nemo" if speech == "nemotron" else speech + "_cpu", "native_backend": backend,
              "native_sdk": str(sdk), "speech_model": selected_models[speech],
              "gpu": -1 if backend == "cpu" else 0, "nemotron_right_context": 3,
              "source_language": "fr", "targets": ["English"] if translation else [],
              "translation_backend": "llama", "translation_model_type": "hunyuan_v1_dense",
              "allow_downloads": False, "cache_dir": str(root / "models"), "silence_threshold": 0.008}
    config["speech_identity"] = speech
    if translation:
        llama_key = platform_key() if platform_key() == "macos-aarch64" else key
        if llama_key not in LLAMA_ASSETS:
            raise ValueError(f"No pinned translation runtime for {llama_key}; ASR-only setup is available")
        suffix, checksum = LLAMA_ASSETS[llama_key]
        name = f"llama-{LLAMA_TAG}-bin-{suffix}"
        archive = download(f"https://github.com/ggml-org/llama.cpp/releases/download/{LLAMA_TAG}/{name}",
                           root / "downloads" / name, checksum, progress, allow_network)
        llama = extract(archive, root / "runtimes" / f"llama-{llama_key}")
        binaries = list(llama.rglob("llama-server.exe" if os.name == "nt" else "llama-server"))
        if not binaries:
            raise RuntimeError("Pinned llama release contains no llama-server")
        if os.name == "nt":
            # llama's ZIP expects the MSVC runtime. Reuse the redistributables
            # bundled by the pinned NeMo SDK, beside the executable for DLL lookup.
            for pattern in ("msvcp140*.dll", "vcruntime140*.dll", "concrt140.dll", "vcomp140.dll"):
                for runtime in (sdk / "bin").glob(pattern):
                    shutil.copy2(runtime, binaries[0].parent / runtime.name)
        config.update(translation_model=selected_models["hy-mt2"], llama_server=str(binaries[0]))
    (root / "configuration.json").write_text(json.dumps(config, indent=2), encoding="utf-8")
    progress(f"Ready: {root / 'configuration.json'}")
    return config


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", required=True)
    parser.add_argument("--backend", required=True, choices=["cpu", "metal", "vulkan"])
    parser.add_argument("--asr-only", action="store_true")
    parser.add_argument("--speech", choices=["nemotron", "phonon"], default="nemotron")
    args = parser.parse_args()
    install(args.root, args.backend, not args.asr_only, speech=args.speech)
