import AVFoundation
import Foundation
@preconcurrency import Speech

/// Modular voice-steering stub: AVAudioEngine feeds SFSpeechRecognizer
/// (on-device when available) and recognized phrases are handed to
/// `onSteering`, which injects them as mid-task user turns.
///
/// This is intentionally a stub for the first release: recognition is
/// started only when explicitly requested, every permission denial is
/// reported and ignored rather than crashing, and there is no wake-word
/// gating yet.
@MainActor
public final class VoiceInputManager {
    // deinit is nonisolated and must be able to tear these down.
    private let audioEngine = AVAudioEngine()
    nonisolated(unsafe) private let recognizer = SFSpeechRecognizer(locale: Locale(identifier: "en-US"))
    nonisolated(unsafe) private var request: SFSpeechAudioBufferRecognitionRequest?
    nonisolated(unsafe) private var task: SFSpeechRecognitionTask?
    /// Receives a finished phrase and the mic generation it was heard in.
    private let onSteering: (String, Int) -> Void
    nonisolated(unsafe) public private(set) var isListening = false
    /// True between `start()` and `stop()`. The recognizer restarts after
    /// silence or an error only while this is set, so a finished run never
    /// reopens the microphone.
    nonisolated(unsafe) private var wantsListening = false
    /// Bumped for every recognition session so late callbacks from a session
    /// that was already replaced are ignored instead of tearing down the new
    /// one.
    nonisolated(unsafe) private var session = 0
    private var rapidFailures = 0
    /// True when the last failure was macOS Dictation being switched off.
    public private(set) var dictationDisabled = false
    private var sessionStartedAt = Date.distantPast

    public init(onSteering: @escaping @Sendable (String, Int) -> Void) {
        self.onSteering = onSteering
    }

    deinit {
        audioEngine.inputNode.removeTap(onBus: 0)
        task?.cancel()
    }

    /// Requests speech permission once, then starts continuous listening.
    /// Safe to call repeatedly.
    public func start() {
        guard recognizer != nil else {
            report("skydive: no speech recognizer available — voice steering off.")
            return
        }
        wantsListening = true
        dictationDisabled = false
        startGeneration += 1
        let generation = startGeneration
        // The authorization handler does not run on the recognizer queue or
        // the main queue. Marking the closure `@Sendable` keeps it
        // non-isolated (no main-actor runtime check), and the explicit hop
        // re-enters the actor to do the work.
        SFSpeechRecognizer.requestAuthorization { @Sendable status in
            Task { @MainActor in
                // A callback from an earlier on/off cycle is stale whatever it
                // says: it must neither start listening nor report a failure.
                guard generation == self.startGeneration, self.wantsListening else { return }
                guard status == .authorized else {
                    self.report("skydive: speech recognition not authorized (\(status.rawValue)) — voice steering off.")
                    return
                }
                guard let recognizer = self.recognizer else { return }
                self.beginListening(with: recognizer)
            }
        }
    }

    /// Bumped on every start and stop so permission callbacks that belong to an
    /// earlier on/off cycle cannot start a second recognition.
    nonisolated(unsafe) private var startGeneration = 0
    /// Identifies the current on/off cycle of the mic.
    public var generationToken: Int { startGeneration }

    public func stop() {
        wantsListening = false
        startGeneration += 1
        session += 1   // late recognition results from before the stop are dropped
        task?.cancel()
        task = nil
        request = nil
        if audioEngine.isRunning { audioEngine.stop() }
        audioEngine.inputNode.removeTap(onBus: 0)
        isListening = false
    }

    /// Appends captured audio to the live request. Called from the audio
    /// thread, hence `nonisolated`.
    nonisolated func appendAudio(_ buffer: AVAudioPCMBuffer) {
        request?.append(buffer)
    }

    private func beginListening(with recognizer: SFSpeechRecognizer) {
        guard wantsListening, !isListening else { return }
        guard recognizer.isAvailable else {
            report("skydive: speech recognizer unavailable — voice steering off.")
            return
        }
        let generation = startGeneration
        AVAudioApplication.requestRecordPermission { @Sendable granted in
            Task { @MainActor in
                // The mic may have been switched off while the permission prompt was up.
                guard generation == self.startGeneration, self.wantsListening else { return }
                guard granted else {
                    self.report("skydive: microphone permission denied — voice steering off.")
                    return
                }
                guard !self.isListening, let recognizer = self.recognizer else { return }
                self.runRecognition(with: recognizer)
            }
        }
    }

    private func runRecognition(with recognizer: SFSpeechRecognizer) {
        let inputNode = audioEngine.inputNode
        let format = inputNode.outputFormat(forBus: 0)
        guard format.sampleRate > 0 else {
            report("skydive: no usable audio input format — voice steering off.")
            return
        }
        let request = SFSpeechAudioBufferRecognitionRequest()
        // Partial results let a spoken phrase steer the run as it is said
        // instead of after the recognizer decides the utterance ended.
        request.shouldReportPartialResults = true
        request.requiresOnDeviceRecognition = recognizer.supportsOnDeviceRecognition
        self.request = request

        inputNode.removeTap(onBus: 0)
        // The tap runs on an audio thread; `appendAudio` is nonisolated and
        // reaches the request through an unsafe property rather than the
        // actor, so no main-actor check can trip here.
        inputNode.installTap(onBus: 0, bufferSize: 2048, format: format) { @Sendable [weak self] buffer, _ in
            self?.appendAudio(buffer)
        }

        audioEngine.prepare()
        do {
            try audioEngine.start()
        } catch {
            report("skydive: audio engine failed to start — voice steering off.")
            return
        }

        session += 1
        let thisSession = session
        sessionStartedAt = Date()
        task = recognizer.recognitionTask(with: request) { @Sendable [weak self] result, error in
            guard let self else { return }
            // Extract Sendable values here; the result object itself must not
            // cross into the actor.
            let phrase = result?.bestTranscription.formattedString ?? ""
            let isFinal = result?.isFinal ?? false
            let ended = error != nil || isFinal
            let failure = error.map { e -> String in
                let ns = e as NSError
                return "\(ns.domain) \(ns.code): \(ns.localizedDescription)"
            }
            Task { @MainActor in
                self.receive(phrase: phrase, isFinal: isFinal, ended: ended, session: thisSession, failure: failure)
            }
        }
        isListening = true
    }

    /// Handles one recognition callback. Only a final result steers the run:
    /// acting on a partial would send half a sentence to the model, and the
    /// phrase often keeps growing after it.
    private func receive(phrase: String, isFinal: Bool, ended: Bool, session: Int, failure: String?) {
        guard session == self.session else { return }
        if isFinal, !phrase.isEmpty { onSteering(phrase, startGeneration) }
        if let failure {
            ActionLog.note("VOICE recognition ended: \(failure)")
            // Dictation switched off in System Settings: retrying can never work.
            if failure.contains("kLSRErrorDomain 201") {
                dictationDisabled = true
                report("skydive: Siri and Dictation are disabled in System Settings — voice off.")
                return
            }
            // A recognizer that fails again and again within moments would restart the audio
            // engine in a tight loop (the orange menu-bar light flickers and nothing is ever
            // heard). Give up after three quick failures in a row and say why.
            if Date().timeIntervalSince(sessionStartedAt) < 2 { rapidFailures += 1 } else { rapidFailures = 0 }
            if rapidFailures >= 3 {
                rapidFailures = 0
                report("skydive: speech recognition keeps failing (\(failure)) — voice off.")
                return
            }
        } else if !phrase.isEmpty {
            rapidFailures = 0
        }
        // The recognised phrase is delivered through a main-actor task queued by
        // onSteering; restart after it, or a failed restart (which switches the mic
        // off) could make that phrase be discarded.
        if ended {
            let generation = startGeneration
            Task { @MainActor [weak self] in
                // Still the same recognition session and mic cycle when it runs?
                guard let self, session == self.session, generation == self.startGeneration else { return }
                self.restartIfWanted()
            }
        }
    }

    private func restartIfWanted() {
        teardownEngine()
        isListening = false
        guard wantsListening else { return }
        guard let recognizer, recognizer.isAvailable else {
            report("skydive: speech recognizer unavailable — voice steering off.")
            return
        }
        // A failed restart must not spin: the tap installation and engine
        // start report their own errors and leave `isListening` false.
        runRecognition(with: recognizer)
    }

    private func teardownEngine() {
        // Invalidate callbacks belonging to the session being torn down.
        session += 1
        task?.cancel()
        task = nil
        request = nil
        if audioEngine.isRunning { audioEngine.stop() }
        audioEngine.inputNode.removeTap(onBus: 0)
    }

    /// Called when listening could not start or had to stop, so the UI can
    /// show the mic as off.
    public var onFailure: (@MainActor () -> Void)?

    private func report(_ message: String) {
        FileHandle.standardError.write(Data((message + "\n").utf8))
        wantsListening = false
        // A half-started engine must not keep its tap, or a retry would install
        // a second one on the same bus and trap.
        teardownEngine()
        isListening = false
        onFailure?()
    }
}
