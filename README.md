# CaptionFlow

Private live captions and translation, with a GPUI interface.

**[Windows normal](https://github.com/HGskrd/CaptionFlow/releases/latest/download/CaptionFlow-Setup.exe)** · **[Windows all-in-one](https://github.com/HGskrd/CaptionFlow/releases/latest/download/CaptionFlow-Setup-All-in-One.exe)** · **[Mac Apple Silicon](https://github.com/HGskrd/CaptionFlow/releases/latest/download/CaptionFlow-macOS-arm64.dmg)** · **[Mac Intel](https://github.com/HGskrd/CaptionFlow/releases/latest/download/CaptionFlow-macOS-x86_64.dmg)** · **[Linux x86_64 preview](https://github.com/HGskrd/CaptionFlow/releases/latest/download/CaptionFlow-Linux-x86_64.tar.gz)**

Windows: choose the small online installer or the all-in-one with all code runtimes bundled. Both install the same app; model weights are separate. See [Windows downloads](docs/windows-downloads.md). Mac: open the DMG and drag CaptionFlow to Applications. Python and inference runtimes are included. Apple Silicon requires macOS 26+; Intel requires macOS 14+. On Mac, missing models download when first needed. Sharing performance data and checking for updates are opt-in.

Linux (Arch/EndeavourOS): download the **[PKGBUILD](https://github.com/HGskrd/CaptionFlow/releases/latest/download/PKGBUILD)** and run `makepkg -si`, or install the prebuilt `.pkg.tar.zst` using `pacman -U`. Launch `captionflow`. See [Linux installation](docs/linux.md). Linux updates install manually; physical audio/GPU validation remains pending.

Choose your audio source, spoken language, and any number of translation targets in Settings. Each target has its own caption lane. Settings opens by default in windowed mode. In full screen, open it from the View menu. Stop interrupts processing, and model loading shows its current stage and elapsed time.

Hy-MT3 1.8B translates locally into 102 languages and dialects. On Apple Silicon, choose **Settings → Models → Translation → Hy-MT3** if you already have a saved model choice. On Windows and Linux, run **Download / verify models** to upgrade an existing setup. Intel Macs fetch the GGUF on first use when downloads are enabled.

On macOS, choose **Session → Transcribe Audio File…** (⌘O) to caption a recording on-device at playback speed with your current language and model settings. Captioning stops at the end of the file. Press ⌘R to stop early.

Updates are managed inside the app: download the changed app, worker, or runtime components, then **Restart to update**. Unchanged runtimes and cached models are reused. Signed manifests and checksums are verified before replacing the installation; the previous installation is retained for recovery. Update checks require online participation.

Windows publisher signing is not configured yet, so SmartScreen may show **unknown publisher**. Mac builds use a persistent local signature and may require **System Settings → Privacy & Security → Open Anyway** on first launch.

[Releases](https://github.com/HGskrd/CaptionFlow/releases) · [Build and release instructions](docs/releases.md) · [Engine and benchmark notes](docs/windows-and-benchmarks.md)
