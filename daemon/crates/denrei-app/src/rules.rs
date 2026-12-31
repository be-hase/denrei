//! What Allow for this session grants: the rules Claude Code suggests with an approval
//! (docs/spec/05-protocol.md#application-messages), each said in a line.

use serde_json::Value;

use crate::json::{Object, Read, compact, elements};
use crate::text::{Text, say, tr};

/// What masking puts in place of a secret (docs/spec/06-security.md#masking).
const MASKED: &str = "[REDACTED]";

/// The rules in `json`, a line for each thing one does, and whether every one is read exactly: a
/// rule that isn't is shown as it was sent, and must not be granted.
pub(crate) fn read(json: Option<&str>) -> (Vec<Text>, bool) {
    let json = json.unwrap_or("null").trim();
    if json == "null" {
        return (Vec::new(), true);
    }
    if !json.starts_with('[') {
        return (vec![Text::Plain(compact(json))], false);
    }
    let mut known = true;
    let mut lines = Vec::new();
    for rule in elements(json) {
        let read = serde_json::from_str(rule);
        if let Some(mut does) = read.as_ref().ok().and_then(does) {
            lines.append(&mut does);
            continue;
        }
        known = false;
        // One that can't be read has a number too large, or too much in one another.
        let said = read.map_or_else(|_| rule.to_owned(), |_| compact(rule));
        lines.push(Text::Plain(said));
    }
    (lines, known)
}

/// What one does; none unless that is known exactly.
fn does(suggestion: &Value) -> Option<Vec<Text>> {
    let o = suggestion.as_object().filter(|_| !masked(suggestion))?;
    let each = |list: Vec<String>, key| list.into_iter().map(|s| say(key, [s.into()])).collect();
    Some(match o.str("type")? {
        "addRules" => {
            let rules = rules(o)?;
            match o.str("behavior")? {
                "allow" => rules.into_iter().map(Text::Plain).collect(),
                "deny" => each(rules, "Deny: %@"),
                "ask" => each(rules, "Ask: %@"),
                _ => return None,
            }
        }
        "replaceRules" => {
            let (rules, behavior) = (rules(o)?, behavior(o)?);
            vec![if rules.is_empty() {
                say("Removes every %@ rule", [behavior.into()])
            } else {
                let rules = rules.join(", ");
                say(
                    "Replaces every %@ rule with: %@",
                    [behavior.into(), rules.into()],
                )
            }]
        }
        "removeRules" => {
            let (rules, behavior) = (rules(o)?, behavior(o)?);
            let removes = |rule: String| {
                let holes = [behavior.clone().into(), rule.into()];
                say("Removes the %@ rule %@", holes)
            };
            rules.into_iter().map(removes).collect()
        }
        "addDirectories" => each(directories(o)?, "Access to %@"),
        "removeDirectories" => each(directories(o)?, "Removes the added directory %@"),
        "setMode" => {
            const MODES: [&str; 5] = [
                "default",
                "acceptEdits",
                "plan",
                "bypassPermissions",
                "dontAsk",
            ];
            // By Claude Code's name of it, as it is there.
            let mode = o.str("mode").filter(|mode| MODES.contains(mode))?;
            vec![say("Mode: %@", [mode.into()])]
        }
        _ => return None,
    })
}

fn masked(value: &Value) -> bool {
    match value {
        Value::String(s) => s.contains(MASKED),
        Value::Array(list) => list.iter().any(masked),
        Value::Object(o) => o.iter().any(|(key, v)| key.contains(MASKED) || masked(v)),
        _ => false,
    }
}

/// What a rule does, as it reads in a sentence.
fn behavior(o: &Object) -> Option<Text> {
    Some(match o.str("behavior")? {
        "allow" => tr("allow"),
        "deny" => tr("deny"),
        "ask" => tr("ask"),
        _ => return None,
    })
}

/// `Tool(content)` for each; none if any isn't one.
fn rules(o: &Object) -> Option<Vec<String>> {
    let list = o.get("rules")?.as_array()?;
    let rule = |rule: &Value| {
        let rule = rule.as_object()?;
        let tool = rule.some("toolName")?;
        Some(match rule.get("ruleContent") {
            None => tool.to_owned(),
            Some(content) => format!("{tool}({})", content.as_str()?),
        })
    };
    list.iter().map(rule).collect()
}

fn directories(o: &Object) -> Option<Vec<String>> {
    let list = o.get("directories")?.as_array()?;
    list.iter().map(|d| d.as_str().map(str::to_owned)).collect()
}

#[cfg(test)]
mod tests {
    use super::read;

    #[test]
    fn what_isnt_known_is_said_as_it_was_sent() {
        let json = r#"[{"type":"setMode","mode":"plan"},{"type":"later","n":18446744073709551617},{"b":1e400}]"#;
        let (lines, known) = read(Some(json));
        let lines: Vec<_> = lines.iter().map(ToString::to_string).collect();
        let whole = [
            "Mode: plan",
            r#"{"n":18446744073709551617,"type":"later"}"#,
            r#"{"b":1e400}"#,
        ];
        assert_eq!(lines, whole);
        assert!(!known);
    }
}
