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
                } footer: {
                    if prompt.computer.authentication == .key {
                        Text("Sign In explicitly switches this connection to password authentication. Your saved SSH key is kept. Cancel leaves the connection unchanged.")
                    } else {
                        Text("Use your account on this computer. The password is saved in this iPhone's Keychain. Delux verifies the SSH host key before sending credentials.")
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
                    Button("Sign In and Connect", action: submit)
                        .accessibilityIdentifier(AccessibilityID.signInConnect)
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
            }
        }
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
