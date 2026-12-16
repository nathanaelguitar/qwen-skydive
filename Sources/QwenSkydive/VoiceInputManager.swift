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
    private let onSteering: (String) -> Void
    nonisolated(unsafe) public private(set) var isListening = false
    /// True between `start()` and `stop()`. The recognizer restarts after
    /// silence or an error only while this is set, so a finished run never
    /// reopens the microphone.
    nonisolated(unsafe) private var wantsListening = false

    public init(onSteering: @escaping @Sendable (String) -> Void) {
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
        // The authorization handler does not run on the recognizer queue or
        // the main queue. Marking the closure `@Sendable` keeps it
        // non-isolated (no main-actor runtime check), and the explicit hop
        // re-enters the actor to do the work.
        SFSpeechRecognizer.requestAuthorization { @Sendable status in
            Task { @MainActor in
                guard status == .authorized else {
                    self.report("skydive: speech recognition not authorized (\(status.rawValue)) — voice steering off.")
                    return
                }
                guard let recognizer = self.recognizer else { return }
                self.beginListening(with: recognizer)
            }
        }
    }

    public func stop() {
        wantsListening = false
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
        guard wantsListening, !isListening, recognizer.isAvailable else { return }
        AVAudioApplication.requestRecordPermission { @Sendable granted in
            Task { @MainActor in
                guard granted else {
                    self.report("skydive: microphone permission denied — voice steering off.")
                    return
                }
                guard let recognizer = self.recognizer else { return }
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

        task = recognizer.recognitionTask(with: request) { @Sendable [weak self] result, error in
            guard let self else { return }
            if let result, !result.bestTranscription.formattedString.isEmpty {
                let phrase = result.bestTranscription.formattedString
                let isFinal = result.isFinal
                Task { @MainActor in self.handlePhrase(phrase, isFinal: isFinal) }
            }
            if error != nil || (result?.isFinal ?? false) {
                // Silence or an error ended this recognition session. Restart
                // only while the run still wants the microphone.
                Task { @MainActor in self.restartIfWanted() }
            }
        }
        isListening = true
    }

    /// Delivers a recognized phrase, tracking the last partial so a final
    /// result that repeats it does not steer the run twice.
    private var lastDelivered: String = ""

    private func handlePhrase(_ phrase: String, isFinal: Bool) {
        if isFinal {
            if !lastDelivered.isEmpty, phrase.hasPrefix(lastDelivered) || lastDelivered.hasPrefix(phrase) {
                lastDelivered = ""
                return
            }
            lastDelivered = ""
            onSteering(phrase)
        } else if phrase.count > lastDelivered.count + 12 {
            // A partial that has grown substantially is worth acting on now.
            lastDelivered = phrase
            onSteering(phrase)
        }
    }

    private func restartIfWanted() {
        teardownEngine()
        isListening = false
        guard wantsListening, let recognizer, recognizer.isAvailable else { return }
        // A failed restart must not spin: the tap installation and engine
        // start report their own errors and leave `isListening` false.
        runRecognition(with: recognizer)
    }

    private func teardownEngine() {
        task?.cancel()
        task = nil
        request = nil
        if audioEngine.isRunning { audioEngine.stop() }
        audioEngine.inputNode.removeTap(onBus: 0)
    }

    private func report(_ message: String) {
        FileHandle.standardError.write(Data((message + "\n").utf8))
    }
}
