import DenreiAppCore
import DenreiKit
import Foundation

/// The sessions of one Mac: what the core in Rust makes of the Mac's messages and of what the user
/// does (`daemon/crates/denrei-app`). It answers with what is to be shown that wasn't
/// (`CoreAnswer`), or nothing when it couldn't read what it was told.
@MainActor
final class SessionCore {
    private let core = AppCore()

    /// The Mac's message, as it came. `images`: those in the composer of the session it is about.
    func said(_ message: Data, images: [ImageChip] = []) -> CoreAnswer<Nothing>? {
        var call = Data(#"{"now":\#(Date.now.unixMilliseconds),"#.utf8)
        if !images.isEmpty {
            call += Data(#""images":"#.utf8) + Self.data(known(images)) + Data(",".utf8)
        }
        return tell(call + Data(#""message":"#.utf8) + message + Data("}".utf8))
    }

    /// What the user did in session `s`, or the app for them: `Do` in the core.
    func did<Answer: Decodable>(_ s: String, _ what: CoreCall) -> CoreAnswer<Answer>? {
        tell(["s": s, "do": what])
    }

    /// What the user or the app did about the Mac's launches: `HostDo` there.
    func did(launches what: CoreCall) -> CoreAnswer<Nothing>? { tell(["launches": what]) }

    /// ...or in New Session, which is `form` to the core, and has `images`: `FormDo` there.
    func did<Answer: Decodable>(form: Int64, images: [ImageChip], _ what: CoreCall) -> CoreAnswer<Answer>? {
        tell(["form": CoreFields(["n": form, "images": images.map(\.id.uuidString), "do": what])])
    }

    /// ...or in the Resume sheet: `ResumeDo` there.
    func did<Answer: Decodable>(resume form: Int64, _ what: CoreCall) -> CoreAnswer<Answer>? {
        tell(["resume": CoreFields(["n": form, "do": what])])
    }

    /// What the app knows of the Mac beside its messages: `Mac` there.
    func knows(_ mac: CoreFields) -> CoreAnswer<Nothing>? { tell(["mac": mac]) }

    private func tell<Answer: Decodable>(_ call: KeyValuePairs<String, (any CoreJSON)?>) -> CoreAnswer<Answer>? {
        var fields = CoreFields(call)
        fields["now"] = Date.now.unixMilliseconds
        return tell(Self.data(fields))
    }

    private func tell<Answer: Decodable>(_ call: Data) -> CoreAnswer<Answer>? {
        do {
            return try Self.read(core.tell(call))
        } catch {
            // Only what kind of error: it may quote what was said.
            Log.shared.add("the core passed over a call: \(type(of: error))")
            assertionFailure("the core and the app disagree: \(error)")
            return nil
        }
    }

    /// What the core says to a question that is about no Mac: `Question` there.
    static func ask<Answer: Decodable>(_ question: CoreCall) -> Answer? {
        do {
            return try read(AppCore.ask(data(question)))
        } catch {
            Log.shared.add("the core passed over a question: \(type(of: error))")
            assertionFailure("the core and the app disagree: \(error)")
            return nil
        }
    }

    private static let decoder = JSONDecoder()
    private static let encoder = JSONEncoder()

    private static func read<Answer: Decodable>(_ json: Data) throws -> Answer {
        try decoder.decode(Answer.self, from: json)
    }

    private static func data(_ value: some CoreJSON) -> Data { (try? encoder.encode(value.inJSON)) ?? Data("null".utf8) }
}

/// What the core says: the answer to what was asked, and what is to be shown that wasn't.
struct CoreAnswer<Answer: Decodable>: Decodable {
    /// Nil also when there is none.
    var answer: Answer?
    var launches: LaunchChanges?
    var form: NewSessionForm.Changes?
    var resume: ResumeForm.Changes?
    /// What End Sessions lists, when it is another than before.
    var ends: [EndItem]?
    /// What is written and not sent, to be kept in place of what there is.
    var drafts: JSONValue?
    var changes: [SessionModel.Changes]
}

/// In place of an answer, for what has none.
struct Nothing: Decodable {
    init(from decoder: any Decoder) {}
}

/// What goes to the core, as JSON.
protocol CoreJSON {
    var inJSON: JSONValue { get }
}

extension String: CoreJSON { var inJSON: JSONValue { .string(self) } }
extension Bool: CoreJSON { var inJSON: JSONValue { .bool(self) } }
extension Int: CoreJSON { var inJSON: JSONValue { .integer(Int64(self)) } }
extension Int64: CoreJSON { var inJSON: JSONValue { .integer(self) } }
extension JSONValue: CoreJSON { var inJSON: JSONValue { self } }
extension Array: CoreJSON where Element: CoreJSON { var inJSON: JSONValue { .array(map(\.inJSON)) } }
/// `null`, where the core tells that from nothing said. A field without a value is left out.
extension Optional: CoreJSON where Wrapped: CoreJSON { var inJSON: JSONValue { self?.inJSON ?? .null } }

/// The fields of an object; one that is nil is left out.
struct CoreFields: CoreJSON, ExpressibleByDictionaryLiteral {
    private var fields: [String: JSONValue] = [:]

    init(dictionaryLiteral elements: (String, (any CoreJSON)?)...) {
        for (key, value) in elements { fields[key] = value?.inJSON }
    }

    init(_ elements: KeyValuePairs<String, (any CoreJSON)?>) {
        for (key, value) in elements { fields[key] = value?.inJSON }
    }

    init(_ given: [String: Bool]) { fields = given.mapValues(JSONValue.bool) }

    subscript(key: String) -> (any CoreJSON)? {
        get { fields[key] }
        set { fields[key] = newValue?.inJSON }
    }

    var inJSON: JSONValue { .object(fields) }
}

/// Something done, or asked: its name in the core, and what goes with it.
struct CoreCall: CoreJSON {
    private let json_: JSONValue

    init(_ name: String, _ fields: KeyValuePairs<String, (any CoreJSON)?> = [:]) { self.init(name, with: CoreFields(fields)) }

    init(_ name: String, with value: some CoreJSON) { json_ = .object([name: value.inJSON]) }

    var inJSON: JSONValue { json_ }
}

/// What a result of the Mac's has, which the core takes as an object: nothing in it for anything else.
func resultData(_ data: JSONValue?) -> JSONValue {
    if let data, case .object = data { data } else { .object([:]) }
}

/// The images of a composer: each by its own id, with the Mac's once it is uploaded.
func known(_ images: [ImageChip]) -> JSONValue {
    .array(images.map { .array([.string($0.id.uuidString), $0.uploadedID.inJSON]) })
}

/// An object the core gives, read by the names of its fields.
struct CoreObject {
    struct Name: CodingKey, ExpressibleByStringLiteral {
        let stringValue: String
        var intValue: Int? { nil }

        init(stringLiteral value: String) { stringValue = value }
        init(stringValue: String) { self.stringValue = stringValue }
        init?(intValue: Int) { nil }
    }

    private let fields: KeyedDecodingContainer<Name>

    init(_ decoder: any Decoder) throws { fields = try decoder.container(keyedBy: Name.self) }

    private init(_ fields: KeyedDecodingContainer<Name>) { self.fields = fields }

    var names: [Name] { fields.allKeys }

    func has(_ name: Name) -> Bool { fields.contains(name) }

    func callAsFunction<Value: Decodable>(_ name: Name) throws -> Value { try fields.decode(Value.self, forKey: name) }

    /// Nil also when it is left out.
    func some<Value: Decodable>(_ name: Name) throws -> Value? { try fields.decodeIfPresent(Value.self, forKey: name) }

    /// Empty when it is left out.
    func list<Value: Decodable>(_ name: Name) throws -> [Value] { try some(name) ?? [] }

    /// Left out, it isn't on.
    func on(_ name: Name) throws -> Bool { try some(name) ?? false }

    /// A time in milliseconds.
    func time(_ name: Name) throws -> Date? { try some(name).map(Date.init(milliseconds:)) }

    func object(_ name: Name) throws -> CoreObject? {
        guard has(name), try !fields.decodeNil(forKey: name) else { return nil }
        return CoreObject(try fields.nestedContainer(keyedBy: Name.self, forKey: name))
    }
}

extension Date {
    init(milliseconds: Int64) { self.init(timeIntervalSince1970: TimeInterval(milliseconds) / 1000) }
}

/// Something the core has the fields of, each given as it changes.
protocol CoreMirror: AnyObject {
    typealias Setter = (Self) -> Void

    /// Sets what `name` stands for to what `fields` has for it; nil when it stands for nothing here.
    static func setter(_ name: CoreObject.Name, _ fields: CoreObject) throws -> Setter?
}

extension CoreMirror {
    static func set<Value: Decodable>(
        _ path: ReferenceWritableKeyPath<Self, Value>, _ name: CoreObject.Name, _ fields: CoreObject
    ) throws -> Setter {
        let value: Value = try fields(name)
        return { $0[keyPath: path] = value }
    }
}

/// The fields of a `Mirror` that are others now.
struct CoreSet<Mirror: CoreMirror>: Decodable {
    private let setters: [Mirror.Setter]

    init(from decoder: any Decoder) throws { try self.init(CoreObject(decoder)) }

    init(_ fields: CoreObject) throws {
        setters = try fields.names.map { name in
            guard let setter = try Mirror.setter(name, fields) else {
                throw DecodingError.dataCorrupted(.init(codingPath: [name], debugDescription: "nothing here has it"))
            }
            return setter
        }
    }

    func apply(to mirror: Mirror) { for set in setters { set(mirror) } }
}
