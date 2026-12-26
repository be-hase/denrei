# ADR-0032: A device opens the pages and images that a reply names

- Status: Accepted
- Date: 2026-12-26

## Context

Agents often make an HTML page or an image on the Mac: a report, a mock-up, a chart. From a phone it can't be seen, only its name in the reply.

- Most pages aren't written with an edit tool: a script or a shell command makes them. So the tool calls don't say which files there are, but the reply does.
- A name in a reply may be of nothing, and is often only the last part of a path.
- A page needs files beside it (images, styles), and often libraries from the web.

## Decision

- **The daemon finds the files**, as it writes the reply's event, and lists them in it. The app shows a card only for a file that is there, asks nothing for it, and needs to know nothing of the Mac's directories. The event log then says what a device may read: a file an event names, and nothing else.
- **For a name alone, the paths the session's tools were called with** are looked through. The disk isn't searched.
- **A page gets what lies in its own directory**, of the types that make its look. Data and other pages are left out, as a browser at the Mac leaves out data for a page opened from a file.
- **The page runs in the system's web view**, scripts included, and may load from the web: many pages are empty without. It can't reach the app or the channel.
- **Nothing is copied or kept**, on the Mac or the device. What opens is the file as it is now.

## Alternatives

- **Any path a device asks for.** A paired device can have an agent read any file anyway, but a page's script could then ask too, and a reader of all files is more than this needs.
- **Pictures of the page, made on the Mac.** It takes a browser there, and a picture can't be scrolled, zoomed or used.
- **A web server on the Mac**, which would show sites under development too. It needs a tunnel for all of a page's requests over the channel, and lets a device reach whatever listens on the Mac.
- **No web for a page.** Nothing it holds could leave the device, but charts and styles from a library would be missing without a word.

## Consequences

- A page can send what it holds to the web, as in a browser at the Mac ([06-security](../spec/06-security.md), T25).
- What is in the files isn't masked.
- A site served at `localhost` can't be opened, and a file that no reply names has no card.
