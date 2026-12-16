import AVFoundation
import CoreGraphics
import CoreMedia
import CoreImage
import CoreVideo
import ScreenCaptureKit
import VideoToolbox

// MARK: - Rolling frame ring buffer

/// Keeps the most recent downsampled NV12 frames so a micro-clip can be
/// assembled retroactively. Thread-safe: frames arrive on the capture
/// queue, clips are assembled from the agent loop.
final class FrameRing: @unchecked Sendable {
    struct Entry {
        let buffer: CVPixelBuffer
        let at: Date
    }

    private var entries: [Entry] = []
    private let capacity: Int
    private let lock = NSLock()

    init(capacity: Int) { self.capacity = capacity }

    func append(_ entry: Entry) {
        lock.lock(); defer { lock.unlock() }
        entries.append(entry)
        if entries.count > capacity { entries.removeFirst(entries.count - capacity) }
    }

    /// Frames from the last `seconds`, oldest first, capped at `maxFrames`.
    func snapshot(seconds: Double, maxFrames: Int, now: Date = Date()) -> [Entry] {
        lock.lock(); defer { lock.unlock() }
        let cutoff = now.addingTimeInterval(-seconds)
        return Array(entries.filter { $0.at >= cutoff }.suffix(maxFrames))
    }

    var isEmpty: Bool {
        lock.lock(); defer { lock.unlock() }
        return entries.isEmpty
    }
}

// MARK: - In-memory H.264 micro-clip encoder

/// Encodes CVPixelBuffers into a real-time H.264 MP4 entirely in memory:
/// VideoToolbox does the hardware encode, AVAssetWriter multiplexes to a
/// temp file that is read once and immediately deleted.
final class H264ClipEncoder: @unchecked Sendable {
    private let writer: AVAssetWriter
    private let input: AVAssetWriterInput
    private var vtSession: VTCompressionSession?
    private let outputURL: URL
    private let frameTimescale: Int32
    private var framesEncoded = 0
    private var finished = false

    enum EncoderError: Error { case writerSetup, vtSession(OSStatus) }

    init(width: Int, height: Int, fps: Double) throws {
        self.frameTimescale = 1000
        let millis = Int32((1000.0 / fps).rounded())
        self.outputURL = FileManager.default.temporaryDirectory
            .appendingPathComponent("qwen-skydive-\(UUID().uuidString).mp4")
        do {
            writer = try AVAssetWriter(outputURL: outputURL, fileType: .mp4)
        } catch {
            throw EncoderError.writerSetup
        }
        input = AVAssetWriterInput(mediaType: .video, outputSettings: nil)
        input.expectsMediaDataInRealTime = true
        _ = width
        _ = height
        writer.add(input)

        var session: VTCompressionSession?
        let context = Unmanaged.passUnretained(self).toOpaque()
        let status = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            width: Int32(width), height: Int32(height),
            codecType: kCMVideoCodecType_H264,
            encoderSpecification: nil,
            imageBufferAttributes: nil,
            compressedDataAllocator: nil,
            outputCallback: { refcon, _, encodeStatus, _, sampleBuffer in
                guard encodeStatus == noErr, let sampleBuffer, let refcon else { return }
                let encoder = Unmanaged<H264ClipEncoder>.fromOpaque(refcon).takeUnretainedValue()
                encoder.emit(sampleBuffer)
            },
            refcon: context,
            compressionSessionOut: &session)
        guard status == noErr, let session else { throw EncoderError.vtSession(status) }
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_RealTime,
                             value: kCFBooleanTrue)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_ProfileLevel,
                             value: kVTProfileLevel_H264_Main_AutoLevel)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_MaxKeyFrameInterval,
                             value: Int32(millis * 2) as CFTypeRef)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AverageBitRate,
                             value: Int(2_500_000) as CFTypeRef)
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AllowFrameReordering,
                             value: kCFBooleanFalse)
        self.vtSession = session
    }

    /// Presentation-time bookkeeping for frames fed in order.
    private func emit(_ sampleBuffer: CMSampleBuffer) {
        // The sample is already H.264 from the VT session, so it goes
        // straight to the writer input (nil outputSettings = passthrough).
        // Timing rides in the sample buffer's attachments, set from the
        // counter-based PTS passed at encode time.
        input.append(sampleBuffer)
        framesEncoded += 1
    }

    func start() throws {
        guard writer.startWriting() else { throw EncoderError.writerSetup }
        writer.startSession(atSourceTime: .zero)
    }

    func append(_ buffer: CVPixelBuffer) {
        guard let vtSession else { return }
        let pts = CMTimeMake(value: Int64(framesEncoded + 1), timescale: 1000)
        let status = VTCompressionSessionEncodeFrame(
            vtSession,
            imageBuffer: buffer,
            presentationTimeStamp: pts,
            duration: CMTime(value: 1, timescale: 1000),
            frameProperties: nil,
            sourceFrameRefcon: nil,
            infoFlagsOut: nil)
        if status != noErr {
            FileHandle.standardError.write(Data("skydive: VT encode frame failed \(status)\n".utf8))
        }
    }

    /// Flushes the encoder, finishes writing, and returns the MP4 bytes.
    func finish() async throws -> Data {
        guard !finished else { throw EncoderError.writerSetup }
        finished = true
        if let vtSession {
            VTCompressionSessionCompleteFrames(vtSession,
                                               untilPresentationTimeStamp: CMTimeMake(value: Int64(framesEncoded + 8), timescale: 1000))
        }
        input.markAsFinished()
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
            writer.finishWriting {
                if self.writer.status == .completed {
                    continuation.resume()
                } else {
                    continuation.resume(throwing: EncoderError.writerSetup)
                }
            }
        }
        defer { try? FileManager.default.removeItem(at: outputURL) }
        return try Data(contentsOf: outputURL)
    }

    deinit {
        if let vtSession { VTCompressionSessionInvalidate(vtSession) }
    }
}

// MARK: - Screen capture: SCStream -> ring buffer -> micro-clips

/// Captures the active display via ScreenCaptureKit into a 1280x720 ring
/// buffer, watches frame-to-frame pixel delta, and assembles 1.0-1.5 s
/// H.264 MP4 micro-clips. Never takes a screenshot loop: SCStream pushes
/// frames at a fixed low cadence and the delta watcher decides when a clip
/// is worth sending.
public final class ScreenRecorder: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
    private let config: Config
    private var stream: SCStream?
    private let captureQueue = DispatchQueue(label: "skydive.capture", qos: .userInteractive)
    private let ring: FrameRing
    private let ciContext = CIContext(options: [.cacheIntermediates: false])
    private let pool: CVPixelBufferPool

    // Delta watcher state (capture-queue only).
    private var previousLuma: [UInt8]?
    private let lumaGridWidth = 160
    private let lumaGridHeight = 90
    private var significantSinceLastSend = false
    private var lastSendDate = Date.distantPast

    public enum RecorderError: Error, CustomStringConvertible {
        case noDisplay
        case captureFailed(String)
        case emptyBuffer
        public var description: String {
            switch self {
            case .noDisplay: return "no display found to capture"
            case .captureFailed(let why): return "screen capture failed: \(why)"
            case .emptyBuffer: return "ring buffer is empty; no frames captured yet"
            }
        }
    }

    public init(config: Config) throws {
        self.config = config
        self.ring = FrameRing(capacity: 16)
        let poolAttrs: [String: any Sendable] = [
            kCVPixelBufferPoolMinimumBufferCountKey as String: 24,
            kCVPixelBufferPixelFormatTypeKey as String: Int(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange),
            kCVPixelBufferWidthKey as String: config.captureWidth,
            kCVPixelBufferHeightKey as String: config.captureHeight,
        ]
        var created: CVPixelBufferPool?
        let status = CVPixelBufferPoolCreate(kCFAllocatorDefault, nil, poolAttrs as CFDictionary, &created)
        guard status == kCVReturnSuccess, let pool = created else {
            throw RecorderError.captureFailed("could not create frame pool")
        }
        self.pool = pool
        super.init()
    }

    // MARK: Lifecycle

    public func start() async throws {
        let content: SCShareableContent
        do {
            content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: false)
        } catch {
            throw RecorderError.captureFailed(
                "Screen Recording permission is required (System Settings -> Privacy & Security -> Screen Recording). \(error.localizedDescription)")
        }
        guard let display = content.displays.first else { throw RecorderError.noDisplay }

        let filter = SCContentFilter(display: display, excludingWindows: [])
        let streamConfig = SCStreamConfiguration()
        streamConfig.width = config.captureWidth
        streamConfig.height = config.captureHeight
        streamConfig.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(max(3, min(4, config.fps))))
        streamConfig.pixelFormat = kCVPixelFormatType_32BGRA
        streamConfig.showsCursor = false

        let newStream = SCStream(filter: filter, configuration: streamConfig, delegate: self)
        try newStream.addStreamOutput(self, type: .screen, sampleHandlerQueue: captureQueue)
        try await newStream.startCapture()
        stream = newStream
    }

    public func stop() async {
        guard let stream else { return }
        self.stream = nil
        try? await stream.stopCapture()
    }

    // MARK: SCStream delegate / output

    public nonisolated func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
        guard type == .screen,
              let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer),
              let target = downsampledBuffer(from: pixelBuffer)
        else { return }
        let now = Date()
        if let grid = lumaOf(target) { updateDelta(with: grid) }
        ring.append(.init(buffer: target, at: now))
    }

    public nonisolated func stream(_ stream: SCStream, didStopWithError error: any Error) {
        FileHandle.standardError.write(Data("skydive: capture stream stopped: \(error.localizedDescription)\n".utf8))
    }

    // MARK: Frame pipeline (capture queue only)

    /// Renders the BGRA source into a pooled NV12 1280x720 buffer.
    private func downsampledBuffer(from source: CVPixelBuffer) -> CVPixelBuffer? {
        var target: CVPixelBuffer?
        guard CVPixelBufferPoolCreatePixelBuffer(nil, pool, &target) == kCVReturnSuccess,
              let target else { return nil }
        let image = CIImage(cvPixelBuffer: source)
        let scaleX = CGFloat(config.captureWidth) / image.extent.width
        let scaleY = CGFloat(config.captureHeight) / image.extent.height
        let scale = min(scaleX, scaleY)
        let scaled = image.transformed(by: CGAffineTransform(scaleX: scale, y: scale))
        ciContext.render(scaled, to: target)
        return target
    }

    /// Mean-absolute-difference on a sparse 160x90 luma grid of the NV12 Y plane.
    private func lumaOf(_ buffer: CVPixelBuffer) -> [UInt8]? {
        CVPixelBufferLockBaseAddress(buffer, .readOnly)
        defer { CVPixelBufferUnlockBaseAddress(buffer, .readOnly) }
        guard let base = CVPixelBufferGetBaseAddressOfPlane(buffer, 0) else { return nil }
        let stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, 0)
        let height = CVPixelBufferGetHeightOfPlane(buffer, 0)
        var grid = [UInt8](repeating: 0, count: lumaGridWidth * lumaGridHeight)
        let stepY = max(1, height / lumaGridHeight)
        for gy in 0..<lumaGridHeight {
            let row = UnsafeBufferPointer(start: base.assumingMemoryBound(to: UInt8.self).advanced(by: gy * stepY * stride),
                                          count: min(config.captureWidth, stride))
            for gx in 0..<lumaGridWidth {
                grid[gy * lumaGridWidth + gx] = row[gx * stepY]
            }
        }
        return grid
    }

    /// Compares this frame's luma grid against the previous one and flags a
    /// significant change when the mean absolute difference exceeds the
    /// threshold. Runs on the capture queue only.
    private func updateDelta(with grid: [UInt8]) {
        defer { previousLuma = grid }
        guard let previous = previousLuma, previous.count == grid.count else { return }
        var total = 0
        for index in 0..<grid.count {
            total += abs(Int(grid[index]) - Int(previous[index]))
        }
        let mean = Double(total) / Double(grid.count)
        if mean > config.deltaThreshold {
            significantSinceLastSend = true
        }
    }

    // MARK: Trigger + clip assembly (agent loop)

    /// True when a clip should be sent now: significant on-screen change
    /// since the last send, or the 1.5 s heartbeat elapsed.
    public func consumeTrigger(now: Date = Date()) -> Bool {
        significantSinceLastSend || now.timeIntervalSince(lastSendDate) >= config.heartbeatSeconds
    }

    /// Call after a clip has been captured and sent (or dropped).
    public func markSent() {
        lastSendDate = Date()
        significantSinceLastSend = false
    }

    /// Assembles the last 1.0-1.5 s of frames into an in-memory H.264 MP4.
    public func captureClip() async throws -> Data {
        let maxFrames = Int((config.clipMaxSeconds * config.fps).rounded())
        let frames = ring.snapshot(seconds: config.clipMaxSeconds, maxFrames: maxFrames)
        guard !frames.isEmpty else { throw RecorderError.emptyBuffer }

        let encoder = try H264ClipEncoder(width: config.captureWidth,
                                          height: config.captureHeight,
                                          fps: config.fps)
        try encoder.start()
        for frame in frames {
            encoder.append(frame.buffer)
        }
        markSent()
        return try await encoder.finish()
    }
}
