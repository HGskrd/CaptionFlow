import AppKit
import ApplicationServices

@MainActor
final class Dictation {
    private static let enabledKey = "systemDictationEnabled"

    private final class Session {
        let target: DictationTarget
        let capture = AudioCapture()
        let worker = WorkerBridge()
        let date = Date()
        var captureTask: Task<Void, Never>?
        var recording = true
        var captureStopped = false
        var modelReady = false
        var draining = false
        var audio: [Data] = []
        var parts: [String] = []

        init(target: DictationTarget) { self.target = target }
    }

    private let state: AppState
    private let shortcut = DictationShortcut()
    private lazy var overlay = DictationOverlay()
    private var session: Session?
    private var resolvingFocus: Task<Void, Never>?
    private var activationObserver: NSObjectProtocol?

    var active: Bool { resolvingFocus != nil || session != nil }

    init(state: AppState) {
        self.state = state
        shortcut.isRecording = { [weak self] in self?.session?.recording == true }
        shortcut.onStart = { [weak self] in self?.start() }
        shortcut.onStop = { [weak self] in self?.stop() }
        activationObserver = NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated { self?.restoreShortcut() }
        }
        restoreShortcut()
    }

    private func restoreShortcut() {
        if UserDefaults.standard.bool(forKey: Self.enabledKey), AXIsProcessTrusted() {
            _ = shortcut.enable()
        }
    }

    func configure(in window: NSWindow?) {
        guard window?.attachedSheet == nil else { return }
        let enabled = UserDefaults.standard.bool(forKey: Self.enabledKey) && AXIsProcessTrusted() && shortcut.enable()
        let alert = NSAlert()
        alert.messageText = "System Dictation"
        alert.informativeText = """
        Focus a text field and press ⌘F twice to record. Press ⌘F once to finish and insert the transcript.         CaptionFlow uses the microphone and macOS Accessibility to type into the focused app.
        """
        alert.addButton(withTitle: enabled ? "Done" : "Enable Shortcut")
        alert.addButton(withTitle: enabled ? "Turn Off" : "Cancel")
        func apply(_ response: NSApplication.ModalResponse) {
            if enabled, response == .alertSecondButtonReturn {
                UserDefaults.standard.set(false, forKey: Self.enabledKey)
                shortcut.disable()
                cancel()
            } else if !enabled, response == .alertFirstButtonReturn {
                UserDefaults.standard.set(true, forKey: Self.enabledKey)
                requestShortcutAccess()
            }
        }
        if let window {
            alert.beginSheetModal(for: window, completionHandler: apply)
        } else {
            apply(alert.runModal())
        }
    }

    private func requestShortcutAccess() {
        let prompt = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary
        guard AXIsProcessTrustedWithOptions(prompt) else { return }
        guard !shortcut.enable() else { return }
        _ = CGRequestListenEventAccess()
        if !shortcut.enable() {
            state.error = "Allow CaptionFlow in System Settings → Privacy & Security → Input Monitoring, then reopen CaptionFlow."
        }
    }

    private func start() {
        guard !active else { return }
        guard !state.active, !state.installing else {
            overlay.show("Stop captions to dictate", screen: nil, dismiss: true)
            return
        }
        guard state.installed else {
            overlay.show("Finish setup in CaptionFlow", screen: nil, dismiss: true)
            return
        }
        if let target = DictationTarget.focused() {
            startRecording(in: target)
            return
        }
        guard let pid = NSWorkspace.shared.frontmostApplication?.processIdentifier,
              DictationTarget.enableWebAccessibility(in: pid) else {
            overlay.show("Focus a text field", screen: nil, dismiss: true)
            return
        }
        resolvingFocus = Task {
            defer { resolvingFocus = nil }
            // A newly enabled Electron renderer builds its accessibility tree asynchronously.
            for _ in 0..<8 {
                try? await Task.sleep(for: .milliseconds(40))
                guard !Task.isCancelled, NSWorkspace.shared.frontmostApplication?.processIdentifier == pid else { return }
                if let target = DictationTarget.focused(in: pid) {
                    startRecording(in: target)
                    return
                }
            }
            overlay.show("Focus a text field", screen: nil, dismiss: true)
        }
    }

    private func startRecording(in target: DictationTarget) {
        let session = Session(target: target)
        self.session = session
        overlay.show("Listening", screen: target.screen, recording: true)

        session.capture.onAudio = { [weak self, weak session] data, level in
            DispatchQueue.main.async {
                guard let self, let session, self.session === session else { return }
                session.audio.append(data)
                if session.recording { self.overlay.update(level: level) }
            }
        }
        session.capture.onError = { [weak self, weak session] message in
            DispatchQueue.main.async {
                guard let self, let session, self.session === session else { return }
                self.fail(message, session: session)
            }
        }
        session.captureTask = Task { [weak self, weak session] in
            guard let session else { return }
            do {
                try await session.capture.start(.microphone)
            } catch {
                guard !Task.isCancelled, let self, self.session === session else { return }
                self.fail(error.localizedDescription, session: session)
            }
        }

        session.worker.onEvent = { [weak self, weak session] event in
            DispatchQueue.main.async {
                guard let self, let session, self.session === session else { return }
                self.receive(event, session: session)
            }
        }
        session.worker.onExit = { [weak self, weak session] message in
            DispatchQueue.main.async {
                guard let self, let session, self.session === session, !session.draining else { return }
                self.fail(message, session: session)
            }
        }
        let p = state.preferences
        do {
            try session.worker.start(configuration: [
                "type": "configure", "dictation": true, "speech_model": p.effectiveSpeechModel,
                "source_language": p.sourceLanguage, "allow_downloads": p.allowDownloads,
                "cache_dir": WorkerBridge.support.appendingPathComponent("models").path,
                "silence_threshold": p.silenceThreshold, "voxtral_dual_delay": false,
                "voxtral_delay_ms": p.effectiveVoxtralDualDelay ? p.effectiveVoxtralCorrectionDelayMS : p.effectiveVoxtralDelayMS,
            ])
        } catch {
            fail(error.localizedDescription, session: session)
        }
    }

    private func receive(_ event: [String: Any], session: Session) {
        switch event["type"] as? String {
        case "ready":
            session.modelReady = true
            finishIfReady(session)
        case "source":
            if event["final"] as? Bool == true, let text = event["text"] as? String {
                let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
                if !trimmed.isEmpty { session.parts.append(trimmed) }
            }
        case "error":
            fail(event["message"] as? String ?? "Dictation failed.", session: session)
        default: break
        }
    }

    private func stop() {
        guard let session, session.recording else { return }
        session.recording = false
        session.captureTask?.cancel()
        overlay.show("Transcribing…", screen: session.target.screen)
        Task {
            await session.captureTask?.value
            guard self.session === session else { return }
            await session.capture.stop(flushing: true)
            // The last audio callback enqueues its packet on the main queue.
            await flushCallbacks()
            guard self.session === session else { return }
            session.captureStopped = true
            if session.audio.isEmpty {
                cancel()
                overlay.show("No speech detected", screen: session.target.screen, dismiss: true)
            } else {
                finishIfReady(session)
            }
        }
    }

    private func finishIfReady(_ session: Session) {
        guard session.captureStopped, session.modelReady, !session.draining else { return }
        session.draining = true
        let recording = session.audio
        session.audio = []
        Task {
            do {
                let duration = Double(recording.reduce(0) { $0 + $1.count }) / 64_000
                try await session.worker.finish(timeout: max(60, 2 * duration), recording: recording)
                await flushCallbacks()
                guard self.session === session else { return }
                self.session = nil
                let text = session.parts.joined(separator: " ")
                if text.isEmpty {
                    overlay.show("No speech detected", screen: session.target.screen, dismiss: true)
                    return
                }
                archive(text, date: session.date)
                if session.target.insert(text) {
                    overlay.hide()
                } else {
                    overlay.show("Transcript saved to History", screen: session.target.screen, dismiss: true)
                }
            } catch {
                await flushCallbacks()
                guard self.session === session else { return }
                fail(error.localizedDescription, session: session)
            }
        }
    }

    private func flushCallbacks() async {
        await withCheckedContinuation { continuation in
            DispatchQueue.main.async { continuation.resume() }
        }
    }

    private func archive(_ text: String, date: Date) {
        let label = DateFormatter.localizedString(from: date, dateStyle: .medium, timeStyle: .short)
        state.onTranscriptEvent?(["type": "begin", "source": "Dictation", "date": label])
        state.onTranscriptEvent?(["type": "source", "caption_id": "dictation", "revision": 1, "text": text, "final": true])
        state.onTranscriptEvent?(["type": "end"])
    }

    private func fail(_ message: String, session: Session) {
        let text = session.parts.joined(separator: " ")
        if !text.isEmpty { archive(text, date: session.date) }
        state.error = message
        cancel()
        overlay.show(text.isEmpty ? "Dictation failed · see CaptionFlow" : "Partial transcript saved to History",
                     screen: session.target.screen, dismiss: true)
    }

    private func cancel() {
        resolvingFocus?.cancel()
        guard let session else { return }
        self.session = nil
        session.worker.stop()
        session.audio = []
        session.captureTask?.cancel()
        Task {
            await session.captureTask?.value
            if !session.captureStopped { await session.capture.stop() }
        }
        overlay.hide()
    }

    func shutdown() {
        if let activationObserver { NSWorkspace.shared.notificationCenter.removeObserver(activationObserver) }
        shortcut.disable()
        cancel()
    }
}
