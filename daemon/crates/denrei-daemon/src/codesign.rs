//! Code signatures: the daemon's own, and that of the process at the other end of a control
//! connection (docs/spec/06-security.md).
//!
//! A daemon signed with a team identifier lives in denrei for Mac, at
//! `<App>.app/Contents/Helpers/denrei`. It accepts the control socket's privileged requests
//! only from code that satisfies `anchor apple generic`, carries the same team identifier, and
//! has the app's bundle identifier as its code identifier: the app itself. The peer is looked
//! up by the audit token of its connection, never by its pid or path. An unsigned or ad hoc
//! signed daemon (cargo builds, tests) has nothing to compare with and checks no peer.

use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

/// How the running executable is signed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Signature {
    /// Not signed, or signed ad hoc (no team identifier).
    Unsigned,
    /// Signed by a team.
    Team { team: String, identifier: String },
    /// The signature couldn't be read. Taken as neither of the others: privileged requests
    /// are refused, and the host keys are not looked for.
    Unknown(String),
}

/// Who may make the control socket's privileged requests.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PeerCheck {
    /// An unsigned daemon: any process of the user may.
    #[default]
    Off,
    /// Only code that satisfies `requirement`: the app with bundle identifier `app`.
    Required { requirement: String, app: String },
    /// A signed daemon that can't tell which app it belongs to: no process may.
    Unavailable(String),
}

impl PeerCheck {
    /// The check for this executable's signature.
    pub fn detect() -> Self {
        Self::for_signature(own(), sys::containing_app)
    }

    /// The check for `signature`. `app` finds the bundle identifier of the app the
    /// executable is in, given the team that must have signed that app.
    pub fn for_signature(
        signature: &Signature,
        app: impl FnOnce(&str) -> Result<String, String>,
    ) -> Self {
        let team = match signature {
            Signature::Unsigned => return Self::Off,
            Signature::Unknown(why) => {
                return Self::Unavailable(format!(
                    "this executable's signature can't be read: {why}"
                ));
            }
            Signature::Team { team, .. } => team,
        };
        match app(team).and_then(|app| requirement(team, &app).map(|r| (r, app))) {
            Ok((requirement, app)) => Self::Required { requirement, app },
            Err(reason) => Self::Unavailable(reason),
        }
    }

    /// One line for logs and `denrei doctor`.
    pub fn describe(&self) -> String {
        match self {
            Self::Off => "control socket peers are not checked (this denrei is not signed with \
                          a team identifier)"
                .into(),
            Self::Required { app, .. } => {
                format!("pairing and the app's requests are accepted only from {app}")
            }
            Self::Unavailable(reason) => {
                format!("pairing and the app's requests are refused: {reason}")
            }
        }
    }
}

/// Characters a team or bundle identifier may have, so the requirement text can't be bent.
fn plain_identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

/// The code requirement for code Apple issued to `team`.
fn team_requirement(team: &str) -> Result<String, String> {
    if !plain_identifier(team) || !team.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(format!("unexpected team identifier {team:?}"));
    }
    Ok(format!(
        "anchor apple generic and certificate leaf[subject.OU] = \"{team}\""
    ))
}

/// The code requirement for the app: Apple-issued, by `team`, with code identifier `app`.
pub fn requirement(team: &str, app: &str) -> Result<String, String> {
    let team = team_requirement(team)?;
    if !plain_identifier(app) {
        return Err(format!("unexpected bundle identifier {app:?}"));
    }
    Ok(format!("{team} and identifier \"{app}\""))
}

/// The app bundle that holds an executable at `<App>.app/Contents/Helpers/<name>`.
pub fn app_bundle_of(exe: &Path) -> Option<PathBuf> {
    let helpers = exe.parent()?;
    let contents = helpers.parent()?;
    let app = contents.parent()?;
    (helpers.file_name()? == "Helpers"
        && contents.file_name()? == "Contents"
        && app.extension()? == "app")
        .then(|| app.to_path_buf())
}

/// This executable's signature, read once.
pub fn own() -> &'static Signature {
    static OWN: std::sync::OnceLock<Signature> = std::sync::OnceLock::new();
    OWN.get_or_init(sys::own)
}

/// The audit token of the process that connected a Unix socket.
pub type AuditToken = [u8; 32];

/// The peer's audit token, as the kernel recorded it at connect.
pub fn peer_token(fd: &impl AsRawFd) -> Option<AuditToken> {
    sys::peer_token(fd.as_raw_fd())
}

/// Tokens that passed a requirement lately: a token names one process image (its pid and pid
/// version), so a later check of the same token against the same requirement has the same
/// answer.
static PASSED: std::sync::Mutex<Vec<(AuditToken, String)>> = std::sync::Mutex::new(Vec::new());
const PASSED_KEPT: usize = 8;

/// Whether the process with `token` satisfies `requirement`. Blocking.
pub fn satisfies(token: &AuditToken, requirement: &str) -> Result<(), String> {
    let passed = || PASSED.lock().unwrap_or_else(|e| e.into_inner());
    if passed().iter().any(|(t, r)| t == token && r == requirement) {
        return Ok(());
    }
    sys::check_peer(token, requirement)?;
    let mut kept = passed();
    if kept.len() >= PASSED_KEPT {
        kept.remove(0);
    }
    kept.push((*token, requirement.to_owned()));
    Ok(())
}

#[cfg(target_os = "macos")]
mod sys {
    use super::{AuditToken, Signature, app_bundle_of};
    use core_foundation::base::{CFType, TCFType};
    use core_foundation::data::CFData;
    use core_foundation::dictionary::CFDictionary;
    use core_foundation::number::CFNumber;
    use core_foundation::string::{CFString, CFStringRef};
    use core_foundation::url::CFURL;
    use core_foundation_sys::dictionary::CFDictionaryRef;
    use security_framework::os::macos::code_signing::{
        Flags, GuestAttributes, SecCode, SecRequirement, SecStaticCode,
    };
    use security_framework_sys::code_signing::SecStaticCodeRef;

    const SEC_CS_SIGNING_INFORMATION: u32 = 1 << 1;
    /// Code signature flags (`kSecCodeInfoFlags`): signed ad hoc, signed by the linker.
    const CS_ADHOC: i64 = 0x2;
    const CS_LINKER_SIGNED: i64 = 0x20000;

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn SecCodeCopySigningInformation(
            code: SecStaticCodeRef,
            flags: u32,
            information: *mut CFDictionaryRef,
        ) -> i32;
        static kSecCodeInfoTeamIdentifier: CFStringRef;
        static kSecCodeInfoIdentifier: CFStringRef;
        static kSecCodeInfoPList: CFStringRef;
        static kSecCodeInfoFlags: CFStringRef;
    }

    /// The signing information of a code object (static or running).
    fn signing_info(code: SecStaticCodeRef) -> Option<CFDictionary<CFString, CFType>> {
        let mut info: CFDictionaryRef = std::ptr::null();
        // SAFETY: `code` is a valid code object; on success `info` is a dictionary we own.
        let rc =
            unsafe { SecCodeCopySigningInformation(code, SEC_CS_SIGNING_INFORMATION, &mut info) };
        if rc != 0 || info.is_null() {
            return None;
        }
        // SAFETY: a created (+1) CFDictionary.
        Some(unsafe { CFDictionary::wrap_under_create_rule(info) })
    }

    fn string(info: &CFDictionary<CFString, CFType>, key: CFStringRef) -> Option<String> {
        // SAFETY: the key is one of the framework's constant strings.
        let key = unsafe { CFString::wrap_under_get_rule(key) };
        info.find(&key)?
            .downcast::<CFString>()
            .map(|s| s.to_string())
    }

    /// Unsigned (or ad hoc) only when the signing information says so: a failed lookup is
    /// `Unknown`.
    pub fn own() -> Signature {
        let me = match SecCode::for_self(Flags::NONE) {
            Ok(me) => me,
            Err(e) => return Signature::Unknown(format!("no code object: {e}")),
        };
        let Some(info) = signing_info(me.as_concrete_TypeRef().cast()) else {
            return Signature::Unknown("no signing information".into());
        };
        // SAFETY: framework constants.
        let (team, identifier) = unsafe {
            (
                string(&info, kSecCodeInfoTeamIdentifier),
                string(&info, kSecCodeInfoIdentifier),
            )
        };
        if let Some(team) = team.filter(|t| !t.is_empty()) {
            return Signature::Team {
                team,
                identifier: identifier.unwrap_or_default(),
            };
        }
        // No team: unsigned only when the information says so, by having no signature at
        // all (no identifier) or an ad hoc or linker signature.
        // SAFETY: framework constant.
        let flags_key = unsafe { CFString::wrap_under_get_rule(kSecCodeInfoFlags) };
        let flags = info
            .find(&flags_key)
            .and_then(|v| v.downcast::<CFNumber>())
            .and_then(|n| n.to_i64());
        match (identifier, flags) {
            (None, _) => Signature::Unsigned,
            (Some(_), Some(f)) if f & (CS_ADHOC | CS_LINKER_SIGNED) != 0 => Signature::Unsigned,
            (Some(id), _) => Signature::Unknown(format!(
                "{id} is signed without a team identifier and not ad hoc"
            )),
        }
    }

    /// The bundle identifier of the app this executable is in, once that app's signature is
    /// checked to be Apple-issued to `team`.
    pub fn containing_app(team: &str) -> Result<String, String> {
        let me = SecCode::for_self(Flags::NONE).map_err(|e| format!("no code object: {e}"))?;
        let exe = me
            .path(Flags::NONE)
            .ok()
            .and_then(|u| u.to_path())
            .ok_or("this executable has no path")?;
        containing_app_of(&exe, team)
    }

    /// The bundle identifier of the app that holds `exe`, once that app's signature is
    /// checked to be Apple-issued to `team`.
    pub fn containing_app_of(exe: &std::path::Path, team: &str) -> Result<String, String> {
        let app = app_bundle_of(exe).ok_or_else(|| {
            format!(
                "{} is signed but not inside an app's Contents/Helpers",
                exe.display()
            )
        })?;
        let url = CFURL::from_path(&app, true).ok_or("the app's path is not a URL")?;
        let code = SecStaticCode::from_path(&url, Flags::NONE)
            .map_err(|e| format!("{}: {e}", app.display()))?;
        let team_only: SecRequirement = super::team_requirement(team)?
            .parse()
            .map_err(|e| format!("bad requirement: {e}"))?;
        // Its code directory and Info.plist, not every resource: this runs at each start and
        // must not depend on the whole bundle (the helper that runs is this executable).
        code.check_validity(Flags::DO_NOT_VALIDATE_RESOURCES, &team_only)
            .map_err(|e| format!("{} is not signed by team {team}: {e}", app.display()))?;

        let info = signing_info(code.as_concrete_TypeRef())
            .ok_or_else(|| format!("{}: no signing information", app.display()))?;
        // SAFETY: framework constants.
        let identifier = unsafe { string(&info, kSecCodeInfoIdentifier) }
            .ok_or_else(|| format!("{}: no code identifier", app.display()))?;
        // The bundle identifier, which the code identifier must be.
        // SAFETY: framework constant.
        let plist_key = unsafe { CFString::wrap_under_get_rule(kSecCodeInfoPList) };
        let bundle_id = info
            .find(&plist_key)
            .and_then(|p| p.downcast::<CFDictionary>())
            .and_then(|p| {
                let key = CFString::from_static_string("CFBundleIdentifier");
                // SAFETY: a value of the dictionary, retained for as long as we use it, and
                // checked to be a string before use.
                p.find(key.as_CFTypeRef())
                    .map(|v| unsafe { CFType::wrap_under_get_rule(*v) })
            })
            .and_then(|v| v.downcast::<CFString>())
            .map(|s| s.to_string())
            .ok_or_else(|| format!("{}: no CFBundleIdentifier", app.display()))?;
        if bundle_id != identifier {
            return Err(format!(
                "{}: code identifier {identifier} is not the bundle identifier {bundle_id}",
                app.display()
            ));
        }
        Ok(bundle_id)
    }

    pub fn peer_token(fd: i32) -> Option<AuditToken> {
        let mut token: AuditToken = [0; 32];
        let mut len = token.len() as libc::socklen_t;
        // SAFETY: getsockopt writes at most `len` bytes into `token`.
        let rc = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_LOCAL,
                libc::LOCAL_PEERTOKEN,
                token.as_mut_ptr().cast(),
                &mut len,
            )
        };
        (rc == 0 && len as usize == token.len()).then_some(token)
    }

    pub fn check_peer(token: &AuditToken, requirement: &str) -> Result<(), String> {
        let requirement: SecRequirement = requirement
            .parse()
            .map_err(|e| format!("bad requirement: {e}"))?;
        let data = CFData::from_buffer(token);
        let mut attrs = GuestAttributes::new();
        attrs.set_audit_token(data.as_concrete_TypeRef());
        let code = SecCode::copy_guest_with_attribues(None, &attrs, Flags::NONE)
            .map_err(|e| format!("the peer's code can't be found: {e}"))?;
        code.check_validity(Flags::NONE, &requirement)
            .map_err(|e| format!("the peer is not the app: {e}"))
    }
}

#[cfg(not(target_os = "macos"))]
mod sys {
    use super::{AuditToken, Signature};

    pub fn own() -> Signature {
        Signature::Unsigned
    }

    pub fn containing_app(_team: &str) -> Result<String, String> {
        Err("code signatures are checked on macOS only".into())
    }

    pub fn peer_token(_fd: i32) -> Option<AuditToken> {
        None
    }

    pub fn check_peer(_token: &AuditToken, _requirement: &str) -> Result<(), String> {
        Err("code signatures are checked on macOS only".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn team() -> Signature {
        Signature::Team {
            team: "ABCDE12345".into(),
            identifier: "com.example.denrei.denrei".into(),
        }
    }

    #[test]
    fn an_unsigned_daemon_checks_no_peer() {
        let check = PeerCheck::for_signature(&Signature::Unsigned, |_| unreachable!());
        assert_eq!(check, PeerCheck::Off);
        assert!(check.describe().contains("not checked"));
    }

    #[test]
    fn a_signed_daemon_requires_its_app() {
        let check = PeerCheck::for_signature(&team(), |t| {
            assert_eq!(t, "ABCDE12345");
            Ok("com.example.denrei".into())
        });
        assert_eq!(
            check,
            PeerCheck::Required {
                requirement: "anchor apple generic and certificate leaf[subject.OU] = \
                              \"ABCDE12345\" and identifier \"com.example.denrei\""
                    .into(),
                app: "com.example.denrei".into(),
            }
        );
    }

    #[test]
    fn a_signature_that_cant_be_read_refuses() {
        let check = PeerCheck::for_signature(
            &Signature::Unknown("no code object".into()),
            |_| unreachable!(),
        );
        assert!(
            matches!(&check, PeerCheck::Unavailable(why) if why.contains("no code object")),
            "{check:?}"
        );
    }

    #[test]
    fn a_signed_daemon_without_an_app_refuses() {
        let check = PeerCheck::for_signature(&team(), |_| Err("not in an app".into()));
        assert_eq!(check, PeerCheck::Unavailable("not in an app".into()));
        // An identifier that would change the requirement's meaning.
        let check = PeerCheck::for_signature(&team(), |_| Ok("x\" or identifier \"y".into()));
        assert!(matches!(check, PeerCheck::Unavailable(_)), "{check:?}");
        let odd = Signature::Team {
            team: "AB\"CD".into(),
            identifier: String::new(),
        };
        let check = PeerCheck::for_signature(&odd, |_| Ok("com.example.denrei".into()));
        assert!(matches!(check, PeerCheck::Unavailable(_)), "{check:?}");
    }

    #[test]
    fn the_app_is_found_from_the_helper_path() {
        let exe = Path::new("/Applications/denrei for Mac.app/Contents/Helpers/denrei");
        assert_eq!(
            app_bundle_of(exe).as_deref(),
            Some(Path::new("/Applications/denrei for Mac.app"))
        );
        for other in [
            "/Users/u/.cargo/bin/denrei",
            "/Applications/denrei for Mac.app/Contents/MacOS/denrei",
            "/opt/x/Contents/Helpers/denrei",
            "denrei",
        ] {
            assert_eq!(app_bundle_of(Path::new(other)), None, "{other}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_test_binary_is_not_team_signed_and_its_peers_are_read() {
        // cargo builds are unsigned or ad hoc signed by the linker.
        assert_eq!(own(), &Signature::Unsigned);
        assert_eq!(PeerCheck::detect(), PeerCheck::Off);
        let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
        let token = peer_token(&a).expect("an audit token");
        assert!(peer_token(&b).is_some());
        // This test binary is no Apple-issued app.
        let req = requirement("ABCDE12345", "com.example.denrei").unwrap();
        assert!(satisfies(&token, &req).is_err());
        // The lookup by token works: the process is found, and it satisfies a requirement
        // any valid code does, but not an Apple-issued one.
        sys::check_peer(&token, "always").unwrap();
        let err = sys::check_peer(&token, &req).unwrap_err();
        assert!(err.starts_with("the peer is not the app"), "{err}");
    }

    /// The lookup of the app around a signed helper, against a real app:
    /// `DENREI_TEST_SIGNED_APP=<path to a .app signed with a team identifier>
    /// DENREI_TEST_SIGNED_TEAM=<its team> cargo test -p denrei-daemon -- --ignored signed_app`
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "needs an app signed with a team identifier"]
    fn a_signed_app_is_found_around_its_helper() {
        let app = PathBuf::from(std::env::var("DENREI_TEST_SIGNED_APP").unwrap());
        let team = std::env::var("DENREI_TEST_SIGNED_TEAM").unwrap();
        let exe = app.join("Contents/Helpers/denrei");
        let id = sys::containing_app_of(&exe, &team).unwrap();
        assert!(!id.is_empty());
        assert!(sys::containing_app_of(&exe, "ZZZZZZZZZZ").is_err());
    }
}
