# ADR-0037: Stills of videos come from a small program of our own

- Status: Accepted
- Date: 2026-12-30

## Context

Users want to send a video from the phone, such as a recording of a screen that misbehaves. Instructions carry files by path ([ADR-0006](0006-attachments-as-files.md)), but the agents' tools for looking at files take images only: Claude Code's `Read` and Codex's `view_image` both refuse an MP4. An agent with a shell can take a video apart itself, but it needs a tool the Mac may not have, takes long, and doesn't always get there.

The daemon also has to know that an upload is a video, and how large and long it is.

## Decision

- The agent gets the video's file, and stills of it with their times, which it can look at.
- The stills are cut out at the Mac, by `denrei-video`: a small Swift program that calls AVFoundation, which every Mac has. Denrei for Mac bundles it next to the daemon.
- It is a process of its own, run once for each video.

## Alternatives

- **ffmpeg.** It reads more formats, but the apps send one only. It is large to bundle, carries license duties, and brings its own decoders, to be kept current against hostile files. macOS updates its own.
- **AVFoundation from Rust, through bindings.** A decoder that crashes would take the daemon and its sessions with it, and the calls are easier to write and read in Swift.
- **Stills cut out on the phone.** Both apps would need the code, and the Mac couldn't tell whether they match the video.

## Consequences

- A daemon run without the Mac app takes no videos.
- A long video has stills far apart: what happens between two isn't seen. The agent has the file for a closer look.
- Nothing tells the agent what is said in a video.
