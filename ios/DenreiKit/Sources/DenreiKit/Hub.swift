import Foundation
import Network

/// Reaching a Mac set to the local network only through a hub, another Mac on its network
/// that relays the channel (docs/spec/04-transport.md#through-a-hub).
public enum HubLink {
    /// Whether the link to the hub an attempt goes through still stands, asked before each
    /// offer.
    public typealias Check = @Sendable () async -> Bool

    /// The hub to reach `target` through, among `hosts`: none unless `target` is local-only
    /// and the user hasn't turned the link off. A hub is a host whose latest `welcome` said
    /// `host.hub`, that isn't local-only itself, and that has an address in the same prefix
    /// (a /24 for IPv4, a /64 for IPv6) as one of the target's that can be forwarded to
    /// (`forward(to:via:)`). The first such host in `hosts` wins. Whether the device can send
    /// it an offer (its grant and enrollment) doesn't choose the hub: the attempt needs them,
    /// as for any Mac.
    public static func hub(for target: PairedHost, among hosts: [PairedHost]) -> PairedHost? {
        guard target.localOnly, !target.hubLinkOff else { return nil }
        return hosts.first { h in
            h.id != target.id && h.hub && !h.localOnly && forward(to: target, via: h) != nil
        }
    }

    /// The hubs that may pass on `target`'s notifications, in the list's order: those that it
    /// could be reached through (`hub(for:among:)`), whose latest `welcome` said that they pass
    /// notifications on. None for a Mac that sends its own.
    public static func notifying(for target: PairedHost, among hosts: [PairedHost]) -> [NotifyHub] {
        guard target.localOnly, !target.hubLinkOff else { return [] }
        return hosts.compactMap { h in
            guard h.id != target.id, h.hub, !h.localOnly, h.hubNotifies, let enrollment = h.enrollment,
                  forward(to: target, via: h) != nil
            else { return nil }
            return NotifyHub(
                key: h.key, boxKey: h.boxKey, enrollment: enrollment,
                addresses: Array(addresses(of: h).compactMap(forward).prefix(PairedHost.maxAddresses)))
        }
    }

    /// The address `hub` forwards to for `target`, as `rtc.offer`'s `forward`: the first of
    /// the target's addresses, in its order, that can be forwarded to and is in the same
    /// prefix as one of the hub's. A host's addresses are its own, from its latest `welcome`
    /// (`PairedHost.addresses`), or its last address when it sent none.
    public static func forward(to target: PairedHost, via hub: PairedHost) -> String? {
        let theirs = addresses(of: hub)
        for t in addresses(of: target) {
            guard let f = forward(t) else { continue }
            if theirs.contains(where: { samePrefix($0, t) }) { return f }
        }
        return nil
    }

    public static func addresses(of host: PairedHost) -> [String] {
        if !host.addresses.isEmpty { return host.addresses }
        return host.lastAddress.map { [$0] } ?? []
    }

    /// `address` (`ip:port` or `[ip]:port`) as `rtc.offer`'s `forward`: a plain literal with no
    /// zone and a port other than 0. `nil` for a name, a zone, or anything else.
    public static func forward(_ address: String) -> String? {
        guard let (ip, port) = parse(address) else { return nil }
        switch ip {
        case .v4(let v4): return "\(v4):\(port)"
        case .v6(let v6): return "[\(v6)]:\(port)"
        }
    }

    /// Whether two `ip:port` addresses fall in the same prefix: the same /24 for IPv4 (an
    /// IPv4-mapped IPv6 address counts as its IPv4 address), the same /64 for IPv6.
    public static func samePrefix(_ a: String, _ b: String) -> Bool {
        guard let (x, _) = parse(a), let (y, _) = parse(b) else { return false }
        switch (x, y) {
        case (.v4(let p), .v4(let q)): return p.rawValue.prefix(3) == q.rawValue.prefix(3)
        case (.v6(let p), .v6(let q)): return p.rawValue.prefix(8) == q.rawValue.prefix(8)
        default: return false
        }
    }

    private enum IP {
        case v4(IPv4Address)
        case v6(IPv6Address)
    }

    private static func parse(_ address: String) -> (IP, UInt16)? {
        guard let colon = address.lastIndex(of: ":"), let port = UInt16(address[address.index(after: colon)...]), port != 0
        else { return nil }
        var host = String(address[..<colon])
        let bracketed = host.hasPrefix("[") && host.hasSuffix("]")
        if bracketed { host = String(host.dropFirst().dropLast()) }
        // A zone ties the address to one interface of this device: of no use to the hub.
        guard !host.contains("%") else { return nil }
        if !bracketed, let v4 = IPv4Address(host), host.split(separator: ".").count == 4 { return (.v4(v4), port) }
        if bracketed, let v6 = IPv6Address(host) {
            if let v4 = v6.asIPv4 { return (.v4(v4), port) }
            return (.v6(v6), port)
        }
        return nil
    }
}
