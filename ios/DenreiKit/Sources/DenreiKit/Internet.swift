import CryptoKit
import Foundation
import Synchronization

// The device's side of the internet path (docs/spec/04-transport.md#signaling): a `denrei-rtc`
// attempt, an `rtc.offer` (or `pair.offer`) sealed to the host and pushed through the
// gateway, the answer from a sealed push, and the channel on the data channel once it opens.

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
    /// No answer yet after `InternetTiming.noAnswer`: the Mac may not be running or awake, or
    /// a push was delayed. The attempt goes on, and a late answer is still used.
    case noAnswerYet
    /// The Mac answered; the two sides are connecting.
    case answered
}

/// The internet path's timers (docs/spec/04-transport.md#signaling).
public struct InternetTiming: Sendable {
    /// A device attempt's lifetime: the offer's `expires`, and the attempt's `open_by`. APNs
    /// can hold a push to the Mac app for minutes, so the offer lasts that long; it stays
    /// below the push's own lifetime (`PushLifetime.request`).
    public var expiry: Duration = .seconds(300)
    /// A pairing attempt's lifetime: within the pairing code's own 5 minutes.
    public var pairingExpiry: Duration = .seconds(60)
    /// After the answer, the channel must open within this, or the network can't connect
    /// directly.
    public var afterAnswer: Duration = .seconds(10)
    /// An answer with less time than this left isn't applied: a new attempt starts.
    public var minimumLeft: Duration = .seconds(3)
    /// Without an answer this long, the app says the Mac didn't answer, and the offer goes
    /// again.
    public var noAnswer: Duration = .seconds(15)
    /// The wait before the next repeat of the offer, doubling each time.
    public var resend: Duration = .seconds(10)

    public init() {}

    func lifetime(_ mode: InternetAnswers.Mode) -> Duration {
        mode == .device ? expiry : pairingExpiry
    }
}

/// The answer to an attempt, or its rejection, from a sealed push the pinned host signed.
enum AttemptReply: Sendable, Equatable {
    case answer(Ice)
    case reject(String)
}

/// The device's pending internet attempts, keyed by host and attempt id: answers from sealed
/// pushes reach their attempt here (docs/spec/04-transport.md#signaling, "Attempt binding").
public final class InternetAnswers: Sendable {
    public enum Mode: String, Sendable {
        case device
        case pairing
    }

    /// The device keeps at most this many attempts open.
    public static let maxOpen = 8

    struct Key: Hashable {
        let host: KeyID
        let attempt: Data
    }

    private struct Entry {
        let mode: Mode
        /// The host's key, pinned (during pairing, the key from the QR code).
        let hostKey: P256.Signing.PublicKey
        let events: Inbox<AttemptEvent>
    }

    private let entries = Mutex<[Key: Entry]>([:])

    public init() {}

    /// Registers a pending attempt.
    func open(host: P256.Signing.PublicKey, mode: Mode, attempt: Data) throws(ConnectionError) -> Inbox<AttemptEvent> {
        let events = Inbox<AttemptEvent>()
        let key = Key(host: KeyID(publicKey: host), attempt: attempt)
        let added = entries.withLock { e in
            guard e.count < Self.maxOpen, e[key] == nil else { return false }
            e[key] = Entry(mode: mode, hostKey: host, events: events)
            return true
        }
        guard added else { throw .network(ConnectionError.Reason.tooManyAttempts) }
        return events
    }

    func close(host: KeyID, attempt: Data) {
        entries.withLock { _ = $0.removeValue(forKey: Key(host: host, attempt: attempt)) }
    }

    /// The pinned key of a host this device is pairing with over the internet, if it has a
    /// pending attempt: the key to open that host's pushes with.
    public func pairingKey(for host: String) -> P256.Signing.PublicKey? {
        entries.withLock { e in
            e.first { $0.key.host.text == host && $0.value.mode == .pairing }?.value.hostKey
        }
    }

    /// Hands an `rtc.answer` or `rtc.reject` to its attempt. `host` is the host whose pinned
    /// key opened the push. Anything else, a message for an attempt this device doesn't have
    /// pending with that host, or a rejection that doesn't fit the attempt's mode
    /// (docs/spec/05-protocol.md#signaling-messages: `revoked` for a device, `pairing_closed`
    /// for a pairing, `busy` for either) is dropped: false then.
    @discardableResult
    public func deliver(_ signal: Signal, from host: KeyID) -> Bool {
        let (attempt, reply): (Data, AttemptReply)
        switch signal {
        case .rtcAnswer(let a, let ice): (attempt, reply) = (a, .answer(ice))
        case .rtcReject(let a, let code): (attempt, reply) = (a, .reject(code))
        default: return false
        }
        guard let entry = entries.withLock({ $0[Key(host: host, attempt: attempt)] }) else { return false }
        if case .reject(let code) = reply {
            switch (code, entry.mode) {
            case ("busy", _), ("revoked", .device), ("pairing_closed", .pairing): break
            default: return false
            }
        }
        entry.events.append(.reply(reply))
        return true
    }

    var count: Int { entries.withLock { $0.count } }
}

/// What an attempt waits for: a reply, the end of a POST of its offer (with the
/// gateway's error, if any), or the time to look at its timers.
enum AttemptEvent: Sendable, Equatable {
    case reply(AttemptReply)
    /// The POST with this token ended.
    case posted(UInt64, GatewayError?)
    /// The wait with this token reached its deadline.
    case tick(UInt64)
}

/// The internet path of one device: its `denrei-rtc` instance (started at the first attempt),
/// the pending attempts, and the gateway the offers go through.
public final class InternetPath: Sendable {
    /// Sends a push request through the gateway.
    public typealias Post = @Sendable (PushBody) async throws(GatewayError) -> Void

    public let answers = InternetAnswers()
    let timing: InternetTiming
    private let post: Post
    private let config: Mutex<RtcInstance.Config>
    private let instance = Mutex<(any InternetRtc)?>(nil)

    /// `config` sets up the `denrei-rtc` instance; the interfaces follow `setInterfaces`.
    public init(config: RtcInstance.Config = RtcInstance.Config(), timing: InternetTiming = InternetTiming(), post: @escaping Post) {
        self.config = Mutex(config)
        self.timing = timing
        self.post = post
    }

    /// With a stand-in for `denrei-rtc`, for tests.
    init(rtc: any InternetRtc, timing: InternetTiming, post: @escaping Post) {
        config = Mutex(RtcInstance.Config())
        instance.withLock { $0 = rtc }
        self.timing = timing
        self.post = post
    }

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
    private func begin(_ mode: InternetAnswers.Mode) throws(ConnectionError) -> any InternetAttempt {
        do throws(ConnectionError) {
            return try rtc().beginAttempt(openWithin: timing.lifetime(mode))
        } catch {
            instance.withLock { i in if i is RtcInstance { i = nil } }
            return try rtc().beginAttempt(openWithin: timing.lifetime(mode))
        }
    }

    // MARK: Device mode

    /// Connects to a paired host over the internet path as this device: an `rtc.offer`
    /// through the gateway, then the channel handshake, `hello` and `welcome` on the data
    /// channel. `reply` is this device's push address for the host, when the host may not
    /// have it yet. Throws `.noAnswer` when the Mac doesn't answer within the attempt's
    /// lifetime, and `.noDirectPath` when it answered but the channel didn't open.
    public func connect(
        to host: PairedHost, keys: DeviceKeys, hello: Hello, reply: Signed? = nil,
        progress: @escaping @Sendable (InternetProgress) -> Void = { _ in }
    ) async throws(ConnectionError) -> ChannelSession.Connected {
        let reconnection = try await reconnect(to: host, keys: keys, hello: hello, reply: reply, kept: nil, progress: progress)
        guard case .connected(let connected) = reconnection else { throw .unexpected("resumed no channel") }
        return connected
    }

    /// As `connect`, but the data channel first resumes `kept`, a channel whose transport
    /// was lost or is to move to this path (docs/spec/06-security.md#channel-resumption),
    /// which then goes on without `hello`. Once the host refuses it, `kept` has ended, and
    /// the channel handshake follows on the same data channel.
    public func reconnect(
        to host: PairedHost, keys: DeviceKeys, hello: Hello, reply: Signed? = nil, kept: ChannelSession?,
        progress: @escaping @Sendable (InternetProgress) -> Void = { _ in }
    ) async throws(ConnectionError) -> ChannelSession.Reconnection {
        let kept = await ChannelSession.Kept(kept, attached: true)
        switch try await establish(to: host, keys: keys, reply: reply, kept: kept, progress: progress) {
        case .opened(let opened): return .connected(try await ChannelSession.welcome(opened, hello: hello, enrollment: host.enrollment))
        case .resumed(let moved): return .resumed(moved)
        }
    }

    /// The internet path up to the end of the channel handshake, or of the resumption of
    /// `kept` on the data channel, which decides the winner in device mode
    /// (docs/spec/04-transport.md#signaling).
    func establish(
        to host: PairedHost, keys: DeviceKeys, reply: Signed?, kept: ChannelSession.Kept?,
        progress: @escaping @Sendable (InternetProgress) -> Void
    ) async throws(ConnectionError) -> ChannelSession.Established {
        guard host.usableHostPush(device: keys.signer.publicKey) != nil else {
            throw .unexpected(ConnectionError.Reason.noPushAddress)
        }
        // The offer is a sealed message: it names the enrollment, which a `welcome` gives.
        guard host.enrollment != nil else {
            throw .unexpected(SealedPush.Failure.noEnrollment.description)
        }
        while true {
            try checkQuiet(host.key, .device)
            let pending = try await start(hostKey: host.key, mode: .device)
            let outcome = try await drive(pending, progress: progress) {
                attempt, ice, expires throws(ConnectionError) -> PushBody in
                let message = SignalMessage.rtcOffer(attempt: attempt, ice: ice, expires: expires, reply: reply)
                do throws(SealedPush.Failure) {
                    return try SealedPush.toHost(message, host: host, keys: keys, urgent: true)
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
    /// Runs once, in a POST about to look at its host's cooldown: for tests.
    let postingForTests = Mutex<(@Sendable () -> Void)?>(nil)

    /// Pairs over the internet path: a `pair.offer` with the link's pairing address, then the
    /// pairing handshake and request on the data channel. `reply` is this device's push
    /// address for the host (`ios`), where the answer goes: a short-lived one of its own
    /// (`PushRegistration.replyAddress`), as pairing may yet fail. The ticket allows one attempt: a
    /// pairing given up after its offer went out is resumed by the next call with the same
    /// link while that attempt's deadline holds; after that, or once an attempt failed, the
    /// link is refused, and pairing needs a new one.
    public func pair(
        _ link: PairingLink, keys: DeviceKeys, name: String, model: String, reply: Signed,
        progress: Pairing.Progress? = nil,
        attempts: @escaping @Sendable (InternetProgress) -> Void = { _ in }
    ) async throws(ConnectionError) -> Pairing {
        guard link.pairingAddress != nil else { throw .unexpected("this pairing link has no pairing address") }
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
                        link, ticket: ticket, keys: keys, name: name, model: model, reply: reply,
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
        _ link: PairingLink, ticket: Data, keys: DeviceKeys, name: String, model: String, reply: Signed,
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
            outcome = try await drive(pending, progress: attempts, keepIfGivenUp: { [weak self] in
                self?.keep(pending, ticket: ticket) ?? false
            }) { attempt, ice, expires throws(ConnectionError) -> PushBody in
                let message: Data
                do throws(DenreiError) {
                    message = try SignalMessage.pairOffer(
                        attempt: attempt, ice: ice, expires: expires, reply: reply, link: link, keys: keys)
                } catch {
                    throw .channel(error)
                }
                do throws(SealedPush.Failure) {
                    return try SealedPush.toPairing(message, link: link, keys: keys)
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
                // Kept for the next call with the link: that call settles it.
                guard pending.wasOffered, t.kept[ticket] !== pending else { return }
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
    private func checkQuiet(_ host: P256.Signing.PublicKey, _ mode: InternetAnswers.Mode) throws(ConnectionError) {
        var room = timing.lifetime(mode) - timing.minimumLeft - .seconds(1)
        if mode == .device { room = min(room, timing.noAnswer) }
        guard let until = quietUntil(host), until - .now >= room else { return }
        let left = (until - .now).components.seconds + 1
        throw .gateway(.rateLimited(retryAfter: UInt64(max(1, left))))
    }

    // MARK: One attempt

    enum Outcome<T: Sendable>: Sendable {
        case done(T)
        /// The answer came too late to apply: the attempt closed, and a new one may start.
        case again
    }

    /// An attempt from its start to its end: the `denrei-rtc` attempt, its registration for
    /// answers, its `ice` and deadline.
    final class PendingAttempt: Sendable {
        let id = Data((0..<16).map { _ in UInt8.random(in: .min ... .max) })
        let hostKey: P256.Signing.PublicKey
        let openBy: ContinuousClock.Instant
        /// `openBy` on the wall clock, for the messages.
        let expires: UInt64
        let transport: any InternetAttempt
        let events: Inbox<AttemptEvent>
        private let answers: InternetAnswers
        private struct State {
            var ice: Ice?
            /// A POST of its offer has gone out (it may have reached the Mac).
            var offered = false
            /// Its answer was taken.
            var answered = false
            var closed = false
            var token: UInt64 = 0
        }
        private let state = Mutex(State())

        init(
            hostKey: P256.Signing.PublicKey, mode: InternetAnswers.Mode, timing: InternetTiming,
            transport: any InternetAttempt, answers: InternetAnswers
        ) throws(ConnectionError) {
            self.hostKey = hostKey
            let lifetime = timing.lifetime(mode)
            openBy = ContinuousClock.now + lifetime
            expires = unixNow() + UInt64(lifetime.components.seconds)
            self.transport = transport
            self.answers = answers
            events = try answers.open(host: hostKey, mode: mode, attempt: id)
        }

        var ice: Ice? {
            get { state.withLock { $0.ice } }
            set { state.withLock { $0.ice = newValue } }
        }

        var wasOffered: Bool { state.withLock { $0.offered } }
        var wasAnswered: Bool { state.withLock { $0.answered } }

        /// A token for a POST or a wait, unique over the attempt's life (also across a
        /// resumed pairing), so their events can't be taken for another's.
        func nextToken() -> UInt64 {
            state.withLock { s in
                s.token += 1
                return s.token
            }
        }
        /// A POST of the offer goes out now, unless the attempt is closed (given up without
        /// being kept). `first` tells the first one.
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
            answers.close(host: KeyID(publicKey: hostKey), attempt: id)
        }

        /// Ends the attempt: its `denrei-rtc` attempt, and its place among the pending ones.
        func close(_ reason: ConnectionError) {
            let first = state.withLock { s in
                defer { s.closed = true }
                return !s.closed
            }
            guard first else { return }
            answers.close(host: KeyID(publicKey: hostKey), attempt: id)
            events.finish(reason)
            transport.close(reason)
        }
    }

    /// Begins an attempt, registers it for answers, and gathers its candidates.
    private func start(hostKey: P256.Signing.PublicKey, mode: InternetAnswers.Mode) async throws(ConnectionError)
        -> PendingAttempt
    {
        let transport = try begin(mode)
        let pending: PendingAttempt
        do throws(ConnectionError) {
            pending = try PendingAttempt(hostKey: hostKey, mode: mode, timing: timing, transport: transport, answers: answers)
        } catch {
            transport.close(error)
            throw error
        }
        do throws(ConnectionError) {
            pending.ice = try await transport.gathered()
        } catch {
            pending.close(error)
            throw error
        }
        return pending
    }

    /// Runs an attempt to its end: sends its offer (`offer` builds the push from the attempt
    /// id, the `ice` and the expiry; it throws `.channel(.tooLarge)` for one that doesn't fit,
    /// which then loses candidates from the end), sends it again while no answer comes,
    /// applies the answer and waits for the data channel, then runs `then` over it.
    ///
    /// The POSTs run beside the wait for the answer, which may come before the gateway's
    /// response does. A POST the gateway refused didn't go out: a `429` waits its
    /// `Retry-After`, and the push address being gone (`410`, or `403` for its binding) ends
    /// the attempt. One that failed otherwise may have gone out, so the attempt waits on
    /// until its deadline. An attempt given up before its answer was applied, after an offer
    /// went out, is left open if `keepIfGivenUp` says so; otherwise it closes.
    func drive<T: Sendable>(
        _ pending: PendingAttempt, progress: @escaping @Sendable (InternetProgress) -> Void,
        keepIfGivenUp: (() -> Bool)? = nil,
        offer: (Data, Ice, UInt64) throws(ConnectionError) -> PushBody,
        then: (any InternetAttempt, String) async throws(ConnectionError) -> T
    ) async throws(ConnectionError) -> Outcome<T> {
        var applied = false
        do throws(ConnectionError) {
            func build() throws(ConnectionError) -> PushBody {
                guard var ice = pending.ice else { throw .unexpected("the attempt has no ice") }
                while true {
                    do throws(ConnectionError) {
                        return try offer(pending.id, ice, pending.expires)
                    } catch .channel(.tooLarge) {
                        guard ice.dropOne() else { throw .unexpected("push_too_large: the offer doesn't fit a push") }
                        pending.ice = ice
                    }
                }
            }
            let start = ContinuousClock.now
            let noAnswerAt = start + timing.noAnswer
            // A resumed attempt (pairing) goes out again at once.
            var postAt: ContinuousClock.Instant? = start
            var resendAt = start + timing.noAnswer
            var backoff = timing.resend
            /// After a failed POST that may have gone out: 2 s, doubling, up to the resend
            /// interval.
            var failureDelay: Duration = .seconds(2)
            // A POST still on its way when the wait ends finishes on its own: its outcome
            // (a `Retry-After`, a gone address) still counts for the host.
            var posting: (token: UInt64, task: Task<Void, Never>)?
            var mayHaveGone = pending.wasOffered
            var lastFailure: ConnectionError?
            var told = false
            var answer: Ice?
            while answer == nil {
                let now = ContinuousClock.now
                if now >= pending.openBy { throw mayHaveGone ? ConnectionError.noAnswer : lastFailure ?? .noAnswer }
                if posting == nil, let at = postAt, now >= at {
                    postAt = nil
                    if let until = quietUntil(pending.hostKey) {
                        // The gateway asked to wait (for this attempt or another).
                        if !mayHaveGone, until >= pending.openBy - timing.minimumLeft {
                            let left = UInt64(max(1, (until - now).components.seconds + 1))
                            throw ConnectionError.gateway(.rateLimited(retryAfter: left))
                        }
                        postAt = until
                    } else if !pending.wasOffered || pending.openBy - now > timing.minimumLeft + .seconds(1) {
                        // Sent again only while an answer could still be applied.
                        let body = try build()
                        let events = pending.events
                        let token = pending.nextToken()
                        let host = pending.hostKey
                        posting = (token, Task { [post, weak self] in
                            if let posting = self?.postingForTests.withLock({ $0.take() }) { posting() }
                            // The host may have started to cool down since this was planned
                            // (another attempt's 429): not sent then.
                            if let until = self?.quietUntil(host) {
                                let left = UInt64(max(1, (until - .now).components.seconds + 1))
                                events.append(.posted(token, .rateLimited(retryAfter: left)))
                                return
                            }
                            // Only now is the attempt offered: one given up meanwhile sends nothing.
                            let sending = pending.sending()
                            guard sending.go else { return }
                            if sending.first { progress(.offered) }
                            do throws(GatewayError) {
                                try await post(body)
                                events.append(.posted(token, nil))
                            } catch {
                                // Kept for the host at once, whether or not the attempt still
                                // waits for this POST.
                                if case .rateLimited(let after) = error { self?.holdOffers(to: host, for: after) }
                                events.append(.posted(token, error))
                            }
                        })
                    }
                }
                var wake = pending.openBy
                if let postAt { wake = min(wake, postAt) }
                if !told { wake = min(wake, noAnswerAt) }
                let event = try await next(pending, until: wake)
                let after = ContinuousClock.now
                if !told, after >= noAnswerAt {
                    told = true
                    progress(.noAnswerYet)
                }
                switch event {
                case .reply(.answer(let theirs))?:
                    answer = theirs
                case .reply(.reject(let code))?:
                    throw Self.rejected(code)
                case .posted(let token, _)? where token != posting?.token:
                    // A POST of an earlier run of this attempt (a pairing resumed meanwhile).
                    break
                case .posted(_, nil)?:
                    posting = nil
                    mayHaveGone = true
                    failureDelay = .seconds(2)
                    postAt = max(resendAt, after)
                    resendAt = max(resendAt, after) + backoff
                    backoff *= 2
                case .posted(_, let error?)?:
                    posting = nil
                    let failure = ConnectionError.gateway(error)
                    lastFailure = failure
                    switch Self.postFailure(error) {
                    case .gone:
                        throw failure
                    case .notSent(let retryAfter):
                        let at = after + .seconds(Int64(clamping: retryAfter))
                        // Nothing went out, and nothing can before the deadline.
                        if !mayHaveGone, at >= pending.openBy - timing.minimumLeft { throw failure }
                        postAt = max(resendAt, at)
                    case .refused:
                        if !mayHaveGone { throw failure }
                    case .maybeSent:
                        // Never as fast as the failures come: at least 1 s, growing up to
                        // the resend interval, with jitter.
                        mayHaveGone = true
                        let delay = max(.seconds(1), min(failureDelay, backoff) * Double.random(in: 0.75...1.25))
                        failureDelay *= 2
                        postAt = max(resendAt, after + delay)
                    }
                case .tick?, nil:
                    break
                }
            }
            pending.answered()
            let left = pending.openBy - ContinuousClock.now
            guard left >= timing.minimumLeft else {
                pending.close(.closed)
                return .again
            }
            applied = true
            try pending.transport.apply(remote: answer!, openWithin: min(left, timing.afterAnswer))
            progress(.answered)
            let path = try await pending.transport.opened()
            return .done(try await then(pending.transport, path))
        } catch {
            if keepIfGivenUp != nil, let givingUp = givingUpForTests.withLock({ $0.take() }) { await givingUp() }
            if !applied, Task.isCancelled, pending.wasOffered, !pending.isClosed, keepIfGivenUp?() == true {
                throw error
            }
            pending.close(error)
            throw error
        }
    }

    private enum PostFailure {
        /// The address can't be used again.
        case gone
        /// The gateway didn't send it; try again after this many seconds.
        case notSent(retryAfter: UInt64)
        /// The gateway refused it for good.
        case refused
        /// The request may have reached the Mac.
        case maybeSent
    }

    private static func postFailure(_ error: GatewayError) -> PostFailure {
        switch error {
        case .unregistered: .gone
        case .refused(403, let reason) where reason.hasPrefix("binding"): .gone
        case .rateLimited(let after): .notSent(retryAfter: after)
        case .refused(let status, _) where status >= 500: .maybeSent
        case .badURL, .tooLarge, .refused: .refused
        case .network, .malformed: .maybeSent
        }
    }

    /// How many events the attempts' waits took, for tests: a wait that spins shows here.
    let wakeups = Mutex(0)

    /// The next event of the attempt, or `nil` at `deadline`. Each wait's timer has its own
    /// token: the tick of an earlier wait (its timer may fire as it is cancelled) is passed
    /// over.
    private func next(_ pending: PendingAttempt, until deadline: ContinuousClock.Instant) async throws(ConnectionError)
        -> AttemptEvent?
    {
        let token = pending.nextToken()
        let events = pending.events
        let timer = Task {
            do { try await Task.sleep(until: deadline) } catch { return }
            events.append(.tick(token))
        }
        defer { timer.cancel() }
        while true {
            let event = try await events.next()
            wakeups.withLock { $0 += 1 }
            switch event {
            case .tick(let t): if t == token { return nil }
            default: return event
            }
        }
    }

    static func rejected(_ code: String) -> ConnectionError {
        switch code {
        case "busy": .network(ConnectionError.Reason.busy)
        // Sealed with the pinned host key, so the Mac's own word: it removed this device.
        case "revoked": .unpaired(enrollment: nil)
        case "pairing_closed": .pairingRefused(MacText(ConnectionError.Reason.codeClosed))
        default: .unexpected("the Mac refused the connection (\(code))")
        }
    }
}

extension SignalMessage {
    /// `rtc.offer`, for `attempt` (16 bytes): it expires with the attempt.
    public static func rtcOffer(attempt: Data, ice: Ice, expires: UInt64, reply: Signed?) -> Data {
        var fields: [(String, JSONText)] = [
            ("t", .string("rtc.offer")), ("id", .string(PushBody.randomID())), ("expires", .uint(expires)),
            ("attempt", .string(Base64URL.encode(attempt))), ("ice", ice.jsonText),
        ]
        if let reply { fields.append(("reply", reply.json)) }
        return Data(JSONText.object(fields).serialized.utf8)
    }

    /// `pair.offer` for the link's ticket, with the device's keys and the proof of `T`:
    /// `HMAC-SHA-256(T, "denrei-pair-offer/1" || attempt || sign_key || box_key ||
    /// SHA-256(reply.body || "." || reply.sig))`.
    public static func pairOffer(
        attempt: Data, ice: Ice, expires: UInt64, reply: Signed, link: PairingLink, keys: DeviceKeys
    ) throws(DenreiError) -> Data {
        let signKey = keys.signer.publicKey.sec1
        let boxKey = keys.boxKey.x963Representation
        let proof = pairOfferProof(ticket: link.ticket, attempt: attempt, signKey: signKey, boxKey: boxKey, reply: reply)
        let fields: [(String, JSONText)] = [
            ("t", .string("pair.offer")), ("id", .string(PushBody.randomID())), ("expires", .uint(expires)),
            ("attempt", .string(Base64URL.encode(attempt))), ("ice", ice.jsonText), ("reply", reply.json),
            ("ticket", .string(Base64URL.encode(Data(SHA256.hash(data: link.ticket))))),
            ("sign_key", .string(Base64URL.encode(signKey))), ("box_key", .string(Base64URL.encode(boxKey))),
            ("proof", .string(Base64URL.encode(proof))),
        ]
        return Data(JSONText.object(fields).serialized.utf8)
    }

    static func pairOfferProof(ticket: Data, attempt: Data, signKey: Data, boxKey: Data, reply: Signed) -> Data {
        var mac = HMAC<SHA256>(key: SymmetricKey(data: ticket))
        mac.update(data: Data("denrei-pair-offer/1".utf8))
        mac.update(data: attempt)
        mac.update(data: signKey)
        mac.update(data: boxKey)
        mac.update(data: Data(SHA256.hash(data: Data((reply.body + "." + reply.sig).utf8))))
        return Data(mac.finalize())
    }
}

extension SealedPush {
    /// Seals a `pair.offer` to the host of `link` and wraps it as an urgent `sealed` push
    /// with the link's pairing address, signed with the pairing push key derived from the
    /// ticket. Checks both budgets.
    public static func toPairing(
        _ message: Data, link: PairingLink, keys: DeviceKeys, now: UInt64 = unixNow()
    ) throws(Failure) -> PushBody {
        let sender = PushBytes.pairPushKey(ticket: link.ticket)
        guard let signed = link.pairingAddress, let address = try? Address(signed),
              (try? address.binding.ownerKey())?.sec1 == link.hostKey.sec1,
              (try? address.senderKey())?.sec1 == sender.publicKey.sec1,
              address.body.purpose == .pair, address.binding.app == PairedHost.hostSlot, address.valid(at: now)
        else { throw .noAddress }
        let sealed: Data
        do {
            sealed = try Sealed.seal(
                .command, hostID: link.hostID, deviceID: keys.id, signer: keys.signer, recipient: link.boxKey,
                payload: message)
        } catch {
            throw .crypto(error)
        }
        let text = Base64URL.encode(sealed)
        let from = keys.id.text
        let request = RequestBody(
            kind: "sealed", urgent: true, from: from, expires: min(now + PushLifetime.request, address.expires),
            payload: .string(text))
        let body: PushBody
        do { body = try PushBody(sender: sender, address: signed, request: request) } catch { throw .crypto(error) }
        guard PushBudget.fits(body, app: address.binding.app, urgent: true, from: from, sealed: text) else {
            throw .tooLarge
        }
        return body
    }

    /// Opens a sealed push from the host whose pinned key is `hostKey`, such as one this
    /// device is pairing with.
    public static func fromHost(
        _ sealed: Data, hostKey: P256.Signing.PublicKey, deviceID: KeyID, box: P256.KeyAgreement.PrivateKey
    ) throws(DenreiError) -> Data {
        try Sealed.open(.push, hostID: KeyID(publicKey: hostKey), deviceID: deviceID, sender: hostKey, recipient: box, sealed: sealed)
    }
}
