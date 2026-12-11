# Releases

Use one `vX.Y.Z` release with both editions for every platform. Keep notes under 100 words, covering changes and installation requirements. Store test details in this repository.

| Platform | Light | Offline |
| --- | --- | --- |
| Windows x64 | `CaptionFlow-Setup-Light-x64.exe` | `CaptionFlow-Setup-Cohere-Offline-x64.exe` |
| macOS Apple Silicon | `CaptionFlow-macOS-arm64.dmg` | `CaptionFlow-macOS-arm64-Offline.dmg` |
| macOS Intel | `CaptionFlow-macOS-x86_64.dmg` | `CaptionFlow-macOS-x86_64-Offline.dmg` |
| Linux x86_64 AppImage | `CaptionFlow-Linux-x86_64.AppImage` | `CaptionFlow-Linux-x86_64-Offline.AppImage` |
| Arch/EndeavourOS portable archive | `CaptionFlow-Linux-x86_64.tar.gz` | |
| Arch/EndeavourOS pacman | `captionflow-bin-VERSION-PKGREL-x86_64.pkg.tar.zst` and `PKGBUILD` | |

Light installs the app and its code dependencies. It fetches model weights when first needed and retains the standard model, translation, and update options for each platform. Offline bundles the pinned Cohere Transcribe 2 Nano model and its native runtime for transcription in 14 languages. It opens without a Python installation, model download, or network setup. Offline has no translation, telemetry, or in-app updates and keeps its settings and history separate from Light. Linux AppImages require a compatible x86_64 desktop and host graphics support.

`Sources/CaptionFlow/Resources/worker/release.json` is the version and increasing update sequence shared by the clients and packaging. The Rust package version must match. GPUI is the release frontend on all platforms. `script/build_and_run.sh` builds and launches a development Mac app; `script/test_native.sh` runs the native suite.

## Packaging

1. Commit the candidate and dispatch **Windows installer** and **Linux Arch preview** on that exact commit. The standard Windows run outputs both verified installers, including a clean install and transcription with outbound networking blocked for Offline. Linux tests both AppImages in desktop containers with networking disabled, verifies the portable archive, and builds and tests the pacman package from that archive in the same run. Leave the Windows `cohere_offline` input unchecked for release runs.
2. On the same commit, run `PACKAGING_PYTHON=.venv/bin/python PYTHON=.venv/bin/python ./scripts/release-macos.sh`. Packaging Python needs Pillow and dmgbuild. The build uses Rust 1.98.0, both Mac Rust targets, Xcode Swift tools, the existing CaptionFlow signing identity, and Rosetta on Apple Silicon. It creates four DMGs in `dist/macos-release` and verifies both Offline packages after copying them out of their DMGs. It checks signatures and performs native transcription with networking blocked and a fresh home. Verify the Light DMGs with `scripts/check-macos-dmg.py IMAGE --arch ARCH --cache TEST_MODEL_CACHE --output EVIDENCE.json`.
3. Create a draft for `vX.Y.Z` targeting the full candidate SHA and upload the four Mac DMGs. Run **Stage verified release assets** on the same commit with the successful Windows and Linux run IDs. It collects the tested assets, publishes the standalone model-on-demand Windows installer under the Light filename, and verifies the exact asset set and uploaded SHA-256 digests. Publish the draft after inspecting the verification result.
4. For a fully local staging path, copy the packages and generated `PKGBUILD` to one directory under the names above. Use `CaptionFlow-Setup-All-in-One.exe` from the verified Windows run as the source for `CaptionFlow-Setup-Light-x64.exe`. Run `.venv/bin/python scripts/publish-release.py DIRECTORY --notes docs/releases/vX.Y.Z.md` to validate and generate `SHA256SUMS.txt`. Add `--publish` after the install checks pass.

## Component updates

For Light, run `scripts/package-update.py --root INSTALLED_TREE --platform PLATFORM --output dist/updates` for `windows-x86_64`, `macos-aarch64` and `macos-x86_64`. Use a Python environment with cryptography. The default private key is `~/.config/captionflow/release-signing.key`, which stays outside Git and off the server.

The packager produces deterministic app, worker, Python and native-runtime archives. On Mac, `DEVELOPER_DIR=/Library/Developer/CommandLineTools .venv/bin/python scripts/test-component-update.py` checks unchanged-runtime reuse, signed installation/relaunch, and tamper rejection with disposable fixtures. It signs the complete target file inventory, sizes, hashes, modes, platform, increasing sequence and expiration. The app compares those files with its installation, downloads only changed components, stages a new verified installation, stops capture and swaps the installation using a separate helper. Model caches and preferences remain outside the install tree. Captions already on screen survive Stop; unfinished inference is cancelled after a bounded drain.

Upload the ZIP files to `/var/lib/captionflow/releases` on `hetzner`, owned by `captionflow`. Upload `gpui-PLATFORM.json` last using an atomic rename. The service exposes these separately at `https://h.gskrd.me/apps/captionflow/v2/releases/PLATFORM`; legacy v1 updates remain separate. Verify HTTPS manifests and an actual component download after deployment. Component archives stay out of GitHub's user-facing download list.

The Cloudflare tunnel carries HTTP traffic; the `hetzner` SSH alias connects directly to the origin. SSH is rate limited, so reuse a connection with `ControlMaster=auto`, `ControlPersist=600` and `ControlPath=/tmp/captionflow-updates-%C` for SSH, SCP and rsync. Production HTTP checks must send the app's `User-Agent: CaptionFlow-Updater`; Cloudflare can reject the default Python user agent even while app requests succeed.

## Optional Mac distribution signing

For a Developer ID build, set `CAPTIONFLOW_SIGNING_IDENTITY` to the Developer ID Application identity and `CAPTIONFLOW_NOTARY_PROFILE` to an existing notarytool Keychain profile before running the Mac release script. This enables hardened runtime signing and timestamping, submits both editions for notarization and validates the stapled DMGs before checksums are generated. The submission sends distribution packages to Apple. Use only for an authorized release. Verify both bundled Python and native inference on clean machines. Local development signatures are unsuitable for public distribution.

## Windows publisher signing

The workflow supports [Microsoft Artifact Signing](https://github.com/Azure/artifact-signing-action) using GitHub OIDC. No signing account is configured yet. The Ed25519 update signature authenticates updates; Windows also needs a trusted publisher signature for its publisher display.

1. Create an Azure Artifact Signing account, complete identity validation, and create a **Public Trust** certificate profile. See [Microsoft's setup guide](https://learn.microsoft.com/en-us/azure/artifact-signing/quickstart).
2. Create an Entra application and a federated credential for this repository's release branch. Grant **Artifact Signing Certificate Profile Signer** on the certificate profile. Use the GitHub OIDC issuer `https://token.actions.githubusercontent.com` and audience `api://AzureADTokenExchange`; configure the subject for each branch allowed to sign.
3. Configure repository variables `AZURE_CLIENT_ID`, `AZURE_TENANT_ID`, `AZURE_SUBSCRIPTION_ID`, `WINDOWS_SIGNING_ENDPOINT`, `WINDOWS_SIGNING_ACCOUNT`, and `WINDOWS_SIGNING_PROFILE`. Set `WINDOWS_SIGNING_ENABLED=true` only after these work.
4. Rebuild. The GPUI executable is signed before packaging; the installer is signed before installation tests. The workflow requires valid Authenticode signatures and RFC 3161 timestamps and fails if enabled signing fails.

Signing does not guarantee an immediate SmartScreen reputation pass. [Microsoft's reputation guidance](https://learn.microsoft.com/en-us/windows/apps/package-and-deploy/smartscreen-reputation) explains why new signed apps may still prompt. A self-signed Windows certificate would not resolve this warning.

Speaker detection is optional. With Nemotron selected, enable the pinned ~107 MB Nemotron-3-Diarization companion or choose a compatible local Sortformer GGUF. It runs as a separate session-long stream; confident speaker labels color the corresponding source and translation rows consistently. Ambiguous overlapping turns stay neutral. A lagging or unavailable sidecar leaves captions running. The model downloads only during an authorized setup; other engines keep their normal caption colors.

Translation choices follow the [Hy-MT2 language list](https://huggingface.co/tencent/Hy-MT2-1.8B#supported-languages); the Mac inspector also accepts a custom language name. Translation accuracy and latency depend on the selected model and hardware. Each additional target needs inference work.

## Linux preview

Linux x86_64 uses GPUI with X11/Wayland and the shared portable engine. Run the
**Linux Arch preview** workflow on the candidate branch. It builds/tests on Arch,
packages the GPUI executable, audio DSP and Python wheels, installs the extracted
archive offline as an unprivileged user, and checks preview and shutdown under
Xvfb with software Vulkan. The separate Ubuntu 24.04 job builds the two
AppImages for the release. Label Linux as a preview until physical microphone,
monitor capture and hardware Vulkan are checked.
Linux component updates are disabled; install new archives manually.

The portable archive supports user-local installation on Arch and EndeavourOS.
The pacman package is built in the same Linux workflow after archive validation.
It generates a `PKGBUILD` with the candidate version and archive checksum, and
resets `pkgrel` to 1 when the upstream version changes. Both formats are Light.
Offline is delivered as an AppImage.

## Smaller Mac runtime profile

`bundle-python.py` resolves the pinned upstream dependencies, then specializes
its private redistribution copy with `slim-macos-runtime.py`. On ARM, the pinned
Whisper transcription module imports word alignment only when word timestamps
are requested; CaptionFlow always sets `word_timestamps=False`. PyTorch checkpoint
conversion and Numba/LLVM alignment dependencies are omitted from the shipped
runtime. Whisper inference, all MLX Audio speech backends, MLX translation,
tokenizers, certificates and licenses remain. An upstream-source SHA-256 guard
stops packaging if the Whisper patch needs review.

Development tests, headers, static libraries and generated bytecode are removed.
The runtime stamp includes the slimming profile's hash; cache hits also remove
bytecode created by validation. Disk images use LZMA (`ULMO`), supported by the
app's macOS minimum versions. The embedded `.captionflow-runtime-profile.json`
records the removed distributions and runtime sizes. Validate with
`scripts/test_runtime_slimming.py`, the real offline speech/translation checks,
`check-macos-dmg.py` and the signed component-update acceptance test.

The Windows packaging workflow still tests the web bootstrapper and portable ZIP
for compatibility. The public matrix uses the verified standalone Light
installer and the separate Cohere Offline installer.
