# Scenarios

What a Mac says and what the user does, step by step, and what an app has to show after each step. The iPhone's app and Android's play the same ones in their tests (`ScenarioTests.swift`, `ScenarioTest.kt`), without a connection: the messages go in as they would come from the channel, and what is read is what the screens are made of (names, the list, the timeline's rows and how they fold, deliveries, the approval, the composer, the side chat, launches, background tasks, what a session's menu offers and says), and what goes out to the Mac.

The Rust core that the Android app is on, `denrei-app`, plays those that ask the Mac nothing in tests of its own (`daemon/crates/denrei-app/tests/scenarios.rs`), and reads what it is to show itself.

`<name>.json` has the steps, and `<name>.expected.json` what the iPhone's app shows: one line for each step, with what changed.

## Steps

A step with `mac` is a message of the Mac's ([05-protocol](../../docs/spec/05-protocol.md#application-messages)). Given as text rather than as an object, it goes to the app exactly as it is written, which matters for numbers and for keys given twice.

A step with `do` is something the user, or the app for them, does in session `s`:

| `do` | What |
| --- | --- |
| `write` | The composer has `text` |
| `send` | An instruction is handed to the channel: `text`, with `attachments`, and `command` and `args` for a slash command, of which `draft` was written |
| `answered`, `refused`, `lost` | What became of the one sent `as` a name: the Mac took it, refused it, or the connection was lost before it answered (`draft` is what the composer had) |
| `cancel`, `cancel_answered` | Cancel was tapped for the queued instruction `id`, and the Mac answered |
| `send_again` | Send Again on the row of `id` |
| `command`, `command_runs`, `command_taken`, `command_failed` | A command the Mac runs: sent `as` a name, its row shown, taken, or failed (with `on`, refused) |
| `commands`, `commands_failed`, `settings_answered`, `conversation_title` | Answers of the Mac to what the app asked (`commands` with `on`: it is too old to list them) |
| `side_…` | The side chat: its sheet shown (`on`) or not, a question asked `as` a name, and so on |
| `settings_open`, `settings_pick`, `settings_close` | The model and effort of `s`: opened, `model`, `effort` or `mode` picked, and closed |
| `opens` | What is open in the timeline of `s`: `ids` of tool calls and folds |
| `launch_taken`, `failure_seen`, `dismiss` | The Mac took a launch (`on`: one sent again), its failure was seen, a notice dismissed |

Some steps ask the Mac something, as the app does. What came of it is `answer` and the name in `as`: what the app has then, `done`, or what the user is told when it `failed`.

| `do` | What |
| --- | --- |
| `tell` | What a tap in session `s` sends: the command `op`, with what it takes. A refusal reads as for any command, or as for the launch command in `for`: `candidates`, `start`, `resume`, `settings` or `end` |
| `load_commands`, `load_models`, `load_defaults`, `launch` | The slash commands of `s`, what `agent` takes, what it runs with in `path` when nothing is chosen, and a launch in `path` |
| `side_send`, `side_stop`, `side_end` | A question in the side chat, given up, and the side chat ended |
| `tasks`, `task_output`, `task_log` | The background tasks of `s`, what task `id` wrote, and a subagent's log (`part`: `earlier` for what comes before, `latest` for all of the last page; else what came since) |
| `tasks_stop`, `task_cancel` | Those in `ids` stopped (without it, what Stop All ends), and schedule `id` cancelled |
| `disconnect` | The connection is lost, with the answers still to come; a `welcome` begins the next |

New Session is filled in with these. Its list loads as it opens, and whenever that is to be another, without a step. While it asks what becomes of the conversation at the Mac, a tap on something else in it cancels that first, as the question covers the form. What the app does by itself (`form_connected`, `form_settled`, `form_history`) leaves it open.

| `do` | What |
| --- | --- |
| `form_open`, `form_close` | It opens, and closes (with `locked`, by the lock) |
| `form_agent`, `form_search`, `form_pick`, `form_worktree` | The agent, what is searched for, the directory at `path`, and Worktree |
| `form_more`, `form_reload`, `form_connected` | More of the list, Try Again, and the connection is there again |
| `form_history`, `form_conversation` | The directory's past conversations (`on`: more of them), and the one picked |
| `form_write`, `form_image`, `form_settings` | The prompt, images uploaded before (`ids`), and the model, effort and mode |
| `form_launch`, `form_take_over` | Launch, and what becomes of the conversation at the Mac (`interrupt`, or once it is done) |
| `form_change`, `form_as_it_was` | The unanswered request is changed, or sent as it was |
| `form_settled`, `form_read` | A late answer is shown, and what the alert says was read |
| `launch_change` | Change the Request, on the failed launch `launch` |

The Resume sheet has these. It and New Session are never open at once: a step that would open the other does nothing. What has the conversation at the Mac is looked up at `resume_look` only, and after a failure.

| `do` | What |
| --- | --- |
| `resume_open`, `resume_close` | It opens for session `s`, and closes |
| `resume_settings` | The `model`, `effort` or `mode` picked |
| `resume_look` | What has the conversation at the Mac is looked up |
| `resume_start` | Resume, or Open |
| `resume_take_over`, `resume_not_taken` | What becomes of the conversation at the Mac (`interrupt`, or once it is done), or nothing chosen |
| `resume_read` | What the alert says was read |

The composer of the session on screen has these, beside `write`. There is one at a time, and what is done in it without one does nothing.

| `do` | What |
| --- | --- |
| `compose_open`, `compose_close` | The screen of session `s` opens, in place of the last one, and closes |
| `compose_send` | Send, or Add to Queue |
| `compose_again` | Send Again on the row of `id` |
| `compose_image` | Images uploaded before (`ids`) are in it |
| `compose_listen`, `compose_said` | Dictation begins, and ends with `text`: with `send`, to be sent by itself, which needs the app in `front` |

The slash commands it has the app run are listed in `performed`.

What goes out is listed in `sent`, and the Mac's answer is a `mac` step, `{"t": "result", "id": "{{q1}}", …}`: `q1` is the first command sent, `q2` the second, and so on, and `{{q1.command}}` its `command_id`. `{{unanswered}}` is the last one sent that no step answered so.

An id the app makes gets the name in `as`, and is written `{{name}}` in later steps and in what is expected; one without a name gets a number. `"{{now}}"` is the time of the test, and a time within ten minutes of it reads as `now`.

## What is expected

Each entry has only what changed since the one before. A key is a fact of the Mac's (`list.running`), or of a session's (`claude:a title`); null means that it is gone. `ends` is what End Sessions lists, by what End sends for each: how the titles are sorted is up to the phone. Of a list, `keep` says how many of its first entries stayed, and `then` has the rest. What is off, empty or absent isn't said. Nor is the input of an approval that the app couldn't read exactly: it can't be allowed there, and what is left of it is up to the parser.

What the iPhone's app does is what is expected, so `scripts/scenarios.py record` writes these files. Run it after a scenario was added or changed, or after a change of what the apps do on purpose, and read the diff before it is committed: each line of it is something a user sees differently.

`scripts/scenarios.py compare` plays random scenarios in both apps, and with `--log` also what this Mac's Denrei has stored, which stays on the Mac. With `--against <checkout>` it plays them in the iPhone's app here and in the one of another checkout: what a change that isn't meant to show anything new is checked with.

## What they don't cover

How it looks on the screen (`scripts/screens.py` draws that, from the same scenarios), images being uploaded, how a connection is made, and voice. Closed by the lock, New Session keeps its list and the directory picked on Android, while the iPhone's has them picked again: no scenario goes there.
