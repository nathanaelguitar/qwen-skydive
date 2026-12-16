import AVFoundation
import CoreVideo
import Foundation

/// Hidden `--selftest` mode: encodes synthetic frames through the same
/// `H264ClipEncoder` the agent uses and inspects the resulting MP4. It needs
/// no screen permission and no server, so it can verify the clip pipeline on
/// a machine where the Spark is unreachable.
enum SelfTest {
    static func run() async -> Int32 {
        let width = 1280, height = 720, fps = 4.0
        var failures: [String] = []

        let encoder: H264ClipEncoder
        do {
            encoder = try H264ClipEncoder(width: width, height: height, fps: fps)
            try encoder.start()
        } catch {
            print("selftest: encoder setup failed — \(error)")
            return 1
        }

        // Five frames over 1.0 s, matching a 1.0-1.5 s window at 4 fps.
        var times: [Double] = []
        do {
            for index in 0..<5 {
                guard let buffer = syntheticFrame(width: width, height: height, phase: index) else {
                    print("selftest: could not create pixel buffer")
                    return 1
                }
                let seconds = Double(index) / fps
                times.append(seconds)
                try encoder.append(buffer, at: seconds)
            }
        } catch {
            print("selftest: frame append failed — \(error)")
            return 1
        }

        let bytes: Data
        do {
            bytes = try await encoder.finish()
        } catch {
            print("selftest: finish failed — \(error)")
            return 1
        }

        if bytes.isEmpty { failures.append("clip is empty") }
        // 5 frames ending at 1.0 s: the last sample's duration is one frame
        // interval, so the asset should report about 1.25 s.
        let url = FileManager.default.temporaryDirectory
            .appendingPathComponent("skydive-selftest-\(UUID().uuidString).mp4")
        try? bytes.write(to: url)
        let asset = AVURLAsset(url: url)
        let duration = (try? await asset.load(.duration)).map { CMTimeGetSeconds($0) } ?? 0
        let tracks = (try? await asset.loadTracks(withMediaType: .video)) ?? []
        let size = (try? await tracks.first?.load(.naturalSize)) ?? .zero
        try? FileManager.default.removeItem(at: url)

        let expected = times.last! + 1.0 / fps
        if abs(duration - expected) > 0.15 {
            failures.append(String(format: "duration %.3fs, expected about %.3fs", duration, expected))
        }
        if tracks.isEmpty { failures.append("no video track in the clip") }
        if size.width != CGFloat(width) || size.height != CGFloat(height) {
            failures.append("track size \(Int(size.width))x\(Int(size.height)), expected \(width)x\(height)")
        }

        print("selftest: clip \(bytes.count) bytes, duration \(String(format: "%.3f", duration))s, track \(Int(size.width))x\(Int(size.height))")
        if failures.isEmpty {
            print("selftest: OK — encoder produces a valid timed H.264 clip")
            return 0
        }
        for failure in failures { print("selftest: FAIL — \(failure)") }
        return 1
    }

    /// A simple moving gradient in NV12 video range.
    private static func syntheticFrame(width: Int, height: Int, phase: Int) -> CVPixelBuffer? {
        var buffer: CVPixelBuffer?
        let attributes: [String: Any] = [
            kCVPixelBufferPixelFormatTypeKey as String:
                Int(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange),
            kCVPixelBufferWidthKey as String: width,
            kCVPixelBufferHeightKey as String: height,
            kCVPixelBufferIOSurfacePropertiesKey as String: [:] as [String: Any],
        ]
        guard CVPixelBufferCreate(kCFAllocatorDefault, width, height,
                                  kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                                  attributes as CFDictionary, &buffer) == kCVReturnSuccess,
              let buffer else { return nil }
        CVPixelBufferLockBaseAddress(buffer, [])
        defer { CVPixelBufferUnlockBaseAddress(buffer, []) }
        guard let yBase = CVPixelBufferGetBaseAddressOfPlane(buffer, 0) else { return nil }
        let stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, 0)
        let yPlane = yBase.assumingMemoryBound(to: UInt8.self)
        for row in 0..<height {
            let value = UInt8(16 + ((row + phase * 10) % 200))
            yPlane.advanced(by: row * stride).update(repeating: value, count: width)
        }
        if let uvBase = CVPixelBufferGetBaseAddressOfPlane(buffer, 1) {
            let uvStride = CVPixelBufferGetBytesPerRowOfPlane(buffer, 1)
            let uv = uvBase.assumingMemoryBound(to: UInt8.self)
            for row in 0..<(height / 2) {
                uv.advanced(by: row * uvStride).update(repeating: 128, count: width)
            }
        }
        return buffer
    }
}
