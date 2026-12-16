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
        guard let recognizer else {
            report("skydive: no speech recognizer available — voice steering off.")
            return
        }
        SFSpeechRecognizer.requestAuthorization { status in
            Task { @MainActor in
                guard status == .authorized else {
                    self.report("skydive: speech recognition not authorized (\(status.rawValue)) — voice steering off.")
                    return
                }
                self.beginListening(with: recognizer)
            }
        }
    }

    public func stop() {
        task?.cancel()
        task = nil
        request = nil
        if audioEngine.isRunning { audioEngine.stop() }
        audioEngine.inputNode.removeTap(onBus: 0)
        isListening = false
    }

    private func beginListening(with recognizer: SFSpeechRecognizer) {
        guard !isListening, recognizer.isAvailable else { return }
        AVAudioApplication.requestRecordPermission { granted in
            Task { @MainActor in
                guard granted else {
                    self.report("skydive: microphone permission denied — voice steering off.")
                    return
                }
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
        request.shouldReportPartialResults = false
        request.requiresOnDeviceRecognition = recognizer.supportsOnDeviceRecognition
        self.request = request

        inputNode.removeTap(onBus: 0)
        inputNode.installTap(onBus: 0, bufferSize: 2048, format: format) { [weak request] buffer, _ in
            request?.append(buffer)
        }

        audioEngine.prepare()
        do {
            try audioEngine.start()
        } catch {
            report("skydive: audio engine failed to start — voice steering off.")
            return
        }

        task = recognizer.recognitionTask(with: request) { [weak self] result, error in
            guard let self else { return }
            if let result, result.isFinal, !result.bestTranscription.formattedString.isEmpty {
                let phrase = result.bestTranscription.formattedString
                Task { @MainActor in self.onSteering(phrase) }
            }
            if error != nil {
                // Recognition ended (silence, error, or restart); restart it
                // so steering stays live for the whole run.
                Task { @MainActor in
                    self.teardownEngine()
                    if self.isListening || self.task == nil {
                        if let recognizer = self.recognizer { self.beginListening(with: recognizer) }
                    }
                }
            }
        }
        isListening = true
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
