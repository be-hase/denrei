// Checks an EdDSA (Ed25519) signature of Sparkle's, of a file, against a public key, as the app
// checks an update's: the key is an app's SUPublicEDKey, so a signature made with any other key
// fails. Run by mac/scripts/publish.sh.
//
//   xcrun swift mac/scripts/check-ed-signature.swift <public key> <file> <signature>
//
// The key and the signature are base64, as in SUPublicEDKey and sparkle:edSignature.
import CryptoKit
import Foundation

func fail(_ message: String) -> Never {
    FileHandle.standardError.write(Data("error: \(message)\n".utf8))
    exit(1)
}

func decode(_ base64: String, _ what: String) -> Data {
    guard let data = Data(base64Encoded: base64.trimmingCharacters(in: .whitespacesAndNewlines)) else {
        fail("\(what) isn't base64")
    }
    return data
}

let args = Array(CommandLine.arguments.dropFirst())
guard args.count == 3 else { fail("usage: check-ed-signature.swift <public key> <file> <signature>") }
let keyData = decode(args[0], "the public key")
guard keyData.count == 32, let key = try? Curve25519.Signing.PublicKey(rawRepresentation: keyData) else {
    fail("the public key isn't an Ed25519 key (32 bytes)")
}
guard let content = FileManager.default.contents(atPath: args[1]) else { fail("cannot read \(args[1])") }
let signature = decode(args[2], "the signature")
guard signature.count == 64, key.isValidSignature(signature, for: content) else {
    fail("the signature of \(args[1]) doesn't verify with the public key \(args[0])")
}
print("\(args[1]): the signature verifies with the public key")
