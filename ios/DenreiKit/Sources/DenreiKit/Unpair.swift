import Foundation
import Network

/// Telling a Mac this device has already forgotten that it unpaired itself, on a channel
/// opened only for that, over the local path (docs/spec/06-security.md#unpairing): the device
/// handshake with the device key, `hello`, the `welcome`, then `{"t": "unpaired"}`, and the
/// Mac's `unpaired.ack`. The internet path isn't used for it: where the relay can reach the
/// Mac, `unpaired` goes through it (`UnpairRelay`).
public enum UnpairChannel {
    public enum Outcome: Sendable, Equatable {
        /// The Mac took the `unpaired` and revoked the enrollment.
        case acknowledged
        /// The Mac no longer holds the enrollment: it said, in place of `welcome`, that it
        /// removed this device, or its `welcome` names another enrollment. Nothing was sent.
        case gone
    }

    /// How long the Mac has to answer `unpaired` (sending included).
    public static let answerWithin: Duration = .seconds(5)

    /// Unpairs this device from `host`, found on the local network with its discovery tags or
    /// at its last address (or at `endpoint`, when given). `still` is asked once the `welcome`
    /// is in, right before `unpaired` is sealed: false (the Mac was paired again here
    /// meanwhile, or the user stopped trying) sends nothing and throws `.closed`. Throws when
    /// the Mac can't be reached, refuses in cleartext, or doesn't answer in time: none of
    /// those settles anything. A host held without an enrollment isn't tried: nothing would
    /// tell its pairing from a later one.
    public static func send(
        to host: PairedHost, keys: DeviceKeys, app: Hello.App, at endpoint: NWEndpoint? = nil,
        browsing timeout: Duration = ChannelSession.browseTimeout,
        still: @escaping @Sendable () async -> Bool = { true }
    ) async throws(ConnectionError) -> Outcome {
        guard let enrollment = host.enrollment else { throw .unexpected("no enrollment held for the Mac") }
        let hello = Hello(app: app)
        let connected: ChannelSession.Connected
        do throws(ConnectionError) {
            connected = if let endpoint {
                try await ChannelSession.connect(to: host, keys: keys, hello: hello, at: endpoint)
            } else {
                try await ChannelSession.connect(to: host, keys: keys, hello: hello, browsing: timeout)
            }
        } catch .unpaired {
            // Said on the channel, with the host key: the device's latest enrollment there is
            // revoked, so the Mac holds none of it.
            return .gone
        }
        return try await send(on: connected, enrollment: enrollment, still: still)
    }

    /// Sends `unpaired` on a channel just opened up to its `welcome`, and waits for the
    /// acknowledgement of `enrollment`. The channel is closed afterwards.
    static func send(
        on connected: ChannelSession.Connected, enrollment held: Int64, still: @escaping @Sendable () async -> Bool
    ) async throws(ConnectionError) -> Outcome {
        let session = connected.session
        defer { Task { await session.close() } }
        // The welcome names the Mac's current enrollment for this device: another one than
        // the one forgotten is a later pairing, which isn't this one's to end. One that names
        // none can't be told from it.
        guard case .welcome(let w)? = try? ServerMessage(json: connected.welcome), let current = w.host.enrollment else {
            throw .unexpected("the welcome names no enrollment")
        }
        guard current == held else { return .gone }
        return try await withDeadline(answerWithin, "the Mac's unpaired.ack", onTimeout: { reason in
            Task { await session.end(reason) }
        }) { () async throws(ConnectionError) -> Outcome in
            // Asked again once it can go, so a stop that came meanwhile still holds.
            guard try await session.send(json: Data(#"{"t":"unpaired"}"#.utf8), if: still) else { throw .closed }
            var messages = session.messages.makeAsyncIterator()
            // What the welcome starts (events, caught_up) goes by.
            while let data = try await messages.next() {
                guard case .unpairedAck(let enrollment)? = try? ServerMessage(json: data), enrollment == held
                else { continue }
                return .acknowledged
            }
            throw await session.closeReason ?? .closed
        }
    }
}

/// Telling a Mac this device unpaired itself, through the relay (docs/spec/06-security.md#unpairing):
/// `unpaired`, sealed for the enrollment held, and the Mac's sealed `unpaired.ack` in the reply.
public enum UnpairRelay {
    /// Sends `unpaired` to `host` with `send` (`InternetPath.Send`). Returns `.acknowledged`
    /// once the Mac took it, and `.gone` when the Mac said it removed this enrollment already.
    /// Throws when the host has no usable grant or enrollment, the relay doesn't take the
    /// request, or the reply isn't one of those: none of that settles anything.
    public static func send(
        to host: PairedHost, keys: DeviceKeys, send: InternetPath.Send, now: UInt64 = unixNow()
    ) async throws(ConnectionError) -> UnpairChannel.Outcome {
        guard let enrollment = host.enrollment else { throw .unexpected("no enrollment held for the Mac") }
        guard let grant = host.usableGrant(device: keys.signer.publicKey, now: now) else {
            throw .unexpected(ConnectionError.Reason.noGrant)
        }
        let message: String
        do throws(SealedMessage.Failure) {
            message = try SealedMessage.toHost(SignalMessage.unpaired(now: now), host: host, keys: keys)
        } catch {
            throw .unexpected(error.description)
        }
        let reply: String?
        do throws(RelayError) {
            reply = try await send(message, grant, keys.signer)
        } catch {
            throw .relay(error)
        }
        guard let reply, let json = try? SealedMessage.fromHost(reply, hostKey: host.key, deviceID: keys.id, box: keys.box)
        else { throw .noAnswer }
        var replay = ReplayGuard()
        switch Signal.parse(json, now: unixNow(), replay: &replay) {
        case .unpairedAck(let e)? where e == enrollment: return .acknowledged
        case .unpaired(let e)? where e == enrollment: return .gone
        default: throw .unexpected("the Mac's reply to unpaired is not its acknowledgement")
        }
    }
}
