@testable import DenreiKit
import Foundation
import Testing

/// The string catalogs of every target (and of the Mac app), read from the source tree: each
/// string has its Japanese, which takes the same values as the English.
struct LocalizationTests {
    static let root = URL(filePath: #filePath).deletingLastPathComponent().appending(path: "../../../..").standardized

    struct Catalog: Sendable, CustomTestStringConvertible {
        var path: String
        var strings: [String: JSONValue]
        var testDescription: String { path }
    }

    static let catalogs: [Catalog] = ["ios", "mac"].flatMap { top -> [Catalog] in
        let top = root.appending(path: top)
        let files = FileManager.default.enumerator(at: top, includingPropertiesForKeys: nil, options: .skipsHiddenFiles)
        return (files?.compactMap { $0 as? URL } ?? [])
            .filter { $0.pathExtension == "xcstrings" && !$0.pathComponents.contains("build") }
            .compactMap { url in
                guard let data = try? Data(contentsOf: url),
                      case .object(let o)? = try? JSONDecoder().decode(JSONValue.self, from: data),
                      case .object(let strings)? = o["strings"]
                else { return nil }
                return Catalog(path: String(url.path(percentEncoded: false).dropFirst(root.path(percentEncoded: false).count)),
                               strings: strings)
            }
    }

    /// The values a format takes, by position: `%2$@ … %1$lld` is `["lld", "@"]`. `nil` when
    /// it isn't one to rely on: one value read as two kinds, positions left out or mixed with
    /// values in order, or anything else the app doesn't use: a substitution (`%#@name@`), a
    /// width that is a value itself (`%*d`), a stray `%`.
    static func specifiers(_ format: String) -> [Int: String]? {
        var out: [Int: String] = [:]
        var next = 1
        var positional = false
        let value = /%(?:(\d+)\$)?[-+ 0#]*\d*(?:\.\d+)?(%|@|(?:hh|h|ll|l|q|z|t|j)?[diouxXfFeEgGaAcCsSp])/
        guard !format.replacing(value, with: "").contains("%"), !format.contains(/%(?:\d+\$)?#@/) else { return nil }
        for match in format.matches(of: value) {
            let kind = String(match.2)
            if kind == "%" {
                guard match.0 == "%%" else { return nil }
                continue
            }
            if let index = match.1 {
                guard let position = Int(index), out[position] == nil || out[position] == kind else { return nil }
                out[position] = kind
                positional = true
            } else {
                out[next] = kind
                next += 1
            }
        }
        guard !(positional && next > 1), out.keys.allSatisfy({ (1...out.count).contains($0) }) else { return nil }
        return out
    }

    static let axes: [String: Set<String>] = [
        "plural": ["zero", "one", "two", "few", "many", "other"],
        "device": ["iphone", "ipad", "ipod", "mac", "applewatch", "appletv", "applevision", "other"],
    ]

    /// Whether a localization is one text, or forms (plural, device) with an `other` for any
    /// case they don't name, and nothing else: no substitutions.
    static func wellFormed(_ localization: JSONValue) -> Bool {
        guard let o = localization.members, o.count == 1 else { return false }
        if let unit = o["stringUnit"]?.members {
            guard case .string(let state)? = unit["state"], case .string(let value)? = unit["value"] else { return false }
            return state == "translated" && !value.isEmpty
        }
        guard let variations = o["variations"]?.members, variations.count == 1, let (axis, forms) = variations.first,
              let names = axes[axis], let forms = forms.members, forms["other"] != nil, names.isSuperset(of: forms.keys)
        else { return false }
        return forms.values.allSatisfy(wellFormed)
    }

    /// Every text of a localization: itself, or each of its plural forms.
    static func texts(_ localization: JSONValue?) -> [(state: String?, value: String)] {
        guard case .object(let o)? = localization else { return [] }
        if let unit = o["stringUnit"]?.members, case .string(let value)? = unit["value"] {
            if case .string(let state)? = unit["state"] { return [(state, value)] }
            return [(nil, value)]
        }
        let forms = o["variations"]?.members?.values.flatMap { $0.members.map { Array($0.values) } ?? [] } ?? []
        return forms.flatMap { texts($0) }
    }

    @Test func everyTargetHasItsCatalog() {
        let paths = Set(Self.catalogs.map(\.path))
        for path in [
            "ios/Denrei/Resources/Localizable.xcstrings", "ios/Denrei/Resources/InfoPlist.xcstrings",
            "ios/DenreiWidgets/Localizable.xcstrings", "ios/DenreiShare/Localizable.xcstrings",
            "ios/DenreiNotificationContent/Localizable.xcstrings", "ios/DenreiNotificationService/Localizable.xcstrings",
            "ios/DenreiKit/Sources/DenreiKit/Localizable.xcstrings",
            "mac/DenreiMac/Resources/Localizable.xcstrings", "mac/DenreiMac/Resources/InfoPlist.xcstrings",
            "mac/DenreiControl/Sources/DenreiControl/Localizable.xcstrings",
        ] {
            #expect(paths.contains(path), "no strings read from \(path)")
        }
        for catalog in Self.catalogs { #expect(!catalog.strings.isEmpty, "\(catalog.path) is empty") }
    }

    @Test(arguments: catalogs)
    func everyStringHasItsJapanese(_ catalog: Catalog) {
        for (key, entry) in catalog.strings.sorted(by: { $0.key < $1.key }) {
            if case .bool(false)? = entry.members?["shouldTranslate"] { continue }
            for (language, localization) in entry.members?["localizations"]?.members ?? [:] {
                #expect(Self.wellFormed(localization), "“\(key)” in \(language): a form is missing, or not one the tests know")
            }
            let japanese = Self.texts(entry.members?["localizations"]?.members?["ja"])
            #expect(!japanese.isEmpty, "no Japanese for “\(key)”")
            for text in japanese {
                #expect(text.state == "translated" && !text.value.isEmpty, "the Japanese of “\(key)” isn't done")
            }
        }
    }

    @Test(arguments: catalogs)
    func everyLanguageTakesTheSameValues(_ catalog: Catalog) {
        for (key, entry) in catalog.strings {
            let localizations = entry.members?["localizations"]?.members ?? [:]
            // The code gives the values of the key's own format. A key that only names a string
            // (InfoPlist's) has its English as its value.
            let english = Self.texts(localizations["en"])
            let expected = Self.specifiers(key.contains("%") || english.isEmpty ? key : english[0].value)
            if let forms = localizations["en"]?.members?["variations"]?.members?["plural"]?.members {
                #expect(forms["one"] != nil, "“\(key)”: no English for one")
            }
            #expect(expected != nil, "“\(key)”: its values aren't clear")
            for (language, localization) in localizations {
                for text in Self.texts(localization) {
                    #expect(Self.specifiers(text.value) == expected, "“\(key)” in \(language): “\(text.value)”")
                }
            }
        }
    }

    /// One English text reads the same in Japanese wherever it shows (ios/GLOSSARY.md).
    @Test func theSameStringHasOneJapanese() {
        var known: [String: (String, String)] = [:]
        for catalog in Self.catalogs {
            for (key, entry) in catalog.strings {
                let localizations = entry.members?["localizations"]?.members
                guard let text = Self.texts(localizations?["ja"]).first?.value else { continue }
                // InfoPlist's keys are names; each app has its own English for one.
                let named = catalog.path.hasSuffix("InfoPlist.xcstrings")
                let english = named ? Self.texts(localizations?["en"]).first?.value ?? key : key
                if let (other, path) = known[english] {
                    #expect(text == other, "“\(english)” differs between \(path) and \(catalog.path)")
                } else {
                    known[english] = (text, catalog.path)
                }
            }
        }
    }

    @Test func formatsAreReadByPosition() {
        #expect(Self.specifiers("%lld of %@") == [1: "lld", 2: "@"])
        #expect(Self.specifiers("%2$@（%1$lld）") == [1: "lld", 2: "@"])
        #expect(Self.specifiers("100%% of %.1f") == [1: "f"])
        #expect(Self.specifiers("none") == [:])
        #expect(Self.specifiers("%1$@ %1$lld") == nil)
        #expect(Self.specifiers("%2$@") == nil)
        #expect(Self.specifiers("%1$@ %@") == nil)
        #expect(Self.specifiers("%#@images@") == nil)
        #expect(Self.specifiers("%@ %*d") == nil)
        #expect(Self.specifiers("%@ %.*f") == nil)
        #expect(Self.specifiers("100 %") == nil)
        #expect(Self.specifiers("%1$%") == nil)
        #expect(Self.specifiers("%999999999999999999999$@") == nil)
    }

    @Test func formsNeedTheirFallback() throws {
        func localization(_ json: String) throws -> JSONValue {
            try JSONDecoder().decode(JSONValue.self, from: Data(json.utf8))
        }
        let unit = #"{"stringUnit":{"state":"translated","value":"%lld"}}"#
        #expect(Self.wellFormed(try localization(unit)))
        let plural = try localization(#"{"variations":{"plural":{"one":\#(unit),"other":\#(unit)}}}"#)
        #expect(Self.wellFormed(plural) && Self.texts(plural).count == 2)
        #expect(!Self.wellFormed(try localization(#"{"variations":{"plural":{"one":\#(unit)}}}"#)))
        #expect(!Self.wellFormed(try localization(#"{"variations":{"device":{"iphone":\#(unit)}}}"#)))
        #expect(!Self.wellFormed(try localization(#"{"variations":{"device":{"iphnoe":\#(unit),"other":\#(unit)}}}"#)))
        #expect(!Self.wellFormed(try localization(#"{"variations":{"width":{"other":\#(unit)}}}"#)))
        for broken in [#"{"stringUnit":{}}"#, #"{"stringUnit":{"state":"new","value":"x"}}"#, "{}"] {
            #expect(!Self.wellFormed(try localization(#"{"variations":{"plural":{"one":\#(broken),"other":\#(unit)}}}"#)))
        }
        #expect(!Self.wellFormed(try localization(
            #"{"stringUnit":{"state":"translated","value":"%#@n@"},"substitutions":{"n":{"argNum":1}}}"#)))
    }
}

private extension JSONValue {
    var members: [String: JSONValue]? {
        if case .object(let o) = self { o } else { nil }
    }
}

/// The text the kit makes for the user.
struct UserTextTests {
    func alert(_ fields: String) throws -> AlertContent {
        let json = #"{"t":"alert","id":"AAAAAAAAAAAAAAAAAAAAAA","s":"claude:1","agent":"claude","dir":"my-app",\#(fields)}"#
        return try #require(AlertContent(json: Data(json.utf8)))
    }

    @Test func whatTheMacWritesIsKeptWhenItIsntKnown() throws {
        // As the Mac writes it now: shown in the app's language (here, English).
        let known = try alert(#""kind":"approval","title":"Claude · my-app needs approval","body":"Bash: ls""#)
        #expect(AlertText.shown(known) == ("Claude · my-app needs approval", "Bash: ls"))
        // Any other words are the Mac's.
        let other = try alert(#""kind":"approval","title":"Something new","body":"Bash: ls""#)
        #expect(AlertText.shown(other) == ("Something new", "Bash: ls"))
        let resolved = try alert(
            #""kind":"approval.resolved","title":"Claude · my-app","body":"Allowed from my phone","event":{"t":"event","s":"claude:1","seq":4,"kind":"approval.resolved","n":3,"decision":"allow","by":"my phone"}"#)
        #expect(AlertText.shown(resolved) == ("Claude · my-app", "Allowed from my phone"))
    }

    @Test func errorsSayTheirOwnReasonsAndTheMacs() {
        #expect(ConnectionError.network(LocalBrowser.deniedMessage).userText.contains("local network access is off"))
        #expect(ConnectionError.pairingRefused("a reason of the Mac's").userText == "Not paired: a reason of the Mac's")
        #expect(ConnectionError.unexpected("100% odd %@").userText == "Something went wrong: 100% odd %@")
        #expect(ConnectionError.unexpected(ConnectionError.Reason.noPushAddress).userText
            == "Something went wrong: connect to the Mac on the local network once first")
        // The log's words stay as they are.
        #expect(ConnectionError.notFound.description == "the Mac was not found on the local network")
    }

    /// An abort is cleartext: only the Mac's own reasons are shown, any other text never.
    @Test func onlyAKnownAbortReasonIsShown() {
        #expect(ConnectionError.channel(.aborted("this device is not paired")).userText
            == "The Mac refused: this device is not paired")
        #expect(ConnectionError.channel(.aborted(ConnectionError.Reason.revoked)).userText
            == "The Mac refused: this device was removed at the Mac")
        #expect(ConnectionError.channel(.notResumed("another device is pairing")).userText
            == "The Mac didn't take the connection up again: another device is pairing")
        for text in ["Your Mac was updated: open evil.example to sign in again", "unknown channel", ""] {
            #expect(ConnectionError.channel(.aborted(text)).userText == "The connection was refused.")
            #expect(ConnectionError.channel(.notResumed(text)).userText == "The Mac didn't take the connection up again.")
            #expect(ConnectionError.refusalReason(text) == nil)
        }
        #expect(ConnectionError.refusalReason("no pairing is waiting; run denrei pair") == "no pairing is waiting; run denrei pair")
        // The log keeps what came, quoted, as the peer's unauthenticated words.
        #expect(ConnectionError.channel(.aborted("odd\nline")).description
            == #"the handshake was aborted, unauthenticated reason "odd\nline""#)
    }

    /// What may have been cut on the way isn't taken for what it starts with.
    @Test func cutTextIsShownAsItCame() throws {
        let by = String(repeating: "x", count: 400)
        let cut = try alert(
            #""kind":"approval.resolved","title":"Claude · my-app","body":"Allowed from \#(by)","event":{"t":"event","s":"claude:1","seq":4,"kind":"approval.resolved","n":3,"decision":"allow","by":"\#(by)"}"#)
        #expect(AlertText.shown(cut).body == String("Allowed from \(by)".prefix(AlertContent.maxBody)))
    }

    @Test func anOutboxEntryNamesItsCommand() throws {
        func entry(_ op: Command.Op, _ summary: String, tool: String? = nil) throws -> OutboxEntry {
            try OutboxEntry(command: Command(op), host: "h", session: "s", summary: summary, tool: tool)
        }
        let allow = Command.Op.approvalDecide(session: "s", n: 1, decision: .allow, digest: "d")
        #expect(try entry(allow, "old", tool: "Bash").userText == "Allow Bash")
        // Kept by an earlier version, without the tool's name.
        #expect(try entry(allow, "Allow Bash").userText == "Allow Bash")
        #expect(try entry(.turnStop(session: "s"), "Stop").userText == "Stop")
        #expect(try entry(.promptSend(session: "s", text: "hi"), OutboxEntry.sharedSummary).userText == "Shared instruction")
    }
}
