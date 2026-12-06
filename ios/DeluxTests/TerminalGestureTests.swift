import SwiftTerm
import UIKit
import XCTest
@testable import Delux

@MainActor
final class TerminalGestureTests: XCTestCase {
    private func terminal(_ mode: String = "\u{1b}[?1002h\u{1b}[?1006h") -> (DeluxTerminalView, InputRecorder) {
        let view = DeluxTerminalView(frame: CGRect(x: 0, y: 0, width: 320, height: 320),
                                    font: UIFont.monospacedSystemFont(ofSize: 13, weight: .regular))
        let recorder = InputRecorder()
        view.terminalDelegate = recorder
        view.remoteInputEnabled = true
        view.feed(byteArray: ArraySlice("alpha beta gamma\r\n".utf8))
        view.feed(byteArray: ArraySlice(mode.utf8))
        view.layoutIfNeeded()
        addTeardownBlock { await MainActor.run { view.updateUiClosed() } }
        return (view, recorder)
    }

    private func cellSize(_ view: DeluxTerminalView) -> CGSize {
        let size = view.getOptimalFrameSize().size
        return CGSize(width: size.width / CGFloat(view.getTerminal().cols),
                      height: size.height / CGFloat(view.getTerminal().rows))
    }

    func testDownwardSwipeSendsWheelUpRatherThanLeftButtonDrag() {
        let (view, recorder) = terminal()
        let cell = cellSize(view)
        view.scrollRemote(by: cell.height * 12, at: CGPoint(x: cell.width * 2.5, y: cell.height * 3.5))
        XCTAssertEqual(recorder.text, "\u{1b}[<64;3;4M\u{1b}[<64;3;4M")
        XCTAssertFalse(view.selection.active)
    }

    func testUpwardSwipeSendsWheelDownRatherThanLeftButtonDrag() {
        let (view, recorder) = terminal()
        let cell = cellSize(view)
        view.scrollRemote(by: -cell.height * 12, at: CGPoint(x: cell.width * 2.5, y: cell.height * 3.5))
        XCTAssertEqual(recorder.text, "\u{1b}[<65;3;4M\u{1b}[<65;3;4M")
        XCTAssertFalse(view.selection.active)
    }

    func testSmallMovementsAccumulateAndDirectionCanReverse() {
        let (view, recorder) = terminal()
        let height = cellSize(view).height
        view.scrollRemote(by: height * 3, at: .zero)
        XCTAssertEqual(recorder.text, "")
        view.scrollRemote(by: height * 3, at: .zero)
        XCTAssertEqual(recorder.text, "\u{1b}[<64;1;1M")
        view.scrollRemote(by: -height * 3, at: .zero)
        view.scrollRemote(by: -height * 4, at: .zero)
        XCTAssertEqual(recorder.text, "\u{1b}[<64;1;1M\u{1b}[<65;1;1M")
    }

    func testMouseDisabledLeavesScrollingLocalAndSendsNoInput() {
        let (view, recorder) = terminal("")
        view.feed(byteArray: ArraySlice(String(repeating: "scrollback\r\n", count: 100).utf8))
        view.scrollRemote(by: 100, at: .zero)
        XCTAssertEqual(recorder.text, "")
        let bottom = view.scrollPosition
        view.scrollUp(lines: 5)
        XCTAssertLessThan(view.scrollPosition, bottom)
        view.scrollDown(lines: 5)
        XCTAssertEqual(view.scrollPosition, bottom)
        XCTAssertFalse(view.selection.active)
    }

    func testExplicitSelectionPreservesTextAndDoesNotSendMouseInput() {
        let (view, recorder) = terminal()
        view.selection.setSelection(start: Position(col: 0, row: 0), end: Position(col: 5, row: 0))
        view.scrollRemote(by: 100, at: .zero)
        view.feed(byteArray: ArraySlice("more output\r\n".utf8))
        XCTAssertEqual(view.selection.getSelectedText(), "alpha")
        XCTAssertEqual(recorder.text, "")
        view.selection.selectNone()
        view.scrollRemote(by: cellSize(view).height * 6, at: .zero)
        XCTAssertEqual(recorder.text, "\u{1b}[<64;1;1M")
    }

    func testDisablingMouseReportingMidGestureStopsRemoteInput() {
        let (view, recorder) = terminal()
        view.feed(byteArray: ArraySlice("\u{1b}[?1002l".utf8))
        view.scrollRemote(by: 100, at: .zero)
        XCTAssertEqual(recorder.text, "")
    }

    func testLegacyMouseProtocolUsesEncodedWheelButtons() {
        let (view, recorder) = terminal("\u{1b}[?1002h")
        let cell = cellSize(view)
        view.scrollRemote(by: cell.height * 6, at: CGPoint(x: cell.width * 2.5, y: cell.height * 3.5))
        XCTAssertEqual(recorder.text, "\u{1b}[M`#$")
    }

    func testPixelMouseProtocolReceivesViewportPixels() {
        let (view, recorder) = terminal("\u{1b}[?1002h\u{1b}[?1016h")
        view.scrollRemote(by: cellSize(view).height * 6, at: CGPoint(x: 25, y: 30))
        XCTAssertEqual(recorder.text, "\u{1b}[<64;25;30M")
    }

    func testDisconnectDropsScrollInputAndPartialDistanceBeforeReconnect() {
        let (view, recorder) = terminal()
        let height = cellSize(view).height
        view.scrollRemote(by: height * 4, at: .zero)
        view.remoteInputEnabled = false
        view.scrollRemote(by: height * 100, at: .zero)
        view.remoteInputEnabled = true
        view.scrollRemote(by: height * 2, at: .zero)
        XCTAssertEqual(recorder.text, "")
        view.scrollRemote(by: height * 4, at: .zero)
        XCTAssertEqual(recorder.text, "\u{1b}[<64;1;1M")
    }

    func testMouseModeChangeDropsPartialScrollDistance() {
        let (view, recorder) = terminal()
        let height = cellSize(view).height
        view.scrollRemote(by: height * 4, at: .zero)
        view.feed(byteArray: ArraySlice("\u{1b}[?1002l\u{1b}[?1002h".utf8))
        view.scrollRemote(by: height * 2, at: .zero)
        XCTAssertEqual(recorder.text, "")
    }

    func testBackgroundingDropsPartialScrollDistance() {
        let (view, recorder) = terminal()
        let height = cellSize(view).height
        view.scrollRemote(by: height * 4, at: .zero)
        NotificationCenter.default.post(name: UIApplication.willResignActiveNotification, object: nil)
        view.scrollRemote(by: height * 2, at: .zero)
        XCTAssertEqual(recorder.text, "")
    }
}

private final class InputRecorder: TerminalViewDelegate {
    private var bytes: [UInt8] = []
    var text: String { String(decoding: bytes, as: UTF8.self) }
    func send(source: TerminalView, data: ArraySlice<UInt8>) { bytes.append(contentsOf: data) }
    func sizeChanged(source: TerminalView, newCols: Int, newRows: Int) {}
    func setTerminalTitle(source: TerminalView, title: String) {}
    func hostCurrentDirectoryUpdate(source: TerminalView, directory: String?) {}
    func scrolled(source: TerminalView, position: Double) {}
    func rangeChanged(source: TerminalView, startY: Int, endY: Int) {}
    func requestOpenLink(source: TerminalView, link: String, params: [String: String]) {}
}
