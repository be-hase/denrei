import SwiftUI

/// Whether a scroll view goes on to its end as it grows: while the reader is near it. Scrolled up
/// to read what came before, it stays where it is, until the reader comes back.
struct EndFollower: Equatable {
    /// Where the scroll view is, in points of what it shows.
    struct Place: Equatable {
        /// How far down its top edge is.
        var top: CGFloat
        /// How much there is below its bottom edge.
        var below: CGFloat
        /// How much there is in all.
        var height: CGFloat
    }

    /// This close to the end is at it.
    static let near: CGFloat = 80

    private(set) var follows = true

    /// More at the end isn't the reader's doing: only a move up is, with nothing gone from what is
    /// shown.
    mutating func moved(from old: Place, to new: Place) {
        if new.below <= Self.near {
            follows = true
        } else if new.top < old.top, new.height >= old.height {
            follows = false
        }
    }
}

extension EndFollower.Place {
    init(_ geometry: ScrollGeometry) {
        let visible = geometry.visibleRect
        self.init(top: visible.minY, below: geometry.contentSize.height - visible.maxY, height: geometry.contentSize.height)
    }
}

/// Scrolls to `end` as `shown` changes, while the reader is near it (`EndFollower`), and wherever
/// they are for what they did here themselves (`own`, by what was shown before and is now).
struct FollowsEnd<Shown: Equatable>: ViewModifier {
    let shown: Shown
    let end: String
    let proxy: ScrollViewProxy
    let own: (_ before: Shown, _ now: Shown) -> Bool
    @State private var follower = EndFollower()

    func body(content: Content) -> some View {
        content
            .onScrollGeometryChange(for: EndFollower.Place.self) { EndFollower.Place($0) } action: { old, new in
                var next = follower
                next.moved(from: old, to: new)
                // Not at every point scrolled.
                if next != follower { follower = next }
            }
            .onChange(of: shown) { before, now in
                guard follower.follows || own(before, now) else { return }
                withAnimation { proxy.scrollTo(end, anchor: .bottom) }
            }
    }
}

/// Where the end of a long list starts whose rows are always laid out, the rows before it being made
/// only as they are scrolled to.
///
/// The heights of rows not made yet are guessed at. A scroll view opened at the end of such rows alone
/// moves as the guesses are corrected, and may come to rest where no row was made: it shows nothing
/// until it is scrolled.
@MainActor final class LaidOutEnd {
    /// Enough to fill any screen, also with rows of one line.
    static let least = 40
    /// So many are laid out at most.
    static let most = 300
    private var first: String?

    /// The index in `ids` where it starts: it stays at the same row as more come, so that none on the
    /// screen is made anew, until there are too many.
    func start(of ids: [String]) -> Int {
        if let first, let index = ids.lastIndex(of: first), (Self.least...Self.most).contains(ids.count - index) { return index }
        let index = max(0, ids.count - Self.least)
        first = index < ids.count ? ids[index] : nil
        return index
    }
}
