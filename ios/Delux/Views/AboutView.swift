import SwiftUI
import UIKit

struct AboutView: View {
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            List {
                Section {
                    Text("Delux").font(.title2.bold())
                    Text("SSH and tmux sessions on your computers.")
                        .foregroundStyle(.secondary)
                    if let version = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String,
                       let build = Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String {
                        LabeledContent("Version", value: "\(version) (\(build))")
                    }
                }
                Section("Privacy and licenses") {
                    NavigationLink("Privacy Notice") {
                        LegalDocumentView(title: "Privacy Notice", resource: "PRIVACY", fileExtension: "txt")
                    }
                    .accessibilityIdentifier("about.privacy")
                    NavigationLink("Delux License") {
                        LegalDocumentView(title: "Delux License", resource: "LICENSE", fileExtension: nil)
                    }
                    .accessibilityIdentifier("about.license")
                    NavigationLink("Third-Party Notices") {
                        LegalDocumentView(title: "Third-Party Notices", resource: "THIRD-PARTY-NOTICES", fileExtension: "txt")
                    }
                    .accessibilityIdentifier("about.thirdPartyNotices")
                }
                Section {
                    Link("Source Code and Support", destination: URL(string: "https://github.com/delux-sh/delux")!)
                } footer: {
                    Text("Delux is free software under GPL-3.0-or-later, without warranty. Third-party components retain their own licenses.")
                }
            }
            .navigationTitle("About Delux")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                        .accessibilityIdentifier("about.done")
                }
            }
        }
    }
}

private struct LegalDocumentView: View {
    let title: String
    let resource: String
    let fileExtension: String?
    @State private var text: String?
    @State private var error: String?

    var body: some View {
        Group {
            if let text {
                LegalTextView(text: text)
            } else if let error {
                ContentUnavailableView("Document unavailable", systemImage: "doc.badge.ellipsis", description: Text(error))
            } else {
                ProgressView()
            }
        }
        .navigationTitle(title)
        .navigationBarTitleDisplayMode(.inline)
        .task {
            do {
                guard let url = Bundle.main.url(forResource: resource, withExtension: fileExtension) else {
                    throw CocoaError(.fileNoSuchFile)
                }
                text = try String(contentsOf: url, encoding: .utf8)
            } catch {
                self.error = error.localizedDescription
            }
        }
    }
}

private struct LegalTextView: UIViewRepresentable {
    let text: String

    func makeUIView(context: Context) -> UITextView {
        let view = UITextView(usingTextLayoutManager: true)
        view.isEditable = false
        view.font = .preferredFont(forTextStyle: .footnote)
        view.adjustsFontForContentSizeCategory = true
        view.textContainerInset = UIEdgeInsets(top: 16, left: 16, bottom: 16, right: 16)
        view.textContainer.lineFragmentPadding = 0
        view.accessibilityIdentifier = "about.document"
        return view
    }

    func updateUIView(_ view: UITextView, context: Context) {
        if view.text != text {
            view.text = text
        }
    }
}
