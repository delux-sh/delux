import SwiftUI

private enum DashboardMode: String {
    case attention, browse
}

private struct DashboardAttentionReview: Identifiable {
    let request: AttentionReviewRequest
    let source: AttentionCardSource
    var id: String { request.id }
}

private enum DashboardSheet: Identifiable {
    case form(ComputerFormTarget)
    case newSession(Computer)
    case reportingSetup
    case review(DashboardAttentionReview)
    case hostKey(HostKeyPrompt)
    case signIn(SignInPrompt)
    case about

    var id: String {
        switch self {
        case .form(let target): return "form.\(target.id?.uuidString ?? "new")"
        case .newSession(let computer): return "session.\(computer.id)"
        case .reportingSetup: return "reporting"
        case .review(let review): return "review.\(review.id)"
        case .hostKey(let prompt): return "hostKey.\(prompt.id)"
        case .signIn(let prompt): return "signIn.\(prompt.id)"
        case .about: return "about"
        }
    }
}

/// A cross-computer inbox alongside the complete computer inventory.
struct DashboardView: View {
    @Environment(AppModel.self) private var model
    @State private var sheet: DashboardSheet?
    @State private var isDismissingSheet = false
    @State private var setAsideError: String?
    @AppStorage("dashboard.mode.v1") private var mode = DashboardMode.browse
    @State private var attentionOpenError: String?

    var body: some View {
        @Bindable var model = model
        NavigationStack(path: $model.path) {
            content
                .navigationTitle(title)
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .topBarLeading) {
                        Button {
                            sheet = .about
                        } label: {
                            Label("About Delux", systemImage: "info.circle")
                        }
                        .accessibilityIdentifier("dashboard.about")
                    }
                    ToolbarItem(placement: .primaryAction) {
                        Button {
                            sheet = .form(.new)
                        } label: {
                            Label("Add Computer", systemImage: "plus")
                        }
                        .accessibilityIdentifier(AccessibilityID.addComputer)
                        .disabled(model.storageError != nil)
                    }
                }
                .navigationDestination(for: SessionRoute.self) { route in
                    if let controller = model.terminalController(for: route) {
                        TerminalScreen(controller: controller)
                    } else {
                        ContentUnavailableView("Computer removed", systemImage: "desktopcomputer.trianglebadge.exclamationmark")
                    }
                }
        }
        .sheet(item: Binding(
            get: { sheet },
            set: { if $0 == nil { dismissSheet() } else { sheet = $0 } }
        ), onDismiss: {
            isDismissingSheet = false
            presentPendingPrompt()
        }) { target in
            switch target {
            case .form(let form):
                ComputerFormView(target: form)
            case .newSession(let computer):
                NewSessionView(computer: computer)
            case .reportingSetup:
                ReportingSetupView()
            case .review(let review):
                reviewSheet(review)
            case .hostKey(let prompt):
                HostKeyPromptView(prompt: prompt)
            case .signIn(let prompt):
                SignInView(prompt: prompt) { computer in
                    sheet = .form(prompt.configurationRevision == nil ? .discovered(computer) : .edit(prompt.computer))
                    model.cancelSignIn(prompt)
                }
            case .about:
                AboutView()
            }
        }
        .onChange(of: model.hostKeyPrompt?.id) { _, _ in
            if case .hostKey(let prompt) = sheet, model.hostKeyPrompt?.id != prompt.id {
                dismissSheet()
            }
            presentPendingPrompt()
        }
        .onChange(of: model.signInPrompt?.id) { _, _ in
            if case .signIn(let prompt) = sheet, model.signInPrompt?.id != prompt.id {
                dismissSheet()
            }
            presentPendingPrompt()
        }
        .onChange(of: model.browseRequest) { _, _ in mode = .browse }
        .onAppear { presentPendingPrompt() }
        .alert("Session changed", isPresented: Binding(
            get: { attentionOpenError != nil },
            set: { if !$0 { attentionOpenError = nil } }
        )) {
            Button("OK", role: .cancel) { attentionOpenError = nil }
        } message: {
            Text(attentionOpenError ?? "")
        }
        .alert("End Session?", isPresented: Binding(
            get: { model.endSessionPrompt != nil },
            set: { if !$0 { model.endSessionPrompt = nil } }
        ), presenting: model.endSessionPrompt) { prompt in
            Button("Cancel", role: .cancel) {
                model.endSessionPrompt = nil
            }
            .keyboardShortcut(.defaultAction)
            .accessibilityIdentifier(AccessibilityID.endSessionCancel)
            Button("End Session", role: .destructive) {
                model.confirmEndSession(prompt)
            }
            .accessibilityIdentifier(AccessibilityID.endSessionConfirm)
        } message: { prompt in
            Text(prompt.warning)
        }
        .alert("Session End Not Confirmed", isPresented: Binding(
            get: { model.endSessionError != nil },
            set: { if !$0 { model.endSessionError = nil } }
        )) {
            Button("OK", role: .cancel) { model.endSessionError = nil }
        } message: {
            Text(model.endSessionError ?? "")
                .accessibilityIdentifier(AccessibilityID.endSessionError)
        }
        .safeAreaInset(edge: .bottom) {
            if let prompt = model.endingSession {
                HStack {
                    ProgressView()
                    Text("Ending \(prompt.description)…")
                        .font(.footnote)
                }
                .padding()
                .frame(maxWidth: .infinity)
                .background(.regularMaterial)
                .accessibilityIdentifier(AccessibilityID.endSessionProgress)
            }
        }
    }

    private var title: String { "Delux" }

    private func dismissSheet() {
        guard let current = sheet else { return }
        isDismissingSheet = true
        sheet = nil
        switch current {
        case .signIn(let prompt):
            model.cancelSignIn(prompt)
        case .hostKey(let prompt):
            if model.hostKeyPrompt?.id == prompt.id { model.hostKeyPrompt = nil }
        default:
            break
        }
    }

    private func presentPendingPrompt() {
        guard sheet == nil, !isDismissingSheet else { return }
        if let prompt = model.hostKeyPrompt {
            sheet = .hostKey(prompt)
        } else if let prompt = model.signInPrompt {
            sheet = .signIn(prompt)
        }
    }

    @ViewBuilder
    private var content: some View {
        if let storageError = model.storageError {
            ContentUnavailableView {
                Label("Saved computers unreadable", systemImage: "externaldrive.badge.exclamationmark")
            } description: {
                Text(storageError.localizedDescription)
                    .accessibilityIdentifier(AccessibilityID.storageError)
            } actions: {
                Button("Set File Aside and Start Over") {
                    do {
                        try model.setAsideUnreadableStorage()
                    } catch {
                        setAsideError = error.localizedDescription
                    }
                }
                .buttonStyle(.bordered)
                .accessibilityIdentifier(AccessibilityID.storageSetAside)
                if let setAsideError {
                    Text(setAsideError)
                        .font(.caption)
                        .foregroundStyle(.red)
                }
            }
            .accessibilityIdentifier(AccessibilityID.dashboard)
        } else if mode == .attention {
            attentionFeed
                .accessibilityIdentifier(AccessibilityID.dashboard)
        } else {
            List {
                Section {
                    modePicker
                        .listRowBackground(Color.clear)
                }
                if !model.isOnline {
                    Section {
                        Label("Offline — sessions will refresh when the network returns.", systemImage: "wifi.slash")
                            .foregroundStyle(.secondary)
                            .accessibilityIdentifier(AccessibilityID.offlineBanner)
                    }
                }
                ForEach(model.computers) { computer in
                    ComputerSection(
                        computer: computer,
                        state: model.state(computer.id),
                        isOnline: model.isOnline,
                        onEdit: { sheet = .form(.edit(computer)) },
                        onNewSession: { sheet = .newSession(computer) }
                    )
                }
                nearbySection
            }
            .listStyle(.insetGrouped)
            .refreshable { await refreshDashboard() }
            .accessibilityIdentifier(AccessibilityID.dashboard)
        }
    }

    private var nearbySection: some View {
        Section {
            if let error = model.nearby.error {
                Text(error).foregroundStyle(.secondary)
            } else if model.nearbyCandidates.isEmpty {
                Text("No new computers found nearby yet.")
                    .foregroundStyle(.secondary)
            }
            if model.trustedDiscovery.isSearching {
                Label("Checking Tailscale computers…", systemImage: "network")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            if let error = model.trustedDiscovery.error {
                Text(error).font(.caption).foregroundStyle(.secondary)
            }
            ForEach(model.nearbyCandidates) { candidate in
                Button {
                    model.requestSignIn(for: candidate)
                } label: {
                    HStack {
                        Image(systemName: "desktopcomputer")
                        VStack(alignment: .leading) {
                            Text(candidate.name)
                            Text("\(candidate.address.hostname):\(String(candidate.address.port))")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                            if let source = candidate.sourceName {
                                Text("Tailscale via \(source)")
                                    .font(.caption2)
                                    .foregroundStyle(.secondary)
                            }
                        }
                        Spacer()
                        Text("Connect").font(.subheadline)
                    }
                }
                .accessibilityIdentifier(AccessibilityID.browseNearbyComputer(candidate.id))
            }
            Button("Enter an Address Manually") { sheet = .form(.new) }
                .accessibilityIdentifier(AccessibilityID.emptyDashboard)
        } header: {
            Text("Nearby computers")
        } footer: {
            if model.nearbyCandidates.isEmpty {
                Text("On a Mac, turn on Remote Login in System Settings → General → Sharing. Use the same Wi-Fi and allow Delux's Local Network access in iPhone Settings. After a saved computer running Tailscale connects, its online peers appear here too. For other networks, enter the address manually.")
            } else {
                Text("Choose a computer to sign in. You will verify its host key fingerprint before Delux sends credentials. Tailscale addresses require Tailscale on this iPhone.")
            }
        }
    }

    private var modePicker: some View {
        Picker("Dashboard view", selection: $mode) {
            Text("Attention · \(model.waitingCount)").tag(DashboardMode.attention)
                .accessibilityIdentifier(AccessibilityID.attentionMode)
            Text("Browse").tag(DashboardMode.browse)
                .accessibilityIdentifier(AccessibilityID.browseMode)
        }
        .pickerStyle(.segmented)
        .accessibilityIdentifier(AccessibilityID.dashboardMode)
    }

    private var cardsAvailability: AttentionCardsAvailability {
        if !model.isOnline { return .offline }
        if model.attentionCards.isLoading || model.attention.coverage.contains(where: { $0.availability == .checking }) {
            return .loading
        }
        if !model.attention.coverage.contains(where: { $0.availability == .checked }) {
            return .unavailable("No computers could be checked. Browse computers to reconnect.")
        }
        return .ready
    }

    private var attentionFeed: some View {
        AttentionCardsView(
            active: model.attentionCards.activeCards,
            later: model.attentionCards.laterCards,
            availability: cardsAvailability,
            onOpen: { card in
                if let source = model.attentionCards.source(card.id) { openAttention(source) }
            },
            onSnooze: { model.attentionCards.snooze($0) },
            onRestore: { model.attentionCards.restore($0) },
            onReview: { card, choice in
                guard let source = model.attentionCards.source(card.id) else { return }
                sheet = .review(DashboardAttentionReview(request: AttentionReviewRequest(card: card, choiceID: choice), source: source))
            },
            onVisible: { model.attentionCards.loadPreview($0) },
            onHidden: { model.attentionCards.hidePreview($0) },
            onRefresh: { await refreshDashboard() }
        ) {
            modePicker
            coverageHeader
        }
    }

    private var coverageHeader: some View {
        DisclosureGroup {
            VStack(alignment: .leading, spacing: Spacing.md) {
                ForEach(model.attention.coverage) { coverage in
                    VStack(alignment: .leading, spacing: Spacing.xs) {
                        Text(coverage.computer.name).fontWeight(.semibold)
                        Text(coverageDetail(coverage)).foregroundStyle(.secondary)
                        if coverage.availability == .checked {
                            ForEach(model.state(coverage.id).sessions, id: \.lifetime) { session in
                                if session.status == nil {
                                    let connection = model.attentionCards.reporterConnection(for: session, on: coverage.id)
                                    Button {
                                        model.open(session, on: coverage.computer)
                                    } label: {
                                        HStack {
                                            Text(session.name)
                                            Spacer()
                                            Text(connection?.label ?? "Unverified").foregroundStyle(.secondary)
                                            Image(systemName: "arrow.up.right")
                                        }
                                        .frame(minHeight: 44)
                                        .contentShape(Rectangle())
                                    }
                                    .accessibilityLabel("\(session.name), \(connection?.label ?? "no status or verified reporter"). Open session.")
                                    .accessibilityIdentifier(AccessibilityID.attentionCoverage + ".session." + coverage.id.uuidString + "." + session.id)
                                }
                            }
                            if let detail = model.attentionCards.details[coverage.id], !detail.isEmpty {
                                Text(interactionCoverageDetail(detail))
                                    .foregroundStyle(.secondary)
                                    .textSelection(.enabled)
                            }
                        } else if coverage.availability == .unavailable {
                            Button("Reconnect in Browse") { mode = .browse }
                        }
                    }
                    .accessibilityIdentifier(AccessibilityID.attentionCoverage + "." + coverage.id.uuidString)
                }
                if unverifiedCount > 0 {
                    Text("Unverified means neither an agent status nor a live reporter was observed. It does not prove a reporter is missing; shells may not need one. Inspect reporting setup before installing or restarting.")
                        .foregroundStyle(.secondary)
                }
                Button("Set up reporting") { sheet = .reportingSetup }
                    .accessibilityIdentifier(AccessibilityID.reportingSetup)
                Button("Browse all computers and sessions") { mode = .browse }
                    .accessibilityIdentifier(AccessibilityID.attentionCoverage + ".browse")
            }
            .padding(.top, Spacing.sm)
        } label: {
            Text("Coverage · \(model.attention.coverage.reduce(0) { $0 + ($1.availability == .checked ? 1 : 0) })/\(model.computers.count) checked · \(unverifiedCount) unverified")
                .foregroundStyle(.secondary)
                .accessibilityIdentifier(AccessibilityID.attentionCoverage + ".details")
        }
        .font(.caption)
        .padding(.horizontal, Spacing.xs)
    }

    private func reviewSheet(_ review: DashboardAttentionReview) -> some View {
        AttentionReviewSheet(
            request: review.request,
            staleReason: model.attentionCards.staleReason(for: review.request.card.id),
            send: { answer in try await sendAttention(answer, review: review) },
            onOpenSession: { openAttention(review.source) }
        ) { answer in
            if let html = review.source.interaction?.formHTML {
                AttentionFormEditor(html: html, requestKey: review.request.card.id, answer: answer)
                    .frame(height: 360)
            }
        }
    }

    private func sendAttention(_ answer: AttentionReviewAnswer, review: DashboardAttentionReview) async throws -> AttentionReviewDelivery {
        let receipt: AttentionReceipt
        do {
            switch answer {
            case .text(let text):
                receipt = try await model.attentionCards.send(review.request.card.id, text: text)
            case .choice(let choice):
                receipt = try await model.attentionCards.send(review.request.card.id, choiceID: choice.id)
            case .form(let form):
                receipt = try await model.attentionCards.send(review.request.card.id, formJSON: form.formJSON)
            }
        } catch AttentionSendError.uncertain(let detail) {
            return .uncertain(detail)
        }
        switch receipt.status {
        case "accepted":
            model.refresh(review.source.computer.id)
            return .delivered
        case "uncertain": return .uncertain(receipt.detail)
        default: throw AttentionSendError.notSent(receipt.detail)
        }
    }

    private func openAttention(_ source: AttentionCardSource) {
        guard var computer = model.computer(source.computer.id) else {
            attentionOpenError = "This computer was removed. No session was opened."
            return
        }
        computer.name = source.computer.name
        guard computer == source.computer,
              model.state(computer.id).sessions.contains(where: { $0.hasSameLifetime(as: source.session) }) else {
            attentionOpenError = "The computer or session changed. Refresh and open its current entry in Browse."
            return
        }
        model.open(source.session, on: computer)
    }

    private func refreshDashboard() async {
        await withTaskGroup(of: Void.self) { group in
            for computer in model.computers {
                group.addTask { await model.refreshAndWait(computer.id) }
            }
        }
        model.refreshDiscovery(force: true)
        await model.attentionCards.refreshAll()
    }

    private var unverifiedCount: Int {
        model.attention.coverage.reduce(0) {
            $0 + ($1.availability == .checked ? model.attentionCards.unverifiedCount(on: $1.id) : 0)
        }
    }

    private func coverageDetail(_ coverage: ComputerCoverage) -> String {
        switch coverage.availability {
        case .checking: return "Checking computer; coverage is not current yet."
        case .unavailable: return "Computer unavailable; current session status and interactive replies could not be checked."
        case .checked:
            if model.state(coverage.id).sessions.isEmpty { return "No tmux sessions." }
            let unverified = model.attentionCards.unverifiedCount(on: coverage.id)
            return unverified == 0
                ? "All sessions have an agent status or a live reporter. Interactive replies are a separate capability."
                : "\(unverified) sessions still need a reporting check."
        }
    }

    private func interactionCoverageDetail(_ detail: String) -> String {
        detail
            .replacingOccurrences(
                of: "No private attention endpoint directory is available.",
                with: "Interactive replies unavailable: no agent has published an interaction connection. This does not establish whether a status reporter is installed. Check reporting setup; open sessions to answer in the meantime.")
            .replacingOccurrences(
                of: "No private attention endpoints are published. Install the adapter and use a host with native attention support.",
                with: "Interactive replies unavailable: no agent has published an interaction connection. Check reporting setup and agent API support; a reporter update alone may not enable replies.")
            .replacingOccurrences(
                of: "This host does not expose the native attention APIs and current session identity.",
                with: "Interactive replies unsupported by this agent's APIs. Status reporting can still work. Open the session to answer; updating only the reporter cannot add these APIs.")
    }
}

enum ComputerFormTarget: Identifiable {
    case new
    case discovered(Computer)
    case edit(Computer)

    var id: UUID? {
        switch self {
        case .new: return nil
        case .discovered(let computer): return computer.id
        case .edit(let computer): return computer.id
        }
    }
}


private struct ComputerSection: View {
    @Environment(AppModel.self) private var model
    let computer: Computer
    let state: ComputerState
    let isOnline: Bool
    let onEdit: () -> Void
    let onNewSession: () -> Void

    var body: some View {
        Section {
            rows
        } header: {
            header
                .accessibilityIdentifier(AccessibilityID.computerSection(computer.id))
        }
    }

    private var header: some View {
        HStack(alignment: .firstTextBaseline, spacing: Spacing.sm) {
            VStack(alignment: .leading, spacing: Spacing.xs) {
                Text(computer.name)
                    .font(.headline)
                    .textCase(nil)
                    .foregroundStyle(.primary)
                let address = state.connectedAddress ?? SSHAddress(hostname: computer.hostname, port: computer.port)
                Text("\(computer.username)@\(address.hostname):\(String(address.port))\(address == computer.lanAddress ? " · LAN" : "")")
                    .font(.caption.monospaced())
                    .textCase(nil)
                    .foregroundStyle(.secondary)
            }
            Spacer()
            statusCaption
            Menu {
                Button("New Session", systemImage: "plus.rectangle.on.rectangle", action: onNewSession)
                    .accessibilityIdentifier(AccessibilityID.computerNewSession(computer.id))
                Button("Refresh", systemImage: "arrow.clockwise") { model.connect(computer.id) }
                    .accessibilityIdentifier(AccessibilityID.computerRefresh(computer.id))
                Button("Edit Computer", systemImage: "pencil", action: onEdit)
                    .accessibilityIdentifier(AccessibilityID.computerEdit(computer.id))
            } label: {
                Image(systemName: "ellipsis.circle")
                    .font(.body)
                    .accessibilityLabel("\(computer.name) actions")
            }
            .accessibilityIdentifier(AccessibilityID.computerSection(computer.id) + ".menu")
        }
        .padding(.bottom, Spacing.xs)
    }

    @ViewBuilder
    private var statusCaption: some View {
        if state.isRefreshing, state.hasLoadedOnce {
            ProgressView()
                .controlSize(.mini)
                .accessibilityLabel("Refreshing")
        } else if let date = state.lastRefresh, case .loaded = state.phase {
            Text(date, style: .relative)
                .font(.caption2)
                .textCase(nil)
                .accessibilityLabel("Updated \(date.formatted(.relative(presentation: .named))) ago")
        }
    }

    @ViewBuilder
    private var rows: some View {
        if !isOnline {
            StatusRow(symbol: "wifi.slash", title: "Offline", detail: "Waiting for a fresh inventory.", tint: .secondary)
                .accessibilityIdentifier(AccessibilityID.computerStatus(computer.id))
            staleSessions
        } else {
        switch state.phase {
        case .idle, .loading:
            StatusRow(symbol: nil, title: "Connecting…", detail: nil, tint: .secondary, progress: true)
                .accessibilityIdentifier(AccessibilityID.computerStatus(computer.id))
            staleSessions
        case .loaded:
            if state.sessions.isEmpty {
                VStack(alignment: .leading, spacing: Spacing.sm) {
                    Text("No tmux sessions")
                        .foregroundStyle(.secondary)
                    Button("New Session", action: onNewSession)
                        .buttonStyle(.bordered)
                        .accessibilityIdentifier(AccessibilityID.computerNewSession(computer.id) + ".empty")
                }
                .padding(.vertical, Spacing.xs)
                .accessibilityIdentifier(AccessibilityID.computerStatus(computer.id))
            } else {
                sessionRows
            }
        case .failed(let message):
            StatusRow(symbol: "exclamationmark.triangle", title: "Could not load sessions", detail: message, tint: .red) {
                Button("Retry") { model.connect(computer.id) }
                    .buttonStyle(.bordered)
                    .accessibilityIdentifier(AccessibilityID.computerRefresh(computer.id) + ".retry")
            }
            .accessibilityIdentifier(AccessibilityID.computerStatus(computer.id))
            staleSessions
        case .authenticationRequired(let error):
            StatusRow(symbol: "person.crop.circle.badge.exclamationmark", title: "Sign in required",
                      detail: error.localizedDescription, tint: .orange) {
                if error.canSignInWithPassword {
                    Button("Sign In") { model.requestSignIn(for: computer, after: error) }
                        .buttonStyle(.borderedProminent)
                        .accessibilityIdentifier(AccessibilityID.computerSignIn(computer.id))
                } else {
                    Button("Edit Computer", action: onEdit)
                        .buttonStyle(.bordered)
                }
                if computer.authentication == .key {
                    Button("Retry Saved Key") { model.connect(computer.id) }
                        .buttonStyle(.bordered)
                }
            }
            .accessibilityIdentifier(AccessibilityID.computerStatus(computer.id))
            staleSessions
        case .hostKeyUnknown:
            StatusRow(symbol: "key", title: "Host key not verified", detail: "Confirm this computer's SSH fingerprint before Delux signs in.", tint: .orange) {
                Button("Verify…") { model.presentHostKeyPrompt(for: computer) }
                    .buttonStyle(.borderedProminent)
                    .accessibilityIdentifier(AccessibilityID.computerVerifyHostKey(computer.id))
            }
            .accessibilityIdentifier(AccessibilityID.computerStatus(computer.id))
        case .hostKeyChanged(let expected, let received):
            StatusRow(
                symbol: "lock.slash",
                title: "Host key changed — connection blocked",
                detail: "The key this computer presented is not the one you trusted. Someone may be intercepting the connection. If the server was reinstalled, forget the stored key in Edit Computer and verify the new fingerprint out of band.\nTrusted: \(expected)\nReceived: \(received)",
                tint: .red
            ) {
                Button("Edit Computer", action: onEdit)
                    .buttonStyle(.bordered)
            }
            .accessibilityIdentifier(AccessibilityID.computerStatus(computer.id))
        }
        }
    }

    @ViewBuilder
    private var staleSessions: some View {
        if !state.sessions.isEmpty, let date = state.lastRefresh {
            Text("Showing sessions from \(date.formatted(date: .omitted, time: .shortened))")
                .font(.caption)
                .foregroundStyle(.secondary)
            sessionRows
        }
    }

    private var sessionRows: some View {
        ForEach(state.sessions, id: \.lifetime) { session in
            Button {
                model.open(session, on: computer)
            } label: {
                SessionRow(session: session, isCurrent: isOnline && state.phase == .loaded,
                           reporterConnection: model.attentionCards.reporterConnection(for: session, on: computer.id))
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier(AccessibilityID.sessionRow(computer: computer.id, session: session.id) + ".\(session.serverPID).\(session.serverStarted).\(session.created)")
            .contextMenu {
                Button(role: .destructive) {
                    model.requestEndSession(session, on: computer)
                } label: {
                    Label("End Session…", systemImage: "stop.circle")
                }
                .disabled(!model.isOnline || model.endingSession != nil)
                .accessibilityIdentifier(AccessibilityID.sessionEnd(computer: computer.id, session: session.id))
            }
        }
    }
}

private struct SessionRow: View {
    let session: RemoteSession
    var isCurrent = true
    var reporterConnection: ReporterConnection?

    var body: some View {
        HStack(spacing: Spacing.md) {
            Image(systemName: StatusStyle.symbol(session.status))
                .font(.caption.weight(.bold))
                .foregroundStyle(isCurrent ? StatusStyle.color(session.status) : .secondary)
                .frame(width: 16)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: Spacing.xs) {
                Text(session.name)
                    .font(.body.monospaced())
                    .fontWeight(isCurrent && session.status == .waiting ? .semibold : .regular)
                    .lineLimit(1)
                Text(detail)
                    .font(.caption)
                    .foregroundStyle(isCurrent && session.status == .waiting ? StatusStyle.color(.waiting) : .secondary)
            }
            Spacer(minLength: 0)
            Image(systemName: "chevron.right")
                .font(.caption.weight(.semibold))
                .foregroundStyle(.tertiary)
                .accessibilityHidden(true)
        }
        .contentShape(Rectangle())
        .padding(.vertical, Spacing.xs)
        .accessibilityElement(children: .combine)
        .accessibilityLabel("\(session.name), \(detail)")
    }

    private var detail: String {
        let windows = session.windows == 1 ? "1 window" : "\(session.windows) windows"
        let status = session.status == nil ? (reporterConnection?.label ?? "reporting unverified") : StatusStyle.label(session.status)
        return "\(isCurrent ? status : "Last snapshot: " + status) · \(windows)"
    }
}

/// One row describing a computer's connection state, with an optional action.
private struct StatusRow<Action: View>: View {
    let symbol: String?
    let title: String
    let detail: String?
    let tint: Color
    var progress = false
    @ViewBuilder let action: () -> Action

    init(symbol: String?, title: String, detail: String?, tint: Color, progress: Bool = false,
         @ViewBuilder action: @escaping () -> Action) {
        self.symbol = symbol
        self.title = title
        self.detail = detail
        self.tint = tint
        self.progress = progress
        self.action = action
    }

    var body: some View {
        HStack(alignment: .top, spacing: Spacing.md) {
            if progress {
                ProgressView()
                    .controlSize(.small)
                    .frame(width: 16)
            } else if let symbol {
                Image(systemName: symbol)
                    .foregroundStyle(tint)
                    .frame(width: 16)
                    .accessibilityHidden(true)
            }
            VStack(alignment: .leading, spacing: Spacing.sm) {
                Text(title)
                    .foregroundStyle(tint == .secondary ? .secondary : .primary)
                if let detail {
                    Text(detail)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .textSelection(.enabled)
                }
                action()
            }
        }
        .padding(.vertical, Spacing.xs)
    }
}

extension StatusRow where Action == EmptyView {
    init(symbol: String?, title: String, detail: String?, tint: Color, progress: Bool = false) {
        self.init(symbol: symbol, title: title, detail: detail, tint: tint, progress: progress) { EmptyView() }
    }
}
