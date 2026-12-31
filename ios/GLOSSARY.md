# Japanese terms

The apps are in English (the source) and Japanese. These are the words their Japanese uses, so that the same thing has the same name everywhere. The translations are in the `.xcstrings` catalogs of each target (`Localizable.xcstrings`, and `InfoPlist.xcstrings` for the apps' Info.plist texts), of DenreiKit and of DenreiControl; the Android app takes those of the iOS app, with `android/strings/Android.xcstrings` over them. `LocalizationTests` in DenreiKit checks that one English text has one Japanese text across all of them ([07-ios-app](../docs/spec/07-ios-app.md#accessibility-and-localization)).

| English | Japanese | Notes |
| --- | --- | --- |
| Session | セッション | |
| Turn | ターン | |
| Approval | 承認 | The request to approve: 承認リクエスト |
| Allow | 許可 | |
| Deny | 拒否 | |
| Allow for this session | このセッションで許可 | |
| Host | Mac | The app never says "host" |
| Pair, pairing | ペアリング | Button: ペアリング |
| Forget (a Mac), revoke (a device) | 登録解除 | Forget on the iPhone, Revoke on the Mac |
| Remove (an image) | 削除 | |
| Discard | 破棄 | |
| Add to Queue | キューに追加 | A button. Queued: キューで待機中 |
| Delivered (an instruction) | 配信済み | The agent got it. Not delivered: 配信されませんでした; refused again: 配信されませんでした · 2回 |
| Send Again | もう一度送信 | |
| Why (a refusal's reason) | 理由 | |
| Thinking (an agent) | 考え中 | While its turn runs with no tool running |
| Stop, interrupt (a turn) | 停止 | |
| End (a session) | 終了 | Its agent stops, and the conversation stays (会話は残り、いつでも再開できます). The state Ended: 終了済み. Ending several: End Sessions, セッションを終了 |
| Resume (a conversation) | 再開 | The Resume sheet and button: 再開. New session's choice of Conversation: 会話; its first row New Conversation: 新しい会話 |
| Open on Mac (a session) | Macで開く | Shows the command that opens its conversation in a terminal at the Mac. What older Macs say of letting go of a conversation: 手放す |
| Open at the Mac (a conversation) | Macで使用中 | Open in a terminal at the Mac, so instructions wait for it to be closed there. One that may be running: 使用中 (In use) |
| Waiting at the Mac (a conversation) | Macで確認待ち | Its turn there waits for an answer: an approval, or a question |
| Archived, Unarchive (a Codex conversation) | アーカイブされています、アーカイブを解除 | Put away in the ChatGPT app or with `codex archive` |
| Working at the Mac (a conversation) | Macで作業中 | A turn of it runs there |
| Continue Here (a conversation open at the Mac) | ここで続ける | Closes it in the terminal there. While it works: Stop and Continue Here 停止してここで続ける, When It's Done 終わったら続ける |
| Continue in a Copy, Make a Copy (a Codex conversation another app has open) | チャットを分岐 | The ChatGPT app's own word for it. Goes on in a copy (分岐先); the original (元の会話) stays there. Open in the ChatGPT App: ChatGPTアプリで開いています, Working in it: ChatGPTアプリで作業中, Open in Another Codex: 別のCodexで開いています. Open (to read it here): 開く |
| The Claude app (at the Mac) | Claudeアプリ | The Claude desktop app. What works in it: 応答しています, 作業 |
| Launch | 起動 | Starting a session's agent. A session the app started, where it matters: アプリから起動 (not デバイスから起動) |
| Start (a session) | 開始 | In the timeline: デバイスからセッションを開始しました |
| Disconnect (a session) | 接続解除 | Only for a session attached at a Mac with Denrei 0.1.4 or older, whose agent keeps running there. Any other is ended (終了) |
| Connect (to a Mac) | 接続 | The app does it by itself. Connected 接続済み, Not Connected 未接続, Try Again 再試行. Not 接続解除, which is for a session |
| Remote control | リモートコントロール | Not in the app's own texts: a session is started, resumed or ended. Only in what older Macs say |
| Instruction | 指示 | What the user sends to an agent |
| Prompt | 指示 | The first instruction of a launched session |
| Command (a slash command) | コマンド | Its name stays as typed: `/compact`. Its arguments: 引数 |
| Side chat | サイドチャット | Questions beside the conversation (会話とは別に), which it never sees: the menu item, the sheet, and what `/btw` opens. New Side Chat: 新しいサイドチャット; Ask Again: もう一度質問; Quote in Conversation: 会話に引用. The conversation itself, in the sheet: 元の会話 |
| Skill | スキル | A command the agent can also use by itself; Codex names one with `$` |
| Built-in (a command) | 組み込み | One of the agent's own, such as `/model` |
| Export (a conversation) | 書き出す | `/export`, which shares it as Markdown |
| Plan mode | プランモード | The Plan permission mode (Claude Code's and Codex's), which `/plan` switches to |
| Compact (a conversation) | 圧縮 | Compacting: 圧縮中 |
| Reply | 返信 | What an agent writes: 返答 |
| Notification | 通知 | What the system shows for a Mac. The section of the settings, and of a Mac's page: 通知 |
| Work waits for you | 対応が必要なとき | The switch, and the group of notifications: 承認待ち, 質問, エラー, 指示が配信されなかった. Something needs you in Denrei: Denreiで対応が必要です |
| Work is finished | 作業が終わったとき | The switch. The notification: 作業が終わりました |
| Subagent | サブエージェント | |
| Scheduled (a prompt, for later) | 予定 | What `/loop` and the agent's scheduling tools leave: 予定1件 |
| Background task | バックグラウンドタスク | What an agent runs beside its turn, a command or a subagent, and the screen of them: Background Tasks. Finished: 終了したタスク; Stopped: 停止済み; Stop All: すべて停止 |
| Started at the Mac (a background task) | Macで開始 | One that may have been: Macで開始された可能性あり |
| Cancel (a schedule) | キャンセル | 予定をキャンセル |
| Dictation | 音声入力 | |
| Directory | ディレクトリ | Not フォルダ, but in the Mac's file dialogs, which say フォルダ |
| Model (of a device) | 機種 | |
| Model (of an agent) | モデル | The picker: AI Model, AIモデル |
| Effort | エフォート | Its levels stay in English in Japanese too, as the agents say them: None, Minimal, Low, Medium, High, Extra High, Max, Ultra, Persistent; a level the app has no name for stays as the Mac gave it. The model's own default: Medium（モデルのデフォルト） |
| Permission mode | 権限モード | Claude Code's modes: Ask 手動, Accept Edits 編集を承認, Plan プラン, Auto 自動, Don't Ask 確認しない. Codex's: Ask for Approval 承認を確認, Auto-review おまかせ承認, Plan プラン; Auto-review's reviewer: Codexのレビュアー. The composer's sheet: Choose Mode, モードを選択 |
| Default (a setting) | デフォルト | |
| This device | このデバイス | The iPhone or iPad the app runs on |
| Daemon | デーモン | |
| Worktree | ワークツリー | |
| Needs You | 対応待ち | Waiting for an approval or an answer |
| Idle | 待機中 | |
| Running | 実行中 | What runs besides a turn: バックグラウンドで2件実行中, · ほかに2件 |
| Tools (a turn's, folded) | ツール | ツール5件 · 編集1ファイル · 1件失敗 · 1件拒否 |
| Add (the composer's +) | 追加 | |
| Copy Path, Copy Command | パスをコピー、コマンドをコピー | |
| Full Screen | 全画面 | Wrap Lines: 行を折り返す |
| Details | 詳細 | |
| A count of times | N回 | In parentheses after a notice: （3回） |
| Local network | ローカルネットワーク | |
| Internet path | インターネット経由 | In a sentence: インターネット経由で |
| Gateway | ゲートウェイ | |
| Relay (the gateway's) | 中継 | |
| Hub | ハブ | A Mac that connects devices to the other Macs on its network. Through a hub: <hub>経由 |
| Personal Hotspot | インターネット共有 | Apple's name for it |
| Sessions, Macs, Settings (the tabs) | セッション、Mac、設定 | |
| Group By: Status, Project (the list of sessions) | 区切り: ステータス、プロジェクト | A project is the directory the agents work in |
| Acknowledgements | 謝辞 | The licenses of the code the apps are built from |

- Sentences end in です or ます. Buttons, titles and states are nouns.
- No space between Japanese and Latin words or digits, and no space before 。 or ？.
- "Claude Code", "Claude", "Codex", "Mac", "iPhone", "Face ID", "Dynamic Island", "Denrei", and what is typed (`denrei pair`, `/compact`) stay as they are.
- Text from an agent, paths, commands and code are shown as they came. Two exceptions: a tool row's summary shows a file's path relative to the session's directory, and the session's header shows the home directory as `~` ([07-ios-app](../docs/spec/07-ios-app.md#session)). What goes to the log, error codes and the protocol stay English.
- An error has two texts: `description` for the log, in English, and `userText` for the screen.
