# CaptionFlow refactoring and validation

16 December 2026 · Based on `c7e9f2f3aa0fcf07592abb5c8897dbb75a366303` · Version 0.4.10 · Sequence 14

This records the implementation of the [eight-stage plan](refactoring-plan.md). The working tree used for the tests included the changes described here. The test packages are local development builds. No version bump, production deployment, release upload or service migration took place.

## Changes by boundary

| Stage | Implementation | Checks and limits |
|---|---|---|
| 0. Baseline | The native runner resolves the SDK, compiler and actual XCTest bundle together. CI builds the mixer before testing the ABI. A pull request job checks the Rust targets, both Python suites, SwiftPM and the separate Swift GPUI library. | 230 tests passed locally. Hosted workflows have not been dispatched. |
| 1. Protocol | The Rust library owns host events, settings keys, session stamps, worker envelope validation and PCM framing. The host serializes delivery before updating live text and History. Numbered streams require continuity and completion. Legacy streams remain readable. | Swift, Python and Rust exercise shared fixtures. Tests include missing messages, malformed frames, nonfinite audio and stale generations. Native Swift and Qt still own their platform callbacks. |
| 2. Lifecycle | The portable controller separates settings, presentation, setup, launch planning and supervision. Stop closes intake and starts a fixed deadline. The supervisor owns reaping and joining. Swift retains mode-specific deadlines and limits additional reader cleanup to 1.25 seconds after timeout. | The helper exercises early error, silent and blocked workers, missing audio, absent completion, truncated audio and 100 restarts. One Swift run exposed a two-second cleanup delay. All 55 tests passed three times after the fix with the original limit. |
| 3. Text and History | Revision rules protect finals from stale drafts. Bounded live documents have separate alignment, retention, layout and scrolling code. Full Copy remains available in memory. A FIFO handles archive I/O, recovery and deletion. Replacing a selection drops its old reply channel. History offers a private next session. | Tests include eviction, interrupted writes, replay, private sessions and a killed writer with 90 simulated minutes. A separate build of the original History reader loaded a newly written archive and recovered corrected source and translation. Preview bypasses the store. |
| 4. Runtime selection | A shared catalog supplies model and runtime pins to Rust, Python and release tooling. A session freezes settings, chooses capture and recognition independently and checks managed assets. Offline overrides incompatible saved choices. | Fixtures distinguish the two Windows Offline implementations at the same release number. Tests exercise damaged assets, stale preferences and independent fallback. Explicit custom paths remain supported. |
| 5. Processing | Capture adapters, mixer access and diagnostics are separate. The native worker separates model loading and recognition from protocol handling. Live translation failures can leave working targets active while reporting unavailable targets. Dictation remains strict. | Tests exercise bounded work queues, final scheduling, partial coalescing and target failure. Controlled real-model results are recorded below. |
| 6. Rendering | GPUI takes a snapshot before layout. Settings and changing status have separate caches. The controls and document modules are split by responsibility. Local smoke instrumentation measures lock time and the next frame. | The compatibility poll remains active for status and timers. A frame callback is a latency proxy. Physical display timing, input latency and interactive controls still require a human session. |
| 7. Distribution | Update verification, download, staging and install have separate owners. Launch acknowledgement follows engine and window creation. Diagnostic validation and consent handling have shared examples. Builders verify package contents and staging emits a source and checksum inventory. | Local signed update tests cover replacement, tamper rejection and rollback after early exit. Service checks use temporary local data. Release signing, publishing and production telemetry were excluded. |

## Reproducing the local checks

Use the repository's worker and portable environments with Xcode selected and the pinned Rust toolchain installed. The mixer must exist before testing. Run from the repository root on macOS.

```sh
.venv-portable/bin/python scripts/build-audio.py
export CAPTIONFLOW_AUDIO_LIB="$PWD/portable/caption_audio.dylib"
(cd gpui && cargo fmt --check && cargo test --locked && cargo clippy --locked --all-targets -- -D warnings)
./script/test_native.sh
.venv/bin/python -m unittest discover -s scripts
QT_QPA_PLATFORM=offscreen .venv-portable/bin/python -m unittest discover -s tests_portable
```

A clean export of the staged implementation reproduced all four suites using the existing environments and compiler caches. The totals were 59 Rust, 55 Swift, 41 worker and tooling tests, and 75 portable tests. Rustfmt and Clippy passed. Cargo separately reports future incompatibility in upstream dependencies `block` and `proc-macro-error2`. Shell syntax, workflow YAML, changed Python sources and whitespace checks passed.

## Measured worker behavior

[Machine-readable results](refactoring-replays.json) include artifact, fixture, runner, model, server and configuration digests. The baseline was built from the original commit. The candidate was taken from the development-signed arm64 Light app. After the Swift cleanup fix the two candidate worker executables were byte-identical with their signatures removed.

The Apple M4 Pro ran Nemotron on Metal with locally cached assets and fresh worker processes. Each of three French fixtures ran five times per binary, first with source alone and then with English translation through Hy-MT2. Order alternated between binaries. Replaying the journal returned byte-identical results without rerunning inference. Measurements include concurrent build load. The OS page cache was not flushed.

- All 60 replays produced their expected final source caption. All 30 translation runs matched English to the final source revision. These short fixtures each produced one final, so per-run p95 final lag is the lag of that single final.
- Median word error rates stayed at 11.1% for synthetic speech, 7.1% for turns and 42.9% for overlap in both modes. Overlap remains a quality problem. Coverage does not establish translation accuracy.
- Candidate median first text ranged from 0.624 to 0.680 seconds. Median source final lag ranged from 0.041 to 0.072 seconds. English final lag ranged from 0.320 to 0.670 seconds.
- The candidate queued up to 1.2 seconds in the source-only turns runs. Median stop time there rose from 36 to 86 ms. English overlap stop time rose from 74 to 117 ms. No latency improvement or statistical equivalence is inferred. Repeat on idle hardware before setting performance thresholds.

Run the following with local model paths in a worker configuration. Set `BASELINE` and `CANDIDATE` to executable paths, `CONFIG` to a configuration with speech and translation assets, and `RESULTS` to an existing scratch directory. The replay environment needs NumPy, SciPy and the worker dependencies. Install psutil there for process-tree RSS sampling. The soak uses the portable environment with psutil.

```sh
.venv/bin/python scripts/replay_matrix.py --worker "$BASELINE" --worker "$CANDIDATE" \
  --config "$CONFIG" --journal "$RESULTS/replays.sqlite"
.venv/bin/python scripts/replay_matrix.py --worker "$BASELINE" --worker "$CANDIDATE" \
  --config "$CONFIG" --journal "$RESULTS/replays.sqlite" --target English
.venv-portable/bin/python scripts/soak_worker.py --worker "$CANDIDATE" \
  --seconds 3600 --config "$CONFIG" --output "$RESULTS/soak.json"
```

The journal stores aggregate results using the full input signature and repeat number. Use a new journal for independent trials. Checkpoints exclude raw captions, audio and local configuration values.

### Sustained input

A paced 3,600-second source-only run completed in 3,600.14 seconds using the synthetic French fixture, local assets and Metal. It produced 581 nonempty final revisions over 580 complete passes plus the remaining audio. Events were continuous through sequence 17,402 and the worker acknowledged completion. Maximum reported backlog reached 5.0 seconds under concurrent builds and recovered. Sampled process-tree RSS peaked at 459,407,360 bytes. Sampling was every 30 seconds. This test exercises worker intake. It cannot detect physical capture loss.

The soak used the implementation with the new event envelope, PCM path and dispatcher before subsequent module extraction, catalog generation and validation changes. An hour-long qualification of the final binary remains open. The matched replays above covered the final worker code.

## Platform checks

**macOS.** All four development-signed DMGs passed image and Finder layout checks and signature verification after copying the apps to a temporary installation. The Light apps transcribed and translated with cached assets and verified bundled Python. Offline ran bundled Cohere inference with networking denied. Apple silicon ran natively. The x86_64 builds ran through Rosetta. The signed component probe exercised successful installation, retention of the old copy, rejection of modified files, and restoration and relaunch after early exit.

```sh
# Use a local development signing identity and the project's packaging environment.
PACKAGING_PYTHON="$PWD/.venv/bin/python" PYTHON="$PWD/.venv/bin/python" ./scripts/release-macos.sh
.venv/bin/python scripts/check-macos-preview.py dist/macos-release/{arm64,x86_64}/CaptionFlow*.app
.venv/bin/python scripts/check-macos-dmg.py dist/macos-release/CaptionFlow-macOS-arm64.dmg \
  --arch arm64 --cache "$ARM_MODEL_CACHE" --output "$RESULTS/arm64.json"
.venv/bin/python scripts/check-macos-dmg.py dist/macos-release/CaptionFlow-macOS-x86_64.dmg \
  --arch x86_64 --cache "$INTEL_MODEL_CACHE" --output "$RESULTS/x86_64.json"
# The disposable component probe requires access to the matching local signing key.
.venv/bin/python scripts/test-component-update.py
```

A preliminary preview under concurrent load reached no frame with an update. Serial retests passed. The final four isolated launches showed 11–20 updates per app, 47–58 ms p95 event-to-next-frame delay and 6–49 μs p95 live-lock time. Each exited without a History journal or JSONL archive. These samples cover startup.

**Windows.** Cross-compilation from macOS checked all x64 GNU Rust targets and built the native mixer and helper. All 59 Windows Rust tests passed under Wine. Wine lacked the system ICU export used by GPUI, so the isolated test prefix supplied a temporary DLL implementing only `u_strlen`. It was excluded from the repository and installer. The Offline NSIS installer used cross-built debug binaries and pinned distribution assets. A silent install and a second install over the first passed installed-tree checks. This covers same-version replacement only.

The first inference attempt blocked Wine’s local socket. With local sockets available and an IP network restriction on the worker launch, one attempt exceeded 120 seconds. A retry with four OpenMP threads and a 360-second ceiling produced the expected French final using the bundled CPU model. Both parameters changed, so the cause of the delay is unresolved. Running the installed uninstaller removed the app binaries and preserved a sentinel in the user-data directory. These tests do not exercise Windows Firewall, a signed MSVC build or the native desktop.

**Linux.** On emulated x86_64 Ubuntu 24.04, all 59 Rust tests passed with the real mixer. The three focused Linux, GPUI engine and audio Python suites passed 26 tests. These are repeat platform checks and do not increase the 230 local tests. Locked optimized builds supplied the final Linux artifacts.

- Both AppImages launched under Xvfb with software Vulkan, previewed text and acknowledged shutdown with the container network disabled. Light ran in a container without system Python, checked its bundled environment, and exercised the CPU and Vulkan runtime archives. Offline verified that Python was absent and transcribed the French fixture with bundled Cohere on CPU.
- The extracted archive completed offline setup and preview as an unprivileged user on emulated Arch Linux. The workflow's version and checksum substitution used the candidate archive. An unprivileged makepkg build, pacman installation, desktop file check, preview and removal all passed. All 98 installed files were intact. A user-data sentinel survived removal.
- For reproduction on native Linux follow the Linux and Arch workflows. Here the container runtime could not directly execute AppImage headers. QEMU launched the pinned AppImage tool and the resulting images. The Light build staged on a Linux filesystem because the Python archive has case-sensitive names. Arch's package download syscall filter was incompatible with emulation and was disabled only inside the disposable build image. No host configuration changes were needed.

## Release boundaries

The [evidence file](refactoring-replays.json) includes the staged Git tree before adding this plan and validation documentation, plus SHA-256 digests of the local test artifacts. Keep that record separate from publication manifests. The local packages include development signatures or cross-compiled binaries. Use the existing same-commit release workflows to generate release artifacts and a fresh inventory.

Remaining acceptance work includes native Windows installer and firewall tests for both editions, a physical Intel Mac, real Linux audio and GPU devices, and interactive microphone, screen capture, dictation insertion, file EOF, keyboard, multi-window and update flows. Wine and software rendering do not establish native driver or permission behavior. The plan also calls for the full host and provider matrix, sustained input-to-display latency and a final-build hour-long soak. Keep existing rollback paths, legacy adapters and the compatibility poll until that evidence is available.
