"""Assemble a Windows x64 portable ZIP from official Python and pinned wheels.

Runs on macOS/Linux too; assembling Windows binaries is NOT a Windows runtime test.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import urllib.request
import zipfile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'Sources/CaptionFlow/Resources/worker'))
from runtime_assets import NEMO_HASHES, NEMO_VERSION, LLAMA_ASSETS, LLAMA_TAG, MODELS, download, sha256


def verify_windows_dependencies(wheels):
    # pip --platform still evaluates dependency markers against the build host.
    # Use the pinned closure, then validate it against Windows rather than pulling
    # Linux CUDA dependencies from otherwise CPU-only wheel metadata.
    from email.parser import BytesParser
    from pip._vendor.packaging.markers import default_environment
    from pip._vendor.packaging.requirements import Requirement
    from pip._vendor.packaging.utils import canonicalize_name
    metadata = []
    for wheel in wheels.glob('*.whl'):
        with zipfile.ZipFile(wheel) as archive:
            name = next(n for n in archive.namelist() if n.endswith('.dist-info/METADATA'))
            metadata.append(BytesParser().parsebytes(archive.read(name)))
    versions = {canonicalize_name(m['Name']): m['Version'] for m in metadata}
    environment = {**default_environment(), 'sys_platform': 'win32', 'os_name': 'nt',
                   'platform_system': 'Windows', 'platform_machine': 'AMD64',
                   'python_version': '3.14', 'python_full_version': '3.14.10', 'extra': ''}
    for model in metadata:
        for raw in model.get_all('Requires-Dist', []):
            requirement = Requirement(raw)
            if requirement.marker and not requirement.marker.evaluate(environment):
                continue
            installed = versions.get(canonicalize_name(requirement.name))
            if installed is None or installed not in requirement.specifier:
                raise ValueError(f"Windows closure: {model['Name']} needs {raw}; found {installed}")
    if any(name.startswith(('nvidia-', 'cuda-')) for name in versions):
        raise ValueError('CUDA dependency in Windows payload')


def build(output, offline_models=False):
    staging = ROOT / 'dist/windows-staging/CaptionFlow'
    downloads = ROOT / 'dist/windows-downloads'; downloads.mkdir(parents=True, exist_ok=True)
    if staging.exists(): shutil.rmtree(staging)
    staging.mkdir(parents=True)
    # Hash is recorded from the official download and reused by subsequent builds.
    lock_path = ROOT / 'portable/windows-assets.json'
    lock = json.loads(lock_path.read_text()) if lock_path.exists() else {}
    python_name = 'python-3.14.10-embed-amd64.zip'
    python_url = 'https://www.python.org/ftp/python/3.14.10/' + python_name
    archive = downloads / python_name
    if python_name not in lock:
        with urllib.request.urlopen(python_url, timeout=60) as response, archive.open('wb') as stream:
            shutil.copyfileobj(response, stream)
        lock[python_name] = sha256(archive)
    else:
        download(python_url, archive, lock[python_name])
    with zipfile.ZipFile(archive) as stream: stream.extractall(staging / 'python')
    (staging / 'python/python314._pth').write_text('python314.zip\n.\nLib/site-packages\n../portable\n../Sources/CaptionFlow/Resources/worker\nimport site\n')
    wheels = downloads / 'wheels'
    # Never overlay old and new versions when requirements change.
    if wheels.exists(): shutil.rmtree(wheels)
    wheels.mkdir()
    subprocess.run([sys.executable, '-m', 'pip', 'download', '-r', str(ROOT / 'portable/requirements.txt'),
                    '--dest', str(wheels), '--no-deps', '--only-binary=:all:', '--platform', 'win_amd64',
                    '--python-version', '3.14', '--implementation', 'cp'], check=True)
    verify_windows_dependencies(wheels)
    packages = staging / 'python/Lib/site-packages'; packages.mkdir(parents=True)
    for wheel in sorted(wheels.glob('*.whl')):
        digest = sha256(wheel)
        if wheel.name in lock and lock[wheel.name] != digest: raise ValueError('Wheel digest changed: ' + wheel.name)
        lock[wheel.name] = digest
        with zipfile.ZipFile(wheel) as stream: stream.extractall(packages)
    for source, target in [('portable','portable'),('Sources/CaptionFlow/Resources/worker','Sources/CaptionFlow/Resources/worker'),('docs/fixtures','docs/fixtures')]:
        shutil.copytree(ROOT / source, staging / target, ignore=shutil.ignore_patterns('__pycache__','data','results','*.pyc','caption_audio.*'))
    subprocess.run([sys.executable, str(ROOT/'scripts/build-audio.py'), '--cc',
                    os.environ.get('WINDOWS_CC', 'gcc' if os.name == 'nt' else 'x86_64-w64-mingw32-gcc'),
                    '--output', str(staging/'portable/caption_audio.dll')], check=True)
    shutil.copy2(ROOT/'native/CaptionAudio/vendor/COPYING', staging/'portable/SpeexDSP-LICENSE.txt')
    data = staging / 'portable/data/downloads'; data.mkdir(parents=True)
    for backend in ('cpu','vulkan'):
        key = 'windows-x86_64-' + backend
        name = f'nemo-speech-{NEMO_VERSION}-{key}.zip'
        download(f'https://github.com/NVIDIA/NeMo-Speech.cpp/releases/download/v{NEMO_VERSION}/{name}', downloads / name, NEMO_HASHES[key])
        shutil.copy2(downloads / name, data / name)
        if backend == 'cpu':
            # PyTorch must also load on machines without a system-wide VC++ redistributable.
            # Reuse the verified SDK redistributables next to embedded python.exe.
            import fnmatch
            with zipfile.ZipFile(downloads / name) as runtime_zip:
                for member in runtime_zip.namelist():
                    filename = Path(member).name
                    if any(fnmatch.fnmatch(filename.lower(), pattern) for pattern in ('msvcp140*.dll', 'vcruntime140*.dll', 'concrt140.dll', 'vcomp140.dll')):
                        (staging / 'python' / filename).write_bytes(runtime_zip.read(member))
        suffix, digest = LLAMA_ASSETS[key]; name = f'llama-{LLAMA_TAG}-bin-{suffix}'
        download(f'https://github.com/ggml-org/llama.cpp/releases/download/{LLAMA_TAG}/{name}', downloads / name, digest)
        shutil.copy2(downloads / name, data / name)
    if offline_models:
        models_cache = ROOT / 'dist/portable-data/models'
        models_staging = staging / 'portable/data/models'
        models_staging.mkdir(parents=True, exist_ok=True)
        for spec in MODELS.values():
            cached = download(
                f"https://huggingface.co/{spec['repo']}/resolve/{spec['revision']}/{spec['file']}",
                models_cache / spec['file'],
                spec['sha256'],
            )
            shutil.copy2(cached, models_staging / spec['file'])
        (staging / 'portable/data/offline-only.json').write_text(
            json.dumps({'offline_only': True}, indent=2) + '\n', encoding='utf-8'
        )
        (staging / 'portable/data/network-consent.json').write_text(
            json.dumps({'consent': False, 'consent_version': 1}, indent=2) + '\n', encoding='utf-8'
        )
    shutil.copy2(ROOT / 'dist/CaptionFlowGPUI.exe', staging / 'CaptionFlowGPUI.exe')
    for extra_name in ('CaptionFlowWorker.exe', 'CaptionFlowAudio.exe'):
        for candidate in (ROOT / 'dist' / extra_name, ROOT / 'gpui/target/release' / extra_name):
            if candidate.is_file():
                shutil.copy2(candidate, staging / extra_name)
                break
    # Setup will rebuild absolute configuration paths on the recipient's machine.
    launcher = [
        '@echo off', 'cd /d "%~dp0"',
        'set "CAPTIONFLOW_DATA=%~dp0portable\\data"',
        'if not exist "%CAPTIONFLOW_DATA%" mkdir "%CAPTIONFLOW_DATA%"',
        'start "" "CaptionFlowGPUI.exe"',
        'if errorlevel 1 (echo CaptionFlow could not start. See "%CAPTIONFLOW_DATA%\\CaptionFlow-engine.log" & pause)',
    ]
    (staging / 'Start CaptionFlow.cmd').write_bytes(('\r\n'.join(launcher)+'\r\n').encode('utf-8'))
    if offline_models:
        readme = (
            'CaptionFlow Windows x64 — Offline Portable Edition\n\n'
            'Extract the entire ZIP to a writable folder (for example C:\\Users\\you\\CaptionFlow), then open CaptionFlowGPUI.exe or Start CaptionFlow.cmd. '
            'No installation, administrator rights, Python, CUDA, or internet access are required.\n\n'
            'Everything stays inside this folder (portable\\data): bundled models, settings, logs, and saved transcripts are never written to AppData.\n\n'
            'On first launch, CaptionFlow automatically verifies the bundled models and selects Vulkan GPU mode (falling back to CPU automatically if Vulkan is unavailable). '
            'Once it shows "Ready to listen", click Start listening. Choose Microphone + call audio for a single mixed transcription stream.\n\n'
            'If Windows warns about downloaded files, right-click the ZIP before extracting, open Properties, and check Unblock.\n\n'
            'Third-party licenses are included in the embedded Python, wheels and runtime archives.\n'
        )
    else:
        readme = (
            'CaptionFlow Windows x64 portable\n\n'
            'Extract the entire ZIP before opening CaptionFlowGPUI.exe or Start CaptionFlow.cmd. No installation, administrator rights, Python or CUDA installation is required. '
            'Everything stays inside portable\\data in the extracted folder. A current Vulkan-capable graphics driver is required for GPU mode; choose CPU if Vulkan is unavailable.\n\n'
            'First launch asks whether to participate online. No means no internet access: supply the pinned models offline in portable\\data\\models and CaptionFlow will verify them automatically. '
            'Yes permits downloads, diagnostic metrics and signed update checks. No audio or transcript uploads.\n\n'
            'Click Download / verify models, then Start listening. Choose Microphone + call audio for a single mixed transcription stream. Speaker echo cancellation is enabled; headphones are recommended for the first test. '
            'Keep portable\\data when moving to a new release.\n\n'
            'Installer startup and automated audio tests run on Windows CI. Physical device and driver behavior require testing. Third-party licenses are included in the embedded Python, wheels and runtime archives.\n'
        )
    if not offline_models:
        from release_matrix import verify_tree
        verify_tree(staging, "CaptionFlow-Setup-Light-x64.exe")
    (staging / 'README.txt').write_text(readme, encoding='utf-8')
    lock_path.write_text(json.dumps(lock, indent=2) + '\n')
    (staging / 'dependency-sha256.json').write_text(json.dumps(lock, indent=2))
    output = Path(output).resolve(); output.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(output, 'w', zipfile.ZIP_DEFLATED, compresslevel=3) as bundle:
        for path in sorted(staging.rglob('*')):
            if path.is_file():
                compression = zipfile.ZIP_STORED if path.suffix.lower() in ('.gguf', '.zip') else zipfile.ZIP_DEFLATED
                bundle.write(path, 'CaptionFlow/' + path.relative_to(staging).as_posix(), compress_type=compression)
    print(json.dumps({'artifact':str(output),'sha256':sha256(output),'size':output.stat().st_size}))


if __name__ == '__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output',default=None)
    parser.add_argument('--offline-models',action='store_true')
    args=parser.parse_args()
    output = args.output or str(ROOT / ('dist/CaptionFlow-Windows-x64-Offline.zip' if args.offline_models else 'dist/CaptionFlow-Windows-x64.zip'))
    build(output,args.offline_models)
