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
        let codec = (try? await tracks.first?.load(.formatDescriptions))?
            .first.map { fourCC(CMFormatDescriptionGetMediaSubType($0)) } ?? "none"

        let expected = times.last! + 1.0 / fps
        if abs(duration - expected) > 0.15 {
            failures.append(String(format: "duration %.3fs, expected about %.3fs", duration, expected))
        }
        if tracks.isEmpty { failures.append("no video track in the clip") }
        if size.width != CGFloat(width) || size.height != CGFloat(height) {
            failures.append("track size \(Int(size.width))x\(Int(size.height)), expected \(width)x\(height)")
        }
        if codec != "avc1" { failures.append("codec is \(codec), expected avc1 (H.264)") }

        // A duration check alone can pass on a clip that dropped frames, so
        // decode the samples and verify there are five and that their
        // presentation times are the ones handed to the encoder.
        let sampleTimes = decodeSampleTimes(asset: asset, track: tracks.first)
        if sampleTimes.count != times.count {
            failures.append("\(sampleTimes.count) samples decoded, expected \(times.count)")
        }
        for (index, actual) in sampleTimes.enumerated() where index < times.count {
            if abs(actual - times[index]) > 0.02 {
                failures.append(String(format: "sample %d at %.3fs, expected %.3fs",
                                       index, actual, times[index]))
            }
        }

        failures.append(contentsOf: fnTapFailures())
        failures.append(contentsOf: schemaFailures())
        failures.append(contentsOf: syntheticMarkerFailures())
        print("selftest: clip \(bytes.count) bytes, duration \(String(format: "%.3f", duration))s, track \(Int(size.width))x\(Int(size.height)), \(sampleTimes.count) samples, codec \(codec)")
        if failures.isEmpty {
            print("selftest: OK — encoder produces a valid timed H.264 clip")
            try? FileManager.default.removeItem(at: url)
            return 0
        }
        for failure in failures { print("selftest: FAIL — \(failure)") }
        try? FileManager.default.removeItem(at: url)
        return 1
    }

    /// Renders a CoreMedia four-character code as text ('avc1').
    private static func fourCC(_ code: FourCharCode) -> String {
        let bytes = [24, 16, 8, 0].map { UInt8((code >> $0) & 0xFF) }
        return String(bytes: bytes, encoding: .ascii) ?? "\(code)"
    }

    /// Presentation times of every decoded video sample, in order.
    private static func decodeSampleTimes(asset: AVAsset, track: AVAssetTrack?) -> [Double] {
        guard let track, let reader = try? AVAssetReader(asset: asset) else { return [] }
        let output = AVAssetReaderTrackOutput(
            track: track,
            outputSettings: [kCVPixelBufferPixelFormatTypeKey as String:
                                Int(kCVPixelFormatType_32BGRA)])
        guard reader.canAdd(output) else { return [] }
        reader.add(output)
        guard reader.startReading() else { return [] }
        var times: [Double] = []
        while let sample = output.copyNextSampleBuffer() {
            times.append(CMTimeGetSeconds(CMSampleBufferGetPresentationTimeStamp(sample)))
        }
        return times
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

    /// The fn-tap shortcut logic: a quick lone press counts; a hold, a combo
    /// with another key or modifier, or a stray release does not.
    static func fnTapFailures() -> [String] {
        var failures: [String] = []
        func check(_ name: String, _ got: Bool, _ want: Bool) {
            if got != want { failures.append("fn tap: \(name) gave \(got), wanted \(want)") }
        }
        var d = FnTapDetector()
        _ = d.flagsChanged(fnDown: true, otherModifiers: false, at: 0)
        check("quick lone tap", d.flagsChanged(fnDown: false, otherModifiers: false, at: 0.2), true)
        d = FnTapDetector()
        _ = d.flagsChanged(fnDown: true, otherModifiers: false, at: 0)
        check("long hold", d.flagsChanged(fnDown: false, otherModifiers: false, at: 0.9), false)
        d = FnTapDetector()
        _ = d.flagsChanged(fnDown: true, otherModifiers: false, at: 0)
        d.keyPressed()
        check("fn+key combo", d.flagsChanged(fnDown: false, otherModifiers: false, at: 0.2), false)
        d = FnTapDetector()
        _ = d.flagsChanged(fnDown: true, otherModifiers: true, at: 0)
        check("fn+modifier", d.flagsChanged(fnDown: false, otherModifiers: false, at: 0.2), false)
        d = FnTapDetector()
        check("release with no press", d.flagsChanged(fnDown: false, otherModifiers: false, at: 1), false)
        d = FnTapDetector()
        _ = d.flagsChanged(fnDown: true, otherModifiers: false, at: 0)
        _ = d.flagsChanged(fnDown: false, otherModifiers: false, at: 0.1)
        _ = d.flagsChanged(fnDown: true, otherModifiers: false, at: 5)
        check("second tap works", d.flagsChanged(fnDown: false, otherModifiers: false, at: 5.1), true)
        return failures
    }

    /// Hidden `--probe-server`: sends a synthetic 5-frame clip through the real
    /// `BasaltClient` to the configured server and prints the parsed reply.
    /// Proves the video request format, auth and JSON schema end to end
    /// without needing screen permission.
    static func probeServer(endpoint: URL, model: String, apiKey: String?) async -> Int32 {
        do {
            let encoder = try H264ClipEncoder(width: 1280, height: 720, fps: 4)
            try encoder.start()
            for index in 0..<5 {
                guard let buffer = syntheticFrame(width: 1280, height: 720, phase: index) else { return 1 }
                try encoder.append(buffer, at: Double(index) / 4)
            }
            let clip = try await encoder.finish()
            let config = Config(endpoint: endpoint, apiKey: apiKey, model: model,
                                goal: "Describe the moving shapes in the clip in your thought, then set status done.",
                                fps: 4, reasoning: .none, live: false)
            let client = BasaltClient(config: config)
            client.seed(goal: config.goal)
            let started = Date()
            let reply = try await client.send(videoBase64: clip.base64EncodedString())
            print("probe: HTTP ok in \(String(format: "%.1f", Date().timeIntervalSince(started)))s, clip \(clip.count) bytes")
            print("probe: status=\(reply.status.rawValue) actions=\(reply.actions.count)")
            print("probe: thought — \(reply.thought)")
            return 0
        } catch {
            print("probe: FAILED — \(error)")
            return 1
        }
    }

    /// The model's reply schema, including the optional irreversible-step flag.
    static func schemaFailures() -> [String] {
        let json = """
        {"thought":"Sending it.","status":"acting","actions":[
          {"kind":"click","point_2d":[500,500]},
          {"kind":"key_press","key":"return","confirm":"Send the message to Sam"}]}
        """
        guard let reply = try? JSONDecoder().decode(AgentResponse.self, from: Data(json.utf8)) else {
            return ["schema: reply with a confirm field failed to decode"]
        }
        var failures: [String] = []
        if reply.actions.count != 2 { failures.append("schema: expected 2 actions, got \(reply.actions.count)") }
        if reply.actions.first?.confirm != nil { failures.append("schema: plain click should have no confirm") }
        if reply.actions.last?.confirm != "Send the message to Sam" { failures.append("schema: confirm text lost") }
        return failures
    }

    /// Events the executor makes carry a marker the taps and monitors use to
    /// tell the agent's input from the user's; ordinary events do not.
    static func syntheticMarkerFailures() -> [String] {
        var failures: [String] = []
        let marked = CGEventSource(stateID: .combinedSessionState)
        marked?.userData = SyntheticEvent.marker
        let ours = CGEvent(mouseEventSource: marked, mouseType: .leftMouseDown,
                           mouseCursorPosition: .zero, mouseButton: .left)
        if !SyntheticEvent.isOurs(ours) { failures.append("marker: agent event not recognised as ours") }
        let plain = CGEvent(mouseEventSource: CGEventSource(stateID: .hidSystemState), mouseType: .leftMouseDown,
                            mouseCursorPosition: .zero, mouseButton: .left)
        plain?.setIntegerValueField(.eventSourceUnixProcessID, value: 1)
        if SyntheticEvent.isOurs(plain) { failures.append("marker: an unmarked event was treated as ours") }
        if SyntheticEvent.isOurs(nil) { failures.append("marker: nil treated as ours") }
        return failures
    }
}
