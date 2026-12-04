import Foundation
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
