//! The settings a device chooses for a launched session (docs/spec/02-agent-adapters.md#settings):
//! model, effort and permission mode. They end up on the agent's
//! command line, so each value is checked against a fixed list (a model against a narrow
//! set of characters) and passed as its own argument after its flag.

use denrei_proto::{Agent, LaunchSettings, Text};

/// The longest model name taken.
pub const MAX_MODEL: usize = 64;

/// `claude --effort`.
pub const CLAUDE_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
/// Codex's `model_reasoning_effort`, besides the levels its catalog has for the model
/// (`models::Catalog::efforts`).
pub const CODEX_EFFORTS: &[&str] = &[
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];
/// `claude --permission-mode`, without the one denrei refuses.
pub const CLAUDE_MODES: &[&str] = &["manual", "acceptEdits", "plan", "auto", "dontAsk"];
/// The mode that runs tools without asking: taken only with `attach.allow_unsafe_modes`.
pub const UNSAFE_MODE: &str = "bypassPermissions";
/// Codex's permission modes, in Claude Code's names: `manual` asks the device for each
/// approval, `auto` has Codex's own reviewer decide (`--approve-for-me`), `plan` is Codex's
/// plan mode, asking the device as `manual` does. Full access is never one.
pub const CODEX_MODES: &[&str] = &["manual", "plan", "auto"];

/// The permission modes `agent` takes, in the order to offer them (`launch.models`): the
/// order of Claude Code's and Codex's own apps, approvals asked first.
pub fn modes(agent: Agent) -> &'static [&'static str] {
    match agent {
        Agent::Claude => CLAUDE_MODES,
        Agent::Codex => CODEX_MODES,
    }
}

/// Whether `m` can be a model name: 1 to 64 letters, digits and `.-_:[]`, not starting
/// with `-` (so it can never read as a flag).
pub fn valid_model(m: &str) -> bool {
    !m.is_empty()
        && m.len() <= MAX_MODEL
        && !m.starts_with('-')
        && m.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_:[]".contains(&b))
}

/// The settings named by a command, as given.
pub fn of(
    model: &Option<String>,
    effort: &Option<String>,
    mode: &Option<String>,
) -> LaunchSettings {
    LaunchSettings {
        model: model.clone(),
        effort: effort.clone(),
        mode: mode.clone(),
    }
}

/// Checks `s` for `agent`. `allow_unsafe`: `attach.allow_unsafe_modes`. `catalog`: the
/// effort levels Codex's catalog has for the model chosen (`models::Catalog::efforts`),
/// taken besides the fixed list as long as they are ones `models::valid_effort` takes.
pub fn check(
    agent: Agent,
    s: &LaunchSettings,
    allow_unsafe: bool,
    catalog: &[String],
) -> Result<(), Text> {
    if let Some(m) = &s.model
        && !valid_model(m)
    {
        return Err(Text::bad_model());
    }
    if let Some(e) = &s.effort {
        let taken = match agent {
            Agent::Claude => CLAUDE_EFFORTS.contains(&e.as_str()),
            Agent::Codex => {
                CODEX_EFFORTS.contains(&e.as_str())
                    || (super::models::valid_effort(e) && catalog.iter().any(|c| c == e))
            }
        };
        if !taken {
            return Err(Text::bad_effort());
        }
    }
    match (&s.mode, agent) {
        (None, _) => Ok(()),
        (Some(m), Agent::Codex) if CODEX_MODES.contains(&m.as_str()) => Ok(()),
        (Some(_), Agent::Codex) => Err(Text::bad_mode()),
        (Some(m), Agent::Claude) if m == UNSAFE_MODE => {
            if allow_unsafe {
                Ok(())
            } else {
                Err(Text::unsafe_mode_refused())
            }
        }
        (Some(m), Agent::Claude) if CLAUDE_MODES.contains(&m.as_str()) => Ok(()),
        (Some(_), Agent::Claude) => Err(Text::bad_mode()),
    }
}

/// The flags of checked settings, for `claude --bg` (a launch or a resume).
pub fn claude_args(s: &LaunchSettings) -> Vec<String> {
    let mut v = Vec::new();
    if let Some(m) = &s.model {
        v.extend(["--model".to_owned(), m.clone()]);
    }
    if let Some(e) = &s.effort {
        v.extend(["--effort".to_owned(), e.clone()]);
    }
    if let Some(p) = &s.mode {
        v.extend(["--permission-mode".to_owned(), p.clone()]);
    }
    v
}

/// The flags of a checked permission mode for `codex exec` (a launch): `auto` is
/// `--approve-for-me` (on-request approvals that Codex's reviewer decides, in the
/// `workspace-write` sandbox, which it can't be combined with `-s`); `manual` and `plan`
/// ask for approval, of the user (here the device). Plan mode itself is set on the thread
/// by the first wake (`codex::apply_mode`): `exec` has no flag for it.
pub fn codex_mode_args(s: &LaunchSettings) -> Vec<String> {
    match s.mode.as_deref() {
        Some("auto") => vec!["--approve-for-me".to_owned()],
        Some("manual" | "plan") => [
            "-c",
            "approval_policy=\"on-request\"",
            "-c",
            "approvals_reviewer=\"user\"",
        ]
        .map(str::to_owned)
        .to_vec(),
        _ => Vec::new(),
    }
}

/// The settings a launch's agent runs with at its start: those chosen, but for Codex
/// `manual` in place of `plan`, which no flag of `codex exec` sets.
pub fn launched_with(agent: Agent, chosen: &LaunchSettings) -> LaunchSettings {
    let mut s = chosen.clone();
    if agent == Agent::Codex && s.mode.as_deref() == Some("plan") {
        s.mode = Some("manual".into());
    }
    s
}

/// Whether `codex exec` gets `-s workspace-write`, given the `sandbox_mode` of Codex's
/// `config.toml` (`Some("")`: set, but not to a string). Never with `--approve-for-me`,
/// which sets that sandbox itself. A mode the device chose keeps a sandbox: the flag goes
/// unless the config already sets one (`read-only`, `workspace-write`). With no mode, only
/// a config that sets none gets it, so the session doesn't end up read-only.
pub fn codex_sandbox_flag(s: &LaunchSettings, configured: Option<&str>) -> bool {
    match s.mode.as_deref() {
        Some("auto") => false,
        Some(_) => !matches!(configured, Some("read-only" | "workspace-write")),
        None => configured.is_none(),
    }
}

/// The flags of checked settings, for `codex exec` and `codex exec resume`. The effort is
/// one of a fixed list or of the catalog, of characters that need no escaping, written as
/// a TOML string. (`exec resume --remote` takes no other override: the permission mode
/// goes to the thread another way, `codex::apply_mode`.)
pub fn codex_args(s: &LaunchSettings) -> Vec<String> {
    let mut v = Vec::new();
    if let Some(m) = &s.model {
        v.extend(["-m".to_owned(), m.clone()]);
    }
    if let Some(e) = &s.effort {
        v.extend(["-c".to_owned(), format!("model_reasoning_effort=\"{e}\"")]);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(model: Option<&str>, effort: Option<&str>, mode: Option<&str>) -> LaunchSettings {
        LaunchSettings {
            model: model.map(str::to_owned),
            effort: effort.map(str::to_owned),
            mode: mode.map(str::to_owned),
        }
    }

    #[test]
    fn models() {
        for ok in [
            "opus",
            "fable",
            "claude-opus-4-5-20251101",
            "claude-sonnet-4-5[1m]",
            "us.anthropic.claude-opus-4-1-20250805-v1:0",
            "gpt-5.2_codex",
            &"a".repeat(MAX_MODEL),
        ] {
            assert!(valid_model(ok), "{ok}");
        }
        for bad in [
            "",
            "-x",
            "--dangerously-skip-permissions",
            "--model=opus",
            "opus sonnet",
            "opus\n--dangerously-skip-permissions",
            "opus\t",
            "op\"us",
            "op'us",
            "opus;rm",
            "$(id)",
            "a/b",
            "ópus",
            "opus\0",
            &"a".repeat(MAX_MODEL + 1),
            &"a".repeat(100_000),
        ] {
            assert!(!valid_model(bad), "{bad:?}");
            assert_eq!(
                check(Agent::Claude, &s(Some(bad), None, None), true, &[]),
                Err(Text::bad_model())
            );
            assert_eq!(
                check(Agent::Codex, &s(Some(bad), None, None), true, &[]),
                Err(Text::bad_model())
            );
        }
    }

    #[test]
    fn efforts_and_modes() {
        assert_eq!(
            check(Agent::Claude, &LaunchSettings::default(), false, &[]),
            Ok(())
        );
        for e in CLAUDE_EFFORTS {
            assert_eq!(
                check(Agent::Claude, &s(None, Some(e), None), false, &[]),
                Ok(())
            );
        }
        for e in CODEX_EFFORTS {
            assert_eq!(
                check(Agent::Codex, &s(None, Some(e), None), false, &[]),
                Ok(())
            );
        }
        for bad in [
            "",
            "HIGH",
            "minimal",
            "--effort",
            "high ",
            "high\nmax",
            "-x",
        ] {
            assert_eq!(
                check(Agent::Claude, &s(None, Some(bad), None), false, &[]),
                Err(Text::bad_effort()),
                "{bad:?}"
            );
        }
        assert_eq!(
            check(Agent::Codex, &s(None, Some("high\""), None), false, &[]),
            Err(Text::bad_effort())
        );
        for m in CLAUDE_MODES {
            assert_eq!(
                check(Agent::Claude, &s(None, None, Some(m)), false, &[]),
                Ok(())
            );
        }
        for bad in [
            "",
            "default",
            "acceptedits",
            "--dangerously-skip-permissions",
            "plan ",
        ] {
            assert_eq!(
                check(Agent::Claude, &s(None, None, Some(bad)), false, &[]),
                Err(Text::bad_mode()),
                "{bad:?}"
            );
        }
        // bypassPermissions only where unsafe modes are allowed, and never for Codex, which
        // takes its own three.
        let bypass = s(None, None, Some(UNSAFE_MODE));
        assert_eq!(
            check(Agent::Claude, &bypass, false, &[]),
            Err(Text::unsafe_mode_refused())
        );
        assert_eq!(check(Agent::Claude, &bypass, true, &[]), Ok(()));
        for m in CODEX_MODES {
            assert_eq!(
                check(Agent::Codex, &s(None, None, Some(m)), false, &[]),
                Ok(())
            );
        }
        for bad in [
            UNSAFE_MODE,
            "acceptEdits",
            "dontAsk",
            "danger-full-access",
            "never",
            "",
        ] {
            assert_eq!(
                check(Agent::Codex, &s(None, None, Some(bad)), true, &[]),
                Err(Text::bad_mode()),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn catalog_levels() {
        let catalog: Vec<String> = ["low", "persistent", "BAD", "-x", "a\"b", "p q"]
            .iter()
            .map(|e| e.to_string())
            .collect();
        // A Codex level of the catalog is taken; the fixed list still is.
        for ok in ["persistent", "low", "minimal", "ultra"] {
            assert_eq!(
                check(
                    Agent::Codex,
                    &s(Some("gpt-x"), Some(ok), None),
                    false,
                    &catalog
                ),
                Ok(()),
                "{ok}"
            );
        }
        // Not in either, or in the catalog but not of the characters taken.
        for bad in ["sustained", "BAD", "-x", "a\"b", "p q", ""] {
            assert_eq!(
                check(Agent::Codex, &s(None, Some(bad), None), false, &catalog),
                Err(Text::bad_effort()),
                "{bad:?}"
            );
        }
        assert_eq!(
            check(Agent::Codex, &s(None, Some("persistent"), None), false, &[]),
            Err(Text::bad_effort())
        );
        // Claude Code takes its fixed list only.
        assert_eq!(
            check(
                Agent::Claude,
                &s(None, Some("persistent"), None),
                false,
                &catalog
            ),
            Err(Text::bad_effort())
        );
        assert_eq!(
            codex_args(&s(Some("gpt-x"), Some("persistent"), None)),
            ["-m", "gpt-x", "-c", "model_reasoning_effort=\"persistent\""]
        );
    }

    #[test]
    fn arguments() {
        assert!(claude_args(&LaunchSettings::default()).is_empty());
        assert!(codex_args(&LaunchSettings::default()).is_empty());
        assert_eq!(
            claude_args(&s(Some("opus"), Some("high"), Some("plan"))),
            [
                "--model",
                "opus",
                "--effort",
                "high",
                "--permission-mode",
                "plan"
            ]
        );
        assert_eq!(
            claude_args(&s(None, Some("max"), None)),
            ["--effort", "max"]
        );
        assert_eq!(
            codex_args(&s(Some("gpt-5.2"), Some("xhigh"), None)),
            ["-m", "gpt-5.2", "-c", "model_reasoning_effort=\"xhigh\""]
        );
        // The mode goes to `exec` only, and never into `codex_args`.
        assert!(codex_args(&s(None, None, Some("auto"))).is_empty());
        assert_eq!(
            codex_mode_args(&s(None, None, Some("auto"))),
            ["--approve-for-me"]
        );
        for m in ["manual", "plan"] {
            assert_eq!(
                codex_mode_args(&s(None, None, Some(m))),
                [
                    "-c",
                    "approval_policy=\"on-request\"",
                    "-c",
                    "approvals_reviewer=\"user\""
                ]
            );
        }
        assert!(codex_mode_args(&LaunchSettings::default()).is_empty());
        let flag = |mode, configured| codex_sandbox_flag(&s(None, None, mode), configured);
        assert!(!flag(Some("auto"), None));
        assert!(!flag(Some("auto"), Some("danger-full-access")));
        for m in ["manual", "plan"] {
            assert!(flag(Some(m), None));
            assert!(flag(Some(m), Some("danger-full-access")));
            assert!(flag(Some(m), Some("")));
            assert!(!flag(Some(m), Some("read-only")));
            assert!(!flag(Some(m), Some("workspace-write")));
        }
        assert!(flag(None, None));
        assert!(!flag(None, Some("danger-full-access")));
        assert!(!flag(None, Some("read-only")));
    }
}
