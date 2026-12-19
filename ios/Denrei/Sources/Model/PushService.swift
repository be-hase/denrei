import CryptoKit
import DenreiKit
import Foundation
import UIKit

/// What the build says about push (Info.plist, from Config/*.xcconfig).
struct PushConfig: Equatable {
    /// `sandbox` or `production`.
    var env: String
    /// The binding's topic: the app's bundle ID.
    var topic: String
    /// The gateway; `nil` when the build names none (a host under `.invalid`).
    var gateway: String?

    static var bundle: PushConfig {
        let info = Bundle.main
        let env = info.object(forInfoDictionaryKey: "DenreiPushEnvironment") as? String == "production" ? "production" : "sandbox"
        let url = info.object(forInfoDictionaryKey: "DenreiGatewayURL") as? String ?? ""
        return PushConfig(env: env, topic: info.bundleIdentifier ?? "com.example.denrei", gateway: configured(url))
    }

    /// The gateway URL, unless it is empty or a placeholder.
    static func configured(_ text: String) -> String? {
        let text = text.trimmingCharacters(in: .whitespaces)
        guard let host = URLComponents(string: text)?.host?.lowercased(), !host.isEmpty else { return nil }
        return host == "invalid" || host.hasSuffix(".invalid") ? nil : text
    }
}

/// When to try again: the bind steps and resending addresses. Times are Unix seconds.
struct PushSchedule: Equatable {
    /// A challenge is answered within this long of its `t` (the gateway takes 10 minutes).
    static let challengeWindow: UInt64 = 600
    static let clockSkew: UInt64 = 60

    /// Whether a challenge of time `t` can still be confirmed.
    static func fresh(challenge t: UInt64, now: UInt64) -> Bool {
        t <= now + clockSkew && now < t + challengeWindow
    }

    /// The wait after bind attempt number `attempts` (from 0): the challenge may come late,
    /// so at least 5 minutes, then doubling up to an hour.
    static func bindDelay(attempts: Int) -> UInt64 {
        max(300, min(3600, 60 << UInt64(min(attempts, 6))))
    }

    /// The wait before sending an unacknowledged address again as a push: from a minute,
    /// doubling up to 6 hours.
    static func resendDelay(attempts: Int) -> UInt64 {
        min(6 * 3600, 60 << UInt64(min(attempts, 9)))
    }

    var attempts = 0
    var next: UInt64 = 0

    func due(_ now: UInt64) -> Bool { now >= next }

    /// Schedules the next try after one more attempt, or after `retryAfter` if the gateway
    /// asked for longer.
    mutating func tried(now: UInt64, delay: (Int) -> UInt64, retryAfter: UInt64? = nil) {
        next = now + max(delay(attempts), retryAfter ?? 0)
        attempts += 1
    }

    mutating func reset() { self = PushSchedule() }
}

/// What the push side needs from the app: the device's keys and the paired hosts.
@MainActor
protocol PushHosts: AnyObject {
    var hosts: [HostConnection] { get }
    func host(_ id: String) -> HostConnection?
    func deviceKeys() throws -> DeviceKeys
    /// The box private key, which opens the pushes hosts seal to this device.
    func boxKey() throws -> P256.KeyAgreement.PrivateKey?
    /// The pending internet attempts, which take the answers to them.
    var internetAnswers: InternetAnswers? { get }
    /// The Mac removed this device, and said so: the host goes from the list (sending it
    /// nothing), and the user is told. False if the list without it couldn't be saved.
    @discardableResult
    func removedByHost(_ connection: HostConnection) -> Bool
}

/// Runs `work`, but returns `fallback` once `limit` has passed, and cancels `work`. It
/// doesn't wait for a cancelled `work` to wind down (a request that ignores cancellation, say).
/// It can't cut into a stretch of `work` that runs without suspending on the main actor:
/// nothing else runs there meanwhile, the timer included. Those stretches are short here
/// (sealing, JSON, small file writes); the waits are on the network, and they suspend. A
/// `work` that ends after the deadline still gets `fallback`: the time is up either way.
@MainActor
func withDeadline<T: Sendable>(
    _ limit: Duration, fallback: T, _ work: @escaping @MainActor @Sendable () async -> T
) async -> T {
    // Fixed now: the timer may get the main actor late, and must not start counting then.
    let deadline = ContinuousClock.now + limit
    let race = DeadlineRace<T>()
    return await withCheckedContinuation { continuation in
        race.continuation = continuation
        race.worker = Task {
            let value = await work()
            // Read after the work: it may have held the main actor past the deadline, before
            // the timer could run.
            race.finish(ContinuousClock.now < deadline ? value : fallback)
        }
        race.timer = Task {
            try? await Task.sleep(until: deadline, clock: .continuous)
            race.finish(fallback)
        }
    }
}

/// The first of `withDeadline`'s work and timer to finish.
@MainActor
private final class DeadlineRace<T: Sendable> {
    var continuation: CheckedContinuation<T, Never>?
    var worker: Task<Void, Never>?
    var timer: Task<Void, Never>?

    func finish(_ value: T) {
        guard let continuation else { return }
        self.continuation = nil
        continuation.resume(returning: value)
        worker?.cancel()
        timer?.cancel()
    }
}

extension URL {
    /// Keeps the file out of backups: it holds this device's push token or host locators,
    /// which belong to this device only.
    func excludeFromBackup() {
        var url = self
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try? url.setResourceValues(values)
    }
}

/// This device's push side: the APNs registration and its binding at the gateway, the
/// device's push addresses for its hosts, and the sealed pushes exchanged with them
/// (docs/spec/04-transport.md#bindings, docs/spec/05-protocol.md#signaling-messages).
///
/// In the foreground, a worker binds and gives each host this device's address. A push that
/// wakes the app in the background does only what it must, within `backgroundBudget`: it
/// confirms a challenge, or keeps a new address of the Mac app's and acknowledges it; after
/// a sealed push from a host it also renews this device's address for that host where due.
/// A background app refresh (`refresh()`) runs the worker's steps once, so a device whose
/// app isn't opened still renews its addresses (docs/spec/04-transport.md#push-addresses).
@MainActor
@Observable
final class PushService {
    enum Status: Equatable {
        /// The build names no gateway: pairing and connecting work on the local network only.
        case unconfigured
        case waitingForToken
        case notRegistered(String)
        case binding
        case bound(until: Date)
        case failed(String)
    }

    private(set) var status: Status
    private(set) var registration: PushRegistration
    /// The Macs this device is unpaired from, until both ends have dropped the pairing.
    let unpairings: Unpairings

    /// The app's state; set by its owner.
    weak var model: (any PushHosts)?
    /// A host acknowledged a Live Activity's address (slot `liveactivity:<id>`).
    var activityAcked: ((KeyID, String, UInt64) -> Void)?
    /// Runs after each step (bindings and addresses are current then).
    var stepped: (() -> Void)?
    /// The push-to-start binding attempts.
    private var startBinds = PushSchedule()

    /// All a background push may take: iOS gives the app about 30 seconds.
    static let backgroundBudget: Duration = .seconds(20)
    /// Each request made from the background.
    static let backgroundTimeout: TimeInterval = 8

    private let config: PushConfig
    /// For the foreground worker.
    private let gateway: GatewayClient?
    /// Whether the build names a gateway, so pushes can go at all.
    var canPush: Bool { gateway != nil }
    /// For background work: short timeouts.
    private let quick: GatewayClient?
    private let url: URL
    private let seenURL: URL
    /// A bind challenge to confirm, and the token it came for.
    private var challenge: (c: Data, t: UInt64, token: String)?
    /// The bind attempts for `bindsToken`.
    private var binds = PushSchedule()
    private var bindsToken: String?
    private var resends: [String: PushSchedule] = [:]
    private var replay: ReplayGuard
    private var ticking: Task<Void, Never>?
    private var again = false
    private var timer: Task<Void, Never>?
    private var active = false
    /// A background app refresh is running: the steps use short timeouts.
    private var refreshing = false
    /// The time of a background run is up: until the app is active again or another run
    /// starts, the steps issue and send nothing more.
    private var backgroundOver = false

    /// How often the steps run while the app is active.
    private static let interval: Duration = .seconds(300)

    /// `directory` holds `push.json` (the registration) and `push-seen.json` (the ids of the
    /// messages received). `send` replaces the network, in tests.
    init(
        config: PushConfig = .bundle, directory: URL = URL.applicationSupportDirectory,
        send: GatewayClient.Send? = nil, unpairings: Unpairings = Unpairings()
    ) {
        self.config = config
        self.unpairings = unpairings
        url = directory.appending(path: "push.json")
        seenURL = directory.appending(path: "push-seen.json")
        gateway = config.gateway.flatMap { try? GatewayClient(base: $0, send: send) }
        quick = config.gateway.flatMap { try? GatewayClient(base: $0, timeout: Self.backgroundTimeout, send: send) }
        var registration = (try? Data(contentsOf: url)).flatMap { try? JSONDecoder().decode(PushRegistration.self, from: $0) }
            ?? PushRegistration(env: config.env, topic: config.topic)
        // Another build (environment or bundle ID): its token doesn't apply. Another gateway:
        // the token does, but the binding needs to be made there.
        let token = registration.env == config.env && registration.topic == config.topic ? registration.token : nil
        _ = registration.set(token: token, env: config.env, topic: config.topic, gateway: config.gateway)
        self.registration = registration
        replay = (try? Data(contentsOf: seenURL)).flatMap { try? JSONDecoder().decode(ReplayGuard.self, from: $0) }
            ?? ReplayGuard()
        status = gateway == nil ? .unconfigured : .waitingForToken
        // Files from a version that didn't exclude them leave the backups now, not at the
        // next write.
        for file in [url, seenURL] where FileManager.default.fileExists(atPath: file.path(percentEncoded: false)) {
            file.excludeFromBackup()
        }
    }

    /// Stores the registration. False if it couldn't: what depends on it being stored (a
    /// new address generation) must then not go out.
    @discardableResult
    private func save() -> Bool {
        write(registration, to: url)
    }

    @discardableResult
    private func write(_ value: some Encodable, to url: URL) -> Bool {
        do {
            let data = try JSONEncoder().encode(value)
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            // Read by pushes that arrive in the background, after the first unlock.
            try data.write(to: url, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
            url.excludeFromBackup()
            return true
        } catch {
            Log.shared.add("cannot save \(url.lastPathComponent): \(error)")
            return false
        }
    }

    // MARK: APNs registration

    func registered(token: Data) {
        let hex = token.map { String(format: "%02x", $0) }.joined()
        if registration.set(token: hex, env: config.env, topic: config.topic, gateway: config.gateway) {
            challenge = nil
            save()
            Log.shared.add("push: new APNs token")
        }
        tick()
    }

    func registrationFailed(_ error: any Error) {
        Log.shared.add("push: cannot register for remote notifications: \(error)")
        if gateway != nil { status = .notRegistered(error.localizedDescription) }
    }

    // MARK: Foreground

    func becameActive() {
        active = true
        backgroundOver = false
        tick()
        timer?.cancel()
        timer = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: Self.interval)
                guard !Task.isCancelled else { return }
                self?.tick()
            }
        }
    }

    func enteredBackground() {
        active = false
        timer?.cancel()
        timer = nil
    }

    // MARK: Steps

    /// Runs the steps (binding, then addresses), one run at a time; a call during a run
    /// makes it run once more. The task ends when no run is left.
    @discardableResult
    func tick() -> Task<Void, Never> {
        if let ticking {
            again = true
            return ticking
        }
        let task = Task {
            repeat {
                again = false
                await step()
            } while again
            ticking = nil
        }
        ticking = task
        return task
    }

    private func step() async {
        guard let gateway = refreshing ? quick : gateway, let model, let keys = try? model.deviceKeys() else { return }
        // Sealed with the Mac app's address: no binding of this device's needed.
        await tellUnpaired(gateway, keys: keys)
        guard registration.token != nil else { return }
        await bind(gateway, keys: keys)
        await bindStart(gateway, keys: keys)
        await refreshAddresses(gateway, keys: keys, hosts: model.hosts)
        stepped?()
    }

    // MARK: Background app refresh

    /// Runs the steps once from a background app refresh, within `backgroundBudget`: renews
    /// the binding where due, and issues and pushes this device's addresses for its hosts
    /// where due. False if time ran out.
    func refresh() async -> Bool {
        refreshing = true
        backgroundOver = false
        defer { refreshing = false }
        let done = await withDeadline(Self.backgroundBudget, fallback: false) { [weak self] in
            guard let self else { return true }
            await tick().value
            return true
        }
        if !done { stopBackgroundWork() }
        return done
    }

    /// The background time is up (the run's deadline, or iOS expired the task): a step
    /// still under way goes on to no further host. Until the app is active again.
    func stopBackgroundWork() {
        if !active { backgroundOver = true }
    }

    /// When the next background app refresh is wanted: a day from now, or in an hour when
    /// an address waits for its acknowledgement or is due to be issued anew (its binding
    /// changed, say), or a Mac waits to be told of an unpairing. iOS decides when it runs.
    func nextRefresh(now: UInt64 = unixNow()) -> Date {
        let owner = try? model?.deviceKeys().signer.publicKey
        let bound = owner.flatMap { registration.currentBinding(owner: $0, now: now) } != nil
        let soon = registration.issued.values.contains { $0.pending }
            || registration.startIssued.values.contains { $0.pending }
            || owner.map { registration.renewalDue(owner: $0, now: now) } ?? false
            // A paired host that has no address yet (paired before the first binding).
            || bound && (model?.hosts ?? []).contains { registration.issued[$0.id] == nil }
            // A Mac still to be told by push this device unpaired itself (one told only on the
            // local network is told in the foreground).
            || owner.map { owner in unpairings.all.contains { $0.kind == .telling && $0.reachable(device: owner, now: now) } } ?? false
        return Date(timeIntervalSince1970: TimeInterval(now + (soon ? 3600 : 86_400)))
    }

    // MARK: Live Activities

    /// The push-to-start token from ActivityKit (docs/spec/08-notifications.md#tokens).
    func registered(startToken: Data) {
        let hex = startToken.map { String(format: "%02x", $0) }.joined()
        guard registration.set(startToken: hex) else { return }
        startBinds = PushSchedule()
        save()
        _ = tick()
    }

    /// Asks for the push-to-start token's child binding when it has none under the current
    /// binding (a new token, or the binding renewed).
    private func bindStart(_ gateway: GatewayClient, keys: DeviceKeys) async {
        let now = unixNow()
        guard registration.needsStartBinding(owner: keys.signer.publicKey, now: now), startBinds.due(now),
              let token = registration.startToken,
              let (parent, _) = registration.currentBinding(owner: keys.signer.publicKey, now: now)
        else { return }
        if let wait = childBindWait(now: now) {
            startBinds.tried(now: now, delay: PushSchedule.bindDelay, retryAfter: wait)
            return
        }
        do {
            let binding = try await childBind(gateway, token: token, app: ChildBinding.start, parent: parent, keys: keys, now: now)
            guard registration.startToken == token else { return }
            try registration.accept(startBinding: binding, owner: keys.signer.publicKey, now: unixNow())
            startBinds = PushSchedule()
            save()
            Log.shared.add("push: push-to-start bound")
        } catch {
            Log.shared.add("push: cannot bind push-to-start: \(error)")
            startBinds.tried(now: now, delay: PushSchedule.bindDelay, retryAfter: (error as? GatewayError)?.retryAfter)
        }
    }

    /// A child binding for one Live Activity's update token (hex), under the current binding,
    /// and that binding's signature.
    func activityBinding(token: String, keys: DeviceKeys) async throws -> (binding: Signed, parent: String) {
        guard let gateway else { throw GatewayError.malformed }
        let now = unixNow()
        guard let (parent, _) = registration.currentBinding(owner: keys.signer.publicKey, now: now) else {
            throw ConnectionError.unexpected("not bound at the gateway yet")
        }
        if let wait = childBindWait(now: now) { throw GatewayError.rateLimited(retryAfter: wait) }
        let binding = try await childBind(gateway, token: token, app: ChildBinding.activity, parent: parent, keys: keys, now: now)
        return (binding, parent.sig)
    }

    /// Asks for a child binding; a `Retry-After` holds back every child binding under the
    /// same parent token (the gateway counts them together), across restarts of the app.
    private func childBind(
        _ gateway: GatewayClient, token: String, app: String, parent: Signed, keys: DeviceKeys, now: UInt64
    ) async throws -> Signed {
        // The parent token asked under, whatever it is by the time the answer comes.
        let parentToken = registration.token
        do {
            return try await gateway.bindChild(token: token, app: app, parent: parent, owner: keys.signer, t: now)
        } catch {
            if let after = error.retryAfter, let parentToken {
                let until = unixNow() + after
                let stored = Self.childBindAfter
                if stored?.token != parentToken || (stored?.until ?? 0) < until {
                    Self.childBindAfter = (parentToken, until)
                }
            }
            throw error
        }
    }

    /// Seconds until child bindings may be asked for again under the current parent token.
    private func childBindWait(now: UInt64) -> UInt64? {
        guard let stored = Self.childBindAfter, stored.token == registration.token, stored.until > now else { return nil }
        return stored.until - now
    }

    private static var childBindAfter: (token: String, until: UInt64)? {
        get {
            guard let stored = UserDefaults.standard.dictionary(forKey: "childBindAfter"),
                  let token = stored["token"] as? String, let until = (stored["until"] as? NSNumber)?.uint64Value
            else { return nil }
            return (token, until)
        }
        set {
            UserDefaults.standard.set(
                newValue.map { ["token": $0.token, "until": NSNumber(value: $0.until)] }, forKey: "childBindAfter")
        }
    }

    /// Whether `binding` (an activity's, made under the binding signed `parent`) is still
    /// under the current binding: one made under a binding since renewed is asked for again.
    func current(activityBinding binding: Signed, parent recorded: String?, keys: DeviceKeys) -> Bool {
        guard let (parent, _) = registration.currentBinding(owner: keys.signer.publicKey, now: unixNow()),
              parent.sig == recorded, let body = try? binding.decode(BindingBody.self)
        else { return false }
        return ChildBinding.fits(binding, app: ChildBinding.activity, token: body.token, parent: parent)
            && unixNow() < body.expires
    }

    /// A new address of this device for a Live Activity, for `host`: stored before it is
    /// returned, so its generation is never handed out twice.
    func activityAddress(binding: Signed, host: PairedHost, keys: DeviceKeys) throws -> (address: Signed, gen: UInt64) {
        let before = registration
        let issued = try registration.childAddress(binding: binding, for: host.key, signer: keys.signer, now: unixNow())
        guard save() else {
            registration = before
            throw ConnectionError.unexpected("cannot store the address")
        }
        return (issued.address, issued.gen)
    }

    /// Posts a sealed message to a host (`liveactivity.token` or `.end`, a Stop), from the
    /// foreground or the background (short timeouts).
    func post(sealed message: Data, to connection: HostConnection, keys: DeviceKeys, urgent: Bool) async -> Sent {
        guard let quick else { return .noAddress }
        let body: PushBody
        do {
            body = try SealedPush.toHost(message, host: connection.host, keys: keys, urgent: urgent)
        } catch .noAddress {
            return .noAddress
        } catch {
            return .later(nil)
        }
        do {
            try await quick.push(body)
            return .sent
        } catch {
            if case .unregistered = error { addressGone(body) }
            if case .refused(403, let reason) = error, reason.hasPrefix("binding") { addressGone(body) }
            return .later(error.retryAfter)
        }
    }

    /// The bind attempts of `token`: those of another token don't count.
    private func schedule(for token: String) -> PushSchedule {
        bindsToken == token ? binds : PushSchedule()
    }

    private func setSchedule(_ schedule: PushSchedule, for token: String) {
        bindsToken = token
        binds = schedule
    }

    private func bind(_ gateway: GatewayClient, keys: DeviceKeys) async {
        _ = await confirmChallenge(gateway, keys: keys)
        guard let token = registration.token else { return }
        let now = unixNow()
        let owner = keys.signer.publicKey
        let current = registration.currentBinding(owner: owner, now: now)
        if let current { status = .bound(until: Date(timeIntervalSince1970: TimeInterval(current.body.expires))) }
        var schedule = schedule(for: token)
        guard registration.needsBinding(owner: owner, now: now), schedule.due(now) else { return }
        if current == nil { status = .binding }
        do {
            // A binding that is still valid is renewed under the owner's own budget.
            let renew = try current.map { try GatewayClient.renewal(of: $0.signed, t: now, signer: keys.signer) }
            do {
                try await gateway.bind(
                    token: token, app: PushRegistration.app, owner: Base64URL.encode(owner.sec1), renew: renew)
            } catch {
                // The answer is about a token that has been replaced meanwhile: ignored.
                guard registration.token == token else { return }
                if renew != nil, case .refused(403, _) = error {
                    // The gateway won't renew this binding (it may not be one it can check):
                    // bind afresh at once.
                    Log.shared.add("push: the gateway refused the renewal (\(error)); binding anew")
                    registration.dropBinding()
                    save()
                    setSchedule(PushSchedule(), for: token)
                    again = true
                    return
                }
                throw error
            }
            guard registration.token == token else { return }
            // The challenge comes as a quiet push; without one, ask again later.
            schedule.tried(now: now, delay: PushSchedule.bindDelay)
            setSchedule(schedule, for: token)
        } catch {
            guard registration.token == token else { return }
            Log.shared.add("push: cannot ask for a binding: \(error)")
            schedule.tried(now: now, delay: PushSchedule.bindDelay, retryAfter: (error as? GatewayError)?.retryAfter)
            setSchedule(schedule, for: token)
            if registration.currentBinding(owner: owner, now: unixNow()) == nil {
                status = .failed(error.userText)
            }
        }
    }

    /// Confirms the pending challenge, if it is for the current token and fresh. True when it
    /// gave a binding.
    private func confirmChallenge(_ gateway: GatewayClient, keys: DeviceKeys) async -> Bool {
        guard let (c, t, token) = challenge else { return false }
        challenge = nil
        let now = unixNow()
        guard token == registration.token, PushSchedule.fresh(challenge: t, now: now) else { return false }
        let owner = keys.signer.publicKey
        do {
            let binding = try await gateway.confirm(token: token, app: PushRegistration.app, owner: keys.signer, t: t, c: c)
            guard registration.token == token else { return false }
            try registration.accept(binding: binding, owner: owner, now: unixNow())
            setSchedule(PushSchedule(), for: token)
            save()
            if let current = registration.currentBinding(owner: owner, now: unixNow()) {
                status = .bound(until: Date(timeIntervalSince1970: TimeInterval(current.body.expires)))
            }
            Log.shared.add("push: bound")
            return true
        } catch {
            Log.shared.add("push: cannot confirm the binding: \(error)")
            // A network failure may pass: the challenge is tried again while fresh.
            if case .network? = error as? GatewayError, challenge == nil, registration.token == token {
                challenge = (c, t, token)
            }
            return false
        }
    }

    /// Issues this device's address for each host where needed, and gives the host the one
    /// it hasn't acknowledged: over the channel when there is one, otherwise as a quiet
    /// sealed `push.addresses`, with backoff.
    private func refreshAddresses(_ gateway: GatewayClient, keys: DeviceKeys, hosts: [HostConnection]) async {
        let paired = Set(hosts.map(\.id))
        var forgotten = false
        for id in Set(registration.issued.keys).union(registration.startIssued.keys) where !paired.contains(id) {
            if let key = try? KeyID(text: id) { registration.forget(host: key) }
            resends[id] = nil
            forgotten = true
        }
        if forgotten { save() }
        for connection in hosts {
            // The background time ran out meanwhile: the rest waits for the next run.
            if backgroundOver, !active { return }
            // Forgotten meanwhile (the loop waits on the network): nothing more for it.
            guard stillPaired(connection) else { continue }
            switch connection.state {
            case .online:
                _ = issue(for: connection, keys: keys)
                _ = issueStart(for: connection, keys: keys)
                connection.offerAddress()
            case .connecting:
                // The channel will take it, or the next run pushes it.
                _ = issue(for: connection, keys: keys)
                _ = issueStart(for: connection, keys: keys)
            case .offline, .failed:
                await pushPendingAddress(to: connection, keys: keys, via: gateway)
            }
        }
    }

    /// Whether `connection` is still one of the app's hosts: one forgotten gets no new
    /// address, and none is pushed to it.
    private func stillPaired(_ connection: HostConnection) -> Bool {
        model?.host(connection.id) === connection
    }

    /// When the Mac app's address for this device expires, if the device holds a usable one:
    /// this device's own address for that host is renewed to outlast it.
    private func hostExpires(_ connection: HostConnection, keys: DeviceKeys, now: UInt64) -> UInt64? {
        connection.host.usableHostPush(device: keys.signer.publicKey, now: now)?.expires
    }

    /// This device's current address for a host, issued anew where needed. A new one is
    /// stored before it goes anywhere, so its generation is never handed out twice; one that
    /// can't be stored is taken back and not used.
    private func issue(for connection: HostConnection, keys: DeviceKeys) -> PushRegistration.Issued? {
        guard stillPaired(connection) else { return nil }
        let before = registration
        do {
            let now = unixNow()
            guard let (rec, fresh) = try registration.address(
                for: connection.host.key, signer: keys.signer, now: now, hostExpires: hostExpires(connection, keys: keys, now: now))
            else { return nil }
            if fresh {
                guard save() else {
                    registration = before
                    return nil
                }
                resends[connection.id] = nil
            }
            return rec
        } catch {
            Log.shared.add("push: cannot issue an address: \(error)")
            return nil
        }
    }

    /// This device's push-to-start address for a host, issued anew where needed (stored
    /// first, as `issue` does).
    private func issueStart(for connection: HostConnection, keys: DeviceKeys) -> PushRegistration.Issued? {
        guard stillPaired(connection) else { return nil }
        let before = registration
        do {
            let now = unixNow()
            guard let (rec, fresh) = try registration.startAddress(
                for: connection.host.key, signer: keys.signer, now: now, hostExpires: hostExpires(connection, keys: keys, now: now))
            else { return nil }
            if fresh {
                guard save() else {
                    registration = before
                    return nil
                }
                resends[connection.id] = nil
            }
            return rec
        } catch {
            Log.shared.add("push: cannot issue a push-to-start address: \(error)")
            return nil
        }
    }

    /// Pushes this device's addresses to a host that hasn't acknowledged them, when its
    /// backoff allows.
    private func pushPendingAddress(to connection: HostConnection, keys: DeviceKeys, via gateway: GatewayClient) async {
        guard stillPaired(connection) else { return }
        var addresses: [String: Signed] = [:]
        if let issued = issue(for: connection, keys: keys), issued.pending {
            addresses[PushRegistration.app] = issued.address
        }
        if let start = issueStart(for: connection, keys: keys), start.pending {
            addresses[PushRegistration.startSlot] = start.address
        }
        guard !addresses.isEmpty else { return }
        let now = unixNow()
        var schedule = resends[connection.id] ?? PushSchedule()
        guard schedule.due(now) else { return }
        let message = SignalMessage.pushAddresses(addresses, now: now)
        switch await send(message, to: connection, keys: keys, via: gateway) {
        case .sent, .gone:
            schedule.tried(now: now, delay: PushSchedule.resendDelay)
        case .later(let retryAfter):
            schedule.tried(now: now, delay: PushSchedule.resendDelay, retryAfter: retryAfter)
        case .noAddress:
            break
        }
        if stillPaired(connection) { resends[connection.id] = schedule }
    }

    /// This device's address for a host about to be paired over the internet path, where
    /// the Mac's answer to the offer goes: a one-off, short-lived one, as pairing may yet
    /// fail. Stored before it is returned; `nil` without a binding.
    func pairingReply(hostKey: P256.Signing.PublicKey, keys: DeviceKeys) -> Signed? {
        guard gateway != nil else { return nil }
        let before = registration
        do {
            guard let reply = try registration.replyAddress(for: hostKey, signer: keys.signer, now: unixNow()) else {
                return nil
            }
            // Not stored: not sent (the pairing then goes on the local network only).
            guard save() else {
                registration = before
                return nil
            }
            return reply
        } catch {
            Log.shared.add("push: cannot issue an address: \(error)")
            return nil
        }
    }

    /// A host was just paired (or paired again): the new enrollment holds none of this
    /// device's addresses, so new ones are issued and given to it, and an unpairing kept
    /// from before is over.
    func paired(host: KeyID) {
        registration.forget(host: host)
        resends[host.text] = nil
        save()
        unpairings.remove(host.text)
    }

    /// The device's address for a host while the host hasn't acknowledged it.
    func pendingAddress(for host: PairedHost) -> Signed? {
        guard let keys = try? model?.deviceKeys() else { return nil }
        return registration.pending(for: host.id, owner: keys.signer.publicKey, now: unixNow())?.address
    }

    /// The device's push-to-start address for a host while the host hasn't acknowledged it.
    func pendingStartAddress(for host: PairedHost) -> Signed? {
        guard let keys = try? model?.deviceKeys() else { return nil }
        return registration.pendingStart(for: host.id, owner: keys.signer.publicKey, now: unixNow())?.address
    }

    /// The host acknowledged this device's addresses.
    func acknowledged(host: KeyID, _ acks: [(slot: String, gen: UInt64)]) {
        var changed = false
        for ack in acks where ack.slot.hasPrefix("liveactivity:") {
            activityAcked?(host, String(ack.slot.dropFirst("liveactivity:".count)), ack.gen)
        }
        for ack in acks where registration.acknowledged(host: host, slot: ack.slot, gen: ack.gen) { changed = true }
        if changed {
            resends[host.text] = nil
            save()
        }
    }

    func forget(host: KeyID) {
        registration.forget(host: host)
        resends[host.text] = nil
        save()
    }

    // MARK: Sealed pushes

    /// Posts the internet path's offers (sealed and urgent), in the foreground: `nil` when
    /// the build names no gateway. A Mac address the gateway refuses for good (`410`, or
    /// `403` for its binding) is marked gone, so no further offers go to it.
    var offers: InternetPath.Post? {
        guard let gateway else { return nil }
        return { [weak self] body throws(GatewayError) in
            do throws(GatewayError) {
                try await gateway.push(body)
            } catch .unregistered {
                await self?.addressGone(body)
                throw .unregistered
            } catch .refused(403, let reason) where reason.hasPrefix("binding") {
                await self?.addressGone(body)
                throw .refused(status: 403, message: reason)
            }
        }
    }

    /// Posts a notification action's sealed command (urgent), from the background: short
    /// timeouts. `nil` when the build names no gateway. A Mac address the gateway refuses
    /// for good is marked gone, as for offers.
    var actionPost: (@Sendable (PushBody) async throws(GatewayError) -> Void)? {
        guard let quick else { return nil }
        return { [weak self] body throws(GatewayError) in
            do throws(GatewayError) {
                try await quick.push(body)
            } catch .unregistered {
                await self?.addressGone(body)
                throw .unregistered
            } catch .refused(403, let reason) where reason.hasPrefix("binding") {
                await self?.addressGone(body)
                throw .refused(status: 403, message: reason)
            }
        }
    }

    /// The gateway refused a host's address for good, for an offer pushed with it.
    private func addressGone(_ body: PushBody) {
        guard let connection = model?.hosts.first(where: { $0.host.hostPush?.sig == body.address.sig }) else { return }
        Log.shared.add("push: the Mac's push address is no longer usable")
        _ = connection.updateHost { $0.hostPushGone(sig: body.address.sig) }
    }

    enum Sent: Equatable {
        case sent
        /// No usable address of the host's for this device.
        case noAddress
        /// The gateway refused the host's address for good (`410`, or `403` for its
        /// binding): it isn't used again, and only a newer one replaces it.
        case gone
        /// Try again later, not before `retryAfter` if given.
        case later(UInt64?)

        var retryAfter: UInt64? {
            if case .later(let after) = self { after } else { nil }
        }
    }

    /// Seals a signaling message to a host and pushes it through the gateway.
    private func send(_ message: Data, to connection: HostConnection, keys: DeviceKeys, via gateway: GatewayClient) async -> Sent {
        await send(message, to: connection.host, keys: keys, via: gateway) { sig in
            _ = connection.updateHost { $0.hostPushGone(sig: sig) }
        }
    }

    /// Seals a signaling message to `host` and pushes it through the gateway. `gone` gets the
    /// `sig` of a Mac address the gateway refused for good.
    private func send(
        _ message: Data, to host: PairedHost, keys: DeviceKeys, via gateway: GatewayClient, gone: (String) -> Void
    ) async -> Sent {
        let body: PushBody
        do {
            body = try SealedPush.toHost(message, host: host, keys: keys, urgent: false)
        } catch .noAddress {
            return .noAddress
        } catch {
            Log.shared.add("push: cannot seal for the Mac: \(error)")
            return .later(nil)
        }
        do {
            try await gateway.push(body)
            return .sent
        } catch .unregistered {
            Log.shared.add("push: the Mac's push address is no longer registered")
            gone(body.address.sig)
            return .gone
        } catch .refused(403, let reason) where reason.hasPrefix("binding") {
            // The Mac app's binding can't be used at this gateway (it moved, or the binding
            // ended): wait for a new address.
            Log.shared.add("push: the gateway refused the Mac's address (\(reason))")
            gone(body.address.sig)
            return .gone
        } catch {
            Log.shared.add("push: cannot push to the Mac: \(error)")
            return .later(error.retryAfter)
        }
    }

    // MARK: Unpairing

    /// This device unpaired itself from a host (Forget, or a pairing it didn't keep): its
    /// `unpaired` goes to the Mac until the Mac acknowledges it, on the channel (the caller),
    /// by push, or on a channel opened for it on the local network (`UnpairDelivery`). Kept
    /// before the host's addresses are forgotten, with this device's current one for the host,
    /// where the Mac's answer goes, and what finds the Mac on the local network.
    /// `onChannel`: the caller tries the open channel first, and the first push waits for
    /// `channelFailed` (or `channelWait`, should the app stop meanwhile), so the push doesn't
    /// end the channel before the Mac answers there.
    func unpair(_ host: PairedHost, onChannel: Bool = false) {
        let now = unixNow()
        // One kept for this pairing or a later one with the Mac (paired again, then forgotten,
        // before a stray answer of an earlier attempt came) stays: a later enrollment replaced
        // this one at the Mac.
        if let kept = unpairings.record(for: host.id.text), kept.kind == .telling,
           let later = kept.host.enrollment, let this = host.enrollment, later >= this {
            Log.shared.add("push: kept the unpairing of a later pairing with the Mac")
            return
        }
        let reply = registration.issued[host.id.text].flatMap { $0.expires > now ? $0.address : nil }
        var record = Unpairing(kind: .telling, host: host, reply: reply)
        if onChannel { record.next = now + Self.channelWait }
        unpairings.put(record)
        forget(host: host.id)
        if !onChannel { tick() }
    }

    /// How long an unpairing tried on the channel holds back its first push.
    static let channelWait: UInt64 = 30

    /// The Mac didn't acknowledge this device's `unpaired` on the channel: it goes by push now.
    func channelFailed(host: KeyID, enrollment: Int64?) {
        guard var record = unpairings.record(for: host.text), record.kind == .telling,
              record.host.enrollment == enrollment
        else { return }
        record.next = 0
        unpairings.put(record)
        tick()
    }

    /// The Mac took this device's `unpaired` (on the channel): nothing more to tell it.
    func unpairAcknowledged(host: KeyID, enrollment: Int64?) {
        guard let record = unpairings.record(for: host.text), record.kind == .telling,
              record.host.enrollment == enrollment
        else { return }
        unpairings.remove(host.text)
        Log.shared.add("push: the Mac took this device's unpairing")
    }

    /// The Mac removed this device, and said so on the channel (already acknowledged there)
    /// or in an `rtc.reject` (acknowledged now by push, with the enrollment held).
    func removedByHost(_ connection: HostConnection, acknowledged: Bool) {
        guard stillPaired(connection) else { return }
        Task { await removed(connection, acknowledged: acknowledged) }
    }

    /// The Mac removed this device: the host goes from the list without being told, and is
    /// kept to acknowledge a repeat of the Mac's `unpaired` while its address lasts.
    private func removed(_ connection: HostConnection, acknowledged: Bool) async {
        guard stillPaired(connection), let model, let keys = try? model.deviceKeys() else { return }
        Log.shared.add("push: the Mac removed this device")
        let host = connection.host
        let record = Unpairing(kind: .told, host: host, reply: nil)
        let saved = model.removedByHost(connection)
        forget(host: host.id)
        // Kept and acknowledged only once the removal is saved: else the Mac tells it again,
        // and the host, back after a restart, goes then.
        guard saved else { return }
        if record.reachable(device: keys.signer.publicKey, now: unixNow()) { unpairings.put(record) }
        guard !acknowledged, let quick else { return }
        await acknowledgeUnpaired(record, keys: keys, via: quick)
    }

    /// Sends `unpaired.ack` for `record` by push. A Mac address refused for good ends the
    /// record.
    private func acknowledgeUnpaired(_ record: Unpairing, keys: DeviceKeys, via gateway: GatewayClient) async {
        var record = record
        var gone = false
        _ = await send(SignalMessage.unpairedAck(), to: record.host, keys: keys, via: gateway) { sig in
            record.gone(sig: sig)
            gone = true
        }
        // Unless another has replaced it meanwhile.
        if gone, unpairings.record(for: record.id)?.host.enrollment == record.host.enrollment {
            unpairings.remove(record.id)
        }
    }

    /// Sends the `unpaired` of each Mac this device unpaired itself from whose turn has
    /// come, with backoff; drops those the Mac can no longer be told of (past their time, or
    /// with neither a usable address of the Mac app's nor a way to find the Mac on the local
    /// network), and those it removed this device from whose address expired.
    private func tellUnpaired(_ gateway: GatewayClient, keys: DeviceKeys) async {
        for var record in unpairings.all {
            if backgroundOver, !active { return }
            let now = unixNow()
            // Read again: an earlier send may have let another unpairing replace this one.
            guard let current = unpairings.record(for: record.id), current.kind == record.kind,
                  current.host.enrollment == record.host.enrollment
            else { continue }
            record = current
            guard record.kept(device: keys.signer.publicKey, now: now) else {
                unpairings.remove(record.id)
                if record.kind == .telling { Log.shared.add("push: the Mac can no longer be told of an unpairing") }
                continue
            }
            // Told on the local network only, once the Mac app's address is gone.
            guard record.kind == .telling, record.reachable(device: keys.signer.publicKey, now: now),
                  record.schedule.due(now)
            else { continue }
            // Where the Mac's answer goes: the address kept, or a short-lived one while it
            // lasts no more.
            if record.reply.flatMap({ try? Address($0) }).map({ $0.valid(at: now + 60) }) != true {
                record.reply = pairingReply(hostKey: record.host.key, keys: keys)
            }
            var gone = false
            let sent = await send(SignalMessage.unpaired(reply: record.reply, now: now), to: record.host, keys: keys, via: gateway) {
                record.gone(sig: $0)
                gone = true
            }
            // Settled meanwhile (an acknowledgement came, or it was paired again), or replaced
            // by another unpairing of a later pairing.
            guard let current = unpairings.record(for: record.id), current.kind == .telling,
                  current.host.enrollment == record.host.enrollment, current.attempts == record.attempts
            else { continue }
            // Still told on the local network, while it can be.
            if gone, !record.findable(now: unixNow()) {
                unpairings.remove(record.id)
                continue
            }
            var schedule = record.schedule
            schedule.tried(now: now, delay: PushSchedule.resendDelay, retryAfter: sent.retryAfter)
            record.schedule = schedule
            unpairings.put(record)
        }
    }

    /// A sealed push from a Mac this device is unpaired from, opened with its pinned key.
    private func receivedSealed(
        _ sealed: Data, unpairing record: Unpairing, keys: DeviceKeys, model: any PushHosts
    ) async -> UIBackgroundFetchResult {
        let signal: Signal?
        switch open(sealed, keys: keys, model: model, opener: { sealed, box throws in
            try SealedPush.fromHost(sealed, host: record.host, deviceID: keys.id, box: box)
        }) {
        case .signal(let s): signal = s
        case .result(let result): return result
        }
        switch signal {
        case .unpairedAck(let enrollment)? where record.kind == .telling && record.names(enrollment):
            unpairings.remove(record.id)
            Log.shared.add("push: the Mac took this device's unpairing")
            return .newData
        case .unpaired(let enrollment)? where record.names(enrollment):
            // The Mac dropped this device too (or asks again): acknowledged, and kept to
            // answer a repeat.
            var told = record
            told.becameTold()
            unpairings.put(told)
            guard let quick else { return .newData }
            await acknowledgeUnpaired(told, keys: keys, via: quick)
            return .newData
        case let signal? where signal.isRtc:
            guard let answers = model.internetAnswers else { return .noData }
            return deliver(signal, answers: answers, from: record.host.id)
        default:
            return .noData
        }
    }

    // MARK: Received pushes

    /// Handles a remote notification (a bind challenge, or a sealed message from a host)
    /// within `backgroundBudget`.
    func received(_ userInfo: [AnyHashable: Any]) async -> UIBackgroundFetchResult {
        let payload = PushPayload(userInfo)
        return await withDeadline(Self.backgroundBudget, fallback: .failed) { [weak self] in
            guard let self else { return .noData }
            return await handle(payload)
        }
    }

    private func handle(_ payload: PushPayload?) async -> UIBackgroundFetchResult {
        switch payload {
        case .bindChallenge(let c, let t)?:
            guard let quick, let token = registration.token, let keys = try? model?.deviceKeys() else { return .noData }
            challenge = (c, t, token)
            let bound = await confirmChallenge(quick, keys: keys)
            // The addresses wait for the foreground, or the next background refresh, which
            // is asked for sooner now that they are due; when it is now, they go at once.
            if bound, active { tick() }
            if bound, !active { PushRefresh.schedule(self) }
            return bound ? .newData : .failed
        case .sealed(let from, let sealed)?:
            return await receivedSealed(from: from, sealed)
        case nil:
            return .noData
        }
    }

    private func receivedSealed(from: String, _ sealed: Data) async -> UIBackgroundFetchResult {
        guard let model, let keys = try? model.deviceKeys() else { return .noData }
        guard let connection = model.host(from) else {
            // A Mac this device is unpaired from: only what settles the unpairing (and the
            // answer to an attempt of a pairing with it again).
            if let record = unpairings.record(for: from) {
                return await receivedSealed(sealed, unpairing: record, keys: keys, model: model)
            }
            // A host being paired over the internet path: only the answer to its attempt.
            guard let answers = model.internetAnswers, let hostKey = answers.pairingKey(for: from) else { return .noData }
            switch open(sealed, keys: keys, model: model, opener: { sealed, box throws in
                try SealedPush.fromHost(sealed, hostKey: hostKey, deviceID: keys.id, box: box)
            }) {
            case .signal(let signal):
                return deliver(signal, answers: answers, from: KeyID(publicKey: hostKey))
            case .result(let result):
                return result
            }
        }
        let signal: Signal?
        switch open(sealed, keys: keys, model: model, opener: { sealed, box throws in
            try SealedPush.fromHost(sealed, host: connection.host, deviceID: keys.id, box: box)
        }) {
        case .signal(let s): signal = s
        case .result(let result): return result
        }
        let result = await handle(signal, from: connection, keys: keys, model: model)
        // The host could push to this device: renew this device's address for it where due,
        // so it renews also when the app isn't opened. Not for a replay or an unreadable
        // message.
        if signal != nil, let quick { await pushPendingAddress(to: connection, keys: keys, via: quick) }
        return result
    }

    /// Acts on a signaling message from a paired host.
    private func handle(
        _ signal: Signal?, from connection: HostConnection, keys: DeviceKeys, model: any PushHosts
    ) async -> UIBackgroundFetchResult {
        switch signal {
        case .rtcAnswer?, .rtcReject?:
            guard let answers = model.internetAnswers else { return .noData }
            return deliver(signal, answers: answers, from: connection.host.id)
        case .hostAddress(let push, let discoveryKey)?:
            var update = AddressUpdate.ignored
            var changed = false
            let stored = connection.updateHost { host in
                // The address by its generation, the key by its epoch.
                (update, changed) = host.update(hostAddress: push, discoveryKey: discoveryKey, device: keys.signer.publicKey)
                return changed
            }
            // Not kept: not acknowledged, so the host sends it again.
            guard stored else { return .failed }
            let gen: UInt64
            switch update {
            case .new(let g), .same(let g): gen = g
            case .ignored: return changed ? .newData : .noData
            }
            guard let quick else { return .newData }
            // The acknowledgement goes by push at once: a channel may take too long.
            _ = await send(SignalMessage.addressAck(slot: PairedHost.hostSlot, gen: gen), to: connection, keys: keys, via: quick)
            // A new address of the Mac's: this device's own pending one can reach it now
            // (pushed by the caller), and is renewed if it would expire first.
            if case .new = update { resends[connection.id] = nil }
            return .newData
        case .addressAck(let slot, let gen)?:
            acknowledged(host: connection.host.id, [(slot, gen)])
            return .newData
        case .unpaired(let enrollment)?:
            // An old one, for an earlier pairing with this Mac, leaves this one alone.
            guard enrollment == connection.host.enrollment else {
                Log.shared.add("push: ignored an unpairing of another enrollment")
                return .noData
            }
            await removed(connection, acknowledged: false)
            return .newData
        case .unpairedAck?:
            return .noData
        case .other(let t)?:
            Log.shared.add("push: ignored \(t) from the Mac")
            return .noData
        case nil:
            return .noData
        }
    }

    private enum Opened {
        case signal(Signal?)
        case result(UIBackgroundFetchResult)
    }

    /// Opens a sealed push and checks it against the replay guard, which is kept before the
    /// message is acted on, so a replay is refused also after the app restarts. If it can't
    /// be kept, the message isn't acted on (nor acknowledged): the host sends it again.
    private func open(
        _ sealed: Data, keys: DeviceKeys, model: any PushHosts,
        opener: (Data, P256.KeyAgreement.PrivateKey) throws -> Data
    ) -> Opened {
        let json: Data
        do {
            guard let box = try model.boxKey() else { return .result(.noData) }
            json = try opener(sealed, box)
        } catch {
            Log.shared.add("push: cannot open a push from the Mac: \(error)")
            return .result(.failed)
        }
        let now = unixNow()
        let seen = replay
        replay.prune(now: now)
        let signal = Signal.parse(json, now: now, replay: &replay)
        if signal != nil, !write(replay, to: seenURL) {
            replay = seen
            return .result(.failed)
        }
        return .signal(signal)
    }

    /// Hands an `rtc.answer` or `rtc.reject` to the attempt it names, if one is pending for
    /// that host (docs/spec/04-transport.md#signaling): others are dropped.
    private func deliver(_ signal: Signal?, answers: InternetAnswers, from host: KeyID) -> UIBackgroundFetchResult {
        guard let signal, signal.isRtc else { return .noData }
        guard answers.deliver(signal, from: host) else {
            Log.shared.add("push: dropped an answer for no pending attempt")
            return .noData
        }
        return .newData
    }

    // MARK: Display

    var summary: String {
        switch status {
        case .unconfigured: String(localized: "Not set up in this build")
        case .waitingForToken: String(localized: "Waiting for APNs")
        case .notRegistered(let why): String(localized: "Not registered (\(why))")
        case .binding: String(localized: "Registering")
        case .bound(let until): String(localized: "Registered until \(until.formatted(date: .abbreviated, time: .omitted))")
        case .failed(let why): String(localized: "Failed (\(why))")
        }
    }
}

extension Signal {
    /// An answer to an internet attempt, or its rejection.
    var isRtc: Bool {
        switch self {
        case .rtcAnswer, .rtcReject: true
        default: false
        }
    }
}
