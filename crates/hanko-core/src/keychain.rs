//! hanko's own keychain entries: one token per folder.
//!
//! gh keeps one token per server and account in the keychain, and glab one per server, whatever the configuration.
//! But folders often need their own: two accounts on one server, or one token per organization
//! (fine-grained tokens belong to one, SSO approval is per token). So the token of a folder lives
//! in its own entry (service `hanko-gh` or `hanko-glab`, account = profile id), and hanko hands it to gh
//! and glab in a variable, see [`crate::wrapper`].
//!
//! All access goes through `/usr/bin/security`, the way gh itself does it: the
//! entry trusts that tool, so there is no prompt. The token
//! is written through `security -i` on stdin, never as an argument.

use crate::forge::{self, Forge};
use crate::profiles::{self, Profile};
use crate::proc;
use std::path::Path;
use std::time::Duration;

const SECURITY: &str = "/usr/bin/security";

/// Exit code of `security` if there is no such entry (errSecItemNotFound), also in a locked keychain.
const MISSING: i32 = 44;
/// `security` ends with this (errSecInteractionNotAllowed) if it would have to ask for the password
/// of the keychain and cannot, for example over SSH.
const LOCKED: i32 = 36;
const LOCKED_HINT: &str = "The keychain is locked, for example because you are connected over SSH\nTo unlock it: security unlock-keychain";

/// Tests only: a separate keychain file instead of the login keychain.
fn keychain_override() -> Option<String> {
    std::env::var("HANKO_KEYCHAIN").ok().filter(|k| !k.is_empty())
}

/// Two services: a version of hanko that only knows `hanko-gh` must never take a GitLab token for one of GitHub.
fn service(forge: Forge) -> &'static str {
    match forge {
        Forge::Github => "hanko-gh",
        Forge::Gitlab => "hanko-glab",
    }
}

/// The account of the entry. For GitLab, it has the server in it, so a token is never found for another one. That could happen if the app of
/// hanko 0.7 is still open after an update: it changes the server of a folder, but does not know this entry.
/// GitHub entries are from before that, and every version of hanko deletes them when the server changes.
fn account(forge: Forge, host: &str, profile_id: &str) -> Result<String, String> {
    if !profiles::is_valid_id(profile_id) || !profiles::is_valid_host(host) {
        return Err(format!("Invalid folder {profile_id:?} on {host:?}"));
    }
    Ok(if forge == Forge::Gitlab { format!("{profile_id}@{host}") } else { profile_id.into() })
}

fn args<'a>(base: &[&'a str], keychain: &'a Option<String>) -> Vec<&'a str> {
    let mut v = base.to_vec();
    if let Some(k) = keychain {
        v.push(k);
    }
    v
}

/// The label for the token of `p`, which belongs to the account `user`.
pub fn label(p: &Profile, user: &str) -> String {
    let who = if user.is_empty() { String::new() } else { format!("{user}@") };
    format!("hanko: {} token for {} ({who}{})", p.forge.map_or("", Forge::label), p.name, p.forge_host.as_deref().unwrap_or("?"))
}

/// Stores (or replaces) the folder's token. `label` is what Keychain Access shows.
pub fn store(forge: Forge, host: &str, profile_id: &str, label: &str, token: &str) -> Result<(), String> {
    forge::validate_token(token)?;
    // `find-generic-password -w` prints anything else as hex.
    if !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("The token contains invalid characters".into());
    }
    let acct = account(forge, host, profile_id)?;
    if label.chars().any(|c| matches!(c, '"' | '\\') || c.is_control()) {
        return Err("Invalid label for the keychain".into());
    }
    let keychain = keychain_override().map_or(String::new(), |k| format!(" \"{}\"", k.replace(['"', '\\'], "")));
    let start = format!("add-generic-password -U -s {} -a {acct} -l \"{label}\" -X ", service(forge));
    // With all their space from the start: a string that grows leaves a copy behind that nobody wipes.
    let mut hex = String::with_capacity(token.len() * 2);
    token.bytes().flat_map(|b| [b >> 4, b & 15]).for_each(|d| hex.push(char::from(b"0123456789abcdef"[usize::from(d)])));
    let mut line = String::with_capacity(start.len() + hex.len() + keychain.len() + 1);
    [&start, &hex, &keychain, "\n"].into_iter().for_each(|part| line.push_str(part));
    let out = proc::run(Path::new(SECURITY), &["-i"], Some(line.as_bytes()), Duration::from_secs(20));
    forge::wipe(&mut line);
    // `security` may repeat its input, with the token as it was in there.
    let result = match out {
        Ok(out) if out.success() => Ok(()),
        Ok(out) => Err(format!("Could not save the token in the keychain{}{}", forge::DETAILS, forge::redact(&forge::redact(&out.combined(), token), &hex))),
        Err(e) => Err(e),
    };
    forge::wipe(&mut hex);
    result
}

/// The folder's token, `None` if it has none.
pub fn read(forge: Forge, host: &str, profile_id: &str) -> Result<Option<String>, String> {
    let acct = account(forge, host, profile_id)?;
    let k = keychain_override();
    let mut out = proc::run(Path::new(SECURITY), &args(&["find-generic-password", "-s", service(forge), "-a", &acct, "-w"], &k), None, Duration::from_secs(20))?;
    match out.code {
        Some(0) if !out.timed_out => {
            let token = out.stdout.trim().to_string();
            forge::wipe(&mut out.stdout);
            Ok((!token.is_empty()).then_some(token))
        }
        Some(MISSING) => Ok(None),
        Some(LOCKED) => Err(LOCKED_HINT.into()),
        _ => Err(format!("Could not read the keychain: {}", out.stderr.trim())),
    }
}

/// The folder has a token (without reading it).
pub fn exists(forge: Forge, host: &str, profile_id: &str) -> Result<bool, String> {
    let acct = account(forge, host, profile_id)?;
    let k = keychain_override();
    let out = proc::run(Path::new(SECURITY), &args(&["find-generic-password", "-s", service(forge), "-a", &acct], &k), None, Duration::from_secs(20))?;
    match out.code {
        Some(0) if !out.timed_out => Ok(true),
        Some(MISSING) => Ok(false),
        _ => Err(format!("Could not read the keychain: {}", out.stderr.trim())),
    }
}

/// Deletes the folder's token. `false` if there was none.
pub fn delete(forge: Forge, host: &str, profile_id: &str) -> Result<bool, String> {
    let acct = account(forge, host, profile_id)?;
    let k = keychain_override();
    let out = proc::run(Path::new(SECURITY), &args(&["delete-generic-password", "-s", service(forge), "-a", &acct], &k), None, Duration::from_secs(20))?;
    match out.code {
        Some(0) if !out.timed_out => Ok(true),
        Some(MISSING) => Ok(false),
        _ => Err(format!("Could not delete the token from the keychain: {}", out.stderr.trim())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_bad_ids() {
        assert!(read(Forge::Github, "github.com", "../x").is_err() && read(Forge::Gitlab, "git.x -w", "abc").is_err());
        assert!(store(Forge::Github, "github.com", "a b", "x", "tok").is_err());
        assert!(store(Forge::Gitlab, "git.x", "abc", "x\"y", "tok").is_err());
    }
}
