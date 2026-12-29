//! hanko's own keychain entries: one GitHub token per folder.
//!
//! gh keeps one token per server and account in the keychain, shared by every
//! config directory. That allows only one token per GitHub account, but
//! organisations often need their own (fine-grained tokens belong to one
//! organisation, SSO approval is per token). So a folder's GitHub token lives
//! in its own entry (service `hanko-gh`, account = profile id), and hanko and
//! the `gh` wrapper hand it to gh as `GH_TOKEN`.
//!
//! All access goes through `/usr/bin/security`, the way gh itself does it: the
//! entry trusts that tool, so the wrapper reads it without a prompt. The token
//! is written through `security -i` on stdin, never as an argument.

use crate::{forge, profiles, proc};
use std::path::Path;
use std::time::Duration;

pub const SERVICE: &str = "hanko-gh";
pub const SECURITY: &str = "/usr/bin/security";

/// Exit code of `security` if there is no such entry (errSecItemNotFound), also in a locked keychain.
pub const MISSING: i32 = 44;
/// `security` ends with this (errSecInteractionNotAllowed) if it would have to ask for the password
/// of the keychain and cannot, for example over SSH.
pub const LOCKED: i32 = 36;
pub const LOCKED_HINT: &str = "The keychain is locked, for example because you are connected over SSH. To unlock it: security unlock-keychain";

/// Tests only: a separate keychain file instead of the login keychain.
pub fn keychain_override() -> Option<String> {
    std::env::var("HANKO_KEYCHAIN").ok().filter(|k| !k.is_empty())
}

fn account(profile_id: &str) -> Result<&str, String> {
    if profiles::is_valid_id(profile_id) { Ok(profile_id) } else { Err(format!("Invalid profile ID {profile_id:?}")) }
}

fn args<'a>(base: &[&'a str], keychain: &'a Option<String>) -> Vec<&'a str> {
    let mut v = base.to_vec();
    if let Some(k) = keychain {
        v.push(k);
    }
    v
}

/// Stores (or replaces) the folder's token. `label` is what Keychain Access shows.
pub fn store(profile_id: &str, label: &str, token: &str) -> Result<(), String> {
    forge::validate_token(token)?;
    // `find-generic-password -w` prints anything else as hex.
    if !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("The token contains invalid characters".into());
    }
    let acct = account(profile_id)?;
    if label.chars().any(|c| matches!(c, '"' | '\\') || c.is_control()) {
        return Err("Invalid label for the keychain".into());
    }
    let keychain = keychain_override().map_or(String::new(), |k| format!(" \"{}\"", k.replace(['"', '\\'], "")));
    let start = format!("add-generic-password -U -s {SERVICE} -a {acct} -l \"{label}\" -X ");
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
pub fn read(profile_id: &str) -> Result<Option<String>, String> {
    let acct = account(profile_id)?;
    let k = keychain_override();
    let mut out = proc::run(Path::new(SECURITY), &args(&["find-generic-password", "-s", SERVICE, "-a", acct, "-w"], &k), None, Duration::from_secs(20))?;
    match out.code {
        Some(0) if !out.timed_out => {
            let token = out.stdout.trim().to_string();
            forge::wipe(&mut out.stdout);
            Ok((!token.is_empty()).then_some(token))
        }
        Some(MISSING) => Ok(None),
        Some(LOCKED) => Err(LOCKED_HINT.replacen(". ", "\n", 1)),
        _ => Err(format!("Could not read the keychain: {}", out.stderr.trim())),
    }
}

/// The folder has a token (without reading it).
pub fn exists(profile_id: &str) -> Result<bool, String> {
    let acct = account(profile_id)?;
    let k = keychain_override();
    let out = proc::run(Path::new(SECURITY), &args(&["find-generic-password", "-s", SERVICE, "-a", acct], &k), None, Duration::from_secs(20))?;
    match out.code {
        Some(0) if !out.timed_out => Ok(true),
        Some(MISSING) => Ok(false),
        _ => Err(format!("Could not read the keychain: {}", out.stderr.trim())),
    }
}

/// Deletes the folder's token. `false` if there was none.
pub fn delete(profile_id: &str) -> Result<bool, String> {
    let acct = account(profile_id)?;
    let k = keychain_override();
    let out = proc::run(Path::new(SECURITY), &args(&["delete-generic-password", "-s", SERVICE, "-a", acct], &k), None, Duration::from_secs(20))?;
    match out.code {
        Some(0) if !out.timed_out => Ok(true),
        Some(MISSING) => Ok(false),
        _ => Err(format!("Could not delete the token from the keychain: {}", out.stderr.trim())),
    }
}

/// Environment that hands a folder's token to gh, which sends it to GitHub's cloud only.
pub fn gh_env(token: &str) -> proc::Env {
    vec![("GH_TOKEN", Some(token.into()))]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_bad_ids() {
        assert!(read("../x").is_err());
        assert!(store("a b", "x", "tok").is_err());
        assert!(store("abc", "x\"y", "tok").is_err());
    }
}
