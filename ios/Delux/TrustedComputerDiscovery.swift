import Darwin
import Foundation
import Observation

enum TailnetDiscovery {
    // Fixed arguments only. Ignore relative PATH entries, as the CLI does.
    static let command = """
    candidate=$(command -v tailscale 2>/dev/null)
    case "$candidate" in /*) ;; *) candidate= ;; esac
    if [ ! -x "$candidate" ]; then
      candidate=
      for path in /Applications/Tailscale.app/Contents/MacOS/Tailscale /Applications/Tailscale.app/Contents/MacOS/tailscale "$HOME/Applications/Tailscale.app/Contents/MacOS/Tailscale" /usr/local/bin/tailscale /opt/homebrew/bin/tailscale; do
        if [ -f "$path" ] && [ -x "$path" ]; then candidate=$path; break; fi
      done
    fi
    if [ -z "$candidate" ]; then
      printf '%s\\n' 'Tailscale CLI is not installed on this computer.' >&2
      exit 127
    fi
    export TAILSCALE_BE_CLI=1
    exec "$candidate" status --json
    """

    enum Failure: LocalizedError {
        case malformed, notRunning

        var errorDescription: String? {
            switch self {
            case .malformed: return "Tailscale returned a malformed peer inventory."
            case .notRunning: return "Tailscale is not running and connected on this computer."
            }
        }
    }

    private struct Status: Decodable {
        let backendState: String?
        let own: Node?
        let peers: [String: Node]?

        enum CodingKeys: String, CodingKey {
            case backendState = "BackendState", own = "Self", peers = "Peer"
        }

        init(from decoder: Decoder) throws {
            let values = try decoder.container(keyedBy: CodingKeys.self)
            backendState = try values.decodeIfPresent(String.self, forKey: .backendState)
            own = try values.contains(.own) ? values.decode(Node.self, forKey: .own) : nil
            peers = try values.contains(.peers) ? values.decode([String: Node].self, forKey: .peers) : nil
        }
    }

    private struct Node: Decodable {
        let ID: String?
        let DNSName: String?
        let HostName: String?
        let OS: String?
        let Online: Bool?
        let ShareeNode: Bool?
        let UserID: UInt64?
        let Tags: [String]?
        let TailscaleIPs: [String]?
    }

    static func parse(_ data: Data) throws -> [NearbyComputer] {
        // Match SSHTransport's bounded command output, including injected loaders.
        guard data.count <= 8 * 1024 * 1024 else { throw Failure.malformed }
        let status: Status
        do { status = try JSONDecoder().decode(Status.self, from: data) }
        catch { throw Failure.malformed }
        guard status.backendState == "Running" else { throw Failure.notRunning }

        var computers: [NearbyComputer] = []
        var identities = Set<String>()
        var endpoints = Set<SSHAddress>()
        if let id = status.own?.ID { identities.insert("tailnet:\(id)") }
        for address in status.own?.TailscaleIPs ?? [] {
            if let host = tailscaleIP(address, family: AF_INET) ?? tailscaleIP(address, family: AF_INET6) {
                endpoints.insert(SSHAddress(hostname: host))
            }
        }
        func append(_ node: Node) {
            guard node.OS == "linux" || node.OS == "macOS",
                  node.Online == true,
                  node.ShareeNode != true, node.Tags?.isEmpty != false,
                  status.own?.Tags?.isEmpty != false,
                  let ownUser = status.own?.UserID, ownUser != 0,
                  node.UserID == ownUser else { return }
            var ipv6: String?
            var host: String?
            for address in node.TailscaleIPs ?? [] {
                if let address = tailscaleIP(address, family: AF_INET) {
                    host = address
                    break
                }
                if ipv6 == nil { ipv6 = tailscaleIP(address, family: AF_INET6) }
            }
            guard let host = host ?? ipv6 else { return }
            let endpoint = SSHAddress(hostname: host)
            let identity = "tailnet:\(node.ID.flatMap { $0.isEmpty ? nil : $0 } ?? host)"
            guard !identities.contains(identity), !endpoints.contains(endpoint) else { return }
            identities.insert(identity)
            endpoints.insert(endpoint)
            let dns = (node.DNSName ?? "").trimmingCharacters(in: CharacterSet(charactersIn: "."))
            let short = dns.split(separator: ".").first.map(String.init) ?? ""
            let name = !short.isEmpty ? short : (node.HostName.flatMap { $0.isEmpty ? nil : $0 } ?? host)
            computers.append(NearbyComputer(id: identity, name: name, address: endpoint))
        }
        // Dictionary iteration must not change which duplicate wins.
        for key in (status.peers ?? [:]).keys.sorted() {
            if let peer = status.peers?[key] { append(peer) }
        }
        return sorted(computers)
    }

    private static func tailscaleIP(_ value: String, family: Int32) -> String? {
        var bytes = [UInt8](repeating: 0, count: 16)
        guard !value.utf8.contains(0),
              value.withCString({ inet_pton(family, $0, &bytes) }) == 1 else { return nil }
        if family == AF_INET {
            guard bytes[0] == 100, (64...127).contains(bytes[1]) else { return nil }
        } else {
            guard bytes[0] == 0xfd, bytes[1] == 0x7a, bytes[2] == 0x11,
                  bytes[3] == 0x5c, bytes[4] == 0xa1, bytes[5] == 0xe0 else { return nil }
        }
        var text = [CChar](repeating: 0, count: Int(INET6_ADDRSTRLEN))
        guard inet_ntop(family, &bytes, &text, socklen_t(INET6_ADDRSTRLEN)) != nil else { return nil }
        return String(cString: text)
    }

    static func sorted(_ computers: [NearbyComputer]) -> [NearbyComputer] {
        computers.sorted {
            let order = $0.name.localizedStandardCompare($1.name)
            return order == .orderedSame ? $0.id < $1.id : order == .orderedAscending
        }
    }
}

/// A trusted source supplies suggestions, never credentials or host-key trust.
@MainActor
@Observable
final class TrustedComputerDiscovery {
    private(set) var computers: [NearbyComputer] = []
    private(set) var error: String?
    private(set) var isSearching = false

    typealias Loader = @MainActor (Computer) async throws -> Data

    private struct Result {
        let attemptedAt: ContinuousClock.Instant
        let computers: [NearbyComputer]
        let error: String?
    }

    @ObservationIgnored private let loader: Loader
    @ObservationIgnored private var sources: [UUID: Computer] = [:]
    @ObservationIgnored private var results: [UUID: Result] = [:]
    @ObservationIgnored private var task: Task<Void, Never>?
    @ObservationIgnored private var generation = UUID()

    init(loader: @escaping Loader = { computer in
        let transport = SSHTransport(computer: computer)
        do {
            let data = try await transport.tailscaleStatus()
            await transport.disconnect()
            return data
        } catch {
            await transport.disconnect()
            throw error
        }
    }) {
        self.loader = loader
    }

    func refresh(_ computers: [Computer], force: Bool = false) {
        var next: [UUID: Computer] = [:]
        for computer in computers where computer.hostKeyFingerprint?.isEmpty == false {
            next[computer.id] = computer
        }
        guard !next.isEmpty else { stop(); return }
        let changed = next != sources
        if !changed && !force && task != nil { return }
        if changed || force {
            task?.cancel()
            task = nil
            generation = UUID()
            // An edited/removed source cannot keep supplying old suggestions.
            results = results.filter { sources[$0.key] == next[$0.key] }
            sources = next
            isSearching = false
            publish()
        }
        let now = ContinuousClock.now
        let pending = next.values.filter { source in
            force || results[source.id].map { $0.attemptedAt.duration(to: now) >= .seconds(60) } ?? true
        }.sorted { $0.id.uuidString < $1.id.uuidString }
        guard !pending.isEmpty else { return }
        let token = UUID()
        generation = token
        isSearching = true
        task = Task { [weak self, loader] in
            for source in pending {
                guard !Task.isCancelled else { break }
                let attemptedAt = ContinuousClock.now
                let result: Result
                do {
                    let candidates = try TailnetDiscovery.parse(await loader(source))
                    result = Result(attemptedAt: attemptedAt, computers: candidates, error: nil)
                } catch {
                    result = Result(attemptedAt: attemptedAt, computers: [], error: error.localizedDescription)
                }
                guard !Task.isCancelled, let self, self.generation == token else { return }
                self.results[source.id] = result
                self.publish()
            }
            guard let self, self.generation == token else { return }
            self.task = nil
            self.isSearching = false
        }
    }

    func stop() {
        generation = UUID()
        task?.cancel()
        task = nil
        sources.removeAll()
        results.removeAll()
        computers.removeAll()
        error = nil
        isSearching = false
    }

    private func publish() {
        var candidates: [NearbyComputer] = []
        var identities = Set<String>()
        var endpoints = Set<SSHAddress>()
        var failures: [String] = []
        for source in sources.values.sorted(by: { $0.id.uuidString < $1.id.uuidString }) {
            guard let result = results[source.id] else { continue }
            if let error = result.error { failures.append("\(source.name): \(error)") }
            for candidate in result.computers {
                guard !identities.contains(candidate.id), !endpoints.contains(candidate.address) else { continue }
                identities.insert(candidate.id)
                endpoints.insert(candidate.address)
                candidates.append(NearbyComputer(id: candidate.id, name: candidate.name,
                                                 address: candidate.address, sourceName: source.name))
            }
        }
        computers = TailnetDiscovery.sorted(candidates)
        error = failures.isEmpty ? nil : failures.joined(separator: "\n")
    }

    deinit { task?.cancel() }
}
