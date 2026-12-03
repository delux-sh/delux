import SwiftUI
import WebKit

/// Remote form markup is data: no page scripts, navigation, network requests or persistent storage.
/// The app-owned collector previews values; the live harness remains the authoritative validator.
struct AttentionFormEditor: UIViewRepresentable {
    let html: String
    let requestKey: String
    @Binding var answer: AttentionReviewFormAnswer?

    func makeCoordinator() -> Coordinator { Coordinator(self) }

    func makeUIView(context: Context) -> WKWebView {
        let configuration = WKWebViewConfiguration()
        configuration.websiteDataStore = .nonPersistent()
        configuration.userContentController.add(context.coordinator, name: "attentionForm")
        let webView = WKWebView(frame: .zero, configuration: configuration)
        webView.isOpaque = false
        webView.backgroundColor = .clear
        webView.scrollView.backgroundColor = .clear
        webView.navigationDelegate = context.coordinator
        webView.accessibilityIdentifier = "attention.review.form"
        return webView
    }

    func updateUIView(_ webView: WKWebView, context: Context) {
        context.coordinator.parent = self
        guard context.coordinator.loadedKey != requestKey || context.coordinator.loadedHTML != html else { return }
        context.coordinator.loadedKey = requestKey
        context.coordinator.loadedHTML = html
        webView.configuration.userContentController.removeAllUserScripts()
        let key = String(decoding: try! JSONEncoder().encode(requestKey), as: UTF8.self)
        let script = "const attentionRequestKey = \(key);\n" + Self.collector
        webView.configuration.userContentController.addUserScript(
            WKUserScript(source: script, injectionTime: .atDocumentEnd, forMainFrameOnly: true))
        webView.loadHTMLString(Self.document(html), baseURL: nil)
    }

    static func dismantleUIView(_ webView: WKWebView, coordinator: Coordinator) {
        webView.stopLoading()
        webView.configuration.userContentController.removeScriptMessageHandler(forName: "attentionForm")
        webView.configuration.userContentController.removeAllUserScripts()
        webView.navigationDelegate = nil
    }

    final class Coordinator: NSObject, WKScriptMessageHandler, WKNavigationDelegate {
        var parent: AttentionFormEditor
        var loadedKey: String?
        var loadedHTML: String?

        init(_ parent: AttentionFormEditor) { self.parent = parent }

        func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
            guard message.frameInfo.isMainFrame, message.name == "attentionForm",
                  let body = message.body as? [String: Any], body["key"] as? String == parent.requestKey else { return }
            guard body["valid"] as? Bool == true, let values = body["values"] as? [String: Any],
                  JSONSerialization.isValidJSONObject(values),
                  let data = try? JSONSerialization.data(withJSONObject: values, options: [.sortedKeys]),
                  data.count <= 65_536,
                  let summary = body["summary"] as? String, summary.utf8.count <= 65_536 else {
                parent.answer = nil
                return
            }
            parent.answer = AttentionReviewFormAnswer(formJSON: String(decoding: data, as: UTF8.self), summary: summary)
        }

        func webView(_ webView: WKWebView, decidePolicyFor navigationAction: WKNavigationAction,
                     decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
            // The only permitted document is our loadHTMLString initial about:blank page.
            let initial = navigationAction.navigationType == .other &&
                navigationAction.request.url?.absoluteString == "about:blank"
            decisionHandler(initial ? .allow : .cancel)
        }

        func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
            parent.answer = nil
        }
    }

    private static func document(_ html: String) -> String {
        """
        <!doctype html><html><head><meta charset="utf-8">
        <meta name="viewport" content="width=device-width, initial-scale=1, maximum-scale=5">
        <meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'none'; style-src 'unsafe-inline'; img-src data:; connect-src 'none'; frame-src 'none'; object-src 'none'; form-action 'none'; base-uri 'none'">
        <style>
        :root { color-scheme: light dark; font: -apple-system-body; }
        body { margin: 8px; overflow-wrap: anywhere; }
        fieldset { border: 1px solid GrayText; border-radius: 8px; margin: 12px 0; padding: 12px; min-width: 0; }
        label { display: block; margin: 10px 0; line-height: 1.45; }
        input, textarea, select { font: inherit; max-width: 100%; box-sizing: border-box; }
        input:not([type=radio]):not([type=checkbox]), textarea, select { display: block; width: 100%; padding: 10px; margin-top: 6px; }
        input[type=radio], input[type=checkbox] { width: 22px; height: 22px; vertical-align: middle; margin-right: 8px; }
        textarea { min-height: 100px; } img, svg { max-width: 100%; height: auto; }
        pre { white-space: pre-wrap; } table { max-width: 100%; } button, input[type=submit] { display: none; }
        </style></head><body>\(html)</body></html>
        """
    }

    private static let collector = #"""
    (() => {
      const forms = document.querySelectorAll('form');
      const post = (valid, values = {}, summary = '') => window.webkit.messageHandlers.attentionForm.postMessage({key: attentionRequestKey, valid, values, summary});
      if (forms.length !== 1) { post(false); return; }
      const form = forms[0];
      const inputs = Array.from(form.querySelectorAll('input,select,textarea'));
      const originals = new Map(inputs.map(input => [input, input.required]));
      form.addEventListener('submit', event => event.preventDefault());
      const collect = event => {
        const groups = new Map();
        for (const input of inputs) {
          if (!input.name || input.disabled || ['submit','button','reset','file','password'].includes(input.type)) continue;
          if (!groups.has(input.name)) groups.set(input.name, []);
          groups.get(input.name).push(input);
        }
        const values = Object.create(null);
        let supported = !inputs.some(input => ['file','password'].includes(input.type));
        for (const [name, controls] of groups) {
          const radios = controls.filter(input => input.type === 'radio');
          const checks = controls.filter(input => input.type === 'checkbox');
          const other = controls.find(input => input.dataset.attentionOther === 'true');
          if (other && event && radios.includes(event.target)) other.value = '';
          const extra = other && other.value.trim() ? other.value.trim() : undefined;
          if (radios.length) {
            if (event && event.target === other && extra !== undefined) radios.forEach(input => { input.checked = false; });
            radios.forEach(input => { input.required = originals.get(input) && extra === undefined; });
            const selected = radios.find(input => input.checked);
            if (extra !== undefined) values[name] = extra;
            else if (selected) values[name] = selected.value;
          } else if (checks.length) {
            const array = controls[0].closest('[data-attention-array]')?.dataset.attentionArray === 'true';
            const selected = checks.filter(input => input.checked).map(input => input.value);
            if (array) {
              if (extra !== undefined) selected.push(extra);
              values[name] = selected;
            } else if (extra !== undefined) values[name] = extra;
            else if (selected.length) values[name] = selected[0];
          } else {
            const primary = controls.filter(input => input !== other);
            if (primary.length !== 1) { supported = false; continue; }
            const input = primary[0];
            if (input.tagName === 'SELECT') {
              const array = input.dataset.attentionArray === 'true' ||
                (input.multiple && input.dataset.attentionArray !== 'false');
              if (!array && other && event && event.target === input) other.value = '';
              const typed = other && other.value.trim() ? other.value.trim() : undefined;
              if (!array && typed !== undefined) input.selectedIndex = -1;
              input.required = originals.get(input) && typed === undefined;
              const selected = Array.from(input.selectedOptions).map(option => option.value);
              if (array) {
                if (typed !== undefined) selected.push(typed);
                values[name] = selected;
              } else if (typed !== undefined) values[name] = typed;
              else if (selected.length) values[name] = selected[0];
            } else {
              if (other) { supported = false; continue; }
              if (input.type === 'number') {
                if (input.value !== '') {
                  if (!Number.isFinite(input.valueAsNumber)) supported = false;
                  else values[name] = input.valueAsNumber;
                }
              } else values[name] = input.value;
            }
          }
        }
        for (const group of form.querySelectorAll('[data-attention-required="true"]')) {
          const value = values[group.dataset.attentionName];
          if (value === undefined || value === '' || (Array.isArray(value) && !value.length)) supported = false;
        }
        const valid = supported && form.checkValidity();
        post(valid, values, JSON.stringify(values, null, 2));
      };
      form.addEventListener('input', collect);
      form.addEventListener('change', collect);
      collect();
    })();
    """#
}
