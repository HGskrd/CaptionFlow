import Foundation
import Darwin
import CryptoKit

/// Legacy workers have no envelope. Once a session starts numbering events,
/// require a continuous stream and an explicit completion before a clean exit.
struct WorkerEventStream {
    private var session: String?
    private var sequence = 0
    private var elapsed = 0
    private var completed = false

    mutating func accept(_ event: [String: Any]) -> Bool {
        guard !completed, let kind = event["type"] as? String else { return false }
        if session == nil && event["session_id"] == nil { return true }
        guard let id = event["session_id"] as? String, !id.isEmpty,
              session == nil || session == id, event["sequence"] as? Int == sequence + 1,
              let next = event["elapsed_ms"] as? Int, next >= elapsed else { return false }
        session = id
        sequence += 1
        elapsed = next
        completed = kind == "session_completed"
        return true
    }

    var finished: Bool { session == nil || completed }
}

/// A private JSON-lines subprocess. No HTTP server or cloud inference.
final class WorkerBridge: @unchecked Sendable {
    private var process: Process?
    private let input = Pipe()
    private let queue = DispatchQueue(label: "captionflow.worker.write")
    private let lock = NSLock()
    private let maximumAudioBytes: Int
    private var queuedAudioBytes = 0
    private var acceptingAudio = false
    private var failed = false
    private var useBinaryAudio = false
    private let readerFinished = DispatchGroup()
    var onEvent: (@Sendable ([String: Any]) -> Void)?
    var onExit: (@Sendable (String) -> Void)?
    init(maximumAudioBytes: Int = 25 * 16000 * 4) {
        self.maximumAudioBytes = maximumAudioBytes
        signal(SIGPIPE, SIG_IGN)
    }
    static var support: URL {
        FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent(offlineAssets == nil ? "CaptionFlow" : "CaptionFlow Offline")
    }
    static let offlineAssets: URL? = {
        guard let directory = Bundle.main.resourceURL?.appendingPathComponent("offline"),
              FileManager.default.fileExists(atPath: directory.appendingPathComponent("offline-only.json").path)
        else { return nil }
        return directory
    }()
    static var modelCache: URL { (offlineAssets ?? support).appendingPathComponent("models") }
    static var runtime: URL {
        let name = Preferences.supportsMLX ? "runtime" : "runtime-x86_64"
        return support.appendingPathComponent(Bundle.main.bundleIdentifier == "dev.captionflow.gpui" ? "GPUI/" + name : name)
    }
    static func bundledPython(in resources: URL?) -> URL? {
        guard let path = resources?.appendingPathComponent("python/bin/python3"), FileManager.default.isExecutableFile(atPath: path.path) else { return nil }
        return path
    }
    static func nativeWorker(beside executable: URL? = Bundle.main.executableURL) -> URL? {
        if let override = ProcessInfo.processInfo.environment["CAPTIONFLOW_NATIVE_WORKER"],
           !override.isEmpty, FileManager.default.isExecutableFile(atPath: override) {
            return URL(fileURLWithPath: override)
        }
        guard let sibling = executable?.deletingLastPathComponent().appendingPathComponent("CaptionFlowWorker"),
              FileManager.default.isExecutableFile(atPath: sibling.path) else { return nil }
        return sibling
    }
    static func resolveNativeConfiguration(_ configuration: [String: Any], support: URL = WorkerBridge.support) -> [String: Any]? {
        if ProcessInfo.processInfo.environment["CAPTIONFLOW_FORCE_PYTHON_WORKER"] == "1" {
            return nil
        }
        if Preferences.cohereSpeechModels.contains(configuration["speech_model"] as? String ?? "") {
            return configuration
        }
        let targets = (configuration["targets"] as? [String])?.filter { !$0.isEmpty } ?? []
        if configuration["speech_backend"] as? String == "nemo" {
            if targets.isEmpty || configuration["translation_backend"] as? String == "llama" {
                return configuration
            }
            return nil
        }
        guard configuration["speech_model"] as? String == "nvidia/nemotron-3.5-asr-streaming-0.6b" else {
            return nil
        }
        let fm = FileManager.default
        let intel = !Preferences.supportsMLX
        let backend = intel ? "cpu" : "metal"
        let key = intel ? "macos-x86_64-cpu" : "macos-aarch64-metal"
        let sdk = support.appendingPathComponent("runtimes/nemo-\(key)")
        let model = support.appendingPathComponent("models/nemotron-3.5-asr-streaming-0.6b.q8_0.gguf")
        let allowDownloads = configuration["allow_downloads"] as? Bool ?? false
        let selectedTx = (configuration["translation_model"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let txCompatibleWithNative: Bool = {
            if targets.isEmpty { return true }
            if selectedTx == Preferences.hyMT2GGUFTranslationModel || (intel && selectedTx.isEmpty) { return true }
            if selectedTx.lowercased().hasSuffix(".gguf") {
                return fm.fileExists(atPath: (selectedTx as NSString).expandingTildeInPath)
            }
            return false
        }()
        guard txCompatibleWithNative else { return nil }

        // First-run zero-Python path: CaptionFlowWorker downloads & SHA-256 verifies
        // the pinned NeMo SDK, Nemotron GGUF, optional Sortformer GGUF, and llama-server natively.
        if allowDownloads,
           !(fm.fileExists(atPath: sdk.appendingPathComponent(".complete").path) && fm.fileExists(atPath: model.path)) {
            return configuration
        }
        guard fm.fileExists(atPath: sdk.appendingPathComponent(".complete").path),
              fm.fileExists(atPath: model.path) else {
            return nil
        }
        var resolved = configuration
        resolved["speech_backend"] = "nemo"
        resolved["native_backend"] = backend
        resolved["native_sdk"] = sdk.path
        resolved["speech_model"] = model.path
        resolved["gpu"] = intel ? -1 : 0
        resolved["nemotron_right_context"] = resolved["nemotron_right_context"] ?? 3

        if let diar = (configuration["diarization_model"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines),
           !diar.isEmpty {
            let diarPath = diar == "nvidia/Nemotron-3-Diarization"
                ? support.appendingPathComponent("models/Nemotron-3-Diarization.q8_0.gguf").path
                : (diar as NSString).expandingTildeInPath
            if !fm.fileExists(atPath: diarPath) {
                if allowDownloads && diar == "nvidia/Nemotron-3-Diarization" {
                    return configuration
                }
                return nil
            }
            resolved["diarization_model"] = diarPath
        }

        if !targets.isEmpty {
            let txPath = selectedTx == Preferences.hyMT2GGUFTranslationModel || (intel && selectedTx.isEmpty)
                ? support.appendingPathComponent("models/Hy-MT2-1.8B-Q4_K_M.gguf").path
                : (selectedTx as NSString).expandingTildeInPath
            let llamaKey = intel ? "macos-x86_64-cpu" : "macos-aarch64"
            let llamaDir = support.appendingPathComponent("runtimes/llama-\(llamaKey)")
            guard fm.fileExists(atPath: llamaDir.appendingPathComponent(".complete").path),
                  fm.fileExists(atPath: txPath),
                  let enumerator = fm.enumerator(at: llamaDir, includingPropertiesForKeys: nil),
                  let llamaServer = (enumerator.allObjects as? [URL])?.first(where: { $0.lastPathComponent == "llama-server" && fm.isExecutableFile(atPath: $0.path) }) else {
                if allowDownloads && (selectedTx == Preferences.hyMT2GGUFTranslationModel || intel) {
                    return configuration
                }
                return nil
            }
            resolved["translation_backend"] = "llama"
            resolved["translation_model_type"] = "hunyuan_v1_dense"
            resolved["translation_model"] = txPath
            resolved["llama_server"] = llamaServer.path
        }
        return resolved
    }
    static var python: URL { bundledPython(in: Bundle.main.resourceURL) ?? runtime.appendingPathComponent("bin/python3") }
    static var resources: URL {
        if let resources = Bundle.main.url(forResource: "worker", withExtension: nil) { return resources }
        #if SWIFT_PACKAGE
        return Bundle.module.url(forResource: "worker", withExtension: nil)!
        #else
        fatalError("Missing bundled worker resources")
        #endif
    }
    static var isInstalled: Bool {
        bundledPython(in: Bundle.main.resourceURL) != nil || runtimeIsInstalled(at: runtime, requirements: resources.appendingPathComponent("requirements.txt"))
    }
    static func requirementsFingerprint(_ requirements: URL) throws -> Data {
        let digest = SHA256.hash(data: try Data(contentsOf: requirements))
        return Data(digest.map { String(format: "%02x", $0) }.joined().utf8)
    }
    static func runtimeIsInstalled(at runtime: URL, requirements: URL) -> Bool {
        guard FileManager.default.isExecutableFile(atPath: runtime.appendingPathComponent("bin/python3").path),
              let expected = try? requirementsFingerprint(requirements),
              let actual = try? Data(contentsOf: runtime.appendingPathComponent(".requirements-sha256")) else { return false }
        return actual == expected
    }

    /// Finds a Python 3.11–3.13 interpreter so nobody has to type a path.
    static func findPython(preferring preferred: String) -> String? {
        let versions = ["3.11", "3.12", "3.13"]
        var candidates = [preferred]
        for prefix in ["/opt/homebrew/bin", "/usr/local/bin"] {
            candidates += versions.map { "\(prefix)/python\($0)" }
        }
        candidates += versions.map { "/Library/Frameworks/Python.framework/Versions/\($0)/bin/python3" }
        candidates += ["/opt/homebrew/bin/python3", "/usr/local/bin/python3", "/usr/bin/python3"]
        return candidates.first { path in
            guard FileManager.default.isExecutableFile(atPath: path) else { return false }
            let p = Process(); p.executableURL = URL(fileURLWithPath: path)
            p.arguments = ["-c", "import sys, venv; sys.exit(0 if (3, 11) <= sys.version_info[:2] <= (3, 13) else 1)"]
            p.standardOutput = FileHandle.nullDevice; p.standardError = FileHandle.nullDevice
            guard (try? p.run()) != nil else { return false }
            p.waitUntilExit()
            return p.terminationStatus == 0
        }
    }

    static func install(preferring pythonPath: String, progress: @escaping @Sendable (String) -> Void) async throws {
        try await Task.detached {
            try FileManager.default.createDirectory(at: support, withIntermediateDirectories: true)
            let requirements = resources.appendingPathComponent("requirements.txt")
            let fingerprint = try requirementsFingerprint(requirements)
            let marker = runtime.appendingPathComponent(".requirements-sha256")
            if FileManager.default.fileExists(atPath: marker.path) { try FileManager.default.removeItem(at: marker) }
            func run(_ executable: String, _ arguments: [String]) throws {
                let p = Process(); p.executableURL = URL(fileURLWithPath: executable); p.arguments = arguments
                let log = Pipe(); p.standardOutput = log; p.standardError = log
                try p.run()
                var tail = ""
                while true {
                    let data = log.fileHandleForReading.availableData
                    if data.isEmpty { break }
                    let text = String(decoding: data, as: UTF8.self)
                    tail = String((tail + text).suffix(3000))
                }
                p.waitUntilExit()
                if p.terminationStatus != 0 {
                    // Keep the whole log for diagnosis; show only its last line.
                    try? tail.write(to: support.appendingPathComponent("setup.log"), atomically: true, encoding: .utf8)
                    let last = tail.split(separator: "\n").last.map(String.init) ?? "Exit status \(p.terminationStatus)"
                    throw NSError(domain: "Runtime setup", code: Int(p.terminationStatus), userInfo: [NSLocalizedDescriptionKey: last])
                }
            }
            // An existing environment is updated in place, which is much faster.
            let existing = runtime.appendingPathComponent("bin/python3").path
            let reusable = FileManager.default.isExecutableFile(atPath: existing) && (try? run(existing, ["-c", "import pip"])) != nil
            if !reusable {
                guard let base = findPython(preferring: pythonPath) else {
                    throw NSError(domain: "Runtime setup", code: 1, userInfo: [NSLocalizedDescriptionKey:
                        "This build needs Python 3.11 on your Mac. Install it from python.org, then press Start again."])
                }
                progress("Setting up CaptionFlow (first run only)…")
                try? FileManager.default.removeItem(at: runtime)
                try FileManager.default.createDirectory(at: runtime.deletingLastPathComponent(), withIntermediateDirectories: true)
                try run(base, ["-m", "venv", runtime.path])
            }
            progress("Downloading the speech engine (first run only)…")
            try run(python.path, ["-m", "pip", "install", "--disable-pip-version-check", "-r", requirements.path])
            try fingerprint.write(to: marker, options: .atomic)
        }.value
    }
    func start(configuration: [String: Any], executable: URL = WorkerBridge.python, arguments: [String]? = nil) throws {
        var effectiveConfiguration = configuration
        var launchExecutable = executable
        var launchArguments = arguments ?? ["-u", Self.resources.appendingPathComponent("worker.py").path]
        var binaryAudio = false
        if arguments == nil, executable == Self.python,
           let worker = Self.nativeWorker(),
           let resolved = Self.resolveNativeConfiguration(configuration) {
            effectiveConfiguration = resolved
            launchExecutable = worker
            launchArguments = []
            binaryAudio = true
        }
        if !binaryAudio, arguments == nil, Preferences.cohereSpeechModels.contains(configuration["speech_model"] as? String ?? "") {
            throw NSError(domain: "CaptionFlow inference", code: 1, userInfo: [
                NSLocalizedDescriptionKey: "Cohere Transcribe 2 requires the native CaptionFlow worker."
            ])
        }
        useBinaryAudio = binaryAudio
        let p = Process(); p.executableURL = launchExecutable
        p.arguments = launchArguments
        var environment = ProcessInfo.processInfo.environment
        environment["PYTHONUNBUFFERED"] = "1"; environment["TOKENIZERS_PARALLELISM"] = "false"
        environment["PYTHONDONTWRITEBYTECODE"] = "1" // Keep the signed resource directory immutable.
        environment["HF_HUB_DISABLE_TELEMETRY"] = "1"
        // The standard HTTPS path is more reliable on filtered networks and proxies.
        environment["HF_HUB_DISABLE_XET"] = "1"
        p.environment = environment
        let output = Pipe(); let errors = Pipe()
        p.standardInput = input; p.standardOutput = output; p.standardError = errors
        // Consume stderr so download progress cannot fill the pipe. It is not persisted.
        errors.fileHandleForReading.readabilityHandler = { handle in _ = handle.availableData }
        try p.run(); process = p
        lock.lock(); acceptingAudio = true; lock.unlock()
        readerFinished.enter()
        let readerFinished = self.readerFinished
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            defer { readerFinished.leave() }
            var buffer = Data()
            var stream = WorkerEventStream()
            while true {
                let done = autoreleasepool { () -> Bool in
                    let data = output.fileHandleForReading.availableData
                    if data.isEmpty { return true }
                    buffer.append(data)
                    while let end = buffer.firstIndex(of: 10) {
                        let line = buffer[..<end]; buffer.removeSubrange(...end)
                        if let value = try? JSONSerialization.jsonObject(with: line) as? [String: Any], stream.accept(value) {
                            self?.onEvent?(value)
                        } else {
                            self?.reportFailure("Invalid or missing worker event. Transcript may be incomplete.")
                        }
                    }
                    return false
                }
                if done { break }
            }
            // Drain protocol errors before reporting a generic process exit.
            if !stream.finished || !buffer.isEmpty {
                self?.reportFailure("Worker stopped before confirming completion.")
            }
            p.waitUntilExit()
            errors.fileHandleForReading.readabilityHandler = nil
            self?.onExit?("Inference worker exited (\(p.terminationStatus)).")
        }
        send(effectiveConfiguration)
    }
    func send(_ object: [String: Any]) {
        guard let data = try? JSONSerialization.data(withJSONObject: object) else { return }
        queue.async { [weak self] in self?.write(data + Data([10])) }
    }
    func sendAudio(_ data: Data) {
        lock.lock()
        guard acceptingAudio else { lock.unlock(); return }
        guard queuedAudioBytes + data.count <= maximumAudioBytes else {
            acceptingAudio = false; lock.unlock()
            reportFailure("Audio delivery fell more than 25 seconds behind. Listening stopped to avoid losing speech.")
            return
        }
        queuedAudioBytes += data.count
        // Enqueue while locked so stop cannot overtake an accepted frame.
        queue.async { [self] in
            defer { lock.lock(); queuedAudioBytes -= data.count; lock.unlock() }
            writeAudio(data)
        }
        lock.unlock()
    }
    private func reportFailure(_ message: String) {
        lock.lock()
        guard !failed else { lock.unlock(); return }
        failed = true; acceptingAudio = false; lock.unlock()
        onEvent?(["type": "error", "message": message])
    }
    private func write(_ data: Data) {
        do { try input.fileHandleForWriting.write(contentsOf: data) }
        catch { reportFailure("Could not deliver audio to the inference worker: \(error.localizedDescription)") }
    }
    private func writeAudio(_ data: Data) {
        if useBinaryAudio {
            var frame = Data(capacity: 5 + data.count)
            frame.append(0)
            var length = UInt32(data.count).littleEndian
            withUnsafeBytes(of: &length) { frame.append(contentsOf: $0) }
            frame.append(data)
            write(frame)
            return
        }
        do {
            let message = try JSONSerialization.data(withJSONObject: ["type": "audio", "pcm": data.base64EncodedString()])
            write(message + Data([10]))
        } catch { reportFailure("Could not encode captured audio: \(error.localizedDescription)") }
    }
    private func beginFinish(recording: [Data]) -> Process? {
        guard let p = process else { return nil }
        lock.lock(); acceptingAudio = false
        queue.async { [self] in
            for packet in recording {
                guard p.isRunning else { return }
                writeAudio(packet)
            }
            write(Data("{\"type\":\"stop\"}\n".utf8))
            try? input.fileHandleForWriting.close()
        }
        lock.unlock()
        return p
    }
    func finish(timeout: TimeInterval = 60, recording: [Data] = []) async throws {
        guard let p = beginFinish(recording: recording) else { return }
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
            DispatchQueue.global(qos: .userInitiated).async { [self] in
                guard readerFinished.wait(timeout: .now() + timeout) == .success else {
                    stop()
                    // stop escalates after one second. A descendant can keep stdout
                    // open even after the worker exits, so bound the extra wait.
                    _ = readerFinished.wait(timeout: .now() + .milliseconds(1250))
                    continuation.resume(throwing: NSError(domain: "Worker shutdown", code: 1, userInfo: [NSLocalizedDescriptionKey: "The inference worker did not finish draining within \(Int(timeout)) seconds."]))
                    return
                }
                guard p.terminationStatus == 0 else {
                    continuation.resume(throwing: NSError(domain: "Worker shutdown", code: Int(p.terminationStatus), userInfo: [NSLocalizedDescriptionKey: "The inference worker exited before shutdown completed (\(p.terminationStatus))."]))
                    return
                }
                lock.lock()
                let interrupted = failed
                lock.unlock()
                if interrupted {
                    continuation.resume(throwing: NSError(domain: "Worker shutdown", code: 2, userInfo: [NSLocalizedDescriptionKey: "Worker delivery was incomplete."]))
                } else {
                    continuation.resume()
                }
            }
        }
        process = nil
    }
    func stop() {
        lock.lock(); acceptingAudio = false; lock.unlock()
        onExit = nil; onEvent = nil
        if let p = process, p.isRunning {
            p.terminate()
            DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + 1) {
                if p.isRunning { Darwin.kill(p.processIdentifier, SIGKILL) }
            }
        }
        let handle = input.fileHandleForWriting
        queue.async { try? handle.close() }
        process = nil
    }
    deinit { stop() }
}
