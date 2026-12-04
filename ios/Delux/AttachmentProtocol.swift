import Foundation

struct UploadedAttachment: Equatable {
    let remotePath: String
    let byteCount: Int64
    let name: String

    fileprivate init(remotePath: String, byteCount: Int64, name: String) {
        self.remotePath = remotePath
        self.byteCount = byteCount
        self.name = name
    }

    var pasteText: String {
        "'" + remotePath.replacingOccurrences(of: "'", with: "'\\''") + "' "
    }
}

enum AttachmentProtocolError: LocalizedError, Equatable {
    case invalidFile
    case tooLarge
    case changedFile
    case invalidFilename
    case invalidReceipt

    var errorDescription: String? {
        switch self {
        case .invalidFile: return "Choose a regular local file to attach."
        case .tooLarge: return "Attachments must be 100 MiB or smaller."
        case .changedFile: return "The attachment changed while it was being uploaded. Select it again."
        case .invalidFilename: return "The attachment name contains unsupported characters. Rename it and try again."
        case .invalidReceipt: return "The computer did not confirm the attachment upload."
        }
    }
}

enum AttachmentProtocol {
    static let maximumBytes: Int64 = 100 * 1024 * 1024

    static func validateSize(_ byteCount: Int64) throws {
        guard byteCount >= 0 else { throw AttachmentProtocolError.invalidFile }
        guard byteCount <= maximumBytes else { throw AttachmentProtocolError.tooLarge }
    }

    struct Upload {
        let byteCount: Int64
        let name: String
        let directoryPrefix: String
        let remoteFilename: String

        init(filename: String, byteCount: Int64, identity: UUID = UUID()) throws {
            try AttachmentProtocol.validateSize(byteCount)
            guard !filename.unicodeScalars.contains(where: { $0.properties.generalCategory == .control }) else {
                throw AttachmentProtocolError.invalidFilename
            }
            let name = (filename as NSString).lastPathComponent
            guard !name.isEmpty, name != ".", name != "..", name != "/" else {
                throw AttachmentProtocolError.invalidFilename
            }
            self.name = name
            self.byteCount = byteCount
            directoryPrefix = "/tmp/delux-attachment-" + identity.uuidString.lowercased() + "."
            let ext = (name as NSString).pathExtension.lowercased()
            let safeExtension = !ext.isEmpty && ext.utf8.count <= 16 && ext.utf8.allSatisfy {
                (97...122).contains($0) || (48...57).contains($0)
            }
            remoteFilename = "attachment" + (safeExtension ? "." + ext : "")
        }

        var command: String {
            let script = """
            umask 077
            directory=$(mktemp -d '\(directoryPrefix)XXXXXXXX') || exit 1
            trap 'rm -rf "$directory"' 0
            trap 'exit 1' 1 2 3 13 15
            chmod 700 "$directory" || exit 1
            cat > "$directory/.partial" || exit 1
            actual=$(LC_ALL=C wc -c < "$directory/.partial") || exit 1
            [ "$actual" -eq \(byteCount) ] || exit 1
            mv "$directory/.partial" "$directory/\(remoteFilename)" || exit 1
            printf 'DELUX_ATTACHMENT_1\\n%s\\n%s\\nDELUX_END\\n' "$directory/\(remoteFilename)" '\(byteCount)' || exit 1
            trap - 0 1 2 3 13 15
            """
            return "sh -c '" + script.replacingOccurrences(of: "'", with: "'\\''") + "'"
        }

        func receipt(_ data: Data) throws -> UploadedAttachment {
            guard data.count <= 4096, let text = String(data: data, encoding: .utf8) else {
                throw AttachmentProtocolError.invalidReceipt
            }
            let lines = text.components(separatedBy: "\n")
            guard lines.count == 5, lines[0] == "DELUX_ATTACHMENT_1",
                  lines[2] == String(byteCount), lines[3] == "DELUX_END", lines[4].isEmpty else {
                throw AttachmentProtocolError.invalidReceipt
            }
            let path = lines[1]
            guard path.hasPrefix(directoryPrefix), path.hasSuffix("/" + remoteFilename),
                  !path.unicodeScalars.contains(where: { CharacterSet.controlCharacters.contains($0) }) else {
                throw AttachmentProtocolError.invalidReceipt
            }
            let suffix = path.dropFirst(directoryPrefix.count).dropLast(remoteFilename.count + 1)
            guard suffix.utf8.count == 8, suffix.utf8.allSatisfy({
                (65...90).contains($0) || (97...122).contains($0) || (48...57).contains($0)
            }) else {
                throw AttachmentProtocolError.invalidReceipt
            }
            return UploadedAttachment(remotePath: path, byteCount: byteCount, name: name)
        }
    }
}
