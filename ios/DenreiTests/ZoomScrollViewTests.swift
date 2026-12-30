import Testing
import UIKit
@testable import Denrei

/// A zoomed picture moves no further than its edges.
@MainActor struct ZoomScrollViewTests {
    @Test(arguments: [
        // As wide as the screen, 200 high at first: at 3 it still fits, at 6 it is 1200 high.
        (CGSize(width: 1000, height: 500), 3.0, 800.0...800.0, 0.0...800.0),
        (CGSize(width: 1000, height: 500), 6.0, 1800.0...2200.0, 0.0...2000.0),
        (CGSize(width: 400, height: 800), 3.0, 0.0...1600.0, 0.0...800.0),
        (CGSize(width: 1000, height: 500), 1.0, 0.0...0.0, 0.0...0.0),
    ])
    func movesOverThePictureOnly(picture: CGSize, zoom: CGFloat, down: ClosedRange<CGFloat>, across: ClosedRange<CGFloat>) {
        let scroll = ZoomScrollView(frame: CGRect(x: 0, y: 0, width: 400, height: 800))
        let shown = Shown(frame: scroll.bounds)
        scroll.picture = picture
        scroll.delegate = shown
        scroll.maximumZoomScale = 6
        scroll.addSubview(shown.view)
        scroll.contentSize = scroll.bounds.size
        scroll.setZoomScale(zoom, animated: false)
        scroll.layoutIfNeeded()
        let insets = scroll.contentInset, size = scroll.contentSize
        #expect(-insets.top == down.lowerBound && size.height + insets.bottom - 800 == down.upperBound)
        #expect(-insets.left == across.lowerBound && size.width + insets.right - 400 == across.upperBound)
    }

    private final class Shown: NSObject, UIScrollViewDelegate {
        let view: UIView
        init(frame: CGRect) { view = UIView(frame: frame) }
        func viewForZooming(in scrollView: UIScrollView) -> UIView? { view }
    }
}
