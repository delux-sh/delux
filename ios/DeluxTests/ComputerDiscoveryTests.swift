import Foundation
import Observation
import XCTest
@testable import Delux

@MainActor
final class ComputerDiscoveryTests: XCTestCase {
    private func node(_ id: String, ip: String, online: Bool = true, os: String = "linux",
                      user: Int = 7, extra: [String: Any] = [:]) -> [String: Any] {
        var value: [String: Any] = ["ID": id, "DNSName": "\(id).tail.test.", "HostName": id,
                                    "OS": os, "Online": online, "UserID": user, "TailscaleIPs": [ip]]
        value.merge(extra) { _, new in new }
        return value
    }

    private func inventory(_ peers: [[String: Any]], own: [String: Any] = ["UserID": 7]) throws -> Data {
        try JSONSerialization.data(withJSONObject: [
            "BackendState": "Running", "Self": own,
            "Peer": Dictionary(uniqueKeysWithValues: peers.enumerated().map { (String($0.offset), $0.element) })
        ])
    }

    private func source(_ name: String = "Source") -> Computer {
        Computer(name: name, hostname: "source.example", username: "owner", hostKeyFingerprint: "SHA256:pinned")
    }

    private func searchFinished(_ discovery: TrustedComputerDiscovery) -> XCTestExpectation {
        let finished = expectation(description: "Discovery finishes")
        withObservationTracking {
            _ = discovery.isSearching
        } onChange: {
            finished.fulfill()
        }
        return finished
    }

    func testOnlyOnlineSameOwnerSSHComputersAreSuggested() throws {
        let data = try inventory([
            node("linux", ip: "100.64.0.1"),
            node("mac", ip: "100.64.0.2", os: "macOS"),
            node("offline", ip: "100.64.0.3", online: false),
            node("phone", ip: "100.64.0.4", os: "iOS"),
            node("windows", ip: "100.64.0.5", os: "windows"),
            node("other-owner", ip: "100.64.0.6", user: 8),
            node("shared", ip: "100.64.0.7", extra: ["ShareeNode": true]),
            node("tagged", ip: "100.64.0.8", extra: ["Tags": ["tag:server"]]),
            node("unknown-online", ip: "100.64.0.9", extra: ["Online": NSNull()])
        ])
        XCTAssertEqual(try TailnetDiscovery.parse(data).map(\.name), ["linux", "mac"])
    }

    func testRequiresRunningStatusAndRejectsMalformedInventories() {
        for text in ["not JSON", "[]", "{}", "{\"BackendState\":\"Stopped\"}",
                     "{\"BackendState\":\"Running\",\"Peer\":[]}",
                     "{\"BackendState\":\"Running\",\"Peer\":{\"a\":{\"Online\":\"yes\"}}}",
                     "{\"BackendState\":\"Running\",\"Peer\":{\"a\":{\"TailscaleIPs\":[1]}}}"] {
            XCTAssertThrowsError(try TailnetDiscovery.parse(Data(text.utf8)), text)
        }
        XCTAssertThrowsError(try TailnetDiscovery.parse(Data(repeating: 32, count: 8 * 1024 * 1024 + 1)))
    }

    func testUsesTailnetIPsWithoutTrustingNamesOrPublicAddresses() throws {
        let data = try inventory([
            node("dual", ip: "100.70.0.1", extra: ["TailscaleIPs": ["fd7a:115c:a1e0::1", "100.70.0.1"]]),
            node("v6", ip: "fd7a:115c:a1e0:0:0:0:0:2"),
            node("public", ip: "8.8.8.8"),
            node("lan", ip: "192.168.1.1"),
            node("loopback", ip: "::1"),
            node("outside", ip: "100.128.0.1"),
            node("name-only", ip: "trusted.example"),
            node("missing", ip: "100.70.0.2", extra: ["TailscaleIPs": []])
        ])
        let computers = try TailnetDiscovery.parse(data)
        XCTAssertEqual(computers.map(\.address.hostname), ["100.70.0.1", "fd7a:115c:a1e0::2"])
        XCTAssertTrue(computers.allSatisfy { $0.address.port == 22 })
    }

    func testSavedSourceIsExcludedAndPeerIdentitiesAndEndpointsAreDeduplicated() throws {
        let own = node("self", ip: "100.64.0.1", os: "macOS")
        let data = try inventory([
            own,
            node("self", ip: "100.64.0.2"),
            node("same-endpoint", ip: "100.64.0.1"),
            node("v6", ip: "fd7a:115c:a1e0::3"),
            node("v6-other", ip: "fd7a:115c:a1e0:0:0:0:0:3"),
            node("unique", ip: "100.64.0.4")
        ], own: own)
        let computers = try TailnetDiscovery.parse(data)
        XCTAssertEqual(computers.map(\.name), ["unique", "v6"])
        XCTAssertEqual(computers.map(\.address.hostname), ["100.64.0.4", "fd7a:115c:a1e0::3"])
    }

    func testTaggedOrUnknownSourceOwnerCannotIntroducePeers() throws {
        let peers = [node("peer", ip: "100.64.0.1")]
        XCTAssertEqual(try TailnetDiscovery.parse(inventory(peers, own: [:])), [])
        XCTAssertEqual(try TailnetDiscovery.parse(inventory(peers, own: ["UserID": 7, "Tags": ["tag:server"]])), [])
    }

    func testUnpinnedSourcesNeverLoadAndEmptySourcesClearResults() async throws {
        var loaded: [Computer] = []
        let data = try inventory([node("peer", ip: "100.64.0.1")])
        let discovery = TrustedComputerDiscovery { computer in loaded.append(computer); return data }
        var untrusted = source("Untrusted")
        untrusted.hostKeyFingerprint = nil
        var emptyPin = source("Empty pin")
        emptyPin.hostKeyFingerprint = ""
        discovery.refresh([untrusted, emptyPin])
        XCTAssertFalse(discovery.isSearching)
        XCTAssertTrue(loaded.isEmpty)
        let trusted = source()
        discovery.refresh([untrusted, trusted])
        await fulfillment(of: [searchFinished(discovery)], timeout: 1)
        XCTAssertEqual(loaded, [trusted])
        XCTAssertEqual(discovery.computers.first?.sourceName, trusted.name)
        discovery.refresh([])
        XCTAssertEqual(discovery.computers, [])
        XCTAssertNil(discovery.error)
        XCTAssertFalse(discovery.isSearching)
    }

    func testRateLimitForceAndSourceRemovalPreserveOtherResults() async throws {
        let a = source("A"), b = source("B")
        var calls: [UUID: Int] = [:]
        let first = try inventory([node("a", ip: "100.64.0.1")])
        let second = try inventory([node("b", ip: "100.64.0.2"), node("a", ip: "100.64.0.1")])
        let discovery = TrustedComputerDiscovery { computer in
            calls[computer.id, default: 0] += 1
            return computer.id == a.id ? first : second
        }
        discovery.refresh([a, b])
        await fulfillment(of: [searchFinished(discovery)], timeout: 1)
        XCTAssertEqual(discovery.computers.map(\.name), ["a", "b"])
        discovery.refresh([b, a])
        XCTAssertFalse(discovery.isSearching)
        XCTAssertEqual(calls, [a.id: 1, b.id: 1])
        discovery.refresh([b])
        XCTAssertFalse(discovery.isSearching)
        XCTAssertEqual(discovery.computers.map(\.sourceName), ["B", "B"])
        discovery.refresh([b], force: true)
        await fulfillment(of: [searchFinished(discovery)], timeout: 1)
        XCTAssertEqual(calls, [a.id: 1, b.id: 2])
    }

    func testMissingTailscaleErrorDoesNotDiscardOtherSources() async throws {
        let a = source("Missing Tailscale"), b = source("Working")
        let data = try inventory([node("peer", ip: "100.64.0.1")])
        let discovery = TrustedComputerDiscovery { computer in
            if computer.id == a.id { throw SSHTransportError.message("Tailscale CLI is not installed on this computer.") }
            return data
        }
        discovery.refresh([a, b])
        await fulfillment(of: [searchFinished(discovery)], timeout: 1)
        XCTAssertEqual(discovery.computers.map(\.name), ["peer"])
        XCTAssertTrue(discovery.error?.contains("Missing Tailscale: Tailscale CLI is not installed") == true)
        discovery.refresh([b])
        XCTAssertNil(discovery.error)
        XCTAssertEqual(discovery.computers.map(\.name), ["peer"])
    }

    func testEditedSourceRejectsLateResultEvenWhenLoaderIgnoresCancellation() async throws {
        var computer = source()
        let original = computer
        let began = expectation(description: "Old request begins")
        let returned = expectation(description: "Old request returns")
        var old: CheckedContinuation<Data, Error>?
        let fresh = try inventory([node("fresh", ip: "100.64.0.2")])
        let stale = try inventory([node("stale", ip: "100.64.0.1")])
        let discovery = TrustedComputerDiscovery { source in
            if source == original {
                defer { returned.fulfill() }
                return try await withCheckedThrowingContinuation { continuation in
                    old = continuation
                    began.fulfill()
                }
            }
            return fresh
        }
        discovery.refresh([computer])
        await fulfillment(of: [began], timeout: 1)
        computer.username = "edited-user"
        discovery.refresh([computer])
        await fulfillment(of: [searchFinished(discovery)], timeout: 1)
        XCTAssertEqual(discovery.computers.map(\.name), ["fresh"])
        old?.resume(returning: stale)
        await fulfillment(of: [returned], timeout: 1)
        XCTAssertEqual(discovery.computers.map(\.name), ["fresh"])
        XCTAssertNil(discovery.error)
        XCTAssertFalse(discovery.isSearching)
    }

    func testStopRejectsLateFailureAndClearsSearchingState() async {
        let began = expectation(description: "Request begins")
        let returned = expectation(description: "Request returns")
        var pending: CheckedContinuation<Data, Error>?
        let discovery = TrustedComputerDiscovery { _ in
            defer { returned.fulfill() }
            return try await withCheckedThrowingContinuation { continuation in
                pending = continuation
                began.fulfill()
            }
        }
        discovery.refresh([source()])
        await fulfillment(of: [began], timeout: 1)
        discovery.stop()
        XCTAssertFalse(discovery.isSearching)
        pending?.resume(throwing: SSHTransportError.message("Late failure"))
        await fulfillment(of: [returned], timeout: 1)
        XCTAssertEqual(discovery.computers, [])
        XCTAssertNil(discovery.error)
        XCTAssertFalse(discovery.isSearching)
    }
}
