// Writes secrets.<mode>.json, the gateway's secrets for `cf deploy --secrets-file`:
//   npm run secrets -- <sandbox|production> --p8 <AuthKey_XXXXXXXXXX.p8> --key-id <id> --team-id <id>
// GATEWAY_KEY is made once and kept: an existing file's key is reused, because replacing it
// makes every binding the gateway signed invalid. The file is ignored by git; keep it safe.
import { generateKeyPairSync } from "node:crypto";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { parseArgs } from "node:util";

const { values, positionals } = parseArgs({
  allowPositionals: true,
  options: { p8: { type: "string" }, "key-id": { type: "string" }, "team-id": { type: "string" } },
});
const [mode] = positionals;
if ((mode !== "sandbox" && mode !== "production") || !values.p8 || !values["key-id"] || !values["team-id"]) {
  console.error("usage: npm run secrets -- <sandbox|production> --p8 <file> --key-id <id> --team-id <id>");
  process.exit(2);
}
const path = `secrets.${mode}.json`;
const previous = existsSync(path) ? JSON.parse(readFileSync(path, "utf8")) : {};
const gatewayKey =
  previous.GATEWAY_KEY ??
  generateKeyPairSync("ed25519").privateKey.export({ format: "der", type: "pkcs8" }).toString("base64");
const secrets = {
  APNS_KEY_P8: readFileSync(values.p8, "utf8"),
  APNS_KEY_ID: values["key-id"],
  APNS_TEAM_ID: values["team-id"],
  GATEWAY_KEY: gatewayKey,
};
writeFileSync(path, `${JSON.stringify(secrets, null, 2)}\n`, { mode: 0o600 });
console.error(`wrote ${path}${previous.GATEWAY_KEY ? " (kept its GATEWAY_KEY)" : ""}`);
