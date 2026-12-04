import Foundation
import Observation

struct AttentionCardSource {
    let computer: Computer
    let session: RemoteSession
    let interaction: AttentionInteraction?
    let card: AttentionCardItem
}

enum AttentionSendError: LocalizedError {
    case notSent(String)
    case uncertain(String)

    var errorDescription: String? {
        switch self {
        case .notSent(let detail), .uncertain(let detail): return detail
        }
    }
}

/// Owns card-only SSH channels. It never writes to or replaces a terminal channel.
@MainActor
@Observable
final class AttentionCardsModel {
    private(set) var activeCards: [AttentionCardItem] = []
    private(set) var laterCards: [AttentionCardItem] = []
    private(set) var details: [UUID: String] = [:]
    private(set) var isLoading = false
    private(set) var isOnline = true

    @ObservationIgnored private var computers: [Computer] = []
    @ObservationIgnored private var inventory: [UUID: ComputerState] = [:]
    private var snapshots: [UUID: AttentionSnapshot] = [:]
    private var observed: [UUID: Date] = [:]
    @ObservationIgnored private var requested: [UUID: Date] = [:]
    private var sources: [String: AttentionCardSource] = [:]
    @ObservationIgnored private var tasks: [UUID: Task<Void, Never>] = [:]
    @ObservationIgnored private var generations: [UUID: UUID] = [:]
    @ObservationIgnored private var previews: [String: String] = [:]
    @ObservationIgnored private var visible = Set<String>()
    @ObservationIgnored private var previewDates: [String: Date] = [:]
    @ObservationIgnored private var previewErrors: [String: String] = [:]
    @ObservationIgnored private var previewTasks: [String: Task<Void, Never>] = [:]
    @ObservationIgnored private var previewGenerations: [String: UUID] = [:]
    @ObservationIgnored private var responses: [String: SSHTransport] = [:]
    @ObservationIgnored private var acknowledged = Set<String>()
    @ObservationIgnored private var uncertain: [String: String] = [:]
    @ObservationIgnored private var active = false
    @ObservationIgnored private let defaults: UserDefaults
    @ObservationIgnored private var snoozed: [String: Date]
    private static let laterKey = "attention.later.v1"
    static let freshness: TimeInterval = 30
    static let snoozeDuration: TimeInterval = 15 * 60

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        if let data = defaults.data(forKey: Self.laterKey),
           let saved = try? JSONDecoder().decode([String: Date].self, from: data) {
            snoozed = saved.filter { $0.value > Date() }
        } else { snoozed = [:] }
    }

    func update(computers: [Computer], states: [UUID: ComputerState], isOnline: Bool) {
        for previous in self.computers {
            guard var current = computers.first(where: { $0.id == previous.id }) else {
                invalidate(previous.id)
                continue
            }
            current.name = previous.name
            if current != previous { invalidate(previous.id) }
        }
        self.computers = computers
        inventory = states
        self.isOnline = isOnline
        // Losing inventory invalidates live proof, even when the endpoint comes
        // back with the same session lifetime. Keep only its cached card context.
        for computer in computers {
            if case .loaded = states[computer.id]?.phase { continue }
            tasks.removeValue(forKey: computer.id)?.cancel()
            generations[computer.id] = nil
            requested[computer.id] = nil
            observed[computer.id] = nil
        }
        if !isOnline { stopWork() }
        rebuild()
        guard active, isOnline else { return }
        for computer in computers {
            guard let state = states[computer.id], case .loaded = state.phase,
                  let date = state.lastRefresh, requested[computer.id] != date else { continue }
            refresh(computer)
        }
    }

    func setActive(_ value: Bool) {
        active = value
        if value {
            update(computers: computers, states: inventory, isOnline: isOnline)
        } else {
            stopWork()
            rebuild()
        }
    }

    func source(_ id: String) -> AttentionCardSource? { sources[id] }

    func reporterConnection(for session: RemoteSession, on computerID: UUID,
                            now: Date = Date()) -> ReporterConnection? {
        guard active, isOnline, let state = inventory[computerID], case .loaded = state.phase,
              state.sessions.contains(where: { $0.hasSameLifetime(as: session) }),
              let date = observed[computerID], now.timeIntervalSince(date) >= 0,
              now.timeIntervalSince(date) <= Self.freshness else { return nil }
        return snapshots[computerID]?.reporterConnection(for: session)
    }

    func unverifiedCount(on computerID: UUID, now: Date = Date()) -> Int {
        guard isOnline, let state = inventory[computerID], case .loaded = state.phase else { return 0 }
        return state.sessions.reduce(0) {
            $0 + ($1.status == nil && reporterConnection(for: $1, on: computerID, now: now) == nil ? 1 : 0)
        }
    }

    func refreshAll() async {
        guard active, isOnline else { return }
        for computer in computers { refresh(computer) }
        let pending = Array(tasks.values)
        for task in pending { await task.value }
    }

    private func refresh(_ computer: Computer) {
        let id = computer.id
        guard active, isOnline, tasks[id] == nil, case .loaded = inventory[id]?.phase else { return }
        let prefix = id.uuidString + "/"
        guard !responses.keys.contains(where: { $0.hasPrefix(prefix) }) else { return }
        let generation = UUID()
        generations[id] = generation
        requested[id] = inventory[id]?.lastRefresh
        isLoading = true
        tasks[id] = Task { [weak self] in
            guard let self else { return }
            let transport = SSHTransport(computer: computer)
            let result: Result<AttentionSnapshot, Error>
            do {
                result = .success(try await transport.attentionSnapshot(assets: AttentionProtocol.Assets()))
            } catch { result = .failure(error) }
            await transport.disconnect()
            guard !Task.isCancelled, self.generations[id] == generation,
                  self.sameEndpoint(computer), self.active, self.isOnline else { return }
            self.tasks[id] = nil
            self.generations[id] = nil
            self.isLoading = !self.tasks.isEmpty
            self.receiveSnapshot(result, from: computer, at: Date())
            for card in self.activeCards where self.visible.contains(card.id) && self.sources[card.id]?.computer.id == id {
                self.loadPreview(card)
            }
        }
    }

    /// Applies an endpoint-checked response; cached connections are never proof after a failed refresh.
    func receiveSnapshot(_ result: Result<AttentionSnapshot, Error>, from computer: Computer, at date: Date) {
        guard active, isOnline, sameEndpoint(computer),
              case .loaded = inventory[computer.id]?.phase else { return }
        let id = computer.id
        switch result {
        case .success(let snapshot):
            snapshots[id] = snapshot
            observed[id] = date
            details[id] = snapshot.detail
            // Only a fresh authoritative snapshot can make an uncertain request answerable again.
            for interaction in snapshot.interactions {
                uncertain[cardID(computer, interaction)] = nil
            }
            let live = Set(snapshot.interactions.map { cardID(computer, $0) })
            acknowledged = acknowledged.filter { !$0.hasPrefix(id.uuidString + "/") || live.contains($0) }
        case .failure(let error):
            observed[id] = nil
            details[id] = error.localizedDescription
        }
        rebuild(now: date)
    }

    func loadPreview(_ card: AttentionCardItem) {
        visible.insert(card.id)
        guard active, isOnline, let source = sources[card.id],
              case .loaded = inventory[source.computer.id]?.phase else { return }
        let key = previewKey(source.computer, source.session, paneID: source.interaction?.paneID)
        guard previewTasks[key] == nil,
              previewDates[key].map({ Date().timeIntervalSince($0) < 10 }) != true else { return }
        let generation = UUID()
        previewGenerations[key] = generation
        previewTasks[key] = Task { [weak self] in
            guard let self else { return }
            let transport = SSHTransport(computer: source.computer)
            let result: Result<String, Error>
            do { result = .success(try await transport.sessionPreview(source.session, paneID: source.interaction?.paneID)) }
            catch { result = .failure(error) }
            await transport.disconnect()
            guard !Task.isCancelled, self.previewGenerations[key] == generation,
                  self.sameEndpoint(source.computer), self.contains(source), self.active else { return }
            self.previewTasks[key] = nil
            self.previewGenerations[key] = nil
            self.previewDates[key] = Date()
            switch result {
            case .success(let text):
                self.previews[key] = text
                self.previewErrors[key] = nil
            case .failure(let error): self.previewErrors[key] = error.localizedDescription
            }
            self.rebuild()
        }
    }

    func hidePreview(_ card: AttentionCardItem) {
        visible.remove(card.id)
    }

    func snooze(_ card: AttentionCardItem, now: Date = Date()) {
        guard sources[card.id] != nil else { return }
        snoozed[card.id] = now.addingTimeInterval(Self.snoozeDuration)
        saveLater()
        rebuild(now: now)
    }

    func restore(_ card: AttentionCardItem, now: Date = Date()) {
        snoozed[card.id] = nil
        saveLater()
        rebuild(now: now)
    }

    func staleReason(for id: String, now: Date = Date()) -> String? {
        guard active, isOnline else { return "Offline or inactive. Refresh before sending; nothing was sent." }
        guard let source = sources[id], contains(source), let interaction = source.interaction else {
            return "This request ended or changed. Open the session for its current state."
        }
        guard sameEndpoint(source.computer), case .loaded = inventory[source.computer.id]?.phase,
              let date = observed[source.computer.id], now.timeIntervalSince(date) >= 0,
              now.timeIntervalSince(date) <= Self.freshness else {
            return "This card is no longer fresh. Refresh before sending."
        }
        guard interaction.canRespond else { return "This harness cannot answer this request remotely. Open the session." }
        if acknowledged.contains(id) { return "This request has already been answered." }
        return uncertain[id]
    }

    func send(_ id: String, text: String? = nil, choiceID: String? = nil,
              formJSON: String? = nil) async throws -> AttentionReceipt {
        if let reason = staleReason(for: id) { throw AttentionSendError.notSent(reason) }
        guard responses[id] == nil, let source = sources[id], let interaction = source.interaction else {
            throw AttentionSendError.notSent("An answer is already being sent, or the request changed.")
        }
        guard [text != nil, choiceID != nil, formJSON != nil].filter({ $0 }).count == 1 else {
            throw AttentionSendError.notSent("Choose one response before sending.")
        }
        if let text {
            guard interaction.kind == .suggestion, !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
                  text.utf8.count <= 32_768 else { throw AttentionSendError.notSent("The suggested reply is empty or too long.") }
        }
        if let choiceID, !interaction.options.contains(where: { $0.id == choiceID }) {
            throw AttentionSendError.notSent("That choice is no longer available.")
        }
        if let formJSON {
            guard interaction.formHTML != nil, formJSON.utf8.count <= 65_536,
                  let data = formJSON.data(using: .utf8),
                  (try? JSONSerialization.jsonObject(with: data)) is [String: Any] else {
                throw AttentionSendError.notSent("Complete the current form before sending.")
            }
        }
        let assets: AttentionProtocol.Assets
        do { assets = try AttentionProtocol.Assets() }
        catch { throw AttentionSendError.notSent(error.localizedDescription) }
        let answer = AttentionAnswer(responseID: UUID(), interaction: interaction,
                                     text: text, choiceID: choiceID, formJSON: formJSON)
        // Size is decided here, before any connection, so an oversized answer is a definite non-send.
        let input: Data
        do { input = try AttentionProtocol.encode(answer) }
        catch { throw AttentionSendError.notSent(error.localizedDescription) }
        // An inventory response started before this mutation may not resurrect an old card.
        tasks[source.computer.id]?.cancel()
        tasks[source.computer.id] = nil
        generations[source.computer.id] = nil
        requested[source.computer.id] = nil
        let transport = SSHTransport(computer: source.computer)
        responses[id] = transport
        rebuild()
        do {
            let receipt = try await transport.answerAttention(answer, input: input, assets: assets)
            await transport.disconnect()
            guard responses[id] === transport else {
                throw SSHTransportError.message("The app or connection changed before delivery was confirmed. Check the session.")
            }
            responses[id] = nil
            switch receipt.status {
            case "accepted":
                acknowledged.insert(id)
                snoozed[id] = nil
                saveLater()
            case "uncertain": uncertain[id] = receipt.detail
            case "stale": observed[source.computer.id] = nil
            default: break
            }
            rebuild()
            if receipt.status != "uncertain" { refresh(source.computer) }
            return receipt
        } catch {
            await transport.disconnect()
            // A disconnected/replaced operation must not alter a newer response
            // or snapshot for this card when its old transport finally unwinds.
            if responses[id] === transport {
                responses[id] = nil
                if !(error is HostKeyError) { uncertain[id] = "Delivery was not confirmed. Check the session before answering again." }
                rebuild()
            }
            if error is HostKeyError { throw error }
            throw AttentionSendError.uncertain(error.localizedDescription)
        }
    }

    private func rebuild(now: Date = Date()) {
        var next: [String: AttentionCardSource] = [:]
        var cards: [AttentionCardItem] = []
        var currentPreviewKeys = Set<String>()
        for computer in computers {
            guard let state = inventory[computer.id] else { continue }
            let loaded: Bool
            if case .loaded = state.phase { loaded = true } else { loaded = false }
            let fresh = active && isOnline && loaded && observed[computer.id].map {
                now.timeIntervalSince($0) >= 0 && now.timeIntervalSince($0) <= Self.freshness
            } == true
            var represented = Set<SessionLifetime>()
            for interaction in snapshots[computer.id]?.interactions ?? [] {
                guard let session = state.sessions.first(where: interaction.matches) else { continue }
                if interaction.kind != .suggestion { represented.insert(session.lifetime) }
                let id = cardID(computer, interaction)
                guard !acknowledged.contains(id) else { continue }
                let key = previewKey(computer, session, paneID: interaction.paneID)
                currentPreviewKeys.insert(key)
                let kind: AttentionCardItem.Kind
                switch interaction.kind {
                case .suggestion: kind = .suggestion
                case .question: kind = .question
                case .approval: kind = .approval
                }
                let options = interaction.options.map { AttentionCardItem.Option(id: $0.id, label: $0.label, value: $0.id) }
                let card = AttentionCardItem(id: id, sessionName: session.name, computerName: computer.name,
                    kind: kind, title: interaction.title, context: interaction.context,
                    terminalPreview: previews[key], updatedAt: observed[computer.id],
                    statusDetail: !fresh ? "Cached context — refresh before answering" : (uncertain[id] ?? previewErrors[key]),
                    suggestedReply: interaction.suggestedReply, options: options,
                    alternativeOptionID: options.count == 2 ? options[1].id : nil,
                    acceptsFreeText: interaction.kind == .suggestion, hasForm: interaction.formHTML != nil,
                    canRespond: fresh && interaction.canRespond && responses[id] == nil && uncertain[id] == nil)
                next[id] = AttentionCardSource(computer: computer, session: session, interaction: interaction, card: card)
                cards.append(card)
            }
            for session in state.sessions where session.status == .error ||
                (session.status == .waiting && !represented.contains(session.lifetime)) {
                let key = previewKey(computer, session)
                currentPreviewKeys.insert(key)
                let id = key + "/\(session.status?.rawValue ?? "unknown")"
                let card = AttentionCardItem(id: id, sessionName: session.name, computerName: computer.name,
                    kind: session.status == .error ? .error : .waiting,
                    title: session.status == .error ? "The agent reported an error" : "This session needs your attention",
                    context: nil, terminalPreview: previews[key], updatedAt: previewDates[key],
                    statusDetail: !loaded || !isOnline ? "Cached context — computer unavailable" :
                        (previewErrors[key] ?? "Open the session to read and answer this request."),
                    canRespond: false)
                next[id] = AttentionCardSource(computer: computer, session: session, interaction: nil, card: card)
                cards.append(card)
            }
        }
        for key in Set(previews.keys).union(previewTasks.keys).union(previewDates.keys) where !currentPreviewKeys.contains(key) {
            previewTasks.removeValue(forKey: key)?.cancel()
            previewGenerations[key] = nil
            previews[key] = nil; previewDates[key] = nil; previewErrors[key] = nil
        }
        visible.formIntersection(next.keys)
        uncertain = uncertain.filter { next[$0.key] != nil || responses[$0.key] != nil }
        sources = next
        activeCards = cards.filter { snoozed[$0.id].map { $0 > now } != true }
        laterCards = cards.filter { snoozed[$0.id].map { $0 > now } == true }
        isLoading = !tasks.isEmpty
    }

    private func contains(_ source: AttentionCardSource) -> Bool {
        inventory[source.computer.id]?.sessions.contains(where: { $0.hasSameLifetime(as: source.session) }) == true
    }

    private func sameEndpoint(_ computer: Computer) -> Bool {
        guard var current = computers.first(where: { $0.id == computer.id }) else { return false }
        current.name = computer.name
        return current == computer
    }

    private func cardID(_ computer: Computer, _ interaction: AttentionInteraction) -> String {
        let lifetime = "\(interaction.serverPID)/\(interaction.serverStarted)/\(interaction.sessionID)/\(interaction.sessionCreated)/\(interaction.paneID)"
        return computer.id.uuidString + "/" + lifetime + "/" + interaction.requestKey
    }

    private func previewKey(_ computer: Computer, _ session: RemoteSession, paneID: String? = nil) -> String {
        "\(computer.id.uuidString)/\(session.serverPID)/\(session.serverStarted)/\(session.id)/\(session.created)/\(paneID ?? "active")"
    }

    private func saveLater() {
        snoozed = snoozed.filter { $0.value > Date() }
        if let data = try? JSONEncoder().encode(snoozed) { defaults.set(data, forKey: Self.laterKey) }
    }

    func invalidate(_ id: UUID) {
        tasks[id]?.cancel()
        tasks[id] = nil
        generations[id] = nil
        snapshots[id] = nil
        observed[id] = nil
        requested[id] = nil
        details[id] = nil
        let prefix = id.uuidString + "/"
        for key in Array(previewTasks.keys) where key.hasPrefix(prefix) {
            previewTasks.removeValue(forKey: key)?.cancel()
            previewGenerations[key] = nil
        }
        for key in Set(previews.keys).union(previewDates.keys).union(previewErrors.keys) where key.hasPrefix(prefix) {
            previews[key] = nil; previewDates[key] = nil; previewErrors[key] = nil
        }
        for key in Array(responses.keys) where key.hasPrefix(prefix) {
            if let transport = responses.removeValue(forKey: key) {
                uncertain[key] = "The computer changed during delivery. Check the original session."
                Task { await transport.disconnect() }
            }
        }
    }

    private func stopWork() {
        for task in tasks.values { task.cancel() }
        tasks.removeAll(); generations.removeAll(); requested.removeAll(); observed.removeAll()
        for task in previewTasks.values { task.cancel() }
        previewTasks.removeAll(); previewGenerations.removeAll()
        for (id, transport) in responses {
            uncertain[id] = "Delivery was interrupted. Check the session before sending again."
            Task { await transport.disconnect() }
        }
        responses.removeAll()
        isLoading = false
    }
}
