import SwiftUI

// MARK: - Review model

/// What the user asked to review: a card and, optionally, one of its explicit choices.
struct AttentionReviewRequest: Identifiable {
    let card: AttentionCardItem
    /// Preselects this `Option.id`; nil starts from the suggested reply or an empty answer.
    let choiceID: String?

    init(card: AttentionCardItem, choiceID: String? = nil) {
        self.card = card
        self.choiceID = choiceID
    }

    var id: String { choiceID.map { card.id + "/" + $0 } ?? card.id }
}

/// A structured answer produced by a parent-owned form editor. The sheet never
/// inspects `formJSON`; it shows `summary` as the outgoing value.
struct AttentionReviewFormAnswer: Hashable {
    var formJSON: String
    var summary: String
}

/// Exactly what the sheet hands to `send`. Text is passed untrimmed.
enum AttentionReviewAnswer: Hashable {
    case text(String)
    case choice(AttentionCardItem.Option)
    case form(AttentionReviewFormAnswer)

    /// The value shown under “Will send”.
    var outgoing: String {
        switch self {
        case .text(let text): return text
        case .choice(let option): return option.value
        case .form(let form): return form.summary
        }
    }
}

enum AttentionReviewDelivery: Equatable {
    case delivered
    /// Sent, but the session never acknowledged; the user must check before sending again.
    case uncertain(String)
}

// MARK: - Sheet

/// Shows the target, its context and the exact outgoing value before anything
/// is sent. Failures are shown and may be retried by hand; unconfirmed delivery
/// is never retried from here because a second copy could arrive.
struct AttentionReviewSheet<FormEditor: View>: View {
    let request: AttentionReviewRequest
    /// Non-nil disables sending: the card changed or its session went away.
    var staleReason: String?
    let send: (AttentionReviewAnswer) async throws -> AttentionReviewDelivery
    let onOpenSession: () -> Void
    @ViewBuilder let formEditor: (Binding<AttentionReviewFormAnswer?>) -> FormEditor

    init(request: AttentionReviewRequest,
         staleReason: String? = nil,
         send: @escaping (AttentionReviewAnswer) async throws -> AttentionReviewDelivery,
         onOpenSession: @escaping () -> Void,
         @ViewBuilder formEditor: @escaping (Binding<AttentionReviewFormAnswer?>) -> FormEditor) {
        self.request = request
        self.staleReason = staleReason
        self.send = send
        self.onOpenSession = onOpenSession
        self.formEditor = formEditor
        let card = request.card
        let preselected = request.choiceID.flatMap { id in card.options.first { $0.id == id } }
        let initialMode: AnswerMode?
        if let preselected {
            initialMode = .choice(preselected.id)
        } else if card.suggestedReply != nil {
            initialMode = .text
        } else if card.hasForm && FormEditor.self != EmptyView.self {
            initialMode = .form
        } else if card.options.isEmpty && card.acceptsFreeText {
            initialMode = .text
        } else {
            initialMode = nil
        }
        _mode = State(initialValue: initialMode)
        _text = State(initialValue: card.suggestedReply ?? "")
    }

    enum AnswerMode: Hashable {
        case choice(String)
        case text
        case form
    }

    /// Every selectable row of “Your answer”, independent of the current selection:
    /// each explicit choice, then a typed-reply row and a form row whenever more
    /// than one kind of answer exists. A row never disappears after it is chosen,
    /// so the user can always switch back.
    static func answerRows(for card: AttentionCardItem, hasFormEditor: Bool) -> [AnswerMode] {
        let offersText = card.acceptsFreeText || card.suggestedReply != nil
        let kinds = [!card.options.isEmpty, offersText, hasFormEditor].filter { $0 }.count
        var rows = card.options.map { AnswerMode.choice($0.id) }
        if offersText, kinds > 1 { rows.append(.text) }
        if hasFormEditor, kinds > 1 { rows.append(.form) }
        return rows
    }

    private enum Phase: Equatable {
        case editing
        case sending
        case failed(String)
        case uncertain(String)
        case delivered

        var isSettled: Bool {
            switch self {
            case .uncertain, .delivered: return true
            case .editing, .sending, .failed: return false
            }
        }
    }

    @Environment(\.dismiss) private var dismiss
    @State private var mode: AnswerMode?
    @State private var text: String
    @State private var formAnswer: AttentionReviewFormAnswer?
    @State private var phase: Phase = .editing
    @State private var previewShown = false
    @State private var previewExpanded = false

    private var card: AttentionCardItem { request.card }
    private var hasFormEditor: Bool { card.hasForm && FormEditor.self != EmptyView.self }
    private var offersText: Bool { card.acceptsFreeText || card.suggestedReply != nil }
    private var rows: [AnswerMode] { Self.answerRows(for: card, hasFormEditor: hasFormEditor) }

    private var answer: AttentionReviewAnswer? {
        switch mode {
        case .choice(let id):
            return card.options.first { $0.id == id }.map { .choice($0) }
        case .text:
            return text.isEmpty ? nil : .text(text)
        case .form:
            return formAnswer.map { .form($0) }
        case nil:
            return nil
        }
    }

    private var canSend: Bool {
        answer != nil && staleReason == nil && card.canRespond && (phase == .editing || isFailed)
    }

    private var isFailed: Bool {
        if case .failed = phase { return true }
        return false
    }

    private var isEditable: Bool { phase == .editing || isFailed }

    var body: some View {
        NavigationStack {
            Form {
                targetSection
                if let staleReason, !phase.isSettled {
                    Section {
                        Label {
                            Text(staleReason)
                        } icon: {
                            Image(systemName: "exclamationmark.triangle")
                        }
                        .font(.subheadline)
                        .foregroundStyle(StatusStyle.color(.waiting))
                        .accessibilityIdentifier(AccessibilityID.reviewStale)
                    }
                }
                answerSection
                outgoingSection
            }
            .scrollDismissesKeyboard(.interactively)
            .disabled(!isEditable)
            .navigationTitle(card.kind.label)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(phase.isSettled ? "Close" : "Cancel") { dismiss() }
                        .disabled(phase == .sending)
                        .accessibilityIdentifier(AccessibilityID.reviewCancel)
                }
            }
            .safeAreaInset(edge: .bottom) { footer }
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier(AccessibilityID.reviewSheet)
        }
        .interactiveDismissDisabled(phase == .sending)
    }

    // MARK: Sections

    @ViewBuilder
    private var targetSection: some View {
        Section {
            VStack(alignment: .leading, spacing: Spacing.xs) {
                Text(card.sessionName)
                    .font(.body.monospaced())
                Text(card.computerName)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            .accessibilityElement(children: .combine)
            .accessibilityLabel("Session \(card.sessionName) on \(card.computerName)")
        } header: {
            Text("Sending to")
        }
        Section {
            VStack(alignment: .leading, spacing: Spacing.sm) {
                Text(card.title)
                    .font(.headline)
                if let context = card.context, !context.isEmpty {
                    Text(context)
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                        .textSelection(.enabled)
                }
            }
            .fixedSize(horizontal: false, vertical: true)
            if let preview = card.terminalPreview, !preview.isEmpty {
                DisclosureGroup(isExpanded: $previewShown) {
                    AttentionTerminalPreview(text: preview, expanded: $previewExpanded,
                                             identifier: AccessibilityID.reviewPreview)
                        .listRowInsets(EdgeInsets())
                } label: {
                    Label("Terminal", systemImage: "terminal")
                        .font(.subheadline)
                }
            }
        } header: {
            Text(card.kind == .suggestion ? "Context" : card.kind.label)
        }
    }

    @ViewBuilder
    private var answerSection: some View {
        Section {
            if !card.canRespond {
                Text("Answers cannot be delivered to this session. Open it to reply directly.")
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
            } else {
                ForEach(card.options) { option in
                    modeRow(.choice(option.id), identifier: AccessibilityID.reviewChoice(option.id)) {
                        VStack(alignment: .leading, spacing: Spacing.xs) {
                            Text(option.label)
                            if let detail = option.detail, !detail.isEmpty {
                                Text(detail)
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                            if option.value != option.label {
                                Text("Sends “\(option.value)”")
                                    .font(.caption.monospaced())
                                    .foregroundStyle(.secondary)
                            }
                        }
                    }
                }
                if offersText {
                    if rows.contains(.text) {
                        modeRow(.text, identifier: AccessibilityID.reviewTextMode) {
                            Text(card.suggestedReply != nil ? "Suggested reply" : "Typed reply")
                        }
                    }
                    if mode == .text {
                        textEditor
                    }
                }
                if hasFormEditor {
                    if rows.contains(.form) {
                        modeRow(.form, identifier: AccessibilityID.reviewFormMode) {
                            Text("Form")
                        }
                    }
                    if mode == .form {
                        formEditor($formAnswer)
                    }
                }
            }
        } header: {
            Text("Your answer")
        } footer: {
            if mode == .text, let suggestion = card.suggestedReply {
                Text(text == suggestion ? "Drafted by OMP. Edit freely before sending." : "Edited from OMP's draft.")
            }
        }
    }

    private func modeRow<Content: View>(_ rowMode: AnswerMode, identifier: String,
                                        @ViewBuilder content: () -> Content) -> some View {
        let selected = mode == rowMode
        return Button {
            mode = rowMode
        } label: {
            HStack(alignment: .firstTextBaseline, spacing: Spacing.md) {
                content()
                    .frame(maxWidth: .infinity, alignment: .leading)
                Image(systemName: selected ? "checkmark.circle.fill" : "circle")
                    .foregroundStyle(selected ? Color.accentColor : Color.secondary)
                    .accessibilityHidden(true)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selected ? [.isSelected] : [])
        .accessibilityIdentifier(identifier)
    }

    private var textEditor: some View {
        VStack(alignment: .leading, spacing: Spacing.sm) {
            TextEditor(text: $text)
                .font(.body)
                .frame(minHeight: 96)
                .accessibilityLabel("Reply text")
                .accessibilityIdentifier(AccessibilityID.reviewText)
            if let suggestion = card.suggestedReply, text != suggestion {
                Button("Restore Suggested Reply") { text = suggestion }
                    .font(.footnote)
                    .accessibilityIdentifier(AccessibilityID.reviewRestoreSuggestion)
            }
        }
    }

    private var outgoingSection: some View {
        Section {
            if let answer {
                VStack(alignment: .leading, spacing: Spacing.sm) {
                    Text(answer.outgoing)
                        .font(.callout.monospaced())
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(Spacing.md)
                        .background(Color(.tertiarySystemGroupedBackground),
                                    in: RoundedRectangle(cornerRadius: Radius.sm, style: .continuous))
                        .accessibilityIdentifier(AccessibilityID.reviewOutgoing)
                    if let note = whitespaceNote(answer) {
                        Text(note)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }
            } else {
                Text(emptyOutgoingHint)
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .accessibilityIdentifier(AccessibilityID.reviewOutgoing)
            }
        } header: {
            Text("Will send")
        }
    }

    private var emptyOutgoingHint: String {
        switch mode {
        case .text: return "Type a reply to send."
        case .form: return "Complete the form to send."
        case .choice, nil: return "Choose an answer to send."
        }
    }

    private func whitespaceNote(_ answer: AttentionReviewAnswer) -> String? {
        guard case .text(let text) = answer else { return nil }
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed != text else { return nil }
        return text.hasSuffix("\n") ? "Sent exactly as shown, including the final line break."
                                    : "Sent exactly as shown, including surrounding whitespace."
    }

    // MARK: Footer

    private var footer: some View {
        VStack(spacing: Spacing.sm) {
            switch phase {
            case .editing, .failed:
                if case .failed(let message) = phase {
                    Text(message)
                        .font(.caption)
                        .foregroundStyle(StatusStyle.color(.error))
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .accessibilityIdentifier(AccessibilityID.reviewError)
                }
                Button(action: sendAnswer) {
                    Text(isFailed ? "Try Again" : "Send to \(card.sessionName)")
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(.borderedProminent)
                .disabled(!canSend)
                .accessibilityIdentifier(AccessibilityID.reviewSend)
                if staleReason != nil || !card.canRespond {
                    openSessionButton
                }
            case .sending:
                HStack(spacing: Spacing.sm) {
                    ProgressView()
                    Text("Sending to \(card.sessionName)…")
                        .font(.footnote)
                }
                .frame(maxWidth: .infinity)
                .accessibilityElement(children: .combine)
                .accessibilityIdentifier(AccessibilityID.reviewProgress)
            case .uncertain(let message):
                Label {
                    Text("Delivery not confirmed. \(message) Check the session before sending anything again.")
                } icon: {
                    Image(systemName: "exclamationmark.triangle")
                }
                .font(.caption)
                .foregroundStyle(StatusStyle.color(.waiting))
                .frame(maxWidth: .infinity, alignment: .leading)
                .accessibilityIdentifier(AccessibilityID.reviewError)
                Button {
                    dismiss()
                    onOpenSession()
                } label: {
                    Text("Open Session")
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(.borderedProminent)
                .accessibilityIdentifier(AccessibilityID.reviewOpenSession)
            case .delivered:
                Label("Sent to \(card.sessionName)", systemImage: "checkmark.circle")
                    .font(.footnote)
                    .foregroundStyle(StatusStyle.color(.done))
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .accessibilityIdentifier(AccessibilityID.reviewDelivered)
                Button {
                    dismiss()
                } label: {
                    Text("Done")
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(.borderedProminent)
                .accessibilityIdentifier(AccessibilityID.reviewDone)
                openSessionButton
            }
        }
        .padding(Spacing.lg)
        .background(.bar)
    }

    private var openSessionButton: some View {
        Button("Open Session") {
            dismiss()
            onOpenSession()
        }
        .accessibilityIdentifier(AccessibilityID.reviewOpenSession)
    }

    private func sendAnswer() {
        guard canSend, let answer else { return }
        phase = .sending
        Task { @MainActor in
            do {
                switch try await send(answer) {
                case .delivered: phase = .delivered
                case .uncertain(let message): phase = .uncertain(message)
                }
            } catch {
                phase = .failed(error.localizedDescription)
            }
        }
    }
}

extension AttentionReviewSheet where FormEditor == EmptyView {
    init(request: AttentionReviewRequest,
         staleReason: String? = nil,
         send: @escaping (AttentionReviewAnswer) async throws -> AttentionReviewDelivery,
         onOpenSession: @escaping () -> Void) {
        self.init(request: request, staleReason: staleReason, send: send, onOpenSession: onOpenSession) { _ in
            EmptyView()
        }
    }
}

// MARK: - Accessibility identifiers

extension AccessibilityID {
    static let reviewSheet = "attentionReview"
    static let reviewCancel = "attentionReview.cancel"
    static let reviewSend = "attentionReview.send"
    static let reviewDone = "attentionReview.done"
    static let reviewOpenSession = "attentionReview.openSession"
    static let reviewText = "attentionReview.text"
    static let reviewTextMode = "attentionReview.mode.text"
    static let reviewFormMode = "attentionReview.mode.form"
    static let reviewRestoreSuggestion = "attentionReview.restoreSuggestion"
    static let reviewOutgoing = "attentionReview.outgoing"
    static let reviewPreview = "attentionReview.preview"
    static let reviewStale = "attentionReview.stale"
    static let reviewError = "attentionReview.error"
    static let reviewProgress = "attentionReview.progress"
    static let reviewDelivered = "attentionReview.delivered"
    static func reviewChoice(_ id: String) -> String { "attentionReview.choice.\(id)" }
}
