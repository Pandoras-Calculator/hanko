//! SSH keys: list existing ones, generate new ed25519 keys, copy public keys.

use crate::paths;
use crate::proc;
use serde::Serialize;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SshKey {
    /// `~/.ssh/<name>`
    pub path: String,
    pub comment: Option<String>,
}

fn ssh_dir() -> Result<PathBuf, String> {
    Ok(paths::home_dir()?.join(".ssh"))
}

/// Keys in ~/.ssh: files with a matching `.pub`, or that say so in their first line. A `.pub` file alone
/// counts too: apps such as 1Password keep the private key themselves.
pub fn list_keys() -> Result<Vec<SshKey>, String> {
    let dir = ssh_dir()?;
    let Ok(entries) = fs::read_dir(&dir) else { return Ok(vec![]) };
    let mut keys: Vec<SshKey> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let pub_path = dir.join(&name).with_file_name(format!("{name}.pub"));
            if !e.path().is_file() {
                return None;
            }
            if let Some(private) = name.strip_suffix(".pub") {
                let key = if dir.join(private).exists() { None } else { read_public_key(&format!("~/.ssh/{name}")).ok() }?;
                return Some(SshKey { path: format!("~/.ssh/{name}"), comment: key.split_whitespace().nth(2).map(str::to_string) });
            }
            if !(pub_path.is_file() || is_private_key(&e.path())) {
                return None;
            }
            let comment = fs::read_to_string(&pub_path)
                .ok()
                .and_then(|s| s.split_whitespace().nth(2).map(str::to_string));
            Some(SshKey { path: format!("~/.ssh/{name}"), comment })
        })
        .collect();
    keys.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(keys)
}

/// Checks only the first line for a private key header.
fn is_private_key(path: &Path) -> bool {
    let mut start = vec![];
    let read = fs::File::open(path).and_then(|f| f.take(64).read_to_end(&mut start));
    let first = String::from_utf8_lossy(&start);
    let first = first.lines().next().unwrap_or("");
    read.is_ok() && first.starts_with("-----BEGIN ") && first.contains("PRIVATE KEY")
}

/// Whether the key file at `key_path` (`~/…` or absolute) exists, wherever it lies
/// and with or without a `.pub` file.
pub fn key_exists(key_path: &str) -> Result<bool, String> {
    let key_path = key_path.trim();
    if key_path.is_empty() {
        return Ok(false);
    }
    Ok(paths::expand_tilde(key_path)?.is_file())
}

/// The path is a public key: ssh then asks its agent for the private one, for example 1Password.
pub fn is_public(key_path: &str) -> bool {
    key_path.trim().ends_with(".pub")
}

/// `<key>.pub`, if only that file is there and not the private key.
pub fn only_public(key_path: &str) -> Option<String> {
    let public = format!("{}.pub", key_path.trim());
    (!is_public(key_path) && !key_exists(key_path).ok()? && key_exists(&public).ok()?).then_some(public)
}

/// Where the own key of a new folder goes. The window shows it too: `newKeyPath` in `src/lib/names.ts`.
pub fn new_key_path(short_name: &str) -> String {
    format!("~/.ssh/id_ed25519_{}", short_name.trim())
}

/// Generates `ssh-keygen -t ed25519 -C <email> -f <path>` without a
/// passphrase (a passphrase cannot be passed safely non-interactively).
pub fn generate(key_path: &str, email: &str) -> Result<String, String> {
    use std::os::unix::fs::PermissionsExt;
    let path = paths::expand_tilde(key_path)?;
    let dir = ssh_dir()?;
    if path.parent() != Some(dir.as_path()) {
        return Err("New keys must be directly in ~/.ssh/".into());
    }
    if is_public(key_path) {
        return Err(format!("{key_path} is the name of a public key\nPlease choose a name without .pub for the new key."));
    }
    if path.exists() {
        return Err(format!("{key_path} already exists and will not be overwritten"));
    }
    if path.with_file_name(format!("{}.pub", path.file_name().unwrap().to_string_lossy())).exists() {
        return Err(format!("{key_path}.pub already exists, but the private key {key_path} is missing\nPlease restore the private key, or rename or delete the .pub file."));
    }
    if !dir.exists() {
        fs::create_dir_all(&dir).map_err(|e| format!("Could not create ~/.ssh: {e}"))?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    }
    let keygen = paths::resolve_bin("ssh-keygen")?;
    let path_str = path.to_string_lossy();
    let out = proc::run(
        &keygen,
        &["-q", "-t", "ed25519", "-C", email, "-N", "", "-f", &path_str],
        None,
        Duration::from_secs(20),
    )?;
    if !out.success() {
        return Err(format!("ssh-keygen failed: {}", out.combined()));
    }
    read_public_key(key_path)
}

/// `SHA256:…` of a key, as ssh names it.
pub fn fingerprint(key_path: &str) -> Option<String> {
    let path = paths::expand_tilde(key_path).ok()?;
    let out = proc::run(&paths::resolve_bin("ssh-keygen").ok()?, &["-l", "-f", &path.to_string_lossy()], None, Duration::from_secs(10)).ok()?;
    out.stdout.split_whitespace().find(|w| w.starts_with("SHA256:")).map(str::to_string)
}

/// The private key needs a passphrase. Tries the empty one, so nothing is asked and nothing leaves the Mac.
pub fn has_passphrase(key_path: &str) -> bool {
    let run = || {
        let path = paths::expand_tilde(key_path)?;
        proc::run(&paths::resolve_bin("ssh-keygen")?, &["-y", "-P", "", "-f", &path.to_string_lossy()], None, Duration::from_secs(10))
    };
    run().is_ok_and(|out: proc::Output| !out.success() && out.combined().contains("passphrase"))
}

pub fn read_public_key(key_path: &str) -> Result<String, String> {
    let path = paths::expand_tilde(key_path)?;
    let name = path.file_name().ok_or("Invalid key path")?.to_string_lossy();
    let pub_path = if is_public(key_path) { path.clone() } else { path.with_file_name(format!("{name}.pub")) };
    let s = fs::read_to_string(&pub_path).map_err(|e| match (e.kind(), path.is_file()) {
        (std::io::ErrorKind::NotFound, false) => format!("The SSH key {key_path} does not exist\nPut it back, or create a new one."),
        // The private key is all that SSH needs, so this is only about showing the public one.
        (std::io::ErrorKind::NotFound, true) => format!("The public key {key_path}.pub is missing\nMake it from the private key: ssh-keygen -y -f {key_path} > {key_path}.pub"),
        _ => format!("Could not read {}: {e}", pub_path.display()),
    })?;
    let s = s.trim();
    if !s.starts_with("ssh-") && !s.starts_with("ecdsa-") && !s.starts_with("sk-") {
        return Err(format!("{} does not look like a public key", pub_path.display()));
    }
    Ok(s.to_string())
}

pub fn copy_public_key(key_path: &str) -> Result<String, String> {
    let key = read_public_key(key_path)?;
    let pbcopy = paths::resolve_bin("pbcopy")?;
    let out = proc::run(&pbcopy, &[], Some(key.as_bytes()), Duration::from_secs(5))?;
    if !out.success() {
        return Err("Could not copy to the clipboard".into());
    }
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_private_keys_without_a_pub_file() {
        let tmp = tempfile::tempdir().unwrap();
        let is_key = |text: &str| {
            fs::write(tmp.path().join("f"), text).unwrap();
            is_private_key(&tmp.path().join("f"))
        };
        assert!(is_key("-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n"));
        assert!(is_key("-----BEGIN RSA PRIVATE KEY-----\n"));
        assert!(!is_key("Host *\n  UseKeychain yes\n"));
        assert!(!is_key("-----BEGIN CERTIFICATE-----\n"));
        assert!(!is_key(""));
    }
}
