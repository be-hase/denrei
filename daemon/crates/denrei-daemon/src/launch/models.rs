//! The agents' model catalogs, for the model and effort pickers of a launch
//! (docs/spec/02-agent-adapters.md#models). Codex's: the daemon runs `codex debug models`,
//! which prints the catalog as JSON and starts no session, keeps the models meant for
//! pickers, and caches them: a device that asks after an hour gets them read again. Claude
//! Code's: the models in its answer to `initialize` (`slash::claude_initialize`), cached the
//! same way. The config can replace Claude Code's (`[launch] claude_models`), and denrei's
//! own list stands in when it can't be read.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use denrei_proto::{Agent, AgentModel};
use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::time::Instant;

use super::Bins;
use super::settings::valid_model;

/// How long a catalog read is used before a device's request reads it again.
pub const FRESH: Duration = Duration::from_secs(60 * 60);
/// How long a failed read is kept before a request tries again.
pub const RETRY: Duration = Duration::from_secs(60);
/// How long `codex debug models` may take, the wait for a place to run included.
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// The most output of `codex debug models` (or `claude agents`) read; more is a failure.
/// The catalog carries each model's instructions, so it is large (about 1 MB).
pub const MAX_OUTPUT: usize = 8 * 1024 * 1024;
/// The command that prints Codex's catalog.
const MODELS: &[&str] = &["debug", "models"];
/// The most models kept, the most effort levels kept of each, and the longest name shown.
pub const MAX_MODELS: usize = 32;
pub const MAX_EFFORTS: usize = 16;
pub const MAX_NAME: usize = 64;
/// The longest effort level taken.
pub const MAX_EFFORT: usize = 32;

/// Claude Code's models, newest first: the model id passed to `claude --model`, and its name
/// as shown.
pub const CLAUDE_MODELS: &[(&str, &str)] = &[
    ("claude-opus-5-5", "Opus 5.5"),
    ("claude-fable-5-2", "Fable 5.2"),
    ("claude-sonnet-5-5", "Sonnet 5.5"),
    ("claude-haiku-5-5", "Haiku 5.5"),
];

/// A Claude Code model: it takes the fixed effort levels, and has no default known here.
pub fn claude_model(id: &str, name: &str) -> AgentModel {
    AgentModel {
        model: id.to_owned(),
        name: name.to_owned(),
        default_effort: None,
        efforts: super::settings::CLAUDE_EFFORTS
            .iter()
            .map(|e| e.to_string())
            .collect(),
        default: false,
        older: false,
    }
}

/// `CLAUDE_MODELS`, as offered.
pub fn claude_builtin() -> Vec<AgentModel> {
    CLAUDE_MODELS
        .iter()
        .map(|(id, name)| claude_model(id, name))
        .collect()
}

/// Whether `e` can be an effort level: 1 to 32 lowercase ASCII letters, digits, `-` and
/// `_`, not starting with `-`. It goes into `-c model_reasoning_effort="<e>"`.
pub fn valid_effort(e: &str) -> bool {
    !e.is_empty()
        && e.len() <= MAX_EFFORT
        && !e.starts_with('-')
        && e.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// An effort level of the catalog: a string, or an object with an `effort` string.
fn level(v: &Value) -> Option<&str> {
    match v {
        Value::String(s) => Some(s),
        Value::Object(o) => o.get("effort")?.as_str(),
        _ => None,
    }
}

/// A name as shown: its control characters dropped, trimmed, cut to `MAX_NAME` characters.
pub fn shown_name(name: &str) -> String {
    let clean: String = name.chars().filter(|c| !c.is_control()).collect();
    clean
        .trim()
        .chars()
        .take(MAX_NAME)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// The models of `codex debug models` output meant for pickers (`visibility: "list"`), in
/// `priority` order (the lowest first; one without comes last). A model whose `slug` isn't
/// a model name denrei takes is left out, as are effort levels that aren't ones it takes.
/// `None`: the output isn't a catalog (nor is a list of models none of which has a slug).
pub fn parse(out: &[u8]) -> Option<Vec<AgentModel>> {
    let v: Value = serde_json::from_slice(out).ok()?;
    let list = v.get("models")?.as_array()?;
    if !list.is_empty()
        && !list
            .iter()
            .any(|m| m.get("slug").is_some_and(Value::is_string))
    {
        return None;
    }
    let mut found: Vec<(f64, AgentModel)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for m in list {
        if m.get("visibility").and_then(Value::as_str) != Some("list") {
            continue;
        }
        let Some(slug) = m.get("slug").and_then(Value::as_str) else {
            continue;
        };
        if !valid_model(slug) || !seen.insert(slug) {
            continue;
        }
        let name = m
            .get("display_name")
            .and_then(Value::as_str)
            .map(shown_name)
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| slug.to_owned());
        let mut efforts: Vec<String> = Vec::new();
        for e in m
            .get("supported_reasoning_levels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(level)
        {
            if valid_effort(e) && !efforts.iter().any(|x| x == e) && efforts.len() < MAX_EFFORTS {
                efforts.push(e.to_owned());
            }
        }
        let default_effort = m
            .get("default_reasoning_level")
            .and_then(level)
            .filter(|d| efforts.iter().any(|e| e == d))
            .map(str::to_owned);
        let priority = m
            .get("priority")
            .and_then(Value::as_f64)
            .filter(|p| p.is_finite())
            .unwrap_or(f64::INFINITY);
        found.push((
            priority,
            AgentModel {
                model: slug.to_owned(),
                name,
                default_effort,
                efforts,
                default: false,
                older: false,
            },
        ));
    }
    // Stable: models of the same priority keep the catalog's order.
    found.sort_by(|a, b| a.0.total_cmp(&b.0));
    Some(found.into_iter().take(MAX_MODELS).map(|(_, m)| m).collect())
}

/// Claude Code's answer to `initialize`, as JSON: its models (`slash::parse_claude_models`).
fn parse_claude(out: &[u8]) -> Option<Vec<AgentModel>> {
    let v: Value = serde_json::from_slice(out).ok()?;
    super::slash::parse_claude_models(&v)
}

/// Reads the catalog: the output of `codex debug models` (or Claude Code's answer to
/// `initialize`, as JSON), or why there is none.
pub type Fetch =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<Vec<u8>, String>> + Send>> + Send + Sync>;

#[derive(Default)]
struct State {
    /// The models of the last catalog read.
    models: Option<Arc<Vec<AgentModel>>>,
    /// When it was last read, and whether that worked.
    read: Option<(Instant, bool)>,
}

/// An agent's models, as last read. Shared by the engine, which checks settings against them
/// under its lock, and the requests that read them again, which run off it.
pub struct Catalog {
    fetch: Fetch,
    /// What the fetched output says.
    parse: fn(&[u8]) -> Option<Vec<AgentModel>>,
    state: Mutex<State>,
    /// One read at a time: requests that come meanwhile wait for its result.
    reading: tokio::sync::Mutex<()>,
}

impl Catalog {
    /// The catalog of the Codex command `bins` names.
    pub fn new(bins: Bins) -> Self {
        let bins = Arc::new(bins);
        Self::with_fetch(Arc::new(move || {
            let bins = bins.clone();
            Box::pin(async move {
                let bin = bins
                    .get(Agent::Codex)
                    .ok_or_else(|| "the codex command wasn't found".to_owned())?;
                run(&bin, MODELS, TIMEOUT).await
            })
        }))
    }

    /// Claude Code's catalog: the models it lists in its answer to `initialize`, from `/`.
    pub fn claude(bins: Bins) -> Self {
        let bins = Arc::new(bins);
        Self::with_parse(
            Arc::new(move || {
                let bins = bins.clone();
                Box::pin(async move {
                    let bin = bins
                        .get(Agent::Claude)
                        .ok_or_else(|| "the claude command wasn't found".to_owned())?;
                    let answer =
                        super::slash::claude_initialize(&bin, Path::new("/"), None).await?;
                    serde_json::to_vec(&answer).map_err(|e| e.to_string())
                })
            }),
            parse_claude,
        )
    }

    /// A Codex catalog read by `fetch`.
    pub fn with_fetch(fetch: Fetch) -> Self {
        Self::with_parse(fetch, parse)
    }

    /// A catalog read by `fetch`, whose output `parse` reads.
    pub fn with_parse(fetch: Fetch, parse: fn(&[u8]) -> Option<Vec<AgentModel>>) -> Self {
        Self {
            fetch,
            parse,
            state: Mutex::default(),
            reading: tokio::sync::Mutex::new(()),
        }
    }

    /// No catalog ever (no Codex command).
    pub fn none() -> Self {
        Self::with_fetch(Arc::new(|| {
            Box::pin(async { Err("no catalog".to_owned()) })
        }))
    }

    /// A catalog that has read `models` just now (tests).
    #[cfg(test)]
    pub fn with_models(models: Vec<AgentModel>) -> Self {
        let c = Self::none();
        {
            let mut st = c.state();
            st.models = Some(Arc::new(models));
            st.read = Some((Instant::now(), true));
        }
        c
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the last read is recent enough to use as it is.
    fn fresh(&self) -> bool {
        match self.state().read {
            Some((at, ok)) => at.elapsed() < if ok { FRESH } else { RETRY },
            None => false,
        }
    }

    /// The models as last read, without reading them again.
    pub fn cached(&self) -> Option<Arc<Vec<AgentModel>>> {
        self.state().models.clone()
    }

    /// The models, read again first if the last read is older than `FRESH` (or failed more
    /// than `RETRY` ago). A failed read keeps the models read before, if any.
    pub async fn get(&self) -> Option<Arc<Vec<AgentModel>>> {
        if self.fresh() {
            return self.cached();
        }
        let _reading = self.reading.lock().await;
        // Read meanwhile by the request this one waited for.
        if self.fresh() {
            return self.cached();
        }
        let parse = self.parse;
        let models = match (self.fetch)().await {
            // Off the runtime's threads: the output can be megabytes.
            Ok(out) => tokio::task::spawn_blocking(move || parse(&out))
                .await
                .ok()
                .flatten()
                .ok_or_else(|| "not a catalog".to_owned()),
            Err(why) => Err(why),
        };
        let mut st = self.state();
        match models {
            Ok(m) => {
                st.models = Some(Arc::new(m));
                st.read = Some((Instant::now(), true));
            }
            Err(why) => {
                tracing::warn!(reason = %why, "a model catalog couldn't be read");
                st.read = Some((Instant::now(), false));
            }
        }
        st.models.clone()
    }

    /// The effort levels the catalog has for `model`; for none (Codex's default), those of
    /// its first model, which Codex runs unless its configuration names another.
    pub fn efforts(&self, model: Option<&str>) -> Vec<String> {
        let Some(models) = self.cached() else {
            return Vec::new();
        };
        let m = match model {
            Some(name) => models.iter().find(|m| m.model == name),
            None => models.first(),
        };
        m.map(|m| m.efforts.clone()).unwrap_or_default()
    }
}

/// Kills a process group when dropped, unless disarmed: what a command left running when it
/// is given up (it took too long, or wrote too much), wrappers' children included.
pub(super) struct Group(pub(super) Option<i32>);

impl Drop for Group {
    fn drop(&mut self) {
        if let Some(pgid) = self.0 {
            // SAFETY: killpg only sends a signal. The group's leader isn't reaped yet (the
            // child is dropped after this), so the id still names this group.
            unsafe {
                libc::killpg(pgid, libc::SIGKILL);
            }
        }
    }
}

/// Runs `<bin> <args>` (`codex debug models`) within `limit`, once one of the runner's
/// places is free: its standard output, at most `MAX_OUTPUT` bytes. It runs from `/` in a
/// process group of its own, which is killed if it is given up.
pub(super) async fn run(bin: &Path, args: &[&str], limit: Duration) -> Result<Vec<u8>, String> {
    let work = async {
        let _slot = super::COMMAND_SLOTS
            .acquire()
            .await
            .map_err(|_| "closed".to_owned())?;
        output(bin, args).await
    };
    tokio::time::timeout(limit, work)
        .await
        .unwrap_or_else(|_| Err("it took too long".to_owned()))
}

/// Like `run`, for a caller that already holds one of the runner's places (`claude agents`
/// right before a `claude stop`).
pub(super) async fn run_in_place(
    bin: &Path,
    args: &[&str],
    limit: Duration,
) -> Result<Vec<u8>, String> {
    tokio::time::timeout(limit, output(bin, args))
        .await
        .unwrap_or_else(|_| Err("it took too long".to_owned()))
}

async fn output(bin: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(args)
        // Not in any project: only the user's own configuration applies.
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true);
    crate::agent_env::give(&mut cmd);
    crate::paths::user_umask(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    // Dropped before `child`, while its leader is still there to reap.
    let mut group = Group(child.id().and_then(|p| i32::try_from(p).ok()));
    let mut out = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        // One byte more than kept tells output that is too large.
        stdout
            .take(MAX_OUTPUT as u64 + 1)
            .read_to_end(&mut out)
            .await
            .map_err(|e| e.to_string())?;
    }
    if out.len() > MAX_OUTPUT {
        // Dropped, the group is killed, then the child.
        return Err("its output was too large".to_owned());
    }
    let status = child.wait().await;
    // Reaped: the group's id may name another group from now on.
    group.0 = None;
    let status = status.map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(format!("it exited with {status}"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn model(slug: &str, visibility: &str, priority: i64, levels: Value) -> Value {
        json!({
            "slug": slug,
            "display_name": slug.to_uppercase(),
            "description": "a model",
            "default_reasoning_level": "medium",
            "supported_reasoning_levels": levels,
            "visibility": visibility,
            "priority": priority,
            "base_instructions": "x".repeat(1000),
            "context_window": 272000,
        })
    }

    fn catalog(models: Vec<Value>) -> Vec<u8> {
        serde_json::to_vec(&json!({ "models": models })).unwrap()
    }

    #[test]
    fn efforts() {
        for ok in [
            "low",
            "xhigh",
            "persistent",
            "a",
            "x-1_2",
            &"a".repeat(MAX_EFFORT),
        ] {
            assert!(valid_effort(ok), "{ok}");
        }
        for bad in [
            "",
            "-x",
            "--effort",
            "High",
            "high ",
            "high\"",
            "hi\ngh",
            "a.b",
            "a/b",
            "\u{e9}",
            &"a".repeat(MAX_EFFORT + 1),
        ] {
            assert!(!valid_effort(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_real_shaped_catalog() {
        let objects = json!([
            {"effort": "low", "description": "Fast"},
            {"effort": "medium", "description": "Balanced"},
            {"effort": "high", "description": "Deep"},
            {"effort": "persistent", "description": "Keeps going"},
        ]);
        let out = catalog(vec![
            model("gpt-b", "list", 2, json!(["low", "medium", "high"])),
            model("gpt-hidden", "hide", 0, json!(["low"])),
            model("gpt-a", "list", 1, objects),
            model("gpt-c", "list", 3, json!([])),
        ]);
        let got = parse(&out).unwrap();
        let slugs: Vec<_> = got.iter().map(|m| m.model.as_str()).collect();
        assert_eq!(slugs, ["gpt-a", "gpt-b", "gpt-c"]);
        assert_eq!(
            got[0],
            AgentModel {
                model: "gpt-a".into(),
                name: "GPT-A".into(),
                default_effort: Some("medium".into()),
                efforts: vec![
                    "low".into(),
                    "medium".into(),
                    "high".into(),
                    "persistent".into()
                ],
                default: false,
                older: false,
            }
        );
        assert_eq!(got[1].efforts, ["low", "medium", "high"]);
        // Its default isn't among its levels: not given.
        assert!(got[2].efforts.is_empty() && got[2].default_effort.is_none());
    }

    #[test]
    fn what_is_left_out() {
        let mut odd = model(
            "gpt-odd",
            "list",
            1,
            json!(["low", "HIGH", "-x", "a b", 7, {"effort": 1}, {"no": "low"}, "low", "max"]),
        );
        odd["display_name"] = json!("  Odd\u{7}\nName  ");
        odd["default_reasoning_level"] = json!({"effort": "max"});
        let mut unnamed = model("gpt-unnamed", "list", 2, json!(["low"]));
        unnamed["display_name"] = json!(" \n ");
        let mut long = model("gpt-long", "list", 3, json!(["low"]));
        long["display_name"] = json!("n".repeat(500));
        let mut no_priority = model("gpt-last", "list", 0, json!(["low"]));
        no_priority.as_object_mut().unwrap().remove("priority");
        let mut no_visibility = model("gpt-novis", "list", 0, json!(["low"]));
        no_visibility.as_object_mut().unwrap().remove("visibility");
        let out = catalog(vec![
            no_priority,
            odd,
            model("-flag", "list", 0, json!(["low"])),
            model("a b", "list", 0, json!(["low"])),
            model("gpt/../x", "list", 0, json!(["low"])),
            model(&"m".repeat(65), "list", 0, json!(["low"])),
            model("gpt-odd", "list", 0, json!(["high"])),
            json!({"display_name": "no slug", "visibility": "list"}),
            json!("not a model"),
            no_visibility,
            unnamed,
            long,
        ]);
        let got = parse(&out).unwrap();
        let slugs: Vec<_> = got.iter().map(|m| m.model.as_str()).collect();
        // Bad slugs and a second gpt-odd left out (the first one in the catalog is kept,
        // whatever its priority); the one without priority last.
        assert_eq!(slugs, ["gpt-odd", "gpt-unnamed", "gpt-long", "gpt-last"]);
        assert_eq!(got[0].name, "OddName");
        assert_eq!(got[0].efforts, ["low", "max"]);
        assert_eq!(got[0].default_effort.as_deref(), Some("max"));
        assert_eq!(got[1].name, "gpt-unnamed");
        assert_eq!(got[2].name, "n".repeat(MAX_NAME));
    }

    #[test]
    fn limits() {
        let many: Vec<_> = (0..100)
            .map(|i| {
                let levels: Vec<String> = (0..40).map(|j| format!("l{j}")).collect();
                model(&format!("m{i}"), "list", 100 - i, json!(levels))
            })
            .collect();
        let got = parse(&catalog(many)).unwrap();
        assert_eq!(got.len(), MAX_MODELS);
        assert_eq!(got[0].model, "m99");
        assert!(got.iter().all(|m| m.efforts.len() == MAX_EFFORTS));
    }

    #[test]
    fn not_a_catalog() {
        for bad in [
            &b""[..],
            b"not json",
            b"[]",
            b"{}",
            b"{\"models\": {}}",
            b"{\"models\": [",
            b"{\"models\": [null]}",
            b"{\"models\": [{\"name\": \"gpt-a\"}, 1]}",
        ] {
            assert_eq!(parse(bad), None, "{:?}", String::from_utf8_lossy(bad));
        }
        assert_eq!(parse(b"{\"models\": []}"), Some(vec![]));
        // A catalog all of whose models are left out is still one.
        let hidden = br#"{"models": [{"slug": "gpt-a", "visibility": "hide"}]}"#;
        assert_eq!(parse(hidden), Some(vec![]));
    }

    /// A catalog read by a fake that counts its reads and answers with `answers` in turn
    /// (the last one again once they run out).
    fn counted(answers: Vec<Result<Vec<u8>, String>>) -> (Catalog, Arc<AtomicUsize>) {
        let n = Arc::new(AtomicUsize::new(0));
        let (count, answers) = (n.clone(), Arc::new(answers));
        let c = Catalog::with_fetch(Arc::new(move || {
            let i = count.fetch_add(1, Ordering::SeqCst);
            let answer = answers[i.min(answers.len() - 1)].clone();
            Box::pin(async move { answer })
        }));
        (c, n)
    }

    fn one(slug: &str) -> Vec<u8> {
        catalog(vec![model(slug, "list", 1, json!(["low", "persistent"]))])
    }

    #[tokio::test(start_paused = true)]
    async fn cached_for_an_hour() {
        let (c, reads) = counted(vec![Ok(one("gpt-a")), Ok(one("gpt-b"))]);
        assert!(c.cached().is_none());
        assert_eq!(c.efforts(None), Vec::<String>::new());
        assert_eq!(c.get().await.unwrap()[0].model, "gpt-a");
        assert_eq!(c.get().await.unwrap()[0].model, "gpt-a");
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        tokio::time::advance(FRESH - Duration::from_secs(1)).await;
        assert_eq!(c.get().await.unwrap()[0].model, "gpt-a");
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        tokio::time::advance(Duration::from_secs(2)).await;
        // Nothing is read until a request asks.
        assert_eq!(c.cached().unwrap()[0].model, "gpt-a");
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        assert_eq!(c.get().await.unwrap()[0].model, "gpt-b");
        assert_eq!(reads.load(Ordering::SeqCst), 2);
        assert_eq!(c.efforts(None), ["low", "persistent"]);
        assert_eq!(c.efforts(Some("gpt-b")), ["low", "persistent"]);
        assert!(c.efforts(Some("gpt-a")).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn failures() {
        let (c, reads) = counted(vec![
            Err("the codex command wasn't found".into()),
            Ok(b"{\"models\": [".to_vec()),
            Ok(one("gpt-a")),
            Err("it took too long".into()),
        ]);
        assert!(c.get().await.is_none());
        // A failure is tried again only after RETRY.
        assert!(c.get().await.is_none());
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        tokio::time::advance(RETRY).await;
        assert!(c.get().await.is_none());
        assert_eq!(reads.load(Ordering::SeqCst), 2);
        tokio::time::advance(RETRY).await;
        assert_eq!(c.get().await.unwrap()[0].model, "gpt-a");
        tokio::time::advance(FRESH).await;
        // A failed read keeps what was read before.
        assert_eq!(c.get().await.unwrap()[0].model, "gpt-a");
        assert_eq!(reads.load(Ordering::SeqCst), 4);
        assert_eq!(c.get().await.unwrap()[0].model, "gpt-a");
        assert_eq!(reads.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn one_read_at_a_time() {
        let n = Arc::new(AtomicUsize::new(0));
        let count = n.clone();
        let c = Arc::new(Catalog::with_fetch(Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {
                tokio::time::sleep(Duration::from_millis(50)).await;
                Ok(one("gpt-a"))
            })
        })));
        let tasks: Vec<_> = (0..5)
            .map(|_| {
                let c = c.clone();
                tokio::spawn(async move { c.get().await })
            })
            .collect();
        for t in tasks {
            assert_eq!(t.await.unwrap().unwrap()[0].model, "gpt-a");
        }
        assert_eq!(n.load(Ordering::SeqCst), 1);
    }

    /// A fake `codex`: a shell script running `body`.
    fn fake(dir: &Path, body: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join("codex");
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[tokio::test]
    async fn runs_codex_debug_models() {
        let dir = tempfile::tempdir().unwrap();
        let args = dir.path().join("args");
        let out = dir.path().join("out.json");
        std::fs::write(&out, one("gpt-a")).unwrap();
        let bin = fake(
            dir.path(),
            &format!(
                "echo \"$@\" > '{}'; pwd >> '{}'; cat '{}'; echo noise >&2",
                args.display(),
                args.display(),
                out.display()
            ),
        );
        let got = run(&bin, MODELS, TIMEOUT).await.unwrap();
        assert_eq!(parse(&got).unwrap()[0].model, "gpt-a");
        assert_eq!(std::fs::read_to_string(&args).unwrap(), "debug models\n/\n");

        let c = Catalog::new(Bins {
            claude: None,
            codex: Some(bin),
            home: dir.path().to_owned(),
            claude_config: dir.path().join("claude-config"),
        });
        assert_eq!(c.get().await.unwrap()[0].model, "gpt-a");
    }

    #[tokio::test]
    async fn codex_failing() {
        let dir = tempfile::tempdir().unwrap();
        let failing = fake(dir.path(), "echo '{\"models\": []}'; exit 3");
        assert!(
            run(&failing, MODELS, TIMEOUT)
                .await
                .unwrap_err()
                .contains("exited")
        );
        let missing = dir.path().join("no-such-codex");
        assert!(run(&missing, MODELS, TIMEOUT).await.is_err());
        let c = Catalog::new(Bins {
            claude: None,
            codex: Some(missing),
            home: dir.path().to_owned(),
            claude_config: dir.path().join("claude-config"),
        });
        assert!(c.get().await.is_none());
    }

    #[tokio::test]
    async fn too_much_output() {
        let dir = tempfile::tempdir().unwrap();
        // Endless output: cut off at the cap, and the command killed.
        let bin = fake(dir.path(), "exec yes");
        assert_eq!(
            run(&bin, MODELS, TIMEOUT).await.unwrap_err(),
            "its output was too large"
        );
    }

    #[tokio::test]
    async fn what_a_wrapper_started_is_killed_too() {
        let dir = tempfile::tempdir().unwrap();
        let pid = dir.path().join("pid");
        // A wrapper that leaves a child behind, which keeps the output open.
        let bin = fake(
            dir.path(),
            &format!("sleep 30 & echo $! > '{}'; wait", pid.display()),
        );
        // Long enough for the wrapper to start on a busy machine.
        let limit = Duration::from_secs(5);
        assert_eq!(
            run(&bin, MODELS, limit).await.unwrap_err(),
            "it took too long"
        );
        let child: i32 = std::fs::read_to_string(&pid)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let gone = (0..50).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            // SAFETY: signal 0 only checks that the process exists.
            unsafe { libc::kill(child, 0) != 0 }
        });
        assert!(gone, "the wrapper's child still runs");
    }

    #[tokio::test]
    async fn too_slow() {
        let dir = tempfile::tempdir().unwrap();
        let bin = fake(dir.path(), "exec sleep 30");
        let limit = Duration::from_millis(300);
        let started = std::time::Instant::now();
        assert_eq!(
            run(&bin, MODELS, limit).await.unwrap_err(),
            "it took too long"
        );
        let took = started.elapsed();
        assert!(took >= limit && took < Duration::from_secs(5), "{took:?}");
    }
}
