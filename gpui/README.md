# CaptionFlow GPUI

GPUI renders live captions, the audience window and History across Windows, macOS and Linux. macOS connects to Swift through a native library. Windows and Linux use a Rust session controller and native capture and inference workers, with compatibility paths for Python. Native audio uses framed PCM and control events use JSON lines. See [live sessions](../docs/live-sessions.md) for replay and acceptance checks.

Run `./script/build_and_run.sh --verify` from the repository root. Build both Mac
installers with `scripts/release-macos.sh`. Windows builds in GitHub Actions.
See [release instructions](../docs/releases.md) for signed component updates,
packaging, signing setup, and acceptance requirements.

Validation: `cargo test --locked`, `cargo fmt --check`, and
`cargo clippy --locked --all-targets -- -D warnings` inside this directory;
`./script/test_native.sh` and the Python suites at the repository root.

Linux packages and Arch/EndeavourOS setup are described in [Linux installation](../docs/linux.md).
