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
from runtime_assets import CATALOG, download

NANO = CATALOG["models"]["cohere-nano"]
MODEL = NANO["file"]
MODEL_REVISION = NANO["revision"]
MODEL_DIGEST = NANO["sha256"]
VERSION = CATALOG["cohere_version"]
RUNTIMES = CATALOG["cohere_runtimes"]


def stage(data, platform, cache):
    library, digest = RUNTIMES[platform]
    archive_name = f"transcribe-native-{VERSION}-{platform}.tar.gz"
    archive = download(
        f"https://github.com/handy-computer/transcribe.cpp/releases/download/v{VERSION}/{archive_name}",
        cache / archive_name, digest,
    )
    model = download(
        f"https://huggingface.co/{NANO['repo']}/resolve/{MODEL_REVISION}/{MODEL}",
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
        runtimes = payload / "runtimes"
        runtimes.mkdir()
        with tarfile.open(archive) as source:
            source.extractall(runtimes, filter="data")
        runtime = runtimes / f"transcribe-{VERSION}-{platform}"
        (runtimes / f"transcribe-native-{platform}").rename(runtime)
        # Portable Offline uses CPU on Linux and Windows without a Vulkan driver.
        for plugin in runtime.glob("*ggml-vulkan*"):
            plugin.unlink()
        if not (runtime / library).is_file():
            raise ValueError(f"{archive_name} is missing {library}")
        (runtime / ".complete").write_text(archive_name + "\n", encoding="utf-8")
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
