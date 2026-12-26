import AppKit
import Carbon.HIToolbox
import Foundation

/// A plain-text record of every action the agent runs, so "what did it just do?" always has an
/// answer: ~/Library/Logs/Qwen Skydive/actions.log (owner-readable only, kept small).
/// Text typed into a secure field (a password) is never written.
enum ActionLog {
    private static let queue = DispatchQueue(label: "ai.canopy.qwen-skydive.actionlog")
    static let url = FileManager.default.homeDirectoryForCurrentUser
        .appendingPathComponent("Library/Logs/Qwen Skydive/actions.log")

    /// A free-form line: goals, what the model said, why a run stopped.
    static func note(_ text: String) {
        append("\(ISO8601DateFormatter().string(from: Date())) -- \(String(text.replacingOccurrences(of: "\n", with: " ").prefix(400)))\n")
    }

    static func record(_ action: AgentAction, live: Bool, app: String) {
        let secure = IsSecureEventInputEnabled()
        var detail = ""
        switch action.kind {
        case .click, .doubleClick, .rightClick:
            if let p = action.point2D, p.count == 2 {
                // Clamped first: Int(_:) traps on a huge model-provided number.
                func clean(_ v: Double) -> Int { v.isFinite ? Int(min(max(v, -100_000), 100_000)) : 0 }
                detail = "at \(clean(p[0])),\(clean(p[1]))"
            }
        case .type:
            let text = action.text ?? ""
            detail = secure ? "<\(text.count) characters, hidden: secure field>"
                            : "\"\(String(text.prefix(120)).replacingOccurrences(of: "\n", with: "⏎"))\""
        case .keyPress: detail = action.key ?? ""
        case .scroll: detail = "amount \(action.amount ?? 0)"
        case .wait: detail = "\(action.duration ?? 0.5)s"
        case .openApp: detail = "\"\(action.text ?? "")\"" 
        }
        let confirm = action.confirm.map { " [confirm: \($0)]" } ?? ""
        let line = "\(ISO8601DateFormatter().string(from: Date())) \(live ? "LIVE" : "preview") [\(app)] \(action.kind.rawValue) \(detail)\(confirm)\n"
        append(line)
    }

    private static func append(_ line: String) {
        queue.async {
            let fm = FileManager.default
            try? fm.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true,
                                    attributes: [.posixPermissions: 0o700])
            if let size = (try? fm.attributesOfItem(atPath: url.path))?[.size] as? Int, size > 1_000_000 {
                try? fm.removeItem(at: url)   // keep it small: one fresh file
            }
            if !fm.fileExists(atPath: url.path) {
                fm.createFile(atPath: url.path, contents: nil, attributes: [.posixPermissions: 0o600])
            }
            if let handle = try? FileHandle(forWritingTo: url) {
                defer { try? handle.close() }
                _ = try? handle.seekToEnd()
                try? handle.write(contentsOf: Data(line.utf8))
            }
        }
    }

    /// Chat and mail apps: pressing Return there usually SENDS something.
    static let messagingBundleIDs: Set<String> = [
        "com.apple.MobileSMS", "com.apple.mail", "com.tinyspeck.slackmacgap", "net.whatsapp.WhatsApp",
        "ru.keepcoder.Telegram", "com.hnc.Discord", "org.whispersystems.signal-desktop",
        "com.microsoft.teams2", "com.microsoft.Outlook", "us.zoom.xos", "com.facebook.archon.developerID",
    ]
}
