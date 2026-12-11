# CaptionFlow

Private live captions and translation, with a GPUI interface.

Choose a build from [Releases](https://github.com/HGskrd/CaptionFlow/releases). The [release matrix](docs/releases.md) defines two editions for Windows, macOS, and Linux.

- **Light** downloads model weights when first needed and offers the standard model and translation choices.
- **Offline** bundles Cohere Transcribe 2 Nano for local transcription in 14 languages. It works without a network connection or a Python installation.

Windows Offline runs Cohere Nano with CaptionFlow’s own Rust CPU speech engine. The installer bundles the model weights, and the worker handles audio features, the encoder, token generation, and text decoding locally.

Run the Windows x64 installer, drag the Mac app from its DMG into Applications, or make the Linux x86_64 AppImage executable and run it. Mac downloads are available for Apple Silicon and Intel. Arch and EndeavourOS also have [pacman and portable archive options](docs/linux.md).

Choose your audio source, spoken language, and any number of translation targets in Settings. Each target has its own caption lane. Settings opens by default in windowed mode. In full screen, open it from the View menu. Stop interrupts processing, and model loading shows its current stage and elapsed time.

In Light, **Settings → Models → Speech** offers **Cohere Transcribe 2 Nano** and **Cohere Transcribe 2** for on-device captions in 14 languages. Both update captions as the phrase develops. Nano downloads about 335 MB of weights, and the full 2B model downloads about 1.40 GB. The models share an inference runtime and use Hy-MT2 for translation.

Choose **Start listening** to begin transcribing. **Copy transcript** copies the current session, including text that has scrolled off screen. After you stop, open **History** to read, copy, or delete a saved session. History is stored locally and is available after you quit and reopen CaptionFlow.

On macOS, choose **Session → Transcribe Audio File…** (⌘O) to caption a recording on-device at playback speed with your current language and model settings. Captioning stops at the end of the file. Press ⌘R to stop early.

On macOS, enable **Session → Dictation Shortcut…** to dictate into a focused text field in another app. Hold ⌘ and tap F twice to record, then press ⌘F once to insert the finished text. Use **Insert** in the shortcut dialog to choose the original speech or a translation language. CaptionFlow shows a microphone level overlay and saves the transcript and any translation in **History**. The shortcut works while CaptionFlow is open.

Updates are managed inside the app: download the changed app, worker, or runtime components, then **Restart to update**. Unchanged runtimes and cached models are reused. Signed manifests and checksums are verified before replacing the installation; the previous installation is retained for recovery. Update checks require online participation.

Windows publisher signing is not configured yet, so SmartScreen may show **unknown publisher**. Mac builds use a persistent local signature and may require **System Settings → Privacy & Security → Open Anyway** on first launch.

[Releases](https://github.com/HGskrd/CaptionFlow/releases) · [Build and release instructions](docs/releases.md) · [Engine and benchmark notes](docs/windows-and-benchmarks.md)
