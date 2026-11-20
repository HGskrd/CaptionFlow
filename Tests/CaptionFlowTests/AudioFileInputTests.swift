import AVFoundation
import os
import XCTest
@testable import CaptionFlow

final class AudioFileInputTests: XCTestCase {
    func testStereoRecordingResamplesAndDeliversItsPartialFinalPacket() async throws {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString + ".wav")
        defer { try? FileManager.default.removeItem(at: url) }
        try writeRecording(to: url)

        let packetSizes = OSAllocatedUnfairLock(initialState: [Int]())
        try await AudioFileInput.stream(url) { packet, _ in
            packetSizes.withLock { $0.append(packet.count / MemoryLayout<Float>.size) }
        }
        XCTAssertEqual(packetSizes.withLock { $0 }, [3200, 600])
    }

    private func writeRecording(to url: URL) throws {
        let format = try XCTUnwrap(AVAudioFormat(standardFormatWithSampleRate: 48_000, channels: 2))
        let buffer = try XCTUnwrap(AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 11_400))
        buffer.frameLength = buffer.frameCapacity
        let channels = try XCTUnwrap(buffer.floatChannelData)
        for channel in 0..<Int(format.channelCount) {
            channels[channel].initialize(repeating: 0, count: Int(buffer.frameLength))
        }
        let file = try AVAudioFile(forWriting: url, settings: format.settings)
        try file.write(from: buffer)
    }
}
