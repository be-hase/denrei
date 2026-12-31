# ADR-0039: One choice of notifications for all Macs

- Status: Accepted
- Date: 2026-12-31
- Amends: [ADR-0034](0034-notifications-when-work-waits-for-the-user.md)

## Context

Each Mac had its own two switches for notifications: when work waits for the user, and when it is finished. With one list for the sessions of every Mac ([ADR-0038](0038-one-list-for-every-mac.md)), which Mac a session runs on matters less, and the switches were a page deep, once for each Mac.

## Decision

- **The Settings tab has one pair of switches, for all Macs.** A Mac paired later gets the same choice.
- **What is about one Mac stays on its page**: that its Denrei is too old to notify, or which hub its notifications come through.
- **Where Macs had different choices, a switch is on if it was on for any**, so that no notification someone relies on stops without a word.
- **The protocol stays.** Each Mac is still told on its own what the device wants (`notify.set`).

## Alternatives

- **Switches for each Mac, in the settings.** More to look at, for a difference that nobody asked for.
- **Switches for each session.** The finer choice that would be of use, if one is: some work is worth an interruption and some isn't, on the same Mac. Left until it is needed.

## Consequences

- The notifications of one Mac alone can't be turned off.
- A Mac set to the local network only, whose notifications were off while another's were on, sends them through its hub once the app is updated.
