import CoreGraphics
import Foundation

// MARK: - Reasoning Effort & Qwen4 Schema Enums

public enum ReasoningEffort: String, Sendable, Codable {
    case none
    case low
}

public enum AgentStatus: String, Sendable, Codable {
    case acting
    case done
    case needInput = "need_input"
}

public enum ActionKind: String, Sendable, Codable {
    case click
    case doubleClick = "double_click"
    case rightClick = "right_click"
    case type
    case keyPress = "key_press"
    case scroll
    case wait
    /// Launches (or brings forward) an app by name; `text` is the name.
    case openApp = "open_app"
}

/// One batched UI step returned by Qwen4. `point_2d` uses the model's
/// normalized 0...1000 grid (x right, y down); other fields are
/// action-specific and optional.
public struct AgentAction: Sendable, Codable {
    public var kind: ActionKind
    public var point2D: [Double]?
    public var text: String?
    public var key: String?
    public var amount: Double?
    public var duration: Double?
    /// Set by the model on an irreversible step (send, delete, buy, post):
    /// a short description of what is about to happen. The app gives the user
    /// a few seconds to cancel before firing it.
    public var confirm: String?

    enum CodingKeys: String, CodingKey {
        case kind, text, key, amount, duration, confirm
        case point2D = "point_2d"
    }
}

extension AgentResponse {
    /// The model often says "scroll down" and sends a negative amount (which the prompt defines
    /// as UP), then repeats it for dozens of turns on a page that never moves. The caller uses this
    /// only when the model just sent the very same scroll again (so the first try ran as sent).
    /// When its own words plainly name exactly one direction (whole words, no negation, no talk of
    /// an earlier scroll) and every scroll in the batch has the same sign, set the sign to match.
    func withScrollSignFromWords() -> (response: AgentResponse, fixed: Int, note: String) {
        let scrolls = actions.compactMap { $0.kind == .scroll ? $0.amount : nil }.filter { $0.isFinite && $0 != 0 }
        guard !scrolls.isEmpty else { return (self, 0, "") }
        // A batch that scrolls both ways (go far, then nudge back) was planned on purpose.
        guard scrolls.allSatisfy({ $0 > 0 }) || scrolls.allSatisfy({ $0 < 0 }) else { return (self, 0, "") }
        let words = (thought + " " + (message ?? "")).lowercased()
            .replacingOccurrences(of: "\u{2019}", with: "'")
        let unclear = ["not scroll", "n't scroll", "no need to scroll", "instead of scroll", "rather than",
                       "stop scrolling", "overshot", "too far", "scrolled past", "went past", "missed",
                       "previous scroll", "last scroll", "earlier", "did not", "didn't", "n't need", "never", "no longer", "without", "back up", "back to the top", "back to the bottom"]
        guard !unclear.contains(where: { words.contains($0) }) else { return (self, 0, "") }
        func named(_ pattern: String) -> Bool { words.range(of: pattern, options: .regularExpression) != nil }
        let gap = #"(?:\s+(?:the page|the screen|further|a bit|a little|more))*"#
        let down = named(#"\bscroll(?:s|ing)?"# + gap + #"\s+down\b"#) || named(#"\bpage down\b"#)
        let up = named(#"\bscroll(?:s|ing)?"# + gap + #"\s+up\b"#) || named(#"\bpage up\b"#)
        guard down != up else { return (self, 0, "") }
        var copy = self
        var fixed = 0
        var note: [String] = []
        for i in copy.actions.indices where copy.actions[i].kind == .scroll {
            guard let amount = copy.actions[i].amount, amount.isFinite, amount != 0 else { continue }
            let wanted = down ? abs(amount) : -abs(amount)
            if wanted != amount { copy.actions[i].amount = wanted; fixed += 1; note.append("\(amount)->\(wanted)") }
        }
        return (copy, fixed, note.joined(separator: ","))
    }
}

/// The strict JSON schema Qwen4 must answer with.
public struct AgentResponse: Sendable, Codable {
    public var thought: String
    /// What the model says to the person: plain words, addressed to them.
    public var message: String?
    public var status: AgentStatus
    public var actions: [AgentAction]

    /// The text for the person. The model's private "thought" is shown only when it reads like
    /// something said to them; reasoning about "the user" never reaches the screen.
    public var shown: String {
        func clean(_ s: String?) -> String? {
            let t = (s ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            return t.isEmpty ? nil : t
        }
        if let m = clean(message) { return m }
        if let t = clean(thought), !t.lowercased().hasPrefix("the user"), !t.lowercased().contains("the user ") { return t }
        switch status {
        case .acting: return "Working on it…"
        case .done: return "Done."
        case .needInput: return "What would you like me to do on your screen?"
        }
    }
}

/// A conversation turn. Exactly one of `text` / `videoBase64` is set for
/// user turns; `videoBase64` is sent as an OpenAI-compatible `video_url`
/// content block carrying a base64 H.264 MP4 micro-clip.
public struct ChatMessage: Sendable {
    public enum Role: String, Sendable {
        case system, user, assistant
    }
    public var role: Role
    public var text: String?
    public var videoBase64: String?

    public init(role: Role, text: String? = nil, videoBase64: String? = nil) {
        self.role = role
        self.text = text
        self.videoBase64 = videoBase64
    }
}

/// Everything the CLI can change about a run.
public struct Config: Sendable {
    public var endpoint: URL              // BASALT_ENDPOINT, e.g. http://100.80.87.25:8081/v1/chat/completions
    public var apiKey: String?            // BASALT_API_KEY (optional on a tailnet-only Basalt)
    public var model: String              // served name, e.g. Qwen4-35B-A3B-local
    public var goal: String
    public var fps: Double                // clip frame rate, 3...4
    public var reasoning: ReasoningEffort
    public var live: Bool                 // false => dry-run: no CGEvents are fired

    // Fixed capture/protocol constants (32px multiples for Qwen4 M-RoPE vision patches).
    public var captureWidth = 1280
    public var captureHeight = 720
    public var deltaThreshold = 6.0       // mean |Δluma| per sampled pixel that counts as "significant"
    public var heartbeatSeconds = 1.5     // max gap between clips without a visible change
    public var clipMinSeconds = 1.0
    public var clipMaxSeconds = 1.5
    public var historyExchanges = 2       // conversation pruning depth (keeps the Spark prefix cache lean)
    public var maxTokens = 1024

    public static let defaultModel = "Qwen4-35B-A3B-local"
    public static let defaultEndpoint = URL(string: "http://100.80.87.25:8081/v1/chat/completions")!
}
