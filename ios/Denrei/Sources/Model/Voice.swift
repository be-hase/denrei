@preconcurrency import AVFoundation
import Foundation
import os
import Speech
import UIKit

// Voice input on the device (docs/spec/07-ios-app.md#voice-input, ADR-0007), and replies
// read aloud (#reading-replies-aloud). Audio never leaves the device.

/// Dictation with `SpeechAnalyzer` and `SpeechTranscriber`: what is said streams into
/// `draft` while listening.
@MainActor
@Observable
final class VoiceInput {
    enum State: Equatable {
        case idle
        /// Asking for the microphone, or getting the language's model.
        case preparing
        case listening
        /// Stopped: the last words are being recognized.
        case finishing
    }

    private(set) var state: State = .idle
    /// What was recognized so far: final text, then what may still change.
    var draft: String { finalized + volatile }
    private(set) var error: String?
    /// Words that help recognition (the session's files, identifiers, branches).
    var vocabulary: [String] = []
    /// Called once when the speaker has been quiet a while after saying something (hands-free);
    /// cleared once called, and when listening ends.
    var onSilence: (() -> Void)?
    /// What was heard before listening was cut short (an interruption, the route changing),
    /// to put in the draft for review; taken with `takeLeftover()`.
    private(set) var leftover: String?

    /// The words that won't change any more.
    private var finalized = ""
    /// The latest words, which may still change as more is heard.
    private var volatile = ""
    private var analyzer: SpeechAnalyzer?
    private var input: AsyncStream<AnalyzerInput>.Continuation?
    private var results: Task<Void, Never>?
    private var engine: AVAudioEngine?
    private var silenceWatch: Task<Void, Never>?
    /// When the microphone last picked up a voice (set from the audio thread).
    private var voiceHeard = VoiceActivity()
    /// When recognized text last changed.
    private var textChanged = ContinuousClock.now
    /// Ends listening when the audio is interrupted, or (hands-free) the headset goes.
    private var routeWatch: [any NSObjectProtocol] = []
    /// This dictation's hold on the audio session.
    private var lease: AudioRoute.Lease?
    /// The microphone is on (from just before the analyzer starts).
    private var capturing = false
    /// Set, from any thread, once this run's audio can't be trusted for hands-free: the
    /// headset went, the audio was interrupted or the engine's configuration changed.
    private var broken = Latch()
    /// The last stop's words are whole and sure, so they may be sent without review: the
    /// analyzer finished, recognition didn't fail, no audio was lost, and (hands-free) the
    /// headset stayed to the end.
    private(set) var lastStopSendable = false
    /// This run's recognition failed.
    private var recognitionFailed = false
    /// This run is hands-free.
    private var handsFree = false
    /// This run lost audio (frames skipped, or not converted), set from the audio thread.
    private var gapped = Latch()
    /// Moves on with every start, so a stale start or stop can't touch a newer one.
    private var generation = 0

    /// How long a pause ends hands-free dictation.
    static let silence: Duration = .seconds(2)

    #if DEBUG
    @ObservationIgnored private var demoMeter = VoiceActivity.Meter()

    init() {
        guard Demo.current == .voice else { return }
        state = .listening
        if ProcessInfo.processInfo.environment["DENREI_DEMO_TALK"] != nil {
            talk()
            return
        }
        finalized = Demo.dictated
        for i in 0..<60 {
            let level = i % 23 < 14 ? 0.25 + 0.6 * abs(sin(Float(i) * 0.9)) : 0
            demoMeter.add(level, at: .now, length: .milliseconds(85))
        }
    }

    /// Words in bursts, one of them corrected, as the recognizer gives them: to see how they
    /// appear.
    private func talk() {
        let bursts: [(Double, String)] = [
            (1.0, "ロ"), (0.02, "ログイン"), (0.1, "ログイン画面"), (0.8, "ログイン画面のテスト"), (0.5, "ログイン画面のテストが失敗"),
            (0.4, "ログイン画面のテストが失敗している"), (0.6, "ログイン画面のテストが失敗しているので、"), (0.5, "ログイン画面のテストが失敗しているので、現金を"),
            (0.4, "ログイン画面のテストが失敗しているので、原因を調べて"), (0.5, "ログイン画面のテストが失敗しているので、原因を調べて直してください。"),
        ]
        Task {
            for (wait, text) in bursts {
                try? await Task.sleep(for: .seconds(wait))
                volatile = text
            }
        }
        Task {
            for i in 0..<400 {
                let loud = i % 31 < 20 && i > 9
                demoMeter.add(loud ? 0.2 + 0.7 * abs(sin(Float(i) * 1.3) * cos(Float(i) * 0.37)) : 0, at: .now, length: .milliseconds(85))
                try? await Task.sleep(for: .milliseconds(85))
            }
        }
    }
    #endif

    #if DEBUG
    /// Listening, with `words` heard, the last of them recognized once `rest` is over: for tests,
    /// which have no microphone.
    func listening(to words: String, until rest: Task<Void, Never>) {
        state = .listening
        finalized = words
        results = rest
    }
    #endif

    var active: Bool { state != .idle }

    /// How loud it was lately, for the waveform.
    var meter: VoiceActivity.Meter {
        #if DEBUG
        if Demo.current == .voice { return demoMeter }
        #endif
        return voiceHeard.meter
    }

    /// Starts listening in `language`, unless already. Hands-free (`watchSilence`), it calls
    /// `onSilence` after a pause, and listens only through headphones.
    func start(language: VoiceLanguage, watchSilence: Bool = false) async {
        guard state == .idle else { return }
        generation += 1
        let generation = generation
        state = .preparing
        error = nil
        finalized = ""
        volatile = ""
        do {
            guard await AVAudioApplication.requestRecordPermission() else {
                throw VoiceError.noMicrophone
            }
            guard SpeechTranscriber.isAvailable else { throw VoiceError.unavailable }
            let wanted = Self.locale(for: language)
            guard let locale = await SpeechTranscriber.supportedLocale(equivalentTo: wanted) else {
                throw VoiceError.language(wanted.identifier)
            }
            // `fastResults`: without it, Japanese comes only once the speech ends (measured on
            // macOS 26 with 10 seconds of it: the first words after 10.5 s, and after 1 s with it).
            let transcriber = SpeechTranscriber(
                locale: locale, transcriptionOptions: [], reportingOptions: [.volatileResults, .fastResults],
                attributeOptions: [])
            if let install = try await AssetInventory.assetInstallationRequest(supporting: [transcriber]) {
                try await install.downloadAndInstall()
            }
            guard generation == self.generation else { return }
            let analyzer = SpeechAnalyzer(modules: [transcriber])
            if !vocabulary.isEmpty {
                let context = AnalysisContext()
                context.contextualStrings[.general] = vocabulary
                try await analyzer.setContext(context)
            }
            guard let format = await SpeechAnalyzer.bestAvailableAudioFormat(compatibleWith: [transcriber]) else {
                throw VoiceError.unavailable
            }
            // Stopped or cancelled meanwhile: the microphone stays off.
            guard generation == self.generation else { return }
            // Watched from before the session is taken, so that no change of route goes unseen.
            let engine = AVAudioEngine()
            let broken = Latch(), checked = Latch(), gapped = Latch()
            self.broken = broken
            self.gapped = gapped
            recognitionFailed = false
            handsFree = watchSilence
            watchRoute(generation, headset: watchSilence, engine: engine, broken: broken, checked: checked)
            lease = try AudioRoute.forRecording()
            if watchSilence, !AudioRoute.headset { throw VoiceError.noHeadphones }
            checked.set()
            let (stream, continuation) = AsyncStream<AnalyzerInput>.makeStream()
            let node = engine.inputNode
            let inputFormat = node.outputFormat(forBus: 0)
            let heard = VoiceActivity(gapped: gapped)
            node.installTap(onBus: 0, bufferSize: 4096, format: inputFormat,
                            block: AudioFeed.tap(from: inputFormat, to: format, into: continuation, heard: heard,
                                                 drop: watchSilence ? broken : nil))
            engine.prepare()
            try engine.start()
            guard generation == self.generation else {
                engine.stop()
                node.removeTap(onBus: 0)
                continuation.finish()
                return
            }
            self.analyzer = analyzer
            self.engine = engine
            input = continuation
            voiceHeard = heard
            textChanged = .now
            capturing = true
            results = Task { [weak self] in
                do {
                    for try await result in transcriber.results {
                        guard let self, self.generation == generation else { return }
                        let text = String(result.text.characters)
                        if result.isFinal {
                            self.finalized += text
                            self.volatile = ""
                        } else {
                            self.volatile = text
                        }
                        self.textChanged = .now
                    }
                } catch {
                    guard let self, self.generation == generation else { return }
                    self.recognitionFailed = true
                    Log.shared.add("voice: recognition failed: \(error)")
                    self.error = String(localized: "Speech recognition failed. Try again.")
                }
            }
            try await analyzer.start(inputSequence: stream)
            // Cancelled (which let all this go) or stopped meanwhile.
            guard generation == self.generation, state == .preparing else { return }
            state = .listening
            if watchSilence { watchForSilence(generation) }
        } catch {
            // A stop under way ends it.
            guard generation == self.generation, state == .preparing else { return }
            Log.shared.add("voice: cannot listen: \(error)")
            self.error = error.words().text
            await teardown()
            state = .idle
        }
    }

    /// Stops listening: what was said, once the last words are recognized; stopped before the
    /// microphone was on, nothing was. Only the stop that ends listening gets it. Nil when it
    /// didn't: what was said was dropped (`cancel`) or cut short (`leftover`) meanwhile, or
    /// another stop gets it.
    @discardableResult
    func stop() async -> String? {
        if state == .preparing, !capturing {
            cancel()
            return ""
        }
        guard state == .listening || state == .preparing else { return nil }
        state = .finishing
        let generation = generation
        // This run's: a newer one may start while these finish.
        let analyzer = analyzer, results = results
        engine?.stop()
        engine?.inputNode.removeTap(onBus: 0)
        input?.finish()
        var finished = true
        do { try await analyzer?.finalizeAndFinishThroughEndOfInput() } catch { finished = false }
        await results?.value
        guard generation == self.generation else { return nil }
        let text = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        // Before the session is let go, while its route is this run's.
        lastStopSendable = finished && !recognitionFailed && !gapped.isSet && !broken.isSet
            && (!handsFree || AudioRoute.headset)
        await teardown()
        state = .idle
        return text
    }

    /// Stops listening, to send what was said: hands it to `said`, to go with what is written.
    /// False when listening ended otherwise meanwhile: the send is off, for what is written too.
    func stopToSend(_ said: (String) -> Void) async -> Bool {
        guard let text = await stop() else { return false }
        if !text.isEmpty { said(text) }
        return true
    }

    /// Ends listening cut short, keeping what was heard as `leftover` (for review, never to be
    /// sent as it is), and says why.
    func interrupt(_ reason: String) {
        let heard = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        cancel()
        if !heard.isEmpty { leftover = heard }
        error = reason
    }

    /// What was heard before listening was cut short, once.
    func takeLeftover() -> String? {
        defer { leftover = nil }
        return leftover
    }

    /// Stops listening and drops what was said.
    func cancel() {
        generation += 1
        onSilence = nil
        let analyzer = analyzer
        Task { await analyzer?.cancelAndFinishNow() }
        engine?.stop()
        engine?.inputNode.removeTap(onBus: 0)
        input?.finish()
        results?.cancel()
        silenceWatch?.cancel()
        clear()
        finalized = ""
        volatile = ""
        state = .idle
    }

    private func teardown() async {
        onSilence = nil
        engine?.stop()
        engine?.inputNode.removeTap(onBus: 0)
        input?.finish()
        silenceWatch?.cancel()
        clear()
    }

    private func clear() {
        analyzer = nil
        engine = nil
        input = nil
        results = nil
        silenceWatch = nil
        for observer in routeWatch { NotificationCenter.default.removeObserver(observer) }
        routeWatch = []
        capturing = false
        if let lease { AudioRoute.release(lease) }
        lease = nil
    }

    /// An interruption (a call, Siri) ends listening; so does, hands-free, any change that
    /// leaves no headset, so that the phone's own microphone never takes over, and, by hand,
    /// a device that came or went (what was heard stays, for review).
    private func watchRoute(_ generation: Int, headset: Bool, engine: AVAudioEngine, broken: Latch, checked: Latch) {
        let center = NotificationCenter.default
        // Latched where it is posted, so that nothing is sent on this run meanwhile; what was
        // heard stays, for review.
        let end: @Sendable (String) -> Void = { [weak self] reason in
            broken.set()
            Task { @MainActor in
                guard let self, self.generation == generation else { return }
                self.interrupt(reason)
            }
        }
        let interrupted = String(localized: "Listening stopped: the audio was interrupted.")
        let moved = String(localized: "Listening stopped: the headset was disconnected.")
        let changed = String(localized: "Listening stopped: the audio device changed.")
        routeWatch = [
            center.addObserver(forName: AVAudioSession.interruptionNotification, object: nil, queue: nil) { note in
                let type = (note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt)
                    .flatMap(AVAudioSession.InterruptionType.init(rawValue:))
                if type != .ended { end(interrupted) }
            },
            center.addObserver(forName: AVAudioSession.routeChangeNotification, object: nil, queue: nil) { note in
                let reason = (note.userInfo?[AVAudioSessionRouteChangeReasonKey] as? UInt)
                    .flatMap(AVAudioSession.RouteChangeReason.init(rawValue:))
                guard headset else {
                    // By hand: another microphone taking over mid-sentence (not a speaker
                    // that came or went).
                    let before = (note.userInfo?[AVAudioSessionRouteChangePreviousRouteKey] as? AVAudioSessionRouteDescription)?
                        .inputs.map(\.uid)
                    let now = AVAudioSession.sharedInstance().currentRoute.inputs.map(\.uid)
                    if checked.isSet, reason == .newDeviceAvailable || reason == .oldDeviceUnavailable, before != now {
                        end(changed)
                    }
                    return
                }
                // Once the headset was checked, any change of device ends it, even one that
                // came back by the time this is posted (only taking the session is ours).
                if !AudioRoute.headset || (checked.isSet && reason != .categoryChange) { end(moved) }
            },
            // The engine stopped for a new route: no more audio comes in this run.
            center.addObserver(forName: .AVAudioEngineConfigurationChange, object: engine, queue: nil) { _ in
                end(changed)
            },
        ]
    }

    private func watchForSilence(_ generation: Int) {
        let started = ContinuousClock.now
        silenceWatch = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .milliseconds(250))
                guard let self, self.generation == generation, self.state == .listening else { return }
                let said = !self.draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                // Two seconds of quiet audio heard without a gap, through the headset, and
                // nothing new recognized meanwhile (it may lag behind).
                guard !self.broken.isSet, AudioRoute.headset else { continue }
                // Decided on audio heard after the text settled, and the next buffer not late.
                let heard = self.voiceHeard.snapshot
                let settled = max(started, self.textChanged)
                if said, heard.quiet >= Self.silence, let at = heard.at, at - settled >= Self.silence {
                    let call = self.onSilence
                    self.onSilence = nil
                    call?()
                    return
                }
            }
        }
    }

    /// The language to recognize: the setting, or when automatic the keyboard's.
    static func locale(for language: VoiceLanguage) -> Locale {
        switch language {
        case .automatic: KeyboardLanguage.shared.locale
        case .japanese, .english: Locale(identifier: language.rawValue)
        }
    }
}

enum VoiceError: LocalizedError {
    case noMicrophone
    case unavailable
    case language(String)
    case noHeadphones

    var errorDescription: String? {
        switch self {
        case .noMicrophone: String(localized: "Denrei may not use the microphone. Allow it in Settings.")
        case .unavailable: String(localized: "Speech recognition isn't available on this device.")
        case .language(let id):
            String(localized: "Speech recognition doesn't support \(Locale.current.localizedString(forIdentifier: id) ?? id) on this device.")
        case .noHeadphones: String(localized: "Hands-free listening needs headphones.")
        }
    }
}

/// A flag set once, from any thread.
final class Latch: Sendable {
    private let lock = OSAllocatedUnfairLock(initialState: false)
    nonisolated init() {}
    nonisolated var isSet: Bool { lock.withLock { $0 } }
    nonisolated func set() { lock.withLock { $0 = true } }
}

/// When the microphone last picked up something as loud as a voice.
final class VoiceActivity: Sendable {
    private struct Heard {
        var last: ContinuousClock.Instant?
        /// When audio last came at all.
        var buffer: ContinuousClock.Instant?
        /// Clearly quiet audio heard since the last voice, gap or sound near a voice.
        var quiet: Duration = .zero
        /// The length of the last buffer.
        var length: Duration = .zero
        /// Where the next buffer should start, in samples.
        var nextSample: Int64?
        /// The level of the room, in dBFS: follows quiet at once, noise slowly.
        var floor: Float?
        var meter = Meter()
    }

    /// How loud the last buffers were, for the waveform.
    nonisolated struct Meter: Equatable, Sendable {
        /// Oldest first, 0 (the room) to 1 (loud).
        var levels: [Float] = []
        /// When the last one came, and how much time each stands for.
        var at: ContinuousClock.Instant?
        var length: Duration = .milliseconds(85)

        /// As many as the widest composer shows.
        static let kept = 160

        nonisolated mutating func add(_ level: Float, at now: ContinuousClock.Instant, length: Duration) {
            levels.append(level)
            if levels.count > Self.kept { levels.removeFirst(levels.count - Self.kept) }
            at = now
            self.length = length
        }
    }

    nonisolated var meter: Meter { lock.withLock { $0.meter } }

    /// A level in dBFS as the waveform shows it: nothing up to where a voice begins, all of it
    /// 30 dB above that.
    nonisolated static func height(_ level: Float, room: Float) -> Float {
        min(max((level - max(room + margin, least)) / 30, 0), 1)
    }

    private let lock = OSAllocatedUnfairLock(initialState: Heard())
    /// How far above the room's level a voice is (dB), and the least a voice is (dBFS).
    nonisolated static let margin: Float = 6
    /// Quiet is no more than this above the room's level (dB).
    nonisolated static let quietMargin: Float = 3
    nonisolated static let least: Float = -60

    /// Set when audio was lost: frames skipped, or a buffer the recognizer couldn't take.
    private let gapped: Latch

    nonisolated init(gapped: Latch = Latch()) { self.gapped = gapped }

    nonisolated var last: ContinuousClock.Instant? { lock.withLock { $0.last } }
    /// Contiguous clearly quiet audio up to the last buffer, and when that came; nothing if
    /// the next buffer is late (the audio stalled).
    nonisolated var quiet: Duration { snapshot.quiet }

    nonisolated var snapshot: (quiet: Duration, at: ContinuousClock.Instant?) {
        lock.withLock { heard in
            guard let buffer = heard.buffer, ContinuousClock.now - buffer < heard.length * 1.5 else { return (.zero, nil) }
            return (heard.quiet, buffer)
        }
    }

    /// Audio that didn't reach the recognizer: a gap.
    nonisolated func lost() {
        gapped.set()
        lock.withLock { $0.quiet = .zero }
    }

    /// One buffer from the tap; `sampleTime` is where it starts, when the tap says.
    nonisolated func hear(_ buffer: AVAudioPCMBuffer, sampleTime: Int64? = nil) {
        let now = ContinuousClock.now
        let level = Self.level(buffer)
        let length = Duration.seconds(Double(buffer.frameLength) / max(buffer.format.sampleRate, 1))
        lock.withLock {
            // A gap (frames skipped, or the engine paused) isn't quiet that was heard.
            // A buffer that came late (newer audio may be waiting behind it) also starts it again.
            // Audio whose continuity can't be checked counts as having a gap too: what was
            // said then may have been cut, so it isn't sent by itself.
            if let at = sampleTime, let next = $0.nextSample, at != next {
                gapped.set()
                if abs(at - next) > Int64(buffer.frameLength / 2) { $0.quiet = .zero }
            }
            if sampleTime == nil { gapped.set() }
            if let previous = $0.buffer, now - previous > length * 1.5 { $0.quiet = .zero }
            $0.nextSample = sampleTime.map { $0 + Int64(buffer.frameLength) }
            $0.buffer = now
            $0.length = length
            guard let level else {
                $0.quiet = .zero
                return
            }
            let voice = $0.last
            let room = $0.floor ?? level
            $0.meter.add(Self.height(level, room: room), at: now, length: length)
            Self.hear(level, at: now, in: &$0.floor, last: &$0.last)
            // A voice, or anything clearly above the room (soft speech), isn't quiet.
            let near = level > room + Self.quietMargin
            $0.quiet = $0.last != voice || near ? .zero : $0.quiet + length
        }
    }

    /// One buffer's level: a voice if well above the room's.
    nonisolated static func hear(
        _ level: Float, at now: ContinuousClock.Instant, in floor: inout Float?, last: inout ContinuousClock.Instant?
    ) {
        let room = floor ?? level
        if level > max(room + margin, least) { last = now }
        // Down to a quieter room at once; up by a little per buffer (about 1 dB a second),
        // but not while the sound is clearly above it (soft speech isn't the room).
        if level < room {
            floor = level
        } else if level <= room + quietMargin {
            floor = room + 0.1
        } else {
            floor = room
        }
    }

    /// The buffer's RMS level in dBFS (its first channel), when it is float audio.
    nonisolated static func level(_ buffer: AVAudioPCMBuffer) -> Float? {
        guard let samples = buffer.floatChannelData?[0], buffer.frameLength > 0 else { return nil }
        var sum: Float = 0
        for i in 0..<Int(buffer.frameLength) { sum += samples[i] * samples[i] }
        let rms = (sum / Float(buffer.frameLength)).squareRoot()
        return 20 * log10(max(rms, 1e-9))
    }
}

/// Converts the microphone's audio to the analyzer's format, on the audio thread.
private enum AudioFeed {
    nonisolated static func tap(
        from input: AVAudioFormat, to output: AVAudioFormat, into continuation: AsyncStream<AnalyzerInput>.Continuation,
        heard: VoiceActivity, drop: Latch?
    ) -> AVAudioNodeTapBlock {
        let converter = Converter(from: input, to: output)
        return { buffer, when in
            // Hands-free audio from a route that isn't the headset is never used.
            if let drop {
                if drop.isSet { return }
                if !AudioRoute.headset {
                    drop.set()
                    return
                }
            }
            // Only audio the recognizer gets counts.
            guard let converted = converter.convert(buffer) else {
                heard.lost()
                return
            }
            heard.hear(buffer, sampleTime: when.isSampleTimeValid ? when.sampleTime : nil)
            continuation.yield(AnalyzerInput(buffer: converted))
        }
    }

    private final class Given: @unchecked Sendable {
        nonisolated(unsafe) var value = false
        nonisolated init() {}
    }

    /// Used only from the tap, one buffer at a time.
    private final class Converter: @unchecked Sendable {
        let converter: AVAudioConverter?
        let output: AVAudioFormat

        nonisolated init(from input: AVAudioFormat, to output: AVAudioFormat) {
            self.output = output
            converter = input == output ? nil : AVAudioConverter(from: input, to: output)
        }

        nonisolated func convert(_ buffer: AVAudioPCMBuffer) -> AVAudioPCMBuffer? {
            guard let converter else { return buffer }
            let ratio = output.sampleRate / buffer.format.sampleRate
            let capacity = AVAudioFrameCount(Double(buffer.frameLength) * ratio) + 1
            guard let out = AVAudioPCMBuffer(pcmFormat: output, frameCapacity: capacity) else { return nil }
            // The converter asks synchronously, on this thread: one buffer, then no more.
            let given = Given()
            var error: NSError?
            converter.convert(to: out, error: &error) { _, status in
                if given.value {
                    status.pointee = .noDataNow
                    return nil
                }
                given.value = true
                status.pointee = .haveData
                return buffer
            }
            return error == nil && out.frameLength > 0 ? out : nil
        }
    }
}

/// The language of the keyboard last used, for automatic recognition.
@MainActor
final class KeyboardLanguage {
    static let shared = KeyboardLanguage()
    private var language: String?

    private init() {
        NotificationCenter.default.addObserver(
            forName: UITextInputMode.currentInputModeDidChangeNotification, object: nil, queue: .main
        ) { note in
            // Posted on the main queue.
            let mode = note.object as? UITextInputMode
            MainActor.assumeIsolated {
                let language = mode?.primaryLanguage
                // Dictation and emoji keyboards have no language of their own.
                if let language, language != "dictation", language != "emoji" { KeyboardLanguage.shared.language = language }
            }
        }
    }

    /// Before a keyboard is used in the app, the first of the user's preferred languages (the
    /// list of active keyboards isn't read: it is an API that needs a declared reason).
    var locale: Locale {
        if let language { return Locale(identifier: language) }
        if let first = Locale.preferredLanguages.first { return Locale(identifier: first) }
        return Locale.current
    }
}

/// The audio session, shared by listening and reading aloud: the latest to take it owns
/// it, and only its owner lets it go.
@MainActor
enum AudioRoute {
    /// A hold on the session: only the latest lets it go.
    final class Lease {}
    private static var holder: Lease?
    /// What is reading aloud: stopped before listening takes the session.
    private static weak var reader: ReplyReader?

    /// The session for listening; nothing changes hands if it can't be had.
    static func forRecording() throws -> Lease {
        reader?.stop()
        let session = AVAudioSession.sharedInstance()
        try session.setCategory(.playAndRecord, mode: .default,
                                options: [.duckOthers, .defaultToSpeaker, .allowBluetoothHFP, .allowBluetoothA2DP])
        try session.setActive(true)
        let lease = Lease()
        holder = lease
        return lease
    }

    static func forSpeaking(_ reader: ReplyReader) throws -> Lease {
        let session = AVAudioSession.sharedInstance()
        try session.setCategory(.playback, mode: .spokenAudio, options: [.duckOthers])
        try session.setActive(true)
        let lease = Lease()
        holder = lease
        self.reader = reader
        return lease
    }

    static func release(_ lease: Lease) {
        guard holder === lease else { return }
        holder = nil
        try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
    }

    /// A headset is both what is heard and what hears: hands-free never uses the phone's
    /// own microphone or speaker.
    nonisolated static var headset: Bool {
        // One look at the route, for both ends.
        let route = AVAudioSession.sharedInstance().currentRoute
        return headphones(route) && route.inputs.contains {
            [.headsetMic, .bluetoothHFP, .bluetoothLE, .usbAudio].contains($0.portType)
        }
    }

    /// Headphones (wired, Bluetooth or USB) are what the audio goes to.
    nonisolated static var headphones: Bool { headphones(AVAudioSession.sharedInstance().currentRoute) }

    nonisolated private static func headphones(_ route: AVAudioSessionRouteDescription) -> Bool {
        route.outputs.contains {
            [.headphones, .bluetoothA2DP, .bluetoothHFP, .bluetoothLE, .usbAudio].contains($0.portType)
        }
    }
}

/// Reads final replies aloud with `AVSpeechSynthesizer`.
@MainActor
final class ReplyReader: NSObject, AVSpeechSynthesizerDelegate {
    private let synthesizer = AVSpeechSynthesizer()
    /// Called when a reply has been read to the end (not when it was stopped).
    var finished: (() -> Void)?
    private(set) var speaking = false
    /// The utterance being read: callbacks about any other are late.
    private var current: AVSpeechUtterance?
    private var lease: AudioRoute.Lease?
    /// Stops reading when the headphones it began on go (not to go on through the speaker),
    /// or the audio is interrupted.
    private var routeWatch: [any NSObjectProtocol] = []

    override init() {
        super.init()
        synthesizer.delegate = self
    }

    func read(_ markdown: String) {
        let text = SpokenText.from(markdown: markdown)
        guard !text.isEmpty else { return }
        // The one being read ends here, with its hold on the session.
        stop()
        // Not without the audio session (a call, or listening took it).
        guard let lease = try? AudioRoute.forSpeaking(self) else { return }
        self.lease = lease
        let utterance = AVSpeechUtterance(string: text)
        // The voice of the text's language when it can tell, otherwise the device's.
        if let language = NLLanguageGuess.language(of: text) {
            utterance.voice = AVSpeechSynthesisVoice(language: language)
        }
        speaking = true
        current = utterance
        watchRoute(headphones: AudioRoute.headphones)
        synthesizer.speak(utterance)
    }

    private func watchRoute(headphones: Bool) {
        let center = NotificationCenter.default
        let end: @Sendable () -> Void = { [weak self] in
            Task { @MainActor in self?.stop() }
        }
        routeWatch = [
            center.addObserver(forName: AVAudioSession.routeChangeNotification, object: nil, queue: nil) { _ in
                if headphones, !AudioRoute.headphones { end() }
            },
            center.addObserver(forName: AVAudioSession.interruptionNotification, object: nil, queue: nil) { note in
                let type = (note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt)
                    .flatMap(AVAudioSession.InterruptionType.init(rawValue:))
                if type != .ended { end() }
            },
        ]
    }

    func stop() {
        guard speaking else { return }
        speaking = false
        current = nil
        synthesizer.stopSpeaking(at: .immediate)
        letGo()
    }

    /// Stopped this way, `finished` isn't called: hands-free doesn't listen after it.
    private func letGo() {
        for observer in routeWatch { NotificationCenter.default.removeObserver(observer) }
        routeWatch = []
        if let lease { AudioRoute.release(lease) }
        lease = nil
    }

    nonisolated func speechSynthesizer(_ synthesizer: AVSpeechSynthesizer, didFinish utterance: AVSpeechUtterance) {
        let id = ObjectIdentifier(utterance)
        Task { @MainActor in
            guard let current = self.current, ObjectIdentifier(current) == id else { return }
            self.current = nil
            self.speaking = false
            self.letGo()
            self.finished?()
        }
    }

    nonisolated func speechSynthesizer(_ synthesizer: AVSpeechSynthesizer, didCancel utterance: AVSpeechUtterance) {
        let id = ObjectIdentifier(utterance)
        Task { @MainActor in
            guard let current = self.current, ObjectIdentifier(current) == id else { return }
            self.current = nil
            self.speaking = false
            self.letGo()
        }
    }
}

/// The language of a reply, for the voice that reads it.
enum NLLanguageGuess {
    static func language(of text: String) -> String? {
        // Kana or kanji: Japanese; otherwise the device's voice.
        let japanese = text.unicodeScalars.contains { (0x3040...0x30FF).contains($0.value) || (0x4E00...0x9FFF).contains($0.value) }
        return japanese ? "ja-JP" : nil
    }
}

/// A reply as it is read aloud: Markdown symbols removed, code blocks summarized.
enum SpokenText {
    static func from(markdown: String) -> String {
        var out: [String] = []
        var inCode = false
        /// The opening fence: only a like one, at least as long and as deep in quotes, closes it.
        var fence = ""
        var fenceDepth = 0
        var codeLines = 0
        for raw in markdown.components(separatedBy: "\n") {
            var line = raw.trimmingCharacters(in: .whitespaces)
            // A quote's own lines, code fences included, are read like any others.
            var depth = 0
            while line.hasPrefix(">") {
                line = String(line.dropFirst()).trimmingCharacters(in: .whitespaces)
                depth += 1
            }
            // A quoted block ends with its quote.
            if inCode, depth < fenceDepth {
                out.append(codeBlock(codeLines))
                inCode = false
            }
            if let marker = line.first, marker == "`" || marker == "~",
               case let run = String(line.prefix { $0 == marker }), run.count >= 3,
               !inCode || (run.hasPrefix(fence) && depth == fenceDepth
                           && line.dropFirst(run.count).trimmingCharacters(in: .whitespaces).isEmpty) {
                if inCode {
                    out.append(codeBlock(codeLines))
                    inCode = false
                } else {
                    inCode = true
                    fence = run
                    fenceDepth = depth
                    codeLines = 0
                }
                continue
            }
            if inCode {
                codeLines += 1
                continue
            }
            // A table's separator row says nothing.
            if line.hasPrefix("|"), line.allSatisfy({ "|-: ".contains($0) }) { continue }
            let spoken = inline(block(line))
            if !spoken.isEmpty { out.append(spoken) }
        }
        if inCode { out.append(codeBlock(codeLines)) }
        return out.joined(separator: "\n")
    }

    private static func codeBlock(_ lines: Int) -> String {
        String(localized: "Code block, \(lines) lines.")
    }

    /// Without the line's block markers: headings, quotes, list bullets, table bars.
    private static func block(_ line: String) -> String {
        var s = Substring(line)
        while let first = s.first, first == "#" || first == ">" { s = s.dropFirst().drop { $0 == " " } }
        if let first = s.first, "-*+".contains(first), s.dropFirst().first == " " { s = s.dropFirst(2) }
        if s.hasPrefix("|") {
            return s.split(separator: "|").map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
                .joined(separator: ", ")
        }
        if line.allSatisfy({ "-*_ ".contains($0) }) { return "" }
        return String(s)
    }

    /// Without inline markers: emphasis, code spans, links (their text stays), images.
    private static func inline(_ text: String) -> String {
        var s = text
        // Images, then links: [text](url) → text.
        s = s.replacingOccurrences(of: #"!\[([^\]]*)\]\([^)]*\)"#, with: "$1", options: .regularExpression)
        s = s.replacingOccurrences(of: #"\[([^\]]*)\]\([^)]*\)"#, with: "$1", options: .regularExpression)
        for marker in ["**", "__", "~~", "`", "*"] { s = s.replacingOccurrences(of: marker, with: "") }
        s = s.replacingOccurrences(of: #"(^|\s)_([^_]+)_(\s|$)"#, with: "$1$2$3", options: .regularExpression)
        return s.trimmingCharacters(in: .whitespaces)
    }
}
