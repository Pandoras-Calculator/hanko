//! Shared model for code forges (GitLab via `glab`, GitHub via `gh`) and
//! dispatch to the respective CLI module.
//!
//! Tokens are only ever passed on stdin, never as arguments, never logged or
//! written to a file by this app, and wiped after use. One exception to "no
//! env vars": gh and glab get the token of the folder in one (see [`crate::wrapper`]);
//! only the same user (who can read the keychain entry anyway) and root can
//! read a process's environment. Before
//! anything is stored or changed, `check_token` asks the server whether the
//! token is valid and whose it is.

use crate::{gh, glab, paths, proc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Forge {
    Gitlab,
    Github,
}

impl Forge {
    pub fn label(self) -> &'static str {
        match self {
            Forge::Gitlab => "GitLab",
            Forge::Github => "GitHub",
        }
    }
    pub fn cli(self) -> &'static str {
        match self {
            Forge::Gitlab => "glab",
            Forge::Github => "gh",
        }
    }
    pub fn default_host(self) -> Option<&'static str> {
        match self {
            Forge::Gitlab => None,
            Forge::Github => Some("github.com"),
        }
    }
    /// Text the forge prints on a successful `ssh -T git@<host>`.
    pub fn ssh_success_marker(self) -> &'static str {
        match self {
            Forge::Gitlab => "Welcome to GitLab",
            Forge::Github => "successfully authenticated",
        }
    }
    /// The page for creating a token, with the permissions filled in. `more`: further ones, see [`are_scopes`].
    pub fn token_page_url(self, host: &str, more: &str) -> String {
        let (page, usual) = match self {
            Forge::Gitlab => ("-/user_settings/personal_access_tokens?name", "api,write_repository"),
            Forge::Github => ("settings/tokens/new?description", "repo,read:org,gist"),
        };
        let mut scopes: Vec<&str> = usual.split(',').collect();
        for scope in more.split(',').filter(|s| !s.is_empty()) {
            if !scopes.contains(&scope) {
                scopes.push(scope);
            }
        }
        format!("https://{host}/{page}=hanko&scopes={}", scopes.join(","))
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub login: String,
    pub active: bool,
    pub ok: bool,
    /// The token is in the keychain entry of glab or gh themselves (or their config file), not in hanko's own.
    pub shared: bool,
    /// The CLI keeps renewing this token (browser login), so a copy soon stops working.
    #[serde(skip)]
    pub expires: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthStatus {
    pub forge: Forge,
    pub host: String,
    /// An active account with a valid token exists.
    pub authenticated: bool,
    /// The server no longer accepts the token of the active account (HTTP 401), so nobody can use it.
    pub refused: bool,
    /// Login of the active account.
    pub user: Option<String>,
    pub accounts: Vec<Account>,
    pub lines: Vec<String>,
}

impl AuthStatus {
    /// No login at all (e.g. a folder that never logged in).
    pub fn logged_out(forge: Forge, host: &str) -> Self {
        AuthStatus {
            forge,
            host: host.to_string(),
            authenticated: false,
            refused: false,
            user: None,
            accounts: vec![],
            lines: vec![format!("x Not signed in to {host}")],
        }
    }

    /// A folder whose token the server has just accepted.
    pub fn signed_in(forge: Forge, host: &str, user: &str) -> Self {
        AuthStatus {
            forge,
            host: host.to_string(),
            authenticated: true,
            refused: false,
            user: Some(user.to_string()),
            accounts: vec![Account { login: user.to_string(), active: true, ok: true, shared: false, expires: false }],
            lines: vec![format!("✓ Signed in to {host} as {user}")],
        }
    }

    /// Someone is logged in here, even if the token no longer works.
    pub fn has_login(&self) -> bool {
        self.authenticated || !self.accounts.is_empty()
    }

    /// There is a login, but it could not be checked, e.g. without a network or VPN.
    pub fn unchecked(&self) -> bool {
        self.has_login() && !self.authenticated && !self.refused
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginResult {
    pub status: AuthStatus,
    pub warning: Option<String>,
    /// What the token may do, as the server names it, see [`TokenInfo`].
    pub scopes: Option<Vec<String>>,
}

/// Which glab/gh configuration a call uses: the global one (`~/.config/gh`,
/// glab's default) or a folder's own directory below hanko's data folder.
#[derive(Debug, Clone)]
pub enum Cfg {
    Global,
    Folder(PathBuf),
}

impl Cfg {
    pub fn env(&self, forge: Forge) -> proc::Env {
        let var = match forge {
            Forge::Gitlab => "GLAB_CONFIG_DIR",
            Forge::Github => "GH_CONFIG_DIR",
        };
        match self {
            // Never inherit a config dir from wherever hanko was started.
            Cfg::Global => vec![("GLAB_CONFIG_DIR", None), ("GH_CONFIG_DIR", None)],
            Cfg::Folder(dir) => vec![(var, Some(dir.clone().into_os_string()))],
        }
    }
}

pub fn status(cfg: &Cfg, forge: Forge, host: &str) -> Result<AuthStatus, String> {
    match forge {
        Forge::Gitlab => glab::status(cfg, host),
        Forge::Github => gh::status(cfg, host),
    }
}

/// All hosts one CLI knows about, plus `extra_hosts` (from profiles) that
/// are not logged in.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForgeAccounts {
    pub forge: Forge,
    pub cli: &'static str,
    pub installed: bool,
    pub error: Option<String>,
    pub hosts: Vec<AuthStatus>,
}

pub fn accounts(cfg: &Cfg, forge: Forge, extra_hosts: &[String]) -> ForgeAccounts {
    let installed = paths::resolve_bin(forge.cli()).is_ok();
    let (mut hosts, error) = if !installed {
        (vec![], None)
    } else {
        match forge {
            Forge::Gitlab => glab::status_all(cfg),
            Forge::Github => gh::status_all(cfg),
        }
        .map_or_else(|e| (vec![], Some(e)), |h| (h, None))
    };
    if installed {
        for h in extra_hosts {
            if !hosts.iter().any(|s| &s.host == h) {
                hosts.push(AuthStatus::logged_out(forge, h));
            }
        }
    }
    ForgeAccounts { forge, cli: forge.cli(), installed, error, hosts }
}

/// The token glab/gh themselves have stored for `host`, to reuse it for a folder. `user`: which of gh's
/// accounts, otherwise the active one. Refuses logins that are renewed (see [`Account::expires`]).
/// The caller wipes it.
pub fn stored_token(cfg: &Cfg, forge: Forge, host: &str, user: Option<&str>) -> Result<String, String> {
    let (mut token, expires) = match forge {
        Forge::Gitlab => {
            let oauth = glab::is_oauth(cfg, host)?;
            (glab::token(cfg, host)?, oauth)
        }
        Forge::Github => gh::token(cfg, host, user)?,
    };
    if expires {
        wipe(&mut token);
        return Err(format!(
            "This sign-in to {host} cannot be reused\n{} keeps renewing its token (browser sign-in), so a copy would soon stop \
             working. Please create a token for this folder. Nothing was changed.",
            forge.cli()
        ));
    }
    Ok(token)
}

/// What the server says about a token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenInfo {
    pub login: String,
    /// Its permissions. `None`: the server does not say, as for fine-grained tokens.
    pub scopes: Option<Vec<String>>,
}

/// Git can push with it over https. Unknown counts as yes: the usual tokens can. For GitHub,
/// [`parse_token_check`] refuses those that cannot.
pub fn can_push(forge: Forge, scopes: Option<&[String]>) -> bool {
    forge == Forge::Github || scopes.is_none_or(|s| s.iter().any(|s| s == "api" || s == "write_repository"))
}

/// The permissions in words. A note, not a warning: a token that can only read is fine.
pub fn permissions_note(forge: Forge, scopes: &[String]) -> String {
    let only_reads = if can_push(forge, Some(scopes)) { "" } else { " (read only)" };
    format!("Permissions of the token: {}{only_reads}", scopes.join(", "))
}

/// Names of permissions from the server. `None` if there are none, or not as expected.
fn scope_names<'a>(names: impl Iterator<Item = &'a str>) -> Option<Vec<String>> {
    let names: Vec<String> = names.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect();
    let ok = |s: &String| s.len() <= 60 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '-' | '.'));
    // GitLab's fine-grained tokens list their permissions elsewhere.
    (!names.is_empty() && names.len() <= 50 && names.iter().all(|s| ok(s) && s != "granular")).then_some(names)
}

/// What a token may do. `None` also if the server cannot be asked: nothing depends on it.
pub fn token_scopes(forge: Forge, host: &str, token: &str) -> Option<Vec<String>> {
    let path = if forge == Forge::Gitlab { "personal_access_tokens/self" } else { "user" };
    let out = ask_server(forge, host, token, path).ok()?;
    let (body, header, code) = parts(&out);
    if code != 200 {
        return None;
    }
    if forge == Forge::Github {
        return scope_names(header.split(','));
    }
    let body: serde_json::Value = serde_json::from_str(body).ok()?;
    scope_names(body.get("scopes")?.as_array()?.iter().map(|s| s.as_str().unwrap_or("?")))
}

/// hanko knows GitHub's cloud only. gh sends the token for any other server to every server that a
/// command names, so it would need far more care.
pub fn check_supported(forge: Forge, host: &str) -> Result<(), String> {
    if forge == Forge::Gitlab || host == "github.com" || host.ends_with(".ghe.com") {
        return Ok(());
    }
    Err(format!("{host} is not GitHub’s own server, and hanko does not support GitHub Enterprise Server\nFor GitHub, use github.com or a server that ends in .ghe.com. If it is a GitLab server, please choose GitLab. In the terminal: --gitlab {host}"))
}

/// Asks the server who the token belongs to, before glab/gh store anything
/// and before hanko changes any login.
pub fn check_token(forge: Forge, host: &str, token: &str) -> Result<TokenInfo, String> {
    check_supported(forge, host)?;
    let mut info = parse_token_check(forge, host, &ask_server(forge, host, token, "user")?)?;
    if forge == Forge::Gitlab {
        info.scopes = token_scopes(forge, host, token);
    }
    Ok(info)
}

/// Whether the sign-in of a folder works: asks the server about its `token`.
pub fn token_status(forge: Forge, host: &str, token: &str) -> AuthStatus {
    let failed = |refused: bool, line: String| AuthStatus {
        refused,
        accounts: vec![Account { login: glab::UNKNOWN.into(), active: true, ok: false, shared: false, expires: false }],
        lines: vec![format!("x {}", proc::short(&line, 300))],
        ..AuthStatus::logged_out(forge, host)
    };
    let out = match check_supported(forge, host).and_then(|()| ask_server(forge, host, token, "user")) {
        Ok(out) => out,
        Err(e) => return failed(false, e.split_once(DETAILS).map_or(e.clone(), |(_, details)| details.into())),
    };
    let (body, _, code) = parts(&out);
    match (code, login_in(forge, body)) {
        (200, Some(user)) => AuthStatus::signed_in(forge, host, &user),
        (200, None) => failed(false, format!("Unexpected answer from {host}")),
        (code, _) => failed(code == 401, format!("{host} answered with HTTP {code}")),
    }
}

/// The answer of the server's API at `path`: body, then the `X-OAuth-Scopes` header, then the HTTP
/// status. The token goes to curl on stdin as a header (`-H @-`), never as an argument.
fn ask_server(forge: Forge, host: &str, token: &str, path: &str) -> Result<String, String> {
    validate_token(token)?;
    let (url, header) = match forge {
        Forge::Gitlab => (format!("https://{host}/api/v4/{path}"), format!("PRIVATE-TOKEN: {token}\n")),
        // GHE.com (data residency) is GitHub cloud too.
        Forge::Github => (format!("https://api.{host}/{path}"), format!("Authorization: token {token}\n")),
    };
    let curl = paths::resolve_bin("curl")?;
    let mut input = header;
    // `-q` (must come first): no `~/.curlrc`. A `--location` there would follow a
    // redirect to another host and take the custom token header along; a proxy or
    // `--insecure` there would decide where the token goes. HTTPS only, no redirects.
    // The host may be mistyped or hostile, so its answer is capped (a user record is a few KB).
    // curl before 8.4 ignores that if the size is not announced; then `proc` stops it.
    let out = proc::run(
        &curl,
        &["-q", "--proto", "=https", "--max-redirs", "0", "-sS", "--max-time", "20", "--max-filesize", "1048576", "-H", "@-", "-H", "Accept: application/json", "-w", "\n%header{x-oauth-scopes}\n%{http_code}", &url],
        Some(input.as_bytes()),
        Duration::from_secs(25),
    );
    wipe(&mut input);
    let out = out?;
    if !out.success() {
        let err = redact(&out.combined(), token);
        return Err(format!("{host} cannot be reached\nhanko could not check the token. Nothing was changed.{DETAILS}{err}"));
    }
    Ok(redact(&proc::strip_ansi(&out.stdout), token))
}

/// What [`ask_server`] returns, in its parts: body, permissions, HTTP status.
fn parts(out: &str) -> (&str, &str, u16) {
    let mut parts = out.rsplitn(3, '\n').map(str::trim);
    let mut next = || parts.next().unwrap_or("");
    let (code, scopes, body) = (next(), next(), next());
    (body, scopes, code.parse().unwrap_or(0))
}

/// The name of the account in the server's answer.
fn login_in(forge: Forge, body: &str) -> Option<String> {
    let field = if forge == Forge::Gitlab { "username" } else { "login" };
    let login = serde_json::from_str::<serde_json::Value>(body).ok()?.get(field)?.as_str()?.to_string();
    validate_login(&login).is_ok().then_some(login)
}

/// curl's output for `check_token`: body, then the `X-OAuth-Scopes` header
/// (GitHub classic tokens only), then the HTTP status.
pub fn parse_token_check(forge: Forge, host: &str, out: &str) -> Result<TokenInfo, String> {
    let (body, scopes, code) = parts(out);
    if code != 200 {
        return Err(match forge {
            Forge::Gitlab => glab::rejection_message(host, code, body),
            Forge::Github => gh::rejection_message(host, code, body),
        });
    }
    let login = login_in(forge, body)
        .ok_or_else(|| format!("Unexpected answer from {host}\nIs this really a {} server?{DETAILS}{body}", forge.label()))?;
    if forge == Forge::Github && !scopes.is_empty() {
        let have: Vec<&str> = scopes.split(',').map(str::trim).collect();
        // GitHub names only the widest permission, which includes the others.
        let wider = have.contains(&"write:org") || have.contains(&"admin:org");
        let missing: Vec<&str> = ["repo", "read:org"].into_iter().filter(|s| !have.contains(s) && !(*s == "read:org" && wider)).collect();
        if !missing.is_empty() {
            return Err(format!(
                "The token is missing permissions: {}\ngh needs repo and read:org. Nothing was saved or changed.{DETAILS}Scopes of the token: {scopes}",
                missing.join(", ")
            ));
        }
    }
    Ok(TokenInfo { login, scopes: if forge == Forge::Github { scope_names(scopes.split(',')) } else { None } })
}

/// Names of permissions, separated by commas. They become a part of an address. A token has digits or capital letters.
pub fn are_scopes(list: &str) -> bool {
    !list.is_empty() && list.len() < 500 && list.split(',').all(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_lowercase() || "_:".contains(c)))
}

pub fn open_token_page(forge: Forge, host: &str, scopes: &str) -> Result<(), String> {
    let open = paths::resolve_bin("open")?;
    let url = forge.token_page_url(host, scopes);
    let out = proc::run(&open, &[&url], None, Duration::from_secs(10))?;
    if out.success() { Ok(()) } else { Err(format!("Could not open the browser: {}", out.combined())) }
}

// ---- shared helpers for the CLI modules ----

/// Overwrites a secret with zeros. Volatile, because the compiler may drop plain writes to
/// memory that is freed right afterwards.
pub fn wipe(s: &mut String) {
    // SAFETY: zero bytes are valid UTF-8.
    wipe_bytes(unsafe { s.as_bytes_mut() });
    s.clear();
}

pub fn wipe_bytes(bytes: &mut [u8]) {
    for b in bytes {
        // SAFETY: `b` is a valid, exclusive reference.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

pub fn redact(text: &str, token: &str) -> String {
    if token.len() >= 4 { text.replace(token, "***") } else { text.to_string() }
}

pub fn validate_token(token: &str) -> Result<(), String> {
    if token.is_empty() {
        return Err("The token is missing".into());
    }
    if token.len() > 1024 || token.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("The token contains invalid characters".into());
    }
    Ok(())
}

pub fn validate_login(user: &str) -> Result<(), String> {
    let ok = !user.is_empty()
        && user.len() <= 100
        && !user.starts_with('-')
        && user.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok { Ok(()) } else { Err(format!("Invalid user name: {:?}", proc::short(user, 40))) }
}

/// Separates the user-facing message of an error from technical details
/// (CLI output) that the UI folds away and offers to copy.
pub const DETAILS: &str = "\n\n--- Details ---\n";

/// Removes `key`'s block from a YAML file, line by line so comments and
/// formatting survive: below the top-level `parent:` key, or at the top level
/// with `None`. `None` if the key isn't there. Upper and lower case do not count, as in the names of servers.
pub fn without_yaml_key(text: &str, parent: Option<&str>, key: &str) -> Option<String> {
    let indent = |l: &str| l.len() - l.trim_start().len();
    let lines: Vec<&str> = text.lines().collect();
    let first = match parent {
        Some(p) => lines.iter().position(|l| l.trim_end() == format!("{p}:"))? + 1,
        None => 0,
    };
    let is_key = |l: &str| [format!("{key}:"), format!("\"{key}\":"), format!("'{key}':")].iter().any(|k| l.trim().eq_ignore_ascii_case(k));
    let mut start = None;
    let mut child = None;
    for (i, l) in lines.iter().enumerate().skip(first) {
        if l.trim().is_empty() || l.trim_start().starts_with('#') {
            continue;
        }
        if parent.is_some() && indent(l) == 0 {
            break; // end of `parent:`
        }
        if indent(l) == *child.get_or_insert(indent(l)) && is_key(l) {
            start = Some(i);
            break;
        }
    }
    let (start, child) = (start?, child?);
    let end = lines[start + 1..]
        .iter()
        .position(|l| !l.trim().is_empty() && indent(l) <= child)
        .map_or(lines.len(), |p| start + 1 + p);
    let mut out: Vec<&str> = lines[..start].to_vec();
    out.extend_from_slice(&lines[end..]);
    let mut s = out.join("\n");
    if text.ends_with('\n') && !s.is_empty() {
        s.push('\n');
    }
    Some(s)
}

/// Drops `host` from YAML config files (no keychain access), keeping each
/// file's permissions.
pub fn forget_host(files: &[PathBuf], parent: Option<&str>, host: &str) -> Result<(), String> {
    for file in files {
        let Ok(text) = std::fs::read_to_string(file) else { continue };
        if let Some(new) = without_yaml_key(&text, parent, host) {
            crate::fsutil::write_atomic(file, new.as_bytes())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permissions_are_named_and_unknown_ones_change_nothing() {
        let names = |s: &str| scope_names(s.split(','));
        let list = |s: &[&str]| Some(s.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(names("repo, read:org"), list(&["repo", "read:org"]));
        for odd in ["", " , ", "granular", "api, \u{1b}[31m", "api, two words"] {
            assert_eq!(names(odd), None, "{odd:?}");
        }
        for (scopes, push) in [(&["api"][..], true), (&["read_user", "write_repository"], true), (&["read_api", "read_repository"], false), (&["read_user"], false)] {
            let scopes = list(scopes).unwrap();
            assert_eq!(can_push(Forge::Gitlab, Some(&scopes)), push, "{scopes:?}");
            assert_eq!(permissions_note(Forge::Gitlab, &scopes).ends_with(" (read only)"), !push);
        }
        assert!(can_push(Forge::Gitlab, None));
        assert_eq!(permissions_note(Forge::Github, &names("repo,gist").unwrap()), "Permissions of the token: repo, gist");
    }

    #[test]
    fn token_and_login_validation() {
        assert!(validate_token("glpat-abc_DEF").is_ok());
        assert!(validate_token("").is_err());
        assert!(validate_token("a b").is_err());
        assert_eq!(redact("bad token glpat-secret", "glpat-secret"), "bad token ***");
        assert!(validate_login("timosg").is_ok());
        assert!(validate_login("--user=x").is_err());
        assert!(validate_login("a b").is_err());
    }

    #[test]
    fn removes_yaml_blocks() {
        let cfg = "git_protocol: ssh\nhosts:\n    gitlab.com:\n        # comment\n        token:\n        api_host: gitlab.com\n    git.example.org:\n        git_protocol: ssh\n        custom_headers: []\n    other.org:\n        token:\nlast_key: x\n";
        assert_eq!(
            without_yaml_key(cfg, Some("hosts"), "git.example.org").unwrap(),
            "git_protocol: ssh\nhosts:\n    gitlab.com:\n        # comment\n        token:\n        api_host: gitlab.com\n    other.org:\n        token:\nlast_key: x\n"
        );
        assert_eq!(
            without_yaml_key(cfg, Some("hosts"), "other.org").unwrap(),
            "git_protocol: ssh\nhosts:\n    gitlab.com:\n        # comment\n        token:\n        api_host: gitlab.com\n    git.example.org:\n        git_protocol: ssh\n        custom_headers: []\nlast_key: x\n"
        );
        assert_eq!(without_yaml_key("hosts:\n    GitLab.com:\n        git_protocol: ssh\n    x.y:\n", Some("hosts"), "gitlab.com").unwrap(), "hosts:\n    x.y:\n");
        assert!(without_yaml_key(cfg, Some("hosts"), "example.org").is_none());
        assert!(without_yaml_key(cfg, Some("hosts"), "api_host").is_none());
        // gh's hosts.yml: hosts at the top level.
        let gh = "github.com:\n    users:\n        timosg:\n    git_protocol: ssh\n    user: timosg\nghe.example.org:\n    user: w\n";
        assert_eq!(without_yaml_key(gh, None, "github.com").unwrap(), "ghe.example.org:\n    user: w\n");
        assert_eq!(without_yaml_key(gh, None, "ghe.example.org").unwrap(), "github.com:\n    users:\n        timosg:\n    git_protocol: ssh\n    user: timosg\n");
        assert_eq!(without_yaml_key("github.com:\n    user: x\n", None, "github.com").unwrap(), "");
        assert!(without_yaml_key(gh, None, "timosg").is_none());
    }

    #[test]
    fn checks_token_answers() {
        let ok = "{\"id\":1,\"username\":\"max.muster\"}\n\n200";
        assert_eq!(parse_token_check(Forge::Gitlab, "git.x.de", ok).unwrap().login, "max.muster");
        let gh_ok = "{\"login\":\"timosg\"}\nrepo, read:org, gist\n200";
        assert_eq!(parse_token_check(Forge::Github, "github.com", gh_ok).unwrap().login, "timosg");
        for wider in ["admin:org, repo", "repo, write:org"] {
            assert!(parse_token_check(Forge::Github, "github.com", &format!("{{\"login\":\"x\"}}\n{wider}\n200")).is_ok(), "{wider}");
        }
        // Fine-grained GitHub tokens send no scopes header.
        assert!(parse_token_check(Forge::Github, "github.com", "{\"login\":\"x\"}\n\n200").is_ok());
        let e = parse_token_check(Forge::Github, "github.com", "{\"login\":\"x\"}\nrepo, gist\n200").unwrap_err();
        assert!(e.starts_with("The token is missing permissions: read:org\n"), "{e}");
        let e = parse_token_check(Forge::Github, "github.com", "{\"message\":\"Bad credentials\"}\n\n401").unwrap_err();
        assert!(e.starts_with("github.com does not know this token"), "{e}");
        let e = parse_token_check(Forge::Gitlab, "git.x.de", "<html>\n\n200").unwrap_err();
        assert!(e.starts_with("Unexpected answer from git.x.de"), "{e}");
    }

    #[test]
    fn only_githubs_cloud() {
        for (forge, host, ok) in [(Forge::Github, "github.com", true), (Forge::Github, "acme.ghe.com", true), (Forge::Github, "git.x.de", false), (Forge::Github, "xghe.com", false), (Forge::Gitlab, "git.x.de", true)] {
            assert_eq!(check_supported(forge, host).is_ok(), ok, "{host}");
        }
    }

    #[test]
    fn urls() {
        assert!(Forge::Github.token_page_url("github.com", "").starts_with("https://github.com/settings/tokens/new?"));
        assert!(Forge::Github.token_page_url("github.com", "gist,workflow").ends_with("&scopes=repo,read:org,gist,workflow"));
        assert!(Forge::Gitlab.token_page_url("git.x.de", "").starts_with("https://git.x.de/-/user_settings/"));
    }
}
