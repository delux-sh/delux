import Foundation
import SwiftUI
import XCTest
@testable import Delux

final class AttentionProtocolTests: XCTestCase {
    private func record(id: String = "ask", revision: String = "r1") -> [String: Any] {
        ["id": id, "revision": revision, "instanceID": UUID().uuidString,
         "harnessSessionID": "harness", "paneID": "%1", "sessionID": "$2",
         "serverPID": 10, "serverStarted": 20, "sessionCreated": 30,
         "kind": "question", "title": "Continue?", "context": "The service is ready.",
         "options": [["id": "continue", "label": "Continue"]], "updatedAt": 40, "canRespond": true]
    }

    private func snapshot(_ records: [[String: Any]]) throws -> AttentionSnapshot {
        try AttentionProtocol.snapshot(JSONSerialization.data(withJSONObject:
            ["version": 1, "interactions": records, "detail": ""]))
    }

    func testRequestIdentityCannotAliasAcrossIdentifierSeparators() throws {
        var first = record(id: "ask/a", revision: "b")
        var second = first
        second["id"] = "ask"
        second["revision"] = "a/b"
        let requests = try snapshot([first, second]).interactions
        XCTAssertNotEqual(requests[0].requestKey, requests[1].requestKey)
        first["id"] = "ask"
        first["revision"] = "a/b"
        XCTAssertThrowsError(try snapshot([first, second]))
    }

    func testRequestCannotRetargetAReusedSessionID() throws {
        let request = try XCTUnwrap(snapshot([record()]).interactions.first)
        var session = RemoteSession(id: "$2", name: "renamed", windows: 4,
                                    serverPID: 10, serverStarted: 20, created: 30, status: .waiting)
        XCTAssertTrue(request.matches(session))
        session.created = 31
        XCTAssertFalse(request.matches(session))
        session.created = 30
        session.serverStarted = 21
        XCTAssertFalse(request.matches(session))
        session.serverStarted = 20
        session.serverPID = 11
        XCTAssertFalse(request.matches(session))
    }

    func testMalformedRequestsNeverAcquireResponseCapability() throws {
        var request = record()
        request["options"] = []
        XCTAssertThrowsError(try snapshot([request]))
        request["canRespond"] = false
        XCTAssertEqual(try snapshot([request]).interactions.first?.canRespond, false)
        request["paneID"] = "%1; kill-server"
        XCTAssertThrowsError(try snapshot([request]))
        request = record()
        request["options"] = [["id": "same", "label": "One"], ["id": "same", "label": "Two"]]
        XCTAssertThrowsError(try snapshot([request]))
        request = record()
        request["formHTML"] = String(repeating: "界", count: 22_000)
        XCTAssertThrowsError(try snapshot([request]))
    }

    func testOnlyCorrelatedReceiptConfirmsDelivery() throws {
        let interaction = try XCTUnwrap(snapshot([record()]).interactions.first)
        let answer = AttentionAnswer(responseID: UUID(), interaction: interaction,
                                     text: nil, choiceID: "continue", formJSON: nil)
        let receipt: [String: Any] = ["version": 1, "responseID": answer.responseID.uuidString,
            "requestID": interaction.id, "revision": interaction.revision, "status": "accepted", "detail": "Answered"]
        XCTAssertEqual(try AttentionProtocol.receipt(JSONSerialization.data(withJSONObject: receipt), for: answer).status, "accepted")
        for (key, value) in [("responseID", UUID().uuidString), ("requestID", "another-ask"),
                             ("revision", "newer"), ("status", "queued-maybe")] {
            var changed = receipt
            changed[key] = value
            XCTAssertThrowsError(try AttentionProtocol.receipt(JSONSerialization.data(withJSONObject: changed), for: answer))
        }
    }

    func testAnswerEnvelopeCarriesOnlyTheCapturedIdentity() throws {
        var request = record()
        request["context"] = String(repeating: "c", count: 65_536)
        request["formHTML"] = String(repeating: "<p>", count: 65_536 / 3)
        request["suggestedReply"] = String(repeating: "s", count: 32_768)
        request["options"] = (0..<64).map { ["id": "option:\($0)", "label": String(repeating: "l", count: 4096)] }
        let interaction = try XCTUnwrap(snapshot([request]).interactions.first)
        XCTAssertTrue(interaction.canRespond)
        let answer = AttentionAnswer(responseID: UUID(), interaction: interaction,
                                     text: nil, choiceID: "option:3", formJSON: nil)
        let data = try AttentionProtocol.encode(answer)
        // A valid card at every display limit must not push a small answer anywhere near the transport cap.
        XCTAssertLessThan(data.count, 1024)
        let envelope = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        XCTAssertEqual(Set(envelope.keys), ["responseID", "interaction", "choiceID"])
        XCTAssertEqual(envelope["choiceID"] as? String, "option:3")
        XCTAssertEqual((envelope["responseID"] as? String)?.lowercased(), answer.responseID.uuidString.lowercased())
        let identity = try XCTUnwrap(envelope["interaction"] as? [String: Any])
        XCTAssertEqual(Set(identity.keys), ["id", "revision", "instanceID", "harnessSessionID", "paneID",
                                          "sessionID", "serverPID", "serverStarted", "sessionCreated"])
        XCTAssertEqual(identity["id"] as? String, interaction.id)
        XCTAssertEqual(identity["revision"] as? String, interaction.revision)
        XCTAssertEqual(identity["instanceID"] as? String, interaction.instanceID)
        XCTAssertEqual(identity["harnessSessionID"] as? String, interaction.harnessSessionID)
        XCTAssertEqual(identity["paneID"] as? String, "%1")
        XCTAssertEqual(identity["sessionID"] as? String, "$2")
        XCTAssertEqual(identity["serverPID"] as? Int64, 10)
        XCTAssertEqual(identity["serverStarted"] as? Int64, 20)
        XCTAssertEqual(identity["sessionCreated"] as? Int64, 30)
    }

    func testOversizedEnvelopeIsADefiniteFailureBeforeDispatch() throws {
        let interaction = try XCTUnwrap(snapshot([record()]).interactions.first)
        // 65 536 bytes of escaped quotes pass the form cap yet double when the envelope is re-encoded.
        let formJSON = "{\"a\":\"" + String(repeating: "\\\"", count: 32_764) + "\"}"
        XCTAssertLessThanOrEqual(formJSON.utf8.count, 65_536)
        XCTAssertTrue((try? JSONSerialization.jsonObject(with: Data(formJSON.utf8))) is [String: Any])
        let oversized = AttentionAnswer(responseID: UUID(), interaction: interaction, text: nil, choiceID: nil, formJSON: formJSON)
        XCTAssertThrowsError(try AttentionProtocol.encode(oversized))
        let fits = AttentionAnswer(responseID: UUID(), interaction: interaction, text: nil, choiceID: nil,
                                   formJSON: "{\"a\":\"" + String(repeating: "x", count: 65_000) + "\"}")
        XCTAssertLessThanOrEqual(try AttentionProtocol.encode(fits).count, AttentionProtocol.maxAnswerBytes)
    }
}

@MainActor
final class AttentionCardsModelTests: XCTestCase {
    func testLaterPersistsButNeverHidesANewSessionLifetime() throws {
        let suite = "AttentionCardsTests." + UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let computer = Computer(name: "Lab", hostname: "127.0.0.1", port: 1, username: "fixture")
        var session = RemoteSession(id: "$1", name: "work", windows: 1,
                                    serverPID: 10, serverStarted: 20, created: 30, status: .waiting)
        var state = ComputerState(phase: .loaded, sessions: [session], lastRefresh: Date())
        let first = AttentionCardsModel(defaults: defaults)
        first.update(computers: [computer], states: [computer.id: state], isOnline: false)
        let card = try XCTUnwrap(first.activeCards.first)
        XCTAssertFalse(card.canRespond)
        first.snooze(card)
        XCTAssertTrue(first.activeCards.isEmpty)
        let relaunched = AttentionCardsModel(defaults: defaults)
        relaunched.update(computers: [computer], states: [computer.id: state], isOnline: false)
        XCTAssertEqual(relaunched.laterCards.map(\.id), [card.id])
        session.serverStarted += 1
        state.sessions = [session]
        relaunched.update(computers: [computer], states: [computer.id: state], isOnline: false)
        XCTAssertTrue(relaunched.laterCards.isEmpty)
        XCTAssertEqual(relaunched.activeCards.first?.sessionName, "work")
        XCTAssertNotEqual(relaunched.activeCards.first?.id, card.id)
    }

    func testExpiredLaterReturnsOnRefresh() throws {
        let suite = "AttentionCardsTests." + UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let computer = Computer(name: "Lab", hostname: "127.0.0.1", port: 1, username: "fixture")
        let session = RemoteSession(id: "$1", name: "work", windows: 1,
                                   serverPID: 10, serverStarted: 20, created: 30, status: .error)
        let states = [computer.id: ComputerState(phase: .loaded, sessions: [session], lastRefresh: Date())]
        let model = AttentionCardsModel(defaults: defaults)
        model.update(computers: [computer], states: states, isOnline: false)
        let card = try XCTUnwrap(model.activeCards.first)
        model.snooze(card, now: Date().addingTimeInterval(-AttentionCardsModel.snoozeDuration - 1))
        model.update(computers: [computer], states: states, isOnline: false)
        XCTAssertEqual(model.activeCards.map(\.id), [card.id])
        XCTAssertTrue(model.laterCards.isEmpty)
    }

    func testMissingOrOfflineRequestIsDefinitelyNotSent() async {
        let model = AttentionCardsModel()
        do {
            _ = try await model.send("no-live-request", text: "continue")
            XCTFail("A missing request must not be dispatched")
        } catch AttentionSendError.notSent {
            // A caller may let the user edit/retry only this definite pre-dispatch failure.
        } catch {
            XCTFail("Expected a definite not-sent failure, got \(error)")
        }
    }
}

final class AttentionReviewSheetTests: XCTestCase {
    private typealias Mode = AttentionReviewSheet<EmptyView>.AnswerMode

    private func card(options: [String], acceptsFreeText: Bool, suggestedReply: String? = nil, hasForm: Bool) -> AttentionCardItem {
        AttentionCardItem(id: "card", sessionName: "work", computerName: "Lab", kind: .question, title: "Pick",
                          suggestedReply: suggestedReply,
                          options: options.map { AttentionCardItem.Option(id: $0, label: $0.uppercased()) },
                          acceptsFreeText: acceptsFreeText, hasForm: hasForm, canRespond: true)
    }

    private func rows(_ card: AttentionCardItem, hasFormEditor: Bool) -> [Mode] {
        AttentionReviewSheet<EmptyView>.answerRows(for: card, hasFormEditor: hasFormEditor)
    }

    func testEveryChoiceStaysSelectableAlongsideAForm() {
        // A harness question lists its single-choice field both as shortcuts and as form markup.
        let both = card(options: ["option:0", "option:1"], acceptsFreeText: false, hasForm: true)
        XCTAssertEqual(rows(both, hasFormEditor: true), [.choice("option:0"), .choice("option:1"), .form])
        // Without an editor the form is not an answer surface, so the choices stand alone.
        XCTAssertEqual(rows(both, hasFormEditor: false), [.choice("option:0"), .choice("option:1")])
    }

    func testSingleKindOfAnswerNeedsNoModeRow() {
        XCTAssertEqual(rows(card(options: [], acceptsFreeText: true, suggestedReply: "ok", hasForm: false), hasFormEditor: false), [])
        XCTAssertEqual(rows(card(options: [], acceptsFreeText: false, hasForm: true), hasFormEditor: true), [])
        XCTAssertEqual(rows(card(options: [], acceptsFreeText: true, hasForm: true), hasFormEditor: true), [.text, .form])
    }
}

/// Hosts the changed surfaces in a window and reads the accessibility tree the
/// way an XCUITest would, so a container identifier can no longer swallow the
/// identifiers of the controls inside it. Synthetic fixture data; no transport.
@MainActor
final class AttentionAccessibilityTests: XCTestCase {
    private func host<Content: View>(_ content: Content) throws -> (UIWindow, UIViewController) {
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let controller = UIHostingController(rootView: content)
        let window = UIWindow(windowScene: scene)
        window.frame = scene.coordinateSpace.bounds
        window.rootViewController = controller
        window.makeKeyAndVisible()
        window.layoutIfNeeded()
        return (window, controller)
    }

    private func settle() async {
        let rendered = expectation(description: "SwiftUI rendered")
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { rendered.fulfill() }
        await fulfillment(of: [rendered], timeout: 3)
    }

    private func identifiers(in root: NSObject) -> Set<String> {
        var found = Set<String>()
        var visited = Set<ObjectIdentifier>()
        func walk(_ object: NSObject) {
            guard visited.insert(ObjectIdentifier(object)).inserted else { return }
            if object.responds(to: NSSelectorFromString("accessibilityIdentifier")),
               let id = object.value(forKey: "accessibilityIdentifier") as? String, !id.isEmpty { found.insert(id) }
            if let elements = object.accessibilityElements as? [NSObject] {
                elements.forEach(walk)
            } else {
                let count = object.accessibilityElementCount()
                if count > 0, count != NSNotFound {
                    for index in 0..<count { (object.accessibilityElement(at: index) as? NSObject).map(walk) }
                }
            }
            (object as? UIView)?.subviews.forEach(walk)
        }
        walk(root)
        return found
    }

    private let card = AttentionCardItem(
        id: "fixture/request", sessionName: "work", computerName: "Lab", kind: .question, title: "Continue?",
        options: [AttentionCardItem.Option(id: "yes", label: "Yes"), AttentionCardItem.Option(id: "no", label: "No")],
        alternativeOptionID: "no", acceptsFreeText: false, canRespond: true)

    func testReviewSheetControlsKeepTheirOwnIdentifiers() async throws {
        let sheet = AttentionReviewSheet(
            request: AttentionReviewRequest(card: card),
            staleReason: "This card is no longer fresh. Refresh before sending.",
            send: { _ in .delivered }, onOpenSession: {})
        let (window, controller) = try host(sheet)
        defer { window.isHidden = true; window.rootViewController = nil }
        await settle()
        let found = identifiers(in: controller.view)
        for expected in [AccessibilityID.reviewSheet, AccessibilityID.reviewSend, AccessibilityID.reviewOpenSession,
                         AccessibilityID.reviewStale, AccessibilityID.reviewOutgoing,
                         AccessibilityID.reviewChoice("yes"), AccessibilityID.reviewChoice("no")] {
            XCTAssertTrue(found.contains(expected), "Missing \(expected) in \(found.sorted())")
        }
    }

    func testCardControlsKeepTheirOwnIdentifiers() async throws {
        let feed = AttentionCardsView(active: [card], later: [], availability: .ready,
                                      onOpen: { _ in }, onSnooze: { _ in }, onRestore: { _ in }, onReview: { _, _ in })
        let (window, controller) = try host(feed)
        defer { window.isHidden = true; window.rootViewController = nil }
        await settle()
        let found = identifiers(in: controller.view)
        for expected in [AccessibilityID.cardsNeedsAnswer, AccessibilityID.card(card.id),
                         AccessibilityID.cardReview(card.id), AccessibilityID.cardAlternative(card.id),
                         AccessibilityID.cardLater(card.id)] {
            XCTAssertTrue(found.contains(expected), "Missing \(expected) in \(found.sorted())")
        }
    }
}

@MainActor
final class AttentionCoverageTests: XCTestCase {
    private let now = Date(timeIntervalSince1970: 1_000)
    private let instanceID = "12345678-1234-1234-1234-123456789abc"

    private func reporter(_ activity: String? = "idle") -> [String: Any] {
        var value: [String: Any] = [
            "instanceID": instanceID, "paneID": "%1", "sessionID": "$2",
            "serverPID": 10, "serverStarted": 20, "sessionCreated": 30
        ]
        value["activity"] = activity
        return value
    }

    private func request() -> [String: Any] {
        ["id": "ask", "revision": "r1", "instanceID": instanceID,
         "harnessSessionID": "harness", "paneID": "%1", "sessionID": "$2",
         "serverPID": 10, "serverStarted": 20, "sessionCreated": 30,
         "kind": "question", "title": "Continue?", "context": "",
         "options": [["id": "yes", "label": "Yes"]], "updatedAt": 40, "canRespond": true]
    }

    private func interactionSnapshot(_ request: [String: Any]) throws -> AttentionSnapshot {
        try AttentionProtocol.snapshot(JSONSerialization.data(withJSONObject:
            ["version": 1, "interactions": [request], "reporters": [reporter()], "detail": ""]))
    }

    private func snapshot(_ reporters: [[String: Any]]?) throws -> AttentionSnapshot {
        var value: [String: Any] = ["version": 1, "interactions": [], "detail": "Native replies unsupported"]
        value["reporters"] = reporters
        return try AttentionProtocol.snapshot(JSONSerialization.data(withJSONObject: value))
    }

    private func fixture() -> (AttentionCardsModel, Computer, RemoteSession, ComputerState) {
        let computer = Computer(name: "Lab", hostname: "127.0.0.1", port: 1, username: "fixture")
        let session = RemoteSession(id: "$2", name: "work", windows: 1,
                                    serverPID: 10, serverStarted: 20, created: 30, status: nil)
        // No inventory refresh date: activating the model cannot schedule SSH.
        let state = ComputerState(phase: .loaded, sessions: [session])
        let model = AttentionCardsModel()
        model.update(computers: [computer], states: [computer.id: state], isOnline: true)
        model.setActive(true)
        return (model, computer, session, state)
    }

    func testIdleReporterIsCoveredWithoutInventingAnAttentionRequest() throws {
        let (model, computer, session, _) = fixture()
        XCTAssertEqual(model.unverifiedCount(on: computer.id, now: now), 1)
        model.receiveSnapshot(.success(try snapshot([reporter()])), from: computer, at: now)
        XCTAssertEqual(model.reporterConnection(for: session, on: computer.id, now: now)?.activity, .idle)
        XCTAssertEqual(model.unverifiedCount(on: computer.id, now: now), 0)
        XCTAssertTrue(model.activeCards.isEmpty)
        XCTAssertTrue(model.laterCards.isEmpty)
    }

    func testLegacyConnectivityDoesNotImplyIdleOrNativeReplies() throws {
        let (model, computer, session, _) = fixture()
        model.receiveSnapshot(.success(try snapshot([reporter(nil)])), from: computer, at: now)
        let connection = try XCTUnwrap(model.reporterConnection(for: session, on: computer.id, now: now))
        XCTAssertNil(connection.activity)
        XCTAssertEqual(model.unverifiedCount(on: computer.id, now: now), 0)
        XCTAssertTrue(model.activeCards.isEmpty)
        model.receiveSnapshot(.success(try snapshot(nil)), from: computer, at: now)
        XCTAssertNil(model.reporterConnection(for: session, on: computer.id, now: now))
        XCTAssertEqual(model.unverifiedCount(on: computer.id, now: now), 1)
    }

    func testFailedExpiredOfflineAndInactiveSnapshotsCannotClaimConnectivity() throws {
        let (model, computer, session, state) = fixture()
        let live = try snapshot([reporter()])
        model.receiveSnapshot(.success(live), from: computer, at: now)
        XCTAssertNil(model.reporterConnection(for: session, on: computer.id, now: now.addingTimeInterval(31)))
        XCTAssertNil(model.reporterConnection(for: session, on: computer.id, now: now.addingTimeInterval(-1)))
        model.receiveSnapshot(.failure(SSHTransportError.message("Disconnected")), from: computer, at: now)
        XCTAssertNil(model.reporterConnection(for: session, on: computer.id, now: now))
        model.receiveSnapshot(.success(live), from: computer, at: now)
        model.update(computers: [computer], states: [computer.id: state], isOnline: false)
        XCTAssertNil(model.reporterConnection(for: session, on: computer.id, now: now))
        model.update(computers: [computer], states: [computer.id: state], isOnline: true)
        XCTAssertNil(model.reporterConnection(for: session, on: computer.id, now: now))
        model.receiveSnapshot(.success(live), from: computer, at: now)
        model.setActive(false)
        XCTAssertNil(model.reporterConnection(for: session, on: computer.id, now: now))
    }

    func testReporterCannotCoverReusedSessionOrEditedComputer() throws {
        let (model, computer, session, state) = fixture()
        let live = try snapshot([reporter()])
        model.receiveSnapshot(.success(live), from: computer, at: now)
        for key in [\RemoteSession.created, \RemoteSession.serverStarted, \RemoteSession.serverPID] {
            var replacement = session
            replacement[keyPath: key] += 1
            var changed = state
            changed.sessions = [replacement]
            model.update(computers: [computer], states: [computer.id: changed], isOnline: true)
            XCTAssertNil(model.reporterConnection(for: replacement, on: computer.id, now: now))
            XCTAssertNil(model.reporterConnection(for: session, on: computer.id, now: now))
        }
        var changedComputer = computer
        changedComputer.port = 2
        model.update(computers: [changedComputer], states: [computer.id: state], isOnline: true)
        model.receiveSnapshot(.success(live), from: computer, at: now)
        XCTAssertNil(model.reporterConnection(for: session, on: computer.id, now: now))
    }

    func testInventoryFailureRequiresNewLiveProofAfterReconnect() throws {
        let (model, computer, session, state) = fixture()
        let live = try interactionSnapshot(request())
        model.receiveSnapshot(.success(live), from: computer, at: now)
        let card = try XCTUnwrap(model.activeCards.first)
        XCTAssertNil(model.staleReason(for: card.id, now: now))
        var failed = state
        failed.phase = .failed("Disconnected")
        model.update(computers: [computer], states: [computer.id: failed], isOnline: true)
        // A late snapshot cannot republish proof while inventory is unavailable.
        model.receiveSnapshot(.success(live), from: computer, at: now)
        model.update(computers: [computer], states: [computer.id: state], isOnline: true)
        XCTAssertNil(model.reporterConnection(for: session, on: computer.id, now: now))
        XCTAssertNotNil(model.staleReason(for: card.id, now: now))
        XCTAssertFalse(try XCTUnwrap(model.activeCards.first).canRespond)
        model.receiveSnapshot(.success(live), from: computer, at: now)
        XCTAssertNotNil(model.reporterConnection(for: session, on: computer.id, now: now))
        XCTAssertNil(model.staleReason(for: card.id, now: now))
    }

    func testFutureObservationCannotAuthorizeAnAnswer() throws {
        let (model, computer, _, state) = fixture()
        let future = Date().addingTimeInterval(60)
        model.receiveSnapshot(.success(try interactionSnapshot(request())), from: computer, at: future)
        let card = try XCTUnwrap(model.activeCards.first)
        XCTAssertNotNil(model.staleReason(for: card.id, now: future.addingTimeInterval(-1)))
        model.update(computers: [computer], states: [computer.id: state], isOnline: true)
        XCTAssertFalse(try XCTUnwrap(model.activeCards.first).canRespond)
    }

    func testInteractiveLaterDoesNotFollowReusedSessionOrDifferentPane() throws {
        let (model, computer, session, state) = fixture()
        let date = Date()
        model.receiveSnapshot(.success(try interactionSnapshot(request())), from: computer, at: date)
        let original = try XCTUnwrap(model.activeCards.first)
        model.snooze(original, now: date)
        for key in [\RemoteSession.created, \RemoteSession.serverStarted, \RemoteSession.serverPID] {
            var replacement = session
            replacement[keyPath: key] += 1
            var changed = state
            changed.sessions = [replacement]
            var next = request()
            next["sessionCreated"] = replacement.created
            next["serverStarted"] = replacement.serverStarted
            next["serverPID"] = replacement.serverPID
            model.update(computers: [computer], states: [computer.id: changed], isOnline: true)
            model.receiveSnapshot(.success(try interactionSnapshot(next)), from: computer, at: date)
            XCTAssertTrue(model.laterCards.isEmpty)
            XCTAssertNotEqual(try XCTUnwrap(model.activeCards.first).id, original.id)
        }
        var otherPane = request()
        otherPane["paneID"] = "%2"
        model.update(computers: [computer], states: [computer.id: state], isOnline: true)
        model.receiveSnapshot(.success(try interactionSnapshot(otherPane)), from: computer, at: date)
        XCTAssertTrue(model.laterCards.isEmpty)
        XCTAssertNotEqual(try XCTUnwrap(model.activeCards.first).id, original.id)
        model.restore(original, now: date)
    }

    func testInteractiveQuestionCannotHideSessionErrorFromAnotherPane() throws {
        let (model, computer, session, state) = fixture()
        var failedSession = session
        failedSession.status = .error
        var failed = state
        failed.sessions = [failedSession]
        model.update(computers: [computer], states: [computer.id: failed], isOnline: true)
        model.receiveSnapshot(.success(try interactionSnapshot(request())), from: computer, at: now)
        XCTAssertEqual(Set(model.activeCards.map(\.kind)), [.question, .error])
    }

    func testUnknownOrBusyPanePreventsFalseIdleCoverage() throws {
        let session = fixture().2
        var other = reporter(nil)
        other["instanceID"] = "22345678-1234-1234-1234-123456789abc"
        other["paneID"] = "%2"
        let mixed = try snapshot([reporter(), other])
        XCTAssertNotNil(mixed.reporterConnection(for: session))
        XCTAssertNil(mixed.reporterConnection(for: session)?.activity)
        for activity in ["working", "waiting"] {
            other["activity"] = activity
            XCTAssertEqual(try snapshot([reporter(), other]).reporterConnection(for: session)?.activity?.rawValue, activity)
        }
    }

    func testMalformedOrDuplicateReportersNeverEstablishCoverage() throws {
        for (key, value) in [("activity", "maybe"), ("paneID", "%1; kill-server"),
                             ("sessionID", "work"), ("instanceID", "invalid")] {
            var invalid = reporter()
            invalid[key] = value
            XCTAssertThrowsError(try snapshot([invalid]))
        }
        XCTAssertThrowsError(try snapshot([reporter(), reporter()]))
    }
}

final class AttentionCardPresentationTests: XCTestCase {
    func testRecentLinesDropPanePaddingWithoutRewritingText() {
        let pane = "old\n$ run   \t\nResult: ok      \n\n   \n"
        XCTAssertEqual(AttentionTerminalPreview.recentLines(pane, limit: 2), "$ run\nResult: ok")
        XCTAssertEqual(AttentionTerminalPreview.recentLines(pane, limit: 10), "old\n$ run\nResult: ok")
        XCTAssertEqual(AttentionTerminalPreview.recentLines("  \n\n", limit: 3), "")
        XCTAssertEqual(AttentionTerminalPreview.recentLines("  indented\n\nkept", limit: 3), "  indented\n\nkept")
        let wide = "first\n" + String(repeating: "x", count: 50) + "\n"
        XCTAssertEqual(AttentionTerminalPreview.recentLines(wide, limit: 8, maxCharacters: 20),
                       "…" + String(repeating: "x", count: 20))
        XCTAssertEqual(AttentionTerminalPreview.recentLines("short", limit: 8, maxCharacters: 20), "short")
    }
}
