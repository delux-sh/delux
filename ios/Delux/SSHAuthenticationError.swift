import Foundation

enum SSHAuthenticationError: LocalizedError, Equatable {
    case missingPassword
    case rejected(passwordSupported: Bool)
    case unsupportedMethod(passwordSupported: Bool)

    var canSignInWithPassword: Bool {
        switch self {
        case .missingPassword: return true
        case .rejected(let passwordSupported), .unsupportedMethod(let passwordSupported):
            return passwordSupported
        }
    }

    var errorDescription: String? {
        switch self {
        case .missingPassword:
            return "Sign in with the SSH password for this computer."
        case .rejected(let passwordSupported):
            return passwordSupported
                ? "SSH sign-in was rejected. Check your username and password, or your installed public key."
                : "SSH authentication was rejected. Check your username and installed public key. This server does not offer password sign-in."
        case .unsupportedMethod(let passwordSupported):
            return passwordSupported
                ? "This server does not accept the saved SSH authentication method. Sign in with a password."
                : "This server does not accept the selected SSH authentication method or offer password sign-in. Keyboard-interactive and multi-factor authentication are not supported."
        }
    }
}
