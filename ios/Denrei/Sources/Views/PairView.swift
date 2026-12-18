import DenreiKit
import SwiftUI
import VisionKit

/// Pairing: scan (or paste) the link from `denrei pair`, compare the six words with the Mac,
/// then wait for the confirmation there. A link opened from outside the app is only started
/// once the user says to, and the Mac is added only once the user says the words match.
struct PairView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @Environment(AppLock.self) private var lock

    let initialLink: String?

    private enum Step {
        case scan
        /// A link opened from outside the app (another app, a web page, the camera): nothing
        /// goes out until the user continues.
        case ask(String)
        case connecting
        case compare(words: [String], pairing: Pairing)
        /// The Mac accepted this device, before the user said the words match (or when its
        /// name reads as another paired Mac's): added only once they do.
        case accepted(words: [String], host: PairedHost)
        case done(String)
        case failed(String)
    }

    @State private var step: Step = .scan
    @State private var linkText = ""
    @State private var name = Settings.shared.deviceName
    @State private var task: Task<Void, Never>?
    /// Counts the attempts, so a finished one can tell whether another has started since.
    @State private var attempt = 0
    /// Dismissed by this view: no new link starts here.
    @State private var leaving = false
    /// The link of the latest attempt, and how far that attempt got.
    @State private var current: String?
    @State private var progress: Pairing.Progress?
    /// The user said the words match before the Mac answered: its answer is then added.
    @State private var wordsMatch = false

    var body: some View {
        NavigationStack {
            Form {
                content
            }
            .navigationTitle("Pair a Mac")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Close") { close() }
                }
            }
        }
        .onAppear {
            if name.isEmpty { name = String(localized: "My iPhone") }
            if let initialLink { offer(initialLink) }
        }
        .interactiveDismissDisabled(isBusy)
        .onDisappear {
            // Closed by the system (the app locked) or swiped away: an attempt in progress
            // ends with it.
            task?.cancel()
            switch step {
            case .compare(_, let pairing):
                Task { await pairing.cancel() }
            case .ask(let link):
                // Not closed by the user: asked again when the list opens the sheet again.
                if !leaving, model.pendingLink == nil { model.pendingLink = link }
            case .connecting:
                // Not closed by the user, and stopped before its ticket went out: the link
                // goes back, for the list to open the sheet again with it, unless another
                // has come since. A spent ticket couldn't pair again. (Read after cancelling,
                // so false means M3 never left: see `Pairing.Progress`.) A `pair.offer` that
                // went out may hold the ticket at the Mac: the internet path keeps that
                // attempt until its deadline, and the next try with the link sends the same
                // attempt again, or asks for a new code once the deadline has passed.
                if !leaving, progress?.ticketMayBeUsed == false, let current, model.pendingLink == nil {
                    model.pendingLink = current
                }
            default:
                break
            }
        }
        .onChange(of: model.pendingLink) { _, link in
            // Busy with another link: this one waits until that attempt is over. A sheet
            // that is closing leaves it to the list, which opens the sheet again.
            if let link, !leaving, !lock.locked { offer(link) }
        }
    }

    private var isBusy: Bool {
        switch step {
        case .ask, .connecting, .compare, .accepted: true
        default: false
        }
    }

    @ViewBuilder
    private var content: some View {
        switch step {
        case .scan:
            Section("Device name") {
                TextField("Name shown at the Mac", text: $name)
                    .textInputAutocapitalization(.words)
            }
            if DataScannerViewController.isSupported {
                Section {
                    QRScanner { start($0) }
                        .frame(height: 280)
                        .listRowInsets(EdgeInsets())
                } header: {
                    Text("Scan the QR code from your Mac")
                } footer: {
                    Text("Choose Pair a Device in the denrei menu on your Mac, then scan its QR code.")
                }
            }
            Section {
                TextField("denrei://pair?…", text: $linkText, axis: .vertical)
                    .font(.footnote.monospaced())
                    .autocorrectionDisabled()
                    .textInputAutocapitalization(.never)
                PasteButton(payloadType: String.self) { strings in
                    if let s = strings.first { linkText = s }
                }
                Button("Pair") { start(linkText) }
                    .disabled(linkText.isEmpty)
            } header: {
                Text("Or paste the link")
            } footer: {
                if !DataScannerViewController.isSupported {
                    Text("Choose Pair a Device in the denrei menu on your Mac, then copy the link below its QR code.")
                }
            }
        case .ask(let link):
            Section {
                Text("A pairing link was opened. Pair this device with the Mac that shows it?")
            } footer: {
                Text("Continue only if you have just started pairing on your own Mac. Nothing is sent before you do.")
            }
            Section("Device name") {
                TextField("Name shown at the Mac", text: $name)
                    .textInputAutocapitalization(.words)
            }
            Section {
                Button("Continue") { start(link) }
                Button("Cancel", role: .cancel) { close() }
            }
        case .connecting:
            HStack {
                ProgressView()
                Text("Connecting to the Mac…")
            }
        case let .compare(words, _):
            PairingWords(words: words)
            if wordsMatch {
                HStack {
                    ProgressView()
                    Text("Waiting for the Mac…")
                }
            } else {
                Section {
                    Button("Words match") { wordsMatched() }
                    Button("Cancel", role: .cancel) { close() }
                }
            }
        case let .accepted(words, host):
            PairingWords(words: words, accepted: host.name)
            // As the list has it now: a paired Mac may be renamed meanwhile.
            if let namesake = model.namesake(of: host)?.hostName {
                Section {
                    Label("A Mac named \(namesake) is already paired. Unless you have just started pairing on another Mac of that name, tap Cancel.",
                          systemImage: "exclamationmark.triangle.fill")
                        .foregroundStyle(Color.badText)
                }
            }
            Section {
                Button("Words match") { add(host) }
                Button("Cancel", role: .cancel) { close() }
            }
        case .done(let host):
            Label("Paired with \(host)", systemImage: "checkmark.circle.fill")
                .foregroundStyle(Color.goodText)
            Button("Done") { leave() }
        case .failed(let why):
            Label(why, systemImage: "xmark.octagon.fill").foregroundStyle(Color.badText)
            Button("Try again") { step = .scan }
        }
    }

    /// Asks whether to pair with a link opened from outside the app. False if an attempt is
    /// under way: the link then stays pending, and is taken when that attempt is over. A link
    /// still being asked about gives way to the newer one.
    @discardableResult
    private func offer(_ text: String) -> Bool {
        switch step {
        case .scan, .ask, .failed, .done: break
        case .connecting, .compare, .accepted: return false  // one attempt at a time
        }
        // An earlier attempt still on its success screen doesn't close the sheet under it.
        attempt += 1
        // Taken now that it is asked about; it starts only if the user continues.
        if model.pendingLink == text { model.pendingLink = nil }
        step = .ask(text)
        return true
    }

    /// Starts pairing with `text`: a link the user scanned or pasted here, or one they chose
    /// to continue with. False if an attempt is under way.
    @discardableResult
    private func start(_ text: String) -> Bool {
        switch step {
        case .scan, .ask, .failed, .done: break
        case .connecting, .compare, .accepted: return false  // one attempt at a time
        }
        attempt += 1
        let mine = attempt
        current = text
        let progress = Pairing.Progress()
        self.progress = progress
        // Taken now that its attempt starts (or fails at once). The ticket is single-use, so
        // a link isn't retried later.
        if model.pendingLink == text { model.pendingLink = nil }
        let link: PairingLink
        do {
            link = try PairingLink(text.trimmingCharacters(in: .whitespacesAndNewlines))
        } catch {
            step = .failed(error.userText)
            return true
        }
        let name = name.trimmingCharacters(in: .whitespacesAndNewlines)
        Settings.shared.deviceName = name
        wordsMatch = false
        step = .connecting
        task = Task {
            do {
                let keys = try model.deviceKeys()
                let push = model.push.pairingAddresses(hostKey: link.hostKey, keys: keys)
                let pairing = try await Pairing.start(
                    link, keys: keys, name: name, model: AppModel.model, push: push, progress: progress,
                    internet: model.internet)
                step = .compare(words: pairing.words, pairing: pairing)
                let host = try await pairing.outcome()
                // The sheet closed meanwhile (for example, the app locked): not added.
                try Task.checkCancellation()
                // Added only once the user says the words match, and asked again when the
                // name is that of another paired Mac. Until then the Mac has this device, but
                // this device doesn't have the Mac.
                guard wordsMatch, model.namesake(of: host) == nil else {
                    step = .accepted(words: pairing.words, host: host)
                    return
                }
                if store(host) { await moveOn(from: mine) }
            } catch let error as ConnectionError {
                step = .failed(Self.explain(error))
                startPendingLink()
            } catch {
                step = .failed(error.userText)
                startPendingLink()
            }
        }
        return true
    }

    /// Words match, tapped while comparing. The Mac's answer may have come just before:
    /// then it is the one confirmed.
    private func wordsMatched() {
        if case let .accepted(_, host) = step, model.namesake(of: host) == nil {
            add(host)
        } else if case .compare = step {
            wordsMatch = true
        }
    }

    /// The user said the words match, after the Mac accepted this device (and saw any
    /// namesake warning, which the step shows as the list stands).
    private func add(_ host: PairedHost) {
        guard case .accepted = step, store(host) else { return }
        let mine = attempt
        task = Task { await moveOn(from: mine) }
    }

    /// Adds the Mac the user confirmed. False if it wasn't: the sheet is closing (the app
    /// locked), or it couldn't be stored, and then a link that arrived meanwhile is offered.
    private func store(_ host: PairedHost) -> Bool {
        guard !leaving, !lock.locked, !Task.isCancelled else { return false }
        do {
            try model.add(host)
        } catch {
            step = .failed(error.userText)
            startPendingLink()
            return false
        }
        step = .done(host.name)
        return true
    }

    /// After a Mac was added: a link that arrived meanwhile, or else the sheet closes.
    private func moveOn(from mine: Int) async {
        try? await Task.sleep(for: .seconds(1.5))
        // Another link may have started meanwhile: then this sheet is its.
        guard attempt == mine else { return }
        if !startPendingLink() { leave() }
    }

    /// Offers a link that arrived while the last attempt ran. False if none was taken.
    @discardableResult
    private func startPendingLink() -> Bool {
        guard !Task.isCancelled, !leaving, !lock.locked, let link = model.pendingLink else {
            return false
        }
        return offer(link)
    }

    private func close() {
        task?.cancel()
        if case let .compare(_, pairing) = step {
            Task { await pairing.cancel() }
        }
        leave()
    }

    private func leave() {
        leaving = true
        dismiss()
    }

    private static func explain(_ error: ConnectionError) -> String {
        switch error {
        case .notFound:
            String(localized: "The Mac wasn't found on this network. Is it still showing the QR code, on the same Wi-Fi or Personal Hotspot as this device?")
        case _ where error.refusal != nil:
            // Cleartext: only a reason the Mac gives is shown.
            if let known = error.refusal.flatMap(ConnectionError.refusalReason) {
                String(localized: "The Mac refused (\(known)). The link may have expired: start pairing again on the Mac.")
            } else {
                String(localized: "The connection was refused. The link may have expired: start pairing again on the Mac.")
            }
        case .network(let why):
            String(localized: "Can't reach the Mac: \(ConnectionError.reason(why)). If local network access is off for denrei, turn it on in Settings.")
        case .noAnswer:
            String(localized: "The Mac didn't answer over the internet. Is it still showing the QR code? Its app may not be running, or the push was delayed.")
        case .noDirectPath:
            String(localized: "This network can't connect directly to the Mac. Try the iPhone's Personal Hotspot, or the same Wi-Fi as the Mac.")
        default:
            error.userText
        }
    }
}

/// The six words to compare with the Mac's, in their order: in rows, as many as fit. With
/// `accepted`, the name of the Mac that has accepted this device.
struct PairingWords: View {
    let words: [String]
    var accepted: String?

    var body: some View {
        Section {
            ViewThatFits(in: .horizontal) {
                ForEach([6, 3, 2, 1], id: \.self) { grid($0) }
            }
            .font(.title3.monospaced().bold())
            .frame(maxWidth: .infinity)
            .padding(.vertical, 8)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(words.joined(separator: ", "))
        } header: {
            Text("Check the words")
        } footer: {
            if let accepted {
                Text("\(accepted) accepted this device. Tap Words match only if the Mac showed these six words.")
            } else {
                Text("The Mac shows six words. If they are the same, tap Words match and confirm at the Mac. If not, tap Cancel: someone else may be pairing.")
            }
        }
    }

    private func grid(_ columns: Int) -> some View {
        Grid(alignment: .leading, horizontalSpacing: 20, verticalSpacing: 8) {
            ForEach(Array(stride(from: 0, to: words.count, by: columns)), id: \.self) { start in
                GridRow {
                    // By place: a word may come up twice.
                    ForEach(start..<min(start + columns, words.count), id: \.self) { Text(words[$0]).fixedSize() }
                }
            }
        }
    }
}

/// The camera, reading QR codes until one is a denrei link.
private struct QRScanner: UIViewControllerRepresentable {
    let found: (String) -> Void

    func makeUIViewController(context: Context) -> DataScannerViewController {
        let scanner = DataScannerViewController(
            recognizedDataTypes: [.barcode(symbologies: [.qr])],
            qualityLevel: .balanced,
            isHighlightingEnabled: true
        )
        scanner.delegate = context.coordinator
        try? scanner.startScanning()
        return scanner
    }

    func updateUIViewController(_ controller: DataScannerViewController, context: Context) {}

    static func dismantleUIViewController(_ controller: DataScannerViewController, coordinator: Coordinator) {
        controller.stopScanning()
    }

    func makeCoordinator() -> Coordinator { Coordinator(found: found) }

    final class Coordinator: NSObject, DataScannerViewControllerDelegate {
        let found: (String) -> Void
        private var done = false

        init(found: @escaping (String) -> Void) { self.found = found }

        func dataScanner(_ scanner: DataScannerViewController, didAdd items: [RecognizedItem],
                         allItems: [RecognizedItem]) {
            for case .barcode(let code) in items {
                guard !done, let text = code.payloadStringValue, text.hasPrefix("denrei://pair") else { continue }
                done = true
                scanner.stopScanning()
                found(text)
            }
        }
    }
}
