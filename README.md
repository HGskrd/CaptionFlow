# CaptionFlow

Private live captions and translation, with a GPUI interface.

**[Windows portable ZIP](https://github.com/HGskrd/CaptionFlow/releases/latest/download/CaptionFlow-Windows-x64.zip)** · **[Windows normal](https://github.com/HGskrd/CaptionFlow/releases/latest/download/CaptionFlow-Setup.exe)** · **[Windows all-in-one](https://github.com/HGskrd/CaptionFlow/releases/latest/download/CaptionFlow-Setup-All-in-One.exe)** · **[Mac Apple Silicon](https://github.com/HGskrd/CaptionFlow/releases/latest/download/CaptionFlow-macOS-arm64.dmg)** · **[Mac Intel](https://github.com/HGskrd/CaptionFlow/releases/latest/download/CaptionFlow-macOS-x86_64.dmg)** · **[Linux x86_64 preview](https://github.com/HGskrd/CaptionFlow/releases/latest/download/CaptionFlow-Linux-x86_64.tar.gz)**

Windows: choose the portable ZIP (extract anywhere, no installation or admin rights, keeps all data in `portable\data`), the small online installer, or the all-in-one installer with all code runtimes bundled. Model weights are separate (or bundled with `scripts/build-windows.py --offline-models`). See [Windows downloads](docs/windows-downloads.md). Mac: open the DMG and drag CaptionFlow to Applications. Python and inference runtimes are included. Apple Silicon requires macOS 26+; Intel requires macOS 14+. On Mac, missing models download when first needed. Sharing performance data and checking for updates are opt-in.

Linux x86_64: download the **[AppImage](https://github.com/HGskrd/CaptionFlow/releases/latest/download/CaptionFlow-Linux-x86_64.AppImage)**, make it executable, and run it. Python, Qt, and the inference runtimes are bundled. Model weights download during setup. On Arch/EndeavourOS, you can also use the **[PKGBUILD](https://github.com/HGskrd/CaptionFlow/releases/latest/download/PKGBUILD)** or the prebuilt pacman package. See [Linux installation](docs/linux.md).

Choose your audio source, spoken language, and any number of translation targets in Settings. Each target has its own caption lane. Settings opens by default in windowed mode. In full screen, open it from the View menu. Stop interrupts processing, and model loading shows its current stage and elapsed time.

In **Settings → Models → Speech**, choose **Cohere Transcribe 2 Nano** or **Cohere Transcribe 2** for on-device captions in 14 languages. Both update captions as the phrase develops. Nano downloads about 335 MB of weights, and the full 2B model downloads about 1.40 GB. The models share an inference runtime and use Hy-MT2 for translation.

Choose **Start listening** to begin transcribing. **Copy transcript** copies the current session, including text that has scrolled off screen. After you stop, open **History** to read, copy, or delete a saved session. History is stored locally and is available after you quit and reopen CaptionFlow.

On macOS, choose **Session → Transcribe Audio File…** (⌘O) to caption a recording on-device at playback speed with your current language and model settings. Captioning stops at the end of the file. Press ⌘R to stop early.

On macOS, enable **Session → Dictation Shortcut…** to dictate into a focused text field in another app. Hold ⌘ and tap F twice to record, then press ⌘F once to insert the finished text. Use **Insert** in the shortcut dialog to choose the original speech or a translation language. CaptionFlow shows a microphone level overlay and saves the transcript and any translation in **History**. The shortcut works while CaptionFlow is open.

Updates are managed inside the app: download the changed app, worker, or runtime components, then **Restart to update**. Unchanged runtimes and cached models are reused. Signed manifests and checksums are verified before replacing the installation; the previous installation is retained for recovery. Update checks require online participation.

Windows publisher signing is not configured yet, so SmartScreen may show **unknown publisher**. Mac builds use a persistent local signature and may require **System Settings → Privacy & Security → Open Anyway** on first launch.

[Releases](https://github.com/HGskrd/CaptionFlow/releases) · [Build and release instructions](docs/releases.md) · [Engine and benchmark notes](docs/windows-and-benchmarks.md)
