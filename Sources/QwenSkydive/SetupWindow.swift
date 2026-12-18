import AppKit
import SwiftUI

enum ConnectionState: Equatable {
    case unknown, testing, ok, failed(String)
}

@MainActor @Observable
final class SetupModel {
    var endpoint: String {
        didSet {
            Settings.shared.endpoint = endpoint
            connection = .unknown
            testGeneration += 1
            // The key belongs to the address: show the one saved for this server.
            // Loading is not typing: it must never be written back, or a failed
            // Keychain read would overwrite the saved key with nothing.
            let scoped = Settings.shared.apiKey
            if scoped != apiKey {
                loadingKey = true
                apiKey = scoped
                loadingKey = false
            }
        }
    }
    private var loadingKey = false
    /// Bumped on every edit so a slow connection test cannot overwrite a newer state.
    /// Shared by every Settings window: a test started in a closed window must not
    /// be able to change the approval a newer window gave.
    nonisolated(unsafe) private static var sharedGeneration = 0
    private var testGeneration: Int {
        get { Self.sharedGeneration }
        set { Self.sharedGeneration = newValue }
    }
    var model: String { didSet { Settings.shared.model = model } }
    var apiKey: String {
        didSet {
            // The in-memory key updates at once; only the Keychain write waits
            // for typing to pause.
            connection = .unknown
            testGeneration += 1
            if loadingKey { return }
            // Another running copy may have changed the shared address: a key typed for the
            // address shown here must never be filed under a different server.
            guard Settings.shared.endpoint.trimmingCharacters(in: .whitespacesAndNewlines)
                    == endpoint.trimmingCharacters(in: .whitespacesAndNewlines) else {
                connection = .failed("The server address was changed elsewhere. Close and reopen Settings.")
                return
            }
            Settings.shared.apiKey = apiKey
            keyWrite?.cancel()
            keyWrite = Task {
                try? await Task.sleep(nanoseconds: 600_000_000)
                guard !Task.isCancelled else { return }
                Settings.shared.persistAPIKey()
                self.keychainFailed = Settings.shared.keychainFailed
            }
        }
    }
    private var keyWrite: Task<Void, Never>?
    /// Mirrors Settings.keychainFailed so the view redraws when a save fails.
    var keychainFailed = Settings.shared.keychainFailed

    /// True when a key would travel over plain http.
    var keyOverPlainHTTP: Bool {
        !apiKey.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            && URL(string: endpoint.trimmingCharacters(in: .whitespacesAndNewlines))?.scheme?.lowercased() == "http"
    }
    var live: Bool { didSet { Settings.shared.live = live } }
    var hotkey: HotkeyChoice { didSet { Settings.shared.hotkey = hotkey } }
    var launchAtLogin: Bool {
        didSet {
            guard launchAtLogin != oldValue else { return }
            Settings.shared.launchAtLogin = launchAtLogin
            // Show what macOS actually did, not what was asked for.
            let actual = Settings.shared.launchAtLogin
            if actual != launchAtLogin {
                launchAtLogin = actual
                loginNote = "Couldn’t change Open at login. macOS may need your approval in System Settings → General → Login Items."
            } else {
                loginNote = nil
            }
        }
    }
    var loginNote: String?
    var granted: [Permission: Bool] = [:]
    var connection: ConnectionState = .unknown

    init() {
        Settings.shared.resetRejectedAddress()
        let s = Settings.shared
        endpoint = s.endpoint
        model = s.model
        apiKey = s.apiKey
        live = s.live
        hotkey = s.hotkey
        launchAtLogin = s.launchAtLogin
        refresh()
    }

    func refresh() {
        for p in Permission.allCases { granted[p] = p.granted }
    }

    var requiredDone: Bool { Permission.allCases.filter(\.required).allSatisfy { granted[$0] == true } }

    /// Asks the server's model list; any HTTP answer means it is reachable.
    func testConnection() async {
        guard let url = Settings.shared.endpointURL else {
            connection = .failed("That address isn’t a valid http(s) URL.")
            return
        }
        if let typed = URL(string: endpoint.trimmingCharacters(in: .whitespacesAndNewlines)),
           typed.user != nil || typed.password != nil {
            connection = .failed("Remove the username and password from the address and use the API key field instead.")
            return
        }
        if let problem = Settings.shared.endpointProblem {
            connection = .failed(problem)
            return
        }
        connection = .testing
        // Each test gets its own generation, so an older request that finishes later
        // can never overwrite the result (or the approval) of a newer one.
        testGeneration += 1
        let generation = testGeneration
        // Another running copy may have changed the shared address since this window
        // loaded: the key and address tested must be the ones shown here.
        guard Settings.shared.endpoint.trimmingCharacters(in: .whitespacesAndNewlines)
                == endpoint.trimmingCharacters(in: .whitespacesAndNewlines) else {
            connection = .failed("The server address was changed elsewhere. Close and reopen Settings.")
            return
        }
        let testedAddress = Settings.shared.endpoint
        var comps = URLComponents(url: url, resolvingAgainstBaseURL: false)
        // Keep any reverse-proxy prefix: .../basalt/v1/chat/completions is
        // tested at .../basalt/v1/models.
        let configuredPath = url.path
        if let r = configuredPath.range(of: "/chat/completions", options: [.backwards, .anchored]) {
            comps?.path = String(configuredPath[..<r.lowerBound]) + "/models"
        } else {
            comps?.path = "/v1/models"
        }
        comps?.query = nil
        guard let modelsURL = comps?.url else { connection = .failed("Bad address."); return }
        var request = URLRequest(url: modelsURL, timeoutInterval: 5)
        let key = apiKey.trimmingCharacters(in: .whitespacesAndNewlines)
        if !key.isEmpty { request.setValue("Bearer \(key)", forHTTPHeaderField: "Authorization") }
        do {
            // Same redirect rule as real requests: a redirect to another origin
            // (a login page, say) must never count as the server answering.
            let session = URLSession(configuration: .ephemeral, delegate: SameOriginRedirects(), delegateQueue: nil)
            defer { session.finishTasksAndInvalidate() }
            let (body, response) = try await session.data(for: request)
            guard generation == testGeneration else { return }
            let code = (response as? HTTPURLResponse)?.statusCode ?? 0
            // Only a real model server counts: the reply must be the OpenAI-style
            // model list, not some web page that answers every path with 200.
            let entries = ((try? JSONSerialization.jsonObject(with: body)) as? [String: Any])?["data"] as? [Any]
            let isModelList = entries.map { list in
                !list.isEmpty && list.allSatisfy { ($0 as? [String: Any])?["id"] is String }
            } ?? false
            if (200..<300).contains(code) && !isModelList {
                Settings.shared.revokeConfirmation(tested: testedAddress)
                connection = .failed("That address answered, but it doesn’t look like a model server.")
                return
            }
            if (200..<300).contains(code) { Settings.shared.confirmEndpoint(tested: testedAddress) }
            else { Settings.shared.revokeConfirmation(tested: testedAddress) }
            connection = (200..<300).contains(code) ? .ok
                : .failed(code == 401 || code == 403 ? "The server rejected the API key." : "The server answered with HTTP \(code).")
        } catch {
            guard generation == testGeneration else { return }
            Settings.shared.revokeConfirmation(tested: testedAddress)
            connection = .failed("Can’t reach \(url.host() ?? "the server"). Is the Spark on and Tailscale connected?")
        }
    }
}

extension Notification.Name {
    static let skydiveSelectPane = Notification.Name("skydiveSelectPane")
}

enum Pane: String, CaseIterable, Identifiable {
    case general, permissions, model, about
    var id: String { rawValue }
    var title: String {
        switch self {
        case .general: return "General"
        case .permissions: return "Permissions"
        case .model: return "Model"
        case .about: return "How to use"
        }
    }
    var symbol: String {
        switch self {
        case .general: return "gearshape"
        case .permissions: return "lock.shield"
        case .model: return "server.rack"
        case .about: return "questionmark.circle"
        }
    }
}

struct SetupView: View {
    @State private var model = SetupModel()
    @State private var pane: Pane

    init(initial: Pane) {
        _pane = State(initialValue: initial)
    }

    private var missing: Int {
        Permission.allCases.filter { $0.required && model.granted[$0] != true }.count
    }

    var body: some View {
        NavigationSplitView {
            List(Pane.allCases, selection: $pane) { p in
                Label(p.title, systemImage: p.symbol)
                    .badge(p == .permissions ? missing : 0)
                    .tag(p)
            }
            .navigationSplitViewColumnWidth(190)
            .safeAreaInset(edge: .top) {
                HStack(spacing: 8) {
                    Image(nsImage: NSApp.applicationIconImage).resizable().frame(width: 26, height: 26)
                    Text("Qwen Skydive").font(.headline)
                    Spacer()
                }
                .padding(.horizontal, 14).padding(.top, 8).padding(.bottom, 4)
            }
        } detail: {
            Form {
                switch pane {
                case .general: generalPane
                case .permissions: permissionsPane
                case .model: modelPane
                case .about: aboutPane
                }
            }
            .formStyle(.grouped)
            .navigationTitle(pane.title)
        }
        .frame(width: 780, height: 540)
        .onReceive(NotificationCenter.default.publisher(for: .skydiveSelectPane)) { note in
            if let p = note.object as? Pane { pane = p }
        }
        .task {
            while !Task.isCancelled {
                model.refresh()
                try? await Task.sleep(nanoseconds: 1_000_000_000)
            }
        }
    }

    // MARK: Panes

    @ViewBuilder private var generalPane: some View {
        Section {
            Toggle("Let Qwen Skydive click and type for me", isOn: $model.live)
        } footer: {
            Text(model.live
                 ? "It will act on your Mac. Move the mouse or press Esc twice at any time to take over."
                 : "Preview mode: it shows what it would do without touching anything.")
        }
        Section {
            Picker("Shortcut", selection: $model.hotkey) {
                ForEach(HotkeyChoice.allCases, id: \.self) { Text($0.label).tag($0) }
            }
        } footer: {
            Text(model.hotkey.hint)
        }
        Section {
            Toggle("Open at login", isOn: $model.launchAtLogin)
            if let note = model.loginNote {
                Text(note).font(.caption).foregroundStyle(.orange)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    @ViewBuilder private var permissionsPane: some View {
        Section {
            ForEach(Permission.allCases) { permission in
                HStack(spacing: 12) {
                    Image(systemName: permission.symbol)
                        .frame(width: 26).foregroundStyle(.secondary)
                    VStack(alignment: .leading, spacing: 1) {
                        Text(permission.title)
                        Text(permission.why).font(.caption).foregroundStyle(.secondary)
                    }
                    Spacer()
                    if model.granted[permission] == true {
                        Label("Allowed", systemImage: "checkmark.circle.fill").foregroundStyle(.green)
                    } else {
                        Button("Allow…") { permission.request() }
                    }
                }
            }
        } footer: {
            Text(missing == 0
                 ? "You’re all set. Tap your shortcut to start."
                 : "Click Allow…, then drag the Qwen Skydive icon that appears into the list.")
        }
        Section {
            HStack {
                Text("Allowed something and it still says no?").foregroundStyle(.secondary)
                Spacer()
                Button("Restart Qwen Skydive") { SetupWindow.relaunch() }
            }
        }
    }

    @ViewBuilder private var modelPane: some View {
        Section {
            TextField("Server address", text: $model.endpoint)
            TextField("Model", text: $model.model)
            SecureField("API key (optional)", text: $model.apiKey)
                // Until the address is valid a key has nowhere to be saved.
                .disabled(Settings.shared.endpointURL == nil || Settings.shared.incompleteAddress
                          || Settings.shared.addressHasCredentials)
        } footer: {
            if model.keychainFailed {
                Label("The Keychain refused to save or remove the key. Allow access in Keychain Access, or the old key may come back after a restart.",
                      systemImage: "exclamationmark.triangle").foregroundStyle(.red).font(.caption)
            }
            if model.keyOverPlainHTTP {
                Label("This address uses plain http, so the key is sent unencrypted. Fine on a private network like Tailscale; avoid it otherwise.",
                      systemImage: "exclamationmark.triangle").foregroundStyle(.orange).font(.caption)
            }
            Text("The Basalt server on your DGX Spark or any Blackwell box.")
        }
        Section {
            HStack {
                switch model.connection {
                case .unknown:
                    Text("Not tested yet").foregroundStyle(.secondary)
                case .testing:
                    ProgressView().controlSize(.small); Text("Testing…").foregroundStyle(.secondary)
                case .ok:
                    Label("Connected", systemImage: "checkmark.circle.fill").foregroundStyle(.green)
                case .failed(let message):
                    Label(message, systemImage: "exclamationmark.triangle.fill").foregroundStyle(.orange)
                        .fixedSize(horizontal: false, vertical: true)
                }
                Spacer()
                Button("Test connection") { Task { await model.testConnection() } }
            }
            Text("A successful test also approves this address to receive clips of your screen while a task runs. Only test servers you own or trust.")
                .font(.caption).foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    @ViewBuilder private var aboutPane: some View {
        Section("Start") {
            row("Summon", "Tap your shortcut, or use the menu bar icon.")
            row("Ask", "Type a task and press Return, or tap the mic and say it.")
            row("Steer", "In preview, type or talk while it works. In live mode, talk (mic on before you start); Esc twice stops.")
        }
        Section("Take back control") {
            row("Stop", "Press the stop button, your shortcut, or Esc twice.")
            row("Mouse", "Move the mouse and it pauses; it resumes a moment after you let go.")
        }
    }

    private func row(_ title: String, _ detail: String) -> some View {
        HStack(alignment: .firstTextBaseline) {
            Text(title).fontWeight(.medium).frame(width: 70, alignment: .leading)
            Text(detail).foregroundStyle(.secondary)
        }
    }
}

/// Owns the settings window. While it is open the app shows in the Dock and
/// has a menu bar, like any Mac app; when it closes it goes back to living in
/// the menu bar.
@MainActor
final class SetupWindow: NSObject, NSWindowDelegate {
    private var window: NSWindow?
    var onClose: () -> Void = {}
    /// Open until actually closed: a minimised window can be restored from the Dock.
    var isOpen: Bool { window != nil }

    /// Installs the app menu (⌘V, ⌘C… in the panel's text field) without opening Settings.
    func prepareMenu() {
        Self.aboutHandler = { [weak self] in self?.beforeShow() }
        Self.installMainMenu(settings: { [weak self] in self?.show(firstRun: false) })
    }
    /// Runs before the window appears, whichever route opened it.
    var beforeShow: () -> Void = {}

    func show(firstRun: Bool, pane: Pane? = nil) {
        beforeShow()
        Self.aboutHandler = { [weak self] in self?.beforeShow() }
        NSApp.setActivationPolicy(.regular)
        Self.installMainMenu(settings: { [weak self] in self?.show(firstRun: false) })
        if let window {
            NSApp.activate(ignoringOtherApps: true)
            window.makeKeyAndOrderFront(nil)
            if let pane { NotificationCenter.default.post(name: .skydiveSelectPane, object: pane) }
            return
        }
        let initial: Pane = pane ?? (Permission.allRequiredGranted ? .general : .permissions)
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 780, height: 540),
                              styleMask: [.titled, .closable, .miniaturizable, .fullSizeContentView],
                              backing: .buffered, defer: false)
        window.title = "Qwen Skydive"
        window.titlebarAppearsTransparent = true
        window.toolbarStyle = .unified
        window.isReleasedWhenClosed = false
        window.contentView = NSHostingView(rootView: SetupView(initial: initial))
        window.center()
        window.delegate = self
        self.window = window
        NSApp.activate(ignoringOtherApps: true)
        window.makeKeyAndOrderFront(nil)
    }

    func windowDidDeminiaturize(_ notification: Notification) {
        beforeShow()
    }

    func windowWillClose(_ notification: Notification) {
        window = nil
        Settings.shared.persistAPIKey()
        Settings.shared.setupDone = true
        NSApp.setActivationPolicy(.accessory)
        onClose()
    }

    private static var menuInstalled = false
    private static var settingsHandler: () -> Void = {}
    @objc private static func openSettingsFromMenu() { settingsHandler() }
    /// The About panel is one of our windows the model cannot see, so it follows
    /// the same rule as Settings: a live run stops before it appears.
    nonisolated(unsafe) static var aboutHandler: () -> Void = {}
    @objc private static func openAboutFromMenu() {
        aboutHandler()
        NSApp.orderFrontStandardAboutPanel(nil)
    }

    /// App, Edit and Window menus. Edit matters: without it ⌘V does nothing
    /// in the text fields.
    private static func installMainMenu(settings: @escaping () -> Void) {
        settingsHandler = settings
        guard !menuInstalled else { return }
        menuInstalled = true
        let main = NSMenu()

        let appItem = NSMenuItem(); main.addItem(appItem)
        let app = NSMenu(); appItem.submenu = app
        let about = NSMenuItem(title: "About Qwen Skydive", action: #selector(SetupWindow.openAboutFromMenu), keyEquivalent: "")
        about.target = SetupWindow.self
        app.addItem(about)
        app.addItem(.separator())
        let prefs = NSMenuItem(title: "Settings…", action: #selector(SetupWindow.openSettingsFromMenu), keyEquivalent: ",")
        prefs.target = SetupWindow.self
        app.addItem(prefs)
        app.addItem(.separator())
        app.addItem(withTitle: "Hide Qwen Skydive", action: #selector(NSApplication.hide(_:)), keyEquivalent: "h")
        app.addItem(.separator())
        app.addItem(withTitle: "Quit Qwen Skydive", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")

        let editItem = NSMenuItem(); main.addItem(editItem)
        let edit = NSMenu(title: "Edit"); editItem.submenu = edit
        edit.addItem(withTitle: "Undo", action: Selector(("undo:")), keyEquivalent: "z")
        edit.addItem(withTitle: "Redo", action: Selector(("redo:")), keyEquivalent: "Z")
        edit.addItem(.separator())
        edit.addItem(withTitle: "Cut", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        edit.addItem(withTitle: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        edit.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        edit.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")

        let winItem = NSMenuItem(); main.addItem(winItem)
        let win = NSMenu(title: "Window"); winItem.submenu = win
        win.addItem(withTitle: "Minimize", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
        win.addItem(withTitle: "Close", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
        NSApp.mainMenu = main
        NSApp.windowsMenu = win
    }

    /// Launches a fresh copy of the app and quits this one, so newly granted
    /// permissions take effect.
    static func relaunch() {
        Settings.shared.persistAPIKey()
        if Bundle.main.bundleURL.pathExtension == "app" {
            // Quit only after Launch Services confirms the new copy opened.
            let config = NSWorkspace.OpenConfiguration()
            config.createsNewApplicationInstance = true
            NSWorkspace.shared.openApplication(at: Bundle.main.bundleURL, configuration: config) { _, error in
                if error == nil { DispatchQueue.main.async { H264ClipEncoder.removeOwnInFlightClips(); exit(0) } }
            }
            return
        }
        let task = Process()
        if let exe = Bundle.main.executableURL {
            // Standalone executable (swift run): start the same binary again.
            task.executableURL = exe
            task.arguments = Array(CommandLine.arguments.dropFirst())
        } else { return }
        // Only quit once the replacement really started.
        guard (try? task.run()) != nil else { return }
        H264ClipEncoder.removeOwnInFlightClips()
        exit(0)
    }
}
