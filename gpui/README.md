# CaptionFlow GPUI

GPUI is the release interface on Windows, macOS and Linux. Mac uses the shared native
capture engine. Windows and Linux default to the Rust session controller.
Light builds can use Python capture or inference independently, or opt into
the legacy Qt controller. Offline uses the bundled native helpers.

Before testing, build the DSP library with `python scripts/build-audio.py`.
Set `CAPTIONFLOW_AUDIO_LIB` to its absolute output path. CI requires a real
library. The pull request checks build the Swift adapter as well as running
SwiftPM tests. In History, choose “Next session · private” to skip journal and
archive writes for one session. Copy stays available until cleared or replaced.

Run `./script/build_and_run.sh --verify` from the repository root. Build both Mac
installers with `scripts/release-macos.sh`. Windows builds in GitHub Actions.
See [release instructions](../docs/releases.md) for signed component updates,
packaging, signing setup, and acceptance requirements.

Validation: `cargo test --locked`, `cargo fmt --check`, and
`cargo clippy --locked --all-targets -- -D warnings` inside this directory;
`./script/test_native.sh` and the Python suites at the repository root.

Linux packages and Arch/EndeavourOS setup are described in [Linux installation](../docs/linux.md).
