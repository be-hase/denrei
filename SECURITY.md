# Security policy

## Reporting a vulnerability

Please don't report security vulnerabilities in public issues. Report them privately through GitHub's private vulnerability reporting:

**[Report a vulnerability](https://github.com/be-hase/denrei/security/advisories/new)**

Include:

- What is affected: the iOS app, denrei for Mac, the daemon, the plugins, the push gateway or the protocol.
- The version or commit.
- The steps to reproduce it.
- What an attacker could do with it.

We'll answer there, and coordinate a fix with you before details are published. The same private form is fine for a privacy concern you'd rather not raise in a public issue.

Don't include real secrets, keys or session content in a report; describe them, or use made-up ones.

## Supported versions

denrei is in pre-release, with no official builds yet. Fixes go into the `main` branch, and later into the latest release.

## Design

The keys, pairing, encryption and threat model are described in [docs/spec/06-security.md](docs/spec/06-security.md).
