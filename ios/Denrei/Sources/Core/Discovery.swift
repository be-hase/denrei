import dnssd
import Foundation
import Network

/// The local network as the app sees it (docs/spec/04-transport.md#discovery).
struct Around: Equatable, Sendable {
    /// A `_denrei._tcp` service, with where it answers: addresses as the core reads them.
    struct Service: Equatable, Sendable {
        var name: String
        var addresses: [String]
    }

    var services: [Service] = []
    /// The app has no access to the local network, or not yet: the system says the same while its
    /// question waits for an answer.
    var denied = false
}

/// Looks for the Macs on the local network with Bonjour, and says what is there each time that
/// changes. Looking asks the user for access to the local network, once.
@MainActor
final class Discovery {
    private static let type = "_denrei._tcp"

    private let found: @MainActor (Around) -> Void
    private var browser: NWBrowser?
    private var around = Around()
    private var resolving: [String: Resolving] = [:]
    /// Waits to look again after the browser failed.
    private var again: Task<Void, Never>?

    init(found: @escaping @MainActor (Around) -> Void) { self.found = found }

    func start() {
        guard browser == nil else { return }
        again?.cancel()
        again = nil
        let browser = NWBrowser(for: .bonjour(type: Self.type, domain: nil), using: NWParameters())
        browser.browseResultsChangedHandler = { [weak self, weak browser] results, _ in
            let names = results.compactMap { result -> String? in
                if case .service(let name, _, _, _) = result.endpoint { name } else { nil }
            }
            MainActor.assumeIsolated {
                guard let self, let browser, self.browser === browser else { return }
                self.saw(Set(names))
            }
        }
        browser.stateUpdateHandler = { [weak self, weak browser] state in
            MainActor.assumeIsolated {
                guard let self, let browser, self.browser === browser else { return }
                self.changed(state)
            }
        }
        browser.start(queue: .main)
        self.browser = browser
    }

    /// What was seen last stays with the core: a quick return tries it at once. The core is
    /// told that this stopped, so that it doesn't wait for what may be gone.
    func stop() {
        again?.cancel()
        again = nil
        browser?.cancel()
        browser = nil
        resolving = [:]
        around.services = []
    }

    private func changed(_ state: NWBrowser.State) {
        switch state {
        case .ready: say { $0.denied = false }
        // No access for now, or no network: either may pass.
        case .waiting(let error): say { $0.denied = Self.isDenied(error) }
        case .failed(let error):
            browser?.cancel()
            browser = nil
            resolving = [:]
            say { $0 = Around(denied: Self.isDenied(error)) }
            again = Task { [weak self] in
                do { try await Task.sleep(for: .seconds(2)) } catch { return }
                self?.again = nil
                self?.start()
            }
        default: break
        }
    }

    private static func isDenied(_ error: NWError) -> Bool {
        if case .dns(let code) = error { code == kDNSServiceErr_PolicyDenied } else { false }
    }

    private func saw(_ names: Set<String>) {
        for name in resolving.keys where !names.contains(name) { resolving[name] = nil }
        for name in names where resolving[name] == nil {
            resolving[name] = Resolving(name, type: Self.type) { [weak self] addresses in
                self?.say { around in
                    around.services.removeAll { $0.name == name }
                    if !addresses.isEmpty { around.services.append(.init(name: name, addresses: addresses)) }
                }
            }
        }
        say { around in around.services.removeAll { !names.contains($0.name) } }
    }

    private func say(_ change: (inout Around) -> Void) {
        var new = around
        change(&new)
        new.services.sort { $0.name < $1.name }
        guard new != around else { return }
        around = new
        found(new)
    }
}

/// Follows where one service answers, until it is let go: its host and port, then that host's
/// addresses, as they change.
@MainActor
private final class Resolving {
    private let found: @MainActor ([String]) -> Void
    private let service = Reference()
    private let host = Reference()
    private var port: UInt16 = 0
    private var addresses: [String] = []

    /// A `DNSServiceRef`, which ends with this. Its callbacks come on the main queue, as it does.
    private final class Reference {
        var ref: DNSServiceRef?

        func end() {
            if let ref { DNSServiceRefDeallocate(ref) }
            ref = nil
        }

        isolated deinit { end() }
    }

    init(_ name: String, type: String, found: @escaping @MainActor ([String]) -> Void) {
        self.found = found
        // The callbacks end with the reference, and that with this.
        let me = Unmanaged.passUnretained(self).toOpaque()
        let made = DNSServiceResolve(&service.ref, 0, 0, name, type, "local.", { _, _, interface, error, _, host, port, _, _, me in
            guard error == kDNSServiceErr_NoError, let host, let me else { return }
            let host_ = String(cString: host)
            let me_ = Unmanaged<Resolving>.fromOpaque(me)
            MainActor.assumeIsolated { me_.takeUnretainedValue().at(host_, UInt16(bigEndian: port)) }
        }, me)
        guard made == kDNSServiceErr_NoError else { return }
        DNSServiceSetDispatchQueue(service.ref, .main)
    }

    private func at(_ name: String, _ port: UInt16) {
        host.end()
        self.port = port
        addresses = []
        let me = Unmanaged.passUnretained(self).toOpaque()
        let made = DNSServiceGetAddrInfo(&host.ref, 0, 0, 0, name, { _, flags, _, error, _, address, _, me in
            guard let me else { return }
            let me_ = Unmanaged<Resolving>.fromOpaque(me)
            let text = error == kDNSServiceErr_NoError ? address.flatMap(socketAddress) : nil
            MainActor.assumeIsolated {
                me_.takeUnretainedValue().took(
                    text, there: flags & kDNSServiceFlagsAdd != 0, more: flags & kDNSServiceFlagsMoreComing != 0)
            }
        }, me)
        guard made == kDNSServiceErr_NoError else { return }
        DNSServiceSetDispatchQueue(host.ref, .main)
    }

    private func took(_ address: String?, there: Bool, more: Bool) {
        if let address {
            addresses.removeAll { $0 == address }
            if there { addresses.append(address) }
        }
        if !more { found(addresses.map { "\($0):\(port)" }) }
    }
}

/// An address as the core reads it, without its port: a link-local one with its interface's number.
nonisolated private func socketAddress(_ address: UnsafePointer<sockaddr>) -> String? {
    switch Int32(address.pointee.sa_family) {
    case AF_INET:
        address.withMemoryRebound(to: sockaddr_in.self, capacity: 1) { v4 in
            var ip = v4.pointee.sin_addr
            var text = [CChar](repeating: 0, count: Int(INET_ADDRSTRLEN))
            guard inet_ntop(AF_INET, &ip, &text, socklen_t(text.count)) != nil else { return nil }
            return String(cString: text)
        }
    case AF_INET6:
        address.withMemoryRebound(to: sockaddr_in6.self, capacity: 1) { v6 in
            var ip = v6.pointee.sin6_addr
            var text = [CChar](repeating: 0, count: Int(INET6_ADDRSTRLEN))
            guard inet_ntop(AF_INET6, &ip, &text, socklen_t(text.count)) != nil else { return nil }
            let zone = v6.pointee.sin6_scope_id
            return "[\(String(cString: text))\(zone == 0 ? "" : "%\(zone)")]"
        }
    default: nil
    }
}
