# ADR-0007: On-device speech recognition

- Status: Accepted
- Date: 2026-12-14

## Context

Voice input is useful away from the desk. The prompts mix natural language (often Japanese) with file names and identifiers. Sending audio to a cloud service would add a third party that hears the content. iOS 26 provides `SpeechAnalyzer` with `SpeechTranscriber` and `DictationTranscriber`, which run on the device and accept contextual strings.

## Decision

Use `SpeechAnalyzer` on the device. Feed it vocabulary from the session's project (file names, identifiers, branch names), which the daemon provides on request. By default, show the transcript as a draft to edit before sending. Replies can be read aloud with `AVSpeechSynthesizer`.

## Consequences

- No audio leaves the device, and no extra service is needed.
- Recognition quality for code terms depends on the vocabulary hints. To be measured ([Q10](../open-questions.md#q10-speech-recognition-of-code-terms)).
- The system keyboard's dictation stays available as an alternative.
