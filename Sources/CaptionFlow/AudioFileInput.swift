@preconcurrency import AVFoundation

enum AudioFileInput {
    /// Decode in bounded chunks and pace them like live input so the caption
    /// pipeline can present each utterance as it arrives.
    static func stream(_ url: URL, onAudio: @Sendable (Data, Float) -> Void) async throws {
        let sampleRate = 16_000.0
        let format = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: sampleRate, channels: 1, interleaved: false)!
        guard let file = try? AVAudioFile(forReading: url), file.length > 0,
              let converter = AVAudioConverter(from: file.processingFormat, to: format),
              let input = AVAudioPCMBuffer(pcmFormat: file.processingFormat, frameCapacity: 4096),
              let output = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 3200) else {
            throw NSError(domain: "Audio file", code: 1, userInfo: [
                NSLocalizedDescriptionKey: "Choose a non-empty audio file supported by macOS."
            ])
        }
        let length = file.length
        converter.downmix = true
        let clock = ContinuousClock()
        var ended = false
        var readError: Error?
        while true {
            try Task.checkCancellation()
            let start = clock.now
            output.frameLength = 0
            var conversionError: NSError?
            let status = converter.convert(to: output, error: &conversionError) { packets, inputStatus in
                let remaining = length - file.framePosition
                if !ended, remaining > 0 {
                    do {
                        let count = min(AVAudioFramePosition(packets), AVAudioFramePosition(input.frameCapacity), remaining)
                        try file.read(into: input, frameCount: AVAudioFrameCount(count))
                        if input.frameLength > 0 {
                            inputStatus.pointee = .haveData
                            return input
                        }
                    } catch {
                        readError = error
                    }
                    ended = true
                }
                inputStatus.pointee = .endOfStream
                return nil
            }
            if let error = readError ?? conversionError { throw error }
            if status == .error {
                throw NSError(domain: "Audio file", code: 2, userInfo: [
                    NSLocalizedDescriptionKey: "Could not convert the file to caption audio."
                ])
            }
            if output.frameLength > 0, let samples = output.floatChannelData?[0] {
                try Task.checkCancellation()
                let frames = Int(output.frameLength)
                let energy = UnsafeBufferPointer(start: samples, count: frames).reduce(Float(0)) { $0 + $1 * $1 }
                let level = sqrt(energy / Float(frames))
                onAudio(Data(bytes: samples, count: frames * MemoryLayout<Float>.size), level)
                try await clock.sleep(until: start.advanced(by: .seconds(Double(frames) / sampleRate)))
            }
            if status == .endOfStream { return }
        }
    }
}
