//! Path helpers: `~` expansion and binary resolution.
//!
//! GUI apps on macOS do not inherit the login shell's `PATH`, so external
//! tools are looked up in a fixed list of well-known locations.

use std::path::{Path, PathBuf};

/// The app's identifier; its data folder holds profiles.json and the glab/gh configs.
pub const APP_ID: &str = "io.github.timosg.hanko";

const BIN_DIRS: &[&str] = &["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"];

pub fn home_dir() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is not set".to_string())
}

/// hanko's data folder, the same one for CLI and window:
/// `~/Library/Application Support/io.github.timosg.hanko`. `HANKO_DATA_DIR` overrides it (tests).
pub fn data_dir() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os("HANKO_DATA_DIR").filter(|d| !d.is_empty()) {
        // External tools run in another folder (see `proc::run_env`).
        return std::path::absolute(&dir).map_err(|e| format!("HANKO_DATA_DIR: {e}"));
    }
    Ok(usual_data_dir(&home_dir()?))
}

fn usual_data_dir(home: &Path) -> PathBuf {
    home.join("Library/Application Support").join(APP_ID)
}

/// `dir` is the data folder of `home`, not one that `HANKO_DATA_DIR` names.
pub fn is_usual_data_dir(dir: &Path, home: &Path) -> bool {
    dir == usual_data_dir(home)
}

/// Expands a leading `~` or `~/` to the home directory. Other paths are
/// returned unchanged (`~user` is not supported).
pub fn expand_tilde(path: &str) -> Result<PathBuf, String> {
    expand_tilde_with(path, &home_dir()?)
}

pub fn expand_tilde_with(path: &str, home: &Path) -> Result<PathBuf, String> {
    if path == "~" {
        Ok(home.to_path_buf())
    } else if let Some(rest) = path.strip_prefix("~/") {
        Ok(home.join(rest))
    } else if path.starts_with('~') {
        Err(format!("This path is not supported: {path}"))
    } else {
        Ok(PathBuf::from(path))
    }
}

/// A path as an argument in a command hanko suggests, quoted if a shell would split or read it.
/// Also `~/…`: hanko expands that itself. `PATH`, to be filled in, if there is no [`command_arg`].
pub fn shell_arg(path: &str) -> String {
    command_arg(path).unwrap_or_else(|| "PATH".into())
}

/// As [`shell_arg`], but `None` if the text cannot be shown as it is, for example with invisible
/// characters: the command would name another path.
pub fn command_arg(path: &str) -> Option<String> {
    if crate::proc::one_line(path) != path {
        return None;
    }
    Some(if path.chars().all(|c| c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+' | '@' | '~' | ':')) {
        path.to_string()
    } else {
        format!("'{}'", path.replace('\'', r"'\''"))
    })
}

/// Turns an absolute path below `home` into `~/...`; everything else stays.
pub fn contract_tilde_with(path: &str, home: &Path) -> String {
    let home_str = home.to_string_lossy();
    let home_str = home_str.trim_end_matches('/');
    if path == home_str {
        "~".to_string()
    } else if let Some(rest) = path.strip_prefix(&format!("{home_str}/")) {
        format!("~/{rest}")
    } else {
        path.to_string()
    }
}

/// The last part of a folder's path, which the overview shows as its name.
pub fn leaf(dir: &str) -> &str {
    dir.trim_end_matches('/').rsplit('/').next().unwrap_or(dir)
}

/// `~/…` or an absolute path with `.`, `..` and repeated `/` resolved lexically, then
/// contracted to `~/…` again where possible. Relative paths and `~user` stay unchanged
/// (the caller rejects them). Keeps a trailing `/`. Git compares `gitdir:` rules with
/// the real path, so `~/code/./x` would never match.
pub fn tidy_with(path: &str, home: &Path) -> String {
    let Ok(abs) = expand_tilde_with(path, home) else { return path.to_string() };
    let abs = abs.to_string_lossy();
    if !abs.starts_with('/') {
        return path.to_string();
    }
    let mut parts: Vec<&str> = vec![];
    for part in abs.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    let mut out = format!("/{}", parts.join("/"));
    if abs.ends_with('/') && out != "/" {
        out.push('/');
    }
    contract_tilde_with(&out, home)
}

/// `path` (`~/…` or absolute) with the names spelled as they are on the disk. macOS finds `Büro`
/// whether `ü` is one character or `u` and a mark, and `code` as `Code`, but git compares `gitdir:`
/// rules byte by byte. Symlinks and what does not exist stay as they are.
pub fn as_on_disk(path: &str, home: &Path) -> String {
    use std::os::unix::fs::MetadataExt;
    let Ok(abs) = expand_tilde_with(path, home) else { return path.to_string() };
    // The home folder counts as written: git and hanko both take it from `HOME`.
    let (mut out, below) = match abs.strip_prefix(home) {
        Ok(below) => (home.to_path_buf(), below),
        Err(_) => (PathBuf::new(), abs.as_path()),
    };
    for part in below.components() {
        let name = part.as_os_str();
        let spelled = (|| {
            let wanted = std::fs::symlink_metadata(out.join(name)).ok()?;
            if !wanted.is_symlink() {
                // The system knows the name, without a look at everything next to it.
                return Some(std::fs::canonicalize(out.join(name)).ok()?.file_name()?.to_os_string());
            }
            let names: Vec<_> = std::fs::read_dir(&out).ok()?.filter_map(Result::ok).collect();
            if names.iter().any(|e| e.file_name() == name) {
                return None;
            }
            // Same file under another name: only the spelling differs.
            names.into_iter().find(|e| e.path().symlink_metadata().is_ok_and(|m| (m.dev(), m.ino()) == (wanted.dev(), wanted.ino()))).map(|e| e.file_name())
        })();
        out.push(spelled.as_deref().unwrap_or(name));
    }
    let mut out = out.to_string_lossy().into_owned();
    if path.ends_with('/') && !out.ends_with('/') {
        out.push('/');
    }
    contract_tilde_with(&out, home)
}

/// Absolute, with symlinks resolved up to the deepest part that exists
/// (`/var/…` and `/private/var/…` compare equal even for a folder not created yet).
/// Relative paths count from the current directory.
pub fn real_dir(path: &str, home: &Path) -> Option<PathBuf> {
    let expanded = expand_tilde_with(path, home).ok()?;
    let abs = if expanded.is_absolute() { expanded } else { std::env::current_dir().ok()?.join(expanded) };
    let mut rest = vec![];
    let mut base = abs.as_path();
    loop {
        if let Ok(real) = std::fs::canonicalize(base) {
            return Some(rest.iter().rev().fold(real, |acc: PathBuf, part| acc.join(part)));
        }
        rest.push(base.file_name()?.to_owned());
        base = base.parent()?;
    }
}

/// `dir` (`~/…/` or absolute) with symlinks resolved, in the same form, if it has any. Git compares
/// `gitdir:` rules with the real path, and with the one through a link only right after `cd`.
pub fn behind_link(dir: &str, home: &Path) -> Option<String> {
    let dir = as_on_disk(&tidy_with(dir.trim(), home), home);
    let abs = expand_tilde_with(&dir, home).ok().filter(|d| d.is_absolute())?;
    let real = real_dir(&abs.to_string_lossy(), home)?;
    let real_home = real_dir(&home.to_string_lossy(), home)?;
    let real = contract_tilde_with(&real.to_string_lossy(), &real_home);
    (real != dir.trim_end_matches('/')).then(|| format!("{real}/"))
}

/// Where a folder is, as written and as it really is. Git goes by the real path, but right after `cd`
/// through a link also by the written one, so a rule for one spelling can meet a rule for the other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    written: PathBuf,
    real: PathBuf,
    direct: bool,
}

impl Place {
    pub fn of(dir: &str, home: &Path) -> Self {
        let written = expand_tilde_with(dir, home).unwrap_or_else(|_| dir.into());
        // A relative pattern of git's does not count from the current folder.
        let real = Some(&written).filter(|w| w.is_absolute()).and_then(|w| real_dir(&w.to_string_lossy(), home));
        let real = real.unwrap_or_else(|| written.clone());
        // git knows where the home folder really is.
        let for_git = written.strip_prefix(home).ok().and_then(|rest| Some(home.canonicalize().ok()?.join(rest)));
        Self { direct: for_git.as_ref().unwrap_or(&written) == &real, real, written }
    }

    pub fn is_same(&self, other: &Self) -> bool {
        self.real == other.real
    }

    /// Written as it really is. Git always applies such a rule; one through a link only right after `cd`
    /// through that link.
    pub fn is_direct(&self) -> bool {
        self.direct
    }

    /// The same folder as `outer` or inside it. What is only written like that does not count if it
    /// is really the other way round.
    pub fn is_within(&self, outer: &Self) -> bool {
        self.real.starts_with(&outer.real) || self.written.starts_with(&outer.written) && !outer.real.starts_with(&self.real)
    }
}

/// Homebrew keeps every version in its own folder and deletes the old one on upgrade:
/// `<prefix>/Cellar/hanko/0.1.0/bin/hanko` becomes `<prefix>/opt/hanko/bin/hanko`, which
/// always leads to the current one. Other paths, or if that link is missing, stay unchanged.
pub fn upgrade_safe(exe: PathBuf) -> PathBuf {
    let parts: Vec<_> = exe.components().collect();
    let Some(i) = parts.iter().position(|c| c.as_os_str() == "Cellar") else { return exe };
    if parts.len() < i + 4 {
        return exe;
    }
    let stable: PathBuf = parts[..i].iter().map(|c| c.as_os_str()).chain(["opt".as_ref(), parts[i + 1].as_os_str()]).chain(parts[i + 3..].iter().map(|c| c.as_os_str())).collect();
    if std::fs::canonicalize(&stable).is_ok_and(|p| p == exe) { stable } else { exe }
}

/// Where the wrappers look for the real gh or glab, as [`resolve_bin`] does.
pub(crate) fn places(name: &str) -> Vec<PathBuf> {
    #[cfg(debug_assertions)]
    if let Some(dir) = std::env::var_os("HANKO_TEST_BIN") {
        return vec![Path::new(&dir).join(name)];
    }
    BIN_DIRS.iter().map(|dir| Path::new(dir).join(name)).collect()
}

/// Finds an executable in the well-known directories.
pub fn resolve_bin(name: &str) -> Result<PathBuf, String> {
    // Tests only: stand-ins for gh, glab and curl. Never in a release build: they get tokens.
    #[cfg(debug_assertions)]
    if let Some(p) = std::env::var_os("HANKO_TEST_BIN").map(|dir| Path::new(&dir).join(name)).filter(|p| is_executable(p)) {
        return Ok(p);
    }
    BIN_DIRS
        .iter()
        .map(|dir| Path::new(dir).join(name))
        .find(|p| is_executable(p))
        .ok_or_else(|| {
            let install = if matches!(name, "gh" | "glab") { format!("\nInstall it with `brew install {name}`.") } else { String::new() };
            format!("`{name}` not found (looked in {}){install}", BIN_DIRS.join(", "))
        })
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn homebrew_binaries_are_linked_through_opt() {
        let tmp = tempfile::tempdir().unwrap();
        let prefix = tmp.path().canonicalize().unwrap();
        let exe = prefix.join("Cellar/hanko/0.1.0/bin/hanko");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "").unwrap();
        // Without the `opt` link the real path is the only one that works.
        assert_eq!(upgrade_safe(exe.clone()), exe);
        std::fs::create_dir(prefix.join("opt")).unwrap();
        std::os::unix::fs::symlink("../Cellar/hanko/0.1.0", prefix.join("opt/hanko")).unwrap();
        assert_eq!(upgrade_safe(exe), prefix.join("opt/hanko/bin/hanko"));
        for other in ["/Users/me/.local/bin/hanko", "/x/Cellar/hanko"] {
            assert_eq!(upgrade_safe(other.into()), PathBuf::from(other));
        }
    }

    #[test]
    fn expands_tilde() {
        let home = Path::new("/Users/me");
        assert_eq!(expand_tilde_with("~", home).unwrap(), PathBuf::from("/Users/me"));
        assert_eq!(
            expand_tilde_with("~/code/x/", home).unwrap(),
            PathBuf::from("/Users/me/code/x/")
        );
        assert_eq!(expand_tilde_with("/abs", home).unwrap(), PathBuf::from("/abs"));
        assert!(expand_tilde_with("~other/x", home).is_err());
    }

    #[test]
    fn tidies_paths() {
        let home = Path::new("/Users/me");
        assert_eq!(tidy_with("/Users/me/code/./firma/", home), "~/code/firma/");
        assert_eq!(tidy_with("~/code//a/../b", home), "~/code/b");
        assert_eq!(tidy_with("~/../other/x/", home), "/Users/other/x/");
        assert_eq!(tidy_with("/../..", home), "/");
        assert_eq!(tidy_with("relative/x", home), "relative/x");
        assert_eq!(tidy_with("~x/y", home), "~x/y");
    }

    #[test]
    fn suggested_commands_are_quoted_when_needed() {
        assert_eq!(shell_arg("~/code/x/"), "~/code/x/");
        assert_eq!(shell_arg("~/Meine Projekte/"), "'~/Meine Projekte/'");
        assert_eq!(shell_arg("~/it's/"), r"'~/it'\''s/'");
        // Cleaned, it would be another folder.
        for hidden in ["~/a\u{200e}/", "~/a\u{200b}/", "~/a\u{7}/", "~/a\nb/"] {
            assert_eq!((command_arg(hidden), shell_arg(hidden)), (None, "PATH".into()), "{hidden:?}");
        }
    }

    #[test]
    fn contracts_tilde() {
        let home = Path::new("/Users/me");
        assert_eq!(contract_tilde_with("/Users/me/code/", home), "~/code/");
        assert_eq!(contract_tilde_with("/Users/meow/code/", home), "/Users/meow/code/");
        assert_eq!(contract_tilde_with("/opt/x", home), "/opt/x");
    }
}
