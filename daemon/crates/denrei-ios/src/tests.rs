//! The C ABI: the header, ids and lifetimes, who owns what, and calls from several threads.

use std::collections::HashMap;
use std::mem::{offset_of, size_of};

use serde_json::{Value, json};

use super::*;

const HEADER: &str = include_str!("../include/denrei_app.h");

fn taken(code: i32, answer: DenreiAppAnswer) -> Result<Value, i32> {
    if code != DENREI_APP_OK {
        assert!(answer.bytes.is_null() && answer.len == 0);
        return Err(code);
    }
    // SAFETY: an answer is valid until it is given back, which is once, here.
    let said = unsafe {
        let said = serde_json::from_slice(std::slice::from_raw_parts(answer.bytes, answer.len));
        denrei_app_free(answer);
        said
    };
    Ok(said.unwrap())
}

fn tell(host: u64, call: &[u8]) -> Result<Value, i32> {
    let mut answer = DenreiAppAnswer::NONE;
    // SAFETY: both are valid during the call.
    let code = unsafe { denrei_app_tell(host, call.as_ptr(), call.len(), &mut answer) };
    taken(code, answer)
}

fn ask(question: &[u8]) -> Result<Value, i32> {
    let mut answer = DenreiAppAnswer::NONE;
    // SAFETY: both are valid during the call.
    let code = unsafe { denrei_app_ask(question.as_ptr(), question.len(), &mut answer) };
    taken(code, answer)
}

fn welcome(session: &str) -> Vec<u8> {
    let session = json!({"id": session, "agent": "claude", "cwd": "/src/shop", "surface": "launched",
        "rc": true, "status": "active", "turn": "idle", "queue": 0});
    json!({"now": 1, "message": {"t": "welcome", "host": {"name": "Desk"}, "sessions": [session]}})
        .to_string()
        .into_bytes()
}

fn write(session: &str, text: &str) -> Vec<u8> {
    json!({"now": 1, "s": session, "do": {"write": {"text": text}}})
        .to_string()
        .into_bytes()
}

#[test]
fn header_matches_the_abi() {
    let mut defined = HashMap::new();
    for line in HEADER.lines() {
        let mut words = line.split_whitespace();
        if words.next() == Some("#define")
            && let (Some(name), Some(value)) = (words.next(), words.next())
        {
            defined.insert(name, value.parse::<i32>().expect(name));
        }
    }
    let expected = HashMap::from([
        ("DENREI_APP_OK", DENREI_APP_OK),
        ("DENREI_APP_CLOSED", DENREI_APP_CLOSED),
        ("DENREI_APP_INVALID", DENREI_APP_INVALID),
        ("DENREI_APP_PANICKED", DENREI_APP_PANICKED),
    ]);
    assert_eq!(defined, expected);

    // Every prototype, as text, next to the Rust signature it must match.
    type Tell = unsafe extern "C" fn(u64, *const u8, usize, *mut DenreiAppAnswer) -> i32;
    type Ask = unsafe extern "C" fn(*const u8, usize, *mut DenreiAppAnswer) -> i32;
    let _: extern "C" fn() -> u64 = denrei_app_open;
    let _: Tell = denrei_app_tell;
    let _: Ask = denrei_app_ask;
    let _: unsafe extern "C" fn(DenreiAppAnswer) = denrei_app_free;
    let _: extern "C" fn(u64) = denrei_app_close;
    let declared: Vec<&str> = HEADER
        .lines()
        .filter(|l| l.contains(" denrei_app_") && l.ends_with(");"))
        .collect();
    let prototypes = [
        "uint64_t denrei_app_open(void);",
        "int32_t denrei_app_tell(uint64_t host, const uint8_t *call, size_t len, denrei_app_answer *answer);",
        "int32_t denrei_app_ask(const uint8_t *question, size_t len, denrei_app_answer *answer);",
        "void denrei_app_free(denrei_app_answer answer);",
        "void denrei_app_close(uint64_t host);",
    ];
    assert_eq!(declared, prototypes);

    let body = HEADER
        .split("typedef struct denrei_app_answer {")
        .nth(1)
        .and_then(|s| s.split('}').next())
        .unwrap();
    assert_eq!(
        body.split_whitespace().collect::<Vec<_>>().join(" "),
        "uint8_t *bytes; size_t len;"
    );
    assert_eq!(
        [
            offset_of!(DenreiAppAnswer, bytes),
            offset_of!(DenreiAppAnswer, len),
            size_of::<DenreiAppAnswer>(),
        ],
        [0, 8, 16]
    );
}

#[test]
fn a_host_through_the_abi() {
    let (one, other) = (denrei_app_open(), denrei_app_open());
    assert!(one != 0 && other != 0 && one != other);
    let said = tell(one, &welcome("claude:a")).unwrap();
    assert_eq!(said["changes"][0]["s"], "claude:a");
    let said = tell(one, &write("claude:a", "日本語")).unwrap();
    assert_eq!(said["changes"][0]["set"]["draft"], "日本語");
    // Each has its own.
    let said = tell(other, &write("claude:a", "a")).unwrap();
    assert_eq!(said["changes"], json!([]));
    denrei_app_close(one);
    denrei_app_close(other);
}

#[test]
fn ids_after_close() {
    let host = denrei_app_open();
    denrei_app_close(host);
    denrei_app_close(host);
    denrei_app_close(0);
    assert_eq!(tell(host, &welcome("claude:a")), Err(DENREI_APP_CLOSED));
    assert_eq!(tell(0, &welcome("claude:a")), Err(DENREI_APP_CLOSED));
    let next = denrei_app_open();
    assert!(next > host);
    denrei_app_close(next);
}

#[test]
fn what_cannot_be_read() {
    let host = denrei_app_open();
    tell(host, &welcome("claude:a")).unwrap();
    for call in [&b""[..], b"{", b"\xff", b"[]", b"{\"now\":\"1\"}"] {
        assert_eq!(tell(host, call), Err(DENREI_APP_INVALID));
        assert_eq!(ask(call), Err(DENREI_APP_INVALID));
    }
    let mut answer = DenreiAppAnswer::NONE;
    // SAFETY: a null pointer is refused before it is read or written.
    unsafe {
        let null = std::ptr::null();
        assert_eq!(
            denrei_app_tell(host, null, 3, &mut answer),
            DENREI_APP_INVALID
        );
        assert_eq!(denrei_app_ask(null, 0, &mut answer), DENREI_APP_INVALID);
        let call = write("claude:a", "a");
        let nowhere = std::ptr::null_mut();
        assert_eq!(
            denrei_app_tell(host, call.as_ptr(), call.len(), nowhere),
            DENREI_APP_INVALID
        );
        denrei_app_free(DenreiAppAnswer::NONE);
    }
    // Nothing changed with any of them.
    let said = tell(host, &write("claude:a", "a")).unwrap();
    assert_eq!(said["changes"][0]["set"]["draft"], "a");
    denrei_app_close(host);
}

#[test]
fn a_question_about_no_mac() {
    let said = ask(br#"{"text":{"code":"unknown_session"}}"#).unwrap();
    assert_eq!(said, json!({"key": "unknown session"}));
    assert_eq!(ask(br#"{"text":{"code":"later"}}"#), Ok(Value::Null));
}

#[test]
fn a_panic_stays_here() {
    let mut answer = DenreiAppAnswer {
        bytes: std::ptr::dangling_mut(),
        len: 7,
    };
    let asked = b"{}";
    // SAFETY: both are valid during the call.
    let code = unsafe {
        answered(asked.as_ptr(), asked.len(), &mut answer, |_| {
            panic!("on purpose")
        })
    };
    assert_eq!(taken(code, answer), Err(DENREI_APP_PANICKED));

    // A host whose lock a panic left can still be used.
    let host = denrei_app_open();
    tell(host, &welcome("claude:a")).unwrap();
    let its = hosts()[&host].clone();
    let panicked = std::thread::spawn(move || {
        let _held = its.lock().unwrap();
        panic!("on purpose");
    });
    assert!(panicked.join().is_err());
    let said = tell(host, &write("claude:a", "a")).unwrap();
    assert_eq!(said["changes"][0]["set"]["draft"], "a");
    denrei_app_close(host);
}

/// Calls about one host go one after the other, those about others beside them, and one that races
/// `denrei_app_close` is either answered or told that the host is gone.
#[test]
fn calls_from_several_threads() {
    let host = denrei_app_open();
    tell(host, &welcome("claude:a")).unwrap();
    std::thread::scope(|threads| {
        for n in 0..4 {
            threads.spawn(move || {
                for i in 0..200 {
                    let text = format!("{n} {i}");
                    let said = tell(host, &write("claude:a", &text)).unwrap();
                    assert_eq!(said["changes"][0]["set"]["draft"], *text);
                }
            });
        }
    });
    for _ in 0..50 {
        let host = denrei_app_open();
        tell(host, &welcome("claude:a")).unwrap();
        std::thread::scope(|threads| {
            for n in 0..3 {
                threads.spawn(move || {
                    let mut over = false;
                    for i in 0..20 {
                        match tell(host, &write("claude:a", &format!("{n} {i}"))) {
                            Ok(_) => assert!(!over),
                            Err(code) => {
                                assert_eq!(code, DENREI_APP_CLOSED);
                                over = true;
                            }
                        }
                    }
                });
            }
            threads.spawn(move || denrei_app_close(host));
        });
        assert_eq!(tell(host, b"{}"), Err(DENREI_APP_CLOSED));
    }
    denrei_app_close(host);
}
