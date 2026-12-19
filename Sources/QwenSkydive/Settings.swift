import Foundation
import Security
import ServiceManagement

/// Which key summons the panel.
enum HotkeyChoice: String, CaseIterable, Sendable {
    case fn
    case cmdSpace
    case ctrlSpace

    var label: String {
        switch self {
        case .fn: return "Tap fn (🌐)"
        case .cmdSpace: return "⌘ Space"
        case .ctrlSpace: return "⌃ Space"
        }
    }

    var hint: String {
        switch self {
        case .fn:
            return "If the emoji picker opens, set “Press 🌐 key to” to “Do Nothing” in Keyboard settings."
        case .cmdSpace:
            return "Spotlight uses ⌘ Space too. Turn off its shortcut in Keyboard → Keyboard Shortcuts → Spotlight."
        case .ctrlSpace:
            return "Same shortcut ChatGPT’s Skydive uses; run only one of them."
        }
    }
}

/// User preferences, saved between launches. The API key lives in the
/// Keychain, everything else in UserDefaults.
@MainActor
final class Settings {
    static let shared = Settings()
    static let changed = Notification.Name("QwenSkydiveSettingsChanged")

    private let defaults = UserDefaults.standard

    private func post() { NotificationCenter.default.post(name: Self.changed, object: nil) }

    var endpoint: String {
        get { defaults.string(forKey: "endpoint") ?? Config.defaultEndpoint.absoluteString }
        set {
            // A username/password inside the address would be saved in plain
            // preferences. Keys belong in the API key field (Keychain).
            if let u = URL(string: newValue.trimmingCharacters(in: .whitespacesAndNewlines)),
               u.user != nil || u.password != nil {
                // Keep nothing confirmed and refuse to run until the address is fixed,
                // so the old server can never receive clips under the new input.
                addressHasCredentials = true
                // Typing "https://user" before the "@" already saved a prefix of the
                // password: put the last confirmed address (or the default) back.
                if let good = defaults.string(forKey: "confirmedEndpoint") {
                    defaults.set(good, forKey: "endpoint")
                } else {
                    defaults.removeObject(forKey: "endpoint")
                }
                defaults.removeObject(forKey: "confirmedEndpoint")
                post()
                return
            }
            addressHasCredentials = false
            // Half-typed text such as "https://user:secret" (before the "@") must
            // not reach UserDefaults: save only a complete address, i.e. one whose
            // host part has no ":" that is not a numeric port.
            let t = newValue.trimmingCharacters(in: .whitespacesAndNewlines)
            // Only a complete chat address is saved; anything shorter (including
            // "https://alice:1234", which looks like host:port) stays in the field.
            if !t.isEmpty {
                let complete = URL(string: t).map {
                    ["http", "https"].contains($0.scheme?.lowercased() ?? "") && $0.host() != nil
                        && $0.path.hasSuffix("/chat/completions")
                        && $0.query == nil && $0.fragment == nil   // no key can ride along in the address
                } ?? false
                if !complete {
                    // Unusable as typed and not saved: block use and testing until it is
                    // a complete address, so the previous server is never used by mistake.
                    incompleteAddress = true
                    defaults.removeObject(forKey: "confirmedEndpoint")
                    post(); return
                }
            }
            incompleteAddress = false
            defaults.set(newValue, forKey: "endpoint"); post()
        }
    }
    var model: String {
        get { defaults.string(forKey: "model") ?? Config.defaultModel }
        set { defaults.set(newValue, forKey: "model"); post() }
    }
    /// Off = preview: shows what it would do without touching the Mac.
    var live: Bool {
        get { defaults.bool(forKey: "live") }
        set { defaults.set(newValue, forKey: "live"); post() }
    }
    var hotkey: HotkeyChoice {
        get { HotkeyChoice(rawValue: defaults.string(forKey: "hotkey") ?? "") ?? .fn }
        set { defaults.set(newValue.rawValue, forKey: "hotkey"); post() }
    }
    /// The user has seen and accepted where screen clips are sent. The built-in
    /// default address is never used for uploads until they do.
    /// Tied to the exact address that was tested: any other address is unconfirmed.
    var endpointConfirmed: Bool {
        defaults.string(forKey: "confirmedEndpoint") == endpoint.trimmingCharacters(in: .whitespacesAndNewlines)
    }
    /// Confirms `tested` only if it is still the saved address, so a slow test
    /// can never approve an address that was changed in the meantime.
    /// A failed test: the address is no longer approved (stops a run that is using it).
    func revokeConfirmation(tested: String) {
        // Only the approval of the address that failed: a late failure for server A must
        // not remove the approval another copy just gave server B.
        let t = tested.trimmingCharacters(in: .whitespacesAndNewlines)
        guard defaults.string(forKey: "confirmedEndpoint") == t || defaults.string(forKey: "confirmedEndpoint") == nil else { return }
        defaults.removeObject(forKey: "confirmedEndpoint"); post()
    }
    func confirmEndpoint(tested: String) {
        let t = tested.trimmingCharacters(in: .whitespacesAndNewlines)
        guard t == endpoint.trimmingCharacters(in: .whitespacesAndNewlines) else { return }
        defaults.set(t, forKey: "confirmedEndpoint")
    }
    /// The same check as Settings → Test connection, run on the saved address and key:
    /// only a model-list request, never any screen content. Confirms the address on success.
    /// Returns nil when the server is fine, otherwise a message for the user.
    func verifyServer() async -> String? {
        guard let url = endpointURL, endpointProblem == nil else { return endpointProblem ?? "That address isn’t a valid http(s) URL." }
        let tested = endpoint
        var comps = URLComponents(url: url, resolvingAgainstBaseURL: false)
        if let r = url.path.range(of: "/chat/completions", options: [.backwards, .anchored]) {
            comps?.path = String(url.path[..<r.lowerBound]) + "/models"
        } else { comps?.path = "/v1/models" }
        comps?.query = nil
        guard let modelsURL = comps?.url else { return "Bad address." }
        var request = URLRequest(url: modelsURL, timeoutInterval: 5)
        let key = apiKey.trimmingCharacters(in: .whitespacesAndNewlines)
        if !key.isEmpty { request.setValue("Bearer \(key)", forHTTPHeaderField: "Authorization") }
        do {
            let session = URLSession(configuration: .ephemeral, delegate: SameOriginRedirects(), delegateQueue: nil)
            defer { session.finishTasksAndInvalidate() }
            let (body, response) = try await session.data(for: request)
            let code = (response as? HTTPURLResponse)?.statusCode ?? 0
            let entries = ((try? JSONSerialization.jsonObject(with: body)) as? [String: Any])?["data"] as? [Any]
            let isModelList = entries.map { !$0.isEmpty && $0.allSatisfy { ($0 as? [String: Any])?["id"] is String } } ?? false
            if (200..<300).contains(code) && isModelList {
                // The address may have been changed by another copy while we waited.
                guard tested.trimmingCharacters(in: .whitespacesAndNewlines) == endpoint.trimmingCharacters(in: .whitespacesAndNewlines) else {
                    return "The server address changed while I was checking it. Try again."
                }
                confirmEndpoint(tested: tested); post()
                return nil
            }
            revokeConfirmation(tested: tested)
            if (200..<300).contains(code) { return "That address answered, but it doesn’t look like a model server." }
            return code == 401 || code == 403 ? "The server rejected the API key." : "The server answered with HTTP \(code)."
        } catch {
            revokeConfirmation(tested: tested)
            return "Can’t reach \(url.host() ?? "the server"). Is the Spark on and Tailscale connected?"
        }
    }
    var setupDone: Bool {
        get { defaults.bool(forKey: "setupDone") }
        set { defaults.set(newValue, forKey: "setupDone") }
    }
    private var keyCache: [String: String] = [:]
    /// The last Keychain save or removal was refused (shown in Settings).
    private(set) var keychainFailed = false

    /// scheme://host:port of the saved address. A key belongs to one origin and
    /// is never offered to another server.
    private var origin: String {
        guard let u = URL(string: endpoint.trimmingCharacters(in: .whitespacesAndNewlines)),
              let scheme = u.scheme?.lowercased(), let host = u.host?.lowercased() else { return "invalid" }
        return "\(scheme)://\(host):\(u.port.map(String.init) ?? "")"
    }
    /// The current key. Held in memory the moment it changes, so a task started
    /// right after an edit never sends the old key to the new server.
    var apiKey: String {
        get {
            let o = origin
            if let cached = keyCache[o] { return cached }
            return Keychain.read("apiKey:" + o) ?? ""
        }
        set {
            // While the address is rejected, a key must not be filed under the
            // previously saved server.
            guard !addressHasCredentials, !incompleteAddress else { return }
            keyCache[origin] = newValue; dirtyKeyOrigins.insert(origin); post()
        }
    }
    /// Origins whose key was edited here and not yet written: only these are saved, so a
    /// second running copy's newer key for another server is never overwritten.
    private var dirtyKeyOrigins = Set<String>()
    /// Writes the current key to the Keychain (debounced by the caller).
    func persistAPIKey() {
        var ok = true
        for o in dirtyKeyOrigins where o != "invalid" {
            if Keychain.write("apiKey:" + o, keyCache[o] ?? "") {
                dirtyKeyOrigins.remove(o)
                keyCache[o] = nil   // saved: later reads see the Keychain, so another copy's newer key is honoured
            } else { ok = false }
        }
        keychainFailed = !ok
    }

    var launchAtLogin: Bool {
        get { SMAppService.mainApp.status == .enabled }
        set {
            do {
                if newValue { try SMAppService.mainApp.register() } else { try SMAppService.mainApp.unregister() }
            } catch {
                FileHandle.standardError.write(Data("skydive: launch at login failed — \(error)\n".utf8))
            }
            post()
        }
    }

    /// The endpoint as a URL, or nil when it is not a usable http(s) address.
    var endpointURL: URL? {
        let trimmed = endpoint.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let url = URL(string: trimmed), let scheme = url.scheme?.lowercased(),
              scheme == "http" || scheme == "https", let host = url.host(), !host.isEmpty else { return nil }
        return url
    }

    /// Why the saved server address can't be used, or nil when it is fine.
    /// True while the address being edited holds a username/password.
    private(set) var addressHasCredentials = false
    /// A reopened Settings window shows the saved address again: forget the rejected draft.
    func resetRejectedAddress() { addressHasCredentials = false; incompleteAddress = false }
    /// The address being typed has a port that is not a number yet.
    private(set) var incompleteAddress = false

    var endpointProblem: String? {
        if incompleteAddress {
            return "The server address isn’t complete yet. It should look like http://host:8000/v1/chat/completions, with no ?query. Use the API key field for keys."
        }
        if addressHasCredentials {
            return "Remove the username and password from the server address and use the API key field instead."
        }
        guard let url = endpointURL else { return "The server address in Settings isn’t a valid http(s) address." }
        // Clips are posted to this exact address, so it must be the chat endpoint.
        if !url.path.lowercased().hasSuffix("/chat/completions") {
            return "The server address should end with /v1/chat/completions."
        }
        return nil
    }

    func makeConfig(goal: String) -> Config {
        let key = apiKey.trimmingCharacters(in: .whitespacesAndNewlines)
        return Config(endpoint: endpointURL ?? Config.defaultEndpoint,
                      apiKey: key.isEmpty ? nil : key,
                      model: model,
                      goal: goal,
                      fps: 4,
                      reasoning: .none,
                      live: live)
    }
}

enum Keychain {
    private static let service = "ai.canopy.qwen-skydive"

    static func read(_ account: String) -> String? {
        let query: [String: Any] = [kSecClass as String: kSecClassGenericPassword,
                                    kSecAttrService as String: service,
                                    kSecAttrAccount as String: account,
                                    kSecReturnData as String: true,
                                    kSecMatchLimit as String: kSecMatchLimitOne]
        var out: CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary, &out) == errSecSuccess,
              let data = out as? Data else { return nil }
        return String(data: data, encoding: .utf8)
    }

    /// Returns false when the Keychain refused the change.
    @discardableResult
    static func write(_ account: String, _ value: String) -> Bool {
        let base: [String: Any] = [kSecClass as String: kSecClassGenericPassword,
                                   kSecAttrService as String: service,
                                   kSecAttrAccount as String: account]
        guard !value.isEmpty else {
            let deleted = SecItemDelete(base as CFDictionary)
            if deleted != errSecSuccess && deleted != errSecItemNotFound {
                FileHandle.standardError.write(Data("skydive: could not remove the API key from the Keychain.\n".utf8))
                return false
            }
            return true
        }
        let data = Data(value.utf8)
        // Update in place so a failed write never destroys the saved key.
        let status = SecItemUpdate(base as CFDictionary, [kSecValueData as String: data] as CFDictionary)
        if status == errSecItemNotFound {
            var add = base
            add[kSecValueData as String] = data
            if SecItemAdd(add as CFDictionary, nil) != errSecSuccess {
                FileHandle.standardError.write(Data("skydive: could not save the API key to the Keychain.\n".utf8))
                return false
            }
        } else if status != errSecSuccess {
            FileHandle.standardError.write(Data("skydive: could not update the API key in the Keychain.\n".utf8))
            return false
        }
        return true
    }
}
