import Foundation
import XCTest
import Security
import Crypto
import NIOCore
import NIOPosix
import NIOSSH
@testable import Delux

final class SSHAuthenticationTests: XCTestCase {
    func testMissingPasswordRequiresVerifiedHost() throws {
        try withLoop { loop in
            let key = try hostKey(byte: 11)
            var computer = fixture(authentication: .password)
            defer { try? CredentialStore.delete(for: computer.id) }
            let untrusted = SSHAuthenticationDelegate(computer: computer)
            assertCredentialsBlocked(untrusted, loop: loop)
            XCTAssertThrowsError(try validate(key, delegate: untrusted, loop: loop)) { error in
                guard case HostKeyError.unknown = error else { return XCTFail("Expected explicit host trust, got \(error)") }
            }
            assertCredentialsBlocked(untrusted, loop: loop)

            computer.hostKeyFingerprint = fingerprint(key)
            let trusted = SSHAuthenticationDelegate(computer: computer)
            try validate(key, delegate: trusted, loop: loop)
            XCTAssertThrowsError(try offer(trusted, methods: .password, loop: loop)) { error in
                XCTAssertEqual(error as? SSHAuthenticationError, .missingPassword)
                XCTAssertEqual((error as? SSHAuthenticationError)?.canSignInWithPassword, true)
            }
            XCTAssertThrowsError(try CredentialStore.password(for: computer.id)) { error in
                XCTAssertEqual(error as? SSHAuthenticationError, .missingPassword)
            }
        }
    }

    func testMissingPasswordDoesNotCountAsOfferedCredential() throws {
        try withLoop { loop in
            let key = try hostKey(byte: 12)
            var computer = fixture(authentication: .password)
            computer.hostKeyFingerprint = fingerprint(key)
            defer { try? CredentialStore.delete(for: computer.id) }
            let delegate = SSHAuthenticationDelegate(computer: computer)
            try validate(key, delegate: delegate, loop: loop)
            XCTAssertThrowsError(try offer(delegate, methods: .password, loop: loop)) { error in
                XCTAssertEqual(error as? SSHAuthenticationError, .missingPassword)
            }
            try CredentialStore.setPassword("new-password", for: computer.id)
            let offered = try XCTUnwrap(offer(delegate, methods: .password, loop: loop))
            guard case .password(let password) = offered.offer else { return XCTFail("Expected a password offer") }
            XCTAssertEqual(password.password, "new-password")
        }
    }

    func testPasswordIsRejectedOnlyOnPeerRechallenge() throws {
        try withLoop { loop in
            let key = try hostKey(byte: 13)
            var computer = fixture(authentication: .password)
            computer.hostKeyFingerprint = fingerprint(key)
            try CredentialStore.setPassword("saved-password", for: computer.id)
            defer { try? CredentialStore.delete(for: computer.id) }
            let delegate = SSHAuthenticationDelegate(computer: computer)
            try validate(key, delegate: delegate, loop: loop)
            let offered = try XCTUnwrap(offer(delegate, methods: .all, loop: loop))
            XCTAssertEqual(offered.username, computer.username)
            guard case .password(let password) = offered.offer else { return XCTFail("Expected a password offer") }
            XCTAssertEqual(password.password, "saved-password")
            XCTAssertThrowsError(try offer(delegate, methods: .password, loop: loop)) { error in
                XCTAssertEqual(error as? SSHAuthenticationError, .rejected(passwordSupported: true))
                XCTAssertEqual((error as? SSHAuthenticationError)?.canSignInWithPassword, true)
            }
            XCTAssertEqual(try CredentialStore.password(for: computer.id), "saved-password")
        }
    }

    func testUnavailableMethodUsesAdvertisedPasswordSupport() throws {
        try withLoop { loop in
            let key = try hostKey(byte: 14)
            let cases: [(AuthenticationKind, NIOSSHAvailableUserAuthenticationMethods, Bool)] = [
                (.password, .publicKey, false),
                (.key, .password, true),
                (.key, [], false)
            ]
            for (authentication, methods, passwordSupported) in cases {
                var computer = fixture(authentication: authentication)
                computer.hostKeyFingerprint = fingerprint(key)
                defer { try? CredentialStore.delete(for: computer.id) }
                let delegate = SSHAuthenticationDelegate(computer: computer)
                try validate(key, delegate: delegate, loop: loop)
                XCTAssertThrowsError(try offer(delegate, methods: methods, loop: loop)) { error in
                    XCTAssertEqual(error as? SSHAuthenticationError, .unsupportedMethod(passwordSupported: passwordSupported))
                    XCTAssertEqual((error as? SSHAuthenticationError)?.canSignInWithPassword, passwordSupported)
                }
                XCTAssertEqual(SecItemCopyMatching(keychainQuery(computer.id, kind: "ed25519") as CFDictionary, nil), errSecItemNotFound)
            }
        }
    }

    func testSavedKeyRemainsSelectedAndRejectionReportsPasswordSupport() throws {
        try withLoop { loop in
            let key = try hostKey(byte: 15)
            var computer = fixture(authentication: .key)
            computer.hostKeyFingerprint = fingerprint(key)
            let savedPublicKey = try CredentialStore.publicKey(for: computer.id)
            try CredentialStore.setPassword("unused-password", for: computer.id)
            defer { try? CredentialStore.delete(for: computer.id) }
            let advertisedMethods: [NIOSSHAvailableUserAuthenticationMethods] = [.all, .publicKey]
            for methods in advertisedMethods {
                let delegate = SSHAuthenticationDelegate(computer: computer)
                try validate(key, delegate: delegate, loop: loop)
                let offered = try XCTUnwrap(offer(delegate, methods: methods, loop: loop))
                XCTAssertEqual(offered.username, computer.username)
                guard case .privateKey(let privateKey) = offered.offer else { return XCTFail("Saved SSH key was not selected") }
                XCTAssertEqual(String(openSSHPublicKey: privateKey.publicKey) + " delux-iphone", savedPublicKey)
                XCTAssertThrowsError(try offer(delegate, methods: methods, loop: loop)) { error in
                    XCTAssertEqual(error as? SSHAuthenticationError, .rejected(passwordSupported: methods.contains(.password)))
                    XCTAssertEqual((error as? SSHAuthenticationError)?.canSignInWithPassword, methods.contains(.password))
                }
            }
            XCTAssertEqual(try CredentialStore.publicKey(for: computer.id), savedPublicKey)
            XCTAssertEqual(try CredentialStore.password(for: computer.id), "unused-password")
        }
    }

    func testUnknownAndChangedHostKeysBlockBothCredentialKinds() throws {
        try withLoop { loop in
            let key = try hostKey(byte: 16)
            let wrongKey = try hostKey(byte: 17)
            for authentication in [AuthenticationKind.password, .key] {
                var computer = fixture(authentication: authentication)
                let savedPublicKey = try CredentialStore.publicKey(for: computer.id)
                try CredentialStore.setPassword("saved-password", for: computer.id)
                defer { try? CredentialStore.delete(for: computer.id) }
                let untrusted = SSHAuthenticationDelegate(computer: computer)
                XCTAssertThrowsError(try validate(key, delegate: untrusted, loop: loop)) { error in
                    guard case HostKeyError.unknown(let received) = error else { return XCTFail("Expected explicit host trust, got \(error)") }
                    XCTAssertEqual(received, self.fingerprint(key))
                }
                assertCredentialsBlocked(untrusted, loop: loop)

                computer.hostKeyFingerprint = fingerprint(key)
                let trusted = SSHAuthenticationDelegate(computer: computer)
                XCTAssertThrowsError(try validate(wrongKey, delegate: trusted, loop: loop)) { error in
                    guard case HostKeyError.changed(let expected, let received) = error else { return XCTFail("Expected a changed host key, got \(error)") }
                    XCTAssertEqual(expected, self.fingerprint(key))
                    XCTAssertEqual(received, self.fingerprint(wrongKey))
                }
                assertCredentialsBlocked(trusted, loop: loop)
                try validate(key, delegate: trusted, loop: loop)
                XCTAssertNotNil(try offer(trusted, methods: .all, loop: loop))
                XCTAssertThrowsError(try validate(wrongKey, delegate: trusted, loop: loop))
                assertCredentialsBlocked(trusted, loop: loop)
                XCTAssertEqual(try CredentialStore.publicKey(for: computer.id), savedPublicKey)
                XCTAssertEqual(try CredentialStore.password(for: computer.id), "saved-password")
            }
        }
    }

    func testMalformedKeychainPasswordIsNotMissingOrRejected() throws {
        try withLoop { loop in
            let key = try hostKey(byte: 18)
            var computer = fixture(authentication: .password)
            computer.hostKeyFingerprint = fingerprint(key)
            var item = keychainQuery(computer.id, kind: "password")
            item[kSecValueData as String] = Data([0xFF])
            item[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
            XCTAssertEqual(SecItemAdd(item as CFDictionary, nil), errSecSuccess)
            defer { try? CredentialStore.delete(for: computer.id) }
            XCTAssertThrowsError(try CredentialStore.password(for: computer.id)) { error in
                XCTAssertFalse(error is SSHAuthenticationError)
            }
            let delegate = SSHAuthenticationDelegate(computer: computer)
            try validate(key, delegate: delegate, loop: loop)
            XCTAssertThrowsError(try offer(delegate, methods: .password, loop: loop)) { error in
                XCTAssertFalse(error is SSHAuthenticationError)
            }
            try CredentialStore.setPassword("repaired-password", for: computer.id)
            let offered = try XCTUnwrap(offer(delegate, methods: .password, loop: loop))
            guard case .password(let password) = offered.offer else { return XCTFail("Expected a password offer") }
            XCTAssertEqual(password.password, "repaired-password")
        }
    }

    func testNetworkAndTimeoutFailuresRemainTransportErrorsAfterCredentialOffer() throws {
        try withLoop { loop in
            let key = try hostKey(byte: 19)
            var computer = fixture(authentication: .password)
            computer.hostKeyFingerprint = fingerprint(key)
            try CredentialStore.setPassword("saved-password", for: computer.id)
            defer { try? CredentialStore.delete(for: computer.id) }
            let failures: [Error] = [ChannelError.eof, SSHTransportError.message("SSH connection timed out.")]
            for failure in failures {
                let delegate = SSHAuthenticationDelegate(computer: computer)
                try validate(key, delegate: delegate, loop: loop)
                XCTAssertNotNil(try offer(delegate, methods: .password, loop: loop))
                let promise = loop.makePromise(of: Void.self)
                let handler = SSHAuthenticationHandler(promise: promise)
                loop.execute {
                    handler.fail(failure)
                    handler.fail(SSHAuthenticationError.rejected(passwordSupported: true))
                }
                XCTAssertThrowsError(try promise.futureResult.wait()) { error in
                    XCTAssertFalse(error is SSHAuthenticationError)
                    XCTAssertEqual(error.localizedDescription, failure.localizedDescription)
                }
                let selected = SSHRoutePlan.failure(preferred: failure, fallback: failure)
                XCTAssertFalse(selected is SSHAuthenticationError)
                XCTAssertEqual(selected.localizedDescription, failure.localizedDescription)
            }
        }
    }

    func testUnavailablePasswordAfterOfferDoesNotInvitePasswordRetry() throws {
        try withLoop { loop in
            let key = try hostKey(byte: 20)
            var computer = fixture(authentication: .password)
            computer.hostKeyFingerprint = fingerprint(key)
            try CredentialStore.setPassword("saved-password", for: computer.id)
            defer { try? CredentialStore.delete(for: computer.id) }
            let delegate = SSHAuthenticationDelegate(computer: computer)
            try validate(key, delegate: delegate, loop: loop)
            XCTAssertNotNil(try offer(delegate, methods: .all, loop: loop))
            XCTAssertThrowsError(try offer(delegate, methods: .publicKey, loop: loop)) { error in
                XCTAssertEqual(error as? SSHAuthenticationError, .unsupportedMethod(passwordSupported: false))
                XCTAssertEqual((error as? SSHAuthenticationError)?.canSignInWithPassword, false)
            }
        }
    }

    func testRouteFailuresPreserveAuthenticationAheadOfNetworkErrors() {
        let network = ChannelError.eof
        for authentication in [SSHAuthenticationError.missingPassword, .rejected(passwordSupported: true), .unsupportedMethod(passwordSupported: false)] {
            XCTAssertEqual(SSHRoutePlan.failure(preferred: authentication, fallback: network) as? SSHAuthenticationError, authentication)
            XCTAssertEqual(SSHRoutePlan.failure(preferred: network, fallback: authentication) as? SSHAuthenticationError, authentication)
            XCTAssertEqual(SSHRoutePlan.failure(preferred: authentication, fallback: nil) as? SSHAuthenticationError, authentication)
        }
    }

    func testRouteFailuresPreserveUnknownHostAheadOfAuthenticationAndNetworkErrors() {
        let unknown = HostKeyError.unknown(fingerprint: "SHA256:untrusted")
        let others: [Error] = [ChannelError.eof, SSHAuthenticationError.missingPassword]
        for other in others {
            for selected in [SSHRoutePlan.failure(preferred: unknown, fallback: other), SSHRoutePlan.failure(preferred: other, fallback: unknown)] {
                guard case HostKeyError.unknown(let fingerprint) = selected else { return XCTFail("Lost explicit host trust error") }
                XCTAssertEqual(fingerprint, "SHA256:untrusted")
            }
        }
    }

    func testRouteFailuresNeverHideChangedHostKeyBehindAnotherFailure() {
        let changed = HostKeyError.changed(expected: "SHA256:pinned", received: "SHA256:changed")
        let others: [Error] = [ChannelError.eof, SSHTransportError.message("SSH connection timed out."), SSHAuthenticationError.rejected(passwordSupported: true), HostKeyError.unknown(fingerprint: "SHA256:unknown")]
        for other in others {
            for selected in [SSHRoutePlan.failure(preferred: changed, fallback: other), SSHRoutePlan.failure(preferred: other, fallback: changed)] {
                guard case HostKeyError.changed(let expected, let received) = selected else { return XCTFail("Lost host-key mismatch") }
                XCTAssertEqual(expected, "SHA256:pinned")
                XCTAssertEqual(received, "SHA256:changed")
            }
        }
    }

    private func fixture(authentication: AuthenticationKind) -> Computer {
        Computer(name: "auth fixture", hostname: "auth-fixture.invalid", username: "fixture", authentication: authentication)
    }

    private func withLoop(_ body: (EventLoop) throws -> Void) throws {
        let group = MultiThreadedEventLoopGroup(numberOfThreads: 1)
        defer { try? group.syncShutdownGracefully() }
        try body(group.next())
    }

    private func hostKey(byte: UInt8) throws -> NIOSSHPublicKey {
        NIOSSHPrivateKey(ed25519Key: try Curve25519.Signing.PrivateKey(rawRepresentation: Data(repeating: byte, count: 32))).publicKey
    }

    private func fingerprint(_ key: NIOSSHPublicKey) -> String {
        let encoded = String(openSSHPublicKey: key).split(separator: " ")[1]
        let wire = Data(base64Encoded: String(encoded))!
        return "SHA256:" + Data(SHA256.hash(data: wire)).base64EncodedString().replacingOccurrences(of: "=", with: "")
    }

    private func validate(_ key: NIOSSHPublicKey, delegate: SSHAuthenticationDelegate, loop: EventLoop) throws {
        let promise = loop.makePromise(of: Void.self)
        loop.execute { delegate.validateHostKey(hostKey: key, validationCompletePromise: promise) }
        try promise.futureResult.wait()
    }

    private func offer(_ delegate: SSHAuthenticationDelegate, methods: NIOSSHAvailableUserAuthenticationMethods, loop: EventLoop) throws -> NIOSSHUserAuthenticationOffer? {
        let promise = loop.makePromise(of: NIOSSHUserAuthenticationOffer?.self)
        loop.execute { delegate.nextAuthenticationType(availableMethods: methods, nextChallengePromise: promise) }
        return try promise.futureResult.wait()
    }

    private func assertCredentialsBlocked(_ delegate: SSHAuthenticationDelegate, loop: EventLoop, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertThrowsError(try offer(delegate, methods: .all, loop: loop), file: file, line: line) { error in
            XCTAssertFalse(error is SSHAuthenticationError, file: file, line: line)
            XCTAssertEqual(error.localizedDescription, "SSH credentials blocked until the server key is verified.", file: file, line: line)
        }
    }

    private func keychainQuery(_ id: UUID, kind: String) -> [String: Any] {
        [kSecClass as String: kSecClassGenericPassword,
         kSecAttrService as String: "sh.delux.ios.ssh",
         kSecAttrAccount as String: "\(id.uuidString).\(kind)",
         kSecAttrSynchronizable as String: false]
    }
}
