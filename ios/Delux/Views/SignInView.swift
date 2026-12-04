import SwiftUI

struct SignInView: View {
    @Environment(AppModel.self) private var model
    let prompt: SignInPrompt
    let onAdvanced: (Computer) -> Void
    @State private var username: String
    @State private var password = ""
    @State private var error: String?

    init(prompt: SignInPrompt, onAdvanced: @escaping (Computer) -> Void) {
        self.prompt = prompt
        self.onAdvanced = onAdvanced
        _username = State(initialValue: prompt.computer.username)
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    LabeledContent("Computer", value: prompt.computer.name)
                    LabeledContent("Address", value: "\(prompt.computer.hostname):\(String(prompt.computer.port))")
                        .font(.callout.monospaced())
                }
                Section {
                    TextField("SSH username", text: $username)
                        .textContentType(.username)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .accessibilityIdentifier(AccessibilityID.signInUsername)
                    SecureField("Password", text: $password)
                        .textContentType(.password)
                        .accessibilityIdentifier(AccessibilityID.signInPassword)
                        .submitLabel(.go)
                        .onSubmit { if canSubmit { submit() } }
                } footer: {
                    if prompt.computer.authentication == .key {
                        Text("Sign In explicitly switches this connection to password authentication. Your saved SSH key is kept. Cancel leaves the connection unchanged.")
                    } else {
                        Text("Use the account name and password from this computer. On a Mac, run whoami in Terminal to find the account name. The password stays in this iPhone's Keychain; Delux verifies the host key before sending it.")
                    }
                }
                if let error {
                    Section {
                        Text(error)
                            .foregroundStyle(.red)
                            .accessibilityIdentifier(AccessibilityID.signInError)
                    }
                }
                Section {
                    Button("Advanced Settings") {
                        var computer = prompt.computer
                        computer.username = username
                        password = ""
                        onAdvanced(computer)
                    }
                    .accessibilityIdentifier(AccessibilityID.signInAdvanced)
                }
            }
            .navigationTitle("Sign In")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") {
                        password = ""
                        model.cancelSignIn(prompt)
                    }
                    .accessibilityIdentifier(AccessibilityID.signInCancel)
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Connect", action: submit)
                        .disabled(!canSubmit)
                        .accessibilityIdentifier(AccessibilityID.signInConnect)
                }
            }
        }
    }

    private var canSubmit: Bool {
        !username.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && !password.isEmpty
    }

    private func submit() {
        do {
            try model.submitSignIn(prompt, username: username, password: password)
            password = ""
        } catch {
            self.error = error.localizedDescription
        }
    }
}
