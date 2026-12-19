import Foundation

/// The protocol revisions a side speaks (docs/spec/05-protocol.md#versions-and-compatibility):
/// `rev`, its own, and `minRev`, the oldest one it still speaks. The app sends this build's in
/// `hello` and `pair`; the daemon gives its own in `welcome`, `refused`, `pair.host` and
/// `paired`. A channel speaks the lower of the two `rev`s, if both sides speak it. Absent
/// values are those of revision 1, which predates them.
public struct Revisions: Sendable, Equatable {
    /// The revision this build speaks.
    public static let current: Int64 = 1
    /// The oldest revision this build still speaks.
    public static let oldest: Int64 = 1
    /// This build's.
    public static let ours = Revisions(rev: current, minRev: oldest)

    /// Absent: 1.
    public var rev: Int64?
    /// Absent: the same as `rev`. One above `rev` reads as `rev`.
    public var minRev: Int64?

    public init(rev: Int64?, minRev: Int64?) {
        self.rev = rev
        self.minRev = minRev
    }

    /// From the `rev` and `min_rev` fields of a message: absent or null when left out. One
    /// that isn't an integer from 0 to 2^32 - 1 makes the message malformed, as it does for
    /// the daemon.
    init(_ c: KeyedDecodingContainer<JSONKey>) throws {
        self.init(
            rev: try c.decodeIfPresent(UInt32.self, forKey: JSONKey("rev")).map(Int64.init),
            minRev: try c.decodeIfPresent(UInt32.self, forKey: JSONKey("min_rev")).map(Int64.init))
    }

    /// `rev` and `minRev`, with absent values filled in.
    var read: (rev: Int64, min: Int64) {
        let rev = rev ?? 1
        return (rev, min(minRev ?? rev, rev))
    }

    /// Whether two sides can talk, as one of them sees it.
    public enum Fit: Sendable, Equatable {
        /// They speak this revision on the channel: the lower of the two `rev`s.
        case speaks(Int64)
        /// The peer's newest revision is older than the oldest one this side speaks.
        case peerTooOld
        /// The oldest revision the peer speaks is newer than this side's own.
        case peerTooNew
    }

    /// How a side speaking `ours` fits a peer speaking `peer`.
    public static func fit(_ ours: Revisions, _ peer: Revisions) -> Fit {
        let (rev, oldest) = ours.read
        let (peerRev, peerOldest) = peer.read
        if peerRev < oldest { return .peerTooOld }
        if peerOldest > rev { return .peerTooNew }
        return .speaks(min(rev, peerRev))
    }

    /// What doesn't fit, as this app sees the daemon: `nil` when they speak a revision in
    /// common.
    static func outdated(daemon: Revisions, name: String?) -> ConnectionError.Outdated? {
        switch fit(ours, daemon) {
        case .speaks: nil
        case .peerTooOld: .mac(name: name)
        case .peerTooNew: .app
        }
    }

    func encode(into c: inout KeyedEncodingContainer<JSONKey>) throws {
        try c.put(rev, "rev")
        try c.put(minRev, "min_rev")
    }
}
