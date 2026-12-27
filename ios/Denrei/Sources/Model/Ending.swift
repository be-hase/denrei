import DenreiKit
import Foundation

/// One End Sessions lists, as the core in Rust says: by its launch, or by session for one whose launch
/// this device doesn't know. By its launch, so an End that arrives after another device ended and
/// resumed the conversation ends nothing of the new launch.
struct EndItem: Identifiable, Decodable {
    enum Target: Hashable {
        case launch(String)
        case session(String)
    }

    let id: String
    let target: Target
    let title: String
    /// Something is lost by ending it, or it is still starting.
    let asks: Bool
    private let says: Said
    /// The agent, the directory, and what else is to know.
    var detail: String { says.text }
    /// What ending it does, for `message(_:)`.
    private let ending: JSONValue

    init(from decoder: any Decoder) throws {
        let o = try CoreObject(decoder)
        id = try o("key")
        target = if let launch: String = try o.some("launch") { .launch(launch) } else { .session(try o("s")) }
        title = (try o("title") as SessionTitle).shown
        asks = try o.on("asks")
        says = try o("detail")
        ending = try o("ending")
    }

    var command: Command.Op {
        switch target {
        case .launch(let id): .sessionEnd(.launch(id))
        case .session(let id): .sessionEnd(.session(id))
        }
    }

    /// What `ending` says of it, by its name.
    func ends(_ what: String) -> Bool {
        if case .object(let fields) = ending { fields[what] == .bool(true) } else { false }
    }

    /// What ending `items` does.
    static func message(_ items: [EndItem]) -> String {
        let lines: [Said]? = SessionCore.ask(CoreCall("ends_say", ["ending": items.map(\.ending)]))
        return (lines ?? []).map(\.text).joined(separator: "\n")
    }

    /// By their titles, as the app's language sorts them.
    static func sorted(_ items: [EndItem]) -> [EndItem] {
        items.sorted {
            let order = $0.title.localizedStandardCompare($1.title)
            return order == .orderedSame ? $0.detail < $1.detail : order == .orderedAscending
        }
    }
}
