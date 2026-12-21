import CryptoKit
import Foundation
import Synchronization

// The device's side of the internet path (docs/spec/04-transport.md#signaling): a `denrei-rtc`
// attempt, an `rtc.offer` (or `pair.offer`) sealed to the host and sent through the relay,
// the answer in the relay's reply, and the channel on the data channel once it opens.

/// What an internet attempt needs from `denrei-rtc`, so that tests can stand in for it.
protocol InternetAttempt: FrameTransport {
    /// The attempt's own `ice`, once gathering has ended.
    func gathered() async throws(ConnectionError) -> Ice
    /// Applies the host's `ice`; the channel must open within `openWithin`.
    func apply(remote ice: Ice, openWithin: Duration) throws(ConnectionError)
    /// Waits for the data channel to open; returns the selected candidate pair.
    func opened() async throws(ConnectionError) -> String
}

/// Starts internet attempts as the device.
protocol InternetRtc: Sendable {
    func beginAttempt(openWithin: Duration) throws(ConnectionError) -> any InternetAttempt
}

extension RtcAttempt: InternetAttempt {}

extension RtcInstance: InternetRtc {
    func beginAttempt(openWithin: Duration) throws(ConnectionError) -> any InternetAttempt {
        try begin(role: .device, openWithin: openWithin)
    }
}

/// Which path a channel runs on.
public enum ChannelPath: Sendable, Equatable {
    /// The local network (TCP).
    case local
    /// The internet path (a WebRTC data channel), with the selected candidate pair.
    case internet(String)
}

/// How far an internet attempt has got, for what the app shows meanwhile.
public enum InternetProgress: Sendable, Equatable {
    /// The offer went out.
    case offered
    /// No answer yet after `InternetTiming.noAnswer`: the Mac is slow to gather its
    /// candidates, or the relay is slow. The attempt goes on.
    case noAnswerYet
    /// The Mac answered; the two sides are connecting.
    case answered
}

/// The internet path's timers (docs/spec/04-transport.md#signaling).
public struct InternetTiming: Sendable {
    /// A device attempt's lifetime: the offer's `expires`, and the attempt's `open_by`.
    /// Within the minute the Mac gives an attempt.
    public var expiry: Duration = .seconds(60)
    /// A pairing attempt's lifetime: within the pairing code's own 5 minutes.
    public var pairingExpiry: Duration = .seconds(60)
    /// After the answer, the channel must open within this, or the network can't connect
    /// directly.
    public var afterAnswer: Duration = .seconds(10)
    /// An answer with less time than this left isn't applied: a new attempt starts.
    public var minimumLeft: Duration = .seconds(3)
    /// Without an answer this long, the app says the Mac hasn't answered yet.
    public var noAnswer: Duration = .seconds(15)
    /// After a reply without an answer, the wait before the offer goes again: the Mac holds
    /// each one for a few seconds itself while it gathers.
    public var again: Duration = .milliseconds(500)
    /// After a request that failed on the way, the first wait before the next, doubling up
    /// to `maxRetry`.
    public var retry: Duration = .seconds(1)
    public var maxRetry: Duration = .seconds(8)

    public init() {}

    func lifetime(_ mode: InternetMode) -> Duration {
        mode == .device ? expiry : pairingExpiry
    }
}

/// What an internet attempt is for.
public enum InternetMode: String, Sendable {
    /// A paired device connecting.
    case device
    /// A device pairing with a ticket.
    case pairing
}

/// The answer to an attempt, or why there is none, from a reply the pinned host sealed.
enum AttemptReply: Sendable, Equatable {
    case answer(Ice)
    case reject(String)
    /// The Mac removed this device, as of this enrollment.
    case unpaired(Int64)
}

/// The internet path of one device: its `denrei-rtc` instance (started at the first attempt),
/// the attempts open, and the relay the offers go through.
public final class InternetPath: Sendable {
    /// Sends a relay request: `message` under `grant`, signed by `signer`. Returns the Mac's
    /// reply, if it sent one.
    public typealias Send = @Sendable (_ message: String, _ grant: Signed, _ signer: any MessageSigner) async throws(RelayError)
        -> String?

    /// The device keeps at most this many attempts open.
    public static let maxOpen = 8

    let timing: InternetTiming
    private let send: Send
    private let config: Mutex<RtcInstance.Config>
    private let instance = Mutex<(any InternetRtc)?>(nil)
    private let open = Mutex(0)
    /// The signaling messages in replies, so that none is taken twice.
    private let replay = Mutex(ReplayGuard())

    /// `config` sets up the `denrei-rtc` instance; the interfaces follow `setInterfaces`.
    public init(config: RtcInstance.Config = RtcInstance.Config(), timing: InternetTiming = InternetTiming(), send: @escaping Send) {
        self.config = Mutex(config)
        self.timing = timing
        self.send = send
    }

    /// Through `relay`.
    public convenience init(config: RtcInstance.Config = RtcInstance.Config(), timing: InternetTiming = InternetTiming(), relay: RelayClient) {
        self.init(config: config, timing: timing) { message, grant, signer throws(RelayError) in
            try await relay.send(message, grant: grant, signer: signer)
        }
    }

    /// With a stand-in for `denrei-rtc`, for tests.
    init(rtc: any InternetRtc, timing: InternetTiming, send: @escaping Send) {
        config = Mutex(RtcInstance.Config())
        instance.withLock { $0 = rtc }
        self.timing = timing
        self.send = send
    }

    /// How many attempts are open.
    var openCount: Int { open.withLock { $0 } }

    /// The interface names to use, the one in use first, as `NWPathMonitor` reports them.
    public func setInterfaces(_ names: [String]) {
        config.withLock { $0.interfaces = names }
        if let rtc = instance.withLock({ $0 }) as? RtcInstance { rtc.setInterfaces(names) }
    }

    private func rtc() throws(ConnectionError) -> any InternetRtc {
        let config = config.withLock { $0 }
        return try instance.withLock { (i: inout (any InternetRtc)?) throws(ConnectionError) -> any InternetRtc in
            if let i { return i }
            let made = try RtcInstance(config: config)
            i = made
            return made
        }
    }

    /// Begins an attempt; an instance that stopped (after a panic) is replaced once.
    private func begin(_ mode: InternetMode) throws(ConnectionError) -> any InternetAttempt {
        do throws(ConnectionError) {
            return try rtc().beginAttempt(openWithin: timing.lifetime(mode))
        } catch {
            instance.withLock { i in if i is RtcInstance { i = nil } }
            return try rtc().beginAttempt(openWithin: timing.lifetime(mode))
        }
    }

    // MARK: Device mode

    /// Connects to a paired host over the internet path as this device: an `rtc.offer`
    /// through the relay, then the channel handshake, `hello` and `welcome` on the data
    /// channel. Throws `.relay(.offline)` at once when the Mac isn't connected to the relay,
    /// `.noAnswer` when the Mac doesn't answer within the attempt's lifetime, and
    /// `.noDirectPath` when it answered but the channel didn't open.
    public func connect(
        to host: PairedHost, via hub: PairedHost? = nil, linked: HubLink.Check? = nil, keys: DeviceKeys, hello: Hello,
        progress: @escaping @Sendable (InternetProgress) -> Void = { _ in }
    ) async throws(ConnectionError) -> ChannelSession.Connected {
        let reconnection = try await reconnect(
            to: host, via: hub, linked: linked, keys: keys, hello: hello, kept: nil, progress: progress)
        guard case .connected(let connected) = reconnection else { throw .unexpected("resumed no channel") }
        return connected
    }

    /// As `connect`, but the data channel first resumes `kept`, a channel whose transport
    /// was lost or is to move to this path (docs/spec/06-security.md#channel-resumption),
    /// which then goes on without `hello`. Once the host refuses it, `kept` has ended, and
    /// the channel handshake follows on the same data channel.
    public func reconnect(
        to host: PairedHost, via hub: PairedHost? = nil, linked: HubLink.Check? = nil, keys: DeviceKeys, hello: Hello,
        kept: ChannelSession?, progress: @escaping @Sendable (InternetProgress) -> Void = { _ in }
    ) async throws(ConnectionError) -> ChannelSession.Reconnection {
        let kept = await ChannelSession.Kept(kept, attached: true)
        switch try await establish(to: host, via: hub, linked: linked, keys: keys, kept: kept, progress: progress) {
        case .opened(let opened): return .connected(try await ChannelSession.welcome(opened, hello: hello, enrollment: host.enrollment))
        case .resumed(let moved): return .resumed(moved)
        }
    }

    /// The internet path up to the end of the channel handshake, or of the resumption of
    /// `kept` on the data channel, which decides the winner in device mode
    /// (docs/spec/04-transport.md#signaling).
    ///
    /// With `hub`, the attempt goes through the hub to `host`, a Mac on the hub's network
    /// (docs/spec/04-transport.md#through-a-hub): the offer, with `forward` (the host's last
    /// address), is the hub's, under the hub's grant and sealed to it, and so is the reply; the
    /// channel handshake on the data channel pins `host`. Before each offer goes out, `linked`
    /// says whether the link to the hub still stands: once it doesn't (the user turned it off,
    /// or forgot the hub), no offer goes, nor is an answer applied: the attempt ends with `.hubUnlinked`.
    func establish(
        to host: PairedHost, via hub: PairedHost? = nil, linked: HubLink.Check? = nil, keys: DeviceKeys,
        kept: ChannelSession.Kept?,
        progress: @escaping @Sendable (InternetProgress) -> Void
    ) async throws(ConnectionError) -> ChannelSession.Established {
        let signaled = hub ?? host
        guard let grant = signaled.usableGrant(device: keys.signer.publicKey) else {
            throw .unexpected(ConnectionError.Reason.noGrant)
        }
        // The offer is a sealed message: it names the enrollment, which a `welcome` gives.
        guard signaled.enrollment != nil else {
            throw .unexpected(SealedMessage.Failure.noEnrollment.description)
        }
        var forward: String?
        if hub != nil {
            guard let hub, let address = HubLink.forward(to: host, via: hub) else {
                throw .hubUnreachable(hub: signaled.name, mac: host.name)
            }
            forward = address
        }
        do throws(ConnectionError) {
            while true {
                try checkQuiet(signaled.key, .device)
                let pending = try await start(hostKey: signaled.key, mode: .device)
                let outcome = try await drive(
                    pending, keys: keys, enrollment: signaled.enrollment, viaHub: hub != nil,
                    linked: hub == nil ? nil : linked, progress: progress
                ) {
                    attempt, ice, expires throws(ConnectionError) -> Offer in
                    let message = SignalMessage.rtcOffer(attempt: attempt, ice: ice, expires: expires, forward: forward)
                    do throws(SealedMessage.Failure) {
                        return Offer(
                            message: try SealedMessage.toHost(message, host: signaled, keys: keys), grant: grant, signer: keys.signer)
                    } catch .tooLarge {
                        throw .channel(.tooLarge)
                    } catch {
                        throw .unexpected(error.description)
                    }
                } then: { transport, path throws(ConnectionError) in
                    try await ChannelSession.establish(
                        to: host, keys: keys, over: transport, path: .internet(path), kept: kept)
                }
                if case .done(let established) = outcome { return established }
            }
        } catch .hubUnreachable where hub != nil {
            throw .hubUnreachable(hub: signaled.name, mac: host.name)
        } catch .hubBusy where hub != nil {
            throw .hubBusy(hub: signaled.name)
        }
    }

    // MARK: Pairing

    /// Why a ticket can't take a new attempt (docs/spec/04-transport.md#signaling, "Retries").
    public enum Spent: Sendable {
        /// An attempt went out with it and failed, or its deadline passed.
        case sent
        /// The attempt's answer was applied, and the pairing was given up before it ended
        /// (the app locked, for one): its connection is gone.
        case interrupted
    }

    private struct Tickets {
        /// Pairing attempts whose offer went out and whose pairing was given up before the
        /// answer was applied (the sheet closed, the app locked), by ticket: the daemon may
        /// hold the ticket for them, so a retry with the same link sends the same attempt
        /// again while its deadline holds.
        var kept: [Data: PendingAttempt] = [:]
        /// Tickets that can't take a new attempt.
        var spent: [Data: Spent] = [:]

        mutating func spend(_ ticket: Data, _ why: Spent) {
            // A bounded memory of links: they expire within minutes anyway.
            if spent.count >= 64 { spent.removeAll() }
            if spent[ticket] == nil { spent[ticket] = why }
        }
    }

    /// The pairing tickets' state, changed in one step each, so a ticket taken while an
    /// attempt is being kept can't leave it open.
    private let tickets = Mutex(Tickets())
    /// The `pair` call running for each ticket. One runs at a time: a new one cancels the
    /// last and waits for it to settle (its attempt kept, its ticket spent) before it looks.
    private let turns = Mutex<[Data: Turn]>([:])
    private typealias Turn = Task<Result<Pairing, ConnectionError>, Never>
    /// Runs once, in a pairing attempt being given up before it is kept: for tests.
    let givingUpForTests = Mutex<(@Sendable () async -> Void)?>(nil)
    /// Runs once, in a request about to look at its host's cooldown: for tests.
    let postingForTests = Mutex<(@Sendable () -> Void)?>(nil)

    /// Pairs over the internet path: a `pair.offer` through the relay under the link's grant,
    /// then the pairing handshake and request on the data channel. The ticket allows one attempt: a
    /// pairing given up after its offer went out is resumed by the next call with the same
    /// link while that attempt's deadline holds; after that, or once an attempt failed, the
    /// link is refused, and pairing needs a new one.
    public func pair(
        _ link: PairingLink, keys: DeviceKeys, name: String, model: String,
        progress: Pairing.Progress? = nil,
        attempts: @escaping @Sendable (InternetProgress) -> Void = { _ in }
    ) async throws(ConnectionError) -> Pairing {
        guard let grant = link.grant else { throw .unexpected("this pairing link has no grant for the relay") }
        let ticket = Self.ticketKey(link)
        // The turn is taken in one step: the call before (if any) is cancelled, and this one
        // starts only once it has ended. A caller given up already takes no turn, and leaves
        // the running call alone.
        let taken = turns.withLock { t -> Turn? in
            if Task.isCancelled { return nil }
            let previous = t[ticket]
            previous?.cancel()
            let turn = Turn { [weak self] () -> Result<Pairing, ConnectionError> in
                _ = await previous?.value
                guard let self, !Task.isCancelled else { return .failure(.closed) }
                do throws(ConnectionError) {
                    return .success(try await pairTurn(
                        link, grant: grant, ticket: ticket, keys: keys, name: name, model: model,
                        progress: progress, attempts: attempts))
                } catch {
                    return .failure(error)
                }
            }
            t[ticket] = turn
            return turn
        }
        guard let turn = taken else { throw .closed }
        let result = await withTaskCancellationHandler { await turn.value } onCancel: { turn.cancel() }
        turns.withLock { t in if t[ticket] == turn { t[ticket] = nil } }
        return try result.get()
    }

    /// One `pair` call, alone for its ticket.
    private func pairTurn(
        _ link: PairingLink, grant: Signed, ticket: Data, keys: DeviceKeys, name: String, model: String,
        progress: Pairing.Progress?, attempts: @escaping @Sendable (InternetProgress) -> Void
    ) async throws(ConnectionError) -> Pairing {
        enum Found {
            case spent(Spent)
            case kept(PendingAttempt)
            case none
        }
        let usable = timing.minimumLeft + .seconds(1)
        let found = tickets.withLock { t -> Found in
            if let why = t.spent[ticket] { return .spent(why) }
            guard let kept = t.kept.removeValue(forKey: ticket) else { return .none }
            guard kept.openBy - ContinuousClock.now > usable, !kept.isClosed else {
                t.spend(ticket, .sent)
                kept.close(.closed)
                return .spent(.sent)
            }
            return .kept(kept)
        }
        let pending: PendingAttempt
        switch found {
        case .spent(let why):
            throw Self.newLinkNeeded(why)
        case .kept(let kept):
            pending = kept
        case .none:
            try checkQuiet(link.hostKey, .pairing)
            pending = try await start(hostKey: link.hostKey, mode: .pairing)
        }
        let outcome: Outcome<Pairing>
        do throws(ConnectionError) {
            let relayKey = RelayMessage.pairRelayKey(ticket: link.ticket)
            outcome = try await drive(pending, keys: keys, enrollment: nil, progress: attempts, keepIfGivenUp: { [weak self] in
                self?.keep(pending, ticket: ticket) ?? false
            }) { attempt, ice, expires throws(ConnectionError) -> Offer in
                let message = SignalMessage.pairOffer(attempt: attempt, ice: ice, expires: expires, link: link, keys: keys)
                do throws(SealedMessage.Failure) {
                    let sealed = try SealedMessage.seal(message, hostID: link.hostID, boxKey: link.boxKey, keys: keys)
                    return Offer(message: sealed, grant: grant, signer: relayKey)
                } catch .tooLarge {
                    throw .channel(.tooLarge)
                } catch {
                    throw .unexpected(error.description)
                }
            } then: { transport, _ throws(ConnectionError) in
                try await Pairing.start(link, keys: keys, name: name, model: model, over: transport, progress: progress)
            }
        } catch {
            // Given up after the answer was applied: that connection is gone with it.
            let why: Spent = pending.wasAnswered && Task.isCancelled ? .interrupted : .sent
            tickets.withLock { t in
                // Kept for the next call with the link: that call settles it. One that never
                // reached the Mac (the gateway said it is offline) leaves the ticket unspent.
                guard pending.mayHaveReached, t.kept[ticket] !== pending else { return }
                t.spend(ticket, why)
            }
            throw error
        }
        // Done, or an answer too late to apply: a new attempt would need a new ticket.
        tickets.withLock { $0.spend(ticket, .sent) }
        guard case .done(let pairing) = outcome else { throw .noAnswer }
        return pairing
    }

    /// The local path won the link's ticket: an attempt kept for it closes, and the ticket
    /// takes no new one.
    func ticketTaken(_ link: PairingLink) {
        let ticket = Self.ticketKey(link)
        let kept = tickets.withLock { t -> PendingAttempt? in
            t.spend(ticket, .sent)
            return t.kept.removeValue(forKey: ticket)
        }
        kept?.close(.closed)
    }

    /// What a link that can't take a new attempt is refused with.
    public static func newLinkNeeded(_ why: Spent) -> ConnectionError {
        switch why {
        case .sent:
            .pairingRefused(MacText(ConnectionError.Reason.codeSent))
        case .interrupted:
            .pairingRefused(MacText(ConnectionError.Reason.interrupted))
        }
    }

    private static func ticketKey(_ link: PairingLink) -> Data { Data(SHA256.hash(data: link.ticket)) }

    /// Keeps a pairing attempt given up after its offer went out, until its deadline. False
    /// if the ticket was spent meanwhile (the local path took it): then it closes.
    private func keep(_ pending: PendingAttempt, ticket: Data) -> Bool {
        let replaced = tickets.withLock { t -> (kept: Bool, old: PendingAttempt?) in
            guard t.spent[ticket] == nil else { return (false, nil) }
            let old = t.kept[ticket]
            t.kept[ticket] = pending
            return (true, old === pending ? nil : old)
        }
        replaced.old?.close(.closed)
        guard replaced.kept else { return false }
        let openBy = pending.openBy
        Task { [weak self] in
            try? await Task.sleep(until: openBy)
            let expired = self?.tickets.withLock { t -> Bool in
                guard t.kept[ticket] === pending else { return false }
                t.kept[ticket] = nil
                t.spend(ticket, .sent)
                return true
            }
            if expired ?? true { pending.close(.closed) }
        }
        return true
    }

    // MARK: Gateway limits

    /// Per host: no offer before this, as the gateway's `Retry-After` asked. Kept across
    /// attempts and connections, so neither a new attempt nor a restart after a network
    /// change sends sooner.
    private let quiet = Mutex<[KeyID: ContinuousClock.Instant]>([:])

    private func quietUntil(_ host: P256.Signing.PublicKey) -> ContinuousClock.Instant? {
        let id = KeyID(publicKey: host)
        return quiet.withLock { q in
            guard let until = q[id] else { return nil }
            if until <= .now { q[id] = nil }
            return until > .now ? until : nil
        }
    }

    func holdOffers(to host: P256.Signing.PublicKey, for seconds: UInt64) {
        let until = ContinuousClock.now + .seconds(Int64(clamping: seconds))
        quiet.withLock { q in q[KeyID(publicKey: host)] = max(q[KeyID(publicKey: host)] ?? until, until) }
    }

    /// Throws when no offer to `host` may go out within a new attempt's lifetime. A device
    /// attempt doesn't begin to wait out a pause longer than `noAnswer` either: the app tries
    /// again after it, rather than say the Mac didn't answer an offer that never went.
    private func checkQuiet(_ host: P256.Signing.PublicKey, _ mode: InternetMode) throws(ConnectionError) {
        var room = timing.lifetime(mode) - timing.minimumLeft - .seconds(1)
        if mode == .device { room = min(room, timing.noAnswer) }
        guard let until = quietUntil(host), until - .now >= room else { return }
        let left = (until - .now).components.seconds + 1
        throw .relay(.rateLimited(retryAfter: UInt64(max(1, left))))
    }

    // MARK: One attempt

    enum Outcome<T: Sendable>: Sendable {
        case done(T)
        /// The answer came too late to apply: the attempt closed, and a new one may start.
        case again
    }

    /// An offer as it goes out: the relay request's `message`, under `grant`, signed by
    /// `signer`.
    struct Offer {
        let message: String
        let grant: Signed
        let signer: any MessageSigner
    }

    /// An attempt from its start to its end: the `denrei-rtc` attempt, its `ice` and deadline.
    final class PendingAttempt: Sendable {
        let id = Data((0..<16).map { _ in UInt8.random(in: .min ... .max) })
        let hostKey: P256.Signing.PublicKey
        let mode: InternetMode
        let openBy: ContinuousClock.Instant
        /// `openBy` on the wall clock, for the messages.
        let expires: UInt64
        let transport: any InternetAttempt
        private let ended: @Sendable () -> Void
        private struct State {
            var ice: Ice?
            /// An offer has gone out to the gateway.
            var offered = false
            /// An offer may have reached the Mac: the gateway took one, or its answer was
            /// lost.
            var reached = false
            /// Its answer was taken.
            var answered = false
            var closed = false
            /// Its place among the open attempts was given back.
            var released = false
        }
        private let state = Mutex(State())

        init(
            hostKey: P256.Signing.PublicKey, mode: InternetMode, timing: InternetTiming,
            transport: any InternetAttempt, ended: @escaping @Sendable () -> Void
        ) {
            self.hostKey = hostKey
            self.mode = mode
            let lifetime = timing.lifetime(mode)
            openBy = ContinuousClock.now + lifetime
            expires = unixNow() + UInt64(lifetime.components.seconds)
            self.transport = transport
            self.ended = ended
        }

        var ice: Ice? {
            get { state.withLock { $0.ice } }
            set { state.withLock { $0.ice = newValue } }
        }

        var mayHaveReached: Bool { state.withLock { $0.reached } }
        func reached() { state.withLock { $0.reached = true } }
        var wasAnswered: Bool { state.withLock { $0.answered } }

        /// An offer goes out now, unless the attempt is closed (given up without being kept).
        /// `first` tells the first one.
        func sending() -> (go: Bool, first: Bool) {
            state.withLock { s in
                if s.closed { return (false, false) }
                defer { s.offered = true }
                return (true, !s.offered)
            }
        }
        var isClosed: Bool { state.withLock { $0.closed } }

        /// The answer came: no other is taken for the attempt.
        func answered() {
            state.withLock { $0.answered = true }
        }

        /// Ends the attempt: its `denrei-rtc` attempt, and its place among the open ones.
        func close(_ reason: ConnectionError) {
            let (first, release) = state.withLock { s in
                defer { (s.closed, s.released) = (true, true) }
                return (!s.closed, !s.released)
            }
            if release { ended() }
            if first { transport.close(reason) }
        }

        /// The attempt became a channel: it gives its place among the open ones back, and its
        /// transport goes on as the channel's.
        func settled() {
            let release = state.withLock { s in
                defer { (s.closed, s.released) = (true, true) }
                return !s.released
            }
            if release { ended() }
        }
    }

    /// Begins an attempt and gathers its candidates.
    private func start(hostKey: P256.Signing.PublicKey, mode: InternetMode) async throws(ConnectionError) -> PendingAttempt {
        let taken = open.withLock { n in
            guard n < Self.maxOpen else { return false }
            n += 1
            return true
        }
        guard taken else { throw .network(ConnectionError.Reason.tooManyAttempts) }
        let transport: any InternetAttempt
        do throws(ConnectionError) {
            transport = try begin(mode)
        } catch {
            open.withLock { $0 -= 1 }
            throw error
        }
        let pending = PendingAttempt(hostKey: hostKey, mode: mode, timing: timing, transport: transport) { [weak self] in
            self?.open.withLock { $0 -= 1 }
        }
        do throws(ConnectionError) {
            pending.ice = try await transport.gathered()
        } catch {
            pending.close(error)
            throw error
        }
        return pending
    }

    /// Runs an attempt to its end: sends its offer (`offer` builds it from the attempt id, the
    /// `ice` and the expiry; it throws `.channel(.tooLarge)` for one that doesn't fit, which
    /// then loses candidates from the end), sends it again while no answer comes back, applies
    /// the answer and waits for the data channel, then runs `then` over it.
    ///
    /// The Mac holds an offer for a few seconds while it gathers, and a reply without an answer
    /// means it is still at it: the same offer goes again. `503` ends the attempt at once: the
    /// Mac isn't connected to the relay. A `429` waits its `Retry-After`. A request that failed
    /// on the way may have reached the Mac, so the attempt goes on until its deadline. An
    /// attempt given up before its answer was applied, after an offer went out, is left open if
    /// `keepIfGivenUp` says so; otherwise it closes.
    ///
    /// `viaHub`: the replies are a hub's, whose removal of this device (`unpaired`, or `revoked`)
    /// is about the hub, never the Mac behind it: the attempt ends with `Reason.hubRemoved`; and
    /// only a hub says `unreachable`. Each offer goes only while `linked` says yes.
    func drive<T: Sendable>(
        _ pending: PendingAttempt, keys: DeviceKeys, enrollment: Int64?, viaHub: Bool = false,
        linked: HubLink.Check? = nil,
        progress: @escaping @Sendable (InternetProgress) -> Void,
        keepIfGivenUp: (() -> Bool)? = nil,
        offer: (Data, Ice, UInt64) throws(ConnectionError) -> Offer,
        then: (any InternetAttempt, String) async throws(ConnectionError) -> T
    ) async throws(ConnectionError) -> Outcome<T> {
        var applied = false
        do throws(ConnectionError) {
            func build() throws(ConnectionError) -> Offer {
                guard var ice = pending.ice else { throw .unexpected("the attempt has no ice") }
                while true {
                    do throws(ConnectionError) {
                        return try offer(pending.id, ice, pending.expires)
                    } catch .channel(.tooLarge) {
                        guard ice.dropOne() else { throw .unexpected("the offer doesn't fit a relay request") }
                        pending.ice = ice
                    }
                }
            }
            let noAnswerAt = ContinuousClock.now + timing.noAnswer
            var told = false
            var retry = timing.retry
            var mayHaveGone = pending.mayHaveReached
            var lastFailure: ConnectionError?
            var answer: Ice?
            while answer == nil {
                let now = ContinuousClock.now
                // Sent only while an answer could still be applied.
                if now >= pending.openBy - timing.minimumLeft - .seconds(1) {
                    throw mayHaveGone ? ConnectionError.noAnswer : lastFailure ?? .noAnswer
                }
                postingForTests.withLock { $0.take() }?()
                if let until = quietUntil(pending.hostKey) {
                    // The gateway asked to wait (for this attempt or another).
                    guard until < pending.openBy - timing.minimumLeft - .seconds(1) else {
                        let left = UInt64(max(1, (until - now).components.seconds + 1))
                        throw mayHaveGone ? ConnectionError.noAnswer : .relay(.rateLimited(retryAfter: left))
                    }
                    try await Self.sleep(until: until)
                    continue
                }
                // Through a hub the user turned off, or forgot, meanwhile: nothing goes.
                if let linked, await !linked() { throw .hubUnlinked }
                let request = try build()
                // Only now is the attempt offered: one given up meanwhile sends nothing.
                let sending = pending.sending()
                guard sending.go else { throw .closed }
                if sending.first { progress(.offered) }
                var wait = timing.again
                let result: Result<String?, RelayError>
                do throws(RelayError) {
                    result = .success(try await send(request.message, request.grant, request.signer))
                } catch {
                    result = .failure(error)
                }
                switch result {
                case .success(let reply):
                    mayHaveGone = true
                    pending.reached()
                    retry = timing.retry
                    switch reply.flatMap({ read($0, pending: pending, keys: keys, viaHub: viaHub) }) {
                    case .answer(let theirs)?: answer = theirs
                    case .reject("busy")? where viaHub:
                        // Named by `establish`.
                        throw ConnectionError.hubBusy(hub: "")
                    case .reject("revoked")? where viaHub:
                        throw ConnectionError.network(ConnectionError.Reason.hubRemoved)
                    case .unpaired(let e)? where viaHub && e == enrollment:
                        throw ConnectionError.network(ConnectionError.Reason.hubRemoved)
                    case .reject(let code)?: throw Self.rejected(code)
                    case .unpaired(let e)? where e == enrollment: throw ConnectionError.unpaired(enrollment: e)
                    case .unpaired?, nil: break
                    }
                case .failure(let error):
                    if Task.isCancelled {
                        // Given up with the request on its way: it may have reached the Mac.
                        pending.reached()
                        throw .closed
                    }
                    let failure = ConnectionError.relay(error)
                    lastFailure = failure
                    switch error {
                    case .offline:
                        throw failure
                    case .rateLimited(let after):
                        holdOffers(to: pending.hostKey, for: after)
                        wait = .zero
                    case .noReply:
                        mayHaveGone = true
                        pending.reached()
                    case .replayed:
                        // The next one has an id of its own.
                        wait = .zero
                    case .network, .malformed, .refused(500..., _):
                        // Never as fast as the failures come: growing, with jitter.
                        mayHaveGone = true
                        pending.reached()
                        wait = retry * Double.random(in: 0.75...1.25)
                        retry = min(retry * 2, timing.maxRetry)
                    case .badURL, .tooLarge, .refused:
                        throw failure
                    }
                }
                if !told, ContinuousClock.now >= noAnswerAt {
                    told = true
                    progress(.noAnswerYet)
                }
                if answer == nil, wait > .zero { try await Self.sleep(for: wait) }
            }
            pending.answered()
            // An answer to an offer that left before the link was turned off: not applied.
            if let linked, await !linked() { throw .hubUnlinked }
            let left = pending.openBy - ContinuousClock.now
            guard left >= timing.minimumLeft else {
                pending.close(.closed)
                return .again
            }
            applied = true
            try pending.transport.apply(remote: answer!, openWithin: min(left, timing.afterAnswer))
            progress(.answered)
            let path = try await pending.transport.opened()
            let done = try await then(pending.transport, path)
            pending.settled()
            return .done(done)
        } catch {
            if keepIfGivenUp != nil, let givingUp = givingUpForTests.withLock({ $0.take() }) { await givingUp() }
            if !applied, Task.isCancelled, pending.mayHaveReached, !pending.isClosed, keepIfGivenUp?() == true {
                throw error
            }
            pending.close(error)
            throw error
        }
    }

    /// Reads a reply: sealed by the attempt's pinned host key, a fresh signaling message about
    /// this attempt. A rejection that doesn't fit the attempt's mode
    /// (docs/spec/05-protocol.md#signaling-messages: `revoked` for a device, `pairing_closed`
    /// for a pairing, `busy` for either, `unreachable` from a hub), or anything else, reads as
    /// `nil`.
    private func read(_ reply: String, pending: PendingAttempt, keys: DeviceKeys, viaHub: Bool) -> AttemptReply? {
        guard let json = try? SealedMessage.fromHost(reply, hostKey: pending.hostKey, deviceID: keys.id, box: keys.box)
        else { return nil }
        let signal = replay.withLock { Signal.parse(json, now: unixNow(), replay: &$0) }
        switch signal {
        case .rtcAnswer(let attempt, let ice)? where attempt == pending.id:
            return .answer(ice)
        case .rtcReject(let attempt, let code)? where attempt == pending.id:
            switch (code, pending.mode) {
            case ("busy", _), ("revoked", .device), ("pairing_closed", .pairing): return .reject(code)
            case ("unreachable", .device) where viaHub: return .reject(code)
            default: return nil
            }
        case .unpaired(let enrollment)? where pending.mode == .device:
            return .unpaired(enrollment)
        default:
            return nil
        }
    }

    private static func sleep(for duration: Duration) async throws(ConnectionError) {
        do { try await Task.sleep(for: duration) } catch { throw .closed }
    }

    private static func sleep(until instant: ContinuousClock.Instant) async throws(ConnectionError) {
        do { try await Task.sleep(until: instant) } catch { throw .closed }
    }

    static func rejected(_ code: String) -> ConnectionError {
        switch code {
        case "busy": .network(ConnectionError.Reason.busy)
        // Sealed with the pinned host key, so the Mac's own word: it removed this device.
        case "revoked": .unpaired(enrollment: nil)
        case "pairing_closed": .pairingRefused(MacText(ConnectionError.Reason.codeClosed))
        // Only a hub sends it; the attempt names the hub and the Mac behind it.
        case "unreachable": .hubUnreachable(hub: "", mac: "")
        default: .unexpected("the Mac refused the connection (\(code))")
        }
    }
}

extension SignalMessage {
    /// `rtc.offer`, for `attempt` (16 bytes): it expires with the attempt. `forward`, for an
    /// attempt through a hub, is the Mac's address behind it (`HubLink.forward`).
    public static func rtcOffer(attempt: Data, ice: Ice, expires: UInt64, forward: String? = nil) -> Data {
        var fields: [(String, JSONText)] = [
            ("t", .string("rtc.offer")), ("id", .string(randomMessageID())), ("expires", .uint(expires)),
            ("attempt", .string(Base64URL.encode(attempt))), ("ice", ice.jsonText),
        ]
        if let forward { fields.append(("forward", .string(forward))) }
        return Data(JSONText.object(fields).serialized.utf8)
    }

    /// `pair.offer` for the link's ticket, with the device's keys and the proof of `T`:
    /// `HMAC-SHA-256(T, "denrei-pair-offer/2" || attempt || sign_key || box_key)`.
    public static func pairOffer(attempt: Data, ice: Ice, expires: UInt64, link: PairingLink, keys: DeviceKeys) -> Data {
        let signKey = keys.signer.publicKey.sec1
        let boxKey = keys.boxKey.x963Representation
        let proof = pairOfferProof(ticket: link.ticket, attempt: attempt, signKey: signKey, boxKey: boxKey)
        let fields: [(String, JSONText)] = [
            ("t", .string("pair.offer")), ("id", .string(randomMessageID())), ("expires", .uint(expires)),
            ("attempt", .string(Base64URL.encode(attempt))), ("ice", ice.jsonText),
            ("ticket", .string(Base64URL.encode(Data(SHA256.hash(data: link.ticket))))),
            ("sign_key", .string(Base64URL.encode(signKey))), ("box_key", .string(Base64URL.encode(boxKey))),
            ("proof", .string(Base64URL.encode(proof))),
        ]
        return Data(JSONText.object(fields).serialized.utf8)
    }

    static func pairOfferProof(ticket: Data, attempt: Data, signKey: Data, boxKey: Data) -> Data {
        var mac = HMAC<SHA256>(key: SymmetricKey(data: ticket))
        mac.update(data: Data("denrei-pair-offer/2".utf8))
        mac.update(data: attempt)
        mac.update(data: signKey)
        mac.update(data: boxKey)
        return Data(mac.finalize())
    }
}
