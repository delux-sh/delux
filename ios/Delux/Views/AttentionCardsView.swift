import SwiftUI

// MARK: - Presentation model

/// One session that may need the user, shaped for display. Every string arrives
/// from an untrusted remote and is only ever rendered as text.
struct AttentionCardItem: Identifiable, Hashable {
    enum Kind: Hashable {
        /// OMP drafted a reply; the session is not blocked until the user picks it up.
        case suggestion
        /// The agent asked something and is blocked on the answer.
        case question
        /// The agent asked permission to continue.
        case approval
        /// The session reports waiting without a parsed prompt.
        case waiting
        case error

        var label: String {
            switch self {
            case .suggestion: return "Suggested reply"
            case .question: return "Question"
            case .approval: return "Approval"
            case .waiting: return "Waiting"
            case .error: return "Error"
            }
        }

        var symbol: String {
            switch self {
            case .suggestion: return "text.bubble"
            case .question: return "questionmark.bubble"
            case .approval: return "hand.raised"
            case .waiting: return StatusStyle.symbol(.waiting)
            case .error: return StatusStyle.symbol(.error)
            }
        }

        var tint: Color {
            switch self {
            case .suggestion: return .accentColor
            case .question, .approval, .waiting: return StatusStyle.color(.waiting)
            case .error: return StatusStyle.color(.error)
            }
        }

        /// Blocking kinds are listed under “Needs answer”; suggestions sort below them.
        var blocksSession: Bool {
            switch self {
            case .question, .approval, .waiting: return true
            case .suggestion, .error: return false
            }
        }
    }

    /// An explicit choice the session offered. `value` is exactly what sending it transmits.
    struct Option: Identifiable, Hashable {
        let id: String
        var label: String
        var detail: String?
        var value: String

        init(id: String, label: String, detail: String? = nil, value: String? = nil) {
            self.id = id
            self.label = label
            self.detail = detail
            self.value = value ?? label
        }
    }

    let id: String
    var sessionName: String
    var computerName: String
    var kind: Kind
    var title: String
    /// The prompt or question text as captured, if any.
    var context: String?
    /// Recent pane text; shown monospaced and scrollable, never interpreted.
    var terminalPreview: String?
    /// When the card's data was last captured; rendered as a live relative time.
    var updatedAt: Date?
    /// Extra status such as “capture failed” or “reported by hook”.
    var statusDetail: String?
    var suggestedReply: String?
    var options: [Option] = []
    /// The one option a left swipe opens for review. Must name an entry of `options`.
    var alternativeOptionID: String?
    /// Whether a typed reply is a valid answer in addition to `options`.
    var acceptsFreeText = true
    /// The session offers a structured form; the parent supplies its editor to the review sheet.
    var hasForm = false
    /// False when the backend cannot deliver answers to this session; cards then only open it.
    var canRespond: Bool

    var alternative: Option? {
        guard let alternativeOptionID else { return nil }
        return options.first { $0.id == alternativeOptionID }
    }

    /// The right-swipe action's label; mirrors `hasReview`.
    var primaryActionLabel: String {
        guard canRespond else { return "Open Session" }
        if suggestedReply != nil { return "Review Reply" }
        if hasForm || !options.isEmpty { return "Answer" }
        if acceptsFreeText { return "Reply" }
        return "Open Session"
    }

    /// True when a right swipe opens review; otherwise it opens the session.
    var hasReview: Bool {
        canRespond && (suggestedReply != nil || !options.isEmpty || hasForm || acceptsFreeText)
    }

    var target: String { "\(sessionName) · \(computerName)" }
}

/// What the attention feed knows about its own data source.
enum AttentionCardsAvailability: Equatable {
    case loading
    case ready
    /// Network is gone; any cards shown are the last known state.
    case offline
    /// The backend could not be read; cards shown are the last known state.
    case unavailable(String)
}

// MARK: - Feed

/// Inbox of attention cards: blocking prompts first, then errors, then OMP
/// suggestions, then cards the user set aside for later.
///
/// Each card is a swipe surface: swipe right → `onReview(card, nil)` (or `onOpen`
/// when the card has no review), swipe left → `onReview(card, alternative.id)`
/// only when the card names an alternative, swipe up → `onSnooze`. Every gesture
/// has a visible button twin. The inline output is static text, so nothing inside
/// a card scrolls; the full capture opens in its own sheet.
struct AttentionCardsView<Header: View>: View {
    let active: [AttentionCardItem]
    let later: [AttentionCardItem]
    let availability: AttentionCardsAvailability
    let onOpen: (AttentionCardItem) -> Void
    let onSnooze: (AttentionCardItem) -> Void
    let onRestore: (AttentionCardItem) -> Void
    /// `choiceID` nil means the suggested reply or the full question; otherwise an `Option.id`.
    let onReview: (AttentionCardItem, _ choiceID: String?) -> Void
    /// Fires when a card scrolls into the lazy stack, so the parent can fetch that
    /// card's terminal context on demand instead of capturing every session.
    var onVisible: ((AttentionCardItem) -> Void)?
    /// Paired with `onVisible`; fires when the card leaves the lazy stack.
    var onHidden: ((AttentionCardItem) -> Void)?
    var onRefresh: (() async -> Void)?
    @ViewBuilder let header: () -> Header

    init(active: [AttentionCardItem],
         later: [AttentionCardItem],
         availability: AttentionCardsAvailability,
         onOpen: @escaping (AttentionCardItem) -> Void,
         onSnooze: @escaping (AttentionCardItem) -> Void,
         onRestore: @escaping (AttentionCardItem) -> Void,
         onReview: @escaping (AttentionCardItem, _ choiceID: String?) -> Void,
         onVisible: ((AttentionCardItem) -> Void)? = nil,
         onHidden: ((AttentionCardItem) -> Void)? = nil,
         onRefresh: (() async -> Void)? = nil,
         @ViewBuilder header: @escaping () -> Header) {
        self.active = active
        self.later = later
        self.availability = availability
        self.onOpen = onOpen
        self.onSnooze = onSnooze
        self.onRestore = onRestore
        self.onReview = onReview
        self.onVisible = onVisible
        self.onHidden = onHidden
        self.onRefresh = onRefresh
        self.header = header
    }

    @State private var laterExpanded = false

    private var needsAnswer: [AttentionCardItem] { active.filter { $0.kind.blocksSession } }
    private var errors: [AttentionCardItem] { active.filter { $0.kind == .error } }
    private var suggestions: [AttentionCardItem] { active.filter { $0.kind == .suggestion } }

    var body: some View {
        let scroll = ScrollView {
            LazyVStack(alignment: .leading, spacing: Spacing.lg) {
                header()
                banner
                if active.isEmpty && later.isEmpty {
                    emptyState
                } else {
                    sections
                }
            }
            .padding(.horizontal, Spacing.lg)
            .padding(.vertical, Spacing.md)
        }
        .background(Color(.systemGroupedBackground))
        .accessibilityIdentifier(AccessibilityID.attentionCards)

        if let onRefresh {
            scroll.refreshable { await onRefresh() }
        } else {
            scroll
        }
    }

    @ViewBuilder
    private var banner: some View {
        switch availability {
        case .ready, .loading:
            EmptyView()
        case .offline:
            Label("Offline — showing the last known state.", systemImage: "wifi.slash")
                .font(.footnote)
                .foregroundStyle(.secondary)
                .accessibilityIdentifier(AccessibilityID.cardsOffline)
        case .unavailable(let message):
            Label {
                Text(message)
            } icon: {
                Image(systemName: "exclamationmark.triangle")
            }
            .font(.footnote)
            .foregroundStyle(.secondary)
            .accessibilityIdentifier(AccessibilityID.cardsUnavailable)
        }
    }

    @ViewBuilder
    private var emptyState: some View {
        switch availability {
        case .loading:
            ContentUnavailableView {
                Label {
                    Text("Checking sessions")
                } icon: {
                    ProgressView()
                }
            } description: {
                Text("Reading the status of every computer you added.")
            }
            .accessibilityIdentifier(AccessibilityID.cardsLoading)
        case .offline:
            ContentUnavailableView("Offline", systemImage: "wifi.slash",
                                   description: Text("Cards return when the network does. Nothing was known to need you before the connection dropped."))
                .accessibilityIdentifier(AccessibilityID.cardsEmpty)
        case .unavailable(let message):
            ContentUnavailableView {
                Label("Sessions unavailable", systemImage: "exclamationmark.triangle")
            } description: {
                Text(message)
            } actions: {
                if let onRefresh {
                    Button("Check Again") { Task { await onRefresh() } }
                        .buttonStyle(.bordered)
                }
            }
            .accessibilityIdentifier(AccessibilityID.cardsUnavailable)
        case .ready:
            ContentUnavailableView("No reported requests", systemImage: "checkmark.circle",
                                   description: Text("Questions, approvals and suggested replies appear here. Check coverage for sessions that cannot report; pull down to refresh."))
                .accessibilityIdentifier(AccessibilityID.cardsEmpty)
        }
    }

    @ViewBuilder
    private var sections: some View {
        cardSection(title: "Needs answer", count: needsAnswer.count,
                    emptyText: "No reported sessions need an answer.",
                    identifier: AccessibilityID.cardsNeedsAnswer, cards: needsAnswer)
        if !errors.isEmpty {
            cardSection(title: "Errors", count: errors.count, emptyText: nil,
                        identifier: AccessibilityID.cardsErrors, cards: errors)
        }
        if !suggestions.isEmpty {
            cardSection(title: "Suggested replies", count: suggestions.count, emptyText: nil,
                        identifier: AccessibilityID.cardsSuggestions, cards: suggestions)
        }
        if !later.isEmpty {
            laterSection
        }
    }

    @ViewBuilder
    private func cardSection(title: String, count: Int, emptyText: String?, identifier: String,
                             cards: [AttentionCardItem]) -> some View {
        sectionHeader("\(title) · \(count)", identifier: identifier)
        if cards.isEmpty, let emptyText {
            Text(emptyText)
                .font(.subheadline)
                .foregroundStyle(.secondary)
                .padding(.horizontal, Spacing.xs)
        }
        ForEach(cards) { card in
            AttentionCard(card: card,
                          onOpen: { onOpen(card) },
                          onSnooze: { onSnooze(card) },
                          onReview: { onReview(card, $0) })
                .transition(.asymmetric(insertion: .opacity, removal: .move(edge: .top).combined(with: .opacity)))
                .onAppear { onVisible?(card) }
                .onDisappear { onHidden?(card) }
        }
    }

    private var laterSection: some View {
        VStack(alignment: .leading, spacing: Spacing.sm) {
            Button {
                withAnimation(.easeOut(duration: 0.2)) { laterExpanded.toggle() }
            } label: {
                HStack {
                    sectionHeader("Later · \(later.count)", identifier: AccessibilityID.cardsLater)
                    Spacer()
                    Image(systemName: "chevron.right")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.tertiary)
                        .rotationEffect(.degrees(laterExpanded ? 90 : 0))
                        .accessibilityHidden(true)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityAddTraits(laterExpanded ? [.isSelected] : [])
            .accessibilityHint(laterExpanded ? "Hides cards set aside for later" : "Shows cards set aside for later")

            if laterExpanded {
                VStack(spacing: 0) {
                    ForEach(later) { card in
                        LaterRow(card: card, onOpen: { onOpen(card) }, onRestore: { onRestore(card) })
                        if card.id != later.last?.id {
                            Divider().padding(.leading, Spacing.lg)
                        }
                    }
                }
                .background(Color(.secondarySystemGroupedBackground),
                            in: RoundedRectangle(cornerRadius: Radius.md, style: .continuous))
            }
        }
    }

    private func sectionHeader(_ text: String, identifier: String) -> some View {
        Text(text)
            .font(.subheadline)
            .foregroundStyle(.secondary)
            .padding(.horizontal, Spacing.xs)
            .accessibilityAddTraits(.isHeader)
            .accessibilityIdentifier(identifier)
    }
}

extension AttentionCardsView where Header == EmptyView {
    init(active: [AttentionCardItem],
         later: [AttentionCardItem],
         availability: AttentionCardsAvailability,
         onOpen: @escaping (AttentionCardItem) -> Void,
         onSnooze: @escaping (AttentionCardItem) -> Void,
         onRestore: @escaping (AttentionCardItem) -> Void,
         onReview: @escaping (AttentionCardItem, _ choiceID: String?) -> Void,
         onVisible: ((AttentionCardItem) -> Void)? = nil,
         onHidden: ((AttentionCardItem) -> Void)? = nil,
         onRefresh: (() async -> Void)? = nil) {
        self.init(active: active, later: later, availability: availability, onOpen: onOpen,
                  onSnooze: onSnooze, onRestore: onRestore, onReview: onReview,
                  onVisible: onVisible, onHidden: onHidden, onRefresh: onRefresh) {
            EmptyView()
        }
    }
}

// MARK: - Card

private enum SwipeAction: Equatable {
    case review, alternative, later
}

private struct AttentionCard: View {
    let card: AttentionCardItem
    let onOpen: () -> Void
    let onSnooze: () -> Void
    let onReview: (String?) -> Void

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var showingTerminal = false
    @State private var dragAxis: Axis?
    @State private var dragOffset: CGSize = .zero

    private static let horizontalThreshold: CGFloat = 88
    private static let verticalThreshold: CGFloat = 72
    /// The smallest comfortable tap target; every control on a card is at least this tall.
    private static let minimumControlHeight: CGFloat = 44
    /// Pane lines shown inline; the whole capture waits behind “Show Terminal”.
    private static let recentLineLimit = 8
    /// Caps the inline excerpt at eight 80-column rows so one long line cannot stretch the card.
    private static let recentCharacterLimit = 640

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.md) {
            VStack(alignment: .leading, spacing: Spacing.md) {
                cardHeader
                actions
            }
            .contentShape(Rectangle())
            .gesture(swipe)
            if let preview = card.terminalPreview, !preview.isEmpty {
                recentOutput(preview)
            }
        }
        .padding(Spacing.lg)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color(.secondarySystemGroupedBackground),
                    in: RoundedRectangle(cornerRadius: Radius.md, style: .continuous))
        .offset(dragOffset)
        .background { swipeHints }
        .sheet(isPresented: $showingTerminal) {
            if let preview = card.terminalPreview {
                TerminalDetailSheet(card: card, text: preview)
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier(AccessibilityID.card(card.id))
    }

    // MARK: Header

    private var cardHeader: some View {
        VStack(alignment: .leading, spacing: Spacing.sm) {
            HStack(alignment: .firstTextBaseline, spacing: Spacing.sm) {
                Label(card.kind.label, systemImage: card.kind.symbol)
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(card.kind.tint)
                Spacer(minLength: Spacing.sm)
                freshness
            }
            HStack(alignment: .firstTextBaseline, spacing: Spacing.sm) {
                Text(card.sessionName)
                    .font(.body.monospaced())
                    .fontWeight(card.kind.blocksSession ? .semibold : .regular)
                    .lineLimit(1)
                    .layoutPriority(1)
                Text(card.computerName)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
            Text(card.title)
                .font(.headline)
                .lineLimit(3)
                .fixedSize(horizontal: false, vertical: true)
            if let context = card.context, !context.isEmpty {
                Text(context)
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .lineLimit(4)
                    .fixedSize(horizontal: false, vertical: true)
                    .textSelection(.enabled)
            }
            if let reply = card.suggestedReply {
                Text("“\(reply)”")
                    .font(.callout)
                    .lineLimit(3)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(Spacing.sm)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(Color(.tertiarySystemGroupedBackground),
                                in: RoundedRectangle(cornerRadius: Radius.sm))
            }
            if let detail = card.statusDetail, !detail.isEmpty {
                Text(detail)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .combine)
        .accessibilityLabel(accessibilitySummary)
        .accessibilityHint("Actions: \(card.primaryActionLabel), Later, Open Session")
        .accessibilityAction(named: Text(card.primaryActionLabel)) { perform(.review) }
        .accessibilityAction(named: Text("Later")) { onSnooze() }
        .accessibilityAction(named: Text("Open Session")) { onOpen() }
    }

    @ViewBuilder
    private var freshness: some View {
        if let updatedAt = card.updatedAt {
            Text("\(Text(updatedAt, style: .relative)) ago")
                .font(.caption)
                .foregroundStyle(.tertiary)
                .monospacedDigit()
                .lineLimit(1)
                .accessibilityLabel(Text("Updated \(Text(updatedAt, style: .relative)) ago"))
        }
    }

    // MARK: Actions

    /// Reply or open first, then the quieter choices; every button fills its row
    /// so the targets stay large however long the labels are.
    private var actions: some View {
        VStack(spacing: Spacing.sm) {
            if card.hasReview {
                HStack(spacing: Spacing.sm) {
                    Button { onReview(nil) } label: { actionLabel(card.primaryActionLabel) }
                        .buttonStyle(.borderedProminent)
                        .tint(card.kind.blocksSession ? StatusStyle.color(.waiting) : .accentColor)
                        .accessibilityIdentifier(AccessibilityID.cardReview(card.id))
                        .accessibilityHint("Shows the exact reply before sending")
                    if let alternative = card.alternative, card.canRespond {
                        Button { onReview(alternative.id) } label: { actionLabel(alternative.label) }
                            .buttonStyle(.bordered)
                            .accessibilityIdentifier(AccessibilityID.cardAlternative(card.id))
                            .accessibilityHint("Reviews this choice before sending")
                    }
                }
                HStack(spacing: Spacing.sm) {
                    laterButton
                    Button { onOpen() } label: { actionLabel("Open Session") }
                        .buttonStyle(.bordered)
                        .accessibilityIdentifier(AccessibilityID.cardOpen(card.id))
                }
            } else {
                HStack(spacing: Spacing.sm) {
                    Button { onOpen() } label: { actionLabel("Open Session") }
                        .buttonStyle(.borderedProminent)
                        .accessibilityIdentifier(AccessibilityID.cardOpen(card.id))
                    laterButton
                }
            }
        }
        .controlSize(.large)
    }

    private var laterButton: some View {
        Button { onSnooze() } label: { actionLabel("Later", symbol: "clock") }
            .buttonStyle(.bordered)
            .tint(.secondary)
            .accessibilityIdentifier(AccessibilityID.cardLater(card.id))
            .accessibilityHint("Moves this card to Later; restore it from there")
    }

    private func actionLabel(_ text: String, symbol: String? = nil) -> some View {
        Group {
            if let symbol {
                Label(text, systemImage: symbol)
            } else {
                Text(text)
            }
        }
        .lineLimit(2)
        .multilineTextAlignment(.center)
        .frame(maxWidth: .infinity)
    }

    // MARK: Recent output

    /// The last few pane lines, wrapped to the card so nothing needs panning.
    private func recentOutput(_ preview: String) -> some View {
        let recent = AttentionTerminalPreview.recentLines(preview, limit: Self.recentLineLimit,
                                                          maxCharacters: Self.recentCharacterLimit)
        return VStack(alignment: .leading, spacing: 0) {
            if !recent.isEmpty {
                Text(recent)
                    .font(.caption.monospaced())
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(Spacing.md)
                    .background(Color(.tertiarySystemGroupedBackground),
                                in: RoundedRectangle(cornerRadius: Radius.sm, style: .continuous))
                    .accessibilityLabel("Recent terminal output")
                    .accessibilityValue(recent)
                    .accessibilityIdentifier(AccessibilityID.cardPreview(card.id))
            }
            Button {
                showingTerminal = true
            } label: {
                Label("Show Terminal", systemImage: "terminal")
                    .font(.subheadline)
                    .frame(maxWidth: .infinity, minHeight: Self.minimumControlHeight, alignment: .leading)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.borderless)
            .accessibilityIdentifier(AccessibilityID.cardTerminal(card.id))
            .accessibilityHint("Shows everything captured from the terminal")
        }
    }

    // MARK: Swipe

    private var swipe: some Gesture {
        DragGesture(minimumDistance: 16, coordinateSpace: .local)
            .onChanged { value in
                let t = value.translation
                if dragAxis == nil {
                    dragAxis = abs(t.width) >= abs(t.height) ? .horizontal : .vertical
                }
                switch dragAxis {
                case .horizontal:
                    // A left drag with nothing to select only nudges, so the card signals “no action here”.
                    let resisted = t.width < 0 && !(card.canRespond && card.alternative != nil)
                    dragOffset = CGSize(width: resisted ? t.width / 4 : t.width, height: 0)
                case .vertical:
                    dragOffset = CGSize(width: 0, height: min(0, t.height))
                case nil:
                    break
                }
            }
            .onEnded { value in
                let action = resolvedAction(value)
                withAnimation(reduceMotion ? nil : Animation.spring(duration: 0.3, bounce: 0)) {
                    dragOffset = .zero
                }
                dragAxis = nil
                if let action { perform(action) }
            }
    }

    private func resolvedAction(_ value: DragGesture.Value) -> SwipeAction? {
        let t = value.translation
        let predicted = value.predictedEndTranslation
        switch dragAxis {
        case .horizontal:
            let threshold = Self.horizontalThreshold
            let passed = abs(t.width) >= threshold || (abs(t.width) >= threshold / 2 && abs(predicted.width) >= threshold * 1.5)
            guard passed, abs(t.height) < threshold else { return nil }
            if t.width > 0 { return .review }
            return card.alternative != nil && card.canRespond ? .alternative : nil
        case .vertical:
            let threshold = Self.verticalThreshold
            let passed = -t.height >= threshold || (-t.height >= threshold / 2 && -predicted.height >= threshold * 1.5)
            return passed && abs(t.width) < threshold ? .later : nil
        case nil:
            return nil
        }
    }

    private func perform(_ action: SwipeAction) {
        switch action {
        case .review:
            if card.hasReview { onReview(nil) } else { onOpen() }
        case .alternative:
            if let alternative = card.alternative, card.canRespond { onReview(alternative.id) }
        case .later:
            onSnooze()
        }
    }

    /// Labels revealed behind the card while it is dragged; each names the action a release would take.
    @ViewBuilder
    private var swipeHints: some View {
        let width = dragOffset.width
        let height = dragOffset.height
        if width > 0 {
            swipeHint(card.primaryActionLabel, symbol: card.hasReview ? "arrow.right" : "terminal",
                      tint: card.kind.tint, progress: width / Self.horizontalThreshold)
                .frame(maxWidth: .infinity, alignment: .leading)
        } else if width < 0, let alternative = card.alternative, card.canRespond {
            swipeHint(alternative.label, symbol: "arrow.left", tint: .accentColor,
                      progress: -width / Self.horizontalThreshold)
                .frame(maxWidth: .infinity, alignment: .trailing)
        } else if height < 0 {
            swipeHint("Later", symbol: "clock", tint: .secondary, progress: -height / Self.verticalThreshold)
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottom)
        }
    }

    private func swipeHint(_ text: String, symbol: String, tint: Color, progress: CGFloat) -> some View {
        let ready = progress >= 1
        return Label(text, systemImage: symbol)
            .font(.subheadline.weight(ready ? .semibold : .regular))
            .foregroundStyle(ready ? tint : Color.secondary)
            .padding(.horizontal, Spacing.lg)
            .padding(.vertical, Spacing.md)
            .opacity(min(1, max(0.3, progress)))
            .accessibilityHidden(true)
    }

    private var accessibilitySummary: String {
        var parts = [card.kind.label, card.sessionName, card.computerName, card.title]
        if let context = card.context, !context.isEmpty { parts.append(context) }
        if let detail = card.statusDetail, !detail.isEmpty { parts.append(detail) }
        return parts.joined(separator: ", ")
    }
}

// MARK: - Terminal detail

/// The whole capture, panning both ways, anchored at the newest line. Display only.
private struct TerminalDetailSheet: View {
    let card: AttentionCardItem
    let text: String

    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            ScrollView([.vertical, .horizontal]) {
                Text(text)
                    .font(.caption.monospaced())
                    .textSelection(.enabled)
                    .fixedSize(horizontal: true, vertical: true)
                    .padding(Spacing.lg)
            }
            .defaultScrollAnchor(.bottomLeading)
            .accessibilityLabel("Terminal")
            .accessibilityValue(text)
            .accessibilityIdentifier(AccessibilityID.cardTerminal(card.id) + ".text")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .principal) {
                    VStack(spacing: 0) {
                        Text(card.sessionName)
                            .font(.headline.monospaced())
                            .lineLimit(1)
                        Text(card.computerName)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                    .accessibilityElement(children: .combine)
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                        .accessibilityIdentifier(AccessibilityID.cardTerminal(card.id) + ".done")
                }
            }
        }
    }
}

// MARK: - Later row

private struct LaterRow: View {
    let card: AttentionCardItem
    let onOpen: () -> Void
    let onRestore: () -> Void

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: Spacing.md) {
            Image(systemName: card.kind.symbol)
                .font(.caption)
                .foregroundStyle(card.kind.tint)
                .frame(width: 16)
                .accessibilityHidden(true)
            Button(action: onOpen) {
                VStack(alignment: .leading, spacing: Spacing.xs) {
                    Text(card.sessionName)
                        .font(.body.monospaced())
                        .lineLimit(1)
                    Text("\(card.kind.label) · \(card.computerName)")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                    Text(card.title)
                        .font(.subheadline)
                        .lineLimit(2)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("\(card.kind.label), \(card.sessionName), \(card.computerName), \(card.title)")
            .accessibilityHint("Opens the session")
            Button("Restore") { onRestore() }
                .buttonStyle(.bordered)
                .controlSize(.large)
                .accessibilityIdentifier(AccessibilityID.cardRestore(card.id))
                .accessibilityHint("Moves this card back to the active list")
        }
        .padding(Spacing.lg)
        .accessibilityIdentifier(AccessibilityID.card(card.id))
    }
}

// MARK: - Terminal preview

/// Scrollable, selectable monospaced pane text, anchored at the newest line.
/// Collapsed it takes roughly half the scroll container; expanded it shows
/// everything it was given. The text is display only — nothing here sends
/// keystrokes or interprets escape sequences.
struct AttentionTerminalPreview: View {
    let text: String
    @Binding var expanded: Bool
    let identifier: String

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Group {
                if expanded {
                    ScrollView(.horizontal) { content }
                } else {
                    ScrollView([.vertical, .horizontal]) { content }
                        .defaultScrollAnchor(.bottomLeading)
                        .containerRelativeFrame(.vertical) { length, _ in max(140, length * 0.45) }
                }
            }
            .background(Color(.tertiarySystemGroupedBackground))
            .accessibilityLabel("Terminal")
            .accessibilityValue(text)
            .accessibilityIdentifier(identifier)

            Button {
                withAnimation(.easeOut(duration: 0.2)) { expanded.toggle() }
            } label: {
                Label(expanded ? "Collapse Terminal" : "Expand Terminal",
                      systemImage: expanded ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right")
                    .font(.caption)
            }
            .buttonStyle(.borderless)
            .padding(.horizontal, Spacing.lg)
            .padding(.vertical, Spacing.sm)
            .accessibilityIdentifier(identifier + ".expand")
        }
    }

    private var content: some View {
        Text(text)
            .font(.caption.monospaced())
            .textSelection(.enabled)
            .fixedSize(horizontal: true, vertical: true)
            .padding(Spacing.md)
            .frame(maxWidth: .infinity, alignment: .leading)
    }

    /// The last `limit` lines with trailing spaces and tabs removed and trailing
    /// blank lines dropped: a pane pads every row to its width, which would
    /// otherwise force sideways panning. When those lines still exceed
    /// `maxCharacters`, only their newest characters remain, marked by a leading
    /// ellipsis, so one very long line cannot stretch a card. Nothing else about
    /// the text changes.
    static func recentLines(_ text: String, limit: Int, maxCharacters: Int = .max) -> String {
        var lines = text.split(separator: "\n", omittingEmptySubsequences: false).map { line -> Substring in
            var end = line.endIndex
            while end > line.startIndex {
                let previous = line.index(before: end)
                guard line[previous] == " " || line[previous] == "\t" else { break }
                end = previous
            }
            return line[..<end]
        }
        while lines.last?.isEmpty == true { lines.removeLast() }
        let recent = lines.suffix(limit).joined(separator: "\n")
        guard recent.count > maxCharacters else { return recent }
        return "…" + recent.suffix(maxCharacters)
    }
}

// MARK: - Accessibility identifiers

extension AccessibilityID {
    static let attentionCards = "attention.cards"
    static let cardsNeedsAnswer = "attention.cards.needsAnswer"
    static let cardsErrors = "attention.cards.errors"
    static let cardsSuggestions = "attention.cards.suggestions"
    static let cardsLater = "attention.cards.later"
    static let cardsEmpty = "attention.cards.empty"
    static let cardsLoading = "attention.cards.loading"
    static let cardsOffline = "attention.cards.offline"
    static let cardsUnavailable = "attention.cards.unavailable"
    static func card(_ id: String) -> String { "attention.card.\(id)" }
    static func cardReview(_ id: String) -> String { card(id) + ".review" }
    static func cardAlternative(_ id: String) -> String { card(id) + ".alternative" }
    static func cardLater(_ id: String) -> String { card(id) + ".later" }
    static func cardOpen(_ id: String) -> String { card(id) + ".open" }
    static func cardRestore(_ id: String) -> String { card(id) + ".restore" }
    static func cardPreview(_ id: String) -> String { card(id) + ".preview" }
    static func cardTerminal(_ id: String) -> String { card(id) + ".terminal" }
}
