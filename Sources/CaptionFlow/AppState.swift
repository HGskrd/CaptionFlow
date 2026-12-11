import SwiftUI
import AppKit
import CoreGraphics

@MainActor
final class AppState: ObservableObject {
    let community = CommunitySupport()
    @Published var preferences = Preferences.load() {
        didSet {
            preferences.save()
            if oldValue.effectiveCaptionClearAfter != preferences.effectiveCaptionClearAfter {
                if preferences.effectiveCaptionClearAfter == 0 {
                    originalDocument.restore()
                    for language in translationDocuments.keys { translationDocuments[language]?.restore() }
                }
                startLiveClearTimer()
            }
            if oldValue.effectiveCaptionPresentation != preferences.effectiveCaptionPresentation ||
                oldValue.effectiveTranslationPresentation != preferences.effectiveTranslationPresentation ||
                oldValue.effectiveCaptionFlow != preferences.effectiveCaptionFlow ||
                oldValue.effectiveCaptionWordLimit != preferences.effectiveCaptionWordLimit ||
                oldValue.effectiveCaptionTimeLimit != preferences.effectiveCaptionTimeLimit {
                applyCaptionFlowPreferences()
            }
        }
    }
    @Published var inspector = true
    @Published var fullScreenInspector = false
    @Published var tab = "Style"
    @Published var phase = "Ready when you are"
    @Published var busy = false
    @Published var listening = false
    @Published var stopping = false
    @Published var installing = false
    @Published var installed = WorkerBridge.isInstalled
    @Published var scanning = false
    @Published var models: [LocalModel] = []
    @Published var scanMessage = ""
    @Published var originalDocument = LiveCaptionDocument()
    @Published var translationDocuments: [String: LiveCaptionDocument] = [:]
    private var lastSpeech = Date.distantPast
    private var lastSpeechActivitySent = Date.distantPast
    private var previewTask: Task<Void, Never>?
    private var liveClearTask: Task<Void, Never>?
    @Published var originalTokens: [CaptionToken] = []
    @Published var translationTokens: [String: [CaptionToken]] = [:]
    @Published var error: String?
    @Published var capturePermissionIssue = false
    var capturedSeconds = 0.0
    var audioLevel: Float = 0
    @Published var speakers: [String: String] = [:]
    private(set) var speakerVersion: UInt64 = 0
    @Published var sourceEventCount = 0
    @Published var translationEventCount = 0
    private var sourceFile: URL?
    private var worker: WorkerBridge?
    private var audio: AudioCapture?
    private var captureTask: Task<Void, Never>?
    private var stopTask: Task<Void, Never>?
    private var session = UUID()
    var onTranscriptEvent: (([String: Any]) -> Void)?
    private var revision = -1
    private var captionID = ""
    private var originalStream = ProgressiveCaption()
    private var translationStreams: [String: RevisableCaption] = [:]
    private var originalRetention = CaptionRetentionBuffer()
    private var translationRetentions: [String: CaptionRetentionBuffer] = [:]
    private var originalPacer = CaptionPacer()
    private var translationPacers: [String: CaptionPacer] = [:]
    private var playbackTask: Task<Void, Never>?
    private var expirationTask: Task<Void, Never>?
    var active: Bool { busy || listening || stopping }
    var isFileSession: Bool { sourceFile != nil }
    var usesVoxtral: Bool {
        if preferences.speechModel.localizedCaseInsensitiveContains("voxtral") { return true }
        let configURL = URL(fileURLWithPath: preferences.speechModel).appendingPathComponent("config.json")
        guard let data = try? Data(contentsOf: configURL),
              let config = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return false }
        return config["model_type"] as? String == "voxtral_realtime"
    }
    var speechModelNote: String {
        if preferences.usesCohere {
            let model = preferences.effectiveSpeechModel == Preferences.cohereFullSpeechModel
                ? "Cohere Transcribe 2 · 2B" : "Cohere Transcribe 2 Nano · 450M"
            return model + " · 14 languages · live audio chunks"
        }
        if !Preferences.supportsMLX { return "Nemotron streaming · CPU" }
        switch preferences.speechModel {
        case Preferences.whisperSmallSpeechModel: return "Whisper Small · multilingual · balanced"
        case Preferences.parakeetSpeechModel: return "Parakeet · 0.6B · fast · 25 European languages"
        case Preferences.qwen3ASRSpeechModel: return "Qwen3-ASR · 1.7B · 4-bit · 30 languages and 22 Chinese dialects · snapshot live"
        case Preferences.voxtralSpeechModel: return "Voxtral Realtime · 4B · 4-bit · 13 languages · higher memory use"
        default: return "Local speech model · used in place"
        }
    }
    var translationModelNote: String {
        if !Preferences.supportsMLX { return "Hy-MT2 · CPU · translates completed phrases" }
        if preferences.effectiveTranslationModel == Preferences.hyMT2GGUFTranslationModel {
            return "Hy-MT2 · GGUF · native Metal · zero Python"
        }
        if preferences.translationModel == Preferences.hyMT3TranslationModel { return "Hy-MT3 · 1.8B · experimental MLX translation" }
        if preferences.translationModel == Preferences.hyMT2TranslationModel {
            return "Hy-MT2 · about 1.02 GB · translation-specific · 33 languages"
        }
        if preferences.translationModel == Preferences.qwen35TwoBTranslationModel {
            return "Qwen 3.5 · about 1.7 GB · larger model · partial revisions decode fresh"
        }
        if preferences.translationModel == Preferences.qwen35TranslationModel {
            return "Qwen 3.5 · about 652 MB · lower memory use · partial revisions decode fresh"
        }
        if preferences.translationModel == Preferences.qwen25TranslationModel {
            return "Qwen 2.5 · about 1.1 GB · reusable prefix cache"
        }
        return "Local translation model · used in place"
    }

    /// Sets up the speech engine. It is a download, not data sharing, so the
    /// sharing choice does not block it.
    func install(then completion: (() -> Void)? = nil) {
        guard WorkerBridge.offlineAssets == nil else { return }
        guard !installing else { return }
        installing = true; error = nil; phase = "Setting up CaptionFlow (first run only)…"
        Task {
            do {
                try await WorkerBridge.install(preferring: preferences.pythonPath) { [weak self] message in
                    Task { @MainActor in self?.phase = message }
                }
                installed = true; phase = "Ready"
                installing = false
                completion?()
            } catch {
                self.error = "CaptionFlow could not finish setting up. " + error.localizedDescription
                phase = "Setup needs attention"
                installing = false
            }
        }
    }
    var finalOnlyTargets: [String] = []
    var processingProfile = "Automatic"
    private var workerConfiguration: [String: Any] {
        [
            "type": "configure", "profile": processingProfile, "final_only": finalOnlyTargets, "speech_model": preferences.effectiveSpeechModel,
            "diarization_model": preferences.diarizationModel ?? "",
            "translation_model": preferences.effectiveTranslationModel, "targets": preferences.displayMode == .original ? [] : preferences.targets,
            "source_language": preferences.effectiveSourceLanguage, "allow_downloads": WorkerBridge.offlineAssets == nil && preferences.allowDownloads,
            "cache_dir": WorkerBridge.modelCache.path,
            "silence_threshold": preferences.silenceThreshold,
            "voxtral_dual_delay": preferences.effectiveVoxtralDualDelay,
            "voxtral_delay_ms": preferences.effectiveVoxtralDelayMS,
            "voxtral_correction_delay_ms": preferences.effectiveVoxtralCorrectionDelayMS
        ]
    }
    var canUseNativeWorker: Bool {
        WorkerBridge.nativeWorker() != nil && WorkerBridge.resolveNativeConfiguration(workerConfiguration) != nil
    }
    func start(file: URL? = nil) {
        guard !active, !installing else { return }
        capturePermissionIssue = false
        if file == nil && preferences.source == .system && !CGPreflightScreenCaptureAccess() {
            capturePermissionIssue = true
            let appName = Bundle.main.object(forInfoDictionaryKey: "CFBundleDisplayName") as? String ?? "CaptionFlow"
            error = "Allow \(appName) in System Settings → Privacy & Security → Screen & System Audio Recording. If its switch is already enabled for an older build, remove and add only the \(appName) entry, then quit and reopen it."
            return
        }
        if preferences.usesCohere && !canUseNativeWorker {
            error = "Cohere Transcribe 2 requires the native CaptionFlow worker."
            return
        }
        guard installed || canUseNativeWorker else { install { [weak self] in self?.start(file: file) }; return }
        if preferences.displayMode != .original && preferences.targets.isEmpty {
            error = "Choose at least one translation language, or display Original only."; return
        }
        sourceFile = file
        resetPlayback()
        speakers = [:]
        speakerVersion &+= 1
        capturedSeconds = 0; audioLevel = 0; sourceEventCount = 0; translationEventCount = 0
        error = nil; originalTokens = []; translationTokens = [:]; revision = -1
        busy = true; phase = "Loading local models…"; session = UUID()
        let id = session; let bridge = WorkerBridge(); worker = bridge
        if let onTranscriptEvent {
            let source = file.map { $0.lastPathComponent } ?? preferences.source.rawValue
            let date = DateFormatter.localizedString(from: Date(), dateStyle: .medium, timeStyle: .short)
            onTranscriptEvent(["type": "begin", "source": source, "date": date, "language": preferences.effectiveSourceLanguage, "targets": preferences.displayMode == .original ? [] : preferences.targets])
        }
        bridge.onEvent = { [weak self] event in
            DispatchQueue.main.async {
                guard let self, self.session == id else { return }
                if let type = event["type"] as? String, type == "source" || type == "translation" || type == "speaker" || type == "speech_activity" {
                    self.onTranscriptEvent?(event)
                }
                self.receive(event)
            }
        }
        bridge.onExit = { [weak self] message in DispatchQueue.main.async { guard let self, self.session == id, self.active, !self.stopping else { return }; self.fail(message) } }
        do {
            try bridge.start(configuration: workerConfiguration)
        } catch { fail(error.localizedDescription) }
    }
    func openCaptureSettings() {
        error = nil
        CGRequestScreenCaptureAccess()
        NSWorkspace.shared.open(URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")!)
    }
    private func receive(_ event: [String: Any]) {
        switch event["type"] as? String {
        case "status":
            if !stopping {
                phase = event["message"] as? String ?? phase
                if phase.hasPrefix("Speaker detection") || phase.hasPrefix("Translation ") { community.status = phase }
            }
        case "ready":
            guard !stopping else { return }
            let id = session; let bridge = worker
            let onAudio: @Sendable (Data, Float) -> Void = { [weak self, weak bridge] data, level in
                bridge?.sendAudio(data)
                DispatchQueue.main.async {
                    guard let self, self.session == id else { return }
                    let previousSeconds = self.capturedSeconds
                    let wasReceiving = self.audioLevel >= 0.0001
                    self.capturedSeconds += Double(data.count) / 64_000
                    self.audioLevel = level
                    if Double(level) >= self.preferences.silenceThreshold {
                        let now = Date()
                        self.lastSpeech = now
                        if now.timeIntervalSince(self.lastSpeechActivitySent) >= 0.25 {
                            self.lastSpeechActivitySent = now
                            self.onTranscriptEvent?(["type": "speech_activity"])
                        }
                    }
                    let isReceiving = level >= 0.0001
                    if previousSeconds == 0 || Int(self.capturedSeconds) != Int(previousSeconds) || wasReceiving != isReceiving {
                        self.objectWillChange.send()
                    }
                }
            }
            if let sourceFile {
                transcribe(sourceFile, onAudio: onAudio)
                return
            }
            phase = "Starting audio…"
            let capture = AudioCapture(); audio = capture
            capture.onAudio = onAudio
            capture.onError = { [weak self] message in Task { @MainActor in if self?.session == id, self?.stopping == false { self?.fail(message) } } }
            let source = preferences.source
            captureTask = Task {
                do {
                    try await capture.start(source)
                    guard session == id, !Task.isCancelled else { await capture.stop(); return }
                    busy = false; listening = true; phase = "Listening · on device"
                } catch {
                    await capture.stop()
                    if session == id, !Task.isCancelled { fail(error.localizedDescription) }
                }
            }
        case "speaker":
            if let caption = event["caption_id"] as? String, let speaker = event["speaker_id"] as? String {
                if speakers[caption] != speaker {
                    speakers[caption] = speaker
                    speakerVersion &+= 1
                    let retained = Set(originalDocument.utterances.map(\.id))
                    if speakers.count > 256 { speakers = speakers.filter { retained.contains($0.key) } }
                }
            }
        case "source":
            sourceEventCount += 1
            let next = event["revision"] as? Int ?? 0
            guard next >= revision else { return }
            revision = next
            let incomingCaptionID = event["caption_id"] as? String ?? "utterance"
            if incomingCaptionID != captionID { originalPacer.reset() }
            captionID = incomingCaptionID
            let final = event["final"] as? Bool == true
            originalDocument.update(event["text"] as? String ?? "", id: captionID, revision: next, final: final)
            startLiveClearTimer()
            if preferences.effectiveCaptionPresentation == .classic {
                let allowCorrections = event["revisable"] as? Bool == true || (isFileSession && final)
                if let correction = originalStream.update(event["text"] as? String ?? "", id: captionID,
                                                          allowCorrections: allowCorrections) {
                    originalRetention.reconcile(correction, preservingWindow: true)
                    originalTokens = preferences.effectiveCaptionFlow == .sentence
                        ? originalStream.displayTokens
                        : originalRetention.tokens(mode: preferences.effectiveCaptionFlow,
                                                   wordLimit: preferences.effectiveCaptionWordLimit,
                                                   timeLimit: preferences.effectiveCaptionTimeLimit)
                }
                originalPacer.observe(pendingWords: originalStream.pendingCount)
                playPendingWords()
            }
        case "translation":
            translationEventCount += 1
            guard let translationRevision = event["revision"] as? Int,
                  let language = event["language"] as? String else { return }
            let eventCaptionID = event["caption_id"] as? String ?? captionID
            guard eventCaptionID == captionID else { return }
            translationDocuments[language, default: LiveCaptionDocument()].update(
                event["text"] as? String ?? "", id: eventCaptionID, revision: translationRevision,
                final: event["final"] as? Bool ?? false, holdRevisions: true)
            startLiveClearTimer()
            if preferences.effectiveTranslationPresentation == .classic {
                if translationStreams[language] == nil { translationPacers[language] = CaptionPacer() }
                let reconciliation = translationStreams[language, default: RevisableCaption()].update(
                    event["text"] as? String ?? "", id: eventCaptionID, generation: translationRevision,
                    final: event["final"] as? Bool ?? false
                )
                translationPacers[language]?.observe(pendingWords: translationStreams[language]?.pendingCount ?? 0)
                if let reconciliation {
                    translationRetentions[language, default: CaptionRetentionBuffer()].reconcile(reconciliation)
                    translationTokens[language] = preferences.effectiveCaptionFlow == .sentence
                        ? reconciliation.visibleTokens
                        : translationRetentions[language, default: CaptionRetentionBuffer()].tokens(
                            mode: preferences.effectiveCaptionFlow,
                            wordLimit: preferences.effectiveCaptionWordLimit,
                            timeLimit: preferences.effectiveCaptionTimeLimit
                        )
                }
                playPendingWords()
            }
        case "error": fail(event["message"] as? String ?? "Local inference failed.")
        default: break
        }
    }
    private func transcribe(_ url: URL, onAudio: @escaping @Sendable (Data, Float) -> Void) {
        let id = session
        busy = false; listening = true; phase = "Transcribing audio file…"
        captureTask = Task {
            do {
                try await AudioFileInput.stream(url, onAudio: onAudio)
                guard session == id, !Task.isCancelled else { return }
                captureTask = nil
                finishSession(fileEnded: true)
            } catch {
                guard session == id, !Task.isCancelled else { return }
                fail("Could not transcribe the audio file. " + error.localizedDescription)
            }
        }
    }
    private func resetPlayback() {
        previewTask?.cancel(); previewTask = nil
        liveClearTask?.cancel(); liveClearTask = nil
        originalDocument = LiveCaptionDocument(); translationDocuments = [:]
        lastSpeech = .distantPast
        playbackTask?.cancel(); playbackTask = nil
        expirationTask?.cancel(); expirationTask = nil
        originalStream = ProgressiveCaption(); translationStreams = [:]; captionID = ""
        originalRetention = CaptionRetentionBuffer(); translationRetentions = [:]
        originalPacer.reset(); translationPacers = [:]
    }
    private func playPendingWords() {
        guard playbackTask == nil else { return }
        playbackTask = Task { [weak self] in
            while !Task.isCancelled {
                guard let self else { return }
                if let step = self.originalStream.advanceStep() {
                    self.originalRetention.merge(step)
                    self.originalTokens = self.display(step: step, buffer: &self.originalRetention)
                }
                for language in Array(self.translationStreams.keys) {
                    if let step = self.translationStreams[language]?.advanceStep() {
                        self.translationRetentions[language, default: CaptionRetentionBuffer()].merge(step)
                        self.translationTokens[language] = self.display(step: step, buffer: &self.translationRetentions[language, default: CaptionRetentionBuffer()])
                    }
                }
                self.startExpirationTimerIfNeeded()
                guard self.originalStream.hasPending || self.translationStreams.values.contains(where: { $0.hasPending }) else {
                    self.playbackTask = nil; return
                }
                var delays: [Double] = []
                if self.originalStream.hasPending { delays.append(self.originalPacer.milliseconds) }
                for language in self.translationStreams.keys where self.translationStreams[language]?.hasPending == true {
                    delays.append(self.translationPacers[language]?.milliseconds ?? 180)
                }
                let delay = Int((delays.max() ?? 180).rounded())
                do { try await Task.sleep(for: .milliseconds(delay)) } catch { return }
            }
        }
    }
    private func display(step: CaptionStep, buffer: inout CaptionRetentionBuffer) -> [CaptionToken] {
        let mode = preferences.effectiveCaptionFlow
        return mode == .sentence ? step.visibleTokens : buffer.tokens(mode: mode, wordLimit: preferences.effectiveCaptionWordLimit, timeLimit: preferences.effectiveCaptionTimeLimit)
    }
    private func applyCaptionFlowPreferences() {
        let usesClassic = preferences.effectiveCaptionPresentation == .classic || preferences.effectiveTranslationPresentation == .classic
        if !usesClassic {
            playbackTask?.cancel(); playbackTask = nil
            expirationTask?.cancel(); expirationTask = nil
            return
        }
        let mode = preferences.effectiveCaptionFlow
        if mode == .sentence {
            originalTokens = originalStream.displayTokens
            for language in translationStreams.keys {
                translationTokens[language] = translationStreams[language]?.displayTokens ?? []
            }
        } else {
            originalTokens = originalRetention.tokens(mode: mode, wordLimit: preferences.effectiveCaptionWordLimit, timeLimit: preferences.effectiveCaptionTimeLimit)
            for language in translationRetentions.keys {
                translationTokens[language] = translationRetentions[language]?.tokens(mode: mode, wordLimit: preferences.effectiveCaptionWordLimit, timeLimit: preferences.effectiveCaptionTimeLimit) ?? []
            }
        }
        startExpirationTimerIfNeeded()
    }
    private func startLiveClearTimer() {
        liveClearTask?.cancel(); liveClearTask = nil
        guard preferences.effectiveCaptionClearAfter > 0 else { return }
        liveClearTask = Task { [weak self] in
            while !Task.isCancelled {
                do { try await Task.sleep(for: .milliseconds(250)) } catch { return }
                guard let self else { return }
                let seconds = self.preferences.effectiveCaptionClearAfter
                var original = self.originalDocument
                original.clearIfIdle(seconds: seconds, lastSpeech: self.lastSpeech)
                if original.cleared != self.originalDocument.cleared { self.originalDocument = original }
                for language in self.translationDocuments.keys {
                    var document = self.translationDocuments[language]!
                    document.clearIfIdle(seconds: seconds, lastSpeech: self.lastSpeech)
                    if document.cleared != self.translationDocuments[language]!.cleared {
                        self.translationDocuments[language] = document
                    }
                }
                if self.originalDocument.cleared && self.translationDocuments.values.allSatisfy(\.cleared) { break }
            }
            self?.liveClearTask = nil
        }
    }
    private func startExpirationTimerIfNeeded() {
        guard preferences.effectiveCaptionPresentation == .classic || preferences.effectiveTranslationPresentation == .classic else {
            expirationTask?.cancel(); expirationTask = nil; return
        }
        guard preferences.effectiveCaptionFlow == .time, expirationTask == nil,
              !originalRetention.isEmpty || translationRetentions.values.contains(where: { !$0.isEmpty }) else { return }
        expirationTask = Task { [weak self] in
            while !Task.isCancelled {
                do { try await Task.sleep(for: .milliseconds(100)) } catch { return }
                guard let self, self.preferences.effectiveCaptionFlow == .time else { break }
                let now = Date()
                // Publish only real expirations; an unchanged assignment would
                // still redraw every observing view ten times a second.
                let tokens = self.originalRetention.tokens(mode: .time, wordLimit: self.preferences.effectiveCaptionWordLimit, timeLimit: self.preferences.effectiveCaptionTimeLimit, now: now)
                if tokens != self.originalTokens { self.originalTokens = tokens }
                for language in self.translationRetentions.keys {
                    let tokens = self.translationRetentions[language]?.tokens(mode: .time, wordLimit: self.preferences.effectiveCaptionWordLimit, timeLimit: self.preferences.effectiveCaptionTimeLimit, now: now) ?? []
                    if tokens != self.translationTokens[language] { self.translationTokens[language] = tokens }
                }
                if self.originalRetention.isEmpty && self.translationRetentions.values.allSatisfy(\.isEmpty) { break }
            }
            self?.expirationTask = nil
        }
    }
    private func fail(_ message: String) {
        session = UUID(); captureTask?.cancel(); captureTask = nil
        if worker != nil { onTranscriptEvent?(["type": "interrupted"]) }
        worker?.stop(); worker = nil
        let oldAudio = audio; audio = nil
        busy = false; listening = false; stopping = false
        Task { await oldAudio?.stop() }
        error = message; phase = "Needs attention"
        Task { await community.diagnostic("session_failed", error: message) }
    }
    func firstLaunchConsent() {
        if !community.hasChoice { changeNetworkConsent() }
        else if community.enabled { Task { await community.sync() } }
    }
    func changeNetworkConsent() { changeNetworkConsent(in: nil) }
    func changeNetworkConsent(in window: NSWindow?, completion: (() -> Void)? = nil) {
        guard !installing else { return }
        let alert = NSAlert()
        let wasEnabled = community.enabled
        if wasEnabled {
            alert.messageText = "Disable online participation?"
            alert.informativeText = "This stops listening, disables uploads and update checks, and requests deletion of this installation's uploaded reports."
            alert.addButton(withTitle: "Keep enabled"); alert.addButton(withTitle: "Disable and delete")
        } else {
            alert.messageText = "Share performance data?"
            alert.informativeText = "Yes sends hardware specifications and error fingerprints to Ishan's Hetzner service and checks for signed updates. Audio, captions and translations are never uploaded. Reports expire after 30 days. Either way, CaptionFlow downloads its speech engine and models when it first needs them. You can change this choice later."
            alert.addButton(withTitle: "No, stay local"); alert.addButton(withTitle: "Yes, participate")
        }
        let handle: (NSApplication.ModalResponse) -> Void = { [self] response in
            defer { if let window { DispatchQueue.main.async { window.makeFirstResponder(window.contentView) } } }
            if wasEnabled {
                if response == .alertSecondButtonReturn {
                    stop()
                    Task { await community.revoke(); await shutdown(); phase = "Local-only mode"; completion?() }
                } else { completion?() }
            } else {
                community.choose(response == .alertSecondButtonReturn)
                phase = community.enabled ? "Online participation enabled" : "Local-only mode"
                completion?()
            }
        }
        if let window { alert.beginSheetModal(for: window, completionHandler: handle) }
        else { handle(alert.runModal()) }
    }
    private var cancelledDrain = false
    func finishNow() {
        guard worker != nil else { return }
        stop()
        cancelledDrain = true
        worker?.stop()
    }
    func stop() {
        finishSession(fileEnded: false)
    }
    private func finishSession(fileEnded: Bool) {
        guard !stopping else { return }
        guard let bridge = worker else { return }
        cancelledDrain = false
        stopping = true; busy = false; listening = false; phase = "Finishing retained captions…"
        let fileTask = isFileSession ? captureTask : nil
        captureTask?.cancel(); captureTask = nil
        let oldAudio = audio; audio = nil
        let id = session
        stopTask = Task {
            await fileTask?.value
            await oldAudio?.stop()
            do {
                try await bridge.finish(timeout: fileEnded ? 60 : 3)
                // Events are dispatched to the main queue in protocol order.
                await withCheckedContinuation { continuation in
                    DispatchQueue.main.async { continuation.resume() }
                }
                guard session == id else { return }
                onTranscriptEvent?(["type": cancelledDrain ? "interrupted" : "end"])
                session = UUID(); worker = nil; stopping = false; stopTask = nil
                if cancelledDrain { phase = "Stopped · unfinished processing cancelled"; return }
                phase = fileEnded ? (revision < 0 ? "No speech detected" : "File transcription complete") : "Stopped"
            } catch {
                guard session == id else { return }
                if fileEnded {
                    stopTask = nil
                    fail("Could not finish transcribing the audio file. " + error.localizedDescription)
                    return
                }
                onTranscriptEvent?(["type": "interrupted"])
                bridge.stop(); session = UUID(); worker = nil; stopping = false; stopTask = nil
                phase = "Stopped · unfinished processing cancelled"
                community.status = error.localizedDescription + " Captions already displayed are kept."
            }
        }
    }
    func shutdown() async {
        stop()
        await stopTask?.value
    }
    func showPreview() {
        guard !active else { return }
        sourceFile = nil
        resetPlayback()
        originalTokens = []; translationTokens = [:]
        originalDocument = LiveCaptionDocument(); translationDocuments = [:]; revision = -1
        lastSpeech = .distantPast
        onTranscriptEvent?(["type": "preview_begin"])
        let sentences = [
            "Live captions should be easy to follow, even when the speaker keeps talking.",
            "New words appear promptly. Completed lines stay still until another line needs room.",
            "You can choose two, three, or four visible lines and turn gentle animation off.",
            "Phrase blocks keep related words together. The transcript lets you scroll back and read at your own pace.",
            "Scroll up to pause following, then choose Back to live when you are ready to catch up.",
            "This is sample text. No microphone, model, or network connection is used for this preview."
        ]
        let translations = ["French": "Un peu plus de compréhension, une phrase à la fois.", "Spanish": "Un poco más de comprensión, una frase a la vez.", "German": "Ein bisschen mehr Verständnis, Satz für Satz."]
        previewTask = Task { [weak self] in
            for (index, sentence) in sentences.enumerated() {
                let words = ProgressiveCaption.words(sentence)
                for count in stride(from: 1, through: words.count, by: 1) {
                    guard let self, !Task.isCancelled else { return }
                    let final = count == words.count
                    let text = words.prefix(count).joined()
                    self.onTranscriptEvent?(["type": "preview_source", "caption_id": "preview-\(index)", "revision": index,
                                             "text": text, "final": final])
                    self.receive(["type": "source", "caption_id": "preview-\(index)", "revision": index,
                                  "text": text, "final": final])
                    if final {
                        for language in self.preferences.targets {
                            let translated = translations[language] ?? sentence
                            self.onTranscriptEvent?(["type": "preview_translation", "caption_id": "preview-\(index)", "revision": index,
                                                     "language": language, "text": translated, "final": true])
                            self.receive(["type": "translation", "caption_id": "preview-\(index)", "revision": index,
                                          "language": language, "text": translated, "final": true])
                        }
                    }
                    do { try await Task.sleep(for: .milliseconds(100)) } catch { return }
                }
            }
            self?.phase = "Style preview · sample text"
            self?.previewTask = nil
        }
        phase = "Style preview · sample text"
    }

    func addRoots() {
        let panel = NSOpenPanel(); panel.canChooseFiles = false; panel.canChooseDirectories = true; panel.allowsMultipleSelection = true
        panel.message = "Choose model folders or cache roots. Hugging Face snapshots and nested model folders are discovered automatically."
        if panel.runModal() == .OK { addRoots(panel.urls) }
    }
    func addRoots(_ urls: [URL]) {
        for url in urls where (try? url.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true {
            if !preferences.roots.contains(url.path) { preferences.roots.append(url.path) }
        }
        scan()
    }
    func scan() {
        guard !scanning else { return }
        scanning = true; let roots = preferences.roots + [WorkerBridge.support.appendingPathComponent("models").path]
        Task {
            let result = await Task.detached { ModelDiscovery.scan(roots: roots.filter { FileManager.default.fileExists(atPath: $0) }) }.value
            models = result.models; scanMessage = "\(models.count) model folders found" + (result.warnings.isEmpty ? "" : " · " + result.warnings.joined(separator: "; "))
            scanning = false
        }
    }
}
