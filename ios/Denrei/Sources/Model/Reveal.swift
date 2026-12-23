import Foundation

/// Text that arrives in bursts, shown a character at a time: each new one appears a little after
/// the one before and fades in, faster when much is waiting, so it never falls far behind.
/// What is corrected changes in place.
struct Reveal {
    /// How long a character takes to fade in.
    static let fade = 0.25
    /// The time between two characters, at most, and the most that what waits may take.
    static let step = 0.04, most = 0.35

    private(set) var characters: [Character] = []
    /// When each begins to appear (seconds, on the caller's clock).
    private var born: [Double] = []

    /// The text is `text` now.
    mutating func show(_ text: String, at now: Double) {
        let new = Array(text)
        let same = zip(characters, new).prefix { $0 == $1 }.count
        // What was there already and only reads differently stays as visible as it was.
        let kept = born.prefix(new.count)
        let started = kept.prefix { $0 <= now }.count
        characters = new
        born = Array(kept.prefix(max(same, started)))
        let waiting = new.count - born.count
        guard waiting > 0 else { return }
        let step = min(Self.step, Self.most / Double(waiting))
        var next = max(now, (born.last ?? -.infinity) + step)
        for _ in 0..<waiting {
            born.append(next)
            next += step
        }
    }

    /// How visible character `i` is, 0 to 1.
    func opacity(_ i: Int, at now: Double) -> Double { min(max((now - born[i]) / Self.fade, 0), 1) }

    /// The characters that are fully there come first: how many.
    func settled(at now: Double) -> Int { born.prefix { now - $0 >= Self.fade }.count }

    /// Whether something still appears.
    func moves(at now: Double) -> Bool { born.last.map { now - $0 < Self.fade } ?? false }
}
