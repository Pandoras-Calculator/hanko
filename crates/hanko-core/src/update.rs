//! Is there a newer hanko, and installing it.
//!
//! The newest version is the one in the Homebrew formula, not the newest release: the formula
//! can follow a little later, and until then `hanko upgrade` would have nothing to install.
//! The request says nothing about the user or this version. The answer only ever becomes three
//! numbers; what gets installed is up to Homebrew, which checks the archive's checksum.
//!
//! The formula can also name the oldest version without a serious security problem. If this one is
//! older, the file [`BLOCKED`] stops the wrappers for gh and glab until hanko is updated.

use crate::{cliscope, fsutil, paths, proc};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

/// Remembers the last answer, in the data folder.
pub const STATE: &str = "update.json";
/// In the data folder while this version is unsafe: the oldest safe one.
pub const BLOCKED: &str = "blocked";
/// In the data folder: held while a wrapper's look runs, see [`lock`].
pub const LOCK: &str = "update.lock";
/// Set to anything: hanko never looks by itself. `hanko upgrade` still does.
pub const OPT_OUT: &str = "HANKO_NO_UPDATE_CHECK";

const FORMULA_URL: &str = "https://raw.githubusercontent.com/Pandoras-Calculator/homebrew-tap/HEAD/Formula/hanko.rb";
const FORMULA: &str = "pandoras-calculator/tap/hanko";
const DAY: u64 = 24 * 60 * 60;
/// After a failed attempt (offline): not on every call, but well before the next day.
const RETRY: u64 = 60 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version([u32; 3]);

impl Version {
    /// `1.2.3` and nothing else.
    pub fn parse(s: &str) -> Option<Self> {
        let parts: Vec<u32> = s.split('.').map(|p| p.bytes().all(|b| b.is_ascii_digit()).then(|| p.parse().ok()).flatten()).collect::<Option<_>>()?;
        Some(Self(parts.try_into().ok()?))
    }

    /// The version of this program.
    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).expect("the package version is x.y.z")
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let [a, b, c] = self.0;
        write!(f, "{a}.{b}.{c}")
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Update {
    pub current: String,
    pub latest: String,
    pub available: bool,
    /// This version has a serious security problem.
    pub security: bool,
    /// The wrappers for gh and glab are blocked, see [`cliscope::is_blocked`].
    pub blocked: bool,
    /// Installed with Homebrew, so `hanko upgrade` can do it.
    pub homebrew: bool,
    /// The release page of `latest`.
    pub url: String,
}

impl Update {
    fn new(data_dir: &Path, latest: Version, security: bool) -> Self {
        let current = Version::current();
        Self {
            current: current.to_string(),
            latest: latest.to_string(),
            available: latest > current,
            security,
            blocked: cliscope::is_blocked(data_dir),
            homebrew: Homebrew::of_this_program().is_some(),
            url: format!("https://github.com/Pandoras-Calculator/hanko/releases/tag/v{latest}"),
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct State {
    /// Seconds since 1970; ask again from then on.
    next: u64,
    latest: Option<String>,
}

impl State {
    fn read(data_dir: &Path) -> Self {
        fsutil::read_untrusted(&data_dir.join(STATE)).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    /// Further away than a day: the clock was wrong back then.
    fn is_due(&self) -> bool {
        let now = now();
        self.next <= now || self.next > now + DAY
    }
}

fn is_turned_off() -> bool {
    std::env::var_os(OPT_OUT).is_some_and(|v| !v.is_empty())
}

/// Asks now. The second value says why the wrappers could not be blocked (or freed): no reason not to update.
pub fn check(data_dir: &Path) -> Result<(Update, Result<(), String>), String> {
    let newest = fetch(Duration::from_secs(20))?;
    let blocked = note(data_dir, &newest);
    Ok((Update::new(data_dir, newest.version, newest.is_current_unsafe()), blocked))
}

/// Remembers a fresh answer. If the block fails, only for a short time, or the problem would be forgotten for a day.
/// Not for none at all: then every call of a wrapper would ask again.
fn note(data_dir: &Path, newest: &Newest) -> Result<(), String> {
    let blocked = block(data_dir, newest.minimum_safe);
    remember(data_dir, now() + if blocked.is_ok() { DAY } else { RETRY }, Some(newest.version));
    blocked
}

/// For the hint that comes along with something else: asks at most once a day, briefly, and
/// keeps quiet about errors. `None` if there is nothing newer.
pub fn hint(data_dir: &Path) -> Option<Update> {
    // Without a data folder there is nowhere to remember the answer, and hanko is not in use.
    if is_turned_off() || !data_dir.is_dir() {
        return None;
    }
    let state = State::read(data_dir);
    let latest = state.latest.as_deref().and_then(Version::parse);
    if state.is_due() {
        if let Ok(new) = fetch(Duration::from_secs(3)) {
            if let Err(e) = note(data_dir, &new) {
                eprintln!("hanko: {e}");
            }
            return Some(Update::new(data_dir, new.version, new.is_current_unsafe())).filter(|u| u.available);
        }
        remember(data_dir, now() + RETRY, latest);
    }
    Some(Update::new(data_dir, latest?, is_unsafe(data_dir))).filter(|u| u.available)
}

/// Once a day, a wrapper has hanko look for a newer version in the background: on a Mac where only scripts and coding
/// agents work, nothing else would. It must neither get a token nor hold on to anything of the caller, who may wait until
/// every copy of an output is closed. So a shell closes them all, and starts hanko's own link, never a `hanko` from `PATH`.
pub(crate) fn look_in_background(data_dir: &Path) {
    let hanko = data_dir.join("bin/hanko");
    if is_turned_off() || !hanko.exists() || !State::read(data_dir).is_due() {
        return;
    }
    let mut shell = Command::new("/bin/sh");
    shell.args(["-c", r#"("$0" shell look "$1" 3>&- 4>&- 5>&- 6>&- 7>&- 8>&- 9>&- &)"#]).arg(hanko).arg(data_dir).current_dir("/");
    for var in crate::glab::VARIABLES.iter().chain(&crate::gh::VARIABLES) {
        shell.env_remove(var);
    }
    let _ = shell.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

/// For a look that a wrapper starts: many can start at once, and only one may ask. `None` if another one is
/// at it, or if nothing can be written here: then the answer would be lost, and every call would ask again.
pub(crate) fn lock(data_dir: &Path) -> Option<File> {
    let lock = File::options().create(true).truncate(false).write(true).open(data_dir.join(LOCK)).ok()?;
    lock.try_lock().ok().map(|()| lock)
}

fn now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Best effort: without it, hanko just asks again next time.
fn remember(data_dir: &Path, next: u64, latest: Option<Version>) {
    if data_dir.is_dir() {
        let state = State { next, latest: latest.map(|v| v.to_string()) };
        let _ = fsutil::write_atomic(&data_dir.join(STATE), &serde_json::to_vec(&state).unwrap_or_default());
    }
}

/// The oldest safe version, if this one is older.
fn unsafe_below(data_dir: &Path) -> Option<Version> {
    fsutil::read_untrusted(&data_dir.join(BLOCKED)).and_then(|s| Version::parse(s.trim())).filter(|v| *v > Version::current())
}

/// The wrappers must not start gh and glab with this version. Not either if the file does not say a version.
pub(crate) fn stops_wrappers(data_dir: &Path) -> bool {
    let file = data_dir.join(BLOCKED);
    file.exists() && fsutil::read_untrusted(&file).and_then(|s| Version::parse(s.trim())).is_none_or(|oldest| oldest > Version::current())
}

/// This version has a serious security problem, as far as hanko remembers. Asks nobody.
pub fn is_unsafe(data_dir: &Path) -> bool {
    unsafe_below(data_dir).is_some()
}

/// Blocks the wrappers if this version is older than `minimum_safe`, or no longer if the formula took that back.
/// A block from before an update stays: the wrappers are still the old ones (see [`unblock`]).
fn block(data_dir: &Path, minimum_safe: Option<Version>) -> Result<(), String> {
    match minimum_safe.filter(|v| *v > Version::current()) {
        Some(v) if data_dir.is_dir() => fsutil::write_atomic(&data_dir.join(BLOCKED), v.to_string().as_bytes()),
        None if is_unsafe(data_dir) => remove_block(data_dir),
        _ => Ok(()),
    }
}

/// Tidies up the block if this version is safe. Only once the wrappers are this version's: those
/// ignore it anyway, so errors do not matter.
pub fn unblock(data_dir: &Path) {
    if !is_unsafe(data_dir) {
        let _ = remove_block(data_dir);
    }
}

fn remove_block(data_dir: &Path) -> Result<(), String> {
    let file = data_dir.join(BLOCKED);
    match std::fs::remove_file(&file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("Could not delete {}: {e}", file.display())),
        _ => Ok(()),
    }
}

/// What the formula says.
#[derive(Debug, PartialEq)]
struct Newest {
    version: Version,
    minimum_safe: Option<Version>,
}

impl Newest {
    fn is_current_unsafe(&self) -> bool {
        self.minimum_safe.is_some_and(|v| v > Version::current())
    }
}

fn fetch(timeout: Duration) -> Result<Newest, String> {
    let curl = paths::resolve_bin("curl")?;
    let secs = timeout.as_secs().to_string();
    // As in `forge::check_token`: no `~/.curlrc`, HTTPS only, no redirects, a small answer.
    let args = ["-q", "--proto", "=https", "--max-redirs", "0", "-fsS", "--max-time", &secs, "--max-filesize", "1048576", FORMULA_URL];
    let out = proc::run(&curl, &args, None, timeout + Duration::from_secs(1))?;
    if !out.success() {
        return Err(format!("Could not look up the newest version\nAre you online?{}{}", crate::forge::DETAILS, out.combined()));
    }
    read_formula(&out.stdout).ok_or_else(|| "Could not read the newest version: the Homebrew formula looks different than expected".into())
}

/// The lines `version "x.y.z"` and, if there is one, `# minimum-safe: x.y.z` of the formula (see `scripts/formula.sh`).
fn read_formula(formula: &str) -> Option<Newest> {
    let line = |start: &str, end: &str| formula.lines().find_map(|l| l.trim().strip_prefix(start)?.strip_suffix(end)).and_then(Version::parse);
    let version = line("version \"", "\"")?;
    // Newer than the newest would be a mistake, and nobody could get out of the block.
    Some(Newest { version, minimum_safe: line("# minimum-safe: ", "").filter(|v| *v <= version) })
}

/// How to delete this program after `hanko uninstall`, as a command.
pub fn remove_command(home: &Path) -> String {
    let exe = std::env::current_exe().and_then(|e| e.canonicalize()).unwrap_or_default();
    if Homebrew::of(&exe).is_some() {
        "brew uninstall hanko".into()
    } else if exe.starts_with(home.canonicalize().unwrap_or_else(|_| home.to_path_buf()).join(".cargo/bin")) {
        "cargo uninstall hanko-cli".into()
    } else {
        format!("rm {}", paths::shell_arg(&exe.to_string_lossy()))
    }
}

/// The Homebrew that installed this program.
pub struct Homebrew {
    prefix: PathBuf,
}

impl Homebrew {
    pub fn of_this_program() -> Option<Self> {
        Self::of(&std::env::current_exe().ok()?.canonicalize().ok()?)
    }

    /// From `<prefix>/Cellar/hanko/<version>/bin/hanko`. A Mac can have two Homebrews.
    fn of(exe: &Path) -> Option<Self> {
        let keg = exe.parent()?.parent()?;
        let rack = keg.parent()?;
        let cellar = rack.parent()?;
        (rack.file_name()? == "hanko" && cellar.file_name()? == "Cellar").then_some(())?;
        Some(Self { prefix: cellar.parent()?.to_path_buf() })
    }

    /// Always the installed version, also right after an upgrade.
    pub fn hanko(&self) -> PathBuf {
        self.prefix.join("opt/hanko/bin/hanko")
    }

    /// Installs `latest`. Homebrew's output goes to stderr as it comes, and it may ask something.
    pub fn upgrade(&self, latest: &str) -> Result<(), String> {
        // Homebrew looks for new formulas only once a day by itself.
        // It also fails if any other tap cannot be fetched, so whether hanko's own is up to date
        // only shows below.
        let updated = self.brew(&["update"]);
        if updated.is_err() {
            eprintln!("`brew update` reports errors. hanko tries to update anyway.");
        }
        self.brew(&["upgrade", "--formula", FORMULA])?;
        // `brew upgrade` also succeeds without doing anything, e.g. for a pinned formula.
        let installed = proc::run(&self.hanko(), &["--version"], None, Duration::from_secs(20))?;
        let installed = installed.stdout.trim().strip_prefix("hanko ").and_then(Version::parse);
        if installed.is_none() || installed < Version::parse(latest) {
            let why = match updated {
                Ok(()) => format!("Is it pinned? Then `brew unpin {FORMULA}` helps."),
                Err(_) => "`brew update` had already failed before.".into(),
            };
            return Err(format!("Homebrew did not install hanko {latest}\nThe output of Homebrew says more. {why}"));
        }
        Ok(())
    }

    fn brew(&self, args: &[&str]) -> Result<(), String> {
        let shown = format!("brew {}", args.join(" "));
        let status = Command::new(self.prefix.join("bin/brew"))
            .args(args)
            .current_dir("/")
            .env("HOMEBREW_NO_AUTO_UPDATE", "1")
            .env("HOMEBREW_NO_ENV_HINTS", "1")
            .stdout(Stdio::from(std::io::stderr()))
            .status()
            .map_err(|e| format!("{shown}: {e}"))?;
        if status.success() { Ok(()) } else { Err(format!("`{shown}` failed\nThe output of Homebrew says more.")) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        let v = |s| Version::parse(s).unwrap();
        assert!(v("0.10.0") > v("0.9.9") && v("1.0.0") > v("0.99.0") && v("0.2.0") == v("0.2.0"));
        assert_eq!(v("0.10.3").to_string(), "0.10.3");
        for bad in ["", "1.2", "1.2.3.4", "v1.2.3", "1.2.3-rc1", "1.2.+3", "1..3", "1.2.99999999999", "1.2.3\u{1b}[2J"] {
            assert_eq!(Version::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn reads_the_formula() {
        let v = |s| Version::parse(s).unwrap();
        let read = |more: &str| read_formula(&format!("class Hanko < Formula\n  desc \"x\"\n  version \"0.3.1\"\n  license \"MIT\"\n{more}"));
        let newest = |minimum_safe| Some(Newest { version: v("0.3.1"), minimum_safe });
        assert_eq!(read(""), newest(None));
        assert_eq!(read_formula("<html>"), None);
        // As the script writes it.
        assert!(include_str!("../../../scripts/formula.sh").contains("\n  # minimum-safe: $minimum_safe}"));
        assert_eq!(read("  # minimum-safe: 0.3.0\n"), newest(Some(v("0.3.0"))));
        assert_eq!(read("  # minimum-safe: 0.3.1\n"), newest(Some(v("0.3.1"))));
        for bad in ["0.3.2", "", "x", "0.3"] {
            assert_eq!(read(&format!("  # minimum-safe: {bad}\n")), newest(None), "{bad:?}");
        }
    }

    #[test]
    fn blocks_only_unsafe_versions() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(BLOCKED);
        let v = |s| Version::parse(s);
        for safe in [None, v("0.0.1"), Some(Version::current())] {
            block(dir.path(), safe).unwrap();
            assert!(!file.exists(), "{safe:?}");
        }
        block(dir.path(), v("999.0.0")).unwrap();
        assert!(file.exists() && is_unsafe(dir.path()));
        // Still unsafe: it stays. The formula took it back: it goes.
        unblock(dir.path());
        assert!(file.exists());
        block(dir.path(), None).unwrap();
        assert!(!file.exists());
        // After an update, looking is not enough: the wrappers have to be new first.
        std::fs::write(&file, env!("CARGO_PKG_VERSION")).unwrap();
        block(dir.path(), Some(Version::current())).unwrap();
        assert!(file.exists() && !is_unsafe(dir.path()));
        unblock(dir.path());
        assert!(!file.exists());
        // No data folder: nothing to block, and none appears.
        block(&dir.path().join("missing"), v("999.0.0")).unwrap();
        assert!(!dir.path().join("missing").exists());
    }

    #[test]
    fn finds_its_homebrew() {
        let of = |p: &str| Homebrew::of(Path::new(p)).map(|b| b.prefix);
        assert_eq!(of("/opt/homebrew/Cellar/hanko/0.2.0/bin/hanko"), Some("/opt/homebrew".into()));
        for other in ["/Users/me/.local/bin/hanko", "/opt/homebrew/Cellar/other/1/bin/hanko", "/hanko"] {
            assert_eq!(of(other), None, "{other}");
        }
    }

    /// Within the time remembered, the hint comes from the file alone.
    #[test]
    fn hint_uses_the_remembered_answer() {
        let dir = tempfile::tempdir().unwrap();
        let hint_for = |latest: &str| {
            remember(dir.path(), now() + 1000, Version::parse(latest));
            hint(dir.path()).map(|u| u.latest)
        };
        assert_eq!(hint_for("999.0.0"), Some("999.0.0".into()));
        assert_eq!(hint_for(env!("CARGO_PKG_VERSION")), None);
        assert_eq!(hint_for("0.0.1"), None);
        assert!(hint(&dir.path().join("missing")).is_none());
    }
}
