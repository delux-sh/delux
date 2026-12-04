import UIKit

final class RemoteTerminalScrollView: UIScrollView, UIScrollViewDelegate {
    var onDragBegan: (() -> Void)?
    var onScroll: ((CGFloat, CGPoint) -> Void)?

    private static let midpoint: CGFloat = 100_000
    private var previousOffset = RemoteTerminalScrollView.midpoint
    private var anchor = CGPoint.zero

    override init(frame: CGRect) {
        super.init(frame: frame)
        delegate = self
        isScrollEnabled = false
        isHidden = true
        isAccessibilityElement = false
        accessibilityElementsHidden = true
        showsVerticalScrollIndicator = false
        showsHorizontalScrollIndicator = false
        contentInsetAdjustmentBehavior = .never
        bounces = false
        decelerationRate = .normal
        contentSize = CGSize(width: frame.width, height: Self.midpoint * 2)
        contentOffset = CGPoint(x: 0, y: Self.midpoint)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }

    func fit(to frame: CGRect) {
        guard self.frame != frame else { return }
        stop()
        self.frame = frame
        contentSize.width = frame.width
    }

    func stop() {
        previousOffset = Self.midpoint
        setContentOffset(CGPoint(x: 0, y: Self.midpoint), animated: false)
    }

    func scrollViewWillBeginDragging(_ scrollView: UIScrollView) {
        anchor = panGestureRecognizer.location(in: superview)
        onDragBegan?()
    }

    func scrollViewDidScroll(_ scrollView: UIScrollView) {
        let distance = previousOffset - contentOffset.y
        previousOffset = contentOffset.y
        guard isScrollEnabled, isDragging || isDecelerating, distance != 0 else { return }
        onScroll?(distance, anchor)
    }

    func scrollViewDidEndDragging(_ scrollView: UIScrollView, willDecelerate decelerate: Bool) {
        if !decelerate { stop() }
    }

    func scrollViewDidEndDecelerating(_ scrollView: UIScrollView) {
        stop()
    }
}
