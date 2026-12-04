import Foundation
import XCTest
@testable import Delux

@MainActor
final class ConnectionFlowTests: XCTestCase {
    private func fixture(_ computers: [Computer] = []) throws -> (URL, ComputerStore, AppModel) {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let store = ComputerStore(url: root.appendingPathComponent("computers.json"))
        try store.save(computers)
        return (root, store, AppModel(store: store))
    }

    private func candidate(_ host: String = "127.0.0.1", port: Int = 1, id: String = "nearby") -> NearbyComputer {
        NearbyComputer(id: id, name: "Laptop", address: SSHAddress(hostname: host, port: port))
    }

    private func assertMissingPassword(_ id: UUID, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertThrowsError(try CredentialStore.password(for: id), file: file, line: line) {
            XCTAssertEqual($0 as? SSHAuthenticationError, .missingPassword, file: file, line: line)
        }
    }

    func testNewComputersUsePasswordsButSavedKeysKeepTheirAuthentication() throws {
        XCTAssertEqual(Computer(name: "New", hostname: "new.local", username: "user").authentication, .password)
        let id = UUID()
        let json = """
        {"id":"\(id.uuidString)","name":"Saved","hostname":"saved.local","port":22,"username":"user","authentication":"key","hostKeyFingerprint":"SHA256:saved"}
        """
        let saved = try JSONDecoder().decode(Computer.self, from: Data(json.utf8))
        XCTAssertEqual(saved.authentication, .key)
        XCTAssertEqual(saved.hostKeyFingerprint, "SHA256:saved")
        XCTAssertEqual(try JSONDecoder().decode(Computer.self, from: JSONEncoder().encode(saved)), saved)
    }

    func testDiscoveryExcludesOnlySavedEndpointsAndDoesNotMergeNamesOrPorts() {
        let saved = Computer(name: "Laptop", hostname: "LAPTOP.local.", username: "user", authentication: .key,
                             lanAddress: SSHAddress(hostname: "192.0.2.1", port: 2222))
        let canonical = candidate("laptop.local", port: 22, id: "canonical")
        let lan = candidate("192.0.2.1", port: 2222, id: "lan")
        let otherPort = candidate("laptop.local", port: 2222, id: "other-port")
        let otherHost = candidate("another.local", port: 22, id: "same-name")
        let differentAdvertisement = candidate("another.local", port: 22, id: "distinct-advertisement")
        let candidates = [canonical, lan, otherPort, otherHost, differentAdvertisement]
        XCTAssertEqual(NearbyComputer.unsaved(candidates, among: []), candidates)
        XCTAssertEqual(NearbyComputer.unsaved(candidates, among: [saved]),
                       [otherPort, otherHost, differentAdvertisement])
    }

    func testCancelNewSignInDoesNotSaveComputerOrCredentials() throws {
        let (root, store, model) = try fixture()
        defer { try? FileManager.default.removeItem(at: root) }
        model.requestSignIn(for: candidate())
        let prompt = try XCTUnwrap(model.signInPrompt)
        defer { try? CredentialStore.delete(for: prompt.computer.id) }
        XCTAssertTrue(model.computers.isEmpty)
        assertMissingPassword(prompt.computer.id)
        model.cancelSignIn(prompt)
        XCTAssertNil(model.signInPrompt)
        XCTAssertThrowsError(try model.submitSignIn(prompt, username: "user", password: "not-saved")) {
            XCTAssertEqual($0 as? SignInError, .stale)
        }
        XCTAssertTrue(model.computers.isEmpty)
        XCTAssertTrue(try store.load().isEmpty)
        assertMissingPassword(prompt.computer.id)
    }

    func testCancelSavedKeySignInLeavesBothCredentialsAndConfigurationUnchanged() throws {
        let computer = Computer(name: "Saved", hostname: "127.0.0.1", port: 1, username: "user", authentication: .key,
                                hostKeyFingerprint: "SHA256:saved")
        let (root, store, model) = try fixture([computer])
        defer {
            try? CredentialStore.delete(for: computer.id)
            try? FileManager.default.removeItem(at: root)
        }
        let publicKey = try CredentialStore.publicKey(for: computer.id)
        try CredentialStore.setPassword("old-password", for: computer.id)
        model.requestSignIn(for: computer, after: .rejected(passwordSupported: true))
        let prompt = try XCTUnwrap(model.signInPrompt)
        model.cancelSignIn(prompt)
        XCTAssertEqual(model.computers, [computer])
        XCTAssertEqual(try store.load(), [computer])
        XCTAssertEqual(try CredentialStore.password(for: computer.id), "old-password")
        XCTAssertEqual(try CredentialStore.publicKey(for: computer.id), publicKey)
    }

    func testEditedOrRevertedConfigurationAndNewCredentialsInvalidateSignIn() throws {
        let computer = Computer(name: "Saved", hostname: "127.0.0.1", port: 1, username: "user", authentication: .password)
        let (root, store, model) = try fixture([computer])
        defer {
            model.scenePhaseChanged(.background)
            try? CredentialStore.delete(for: computer.id)
            try? FileManager.default.removeItem(at: root)
        }
        try CredentialStore.setPassword("original", for: computer.id)
        for change in 0..<3 {
            model.requestSignIn(for: computer, after: .missingPassword)
            let prompt = try XCTUnwrap(model.signInPrompt)
            var edited = computer
            if change == 0 { edited.name = "Renamed" }
            if change == 1 { edited.port = 2 }
            try model.update(edited, credentialsChanged: change == 2)
            try model.update(computer)
            model.scenePhaseChanged(.background)
            XCTAssertThrowsError(try model.submitSignIn(prompt, username: "other", password: "stale")) {
                XCTAssertEqual($0 as? SignInError, .stale)
            }
            XCTAssertEqual(try CredentialStore.password(for: computer.id), "original")
            XCTAssertEqual(try store.load(), [computer])
        }
    }

    func testDeletedComputerCannotBeRecreatedBySignIn() throws {
        let computer = Computer(name: "Saved", hostname: "127.0.0.1", port: 1, username: "user")
        let (root, store, model) = try fixture([computer])
        defer {
            try? CredentialStore.delete(for: computer.id)
            try? FileManager.default.removeItem(at: root)
        }
        model.requestSignIn(for: computer, after: .missingPassword)
        let prompt = try XCTUnwrap(model.signInPrompt)
        try model.delete(computer.id)
        XCTAssertThrowsError(try model.submitSignIn(prompt, username: "user", password: "stale")) {
            XCTAssertEqual($0 as? SignInError, .stale)
        }
        XCTAssertTrue(try store.load().isEmpty)
        assertMissingPassword(computer.id)
    }

    func testOlderPromptCannotSubmitOrCancelItsReplacement() throws {
        let (root, _, model) = try fixture()
        defer { try? FileManager.default.removeItem(at: root) }
        model.requestSignIn(for: candidate())
        let first = try XCTUnwrap(model.signInPrompt)
        model.requestSignIn(for: candidate(port: 2, id: "second"))
        let second = try XCTUnwrap(model.signInPrompt)
        defer {
            try? CredentialStore.delete(for: first.computer.id)
            try? CredentialStore.delete(for: second.computer.id)
        }
        model.cancelSignIn(first)
        XCTAssertEqual(model.signInPrompt?.id, second.id)
        XCTAssertThrowsError(try model.submitSignIn(first, username: "user", password: "stale")) {
            XCTAssertEqual($0 as? SignInError, .stale)
        }
        assertMissingPassword(first.computer.id)
        assertMissingPassword(second.computer.id)
    }

    func testNewSignInCannotTakeOverAnEndpointSavedWhileItWasOpen() throws {
        let (root, store, model) = try fixture()
        defer { try? FileManager.default.removeItem(at: root) }
        model.requestSignIn(for: candidate())
        let prompt = try XCTUnwrap(model.signInPrompt)
        let saved = Computer(name: "Existing identity", hostname: "127.0.0.1", port: 1, username: "other", authentication: .key)
        defer {
            model.scenePhaseChanged(.background)
            try? CredentialStore.delete(for: prompt.computer.id)
            try? CredentialStore.delete(for: saved.id)
        }
        try model.add(saved)
        model.scenePhaseChanged(.background)
        XCTAssertThrowsError(try model.submitSignIn(prompt, username: "user", password: "stale")) {
            XCTAssertEqual($0 as? SignInError, .stale)
        }
        XCTAssertEqual(try store.load(), [saved])
        assertMissingPassword(prompt.computer.id)
        assertMissingPassword(saved.id)
    }

    func testPasswordSignInIsOfferedOnlyWhenTheServerSupportsIt() throws {
        let computer = Computer(name: "Saved", hostname: "127.0.0.1", port: 1, username: "user", authentication: .key)
        let (root, _, model) = try fixture([computer])
        defer { try? FileManager.default.removeItem(at: root) }
        for error in [SSHAuthenticationError.rejected(passwordSupported: false), .unsupportedMethod(passwordSupported: false)] {
            model.requestSignIn(for: computer, after: error)
            XCTAssertNil(model.signInPrompt)
        }
        for error in [SSHAuthenticationError.missingPassword, .rejected(passwordSupported: true), .unsupportedMethod(passwordSupported: true)] {
            model.requestSignIn(for: computer, after: error)
            let prompt = try XCTUnwrap(model.signInPrompt)
            XCTAssertEqual(prompt.computer.authentication, .key)
            model.cancelSignIn(prompt)
        }
        XCTAssertEqual(model.computer(computer.id)?.authentication, .key)
    }

    func testExplicitSignInSwitchesSavedKeyWithoutDeletingItOrChangingTrustOrRoute() throws {
        let computer = Computer(name: "Saved", hostname: "127.0.0.1", port: 1, username: "old-user", authentication: .key,
                                hostKeyFingerprint: "SHA256:saved", lanAddress: SSHAddress(hostname: "127.0.0.1", port: 2))
        let (root, store, model) = try fixture([computer])
        defer {
            model.scenePhaseChanged(.background)
            model.closeTerminal()
            try? CredentialStore.delete(for: computer.id)
            try? FileManager.default.removeItem(at: root)
        }
        let publicKey = try CredentialStore.publicKey(for: computer.id)
        let session = RemoteSession(id: "$1", name: "work", windows: 1, serverPID: 10, serverStarted: 20, created: 30, status: nil)
        model.open(session, on: computer)
        let route = model.terminal?.route
        let browseRequest = model.browseRequest
        model.requestSignIn(for: computer, after: .rejected(passwordSupported: true))
        let prompt = try XCTUnwrap(model.signInPrompt)
        XCTAssertEqual(model.computer(computer.id)?.authentication, .key)
        try model.submitSignIn(prompt, username: " new-user ", password: "new-password")
        model.scenePhaseChanged(.background)
        var expected = computer
        expected.username = "new-user"
        expected.authentication = .password
        XCTAssertEqual(try store.load(), [expected])
        XCTAssertEqual(model.terminal?.computer, expected)
        XCTAssertEqual(model.terminal?.route, route)
        XCTAssertNotEqual(model.browseRequest, browseRequest)
        XCTAssertNil(model.signInPrompt)
        XCTAssertEqual(try CredentialStore.password(for: computer.id), "new-password")
        XCTAssertEqual(try CredentialStore.publicKey(for: computer.id), publicKey)
    }

    func testNewSignInSavesAddressButRequiresExplicitHostTrust() throws {
        let (root, store, model) = try fixture()
        defer { try? FileManager.default.removeItem(at: root) }
        model.requestSignIn(for: candidate())
        let prompt = try XCTUnwrap(model.signInPrompt)
        defer {
            model.scenePhaseChanged(.background)
            try? CredentialStore.delete(for: prompt.computer.id)
        }
        try model.submitSignIn(prompt, username: "user", password: "secret")
        model.scenePhaseChanged(.background)
        let saved = try XCTUnwrap(model.computer(prompt.computer.id))
        XCTAssertEqual(saved.hostname, "127.0.0.1")
        XCTAssertEqual(saved.port, 1)
        XCTAssertEqual(saved.authentication, .password)
        XCTAssertNil(saved.hostKeyFingerprint)
        XCTAssertEqual(try CredentialStore.password(for: saved.id), "secret")
        let hostPrompt = HostKeyPrompt(computer: saved, fingerprint: "SHA256:verified-out-of-band")
        model.hostKeyPrompt = hostPrompt
        try model.trustHostKey(hostPrompt)
        model.scenePhaseChanged(.background)
        XCTAssertEqual(try store.load().first?.hostKeyFingerprint, "SHA256:verified-out-of-band")
        XCTAssertNil(model.hostKeyPrompt)
    }

    func testMissingSignInFieldsDoNotWriteCredentialsOrConfiguration() throws {
        let (root, store, model) = try fixture()
        defer { try? FileManager.default.removeItem(at: root) }
        model.requestSignIn(for: candidate())
        let prompt = try XCTUnwrap(model.signInPrompt)
        defer { try? CredentialStore.delete(for: prompt.computer.id) }
        XCTAssertThrowsError(try model.submitSignIn(prompt, username: "  ", password: "secret")) {
            XCTAssertEqual($0 as? SignInError, .missingUsername)
        }
        XCTAssertThrowsError(try model.submitSignIn(prompt, username: "user", password: "")) {
            XCTAssertEqual($0 as? SignInError, .missingPassword)
        }
        XCTAssertTrue(try store.load().isEmpty)
        assertMissingPassword(prompt.computer.id)
    }

    func testTypedAuthenticationFailuresDoNotBecomeNetworkRetriesOrHostTrust() {
        for error in [SSHAuthenticationError.missingPassword, .rejected(passwordSupported: true),
                      .rejected(passwordSupported: false), .unsupportedMethod(passwordSupported: true)] {
            let phase = ConnectionPhase.failure(error)
            XCTAssertEqual(phase, .authenticationRequired(error))
            XCTAssertFalse(phase.canRefreshAutomatically)
        }
        let network = ConnectionPhase.failure(URLError(.timedOut))
        guard case .failed = network else { return XCTFail("A network failure must not request credentials") }
        XCTAssertTrue(network.canRefreshAutomatically)
        let misleadingMessage = ConnectionPhase.failure(SSHTransportError.message("Password rejected during network failure"))
        guard case .failed = misleadingMessage else { return XCTFail("Error text must not decide authentication state") }
        let unknown = ConnectionPhase.failure(HostKeyError.unknown(fingerprint: "SHA256:new"))
        XCTAssertEqual(unknown, .hostKeyUnknown(fingerprint: "SHA256:new"))
        XCTAssertFalse(unknown.canRefreshAutomatically)
        let changed = ConnectionPhase.failure(HostKeyError.changed(expected: "old", received: "new"))
        XCTAssertEqual(changed, .hostKeyChanged(expected: "old", received: "new"))
        XCTAssertFalse(changed.canRefreshAutomatically)
    }
}
