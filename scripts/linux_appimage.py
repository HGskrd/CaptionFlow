"""Package a staged Linux app using the Ubuntu 24.04 x86_64 desktop ABI."""

import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile

from runtime_assets import download


PYTHON_VERSION = "3.13"
PYTHON_BUILD = "cpython-3.13.18+20261110-x86_64-unknown-linux-gnu-install_only_stripped.tar.gz"
TOOLS = {
    PYTHON_BUILD: (
        "https://github.com/astral-sh/python-build-standalone/releases/download/20261110",
        "f2d2199eb25880e07863b391cf7124e7ffa1338b0d65600dfcec117c4223a7fb",
    ),
    "appimagetool-x86_64.AppImage": (
        "https://github.com/AppImage/appimagetool/releases/download/1.9.1",
        "ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0",
    ),
    "runtime-x86_64": (
        "https://github.com/AppImage/type2-runtime/releases/download/20251108",
        "2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d",
    ),
}

# Keep the host glibc and the libraries that must agree with the host's GPU
# driver. The Vulkan loader itself is compatible with host Vulkan ICDs.
HOST_LIBRARIES = {
    "ld-linux-x86-64.so.2", "libc.so.6", "libdl.so.2", "libm.so.6",
    "libmvec.so.1", "libpthread.so.0", "libresolv.so.2", "librt.so.1", "libutil.so.1",
    "libgcc_s.so.1", "libstdc++.so.6", "libGL.so.1", "libGLX.so.0", "libEGL.so.1",
    "libOpenGL.so.0", "libGLdispatch.so.0", "libdrm.so.2", "libgbm.so.1",
    "libglapi.so.0", "libxcb.so.1", "libX11.so.6", "libX11-xcb.so.1",
    "libwayland-client.so.0",
}


def install_python(staging, root, tools, temporary):
    with tarfile.open(tools[PYTHON_BUILD]) as archive:
        archive.extractall(staging, filter="data")
    python = staging / "python/bin/python3"
    requirements = temporary / "requirements.txt"
    subprocess.run(["uv", "export", "--locked", "--no-emit-project", "--python", str(python),
                    "--output-file", str(requirements)],
                   cwd=root, check=True, stdout=subprocess.DEVNULL)
    subprocess.run([str(python), "-I", "-m", "pip", "install", "--no-compile",
                    "--require-hashes", "--only-binary=:all:", "-r", str(requirements)], check=True)
    return staging / f"python/lib/python{PYTHON_VERSION}"


def bundle_libraries(staging, python_lib, temporary):
    files = [
        staging / "CaptionFlowGPUI", staging / "portable/caption_audio.so",
        *(path for path in (staging / "CaptionFlowWorker", staging / "CaptionFlowAudio") if path.is_file()),
    ]
    if python_lib is not None:
        site_packages = python_lib / "site-packages"
        qt = site_packages / "PySide6"
        files.extend([
            staging / "python/bin/python3",
            *python_lib.glob("lib-dynload/*.so"),
            *(path for path in site_packages.rglob("*.so*") if not path.is_relative_to(qt)),
            *(qt / f"Qt{module}.abi3.so" for module in ("Core", "Gui", "Widgets")),
        ])
        for group in ("platforms", "wayland-shell-integration", "xcbglintegrations"):
            files.extend(qt.glob(f"Qt/plugins/{group}/*.so"))
        files.extend(qt.glob("Qt/plugins/imageformats/libqico.so"))
    runtimes = staging / "portable/data/runtimes"
    files.extend(path for path in runtimes.rglob("*.so*") if path.is_file() and not path.is_symlink() and is_elf(path))
    # Inspect the packaged inference binaries and their dynamically loaded backends.
    # Keep upstream archives intact for the existing runtime installer to verify.
    for path in (staging / "portable/data/downloads").glob("*.tar.gz"):
        runtime = temporary / path.name.removesuffix(".tar.gz")
        runtime.mkdir()
        with tarfile.open(path) as archive:
            archive.extractall(runtime, filter="data")
        files.extend(path for path in runtime.rglob("*")
                     if path.is_file() and not path.is_symlink() and (".so" in path.name or os.access(path, os.X_OK))
                     and is_elf(path))

    # GPUI opens Vulkan dynamically, and SoundCard uses cffi to open libpulse.
    system_lib = Path("/usr/lib/x86_64-linux-gnu")
    libraries = {name: system_lib / name for name in ("libvulkan.so.1", "libpulse.so.0")}
    files.extend(libraries.values())
    for file in files:
        result = subprocess.run(["ldd", str(file)], capture_output=True, text=True,
                                env={**os.environ, "LC_ALL": "C", "LD_LIBRARY_PATH": ""})
        if result.returncode or "not found" in result.stdout + result.stderr:
            raise RuntimeError(f"Unresolved ELF dependencies for {file}:\n{result.stdout}{result.stderr}")
        for name, location in re.findall(r"^\s*(\S+) => (/\S+) \(", result.stdout, re.MULTILINE):
            if name in HOST_LIBRARIES or Path(location).resolve().is_relative_to(temporary):
                continue
            libraries[name] = Path(location)

    destination = staging / "usr/lib"
    destination.mkdir(parents=True)
    notices = staging / "usr/share/doc"
    for name, source in sorted(libraries.items()):
        shutil.copy2(source, destination / name)
        # Merged /usr may cause ldd and dpkg to report different path aliases.
        path = str(source.resolve())
        owners = subprocess.run(["dpkg-query", "-S", path, path.removeprefix("/usr")],
                                capture_output=True, text=True).stdout.splitlines()
        if not owners:
            raise RuntimeError(f"No Ubuntu runtime package owns {source}")
        package = owners[0].split(":")[0]
        copyright_path = Path("/usr/share/doc") / package / "copyright"
        target = notices / package / "copyright"
        if not target.exists():
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(copyright_path, target)
    # SoundCard uses this fallback when libpulse is absent from the host cache.
    (destination / "libpulse.so").symlink_to("libpulse.so.0")


def is_elf(path):
    with path.open("rb") as stream:
        return stream.read(4) == b"\x7fELF"


def package_appimage(staging, output, root, *, offline=False):
    temporary = staging.parent
    downloads = root / "dist/linux-downloads"
    tools = {name: download(f"{url}/{name}", downloads / name, digest)
             for name, (url, digest) in TOOLS.items() if not offline or name != PYTHON_BUILD}
    python_lib = None if offline else install_python(staging, root, tools, temporary)
    bundle_libraries(staging, python_lib, temporary)
    for name in ("AppRun", "captionflow.desktop"):
        shutil.copy2(root / "packaging/appimage" / name, staging / name)
    config = staging / "usr/etc"
    config.mkdir()
    shutil.copy2(root / "packaging/appimage/fonts.conf", config / "fonts.conf")
    shutil.copytree("/usr/share/fonts/truetype/dejavu", staging / "usr/share/fonts/dejavu")
    font_notice = staging / "usr/share/doc/fonts-dejavu-core"
    font_notice.mkdir()
    shutil.copy2("/usr/share/doc/fonts-dejavu-core/copyright", font_notice / "copyright")
    (staging / "AppRun").chmod(0o755)
    shutil.copy2(root / "packaging/assets/CaptionFlow.png", staging / "captionflow.png")
    (staging / ".DirIcon").symlink_to("captionflow.png")
    release = staging / "Sources/CaptionFlow/Resources/worker/release.json"
    version = json.loads(release.read_text())["version"]
    tool = tools["appimagetool-x86_64.AppImage"]
    tool.chmod(0o755)
    with tempfile.TemporaryDirectory(prefix="appimage-output-", dir=output.parent) as directory:
        artifact = Path(directory) / output.name
        subprocess.run([str(tool), "--appimage-extract-and-run", "--no-appstream",
                        "--runtime-file", str(tools["runtime-x86_64"]), str(staging), str(artifact)],
                       env={**os.environ, "ARCH": "x86_64", "VERSION": version}, check=True)
        if artifact.stat().st_size >= 2 * 1024**3:
            raise ValueError("The AppImage must be under GitHub Releases' 2 GiB asset limit")
        artifact.replace(output)
