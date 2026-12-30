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

    /// The most recent frame, if any. Used to keep a clip alive when the
    /// screen is static and SCStream stops delivering images.
    func removeAll() {
        lock.lock(); defer { lock.unlock() }
        entries.removeAll()
    }

    func latest() -> Entry? {
        lock.lock(); defer { lock.unlock() }
        return entries.last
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
    private let adaptor: AVAssetWriterInputPixelBufferAdaptor
    private let outputURL: URL
    private let frameTimescale: CMTimeScale = 1000
    private var finished = false

    enum EncoderError: Error { case writerSetup, appendFailed }

    deinit {
        // Every exit path, including setup/append/finish failures, ends here.
        Self.untrack(outputURL)
        try? FileManager.default.removeItem(at: outputURL)
    }

    /// Removes this app's leftover clip files (quit mid-encode, crash). Only files
    /// named qwen-skydive-*.mp4 that are at least `olderThan` seconds old.
    /// Clips this process is encoding right now (a quit must not leave them behind,
    /// and must not touch another process's files).
    nonisolated(unsafe) private static var inFlight = Set<URL>()
    private static let inFlightLock = NSLock()
    private static func untrack(_ url: URL) { inFlightLock.withLock { _ = inFlight.remove(url) } }
    static func removeOwnInFlightClips() {
        inFlightLock.lock(); let mine = inFlight; inFlight.removeAll(); inFlightLock.unlock()
        for url in mine { try? FileManager.default.removeItem(at: url) }
    }

    static func removeLeftoverClips(olderThan seconds: TimeInterval) {
        let dir = FileManager.default.temporaryDirectory
        let keys: [URLResourceKey] = [.contentModificationDateKey, .isRegularFileKey]
        let files = (try? FileManager.default.contentsOfDirectory(at: dir, includingPropertiesForKeys: keys)) ?? []
        for f in files where f.pathExtension == "mp4" {
            // Exactly this encoder's naming: qwen-skydive-<UUID>.mp4, a regular file
            // whose age is known. Anything else in the shared temp folder is not ours.
            let name = f.deletingPathExtension().lastPathComponent
            guard name.hasPrefix("qwen-skydive-"), UUID(uuidString: String(name.dropFirst("qwen-skydive-".count))) != nil,
                  let values = try? f.resourceValues(forKeys: Set(keys)),
                  values.isRegularFile == true, let modified = values.contentModificationDate else { continue }
            if Date().timeIntervalSince(modified) >= seconds { try? FileManager.default.removeItem(at: f) }
        }
    }

    init(width: Int, height: Int, fps: Double) throws {
        self.outputURL = FileManager.default.temporaryDirectory
            .appendingPathComponent("qwen-skydive-\(UUID().uuidString).mp4")
        do {
            writer = try AVAssetWriter(outputURL: outputURL, fileType: .mp4)
        } catch {
            throw EncoderError.writerSetup
        }

        // The writer input does the H.264 encode itself. A passthrough input
        // (outputSettings: nil) needs a source format hint and aborts the
        // process without one, so encode here instead: real-time, no frame
        // reordering, and a keyframe cadence suited to short clips.
        let compression: [String: Any] = [
            kVTCompressionPropertyKey_RealTime as String: true,
            kVTCompressionPropertyKey_ProfileLevel as String: kVTProfileLevel_H264_Main_AutoLevel,
            kVTCompressionPropertyKey_AllowFrameReordering as String: false,
            kVTCompressionPropertyKey_MaxKeyFrameInterval as String: Int(fps.rounded()) * 2,
            kVTCompressionPropertyKey_AverageBitRate as String: 2_500_000,
        ]
        let settings: [String: Any] = [
            AVVideoCodecKey: AVVideoCodecType.h264,
            AVVideoWidthKey: width,
            AVVideoHeightKey: height,
            AVVideoCompressionPropertiesKey: compression,
        ]
        input = AVAssetWriterInput(mediaType: .video, outputSettings: settings)
        input.expectsMediaDataInRealTime = false
        guard writer.canAdd(input) else { throw EncoderError.writerSetup }
        writer.add(input)
        adaptor = AVAssetWriterInputPixelBufferAdaptor(
            assetWriterInput: input,
            sourcePixelBufferAttributes: [
                kCVPixelBufferPixelFormatTypeKey as String:
                    Int(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange),
            ])
        // Tracked only once setup succeeded: a throwing init never reaches deinit,
        // so nothing it tracked could be released.
        Self.track(outputURL)
    }
    private static func track(_ url: URL) { inFlightLock.withLock { _ = inFlight.insert(url) } }

    func start() throws {
        guard writer.startWriting() else { throw EncoderError.writerSetup }
        writer.startSession(atSourceTime: .zero)
    }

    /// Appends one frame at an explicit presentation time (seconds from the
    /// first frame of the clip). Waits for the input to accept data rather
    /// than dropping frames, since the encode runs ahead of wall clock.
    func append(_ buffer: CVPixelBuffer, at seconds: Double) throws {
        let pts = CMTime(seconds: seconds, preferredTimescale: frameTimescale)
        var waited = 0
        while !input.isReadyForMoreMediaData {
            if waited > 2_000 { throw EncoderError.appendFailed }
            usleep(2_000)
            waited += 1
        }
        guard adaptor.append(buffer, withPresentationTime: pts) else {
            throw EncoderError.appendFailed
        }
    }

    /// Flushes the encoder, finishes writing, and returns the MP4 bytes.
    func finish() async throws -> Data {
        guard !finished else { throw EncoderError.writerSetup }
        finished = true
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
        defer {
            try? FileManager.default.removeItem(at: outputURL)
            Self.untrack(outputURL)
        }
        return try Data(contentsOf: outputURL)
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
    // Written on the capture queue, read by the agent loop, so guarded by
    // `stateLock` rather than left to the unchecked-Sendable claim.
    private let stateLock = NSLock()
    private var significantSinceLastSend = false
    private var lastSendDate = Date.distantPast
    /// Last frame seen, kept so a static screen can still produce a clip.
    private var lastTargetBuffer: CVPixelBuffer?
    /// Only true between start() and stop(); samples outside that are dropped.
    private var activeStream: SCStream?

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

    /// Forgets everything seen so far, so a new session can never plan from
    /// the previous session's last frame.
    private func resetCaptureState() {
        ring.removeAll()
        stateLock.lock()
        lastTargetBuffer = nil
        previousLuma = nil
        activeStream = nil
        realFrameDate = nil
        streamSignalDate = nil
        screenUnavailable = false
        significantSinceLastSend = false
        lastSendDate = Date.distantPast
        stateLock.unlock()
    }

    public func start() async throws {
        resetCaptureState()
        let content: SCShareableContent
        do {
            content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: false)
        } catch {
            throw RecorderError.captureFailed(
                "Screen Recording permission is required (System Settings -> Privacy & Security -> Screen Recording). \(error.localizedDescription)")
        }
        // Capture the same display the executor maps clicks onto. SCShareableContent
        // does not promise that the main display comes first, so match by ID (the display the pill is on).
        let mainDisplayID = TargetDisplay.id
        guard let display = content.displays.first(where: { $0.displayID == mainDisplayID })
            ?? content.displays.first else { throw RecorderError.noDisplay }

        // Exclude this process so the HUD never appears in a clip and never
        // counts as a screen change.
        let selfPID = ProcessInfo.processInfo.processIdentifier
        let ownApps = content.applications.filter { $0.processID == selfPID }
        // A bare SwiftPM executable is not always listed as an application, so
        // also drop any of our own windows; if neither list matches, the HUD
        // would be recorded and would retrigger clips, so say so.
        let ownWindows = content.windows.filter { $0.owningApplication?.processID == selfPID }
        if ownApps.isEmpty && ownWindows.isEmpty {
            FileHandle.standardError.write(Data(
                "skydive: could not identify this app in the capture list; the HUD may appear in clips.\n".utf8))
        }
        let filter = SCContentFilter(display: display,
                                     excludingApplications: ownApps,
                                     // `exceptingWindows` re-includes windows whose app is
                                     // already excluded, so passing our windows alongside
                                     // our app would put the HUD back in the frame. Use it
                                     // only when the app could not be identified.
                                     exceptingWindows: ownApps.isEmpty ? ownWindows : [])
        let streamConfig = SCStreamConfiguration()
        streamConfig.width = config.captureWidth
        streamConfig.height = config.captureHeight
        streamConfig.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(max(3, min(4, config.fps))))
        streamConfig.pixelFormat = kCVPixelFormatType_32BGRA
        streamConfig.showsCursor = false
        // Stretch to the 1280x720 capture instead of letterboxing. The model's
        // 0..1000 grid is mapped onto the full display rectangle, so bars at
        // the sides would offset every click.
        streamConfig.preservesAspectRatio = false

        let newStream = SCStream(filter: filter, configuration: streamConfig, delegate: self)
        try newStream.addStreamOutput(self, type: .screen, sampleHandlerQueue: captureQueue)
        // Active before capture starts, so the very first frame is kept; a
        // failed start rolls it back.
        stateLock.withLock { activeStream = newStream }
        do {
            try await newStream.startCapture()
        } catch {
            stateLock.withLock { activeStream = nil }
            // A sample already in flight must not survive into a retry.
            captureQueue.sync {}
            resetCaptureState()
            throw error
        }
        stream = newStream
    }

    public func stop() async {
        guard let stream else { return }
        self.stream = nil
        stateLock.withLock { activeStream = nil }
        try? await stream.stopCapture()
        // Let any sample already being processed finish, then clear, so nothing
        // from this stream can land in the next session.
        captureQueue.sync {}
        resetCaptureState()
    }

    // MARK: SCStream delegate / output

    private static func captureDate(of sampleBuffer: CMSampleBuffer, fallback: Date) -> Date {
        let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
        guard pts.isValid else { return fallback }
        let age = CMTimeGetSeconds(CMTimeSubtract(CMClockGetTime(CMClockGetHostTimeClock()), pts))
        guard age.isFinite, age >= 0 else { return fallback }
        return fallback.addingTimeInterval(-age)   // a delayed frame keeps its true (old) time
    }

    private static func frameStatus(of sampleBuffer: CMSampleBuffer) -> SCFrameStatus? {
        guard let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]],
              let raw = attachments.first?[.status] as? Int else { return nil }
        return SCFrameStatus(rawValue: raw)
    }

    public nonisolated func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
        guard type == .screen else { return }
        stateLock.lock(); let current = activeStream; stateLock.unlock()
        guard current === stream else { return }
        // Only an explicit "idle" status proves the screen is unchanged: blank,
        // suspended or stopped samples say nothing about what is on screen.
        let status = Self.frameStatus(of: sampleBuffer)
        if status == .idle {
            // An idle notice does not bring back a screen that was unavailable: only a
            // real frame (new pixels) does, so pre-suspension pixels are never reused.
            let signalAt = Self.captureDate(of: sampleBuffer, fallback: Date())
            stateLock.withLock { streamSignalDate = signalAt }
        } else if let status, status == .blank || status == .suspended || status == .stopped {
            // The screen is not being delivered (locked, asleep, stopped): what is in
            // the ring is stale until a real or idle frame arrives again.
            stateLock.withLock { screenUnavailable = true; interruptions += 1 }
            return   // whatever pixels such a sample carries are not the live screen
        }
        // SCStream sends idle notifications with no image when nothing has
        // changed. Keep the previous frame rather than dropping the sample so
        // a settled screen still has a clip to send.
        let image = CMSampleBufferGetImageBuffer(sampleBuffer)
        guard let pixelBuffer = image,
              let target = downsampledBuffer(from: pixelBuffer)
        else {
            if image != nil {
                // A frame WITH pixels that could not be converted is a changed screen we
                // cannot see, not an unchanged one: never keep showing the old pixels.
                stateLock.withLock { screenUnavailable = true; interruptions += 1 }
                return
            }
            stateLock.lock(); let last = lastTargetBuffer; stateLock.unlock()
            if let last { ring.append(.init(buffer: last, at: Date())) }
            return
        }
        let now = Date()
        // When the pixels were captured, not when this callback finished: a frame
        // that was queued before an app switch must not look newer than the switch.
        let capturedAt = Self.captureDate(of: sampleBuffer, fallback: now)
        let significant = lumaOf(target).map { updateDelta(with: $0) } ?? false
        stateLock.lock(); lastTargetBuffer = target; stateLock.unlock()
        ring.append(.init(buffer: target, at: now))
        // Published only after the pixels are in the ring: a waiter that sees this
        // time or count and snapshots the ring must find the frame there.
        stateLock.withLock {
            realFrameDate = capturedAt; screenUnavailable = false
            if significant { significantChanges += 1 }
        }
    }

    public nonisolated func stream(_ stream: SCStream, didStopWithError error: any Error) {
        FileHandle.standardError.write(Data("skydive: capture stream stopped: \(error.localizedDescription)\n".utf8))
        // Only the stream in use counts; its frames are stale from here on.
        // Mark it dead right now (the live-action guard reads this); the frames
        // are cleared afterwards on the capture queue.
        let wasActive = stateLock.withLock { () -> Bool in
            guard activeStream === stream else { return false }
            activeStream = nil
            return true
        }
        // Only if no newer stream has started since: it must keep its own state.
        if wasActive {
            captureQueue.async { [self] in
                if stateLock.withLock({ activeStream == nil }) { resetCaptureState() }
            }
        }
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
        // Stretch, matching `preservesAspectRatio = false` above: the model
        // must see the same full-frame geometry the coordinates map onto.
        let scaled = image.transformed(by: CGAffineTransform(scaleX: scaleX, y: scaleY))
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
    @discardableResult
    private func updateDelta(with grid: [UInt8]) -> Bool {
        stateLock.lock()
        let previous = previousLuma
        previousLuma = grid
        stateLock.unlock()
        guard let previous, previous.count == grid.count else { return false }
        var total = 0
        for index in 0..<grid.count {
            total += abs(Int(grid[index]) - Int(previous[index]))
        }
        let mean = Double(total) / Double(grid.count)
        if mean > config.deltaThreshold {
            stateLock.lock(); significantSinceLastSend = true; stateLock.unlock()
            return true
        }
        return false
    }

    /// Counts large on-screen changes since the app started (never reset, so two
    /// readings can be compared to see whether the screen moved in between).
    public var significantChangeCount: Int { stateLock.withLock { significantChanges } }
    private var significantChanges = 0
    private var snapshotChanges = 0
    /// The newest luma grid when the last clip was snapshotted: the screen the plan was made from.
    private var snapshotLuma: [UInt8]?
    /// Whether the screen around a click target (0..1000 coordinates) differs from the screen the
    /// plan was made from. Motion elsewhere (a terminal scrolling, a video) does not count: only
    /// the control about to be clicked has to still be what the model saw.
    public func targetChanged(around point: [Double]) -> Bool {
        guard point.count == 2, point.allSatisfy({ $0.isFinite }) else { return false }
        let px = min(1000, max(0, point[0])), py = min(1000, max(0, point[1]))
        let (before, now) = stateLock.withLock { (snapshotLuma, previousLuma) }
        guard let before, let now else { return false }
        guard before.count == now.count, now.count == lumaGridWidth * lumaGridHeight else { return true }
        let cx = Int((px / 1000.0 * Double(lumaGridWidth)).rounded())
        let cy = Int((py / 1000.0 * Double(lumaGridHeight)).rounded())
        let x0 = max(0, cx - 12), x1 = min(lumaGridWidth - 1, cx + 12)
        let y0 = max(0, cy - 7), y1 = min(lumaGridHeight - 1, cy + 7)
        guard x0 <= x1, y0 <= y1 else { return false }
        var total = 0, count = 0
        for y in y0...y1 {
            for x in x0...x1 {
                total += abs(Int(now[y * lumaGridWidth + x]) - Int(before[y * lumaGridWidth + x]))
                count += 1
            }
        }
        return Double(total) / Double(max(1, count)) > 12
    }
    /// significantChangeCount at the moment the last clip's frames were snapshotted.
    public var snapshotChangeCount: Int { stateLock.withLock { snapshotChanges } }

    // MARK: Trigger + clip assembly (agent loop)

    /// True when a clip should be sent now: significant on-screen change
    /// since the last send, or the 1.5 s heartbeat elapsed.
    public func consumeTrigger(now: Date = Date()) -> Bool {
        stateLock.lock(); defer { stateLock.unlock() }
        return significantSinceLastSend
            || now.timeIntervalSince(lastSendDate) >= config.heartbeatSeconds
    }

    /// Call after a clip has been captured and sent (or dropped).
    public func markSent() {
        stateLock.lock(); defer { stateLock.unlock() }
        lastSendDate = Date()
        significantSinceLastSend = false
    }

    /// Assembles the last 1.0-1.5 s of frames into an in-memory H.264 MP4.
    /// False once the capture stream has stopped or failed: nothing on screen is current.
    /// When the last frame with NEW pixels arrived (repeated idle frames don't count).
    public var latestFrameDate: Date? { stateLock.withLock { realFrameDate } }
    private var realFrameDate: Date?
    /// Last time ScreenCaptureKit delivered anything (new pixels or an "unchanged" notice).
    private var streamSignalDate: Date?
    public var latestStreamSignalDate: Date? { stateLock.withLock { streamSignalDate } }
    public var isCaptureAlive: Bool { stateLock.withLock { activeStream != nil && !screenUnavailable } }
    private var screenUnavailable = false
    /// Counts blank/suspended/stopped interruptions; a plan made before one is stale
    /// even after capture recovers.
    private var interruptions = 0
    public var interruptionCount: Int { stateLock.withLock { interruptions } }

    public func captureClip() async throws -> Data {
        let maxFrames = Int((config.clipMaxSeconds * config.fps).rounded())
        // The change counter is read BEFORE the frames: a change that lands in between
        // is then counted but possibly also in the video, which can only cancel a step
        // needlessly, never let a changed screen through.
        stateLock.withLock { snapshotChanges = significantChanges; snapshotLuma = previousLuma }
        var frames = ring.snapshot(seconds: config.clipMaxSeconds, maxFrames: maxFrames)
        if frames.count < 2 {
            // Static screen with nothing delivered inside the window: reuse
            // the last frame so the heartbeat still reports the screen. A
            // single frame would otherwise encode as a ~1 frame clip.
            guard let last = frames.last ?? ring.latest() else { throw RecorderError.emptyBuffer }
            let synthetic = max(2, Int((config.clipMinSeconds * config.fps).rounded()))
            frames = (0..<synthetic).map { index in
                FrameRing.Entry(buffer: last.buffer,
                                at: last.at.addingTimeInterval(-Double(synthetic - index) / config.fps))
            }
        }
        guard let first = frames.first else { throw RecorderError.emptyBuffer }

        let encoder = try H264ClipEncoder(width: config.captureWidth,
                                          height: config.captureHeight,
                                          fps: config.fps)
        try encoder.start()
        // Presentation times come from the real capture clock, so a 1.5 s
        // window encodes as 1.5 s of video at the measured cadence.
        let base = first.at
        for frame in frames {
            try encoder.append(frame.buffer, at: frame.at.timeIntervalSince(base))
        }
        markSent()
        return try await encoder.finish()
    }
}
