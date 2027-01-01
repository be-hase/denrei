//! The scenarios both apps play (`protocol/scenarios`), played here as an app would: it keeps what
//! [`Host::call`] says changed, and what it has then is what is expected of a session. Those that
//! ask the Mac something are left to the apps, and so is what they make of it themselves (what a
//! menu offers).

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use denrei_app::Host;
use serde_json::{Map, Value, json};

type Object = Map<String, Value>;

/// The facts of a session that are the core's, by their names in a scenario.
const FACTS: [&str; 45] = [
    "title",
    "directory",
    "status",
    "turn",
    "rc",
    "turn_runs",
    "turn_stopped",
    "tool_shown_last",
    "stoppable",
    "stops_at_mac",
    "stop_gen",
    "catching_up",
    "approval",
    "draft",
    "pending",
    "cancels",
    "unanswered",
    "reply_live",
    "last_line",
    "seq",
    "side",
    "side_offered",
    "side_unread",
    "side_clearing",
    "rows",
    "layout",
    "open_at_mac",
    "archived",
    "endable",
    "disconnectable",
    "resumable",
    "stays_at_mac",
    "end_asks",
    "end_says",
    "disconnect_says",
    "ended_says",
    "settings_blocked",
    "has_settings",
    "command_at_mac",
    "fresh",
    "palette",
    "palette_state",
    "typing",
    "suggests",
    "names",
];

#[test]
fn every_scenario_shows_what_it_has_to() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../protocol/scenarios");
    let mut played = 0;
    for file in std::fs::read_dir(dir).unwrap() {
        let path = file.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        if !name.ends_with(".json") || name.ends_with(".expected.json") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let scenario: Value = serde_json::from_str(&text).unwrap();
        let steps = scenario["steps"].as_array().unwrap();
        if steps.iter().any(|s| asks(s["do"].as_str())) {
            continue;
        }
        let expected = std::fs::read_to_string(path.with_extension("expected.json")).unwrap();
        let expected: Vec<Object> = serde_json::from_str(&expected).unwrap();
        assert_eq!(steps.len(), expected.len(), "{name}");
        let mut app = App::default();
        app.call(r#"{"now":1,"mac":{"online":true,"resumes":[],"catalogs":{}}}"#);
        let mut has = BTreeMap::new();
        for (n, (step, changed)) in steps.iter().zip(expected).enumerate() {
            app.take(step);
            for (key, change) in changed {
                expect(&mut has, key, change);
            }
            for (key, was) in &has {
                let is = match key.split_once(' ') {
                    None if key == "notices" => app.notices(),
                    Some(("launch", id)) => app.launch(id),
                    Some((session, fact)) if FACTS.contains(&fact) => app.fact(session, fact),
                    _ => continue,
                };
                let step = n + 1;
                assert_eq!(plain(is), unnamed(was), "{name}, step {step}, {key}");
            }
        }
        played += 1;
    }
    assert!(played >= 9, "{played}");
}

/// A step only an app can do, or whose answer it waits for.
fn asks(what: Option<&str>) -> bool {
    what.is_some_and(|what| {
        matches!(what, "tell" | "launch" | "tasks" | "disconnect")
            || ["load_", "form_", "compose_", "side_send", "task_"]
                .iter()
                .any(|asks| what.starts_with(asks))
    })
}

/// Of a list, only what follows the part that stayed is said.
fn expect(has: &mut BTreeMap<String, Value>, key: String, change: Value) {
    let now = match (change.get("keep"), has.get(&key)) {
        (Some(keep), Some(Value::Array(was))) => {
            let mut list = was[..keep.as_u64().unwrap() as usize].to_vec();
            list.extend_from_slice(change["then"].as_array().unwrap());
            Value::Array(list)
        }
        _ => change,
    };
    has.insert(key, now);
}

/// What is expected, but for the names of ids no step names, and what a row's tool is about, which
/// is up to the app.
fn unnamed(expected: &Value) -> Value {
    match expected {
        Value::Array(list) => list.iter().map(unnamed).collect(),
        Value::Object(o) => o
            .iter()
            .filter(|(key, value)| *key != "about" && !value.is_null())
            .map(|(key, value)| (key.clone(), unnamed(value)))
            .collect(),
        Value::String(text) => {
            let mut said = text.clone();
            while let Some(start) = said.find("{{").filter(|i| {
                let name = &said[i + 2..];
                name.starts_with(|c: char| c.is_ascii_digit())
            }) {
                let end = start + said[start..].find("}}").unwrap() + 2;
                said.replace_range(start..end, "made");
            }
            said.into()
        }
        other => other.clone(),
    }
}

/// Numbers as one kind, so that 1.0 is 1, and ids without a name and nulls as [`unnamed`] has them.
fn plain(value: Value) -> Value {
    match value {
        Value::Array(list) => list.into_iter().map(plain).collect(),
        Value::Object(o) => o
            .into_iter()
            .filter(|(_, v)| !v.is_null())
            .map(|(k, v)| (k, plain(v)))
            .collect(),
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() && f.fract() == 0.0 && f.abs() < 9e18 => (f as i64).into(),
            _ => Value::Number(n),
        },
        Value::String(text) => made(&text).unwrap_or(text).into(),
        other => other,
    }
}

/// The text without the ids made here that no step names, if it has any.
fn made(text: &str) -> Option<String> {
    let mut said = text.to_owned();
    while let Some(at) = (0..said.len()).find(|&at| said.get(at..at + 36).is_some_and(is_id)) {
        said.replace_range(at..at + 36, "made");
    }
    (said != text).then_some(said)
}

fn is_id(text: &str) -> bool {
    let dashes = [8, 13, 18, 23];
    text.char_indices().all(|(i, c)| {
        if dashes.contains(&i) {
            c == '-'
        } else {
            c.is_ascii_hexdigit()
        }
    })
}

fn now() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    since.as_millis() as i64
}

#[derive(Default)]
struct Shown {
    fields: Object,
    rows: Vec<Object>,
    layout: Vec<Value>,
}

/// The least of an app.
#[derive(Default)]
struct App {
    host: Host,
    sessions: BTreeMap<String, Shown>,
    launches: Object,
    /// Of the launches: `notices` and so on.
    fields: Object,
    /// The ids made here, by their names in the scenario.
    names: BTreeMap<String, String>,
    sent: BTreeMap<String, Value>,
}

impl App {
    fn call(&mut self, call: &str) -> Value {
        let answer = self.host.call(call).unwrap();
        let mut answer: Value = serde_json::from_slice(&answer).unwrap();
        if let Some(change) = answer["launches"].as_object() {
            for (what, shown) in [("launches", &mut self.launches), ("set", &mut self.fields)] {
                let changed = change.get(what).and_then(Value::as_object);
                shown.extend(changed.cloned().unwrap_or_default());
            }
        }
        for change in answer["changes"].as_array().unwrap() {
            let session = change["s"].as_str().unwrap().to_owned();
            let shown = self.sessions.entry(session).or_default();
            if let Some(set) = change["set"].as_object() {
                shown.fields.extend(set.clone());
            }
            for change in change["rows"].as_array().into_iter().flatten() {
                shown.change(change.as_object().unwrap());
            }
            for splice in change["layout"].as_array().into_iter().flatten() {
                let [at, gone] = ["at", "gone"].map(|key| splice[key].as_u64().unwrap() as usize);
                let then = splice["then"].as_array().unwrap().iter().cloned();
                shown.layout.splice(at..at + gone, then);
            }
        }
        answer["answer"].take()
    }

    fn act(&mut self, s: &Value, what: &str, with: Value) -> Value {
        self.call(&json!({"now": now(), "s": s, "do": {what: with}}).to_string())
    }

    fn act_on_launches(&mut self, what: &str, with: Value) -> Value {
        self.call(&json!({"now": now(), "launches": {what: with}}).to_string())
    }

    fn name(&mut self, step: &Value, id: &Value) {
        let (name, id) = (step["as"].as_str().unwrap(), id.as_str().unwrap());
        self.names.insert(name.to_owned(), id.to_owned());
    }

    fn take(&mut self, step: &Value) {
        let mut step = step.to_string();
        for (name, id) in &self.names {
            step = step.replace(&format!("{{{{{name}}}}}"), id);
        }
        let step = step.replace("\"{{now}}\"", &now().to_string());
        let step: Value = serde_json::from_str(&step).unwrap();
        if let Some(message) = step.get("mac") {
            let json = message
                .as_str()
                .map_or_else(|| message.to_string(), str::to_owned);
            // One that can't be read is passed over.
            if serde_json::from_str::<Object>(&json).is_ok() {
                self.call(&format!(r#"{{"now":{},"message":{json}}}"#, now()));
            }
            return;
        }
        let s = &step["s"];
        let text = &step["text"];
        let on = step["on"] == true;
        let id = || json!({"id": step["id"]});
        let sent = step["as"].as_str().and_then(|name| self.sent.get(name));
        match step["do"].as_str().unwrap() {
            "write" => self.act(s, "write", json!({"text": text})),
            "send" => {
                let command = step.get("command").map(
                    |name| json!({"name": name, "args": step["args"].as_str().unwrap_or_default()}),
                );
                let attachments = step.get("attachments").cloned().unwrap_or(json!([]));
                let instruction =
                    json!({"text": text, "attachments": attachments, "command": command});
                let attempt = self.act(s, "attempt", instruction.clone());
                self.name(&step, &attempt["command_id"]);
                let name = step["as"].as_str().unwrap().to_owned();
                self.sent.insert(
                    name,
                    json!({"s": s, "text": text, "id": attempt["command_id"]}),
                );
                let mut handed = instruction;
                handed["id"] = attempt["command_id"].clone();
                handed["draft"] = step.get("draft").unwrap_or(text).clone();
                self.act(s, "handed_over", handed)
            }
            "answered" => {
                let sent = sent.unwrap().clone();
                self.act(&sent["s"], "settled", json!({"id": sent["id"]}))
            }
            "refused" => {
                let sent = sent.unwrap().clone();
                self.act(&sent["s"], "settled", json!({"id": sent["id"]}));
                self.act(&sent["s"], "refused", json!({"id": sent["id"]}))
            }
            "lost" => {
                let sent = sent.unwrap().clone();
                let draft = step["draft"].as_str().unwrap_or_default();
                let lost = json!({"id": sent["id"], "draft": draft});
                self.act(&sent["s"], "unanswered", lost)
            }
            "cancel" => self.act(s, "cancel_began", id()),
            "cancel_answered" => self.act(s, "cancel_answered", id()),
            "send_again" => {
                let rows = &self.sessions[s.as_str().unwrap()].rows;
                let row = rows
                    .iter()
                    .rfind(|r| r.get("command_id") == Some(&step["id"]))
                    .unwrap();
                let text = row["user"]["text"].clone();
                let failure = &row["failure"];
                if failure["images"] != 0 || failure["partial"] == true {
                    return;
                }
                self.act(s, "resending", json!({"id": step["id"], "text": text}))
            }
            "conversation_title" => self.act(s, "listed", json!({"title": text})),
            "command" => {
                let args = step["args"].as_str().unwrap_or_default();
                let id = self.act(s, "sending", json!({"name": step["name"], "args": args}));
                self.name(&step, &id);
                id
            }
            "command_runs" => self.act(
                s,
                "running_notice",
                json!({"name": step["name"], "id": step["id"]}),
            ),
            "command_taken" => self.act(s, "command_taken", id()),
            "command_failed" => self.act(
                s,
                "command_failed",
                json!({"id": step["id"], "refused": on}),
            ),
            "settings_answered" => {
                let code = step["detail"]["code"].as_str();
                let said = [
                    "claude_settings_taken",
                    "claude_settings_later",
                    "next_turn",
                ];
                if text.is_null() || code.is_some_and(|code| said.contains(&code)) {
                    return;
                }
                let known = known(&step["detail"]);
                let text = known.filter(|t| !t.is_null()).unwrap_or(text.clone());
                self.act(
                    s,
                    "notice",
                    json!({"text": english(&text), "level": "info"}),
                )
            }
            "opens" => self.act(s, "opens", json!({"ids": step["ids"]})),
            "side_shown" => self.act(s, "side_shown", json!({"on": on})),
            "side_unread" => self.act(s, "side_unread", json!({})),
            "side_ask" => {
                let asked = self.act(s, "side_begin", json!({"question": text}));
                self.name(&step, &asked["id"]);
                let name = format!("{}.side", step["as"].as_str().unwrap());
                let side = asked["side"].as_str().unwrap();
                if !self.names.values().any(|id| id == side) {
                    self.names.insert(name, side.to_owned());
                }
                asked
            }
            "side_failed" => self.act(
                s,
                "side_failed",
                json!({"id": step["id"], "why": step["why"]}),
            ),
            "side_remove" => self.act(s, "side_remove", id()),
            "side_clear" => self.act(s, "side_clear", json!({})),
            "side_cleared" => self.act(s, "side_forget", json!({"side": step["side"]})),
            "side_not_cleared" => self.act(s, "side_not_cleared", json!({"side": step["side"]})),
            // The app's own.
            "side_write" | "side_add" => Value::Null,
            "commands" if on => self.act(s, "commands_unsupported", json!({})),
            "commands" => self.act(s, "commands_listed", json!({"data": step["data"]})),
            "commands_failed" => self.act(s, "commands_failed", json!({"why": step["why"]})),
            "launch_taken" => {
                let mut taken = step.clone();
                taken["resent"] = on.into();
                self.act_on_launches("accepted", taken)
            }
            "failure_seen" => {
                self.act_on_launches("saw_failure", json!({"launch": step["launch"]}))
            }
            "dismiss" => self.act_on_launches("dismiss", json!({"notice": step["notice"]})),
            step => panic!("unknown step {step}"),
        };
    }

    /// The Mac's notices with no session: null for none.
    fn notices(&self) -> Value {
        let list = self.fields["notices"].as_array().unwrap();
        if list.is_empty() {
            return Value::Null;
        }
        let told = list.iter().map(|n| {
            given(json!({
                "id": n["id"], "level": n["level"], "text": english(&n["text"]), "launch": n["launch"],
            }))
        });
        told.collect()
    }

    fn launch(&self, id: &str) -> Value {
        let launch = self.launches.get(id).cloned().unwrap_or_default();
        if launch.is_null() {
            return launch;
        }
        let is_in = |field: &str| {
            let ids = self.fields[field].as_array().unwrap();
            Value::from(ids.iter().any(|one| one == id))
        };
        let known = known(&launch["detail"]);
        let why = known.filter(|t| !t.is_null()).map(|t| english(&t).into());
        given(json!({
            "agent": launch["agent"], "path": launch["path"], "worktree": launch["worktree"],
            "device": launch["device"].as_str().filter(|d| !d.is_empty()), "state": launch["state"],
            "session": launch["session"], "why": why.unwrap_or(launch["reason"].clone()),
            "hint": launch["attach_hint"], "failure_unseen": is_in("unseen"),
            "stop_failed": is_in("stop_failures"),
        }))
    }

    /// A fact of a session as a scenario says it: null for what is off, empty or absent.
    fn fact(&mut self, session: &str, fact: &str) -> Value {
        let sent = match fact {
            "names" => self.act(&session.into(), "instruction", json!({})),
            _ => Value::Null,
        };
        let Some(shown) = self.sessions.get(session) else {
            return Value::Null;
        };
        let field = |name: &str| shown.fields.get(name).cloned().unwrap_or_default();
        let objects = |name: &str| field(name).as_array().cloned().unwrap_or_default();
        let may = field("may");
        let says = |text: &Value| -> Value {
            match text {
                Value::Null => Value::Null,
                Value::Array(lines) => {
                    let lines: Vec<_> = lines.iter().map(english).collect();
                    lines.join("\n").into()
                }
                text => english(text).into(),
            }
        };
        let value = match fact {
            "open_at_mac" | "archived" | "stays_at_mac" | "end_asks" => may[fact].clone(),
            "endable" => may["end"].clone(),
            "disconnectable" => may["disconnect"].clone(),
            "resumable" => may["resume"].clone(),
            "has_settings" => may["settings"].clone(),
            "command_at_mac" => may["command"].clone(),
            "end_says" if may["end"] == false => Value::Null,
            "disconnect_says" if may["disconnect"] == false => Value::Null,
            "settings_blocked" if may["settings"] == false => Value::Null,
            "end_says" | "disconnect_says" | "ended_says" | "settings_blocked" => says(&may[fact]),
            "fresh" => {
                let worktree = may["fresh"]["worktree"] == true;
                let path = may["fresh"]["path"].as_str().unwrap();
                // Said even when it is empty.
                return format!("{path}{}", if worktree { " worktree" } else { "" }).into();
            }
            "title" => {
                let title = field("title");
                let text = title["text"].as_str().unwrap();
                let cut = title["long"] == true && text.chars().count() > 80;
                if cut {
                    format!("{}…", text.chars().take(80).collect::<String>()).into()
                } else {
                    text.into()
                }
            }
            "rc" => field("summary")[fact].clone(),
            // Said also when the Mac says nothing.
            "status" | "turn" => {
                return field("summary")[fact].as_str().unwrap_or_default().into();
            }
            "palette" => {
                let name = |c: &Value| {
                    let words = [&c["name"], &c["run"]].map(|word| word.as_str().unwrap());
                    Value::from(words.join(" "))
                };
                objects("commands").iter().map(name).collect()
            }
            "palette_state" => match &field("commands_state") {
                Value::String(state) if state == "not_loaded" => Value::Null,
                Value::String(state) => state.as_str().into(),
                state => format!("failed: {}", state["failed"].as_str().unwrap()).into(),
            },
            // The palette is open, also with nothing typed after the `/`.
            "typing" => return field("typed")["query"].clone(),
            "suggests" => {
                let commands = objects("commands");
                let row = |title: &Value, at: &Value| {
                    let c = &commands[usize::try_from(at.as_u64().unwrap()).unwrap()];
                    let tag = match &c["tag"] {
                        Value::Null => String::new(),
                        tag => format!(" [{}]", english(tag)),
                    };
                    let (written, about) = (c["written"].as_str().unwrap(), english(&c["about"]));
                    Value::from(format!("{}: {written}{tag} {about}", english(title)))
                };
                let typed = field("typed");
                let sections = typed["sections"].as_array().cloned().unwrap_or_default();
                let sections = sections.iter();
                sections
                    .flat_map(|section| {
                        let listed = section[1].as_array().unwrap().iter();
                        listed.map(|at| row(&section[0], at)).collect::<Vec<_>>()
                    })
                    .collect()
            }
            "names" => {
                let typed = field("typed");
                let Some(at) = typed["command"].as_u64() else {
                    return Value::Null;
                };
                let c = &objects("commands")[usize::try_from(at).unwrap()];
                let args = typed["args"].as_str().filter(|args| !args.is_empty());
                given(json!({
                    "command": c["name"], "args": args, "app": c["app"], "waits": c["waits"], "now": c["now"],
                    "hint": says(&typed["hint"]), "sends": (c["run"] == "agent").then_some(&sent["text"]),
                }))
            }
            "stop_gen" if field("stoppable") != true => Value::Null,
            "approval" => {
                let a = field("approval");
                if a.is_null() {
                    return a;
                }
                let input = if a["exact"] == true {
                    as_sent(&a["input"])
                } else {
                    Value::Null
                };
                given(json!({
                    "n": a["n"], "tool": a["tool"], "summary": a["summary"], "input": input,
                    "command": a["command"], "cwd": a["cwd"], "unseen": a["unseen"], "options": a["options"], "digest": a["digest"],
                    "displayable": a["displayable"], "rules_partial": a["session_rules_partial"],
                    "rules_say": given_list(&a["session_rules"]), "rules_known": a["session_rules_known"],
                    "diff": a["diff"], "session_exact": a["session_exact"],
                    "diff_partial": a["diff_partial"], "exact": a["exact"],
                    "answerable": field("catching_up") != true,
                }))
            }
            "pending" => objects("pending")
                .iter()
                .map(|p| {
                    given(json!({
                        "id": p["command_id"], "text": p["text"], "images": count(&p["images"]),
                        "delivery": delivery(&p["delivery"]), "command": command(&p["command"]),
                        "failures": count(&p["failures"]), "partial": p["partial"],
                        "queued": p["delivery"].get("queued").is_some(),
                        "cancelling": objects("cancelling").contains(&p["command_id"]),
                    }))
                })
                .collect(),
            "unanswered" => objects("unanswered")
                .iter()
                .map(|a| a["command_id"].clone())
                .collect(),
            "reply_live" => field("latest_reply").get(0).cloned().unwrap_or_default(),
            "seq" => field("last_seq").as_i64().unwrap_or(0).into(),
            "side" => objects("side").iter().map(exchange).collect(),
            "rows" => shown.rows.iter().map(row).collect(),
            "layout" => shown.laid_out(),
            _ => field(fact),
        };
        let mut said = value.to_string();
        for (name, id) in self.names.iter().filter(|(_, id)| made(id).is_some()) {
            said = said.replace(id, &format!("{{{{{name}}}}}"));
        }
        let value: Value = serde_json::from_str(&said).unwrap();
        // Off or empty.
        let nothing = value == false || value == "" || value.as_array().is_some_and(Vec::is_empty);
        if nothing { Value::Null } else { value }
    }
}

impl Shown {
    fn laid_out(&self) -> Value {
        let mut ids = self.rows.iter().map(|row| row["id"].as_str().unwrap());
        let taken = |entry: &Value| match entry {
            Value::String(_) => 1,
            entry => entry["notice"]
                .as_u64()
                .or(entry["tools"].as_u64())
                .unwrap(),
        };
        let entries = self.layout.iter().map(|entry| {
            let fold = &entry["fold"];
            let holds = fold["holds"].as_array();
            let rows = holds.map_or_else(|| taken(entry), |holds| holds.iter().map(taken).sum());
            let ids: Vec<_> = ids.by_ref().take(rows as usize).collect();
            let said = if holds.is_some() {
                format!(
                    "fold {}: {}, {} tools, {} files +{} -{}, {} failed, {} denied",
                    fold["id"].as_str().unwrap(),
                    ids.join(","),
                    fold["tools"],
                    fold["files"],
                    fold["added"],
                    fold["removed"],
                    fold["failed"],
                    fold["denied"]
                )
            } else if entry["notice"].is_u64() {
                format!("notice {} x{rows}", ids[0])
            } else if entry["tools"].is_u64() {
                format!("tools {}", ids.join(","))
            } else {
                format!("row {}", ids[0])
            };
            Value::from(said)
        });
        entries.collect()
    }

    fn change(&mut self, change: &Object) {
        let (what, value) = change.iter().next().unwrap();
        let at = || value[0].as_u64().unwrap() as usize;
        let with = || value[1].as_object().unwrap().clone();
        match what.as_str() {
            "add" => self.rows.push(value.as_object().unwrap().clone()),
            "set" => self.rows[at()] = with(),
            "tool" => {
                let tool = self.rows[at()]["tool"].as_object_mut().unwrap();
                // All of its end is new: what was left out is no longer so.
                for key in ["ok", "untold", "denied", "excerpt", "image"] {
                    tool.remove(key);
                }
                tool.extend(with());
            }
            "fate" => {
                let row = &mut self.rows[at()];
                row.remove("delivery");
                row.remove("failure");
                row.extend(with());
            }
            "remove" => {
                self.rows.remove(value.as_u64().unwrap() as usize);
            }
            "drop" => {
                self.rows.drain(..value.as_u64().unwrap() as usize);
            }
            what => panic!("unknown change {what}"),
        }
    }
}

/// What the core passes on as it was sent.
fn as_sent(value: &Value) -> Value {
    value
        .as_str()
        .map_or(Value::Null, |json| serde_json::from_str(json).unwrap())
}

/// Whatever an input has in it: keys that serde_json has a meaning for with some of its features, and
/// numbers it can't hold.
#[test]
fn an_input_is_shown_as_it_was_sent() {
    let mut host = Host::default();
    let mut told = |message: &str| -> Value {
        let call = format!(r#"{{"now":1,"message":{message}}}"#);
        serde_json::from_slice(&host.call(&call).unwrap()).unwrap()
    };
    told(r#"{"t":"welcome","host":{},"sessions":[{"id":"a","agent":"claude"}]}"#);
    told(r#"{"t":"caught_up"}"#);
    let inputs = [
        r#"{"$serde_json::private::RawValue":1}"#,
        r#"{"$serde_json::private::RawValue":"[1]"}"#,
        r#"{"$serde_json::private::Number":"1"}"#,
        r#"{"x":[1e400, 9007199254740993.0]}"#,
    ];
    for (n, input) in inputs.iter().enumerate() {
        let event = |seq: usize, kind: &str, rest: &str| {
            format!(r#"{{"t":"event","s":"a","seq":{seq},"at":1,"kind":"{kind}","n":{n},{rest}}}"#)
        };
        let rest = format!(r#""tool":"Bash","input":0,"input": {input} "#);
        let said = told(&event(2 * n + 1, "approval.requested", &rest));
        assert_eq!(said["changes"][0]["set"]["approval"]["input"], *input);
        told(&event(
            2 * n + 2,
            "approval.resolved",
            r#""decision":"deny""#,
        ));
    }
}

/// What a text of the Mac's says, by its detail.
fn known(detail: &Value) -> Option<Value> {
    let said = denrei_app::ask(json!({"text": detail}).to_string().as_bytes()).ok()?;
    Some(serde_json::from_slice(&said).unwrap())
}

/// Without what is absent or off.
/// The texts in English; null for none.
fn given_list(texts: &Value) -> Value {
    let texts: Vec<_> = texts.as_array().unwrap().iter().map(english).collect();
    if texts.is_empty() {
        return Value::Null;
    }
    texts.into()
}

fn given(value: Value) -> Value {
    let Value::Object(mut o) = value else {
        return value;
    };
    o.retain(|_, v| !v.is_null() && *v != false);
    Value::Object(o)
}

fn count(n: &Value) -> Value {
    if *n == 0 { Value::Null } else { n.clone() }
}

/// As the string catalogs have it.
fn english(text: &Value) -> String {
    let Some(key) = text["key"].as_str() else {
        return match text {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
    };
    let mut said = String::new();
    let mut rest = key;
    let mut with = text["with"].as_array().into_iter().flatten();
    while let Some(at) = rest.find('%') {
        said += &rest[..at];
        rest = &rest[at..];
        let after = rest.strip_prefix("%@").or(rest.strip_prefix("%lld"));
        rest = after.expect("a hole");
        said += &english(with.next().expect("what fills it"));
    }
    assert!(with.next().is_none(), "{text}");
    said + rest
}

fn delivery(d: &Value) -> Value {
    if let Some(position) = d.get("queued") {
        return match position.as_i64() {
            Some(n) => format!("Queued (position {n})").into(),
            None => "Queued".into(),
        };
    }
    match d.as_str() {
        None => return Value::Null,
        Some("sending") => "Sending…",
        Some("sent") => "Sent to Codex",
        Some("delivered") => "Delivered",
        Some("unconfirmed") => "May not have arrived",
        Some("not_delivered") => "Not delivered",
        Some(other) => panic!("unknown delivery {other}"),
    }
    .into()
}

fn command(c: &Value) -> Value {
    let Some(name) = c["name"].as_str() else {
        return Value::Null;
    };
    match c["args"].as_str().unwrap() {
        "" => name.into(),
        args => format!("{name} {args}").into(),
    }
}

fn exchange(e: &Value) -> Value {
    let state = &e["state"];
    let (state, text) = match state.as_object().and_then(|o| o.iter().next()) {
        Some((state, text)) => (state.as_str(), text.clone()),
        None => (state.as_str().unwrap(), Value::Null),
    };
    let text = if text.is_null() {
        text
    } else {
        english(&text).into()
    };
    given(
        json!({"id": e["id"], "side": e["side"], "question": e["question"], "state": state, "text": text}),
    )
}

fn ids(images: &Value) -> Value {
    match images.as_array() {
        Some(list) if !list.is_empty() => list.iter().map(|i| i["id"].clone()).collect(),
        _ => Value::Null,
    }
}

/// The diff, or what stands for one the Mac can't show.
fn diff(tool: &Value) -> Value {
    let known = known(&tool["diff_detail"]);
    match known {
        Some(text) if !text.is_null() => english(&text).into(),
        _ => tool["diff"].clone(),
    }
}

fn row(row: &Object) -> Value {
    let get = |key: &str| row.get(key).cloned().unwrap_or_default();
    let mut said = if let Some(user) = row.get("user") {
        let failure = row.get("failure").map(|f| {
            let why = Some(&f["reason"]).filter(|r| !r.is_null()).map(english);
            given(json!({
                "why": why, "count": f["count"], "images": count(&f["images"]), "partial": f["partial"],
                "resendable": f["images"] == 0 && f["partial"] == false,
            }))
        });
        json!({
            "user": user["text"], "device": user["device"], "attachments": ids(&user["attachments"]),
            "command": command(&get("command")), "delivery": delivery(&get("delivery")), "failure": failure,
        })
    } else if let Some(reply) = row.get("assistant") {
        let files = reply.get("files").map(|f| {
            let mut list = vec![f["seq"].clone()];
            for file in f["files"].as_array().unwrap() {
                let page = matches!(file["mime"].as_str(), Some("text/html" | "image/svg+xml"));
                let kind = if page { "page" } else { "image" };
                let bytes = file["bytes"].as_i64().unwrap_or(0);
                list.push(format!("{} {kind} {bytes}", file["path"].as_str().unwrap()).into());
            }
            list
        });
        json!({"assistant": reply["markdown"], "final": reply["final"], "files": files})
    } else if let Some(tool) = row.get("tool") {
        let state = match (&tool["denied"], &tool["untold"], &tool["ok"]) {
            (Value::Bool(true), _, _) => "denied",
            (_, Value::Bool(true), _) => "untold",
            (_, _, Value::Null) => "running",
            (_, _, Value::Bool(true)) => "ok",
            _ => "failed",
        };
        json!({
            "tool": english(&tool["name"]), "input": as_sent(&tool["input"]),
            "diff": diff(tool), "state": state, "excerpt": tool["excerpt"], "image": tool["image"]["id"],
        })
    } else if let Some(notice) = row.get("notice") {
        let card = notice.get("next").map(|next| {
            given(json!({
                "title": english(&next["title"]), "next": english(&next["next"]), "hint": next["hint"],
            }))
        });
        json!({"notice": english(&notice["text"]), "level": notice["level"], "card": card})
    } else {
        let output = &row["output"];
        json!({
            "output": output["name"], "text": output["text"], "title": output["title"],
            "format": output["format"],
        })
    };
    let at = row["at"].as_i64().unwrap();
    let recent = (now() - at).abs() < 600_000;
    said["at"] = if recent { "now".into() } else { at.into() };
    said["id"] = get("id");
    given(said)
}
