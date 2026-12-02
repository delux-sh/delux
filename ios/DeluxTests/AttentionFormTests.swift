import Combine
import SwiftUI
import WebKit
import XCTest
@testable import Delux

@MainActor
final class AttentionFormTests: XCTestCase {
    private final class AnswerStore: ObservableObject {
        @Published var answer: AttentionReviewFormAnswer?
    }

    private struct Host: View {
        let html: String
        @ObservedObject var store: AnswerStore

        var body: some View {
            AttentionFormEditor(html: html, requestKey: "private-test-request", answer: $store.answer)
        }
    }

    private func webView(in view: UIView) -> WKWebView? {
        if let web = view as? WKWebView { return web }
        return view.subviews.lazy.compactMap { self.webView(in: $0) }.first
    }

    private func host(_ controller: UIViewController) throws -> UIWindow {
        let scene = try XCTUnwrap(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.frame = scene.coordinateSpace.bounds
        window.rootViewController = controller
        window.makeKeyAndVisible()
        window.layoutIfNeeded()
        return window
    }

    func testNativeFormValuesAndOtherUseExactGroupSemantics() async throws {
        let initial = expectation(description: "Initial form values")
        let edited = expectation(description: "Edited native form values")
        var answers: [AttentionReviewFormAnswer] = []
        let html = """
        <form>
        <fieldset data-attention-name="route" data-attention-required="true" data-attention-array="false">
        <legend>Route</legend><label><input type="radio" name="route" value="lan" checked>LAN</label>
        <label><input type="radio" name="route" value="vpn">VPN</label>
        <label>Other<input type="text" name="route" data-attention-other="true"></label></fieldset>
        <fieldset data-attention-name="features" data-attention-array="true">
        <label><input type="checkbox" name="features" value="a">A</label>
        <label><input type="checkbox" name="features" value="b">B</label>
        <label>Other<input type="text" name="features" data-attention-other="true"></label></fieldset>
        <fieldset data-attention-name="one" data-attention-required="true" data-attention-array="false">
        <label>One<select multiple name="one" data-attention-array="false" required><option value="only" selected>Only</option></select></label>
        <label>Other<input name="one" data-attention-other="true"></label></fieldset>
        <fieldset data-attention-name="destination" data-attention-required="true" data-attention-array="false">
        <select name="destination" data-attention-array="false" required><option value="home" selected>Home</option></select>
        <label>Other<input name="destination" data-attention-other="true"></label></fieldset>
        <fieldset data-attention-name="targets" data-attention-required="true" data-attention-array="true">
        <select name="targets" multiple data-attention-array="true" required><option value="a" selected>A</option><option value="b">B</option></select>
        <label>Other<input name="targets" data-attention-other="true"></label></fieldset>
        <label>Count<input name="count" type="number" min="1" value="2" required></label>
        </form>
        """
        let store = AnswerStore()
        let observation = store.$answer.sink { answer in
            guard let answer else { return }
            answers.append(answer)
            if answers.count == 1 { initial.fulfill() }
            if answer.formJSON.contains("custom-route") && answer.formJSON.contains("custom-one") &&
                answer.formJSON.contains("custom-destination") && answer.formJSON.contains("custom-targets") {
                edited.fulfill()
            }
        }
        defer { observation.cancel() }
        let controller = UIHostingController(rootView: Host(html: html, store: store))
        let window = try host(controller)
        defer { window.isHidden = true; window.rootViewController = nil }
        await fulfillment(of: [initial], timeout: 15)
        let first = try XCTUnwrap(answers.first)
        let firstValues = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(first.formJSON.utf8)) as? [String: Any])
        XCTAssertEqual(firstValues["route"] as? String, "lan")
        XCTAssertEqual(firstValues["features"] as? [String], [])
        XCTAssertEqual(firstValues["one"] as? String, "only")
        XCTAssertEqual(firstValues["count"] as? Int, 2)
        XCTAssertEqual(firstValues["destination"] as? String, "home")
        XCTAssertEqual(firstValues["targets"] as? [String], ["a"])
        let web = try XCTUnwrap(webView(in: controller.view))
        _ = try await web.evaluateJavaScript("""
        for (const name of ['route', 'one', 'destination', 'targets']) {
          const extra = document.querySelector(`[name=${name}][data-attention-other]`);
          extra.value = `  custom-${name}  `;
          extra.dispatchEvent(new Event('input', {bubbles:true}));
        }
        """)
        await fulfillment(of: [edited], timeout: 5)
        let last = try XCTUnwrap(store.answer)
        let values = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(last.formJSON.utf8)) as? [String: Any])
        XCTAssertEqual(values["route"] as? String, "custom-route")
        XCTAssertEqual(values["one"] as? String, "custom-one")
        XCTAssertEqual(values["destination"] as? String, "custom-destination")
        XCTAssertEqual(values["targets"] as? [String], ["a", "custom-targets"])
        let checked = try await web.evaluateJavaScript("document.querySelector('input[name=route][value=lan]').checked")
        XCTAssertEqual(checked as? Bool, false)
    }

    func testRemoteScriptsCannotForgeTheReviewedAnswer() async throws {
        let collected = expectation(description: "App-owned collector")
        let html = """
        <form><label>Reply<input name="reply" value="native-value"></label></form>
        <script>window.webkit.messageHandlers.attentionForm.postMessage({key:'private-test-request',valid:true,values:{reply:'forged'},summary:'forged'});</script>
        """
        let store = AnswerStore()
        let observation = store.$answer.sink { answer in
            guard answer != nil else { return }
            collected.fulfill()
        }
        defer { observation.cancel() }
        let controller = UIHostingController(rootView: Host(html: html, store: store))
        let window = try host(controller)
        defer { window.isHidden = true; window.rootViewController = nil }
        await fulfillment(of: [collected], timeout: 15)
        let values = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(try XCTUnwrap(store.answer).formJSON.utf8)) as? [String: String])
        XCTAssertEqual(values, ["reply": "native-value"])
    }
}
