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
    /// Called once when the speaker has been quiet a while after saying something (hands-free).
    var onSilence: (() -> Void)?

    private var finalized = ""
    private var volatile = ""
    private var analyzer: SpeechAnalyzer?
    private var input: AsyncStream<AnalyzerInput>.Continuation?
    private var results: Task<Void, Never>?
    private var engine: AVAudioEngine?
    private var silenceWatch: Task<Void, Never>?
    /// When the microphone last picked up a voice (set from the audio thread).
    private var voiceHeard = VoiceActivity()
    /// Ends listening when the audio is interrupted, or (hands-free) the headphones go.
    private var routeWatch: [any NSObjectProtocol] = []
    /// Moves on with every start, so a stale start or stop can't touch a newer one.
    private var generation = 0

    /// How long a pause ends hands-free dictation.
    static let silence: Duration = .seconds(2)

    var active: Bool { state != .idle }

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
            let transcriber = SpeechTranscriber(
                locale: locale, transcriptionOptions: [], reportingOptions: [.volatileResults], attributeOptions: [])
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
            try AudioRoute.forRecording()
            if watchSilence, !AudioRoute.headphones { throw VoiceError.noHeadphones }
            let (stream, continuation) = AsyncStream<AnalyzerInput>.makeStream()
            let engine = AVAudioEngine()
            let node = engine.inputNode
            let inputFormat = node.outputFormat(forBus: 0)
            let heard = VoiceActivity()
            node.installTap(onBus: 0, bufferSize: 4096, format: inputFormat,
                            block: AudioFeed.tap(from: inputFormat, to: format, into: continuation, heard: heard))
            engine.prepare()
            try engine.start()
            guard generation == self.generation else {
                engine.stop()
                node.removeTap(onBus: 0)
                continuation.finish()
                AudioRoute.release(.recording)
                return
            }
            self.analyzer = analyzer
            self.engine = engine
            input = continuation
            voiceHeard = heard
            watchRoute(generation, headphones: watchSilence)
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
                    }
                } catch {
                    guard let self, self.generation == generation else { return }
                    self.error = String(describing: error)
                }
            }
            try await analyzer.start(inputSequence: stream)
            // Cancelled meanwhile (which let all this go).
            guard generation == self.generation else { return }
            state = .listening
            if watchSilence { watchForSilence(generation) }
        } catch {
            guard generation == self.generation else { return }
            self.error = (error as? VoiceError)?.description ?? String(describing: error)
            await teardown()
            state = .idle
        }
    }

    /// Stops listening: what was said, once the last words are recognized. Only the stop
    /// that ends listening gets it; stopped before the microphone was on, nothing was said.
    @discardableResult
    func stop() async -> String {
        if state == .preparing { cancel() }
        guard state == .listening else { return "" }
        state = .finishing
        let generation = generation
        engine?.stop()
        engine?.inputNode.removeTap(onBus: 0)
        input?.finish()
        try? await analyzer?.finalizeAndFinishThroughEndOfInput()
        await results?.value
        guard generation == self.generation else { return "" }
        let text = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        await teardown()
        state = .idle
        return text
    }

    /// Stops listening and drops what was said.
    func cancel() {
        generation += 1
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
        AudioRoute.release(.recording)
    }

    /// An interruption (a call, Siri) ends listening; so does losing the headphones in
    /// hands-free mode, so that the phone's own microphone never takes over.
    private func watchRoute(_ generation: Int, headphones: Bool) {
        let center = NotificationCenter.default
        let end: @Sendable () -> Void = { [weak self] in
            Task { @MainActor in
                guard let self, self.generation == generation else { return }
                self.cancel()
            }
        }
        routeWatch = [
            center.addObserver(forName: AVAudioSession.interruptionNotification, object: nil, queue: nil) { _ in end() },
            center.addObserver(forName: AVAudioSession.routeChangeNotification, object: nil, queue: nil) { note in
                let reason = (note.userInfo?[AVAudioSessionRouteChangeReasonKey] as? UInt)
                    .flatMap(AVAudioSession.RouteChangeReason.init(rawValue:))
                if headphones, reason == .oldDeviceUnavailable { end() }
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
                // The pause is in the audio: recognition may lag behind the voice.
                let last = self.voiceHeard.last ?? started
                if said, ContinuousClock.now - last >= Self.silence {
                    self.onSilence?()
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

enum VoiceError: Error, CustomStringConvertible {
    case noMicrophone
    case unavailable
    case language(String)
    case noHeadphones

    var description: String {
        switch self {
        case .noMicrophone: String(localized: "rca may not use the microphone. Allow it in Settings.")
        case .unavailable: String(localized: "Speech recognition isn't available on this device.")
        case .language(let id): String(localized: "Speech recognition doesn't support \(id) on this device.")
        case .noHeadphones: String(localized: "Hands-free listening needs headphones.")
        }
    }
}

/// When the microphone last picked up something as loud as a voice.
final class VoiceActivity: Sendable {
    private let lock = OSAllocatedUnfairLock<ContinuousClock.Instant?>(initialState: nil)
    /// Louder than this (dBFS, RMS of a buffer) counts as a voice.
    nonisolated static let threshold: Float = -45

    nonisolated init() {}

    nonisolated var last: ContinuousClock.Instant? { lock.withLock { $0 } }

    nonisolated func hear(_ buffer: AVAudioPCMBuffer) {
        guard let level = Self.level(buffer), level > Self.threshold else { return }
        lock.withLock { $0 = .now }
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
        heard: VoiceActivity
    ) -> AVAudioNodeTapBlock {
        let converter = Converter(from: input, to: output)
        return { buffer, _ in
            heard.hear(buffer)
            guard let converted = converter.convert(buffer) else { return }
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

    var locale: Locale {
        if let language { return Locale(identifier: language) }
        if let first = UITextInputMode.activeInputModes.first?.primaryLanguage, first != "dictation", first != "emoji" {
            return Locale(identifier: first)
        }
        return Locale.current
    }
}

/// The audio session, shared by listening and reading aloud: the latest to take it owns
/// it, and only its owner lets it go.
@MainActor
enum AudioRoute {
    enum Owner { case recording, speaking }
    private static var owner: Owner?

    static func forRecording() throws {
        owner = .recording
        let session = AVAudioSession.sharedInstance()
        try session.setCategory(.playAndRecord, mode: .default,
                                options: [.duckOthers, .defaultToSpeaker, .allowBluetoothHFP, .allowBluetoothA2DP])
        try session.setActive(true)
    }

    static func forSpeaking() throws {
        owner = .speaking
        let session = AVAudioSession.sharedInstance()
        try session.setCategory(.playback, mode: .spokenAudio, options: [.duckOthers])
        try session.setActive(true)
    }

    static func release(_ owner: Owner) {
        guard self.owner == owner else { return }
        self.owner = nil
        try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
    }

    /// Headphones (wired, Bluetooth or USB) are what the audio goes to.
    static var headphones: Bool {
        AVAudioSession.sharedInstance().currentRoute.outputs.contains {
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

    override init() {
        super.init()
        synthesizer.delegate = self
    }

    func read(_ markdown: String) {
        let text = SpokenText.from(markdown: markdown)
        guard !text.isEmpty else { return }
        synthesizer.stopSpeaking(at: .immediate)
        try? AudioRoute.forSpeaking()
        let utterance = AVSpeechUtterance(string: text)
        // The voice of the text's language when it can tell, otherwise the device's.
        if let language = NLLanguageGuess.language(of: text) {
            utterance.voice = AVSpeechSynthesisVoice(language: language)
        }
        speaking = true
        current = utterance
        synthesizer.speak(utterance)
    }

    func stop() {
        guard speaking else { return }
        speaking = false
        current = nil
        synthesizer.stopSpeaking(at: .immediate)
        AudioRoute.release(.speaking)
    }

    nonisolated func speechSynthesizer(_ synthesizer: AVSpeechSynthesizer, didFinish utterance: AVSpeechUtterance) {
        let id = ObjectIdentifier(utterance)
        Task { @MainActor in
            guard let current = self.current, ObjectIdentifier(current) == id else { return }
            self.current = nil
            self.speaking = false
            AudioRoute.release(.speaking)
            self.finished?()
        }
    }

    nonisolated func speechSynthesizer(_ synthesizer: AVSpeechSynthesizer, didCancel utterance: AVSpeechUtterance) {
        let id = ObjectIdentifier(utterance)
        Task { @MainActor in
            guard let current = self.current, ObjectIdentifier(current) == id else { return }
            self.current = nil
            self.speaking = false
            AudioRoute.release(.speaking)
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
        var codeLines = 0
        for raw in markdown.components(separatedBy: "\n") {
            var line = raw.trimmingCharacters(in: .whitespaces)
            // A quote's own lines, code fences included, are read like any others.
            while line.hasPrefix(">") { line = String(line.dropFirst()).trimmingCharacters(in: .whitespaces) }
            if line.hasPrefix("```") || line.hasPrefix("~~~") {
                if inCode {
                    out.append(codeBlock(codeLines))
                    inCode = false
                } else {
                    inCode = true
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
        lines == 1 ? String(localized: "Code block, 1 line.") : String(localized: "Code block, \(lines) lines.")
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
