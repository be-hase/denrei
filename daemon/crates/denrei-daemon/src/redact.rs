//! Masking of secrets in everything that leaves the daemon (docs/spec/06-security.md#masking).

use regex::Regex;
use serde_json::Value;

pub const REDACTED: &str = "[REDACTED]";

#[derive(Clone)]
pub struct Redactor {
    patterns: Vec<Regex>,
}

const BUILTIN: &[&str] = &[
    r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----",
    r"xox[abprs]-[A-Za-z0-9-]{10,}",
    r"github_pat_[A-Za-z0-9_]{20,}",
    r"gh[pousr]_[A-Za-z0-9]{20,}",
    r"sk-[A-Za-z0-9_-]{20,}",
    r"AKIA[0-9A-Z]{16}",
    r"(?i)(authorization:\s*bearer\s+)[A-Za-z0-9._~+/=-]+",
];

impl Redactor {
    pub fn new(extra: &[String]) -> anyhow::Result<Self> {
        let mut patterns = Vec::new();
        for p in BUILTIN
            .iter()
            .copied()
            .map(str::to_owned)
            .chain(extra.iter().cloned())
        {
            patterns.push(Regex::new(&p)?);
        }
        Ok(Self { patterns })
    }

    pub fn text(&self, s: &str) -> String {
        let mut out = s.to_owned();
        for re in &self.patterns {
            if re.is_match(&out) {
                out = re
                    .replace_all(&out, |caps: &regex::Captures<'_>| match caps.get(1) {
                        // Keep a captured prefix such as "Authorization: Bearer ".
                        Some(prefix) if caps.len() > 1 => format!("{}{REDACTED}", prefix.as_str()),
                        _ => REDACTED.to_owned(),
                    })
                    .into_owned();
            }
        }
        out
    }

    /// Masks every string inside a JSON value except top-level fields under the given keys
    /// that hold a string or a list of strings (ids and protocol values a custom pattern must
    /// not rewrite), and the `id` of an object under one of those keys (a reference such as
    /// `session.updated`'s `launch`). Other nested values, such as a tool's input, are always
    /// masked whatever their keys.
    pub fn value_keeping(&self, v: &mut Value, keep: &[&str]) {
        match v {
            Value::Object(map) => {
                for (k, item) in map.iter_mut() {
                    let kept = keep.contains(&k.as_str());
                    let plain = item.is_string()
                        || item
                            .as_array()
                            .is_some_and(|a| a.iter().all(Value::is_string));
                    if kept && item.is_object() {
                        self.value_keeping(item, &["id"]);
                    } else if !(plain && kept) {
                        self.value(item);
                    }
                }
            }
            _ => self.value(v),
        }
    }

    /// Masks every string inside a JSON value.
    pub fn value(&self, v: &mut Value) {
        match v {
            Value::String(s) => {
                let masked = self.text(s);
                if masked != *s {
                    *s = masked;
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|i| self.value(i)),
            Value::Object(map) => map.values_mut().for_each(|i| self.value(i)),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keeps_only_top_level_routing_fields() {
        let r = Redactor::new(&["secret-[0-9]+".to_owned()]).unwrap();
        let mut v = json!({
            "id": "secret-1",
            "input": {"id": "secret-2", "list": [{"kind": "secret-3"}]},
            "launch": {"id": "secret-4", "attach_hint": "secret-5"},
        });
        r.value_keeping(&mut v, &["id", "kind", "launch"]);
        assert_eq!(v["id"], "secret-1");
        // A reference under a kept key keeps its id.
        assert_eq!(v["launch"]["id"], "secret-4");
        assert_eq!(v["launch"]["attach_hint"], REDACTED);
        assert_eq!(v["input"]["id"], REDACTED);
        assert_eq!(v["input"]["list"][0]["kind"], REDACTED);
    }

    #[test]
    fn masks_known_shapes() {
        let r = Redactor::new(&[]).unwrap();
        assert_eq!(
            r.text("token ghp_abcdefghijklmnopqrstuvwxyz0123"),
            "token [REDACTED]"
        );
        assert_eq!(
            r.text("Authorization: Bearer abc.def"),
            "Authorization: Bearer [REDACTED]"
        );
        assert_eq!(
            r.text(
                "a\n-----BEGIN OPENSSH PRIVATE KEY-----\nxx\n-----END OPENSSH PRIVATE KEY-----\nb"
            ),
            "a\n[REDACTED]\nb"
        );
        assert_eq!(r.text("nothing here"), "nothing here");
    }

    #[test]
    fn masks_json_and_extra() {
        let r = Redactor::new(&["secret-[0-9]+".into()]).unwrap();
        let mut v = json!({"a": ["x secret-42", {"b": "AKIAABCDEFGHIJKLMNOP"}]});
        r.value(&mut v);
        assert_eq!(v, json!({"a": ["x [REDACTED]", {"b": "[REDACTED]"}]}));
    }
}
