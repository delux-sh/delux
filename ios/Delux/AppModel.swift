import Foundation
import Network
import Observation
import OSLog
import SwiftUI

/// Identity of the session a terminal is attached to. It outlives the SSH
/// connection: backgrounding drops the connection, not the route. The saved
/// session (with its tmux server identity) is what every reattach uses; a
/// refreshed inventory never replaces it silently.
struct SessionRoute: Hashable {
    let computerID: UUID
    let session: RemoteSession

    init(computerID: UUID, session: RemoteSession) {
        self.computerID = computerID
        var identity = session
        identity.status = nil
        self.session = identity
    }

    var sessionName: String { session.name }
}

enum ConnectionPhase: Equatable {
    case idle
    case loading
    case loaded
    case failed(String)
    case authenticationRequired(SSHAuthenticationError)
    case hostKeyUnknown(fingerprint: String)
    case hostKeyChanged(expected: String, received: String)

    static func failure(_ error: Error) -> ConnectionPhase {
        switch error {
        case let authentication as SSHAuthenticationError:
            return .authenticationRequired(authentication)
        case HostKeyError.unknown(let fingerprint):
            return .hostKeyUnknown(fingerprint: fingerprint)
        case HostKeyError.changed(let expected, let received):
            return .hostKeyChanged(expected: expected, received: received)
        default:
            return .failed(error.localizedDescription)
        }
    }

    var canRefreshAutomatically: Bool {
        switch self {
        case .idle, .loaded, .failed: return true
        case .loading, .authenticationRequired, .hostKeyUnknown, .hostKeyChanged: return false
        }
    }
}

struct ComputerState: Equatable {
    var phase: ConnectionPhase = .idle
    var sessions: [RemoteSession] = []
    var lastRefresh: Date?
    var isRefreshing = false
    var connectedAddress: SSHAddress?

    var hasLoadedOnce: Bool { lastRefresh != nil }
}

struct HostKeyPrompt: Identifiable {
    let computer: Computer
    let fingerprint: String
    var id: UUID { computer.id }
}

struct SignInPrompt: Identifiable {
    let id = UUID()
    let computer: Computer
    let configurationRevision: UUID?
}

enum SignInError: LocalizedError, Equatable {
    case stale
    case missingUsername
    case missingPassword

    var errorDescription: String? {
        switch self {
        case .stale: return "This connection changed. Close Sign In and choose the computer again."
        case .missingUsername: return "Enter the SSH username."
        case .missingPassword: return "Enter the password."
        }
    }
}

enum StorageError: LocalizedError, Equatable {
    /// `computers.json` exists but cannot be read; it is left untouched.
    case unreadable(String)
    case unwritable(String)
    /// Mutation refused because the saved configuration could not be read.
    case locked

    var errorDescription: String? {
        switch self {
        case .unreadable(let reason):
            return "Saved computers could not be read (\(reason)). The file was left in place; nothing can be changed until it is restored or set aside."
        case .unwritable(let reason):
            return "Could not save computers: \(reason)"
        case .locked:
            return "Saved computers could not be read, so changes are disabled. Set the unreadable file aside from the dashboard to start over."
        }
    }
}

/// Non-secret computer configuration in the app sandbox. Secrets live in `CredentialStore`.
struct ComputerStore {
    let url: URL

    init() {
        let support = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        url = support.appendingPathComponent("Delux", isDirectory: true).appendingPathComponent("computers.json")
    }

    init(url: URL) {
        self.url = url
    }

    /// Absent file means a fresh install. Anything else that fails is reported, never replaced.
    func load() throws -> [Computer] {
        guard FileManager.default.fileExists(atPath: url.path) else { return [] }
        do {
            let data = try Data(contentsOf: url)
            return try JSONDecoder().decode([Computer].self, from: data)
        } catch {
            throw StorageError.unreadable(error.localizedDescription)
        }
    }

    func save(_ computers: [Computer]) throws {
        do {
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            let encoder = JSONEncoder()
            encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
            try encoder.encode(computers).write(to: url, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
        } catch {
            throw StorageError.unwritable(error.localizedDescription)
        }
    }

    /// Moves an unreadable file aside (keeping it) so the app can start with an empty list.
    func setAsideUnreadable() throws {
        let stamp = ISO8601DateFormatter().string(from: Date()).replacingOccurrences(of: ":", with: "-")
        let aside = url.deletingLastPathComponent().appendingPathComponent("computers.unreadable-\(stamp).json")
        do {
            try FileManager.default.moveItem(at: url, to: aside)
        } catch {
            throw StorageError.unwritable(error.localizedDescription)
        }
    }
}

@MainActor
@Observable
final class AppModel {
    private(set) var computers: [Computer] = [] {
        didSet { updateAttention() }
    }
    private(set) var states: [UUID: ComputerState] = [:] {
        didSet { updateAttention() }
    }
    private(set) var isOnline = true {
        didSet { updateAttention() }
    }
    private(set) var attention = AttentionInbox()
    let reportingSetup = ReportingSetupModel()
    let attentionCards = AttentionCardsModel()
    private(set) var terminal: TerminalSessionController?
    /// Set when the saved configuration is unreadable; every mutation is refused until it clears.
    private(set) var storageError: StorageError?
    var path: [SessionRoute] = []
    var hostKeyPrompt: HostKeyPrompt?
    private(set) var signInPrompt: SignInPrompt?
    private(set) var browseRequest = UUID()
    let nearby = NearbyComputers()
    let trustedDiscovery = TrustedComputerDiscovery()
    var endSessionPrompt: EndSessionPrompt?
    var endSessionError: String?
    private(set) var endingSession: EndSessionPrompt?

    @ObservationIgnored private let store: ComputerStore
    @ObservationIgnored private var transports: [UUID: SSHTransport] = [:]
    @ObservationIgnored private var refreshTasks: [UUID: Task<Void, Never>] = [:]
    @ObservationIgnored private var refreshTokens: [UUID: UUID] = [:]
    @ObservationIgnored private var computerRevisions: [UUID: UUID] = [:]
    @ObservationIgnored private var endSessionTask: Task<Void, Never>?
    @ObservationIgnored private var pollTask: Task<Void, Never>?
    @ObservationIgnored private let monitor = NWPathMonitor()
    @ObservationIgnored private var isForeground = false
    @ObservationIgnored private let logger = Logger(subsystem: "sh.delux.ios", category: "AppModel")

    static let pollInterval: Duration = .seconds(10)

    init(store: ComputerStore = ComputerStore()) {
        self.store = store
        do {
            computers = try store.load()
        } catch let error as StorageError {
            storageError = error
        } catch {
            storageError = .unreadable(error.localizedDescription)
        }
        for computer in computers {
            states[computer.id] = ComputerState()
            computerRevisions[computer.id] = UUID()
        }
        updateAttention()
        monitor.pathUpdateHandler = { [weak self] path in
            let online = path.status == .satisfied
            Task { @MainActor in self?.networkChanged(online: online) }
        }
        monitor.start(queue: DispatchQueue(label: "sh.delux.ios.network"))
    }

    // MARK: - Lookup

    func computer(_ id: UUID) -> Computer? {
        computers.first { $0.id == id }
    }

    func state(_ id: UUID) -> ComputerState {
        states[id] ?? ComputerState()
    }

    var waitingCount: Int { attention.waiting.count }

    /// LAN advertisements first, then tailnet peers reported by trusted saved computers.
    var nearbyCandidates: [NearbyComputer] {
        var endpoints = Set<SSHAddress>()
        let candidates = (nearby.computers + trustedDiscovery.computers).filter {
            endpoints.insert(SSHAddress(hostname: $0.address.hostname.lowercased(), port: $0.address.port)).inserted
        }
        return NearbyComputer.unsaved(candidates, among: computers)
    }

    /// Tailnet peers come only from saved computers whose pinned host key was just verified.
    func refreshDiscovery(force: Bool = false) {
        guard isForeground, isOnline else { return }
        trustedDiscovery.refresh(computers.filter {
            $0.hostKeyFingerprint != nil && state($0.id).phase == .loaded
        }, force: force)
    }

    private func updateAttention() {
        attention.update(computers: computers, states: states, isOnline: isOnline)
        if let prompt = endingSession {
            var cardStates = states
            cardStates[prompt.computer.id]?.phase = .idle
            attentionCards.update(computers: computers, states: cardStates, isOnline: isOnline)
        } else {
            attentionCards.update(computers: computers, states: states, isOnline: isOnline)
        }
    }

    // MARK: - Computers

    /// Only after the file is written does the in-memory list change, so the UI never claims a save that failed.
    func add(_ computer: Computer) throws {
        try persist(computers + [computer])
        states[computer.id] = ComputerState()
        computerRevisions[computer.id] = UUID()
        browseRequest = UUID()
        refresh(computer.id, promptForHostKey: true)
    }

    /// `credentialsChanged` forces new connections even when no visible field differs (a new password).
    func update(_ computer: Computer, credentialsChanged: Bool = false) throws {
        guard let index = computers.firstIndex(where: { $0.id == computer.id }) else { return }
        let previous = computers[index]
        var replacement = computers
        replacement[index] = computer
        try persist(replacement)
        if previous != computer || credentialsChanged {
            computerRevisions[computer.id] = UUID()
            if signInPrompt?.computer.id == computer.id { signInPrompt = nil }
        }

        var renamed = previous
        renamed.name = computer.name
        guard renamed != computer || credentialsChanged else { return }
        browseRequest = UUID()
        reportingSetup.invalidate(computer.id, reason: "The computer configuration changed.")
        attentionCards.invalidate(computer.id)
        interruptEndingSession(on: computer.id, reason: "The computer configuration changed during the request.")
        invalidate(computer.id)
        states[computer.id] = ComputerState()
        if hostKeyPrompt?.computer.id == computer.id { hostKeyPrompt = nil }
        if terminal?.route.computerID == computer.id {
            terminal?.computerChanged(computer)
        }
        refresh(computer.id, promptForHostKey: true)
    }

    func delete(_ id: UUID) throws {
        guard computers.contains(where: { $0.id == id }) else { return }
        try persist(computers.filter { $0.id != id })
        computerRevisions[id] = nil
        reportingSetup.invalidate(id, reason: "The computer was removed.")
        attentionCards.invalidate(id)
        interruptEndingSession(on: id, reason: "The computer was removed during the request.")
        if terminal?.route.computerID == id {
            path.removeAll()
            closeTerminal()
        }
        if hostKeyPrompt?.computer.id == id { hostKeyPrompt = nil }
        if signInPrompt?.computer.id == id { signInPrompt = nil }
        invalidate(id)
        states[id] = nil
        refreshDiscovery()
        do {
            try CredentialStore.delete(for: id)
        } catch {
            logger.error("Could not remove credentials: \(error.localizedDescription, privacy: .public)")
        }
    }

    /// Keeps the unreadable file under a new name and continues with an empty list.
    func setAsideUnreadableStorage() throws {
        guard case .unreadable = storageError else { return }
        try store.setAsideUnreadable()
        storageError = nil
    }

    private func persist(_ replacement: [Computer]) throws {
        if let storageError, case .unreadable = storageError {
            throw StorageError.locked
        }
        try store.save(replacement)
        computers = replacement
    }

    // MARK: - Sign in

    func requestSignIn(for candidate: NearbyComputer) {
        guard !NearbyComputer.unsaved([candidate], among: computers).isEmpty else { return }
        signInPrompt = SignInPrompt(
            computer: Computer(name: candidate.name, hostname: candidate.address.hostname,
                               port: candidate.address.port, username: ""),
            configurationRevision: nil
        )
    }

    func requestSignIn(for computer: Computer, after error: SSHAuthenticationError) {
        guard error.canSignInWithPassword, self.computer(computer.id) == computer,
              let revision = computerRevisions[computer.id] else { return }
        signInPrompt = SignInPrompt(computer: computer, configurationRevision: revision)
    }

    func cancelSignIn(_ prompt: SignInPrompt) {
        if signInPrompt?.id == prompt.id { signInPrompt = nil }
    }

    func submitSignIn(_ prompt: SignInPrompt, username: String, password: String) throws {
        guard signInPrompt?.id == prompt.id else { throw SignInError.stale }
        if let revision = prompt.configurationRevision {
            guard computer(prompt.computer.id) == prompt.computer,
                  computerRevisions[prompt.computer.id] == revision else { throw SignInError.stale }
        } else {
            let candidate = NearbyComputer(id: "", name: prompt.computer.name,
                                          address: SSHAddress(hostname: prompt.computer.hostname, port: prompt.computer.port))
            guard computer(prompt.computer.id) == nil,
                  !NearbyComputer.unsaved([candidate], among: computers).isEmpty else { throw SignInError.stale }
        }
        guard storageError == nil else { throw StorageError.locked }
        let username = username.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !username.isEmpty else { throw SignInError.missingUsername }
        guard !password.isEmpty else { throw SignInError.missingPassword }
        var computer = prompt.computer
        computer.username = username
        computer.authentication = .password
        try CredentialStore.setPassword(password, for: computer.id)
        if prompt.configurationRevision == nil {
            try add(computer)
        } else {
            try update(computer, credentialsChanged: true)
        }
        signInPrompt = nil
    }

    func connect(_ id: UUID) {
        browseRequest = UUID()
        refresh(id, promptForHostKey: true)
    }

    // MARK: - Host keys

    /// Pins the fingerprint only when the prompt still describes the current, unpinned endpoint.
    /// A stale prompt (edited host, already trusted, changed key) is discarded without effect.
    func trustHostKey(_ prompt: HostKeyPrompt) throws {
        guard var computer = computer(prompt.computer.id),
              computer.hostKeyFingerprint == nil,
              computer.hostname == prompt.computer.hostname,
              computer.port == prompt.computer.port,
              computer.lanAddress == prompt.computer.lanAddress,
              computer.username == prompt.computer.username else {
            hostKeyPrompt = nil
            refresh(prompt.computer.id)
            return
        }
        computer.hostKeyFingerprint = prompt.fingerprint
        try update(computer)
    }

    func presentHostKeyPrompt(for computer: Computer) {
        guard let current = self.computer(computer.id), current.hostKeyFingerprint == nil else { return }
        if case .hostKeyUnknown(let fingerprint) = state(current.id).phase {
            hostKeyPrompt = HostKeyPrompt(computer: current, fingerprint: fingerprint)
        } else if let terminal, terminal.route.computerID == current.id,
                  case .hostKeyUnknown(let fingerprint) = terminal.state {
            hostKeyPrompt = HostKeyPrompt(computer: current, fingerprint: fingerprint)
        }
    }

    // MARK: - Sessions

    func refreshAll() {
        for computer in computers {
            if case .authenticationRequired = state(computer.id).phase { continue }
            refresh(computer.id)
        }
    }

    func refresh(_ id: UUID, promptForHostKey: Bool = false) {
        guard let computer = computer(id), refreshTasks[id] == nil,
              endingSession?.computer.id != id, isOnline else { return }
        let token = UUID()
        refreshTokens[id] = token
        refreshTasks[id] = Task { [weak self] in
            guard let self else { return }
            await self.performRefresh(computer, token: token, promptForHostKey: promptForHostKey)
            if self.refreshTokens[id] == token {
                self.refreshTasks[id] = nil
                self.refreshTokens[id] = nil
            }
        }
    }

    /// Refresh a single computer and wait for the result (pull to refresh).
    func refreshAndWait(_ id: UUID) async {
        refresh(id)
        await refreshTasks[id]?.value
    }

    private func performRefresh(_ computer: Computer, token: UUID, promptForHostKey: Bool) async {
        let id = computer.id
        guard !Task.isCancelled, refreshTokens[id] == token else { return }
        var state = states[id] ?? ComputerState()
        if !state.hasLoadedOnce { state.phase = .loading }
        state.isRefreshing = true
        states[id] = state

        let transport = transports[id] ?? SSHTransport(computer: computer)
        transports[id] = transport
        var result = state
        result.isRefreshing = false
        var keepTransport = true
        do {
            let sessions = try await transport.sessions()
            result.sessions = sessions.sorted(by: StatusStyle.order)
            result.phase = .loaded
            result.lastRefresh = Date()
            result.connectedAddress = transport.connectedAddress
        } catch {
            keepTransport = false
            result.connectedAddress = nil
            if Task.isCancelled || error is CancellationError { return }
            result.phase = .failure(error)
        }

        // The computer may have been edited or deleted while we were talking to the old endpoint.
        var current = self.computer(id)
        current?.name = computer.name // A display-only rename does not invalidate an SSH result.
        guard !Task.isCancelled, refreshTokens[id] == token, current == computer else {
            if transports[id] === transport, !keepTransport { dropTransport(id) }
            return
        }
        if !keepTransport { dropTransport(id) }
        states[id] = result
        refreshDiscovery()
        if promptForHostKey, hostKeyPrompt == nil, computer.hostKeyFingerprint == nil,
           case .hostKeyUnknown(let fingerprint) = result.phase {
            hostKeyPrompt = HostKeyPrompt(computer: computer, fingerprint: fingerprint)
        }
    }

    func createSession(on computer: Computer, name: String, directory: String, command: String) async throws -> RemoteSession {
        let id = computer.id
        let transport = transports[id] ?? SSHTransport(computer: computer)
        transports[id] = transport
        do {
            let session = try await transport.createSession(name: name, directory: directory, command: command)
            guard self.computer(id) == computer else { throw CancellationError() }
            refresh(id)
            return session
        } catch {
            if transports[id] === transport { dropTransport(id) }
            if let hostKeyError = error as? HostKeyError, self.computer(id) == computer {
                var state = states[id] ?? ComputerState()
                switch hostKeyError {
                case .unknown(let fingerprint): state.phase = .hostKeyUnknown(fingerprint: fingerprint)
                case .changed(let expected, let received): state.phase = .hostKeyChanged(expected: expected, received: received)
                }
                states[id] = state
            }
            if let authentication = error as? SSHAuthenticationError, self.computer(id) == computer {
                states[id]?.phase = .authenticationRequired(authentication)
            }
            throw error
        }
    }

    func requestEndSession(_ session: RemoteSession, on computer: Computer) {
        guard endingSession == nil, let revision = computerRevisions[computer.id] else { return }
        endSessionPrompt = EndSessionPrompt(computer: computer, session: session, configurationRevision: revision)
    }

    /// Establish the mutation barrier before any suspension. Inventory started
    /// before this point can no longer publish a snapshot containing the target.
    func prepareEndSession(_ prompt: EndSessionPrompt) throws {
        guard endingSession == nil else {
            throw SSHTransportError.message("Another session is already being ended.")
        }
        guard computer(prompt.computer.id) == prompt.computer,
              computerRevisions[prompt.computer.id] == prompt.configurationRevision else {
            throw EndSessionError.changedComputer
        }
        guard isOnline else { throw SSHTransportError.message("You are offline. Nothing was sent.") }
        _ = try TmuxProtocol.ending(prompt.session)
        endSessionPrompt = nil
        endSessionError = nil
        invalidate(prompt.computer.id)
        endingSession = prompt
        updateAttention()
    }

    func confirmEndSession(_ prompt: EndSessionPrompt) {
        endSessionPrompt = nil
        do { try prepareEndSession(prompt) }
        catch {
            endSessionError = "\(prompt.description)\n\n\(error.localizedDescription)"
            return
        }
        endSessionTask = Task { [weak self] in
            guard let self else { return }
            let transport = SSHTransport(computer: prompt.computer)
            let result: Result<Void, Error>
            do {
                try Task.checkCancellation()
                try await transport.endSession(prompt.session)
                try Task.checkCancellation()
                result = .success(())
            } catch {
                result = .failure(error)
            }
            await transport.disconnect()
            self.finishEndSession(prompt, result: result)
        }
    }

    /// Only an acknowledged command can remove a route. A canceled operation's
    /// late reply cannot close a terminal or overwrite the interruption warning.
    func finishEndSession(_ prompt: EndSessionPrompt, result: Result<Void, Error>) {
        guard endingSession?.id == prompt.id else { return }
        endingSession = nil
        endSessionTask = nil
        invalidate(prompt.computer.id)
        switch result {
        case .success:
            states[prompt.computer.id]?.sessions.removeAll { $0.hasSameLifetime(as: prompt.session) }
            path.removeAll(where: prompt.matches)
            if let terminal, prompt.matches(terminal.route) { closeTerminal() }
        case .failure(let error):
            let detail = error is CancellationError
                ? EndSessionError.uncertain("The request was interrupted.").localizedDescription
                : error.localizedDescription
            endSessionError = "\(prompt.description)\n\n\(detail)"
        }
        if isForeground { refresh(prompt.computer.id) }
    }

    private func interruptEndingSession(on id: UUID? = nil, reason: String) {
        guard let prompt = endingSession, id == nil || prompt.computer.id == id else { return }
        endSessionTask?.cancel()
        finishEndSession(prompt, result: .failure(EndSessionError.uncertain(reason)))
    }

    // MARK: - Terminal

    func open(_ session: RemoteSession, on computer: Computer) {
        let route = SessionRoute(computerID: computer.id, session: session)
        if terminal?.route != route {
            terminal?.close()
            terminal = TerminalSessionController(computer: computer, route: route)
        }
        path = [route]
    }

    func terminalController(for route: SessionRoute) -> TerminalSessionController? {
        if let terminal, terminal.route == route { return terminal }
        guard let computer = computer(route.computerID) else { return nil }
        terminal?.close()
        let controller = TerminalSessionController(computer: computer, route: route)
        terminal = controller
        return controller
    }

    func closeTerminal() {
        terminal?.close()
        terminal = nil
    }

    /// Called when the terminal screen is popped; the session may have changed state meanwhile.
    func terminalDismissed(_ route: SessionRoute) {
        guard terminal?.route == route, !path.contains(route) else { return }
        closeTerminal()
        refresh(route.computerID)
    }

    // MARK: - Lifecycle

    func scenePhaseChanged(_ phase: ScenePhase) {
        switch phase {
        case .active:
            guard !isForeground else { return }
            isForeground = true
            nearby.start()
            attentionCards.setActive(true)
            terminal?.resume()
            refreshAll()
            startPolling()
        case .background:
            isForeground = false
            nearby.stop()
            trustedDiscovery.stop()
            attentionCards.setActive(false)
            reportingSetup.stop(reason: "The app went into the background.")
            interruptEndingSession(reason: "The app went into the background before confirmation arrived.")
            stopPolling()
            cancelRefreshes()
            terminal?.suspend()
        case .inactive:
            break
        @unknown default:
            break
        }
    }

    private func networkChanged(online: Bool) {
        guard online != isOnline else { return }
        isOnline = online
        if online, isForeground {
            terminal?.resume()
            refreshAll()
        } else if !online {
            reportingSetup.stop(reason: "The network disconnected.")
            interruptEndingSession(reason: "The network disconnected before confirmation arrived.")
            cancelRefreshes()
            trustedDiscovery.stop()
        }
    }

    private func startPolling() {
        pollTask?.cancel()
        pollTask = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: AppModel.pollInterval)
                guard !Task.isCancelled, let self else { return }
                for computer in self.computers {
                    if self.state(computer.id).phase.canRefreshAutomatically {
                        self.refresh(computer.id)
                    }
                }
            }
        }
    }

    private func stopPolling() {
        pollTask?.cancel()
        pollTask = nil
    }

    /// Stop in-flight inventory work and close idle connections (background or offline).
    private func cancelRefreshes() {
        for id in Array(refreshTasks.keys) {
            invalidate(id)
        }
        for id in Array(transports.keys) {
            dropTransport(id)
        }
        // A restored network must obtain a new inventory before old waiting
        // statuses can count again. Keep the snapshots available in Browse.
        for computer in computers where states[computer.id]?.phase == .loaded {
            states[computer.id]?.phase = .idle
        }
    }

    /// Cancels the running refresh for one computer, makes its late result unapplicable, and drops its connection.
    private func invalidate(_ id: UUID) {
        refreshTasks[id]?.cancel()
        refreshTasks[id] = nil
        refreshTokens[id] = nil
        states[id]?.isRefreshing = false
        dropTransport(id)
    }

    private func dropTransport(_ id: UUID) {
        guard let transport = transports.removeValue(forKey: id) else { return }
        Task { await transport.disconnect() }
    }
}
