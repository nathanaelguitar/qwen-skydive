import AVFoundation
import CoreVideo
import Foundation

/// Hidden `--selftest` mode: encodes synthetic frames through the same
/// `H264ClipEncoder` the agent uses and inspects the resulting MP4. It needs
/// no screen permission and no server, so it can verify the clip pipeline on
/// a machine where the Spark is unreachable.
enum SelfTest {
    /// Pure state-machine checks for the permission onboarding policy. Needs
    /// no TCC interaction, no window and no server.
    static func runPermissions() -> Int32 {
        var failures: [String] = []
        var checks = 0

        func check(_ condition: Bool, _ message: String) {
            checks += 1
            if !condition { failures.append(message) }
        }

        let none = PermissionSnapshot()
        let all = PermissionSnapshot(screenRecording: .granted,
                                     accessibility: .granted,
                                     inputMonitoring: .granted,
                                     microphone: .granted,
                                     speechRecognition: .granted)
        let preview = OnboardingConstraints(live: false, voice: false)
        let live = OnboardingConstraints(live: true, voice: false)
        let voice = OnboardingConstraints(live: false, voice: true)

        // Dry run with Screen Recording on is ready immediately.
        var e = OnboardingPolicy.evaluate(launch: all, current: all, constraints: preview)
        check(!e.needsWindow, "granted dry-run should not need a window")
        check(e.required == [.screenRecording], "dry-run only requires Screen Recording")

        // Dry run with nothing granted lists exactly Screen Recording.
        e = OnboardingPolicy.evaluate(launch: none, current: none, constraints: preview)
        check(e.needsWindow, "missing Screen Recording should need a window")
        check(e.missingRequired == [.screenRecording], "dry-run missing should be [Screen Recording]")
        check(e.voiceRequirements.isEmpty, "dry-run should not ask for voice")

        // Live adds Accessibility and Input Monitoring.
        e = OnboardingPolicy.evaluate(launch: none, current: none, constraints: live)
        check(e.required == [.screenRecording, .accessibility, .inputMonitoring],
              "live should require screen, accessibility and input monitoring")

        // Missing just Input Monitoring still blocks live.
        let livePartial = PermissionSnapshot(screenRecording: .granted,
                                             accessibility: .granted,
                                             inputMonitoring: .denied)
        e = OnboardingPolicy.evaluate(launch: livePartial, current: livePartial, constraints: live)
        check(e.missingRequired == [.inputMonitoring], "live should still need Input Monitoring")
        check(e.needsWindow, "missing Input Monitoring should need a window")

        // Screen Recording granted after launch requires a restart even when
        // everything else is already granted.
        e = OnboardingPolicy.evaluate(launch: none, current: all, constraints: preview)
        check(e.screenGrantedAfterLaunch, "screen granted after launch should set restart flag")
        check(e.needsWindow, "screen granted after launch should still need a restart")
        check(e.hasAllRequired, "screen granted after launch still satisfies required")

        // Voice asked but missing: window stays up until granted or skipped.
        var snap = PermissionSnapshot(screenRecording: .granted)
        e = OnboardingPolicy.evaluate(launch: snap, current: snap, constraints: voice)
        check(e.missingVoice == [.microphone, .speechRecognition], "voice missing should list mic and speech")
        check(e.needsWindow, "missing voice should keep the window open")
        check(e.hasAllRequired, "voice is optional for the required set")

        // Voice granted: ready, no window.
        e = OnboardingPolicy.evaluate(launch: all, current: all, constraints: voice)
        check(!e.needsWindow && e.voiceReady, "granted voice should be ready")
        check(e.voiceRequirements == [.microphone, .speechRecognition], "voice requirements order")

        // Voice off ignores microphone and speech entirely.
        snap = PermissionSnapshot(screenRecording: .granted, microphone: .denied, speechRecognition: .restricted)
        e = OnboardingPolicy.evaluate(launch: snap, current: snap, constraints: preview)
        check(!e.needsWindow && e.voiceRequirements.isEmpty, "voice off should ignore mic/speech")

        // Restricted and denied both count as missing.
        snap = PermissionSnapshot(screenRecording: .restricted)
        e = OnboardingPolicy.evaluate(launch: snap, current: snap, constraints: preview)
        check(e.missingRequired == [.screenRecording], "restricted should count as missing")

        // Relaunch arguments: order kept, --voice dropped only when skipped,
        // hostile goal/key text survives verbatim.
        let hostile = ["--goal", "rm -rf; $(touch pwned) `id` \"q\"", "--live", "--voice",
                       "--api-key", "s3cr3t$HOME"]
        check(Relaunch.relaunchArguments(from: hostile, skipVoice: false) == hostile,
              "relaunch without skipVoice should keep arguments unchanged")
        let stripped = Relaunch.relaunchArguments(from: hostile, skipVoice: true)
        check(stripped == ["--goal", "rm -rf; $(touch pwned) `id` \"q\"", "--live",
                           "--api-key", "s3cr3t$HOME"],
              "relaunch with skipVoice should remove only --voice")
        check(Relaunch.relaunchArguments(from: ["--goal", "--voice"], skipVoice: true)
              == ["--goal"], "value-less trailing --voice should be removed")

        print("selftest: permissions \(checks - failures.count)/\(checks) checks passed")
        if failures.isEmpty {
            print("selftest: OK — permission onboarding policy")
            return 0
        }
        for failure in failures { print("selftest: FAIL — \(failure)") }
        return 1
    }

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
}
