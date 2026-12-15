// Prints a new GATEWAY_KEY: an Ed25519 private key in PKCS#8, base64 DER.
//   npm run --silent gen-key   (for a secrets file you write yourself; see README.md)
import { generateKeyPairSync } from "node:crypto";

const { privateKey } = generateKeyPairSync("ed25519");
process.stdout.write(privateKey.export({ format: "der", type: "pkcs8" }).toString("base64"));
