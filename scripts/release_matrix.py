"""Release artifact inventory and verification shared by builders and staging."""
from dataclasses import asdict, dataclass
import hashlib
import json
from pathlib import Path
import plistlib
import struct

ROOT = Path(__file__).resolve().parents[1]
WORKER = ROOT / "Sources/CaptionFlow/Resources/worker"
CATALOG = json.loads((WORKER / "catalog.json").read_text())
RELEASE = json.loads((WORKER / "release.json").read_text())


@dataclass(frozen=True)
class Package:
    platform: str
    arch: str = "x86_64"
    runtime: str | None = None
    minimum_os: str | None = None

    @property
    def edition(self):
        return "offline" if self.runtime else "light"

    @property
    def helpers(self):
        if self.platform == "macos":
            return ("Contents/MacOS/CaptionFlowGPUI", "Contents/MacOS/CaptionFlowWorker",
                    "Contents/Frameworks/libCaptionFlowEngine.dylib", "Contents/Frameworks/libCaptionAudio.dylib")
        ext = ".exe" if self.platform == "windows" else ""
        return tuple("CaptionFlow" + name + ext for name in ("GPUI", "Worker", "Audio"))


PACKAGES = {
    "CaptionFlow-Setup-Light-x64.exe": Package("windows"),
    "CaptionFlow-Setup-Cohere-Offline-x64.exe": Package("windows", runtime="windows-x86_64-cpu-vulkan"),
    "CaptionFlow-macOS-arm64.dmg": Package("macos", "arm64", minimum_os="26.0"),
    "CaptionFlow-macOS-arm64-Offline.dmg": Package("macos", "arm64", "macos-arm64-metal", "14.0"),
    "CaptionFlow-macOS-x86_64.dmg": Package("macos", minimum_os="14.0"),
    "CaptionFlow-macOS-x86_64-Offline.dmg": Package("macos", "x86_64", "macos-x86_64-cpu", "14.0"),
    "CaptionFlow-Linux-x86_64.AppImage": Package("linux"),
    "CaptionFlow-Linux-x86_64-Offline.AppImage": Package("linux", runtime="linux-x86_64-cpu-vulkan"),
    "CaptionFlow-Linux-x86_64.tar.gz": Package("linux"),
    "PKGBUILD": Package("linux"),
}


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def verify_binary(path, spec):
    with path.open("rb") as stream:
        header = stream.read(64)
        if spec.platform == "macos":
            cpu = 0x0100000C if spec.arch == "arm64" else 0x01000007
            valid = header[:8] == struct.pack("<II", 0xfeedfacf, cpu)
        elif spec.platform == "linux":
            valid = header.startswith(b"\x7fELF\x02\x01") and header[18:20] == b"\x3e\0"
        else:
            stream.seek(int.from_bytes(header[60:64], "little"))
            valid = header.startswith(b"MZ") and stream.read(6) == b"PE\0\0\x64\x86"
    if not valid:
        raise ValueError(f"{path.name} does not match {spec.platform} {spec.arch}")


def verify_tree(root, name):
    spec = PACKAGES[name]
    for helper in spec.helpers:
        verify_binary(root / helper, spec)
    mac = spec.platform == "macos"
    if mac:
        info = plistlib.loads((root / "Contents/Info.plist").read_bytes())
        identity = "dev.captionflow.gpui" + (".offline" if spec.runtime else "")
        expected = dict(LSMinimumSystemVersion=spec.minimum_os, CFBundleIdentifier=identity,
                        CFBundleVersion=str(RELEASE["sequence"]), CFBundleShortVersionString=RELEASE["version"])
        for key, value in expected.items():
            if info.get(key) != value:
                raise ValueError(f"Unexpected {key} in {name}")
    data = root / ("Contents/Resources/offline" if mac else "portable/data")
    marker = data / "offline-only.json"
    if marker.exists() != bool(spec.runtime):
        raise ValueError("Edition marker mismatch")
    if not spec.runtime:
        license_path = root / ("Contents/Resources" if mac else "portable") / "SpeexDSP-LICENSE.txt"
        if digest(license_path) != digest(ROOT / "native/CaptionAudio/vendor/COPYING"):
            raise ValueError("Missing or modified mixer license")
        worker = root / ("Contents/Resources/worker" if mac else "Sources/CaptionFlow/Resources/worker")
        for resource in ("catalog.json", "release.json", "MODEL-NOTICES.txt"):
            if digest(worker / resource) != digest(WORKER / resource):
                raise ValueError(f"Unexpected {resource} in {name}")
    if spec.runtime:
        if json.loads(marker.read_text()) != {"offline_only": True, "cohere_only": True}:
            raise ValueError("Unexpected offline capabilities")
        if (root / ("Contents/Resources/python" if mac else "python")).exists():
            raise ValueError("Unexpected Python in Offline package")
        model = CATALOG["models"]["cohere-nano"]
        if digest(data / "models" / model["file"]) != model["sha256"]:
            raise ValueError("Unexpected bundled model")
        library = CATALOG["cohere_runtimes"][spec.runtime][0]
        verify_binary(data / "runtimes" / f"transcribe-{CATALOG['cohere_version']}-{spec.runtime}" / library, spec)
        for license_name in ("Apache-2.0.txt", "MODEL-NOTICES.txt", "SpeexDSP-LICENSE.txt"):
            if not (data / "licenses" / license_name).stat().st_size:
                raise ValueError("Empty bundled license")


def inventory(checksums, source):
    artifacts = {}
    for name, sha in checksums.items():
        spec = PACKAGES.get(name, PACKAGES["PKGBUILD"])
        entry = dict(**asdict(spec), edition=spec.edition, sha256=sha, source=source,
                     provider="selectable", models={})
        if spec.runtime:
            entry.update(provider="metal" if spec.runtime.endswith("metal") else "cpu",
                         models={"cohere-nano": CATALOG["models"]["cohere-nano"]},
                         runtime_sha256=CATALOG["cohere_runtimes"][spec.runtime][1])
        artifacts[name] = entry
    return dict(release=RELEASE, catalog_sha256=digest(WORKER / "catalog.json"), artifacts=artifacts)


def windows_offline_provider(ready):
    """Distinguish both 0.4.10 implementations by their ready event."""
    providers = json.loads((ROOT / "docs/fixtures/windows-offline-providers.json").read_text())
    for provider in providers:
        if all(ready.get(key) == value for key, value in provider["ready"].items()):
            return provider["provider"]
    raise ValueError("Unrecognized Windows Offline speech provider")
