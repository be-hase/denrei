//! Reading messages leniently, so a newer Mac doesn't break an older app: what is unknown is
//! ignored, and a field that is missing or of another type reads as absent
//! (docs/spec/05-protocol.md#application-messages).

use std::collections::{BTreeMap, HashSet};

use serde_json::{Map, Value};

use crate::text::composed;

pub type Object = Map<String, Value>;

pub trait Read {
    fn str(&self, key: &str) -> Option<&str>;
    /// A whole number, not a text of one.
    fn long(&self, key: &str) -> Option<i64>;
    fn obj(&self, key: &str) -> Option<&Object>;
    fn list(&self, key: &str) -> &[Value];
    fn on(&self, key: &str) -> bool;

    fn string(&self, key: &str) -> Option<String> {
        self.str(key).map(str::to_owned)
    }

    /// The text, or an empty one.
    fn text(&self, key: &str) -> String {
        self.str(key).unwrap_or_default().to_owned()
    }

    /// A text that isn't empty.
    fn some(&self, key: &str) -> Option<&str> {
        self.str(key).filter(|s| !s.is_empty())
    }

    fn int(&self, key: &str) -> Option<i32> {
        self.long(key).and_then(|n| n.try_into().ok())
    }

    fn objects(&self, key: &str) -> impl Iterator<Item = &Object> {
        self.list(key).iter().filter_map(Value::as_object)
    }
}

impl Read for Object {
    fn str(&self, key: &str) -> Option<&str> {
        self.get(key)?.as_str()
    }

    fn long(&self, key: &str) -> Option<i64> {
        self.get(key)?.as_i64()
    }

    fn obj(&self, key: &str) -> Option<&Object> {
        self.get(key)?.as_object()
    }

    fn list(&self, key: &str) -> &[Value] {
        self.get(key)
            .and_then(Value::as_array)
            .map_or(&[], Vec::as_slice)
    }

    fn on(&self, key: &str) -> bool {
        self.get(key).and_then(Value::as_bool) == Some(true)
    }
}

/// The keys of the object `json` with their values as they are written there, in that order: one
/// given twice comes twice.
pub fn fields(json: &str) -> Vec<(String, &str)> {
    let bytes = json.as_bytes();
    let mut fields = Vec::new();
    let mut depth = 0;
    // The last text at the top: a key, once a colon follows.
    let mut text = 0..0;
    // The key whose value it is in, and where that begins.
    let mut open: Option<(String, usize)> = None;
    let mut i = 0;
    while i < bytes.len() {
        if depth == 1
            && matches!(bytes[i], b',' | b'}')
            && let Some((key, from)) = open.take()
        {
            fields.push((key, json[from..i].trim()));
        }
        match bytes[i] {
            b'"' => {
                let from = i;
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
                text = from..i + 1;
            }
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth -= 1,
            b':' if depth == 1 => {
                open = bytes
                    .get(text.clone())
                    .and_then(|key| serde_json::from_slice(key).ok())
                    .map(|key| (key, i + 1));
            }
            _ => {}
        }
        i += 1;
    }
    fields
}

/// The values of the array `json` as they are written there.
pub fn elements(json: &str) -> Vec<&str> {
    let bytes = json.as_bytes();
    let mut elements = Vec::new();
    let (mut depth, mut from, mut i) = (0, 0, 0);
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
            }
            b'{' | b'[' => {
                depth += 1;
                if depth == 1 {
                    from = i + 1;
                }
            }
            b',' if depth == 1 => {
                elements.push(json[from..i].trim());
                from = i + 1;
            }
            b'}' | b']' => {
                depth -= 1;
                if depth == 0 {
                    let last = json[from..i].trim();
                    if !(last.is_empty() && elements.is_empty()) {
                        elements.push(last);
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    elements
}

/// `json`, which can be read, on one line and with its keys sorted. Its numbers keep their digits.
pub fn compact(json: &str) -> String {
    let json = json.trim();
    if json.starts_with('{') {
        // Of a key given twice, the last.
        let fields: BTreeMap<_, _> = fields(json).into_iter().collect();
        let fields = fields.into_iter();
        let fields = fields.map(|(key, value)| format!("{}:{}", Value::from(key), compact(value)));
        format!("{{{}}}", fields.collect::<Vec<_>>().join(","))
    } else if json.starts_with('[') {
        let elements = elements(json).into_iter().map(compact);
        format!("[{}]", elements.collect::<Vec<_>>().join(","))
    } else {
        match serde_json::from_str(json) {
            Ok(Value::String(text)) => Value::String(text).to_string(),
            _ => json.to_owned(),
        }
    }
}

/// Whether no object in `json` has two keys that read as the same, whichever way their accents are
/// written: only one of the values would show. An approval that has such isn't allowed from what is shown of it. (Numbers show as they
/// were sent, digit for digit.)
pub fn reads_back(json: &str) -> bool {
    let bytes = json.as_bytes();
    // The keys of each open object, and none for an array.
    let mut open: Vec<Option<HashSet<String>>> = Vec::new();
    let mut key = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                let from = i;
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
                if i >= bytes.len() {
                    return false;
                }
                if key {
                    let name = serde_json::from_slice::<String>(&bytes[from..=i]).ok();
                    let new = match (name, open.last_mut()) {
                        (Some(name), Some(Some(keys))) => keys.insert(composed(&name).into_owned()),
                        _ => false,
                    };
                    if !new {
                        return false;
                    }
                }
            }
            b'{' => {
                open.push(Some(HashSet::new()));
                key = true;
            }
            b'[' => {
                open.push(None);
                key = false;
            }
            b'}' | b']' => {
                if open.pop().is_none() {
                    return false;
                }
                key = false;
            }
            b',' => key = matches!(open.last(), Some(Some(_))),
            b':' => key = false,
            _ => {}
        }
        i += 1;
    }
    open.is_empty()
}

#[cfg(test)]
mod tests {
    use super::{compact, elements, fields, reads_back};

    #[test]
    fn values_as_they_were_sent() {
        let json = r#" { "a" : {"b": [1.0, "},\"x\":"], "x": 1} , "b":"\\é", "x" : 1e400 ,"n":null,"\u0063":[ ],"x":-0 } "#;
        let said = fields(json);
        let said: Vec<_> = said.iter().map(|(key, value)| (&**key, *value)).collect();
        let whole = [
            ("a", r#"{"b": [1.0, "},\"x\":"], "x": 1}"#),
            ("b", r#""\\é""#),
            ("x", "1e400"),
            ("n", "null"),
            ("c", "[ ]"),
            ("x", "-0"),
        ];
        assert_eq!(said, whole);
        assert!(fields("{}").is_empty());
        assert!(fields(r#"["a",{"b":1}]"#).is_empty());
    }

    #[test]
    fn on_one_line_as_it_was_sent() {
        assert!(elements(" [ ] ").is_empty());
        assert_eq!(
            elements(r#"[ 1 , "a,]\"" , [2, 3], {"b": [4]} ]"#),
            ["1", r#""a,]\"""#, "[2, 3]", r#"{"b": [4]}"#]
        );
        let json = r#" { "b" : [ 18446744073709551617 , 1.0, -0 , "\u00e9\/\n" , { } ] , "a" : null, "b2": [], "\u0061": true } "#;
        assert_eq!(
            compact(json),
            r#"{"a":true,"b":[18446744073709551617,1.0,-0,"é/\n",{}],"b2":[]}"#
        );
    }

    #[test]
    fn an_input_with_a_key_twice_doesnt_read_back() {
        assert!(reads_back(r#"{"a":1,"b":{"a":2},"c":[{"a":1},{"a":2}]}"#));
        assert!(reads_back(r#"{"a":"{\"a\":1,\"a\":2}"}"#));
        assert!(!reads_back(r#"{"a":1,"a":2}"#));
        assert!(!reads_back(r#"{"x":[{"a":1,"a":2}]}"#));
        // The same key, written with an escape.
        assert!(!reads_back("{\"a\":1,\"\\u0061\":2}"));
        // An accent of its own, which Swift reads as the same key.
        assert!(!reads_back("{\"\\u00e9\":1,\"e\\u0301\":2}"));
        assert!(!reads_back(r#"{"a":"#));
    }
}
