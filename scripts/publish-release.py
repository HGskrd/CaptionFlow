#!/usr/bin/env python3
"""Publish one complete platform release after packaging and verification.

Run without --publish to check the release matrix and generate SHA256SUMS.txt.
The light and offline editions must all be built from this checkout.
"""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess

ROOT=Path(__file__).resolve().parents[1]
REPO='HGskrd/CaptionFlow'
RELEASE_ASSETS = (
    'CaptionFlow-Setup-Light-x64.exe',
    'CaptionFlow-Setup-Cohere-Offline-x64.exe',
    'CaptionFlow-macOS-arm64.dmg',
    'CaptionFlow-macOS-arm64-Offline.dmg',
    'CaptionFlow-macOS-x86_64.dmg',
    'CaptionFlow-macOS-x86_64-Offline.dmg',
    'CaptionFlow-Linux-x86_64.AppImage',
    'CaptionFlow-Linux-x86_64-Offline.AppImage',
    'CaptionFlow-Linux-x86_64.tar.gz',
    'PKGBUILD',
)


def asset_names(names, version):
    pattern = rf'captionflow-bin-{re.escape(version)}-[0-9]+(?:\.[0-9]+)?-x86_64\.pkg\.tar\.zst'
    packages = [name for name in names if re.fullmatch(pattern, name)]
    if len(packages) != 1:
        raise ValueError(f'Expected exactly one Arch pacman package for CaptionFlow {version}')
    return (*RELEASE_ASSETS, packages[0])


def validate(directory, notes, version):
    assets = [directory / name for name in asset_names((path.name for path in directory.iterdir()), version)]
    missing = [path.name for path in assets if not path.is_file() or path.stat().st_size == 0]
    if missing:
        raise ValueError('Missing or empty release assets: ' + ', '.join(missing))
    notes_text = re.sub(r'\[([^\]\n]+)\]\(https?://[^\s)]+\)', r'\1', notes)
    if len(notes_text.split()) > 100 or len(notes_text) > 1000:
        raise ValueError('Release notes must stay under 100 words and 1,000 characters')
    if subprocess.check_output(['git','status','--porcelain'],cwd=ROOT,text=True).strip():
        raise ValueError('Commit all release changes before publishing')
    digests = {}
    for path in assets:
        with path.open('rb') as stream:
            digests[path.name] = hashlib.file_digest(stream, 'sha256').hexdigest()
    archive_digest = digests['CaptionFlow-Linux-x86_64.tar.gz']
    recipe = (directory / 'PKGBUILD').read_text().splitlines()
    if f'pkgver={version}' not in recipe or f"sha256sums=('{archive_digest}')" not in recipe:
        raise ValueError('PKGBUILD must pin the matching release version and portable archive checksum')
    checksums = directory / 'SHA256SUMS.txt'
    checksums.write_text(''.join(f'{digest}  {name}\n' for name, digest in digests.items()))
    return assets + [checksums]


def verify_uploaded_assets(checksums, assets, version):
    expected = {}
    for line in checksums.read_text().splitlines():
        digest, name = line.split(maxsplit=1)
        expected[name] = 'sha256:' + digest
    if set(expected) != set(asset_names(expected, version)):
        raise ValueError('Checksums must cover every release package')
    expected[checksums.name] = 'sha256:' + hashlib.sha256(checksums.read_bytes()).hexdigest()
    uploaded = {item['name']: item['digest'] for item in assets if item['state'] == 'uploaded'}
    if uploaded != expected or len(assets) != len(expected):
        raise ValueError('Draft asset names or digests failed verification')


if __name__ == '__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory',type=Path)
    parser.add_argument('--notes',type=Path)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument('--publish',action='store_true')
    modes.add_argument('--verify-uploaded',type=Path,help='Verify GitHub asset JSON against SHA256SUMS.txt')
    args=parser.parse_args()
    version=json.loads((ROOT/'Sources/CaptionFlow/Resources/worker/release.json').read_text())['version']
    if args.verify_uploaded:
        verify_uploaded_assets(args.directory/'SHA256SUMS.txt', json.loads(args.verify_uploaded.read_text())['assets'], version)
        print('Complete draft asset set verified')
        raise SystemExit(0)
    if args.notes is None:
        parser.error('--notes is required for release preflight')
    tag='v'+version
    assets=validate(args.directory.resolve(),args.notes.read_text(),version)
    print(f'{tag}: '+', '.join(path.name for path in assets))
    if args.publish:
        head=subprocess.check_output(['git','rev-parse','HEAD'],cwd=ROOT,text=True).strip()
        existing=subprocess.run(['gh','release','view',tag,'--repo',REPO,'--json','isDraft'],capture_output=True,text=True)
        if existing.returncode==0:
            raise SystemExit('Release already exists; edit its notes explicitly rather than replacing published downloads')
        subprocess.run(['gh','release','create',tag,'--repo',REPO,'--target',head,'--title',f'CaptionFlow {version}',
                        '--notes-file',str(args.notes.resolve()),'--draft',*[str(path) for path in assets]],check=True)
        # A failed upload leaves a draft. A partial release never becomes latest.
        release=json.loads(subprocess.check_output(['gh','release','view',tag,'--repo',REPO,'--json','assets'],text=True))
        verify_uploaded_assets(assets[-1], release['assets'], version)
        subprocess.run(['gh','release','edit',tag,'--repo',REPO,'--draft=false','--latest'],check=True)
