"""Stage the pinned, transcription-only Cohere payload shared by the releases."""

import argparse
from pathlib import Path
import shutil
import sys
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parents[1]
WORKER = ROOT / "Sources/CaptionFlow/Resources/worker"
sys.path.insert(0, str(WORKER))
from runtime_assets import download

# These are the same pins used by the native worker when verifying its model.
MODEL = "cohere-transcribe-2.0-nano-Q4_K_M.gguf"
MODEL_REVISION = "e964315c3683c5c767418452ccce0819f455ac11"
MODEL_DIGEST = "96685bb54510d43e6cd7c729d02931a232466721cc4de3cec5d5d4f3438bcf81"
VERSION = "0.6.0"
RUNTIMES = {
    "windows-x86_64-cpu-vulkan": ("transcribe.dll", "d30604227513b5b6545544940806379b5d4e2349efd47265d4db6611cdab453f"),
    "linux-x86_64-cpu-vulkan": ("libtranscribe.so", "6c5825c73f98f7413c66450fabb31e9c3213434f9491356aa78e09ea8964da6d"),
    "macos-arm64-metal": ("libtranscribe.dylib", "fd0449374270bf29e38669dbb503d9ab646b0ee6f04a6fff208f2e76c41bde2a"),
    "macos-x86_64-cpu": ("libtranscribe.dylib", "0b5382a82b973c6d2bed58a6fb309af0eb863fc3296a220d5f548dc2c7c3967f"),
}


def stage_runtime(payload, platform, cache):
    library, digest = RUNTIMES[platform]
    archive_name = f"transcribe-native-{VERSION}-{platform}.tar.gz"
    archive = download(
        f"https://github.com/handy-computer/transcribe.cpp/releases/download/v{VERSION}/{archive_name}",
        cache / archive_name, digest,
    )

    runtimes = payload / "runtimes"
    runtimes.mkdir()
    with tarfile.open(archive) as source:
        source.extractall(runtimes, filter="data")
    runtime = runtimes / f"transcribe-{VERSION}-{platform}"
    (runtimes / f"transcribe-native-{platform}").rename(runtime)
    # Linux Offline uses CPU without a Vulkan driver.
    for plugin in runtime.glob("*ggml-vulkan*"):
        plugin.unlink()
    if not (runtime / library).is_file():
        raise ValueError(f"{archive_name} is missing {library}")
    (runtime / ".complete").write_text(archive_name + "\n", encoding="utf-8")


def stage(data, platform, cache):
    model = download(
        f"https://huggingface.co/handy-computer/cohere-transcribe-2.0-nano-gguf/resolve/{MODEL_REVISION}/{MODEL}",
        cache / MODEL, MODEL_DIGEST,
    )
    license_path = download(
        "https://www.apache.org/licenses/LICENSE-2.0.txt", cache / "Apache-2.0.txt",
        "cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30",
    )

    data.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="offline-assets-", dir=data.parent) as temp:
        payload = Path(temp) / "offline"
        models = payload / "models"
        models.mkdir(parents=True)
        shutil.copy2(model, models)
        if platform != "windows-x86_64-cpu-vulkan":
            stage_runtime(payload, platform, cache)
        licenses = payload / "licenses"
        licenses.mkdir()
        shutil.copy2(license_path, licenses)
        shutil.copy2(WORKER / "MODEL-NOTICES.txt", licenses)
        shutil.copy2(ROOT / "native/CaptionAudio/vendor/COPYING", licenses / "SpeexDSP-LICENSE.txt")
        (payload / "offline-only.json").write_text(
            '{"offline_only": true, "cohere_only": true}\n', encoding="utf-8"
        )
        payload.rename(data)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--platform", required=True, choices=RUNTIMES)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--cache", type=Path, default=ROOT / "dist/offline-downloads")
    args = parser.parse_args()
    stage(args.output, args.platform, args.cache)
