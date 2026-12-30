import Foundation

/// OpenAI-compatible `/v1/chat/completions` client for Basalt on the Spark.
/// User turns carry a `video_url` content block with a base64 H.264 MP4
/// micro-clip; conversation state is pruned so the server-side prefix cache
/// (and Spark VRAM) stays lean.
public final class BasaltClient: @unchecked Sendable {
    private let config: Config
    private let session: URLSession
    private let lock = NSLock()
    private var history: [ChatMessage] = []

    public struct ClientError: Error, CustomStringConvertible {
        public let description: String
        public init(_ description: String) { self.description = description }
    }

    public init(config: Config) {
        self.config = config
        let cfg = URLSessionConfiguration.default
        cfg.timeoutIntervalForRequest = 120
        cfg.timeoutIntervalForResource = 180
        cfg.httpAdditionalHeaders = ["Content-Type": "application/json"]
        // Screen clips only ever go to the address the user confirmed: a
        // redirect to another origin is refused, never followed.
        self.session = URLSession(configuration: cfg, delegate: SameOriginRedirects(), delegateQueue: nil)
    }

    deinit { session.finishTasksAndInvalidate() }   // the session retains its delegate

    // MARK: Conversation state

    /// Seeds history with the system prompt and the goal, then keeps only
    /// the last `historyExchanges` user/assistant pairs afterwards.
    public func seed(goal: String) {
        lock.withLock {
            steering.removeAll()   // corrections belong to the conversation they were given in
            history = [
                ChatMessage(role: .system, text: SystemPrompt.text),
                ChatMessage(role: .user, text: "GOAL: \(goal)"),
            ]
        }
    }

    /// Injects a mid-task steering turn (used by voice interrupts).
    public func injectUserText(_ text: String) {
        lock.withLock { history.append(ChatMessage(role: .user, text: text)); pruneLocked() }
    }

    /// The user's own corrections stay in every request, even after the rolling
    /// history has dropped the turn they were typed in (newest six).
    private var steering: [String] = []
    public func injectSteering(_ text: String) {
        lock.withLock {
            steering.append(text); if steering.count > 6 { steering.removeFirst() }
            history.append(ChatMessage(role: .user, text: text)); pruneLocked()
        }
    }

    private func pruneLocked() {
        let keep = config.historyExchanges
        guard history.count > 2 + keep * 2 else { return }
        let system = history.prefix(while: { $0.role == .system })
        let goal = history.first(where: { $0.text?.hasPrefix("GOAL:") == true })
        let tail = Array(history.suffix(keep * 2))
        var pruned: [ChatMessage] = Array(system)
        if let goal, !tail.contains(where: { $0.text == goal.text }) { pruned.append(goal) }
        for note in steering where !tail.contains(where: { $0.text == note }) {
            pruned.append(ChatMessage(role: .user, text: note))
        }
        // Only the newest clip stays as video; older turns become a short
        // placeholder so the request does not carry several base64 MP4s and
        // the server's prefix cache stays lean.
        var seenVideo = false
        for var message in tail.reversed() {
            if message.videoBase64 != nil {
                if seenVideo {
                    message.videoBase64 = nil
                    message.text = message.text ?? "(earlier screen clip omitted)"
                }
                seenVideo = true
            }
            pruned.append(message)
        }
        // The loop above walked the tail backwards to find the newest clip;
        // restore chronological order.
        let headCount = pruned.count - tail.count
        pruned = Array(pruned.prefix(headCount)) + pruned.suffix(tail.count).reversed()
        history = pruned
    }

    // MARK: Request building

    private func contentBlocks(_ message: ChatMessage) -> [[String: any Sendable]] {
        var blocks: [[String: any Sendable]] = []
        if let text = message.text { blocks.append(["type": "text", "text": text]) }
        if let video = message.videoBase64 {
            blocks.append([
                "type": "video_url",
                "video_url": ["url": "data:video/mp4;base64,\(video)"],
            ])
        }
        return blocks
    }

    private func requestBody(videoBase64: String) throws -> Data {
        try lock.withLock {
            // Build the body from history plus the clip without committing the
            // turn. The user/assistant pair is appended together only after a
            // reply arrives, so a failed or cancelled request leaves no
            // dangling user message and never puts two user turns in a row.
            var prospective = history
            prospective.append(ChatMessage(role: .user, videoBase64: videoBase64))
            let messages: [[String: any Sendable]] = prospective.enumerated().map { index, msg in
                var sent = msg
                // Only the clip captured for this turn travels as video.
                // Anything older would double the vision tokens per request.
                if index != prospective.count - 1, sent.videoBase64 != nil {
                    sent.videoBase64 = nil
                    sent.text = sent.text ?? "(earlier screen clip omitted)"
                }
                return ["role": sent.role.rawValue, "content": contentBlocks(sent)]
            }
            let body: [String: any Sendable] = [
                "model": config.model,
                "messages": messages,
                "temperature": 0.1,
                "reasoning_effort": config.reasoning.rawValue,
                "max_tokens": config.maxTokens,
                "stream": false,
                // Qwen's thinking mode writes its chain of thought into the reply, which
                // is not the JSON this app needs: ask the server's template to skip it.
                "chat_template_kwargs": ["enable_thinking": config.reasoning != .none],
            ]
            return try JSONSerialization.data(withJSONObject: body, options: [])
        }
    }

    /// Commits a completed exchange to history.
    private func commitTurn(videoBase64: String, reply: String) {
        lock.withLock {
            history.append(ChatMessage(role: .user, videoBase64: videoBase64))
            history.append(ChatMessage(role: .assistant, text: reply))
            pruneLocked()
        }
    }

    // MARK: Response parsing

    private struct ChatCompletion: Decodable {
        struct Choice: Decodable {
            struct Message: Decodable { let content: String? }
            let message: Message
        }
        struct Usage: Decodable {
            let completionTokens: Int?
            enum CodingKeys: String, CodingKey { case completionTokens = "completion_tokens" }
        }
        let choices: [Choice]
        let usage: Usage?
    }

    /// The reply as words for the person, when the model answered in plain text and not JSON. Nil for
    /// anything that looks like a broken or cut-off JSON reply, or for no text at all.
    static func proseReply(from raw: String) -> String? {
        var text = raw
        while let open = text.range(of: "<think>"), let close = text.range(of: "</think>", range: open.upperBound..<text.endIndex) {
            text.removeSubrange(open.lowerBound..<close.upperBound)
        }
        if let close = text.range(of: "</think>") { text = String(text[close.upperBound...]) }
        else if text.contains("<think>") { return nil }
        text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard text.count >= 2, text.count <= 4000 else { return nil }
        if text.contains("\"status\"") || text.contains("\"actions\"") || text.hasPrefix("{") || text.contains("{\"") || text.range(of: "\\{\\s*\"", options: .regularExpression) != nil || text.contains("\"thought\"") || text.hasPrefix("```") { return nil }
        return text
    }

    /// Strips code fences and any prose around the JSON object.
    static func extractJSONObject(from raw: String) -> String? {
        var text = raw
        // A reasoning block the server left in the reply is not part of the answer.
        while let open = text.range(of: "<think>"), let close = text.range(of: "</think>", range: open.upperBound..<text.endIndex) {
            text.removeSubrange(open.lowerBound..<close.upperBound)
        }
        if let close = text.range(of: "</think>") { text = String(text[close.upperBound...]) }
        text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if text.hasPrefix("```") {
            text = text.replacingOccurrences(of: "```json", with: "")
                .replacingOccurrences(of: "```", with: "")
                .trimmingCharacters(in: .whitespacesAndNewlines)
        }
        guard let start = text.firstIndex(of: "{"),
              let end = text.lastIndex(of: "}") else { return nil }
        return String(text[start...end])
    }

    // MARK: Send

    /// Sends one video micro-clip and returns the parsed agent response.
    /// `telemetry` reports (request seconds, completion tokens) when the
    /// server includes usage.
    public func send(
        videoBase64: String,
        telemetry: (@Sendable (Double, Int?) -> Void)? = nil
    ) async throws -> AgentResponse {
        var request = URLRequest(url: config.endpoint)
        request.httpMethod = "POST"
        request.httpBody = try requestBody(videoBase64: videoBase64)
        if let key = config.apiKey, !key.isEmpty {
            request.setValue("Bearer \(key)", forHTTPHeaderField: "Authorization")
        }

        let started = Date()
        let (data, response): (Data, URLResponse)
        do {
            (data, response) = try await session.data(for: request)
        } catch {
            // A cancelled request is not a failure: the kill switch and voice
            // steering both rely on the caller seeing cancellation, and
            // URLSession reports it as a URLError rather than Swift's
            // CancellationError.
            if Task.isCancelled || (error as? URLError)?.code == .cancelled {
                throw CancellationError()
            }
            throw ClientError("request to \(config.endpoint.host() ?? "basalt"): \(error.localizedDescription)")
        }
        let elapsed = Date().timeIntervalSince(started)
        guard let http = response as? HTTPURLResponse else {
            throw ClientError("no HTTP response")
        }
        guard (200..<300).contains(http.statusCode) else {
            let snippet = String(data: data.prefix(400), encoding: .utf8) ?? ""
            throw ClientError("HTTP \(http.statusCode): \(snippet)")
        }

        let completion = try JSONDecoder().decode(ChatCompletion.self, from: data)
        let tokens = completion.usage?.completionTokens
        telemetry?(elapsed, tokens)

        let raw = completion.choices.first?.message.content ?? ""
        if ProcessInfo.processInfo.environment["SKYDIVE_DEBUG"] != nil {
            FileHandle.standardError.write(Data("skydive-debug raw (\(tokens ?? -1) tokens): \(raw)\n".utf8))
        }
        // A bare "Done!" (no JSON) is the model announcing it finished: take it as done.
        let bare = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if bare.count <= 24, !bare.contains("{"), !bare.contains("?"), bare.lowercased().hasPrefix("done") {
            commitTurn(videoBase64: videoBase64, reply: raw)
            return AgentResponse(thought: bare, message: "Done!", status: .done, actions: [])
        }
        guard let json = Self.extractJSONObject(from: raw),
              let jsonData = json.data(using: .utf8),
              var parsed = try? JSONDecoder().decode(AgentResponse.self, from: jsonData)
        else {
            // Plain words instead of the JSON schema (a chat-style question, a conversational reply):
            // that is an answer for the person. Show it and end the task; do not loop on it.
            if let prose = Self.proseReply(from: raw) {
                let reply = AgentResponse(thought: prose, message: prose,
                                          status: prose.hasSuffix("?") ? .needInput : .done, actions: [])
                let encoded = (try? JSONEncoder().encode(reply)).flatMap { String(data: $0, encoding: .utf8) } ?? raw
                commitTurn(videoBase64: videoBase64, reply: encoded)
                return reply
            }
            // Broken or cut-off JSON: the turn is dropped, not remembered. A stand-in reply in the
            // history gets copied back by the model, so the next clip is simply sent again.
            throw ClientError("model did not return the JSON schema: \(raw.prefix(200))")
        }
        parsed.actions.removeAll { action in
            if [.click, .doubleClick, .rightClick].contains(action.kind) {
                return action.point2D?.count != 2
            }
            return false
        }
        commitTurn(videoBase64: videoBase64, reply: raw)
        return parsed
    }
}

/// Refuses redirects that leave the original scheme, host or port.
final class SameOriginRedirects: NSObject, URLSessionTaskDelegate, @unchecked Sendable {
    func urlSession(_ session: URLSession, task: URLSessionTask,
                    willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest,
                    completionHandler: @escaping (URLRequest?) -> Void) {
        func origin(_ u: URL?) -> String {
            "\(u?.scheme?.lowercased() ?? "")://\(u?.host()?.lowercased() ?? ""):\(u?.port ?? -1)"
        }
        completionHandler(origin(task.originalRequest?.url) == origin(request.url) ? request : nil)
    }
}
