import Foundation

/// A request belongs to one live harness instance and one tmux session lifetime.
/// Status-only reporters never acquire response capability by inference.
struct AttentionInteraction: Codable, Equatable, Identifiable {
    enum Kind: String, Codable { case suggestion, question, approval }
    struct Option: Codable, Equatable, Identifiable {
        let id: String
        let label: String
    }

    let id: String
    let revision: String
    let instanceID: String
    let harnessSessionID: String
    let paneID: String
    let sessionID: String
    let serverPID: Int64
    let serverStarted: Int64
    let sessionCreated: Int64
    let kind: Kind
    let title: String
    let context: String
    let suggestedReply: String?
    let options: [Option]
    let formHTML: String?
    let updatedAt: Int64
    let canRespond: Bool

    func matches(_ session: RemoteSession) -> Bool {
        sessionID == session.id && serverPID == session.serverPID &&
            serverStarted == session.serverStarted && sessionCreated == session.created
    }

    var requestKey: String {
        [instanceID, harnessSessionID, id, revision].map { "\($0.utf8.count):\($0)" }.joined()
    }
}

struct AttentionSnapshot: Decodable, Equatable {
    let version: Int
    let interactions: [AttentionInteraction]
    let detail: String
}

/// The wire envelope for `respond`. Only the captured identity of `interaction`
/// travels (the bridge's `captured_identity` keys); its display content — context,
/// form markup, options, suggested reply — stays local, so a large but valid card
/// never pushes a small answer over the transport's size limit.
struct AttentionAnswer: Encodable {
    let responseID: UUID
    let interaction: AttentionInteraction
    let text: String?
    let choiceID: String?
    /// JSON form values are validated against the live form by the harness.
    let formJSON: String?

    private enum CodingKeys: String, CodingKey {
        case responseID, interaction, text, choiceID, formJSON
    }

    private enum IdentityKeys: String, CodingKey {
        case id, revision, instanceID, harnessSessionID, paneID, sessionID, serverPID, serverStarted, sessionCreated
    }

    func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(responseID, forKey: .responseID)
        try container.encodeIfPresent(text, forKey: .text)
        try container.encodeIfPresent(choiceID, forKey: .choiceID)
        try container.encodeIfPresent(formJSON, forKey: .formJSON)
        var identity = container.nestedContainer(keyedBy: IdentityKeys.self, forKey: .interaction)
        try identity.encode(interaction.id, forKey: .id)
        try identity.encode(interaction.revision, forKey: .revision)
        try identity.encode(interaction.instanceID, forKey: .instanceID)
        try identity.encode(interaction.harnessSessionID, forKey: .harnessSessionID)
        try identity.encode(interaction.paneID, forKey: .paneID)
        try identity.encode(interaction.sessionID, forKey: .sessionID)
        try identity.encode(interaction.serverPID, forKey: .serverPID)
        try identity.encode(interaction.serverStarted, forKey: .serverStarted)
        try identity.encode(interaction.sessionCreated, forKey: .sessionCreated)
    }
}

struct AttentionReceipt: Decodable {
    let version: Int
    let responseID: UUID
    let requestID: String
    let revision: String
    let status: String
    let detail: String
}

enum AttentionProtocol {
    struct Assets {
        let script: String

        init(bundle: Bundle = .main) throws {
            guard let url = bundle.url(forResource: "attention", withExtension: "py") else {
                throw SSHTransportError.message("Attention resources are missing. Update Delux before answering from a card.")
            }
            script = try String(contentsOf: url, encoding: .utf8)
        }

        func command(_ operation: String) -> String {
            ["python3", "-c", script, operation].map(TmuxProtocol.quote).joined(separator: " ")
        }
    }

    /// Largest `respond` envelope the bridge is handed; checked before anything connects.
    static let maxAnswerBytes = 131_072

    /// The exact bytes `respond` reads on stdin, or a definite error when the answer is too large to send.
    static func encode(_ answer: AttentionAnswer) throws -> Data {
        let data = try JSONEncoder().encode(answer)
        guard data.count <= maxAnswerBytes else {
            throw SSHTransportError.message("The answer is too large to send. Shorten it; nothing was sent.")
        }
        return data
    }

    static func snapshot(_ data: Data) throws -> AttentionSnapshot {
        guard data.count <= 1_048_576 else { throw malformed() }
        let result: AttentionSnapshot
        do { result = try JSONDecoder().decode(AttentionSnapshot.self, from: data) }
        catch { throw malformed() }
        guard result.version == 1, result.interactions.count <= 128,
              Set(result.interactions.map(\.requestKey)).count == result.interactions.count,
              result.interactions.allSatisfy(valid) else { throw malformed() }
        return result
    }

    static func receipt(_ data: Data, for answer: AttentionAnswer) throws -> AttentionReceipt {
        guard data.count <= 16_384,
              let result = try? JSONDecoder().decode(AttentionReceipt.self, from: data),
              result.version == 1, result.responseID == answer.responseID,
              result.requestID == answer.interaction.id,
              result.revision == answer.interaction.revision,
              ["accepted", "stale", "rejected", "uncertain"].contains(result.status) else {
            throw SSHTransportError.message("No matching acknowledgment arrived. The response may have been accepted; check the session before sending again.")
        }
        return result
    }

    private static func valid(_ request: AttentionInteraction) -> Bool {
        func identifier(_ value: String) -> Bool {
            !value.isEmpty && value.utf8.count <= 256 &&
                !value.unicodeScalars.contains(where: CharacterSet.controlCharacters.contains)
        }
        guard [request.id, request.revision, request.instanceID, request.harnessSessionID].allSatisfy(identifier),
              TmuxProtocol.validID(request.sessionID),
              request.paneID.first == "%", !request.paneID.dropFirst().isEmpty,
              request.paneID.dropFirst().utf8.allSatisfy({ (48...57).contains($0) }),
              request.serverPID > 0, request.serverStarted > 0, request.sessionCreated > 0,
              request.updatedAt > 0, request.title.utf8.count <= 4096,
              request.context.utf8.count <= 65_536,
              (request.suggestedReply?.utf8.count ?? 0) <= 32_768,
              (request.formHTML?.utf8.count ?? 0) <= 65_536,
              request.options.count <= 64,
              Set(request.options.map(\.id)).count == request.options.count,
              request.options.allSatisfy({ identifier($0.id) && !$0.label.isEmpty && $0.label.utf8.count <= 4096 }) else {
            return false
        }
        if request.canRespond {
            switch request.kind {
            case .suggestion: return request.suggestedReply?.isEmpty == false
            case .question, .approval: return !request.options.isEmpty || request.formHTML?.isEmpty == false
            }
        }
        return true
    }

    private static func malformed() -> SSHTransportError {
        .message("Attention returned an invalid or unsupported response. Open the session instead; nothing was sent.")
    }
}
