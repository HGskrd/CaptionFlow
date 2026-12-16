# CaptionFlow refactoring plan

16 December 2026 · Original design and baseline · `codex/release-editions` at `c7e9f2f` · 0.4.10, update sequence 14

> This document records the pre-refactor analysis. See [implementation and validation](refactoring-validation.md) for what changed, measured results, remaining checks and current commands. The line references and 197-test baseline below describe the original checkout.

**First protect the path from an accepted audio frame to a saved caption.** Today each host coordinates its own processes, delivery and shutdown. Several paths interpret the same event differently. Establish replayable contracts, then give one owner responsibility for ending each session. This lets us change inference engines, history storage and rendering independently.

Keep the existing GPUI application, helper processes, Swift system integration, Python backends and C mixer through the migration. Preserve installed paths, edition boundaries, worker compatibility and existing user data. No model upgrade, new edition, service deployment or UI redesign is required.

## Scope and evidence

Inventory covered 230 tracked files including source, tests, build inputs, workflows, packaging, licenses, fixtures and documentation. Roughly 28,900 lines are first-party Rust, Swift, Python, C/headers, shell, PowerShell, NSIS and workflow YAML including tests. Vendor implementations, lockfiles, generated evidence and binary media were treated as dependencies or test inputs. Findings below come from tracing source and running local suites. Potential stalls and failure paths identified by inspection still need reproducible tests.

| Area | How it works at this revision | Boundary worth keeping |
|---|---|---|
| GPUI | `gpui/src/main.rs`, `controls.rs`, `focus.rs`, `canvas.rs`, `history_view.rs` consume JSON snapshots, send commands and read global documents | GPUI owns focus, window state, scroll, text measurement, animation and clipboard |
| Mac | `scripts/build-app.sh` compiles selected Swift files plus `gpui/native` into a dylib. `engine.rs` calls its C ABI. `AppState` and `WorkerBridge` coordinate capture, files and workers. Dictation has its own recording and insertion path | Main-actor confinement, asynchronous panel commands, callback string lifetime, permissions and target validation stay in Swift |
| Windows and Linux | `engine.rs:98` selects Rust PortableEngine by default. Eligible Light installs can explicitly select the Qt bridge. Native orchestration can independently fall back to Python audio or inference | Keep controller, capture helper and inference selection independent. Correct the outdated default in `gpui/README.md` |
| Audio | Swift capture or `gpui/src/audio/main.rs` or `portable/audio_capture.py` feeds the shared CaptionAudio mixer where applicable | Preserve serialized C instance access, monotonic timestamps, 16 kHz mono float, 10 ms pulls and one mixed timeline. Keep SpeexDSP vendored |
| Workers | Rust handles Cohere and NeMo with optional translation and speaker work. Python under `Sources/CaptionFlow/Resources/worker` also supports MLX, snapshot and streaming models. The host resolves capabilities before launch | Preserve process isolation, binary and JSON audio transports, backend-specific streaming and memory management |
| Local data | Rust owns bounded live documents and full History. Swift preferences, portable configuration, model caches, offline markers and consent have separate lifetimes | Preserve edition-specific roots, Windows portable versus installed paths and explicit data overrides |
| Tooling and distribution | SwiftPM also builds the SwiftUI app. Qt supplies legacy behavior and benchmarks. Scripts, NSIS, AppImage, Arch packaging and Actions assemble and validate releases | A passing SwiftPM build does not compile the GPUI dylib. A passing Qt test does not exercise the default Rust controller |
| Network | `CommunitySupport.swift`, `portable/feedback.py`, Rust updater and `service/server.py` implement different parts of optional networking | Keep model acquisition, feedback and signed updates independently authorized. Keep legacy v1 and GPUI v2 feeds compatible |

### Resolve parallel work before moving files

Use this checkout as the source baseline. Record the exact source SHA and digest per installed artifact before calling any implementation deployed. The following comparisons use local commits only.

- `codex/hy-mt3` at `9da9410` and `codex/windows-offline-release` at `3289381` each diverge by 38 baseline commits and three branch commits. The baseline already contains notice dismissal and bounded final-translation deferral. Extract missing tests or model compatibility requirements selectively. The earlier Windows translation bundle differs from today's transcription-only Offline contract.
- `codex/nano-speech-engine` at `b61108a` documents a Windows Offline build from `323fac3`. This checkout loads a transcribe runtime in `worker/cohere.rs`. Capture both as fixtures until the Windows artifact is reconciled. A shared version string cannot identify the implementation.
- `codex/session-reliability` at `4cb4cca` includes journals, private sessions, cue editing/export, recovery, audience display and translation degradation. Review its tests and storage format before designing replacements. Preserve private-session zero-write behavior if adopted.
- `codex/rust-engines` at `91218bc` adds a standalone inference library, worker adapters and another edition. It and session-reliability touch 19 common paths, including both worker dispatch and portable orchestration. Review committed changes separately from ongoing worktree edits. Integrate their behavior behind the contracts below before broad renames. Keep engine selection and edition expansion separate decisions.

## Highest-risk findings and first tests

| Priority | Evidence and consequence | Reproduction or acceptance test |
|---|---|---|
| P0 | `portable_engine.rs:1535–1798` spawns the worker and reader threads before several early returns. Startup errors, timeout and failed capture launch can bypass kill, wait and join. Clearing PID fields alone cannot confirm exit | Fake worker emits error then stays alive, never becomes ready, or becomes ready with missing audio helper. Verify every child is reaped, readers exit, History ends once and restart succeeds |
| P0 | Stop at `portable_engine.rs:1131` cancels capture, but blocking writes precede the five-second drain clock. Broken writes break the loop and the final wait discards worker exit status. A silent nonzero exit can look successful | Worker stops reading after ready, exits mid-frame or crashes after the last source event. Assert timely Stop, retained text, explicit outcome and no false Finished |
| P0 | Rust `worker/translate.rs:746–779` can return an error with nine completed jobs. `worker/main.rs:548` propagates it through speech publication. Python also reports translation errors. Optional work can interrupt captions | Stall one target during a burst. Characterize current failure first. As a separately reviewed behavior change, keep source live, indicate missing translations and preserve strict dictation completion |
| P1 | `engine.rs:1–8`, the legacy reader and portable worker reader decode events independently. `document.rs:212` and `history.rs:72` use different finality rules. A same-revision draft after a final can replace live text but be rejected in History | Replay final A, same-revision draft B, higher revision C, late translation and duplicate End. Assert accepted revisions, visible text, copied text and reopened history separately |
| P1 | `history.rs:230–294` materializes the full transcript and syncs it at finish. Open and delete run through the history mutex. A crash before finish can lose the session. Portable Begin stores epoch seconds as a string while Swift supplies a localized date. History displays that string directly | Delay disk operations, simulate full disk, restart mid-session, reopen old files, delete while loading and compare date rendering. Keep unsaved text copyable |
| P1 | `main.rs:189` polls every 33 ms. While running, `portable_engine.rs:1463` builds settings and rechecks files via `snapshot:566` and `config_is_current:208`. `canvas.rs:222–340` holds LIVE through layout and measurement | Count configuration reads and snapshot builds during idle speech. Measure lock hold and event-to-paint time across resize and multi-lane replay. Establish cost before choosing optimizations |
| P1 | Runtime versions and hashes are repeated in Rust, Python and `scripts/offline_assets.py`. The app and worker compile the same Rust module via a path include. Availability, model identity and network permission are mixed across hosts | Compare normalized catalogs, install layouts, selected provider and permitted operations for every platform and edition. Test missing and corrupt files with networking denied |
| P2 | `updater.rs:694–766` restores on immediate swap or spawn failure and writes installed.json. No corresponding acknowledgement reader was found in the tracked app | Test a replacement which spawns then exits before initialization. Define successful launch and backup retention before adding cleanup |

## Migration sequence

Each step has a reviewable exit condition. Land test evidence before behavior changes. Keep mechanical moves separate from rewrites of the same functions. Steps 4 and 5 can proceed independently after step 1 if their shared contracts are stable.

### 0. Restore a trustworthy baseline

1. Make `script/test_native.sh` select a matching compiler, SDK and XCTest runner, discover the actual test bundle and fail on zero tests. Build the mixer before both portable and Rust tests. Require the FFI test to exercise a real library in CI.
2. Restore rustfmt and strict Clippy with the pinned toolchain in a mechanical change coordinated with active branches. Keep the documented xattr patch isolated. Add a fast pull-request job for all three binaries, worker tests and portable tests, plus a Mac job that compiles the release Swift source list.
3. Record per-package source, edition, platform, provider, model revisions and checksums. Capture sanitized event traces and timing baselines using the checked-in French fixtures and the existing benchmark runner. Use temporary data roots and synthetic text.

**Exit** — A clean checkout reproduces test counts, reports skipped prerequisites and can replay a fake session without models, credentials or hardware.

### 1. Introduce a typed protocol without changing the wire

Create `gpui/src/lib.rs` with small `protocol` and `catalog` modules shared by the existing binaries. Avoid a workspace split initially. Separate UI commands and snapshots from worker configuration, PCM framing, worker messages and session events. Keep flexible model-specific payloads at the adapter boundary.

- Decode each incoming event once. Convert host-specific envelopes into one ordered event stream. Attach a host-generated session generation, monotonic arrival index and origin (live, preview or dictation). Keep legacy peers unaware of these internal fields.
- Preserve configure-first JSON lines, native zero-byte tag plus little-endian u32 byte length and f32 PCM, Python base64 audio and JSON Stop. Test fragmented frames, malformed lengths, EOF, invalid required fields and unknown optional fields. Report sanitized failures without logging raw captions.
- Record fixtures for Begin, Ready, speech activity, source, speaker, translation, error and End across Swift, Rust and Python. Preview must never archive. Keep commands and callbacks on their current threads during this step.

**Exit** — Existing producers pass the same fixture suite. The old and new decoders produce equivalent observable results on valid sessions. Keep the old adapter selectable until parity is established.

### 2. Make shutdown deterministic

Split `portable_engine.rs` in place into settings, presentation, setup, session transitions and child supervision. Give the supervisor exclusive ownership of child handles, pipes, join handles and cancellation. A pure transition function returns effects. Execute I/O outside state locks. Use the same transition tests against Swift's existing UUID guards.

| State or event | Required behavior |
|---|---|
| Idle → preparing or loading | Validate a frozen configuration. Give the attempt a unique generation. Setup alone never creates History |
| Ready → capturing | Start exactly one capture source for the selected mode. Report Listening on first frame. Ignore late Ready after cancellation |
| Stop or EOF → draining | Close intake, account for accepted frames, send Stop once, consume final events. Start the deadline at the request and interrupt blocked I/O on expiry |
| Error, timeout or quit | Record the cause, close pipes, terminate remaining children and descendants, reap and join. Reject stale callbacks. Emit one terminal outcome after accepted events |
| Finishing → idle | Publish retained text and persistence status. Permit restart only after resource ownership has been released |

Preserve separate policies for Mac manual Stop (3 s), file EOF (60 s), dictation (at least 60 s and scaled by duration) and portable drain (5 s). Test the portable 180 s startup deadline with a fake clock. Test cancellation during setup, before Ready, during capture, during drain and on update restart. Reuse the fake helper pattern in `portable_engine.rs:2110` and add a Windows-native fixture.

**Exit** — 100 scripted start/stop cycles leave no helper processes or cross-session captions. Every injected failure has one recorded outcome. No UI thread waits on a pipe or process join.

### 3. Separate caption correctness, presentation and storage

Introduce a session-owned reducer keyed by generation, caption ID and source or target language. Make equal-revision finals dominate drafts, reject older revisions and explicitly associate translations with source revisions. Test genuine higher-revision corrections before changing what is accepted. Keep the last complete translation visible while a replacement is pending. Mark stale text separately from accepted text. Preserve first-seen ordering, stable token identity, late speaker labels and Unicode punctuation.

Derive three outputs from accepted events.

- A bounded live projection retains the existing 200 utterance and 10,000 token limits per document. Silence clearing and scroll position affect display only. Split token alignment, retention, layout caching and linked scrolling out of `document.rs`.
- A full transcript projection drives Copy and History independently of live eviction. Cover 201 utterances, delayed target output, preview after Stop and copy after restart. Compare Swift progressive rendering and Python caption display only where those paths share behavior.
- A background store owns disk reads, saves and deletes. Return results tagged by session and request ID so a delayed load cannot replace a newer selection. Keep the two-record JSONL reader, restrictive file creation, temporary files, sync, rename and in-memory save fallback. Parse historical date strings defensively and format new timestamps at display time.

Adopt recovery from the reliability branch only after testing interrupted writes, duplicate replay, locked journals, save failure, explicit deletion and private mode. For additive cue data, retain readable summary and flattened text, version the extra data and verify an old reader against new files. Never fabricate cue times from legacy text. Avoid bulk rewrites on launch.

**Exit** — Live, Copy and reopened History match the expected projection for every trace. Slow storage does not stall capture. A previous build can still read the compatibility fixtures.

### 4. Consolidate capabilities and asset resolution

Define one checked-in catalog for stable model IDs, aliases, languages, pinned revisions, filenames, hashes, runtime variants, licenses and supported platform combinations. Start with Cohere Nano across the four offline targets. Generate or validate native constants and packaging inputs at build time. Keep `release.json` authoritative for release version and sequence.

Resolve three independent inputs before spawning anything. The edition defines allowed operations, user choices define requested features and consent, and a verified local inventory defines available runtimes. Return an explicit execution plan with provider, capture transport, translation implementation, asset paths, fallback reason and allowed network operations. Revalidate at Start and after setup, import or settings changes. Preserve existing config filenames and cache hits.

Test Light with verified local files, missing files, consent revoked during setup, explicit GPU failure and automatic CPU fallback. Test Offline with stale Light preferences, no Python, no local cache, blocked network and no translation, telemetry or update requests. Verify Windows installed and portable roots, Linux XDG and Mac bundle identities. Show an actionable error if a required native provider is missing.

**Exit** — Compare old and new decisions in read-only mode first. Require an explained difference for every mismatch. Package inventories and pinned checksums agree across the app, worker and builders.

### 5. Isolate real-time processing and backend failures

- Keep `native/CaptionAudio` as the DSP boundary. Separate Windows WASAPI and Linux capture adapters from output pacing, diagnostics and the Rust ABI wrapper. Exercise missing devices, silence, clock drift, overlapping speech, non-finite samples and helper exit. Preserve the 10 ms mixer versus 100 ms portable transport distinction.
- Extract model loading, streaming recognition, periodic snapshot recognition, speaker tracking and translation scheduling from worker startup. Keep unsafe library calls and lifetimes in backend modules. Accept future Rust inference through the same provider tests. Do not require a replacement engine to ship this refactor.
- Run common scheduling traces through Rust and Python. Preserve the 25 s live audio bound, dictation backpressure, partial coalescing, eight waiting translation jobs and one-second deferral bound for a final at the queue head under speech backlog. That bound excludes inference time.
- Review graceful translation degradation as a product change. Test one failed target, all targets unavailable, lagging diarization and an overloaded queue. Never claim a missing translation was delivered. Dictation must verify the requested text is complete and the intended field is still valid before insertion.

**Exit** — Synthetic replay preserves final source output and ordering under translation failure. Real-model runs compare quality, latency and memory against the same model, hardware and settings. Retain the prior provider until those comparisons pass.

### 6. Remove avoidable work from GPUI

Cache capability and settings snapshots separately from changing status. Notify GPUI on version changes and schedule timers for elapsed seconds, silence clearing, motion and transient notices. Keep the existing poll path available during comparison. Pass immutable lane snapshots to the canvas, then release locks before measuring text. Avoid copying the entire history per frame. Keep scroll anchors keyed by utterance across eviction, resize and revision.

Move shared validation into typed settings and leave platform dialogs in their adapters. Split controls by feature, retain keyboard focus and test menu shortcuts, fullscreen, Back to live, preview, multi-target layouts, file EOF and dictation cancellation. Exercise the actual GPUI release app on each platform.

**Exit** — Instrumentation shows no repeated configuration reads on unchanged ticks and no layout under the shared live lock. Compare frame times and input responsiveness under sustained updates. Remove polling only after timers and shutdown still work.

### 7. Protect updates, diagnostics and packaging

Separate manifest decoding and verification, download, staging, swap and launch acknowledgement in `updater.rs`. Keep the helper's independent verification, consent checks, platform and sequence checks, Windows uninstaller preservation and rollback. Test stale feeds, interrupted swaps, bad signatures, extra files, failed launch and backup preservation with disposable installs. Never remove the last recoverable copy based on process creation alone.

Use shared, sanitized report fixtures for Swift and Python clients and the SQLite service. Extend existing enrollment, deduplication and deletion tests with unknown fields, nested private data, revocation during transfer and the 30-day expiry boundary. Keep enrollment and reporting independent of local transcription. Exercise service behavior with a temporary database and loopback only.

Validate expected artifact names, architecture, minimum OS, edition markers, helper inventory and licenses from one release matrix. Preserve same-commit checks in `.github/workflows/stage-release.yml`. Run existing installer, DMG, AppImage, Arch archive, pacman and component-update checks on the final candidate. Keep signing and publishing outside ordinary test jobs.

**Exit** — A clean install, upgrade, rollback and network-denied Offline transcription pass on the relevant targets. Keep the SwiftUI app, Qt host, Python worker and benchmark tooling until a caller inventory and replacement tests independently justify retiring each one.

## Verification and rollout

**Local baseline on this Mac** — 197 passing tests with the prerequisites below. The documented native runner and two Rust quality checks still need repair. No live microphone, installed release, real inference, signing, production service, Windows or Linux acceptance was exercised in this review.

| Check | Result |
|---|---|
| Rust 1.98.0, `cargo test --locked` inside gpui | 43 passed across audio, app and worker. Reran with CAPTIONFLOW_AUDIO_LIB explicitly set because the mixer test can return early |
| `.venv/bin/python -m unittest discover -s scripts` | 31 passed |
| `.venv-portable/bin/python -m unittest discover -s tests_portable` with offscreen Qt | 71 passed after running `.venv-portable/bin/python scripts/build-audio.py`. Without the library seven tests errored |
| `./script/test_native.sh` | Default Command Line Tools SDK plus Xcode XCTest failed importing XCUIAutomation. Overriding DEVELOPER_DIR alone also failed because of the hardcoded Swift executable path |
| Matched Xcode SDK and compiler, direct XCTest | 52 passed using the commands below |
| `cargo fmt --check` and `cargo clippy --locked --all-targets -- -D warnings` | Both failed before code changes. Clippy reported 21 findings across three binaries, including complex callback types, argument count and collapsible conditionals |

Reproduce the successful native run on the reviewed Mac with a disposable build directory.

```sh
export DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer
export SDKROOT="$(xcrun --show-sdk-path)"
scratch="$(mktemp -d)"
swift build --build-tests --disable-sandbox --scratch-path "$scratch"
xcrun xctest "$scratch/debug/CaptionFlowTests.xctest"
```

**Measurement protocol** — Use `docs/fixtures/fr-synthetic`, `fr-call-turns` and `fr-call-overlap` for controlled replay. Record commit, provider, runtime, device, model hashes, target count and cold or warm cache. Compare at least five matched runs per scenario and a 60-minute soak. Track first source, final source and target lag, missing finals, peak queue depth, stop time, resident memory, dropped audio and p95 event-to-paint time. Use the existing resumable benchmark database. Keep raw text and audio out of uploaded diagnostics. Establish tolerances from baseline variation before evaluating a candidate.

**Rollout rule** — Switch one boundary at a time. Compare pure decisions or replay recorded inputs side by side. Only one implementation may control capture, write History, insert text, download assets or swap an installation. Revert the affected adapter if final captions disappear, shutdown misses its deadline, a private session writes data, Offline attempts networking or an old transcript becomes unreadable. Preserve user files and model caches on rollback.

**First implementation slice** — Repair test discovery and DSP setup, add a fake worker that fails after launch and a second that stops reading, then make both tests pass through a single cleanup path. Leave settings, packaging, model choices and the on-disk format unchanged. This slice proves the highest-risk lifecycle fix before broader module moves.
