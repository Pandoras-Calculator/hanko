//! glab/gh logins per folder instead of globally.
//!
//! Every folder gets its own glab/gh config directory below hanko's data
//! folder (`cli/<profile-id>/<gh|glab>`). Tokens stay where glab and gh put
//! them, in the macOS keychain; these directories hold no secrets.
//!
//! In the terminal, small wrapper scripts (`bin/gh`, `bin/glab`) pick the
//! directory from the current folder via `folders.tsv` and then run the real
//! binary. In a git worktree the main repo's folder counts, wherever the worktree is, as it
//! does for git's own `gitdir:` rules. Outside all folders they use an empty directory, so there is no
//! login at all. `bin/hanko` links to the hanko binary itself, so the CLI comes along.
//! Links in `~/.local/bin` bring them into `PATH`, no shell file is touched. Where that folder
//! does not come first, a marked `PATH` line in the shell files ([`SHELL_FILES`]) is the
//! fallback; hanko writes it only on request and backs the files up first.
//!
//! Keychain caveat: glab stores one token per server, whatever the config
//! directory. Folders (and the global config) on the same server therefore
//! share it: all folders on one GitLab server use the same account
//! (`account_conflicts`), and a logout keeps what others still use (`release`).
//! GitHub folders don't have that limit: each keeps its own token in hanko's
//! keychain entry ([`keychain`]), which the `gh` wrapper hands over as
//! `GH_TOKEN`. gh's own keychain entries (one per server and account) only
//! matter for older folder logins and the global config.

use crate::forge::{self, AuthStatus, Cfg, Forge};
use crate::gitconfig::GitConfigPaths;
use crate::profiles::{self, Profile};
use crate::update::{self, Version, BLOCKED};
use crate::{fsutil, gh, gitconfig, glab, keychain, paths, proc};
use serde::Serialize;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const BEGIN: &str = "# >>> hanko >>>";
pub const END: &str = "# <<< hanko <<<";
pub(crate) const NONE: &str = "none";
/// In `folders.tsv`, for a folder without a server. In legacy lists, an empty field can also mean
/// a GitLab server, so the glab wrapper cannot tell which server to use.
const NO_SERVER: &str = "-";

/// Before the server of a GitLab folder in `folders.tsv`, so that the gh wrapper does not take it for its own.
const GITLAB: &str = "gitlab:";

/// zsh reads `.zshenv` always, `.zprofile` in login shells and `.zshrc` in interactive ones.
/// All three are needed: scripts and coding agents run `zsh -c` or `zsh -lc`, which skip
/// `.zshrc`, and in login shells `/etc/zprofile` and `brew shellenv` (in `.zprofile`) put
/// their folders in front of what `.zshenv` set.
/// `.profile` does the same for login shells of sh and bash.
pub const SHELL_FILES: [&str; 4] = [".zshenv", ".zprofile", ".zshrc", ".profile"];
/// bash reads only the first of these instead of `.profile`. hanko never creates them:
/// that would switch the user's `.profile` off.
const BASH_FILES: [&str; 2] = [".bash_profile", ".bash_login"];
/// Set in every shell that hanko asks something (see [`ask_shell`]): the file for the answer.
const PROBE: &str = "HANKO_PROBE";

#[derive(Clone)]
pub struct CliScope {
    /// hanko's data folder (`~/Library/Application Support/io.github.timosg.hanko`).
    pub base: PathBuf,
    pub home: PathBuf,
}

/// Folder in the data folder with what lets git use the sign-ins of the folders over https.
pub(crate) const HTTPS: &str = "https";
/// The file in it that hanko's block in `~/.gitconfig` includes. It names the others.
pub(crate) const HTTPS_FOLDERS: &str = "folders";
/// Start of the names of the files in it for folders inside a signed-in one, without a sign-in of their
/// own for its server. No folder id has a dot.
pub(crate) const BACK: &str = "back.";
/// In the file of a folder whose sign-in is still to be checked, see [`CliScope::note_unchecked`].
const UNCHECKED: &str = " The server has not confirmed the sign-in yet.";
const CHANGES_ARE_LOST: &str = "Managed by hanko, changes are overwritten.";

/// A helper that lets git ask as if there were no hanko: outside of all repos, no rule for a folder counts.
/// Without an answer, the git that asked goes on and asks the user itself.
const ASK_THE_MAC: &str = r#"!f() { unset GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR; cd / || exit 1; case "$1" in get) GIT_ASKPASS= GIT_TERMINAL_PROMPT=0 git credential fill 2>/dev/null ;; store) git credential approve ;; erase) git credential reject ;; esac; }; f"#;

/// The servers git asks about for a sign-in on `host`.
pub(crate) fn https_hosts(forge: Forge, host: &str) -> Vec<String> {
    let gist = (forge == Forge::Github).then(|| format!("gist.{host}"));
    std::iter::once(host.to_string()).chain(gist).collect()
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WrapperStatus {
    /// `bin/gh` and `bin/glab` exist.
    pub installed: bool,
    /// gh and glab in `link_dir` lead to the wrappers.
    pub shell: bool,
    /// Shell files with hanko's `PATH` line (fallback, or from an older version).
    pub shell_files: Vec<String>,
    pub bin_dir: String,
    pub link_dir: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WrapperChange {
    pub status: WrapperStatus,
    /// Backups of the shell files that were changed.
    pub backups: Vec<String>,
    /// Shells that still find another gh first (see `missing_shells`).
    pub missing: Vec<String>,
}

impl CliScope {
    pub fn bin_dir(&self) -> PathBuf {
        self.base.join("bin")
    }

    fn map_file(&self) -> PathBuf {
        self.base.join("folders.tsv")
    }

    fn has_shell_block(&self, name: &str) -> bool {
        fs::read_to_string(fsutil::resolve_target(&self.home.join(name))).is_ok_and(|s| has_block(&s))
    }

    /// The files that need the block: [`SHELL_FILES`], plus the one bash prefers, if there is one.
    fn shell_files(&self) -> Vec<&'static str> {
        let bash = BASH_FILES.into_iter().find(|f| self.home.join(f).exists());
        self.distinct(SHELL_FILES.into_iter().chain(bash))
    }

    /// All files that can have the block.
    fn known_shell_files(&self) -> Vec<&'static str> {
        self.distinct(SHELL_FILES.into_iter().chain(BASH_FILES))
    }

    /// Without those that are only a link to one before them, or the other way round.
    fn distinct(&self, files: impl Iterator<Item = &'static str>) -> Vec<&'static str> {
        let mut seen = vec![];
        files
            .filter(|f| {
                let real = paths::real_dir(&self.home.join(f).to_string_lossy(), &self.home);
                let new = !seen.contains(&real);
                seen.push(real);
                new
            })
            .collect()
    }

    /// At least one shell file has hanko's block, e.g. only `~/.zshrc` from older versions.
    pub fn any_shell_block(&self) -> bool {
        self.known_shell_files().iter().any(|f| self.has_shell_block(f))
    }

    fn folder_dir(&self, profile_id: &str, forge: Forge) -> Result<PathBuf, String> {
        if !profiles::is_valid_id(profile_id) {
            return Err(format!("Invalid profile ID {profile_id:?}"));
        }
        Ok(self.base.join("cli").join(profile_id).join(forge.cli()))
    }

    /// The folder's own config for this CLI. Does not create anything.
    pub fn folder_cfg(&self, profile_id: &str, forge: Forge) -> Result<Cfg, String> {
        Ok(Cfg::Folder(self.folder_dir(profile_id, forge)?))
    }

    /// Like `folder_cfg`, creating the directory (0700). Only for a login.
    pub fn ensure_folder_cfg(&self, profile_id: &str, forge: Forge) -> Result<Cfg, String> {
        let dir = self.folder_dir(profile_id, forge)?;
        ensure_private_dir(&dir)?;
        if forge == Forge::Gitlab {
            start_glab_config(&dir)?;
        }
        Ok(Cfg::Folder(dir))
    }

    /// The folder's own glab file names an account for its server, or hanko has noted the sign-in.
    fn is_signed_in_to_glab(&self, p: &Profile, host: &str) -> bool {
        self.https_file(&p.id).is_file() || self.folder_dir(&p.id, Forge::Gitlab).is_ok_and(|d| has_glab_account(&d.join("config.yml"), host))
    }

    /// Servers without a sign-in in the glab files of the folders, as `(file, server)`. glab would use the token of another folder for them.
    fn stray_servers(&self, profiles: &[Profile]) -> Vec<(PathBuf, String)> {
        let mut out = vec![];
        for p in profiles.iter().map(Some).chain([None]) {
            let Ok(dir) = self.folder_dir(p.map_or(NONE, |p| &p.id), Forge::Gitlab) else { continue };
            let file = dir.join("config.yml");
            let host = p.filter(|p| p.forge == Some(Forge::Gitlab)).and_then(|p| p.forge_host.as_deref());
            let noted = if p.is_some_and(|p| host.is_some() && self.https_file(&p.id).is_file()) { "1" } else { "" };
            let vars = [("host", host.unwrap_or_default()), ("noted", noted), ("outside", if p.is_none() { "1" } else { "" })];
            let found = if file.is_file() { awk(GLAB_SETTINGS, &vars, &file).unwrap_or_default() } else { continue };
            if let Some(server) = found.trim_end().strip_prefix("entry ") {
                out.push((file, server.to_string()));
            }
        }
        out
    }

    pub(crate) fn has_stray_servers(&self, profiles: &[Profile]) -> bool {
        !self.stray_servers(profiles).is_empty()
    }

    /// Takes them out. glab up to hanko 0.7.0 wrote gitlab.com into the file of every folder.
    fn drop_stray_servers(&self, profiles: &[Profile]) -> Result<(), String> {
        // One per file and round.
        for _ in 0..20 {
            let stray = self.stray_servers(profiles);
            if stray.is_empty() {
                break;
            }
            for (file, server) in stray {
                forge::forget_host(&[file], Some("hosts"), &server)?;
            }
        }
        Ok(())
    }

    /// The folder has its own glab/gh config directory.
    pub fn has_folder_cfg(&self, profile_id: &str, forge: Forge) -> bool {
        self.folder_dir(profile_id, forge).is_ok_and(|d| d.is_dir())
    }

    /// The folder has a glab/gh login to remove: its config directory, or
    /// (GitHub) its token in hanko's keychain entry. Errors count as yes.
    pub fn has_folder_login(&self, p: &Profile) -> bool {
        let Some(forge) = p.forge else { return false };
        self.has_folder_cfg(&p.id, forge) || forge == Forge::Github && keychain::exists(&p.id).unwrap_or(true)
    }

    /// Deletes all of the folder's config directories (not the keychain entries).
    pub fn remove_folder_dirs(&self, profile_id: &str) -> Result<(), String> {
        let dir = self.base.join("cli").join(profile_id);
        if !profiles::is_valid_id(profile_id) || !dir.exists() {
            return Ok(());
        }
        fs::remove_dir_all(&dir).map_err(|e| format!("Could not delete {}: {e}", dir.display()))
    }

    /// The folder's login. Without a config directory there is none, and
    /// glab/gh are not even asked (they would create the directory).
    pub fn folder_status(&self, p: &Profile) -> Result<AuthStatus, String> {
        let (Some(forge), Some(host)) = (p.forge, p.forge_host.as_deref()) else {
            return Err(format!("“{}” has no sign-in (GitLab/GitHub) set up", p.name));
        };
        if forge == Forge::Github
            && let Some(mut token) = keychain::read(&p.id)?
        {
            let st = self.ensure_folder_cfg(&p.id, forge).and_then(|cfg| gh::status_as(&cfg, host, Some(&token)));
            forge::wipe(&mut token);
            return st;
        }
        if !self.has_folder_cfg(&p.id, forge) {
            return Ok(AuthStatus::logged_out(forge, host));
        }
        if forge == Forge::Gitlab && !self.is_signed_in_to_glab(p, host) {
            return Ok(AuthStatus::logged_out(forge, host));
        }
        forge::status(&self.folder_cfg(&p.id, forge)?, forge, host)
    }

    /// [`CliScope::folder_status`] of a folder that must not hold up another one: if hanko does not start glab or gh because of its
    /// settings, its files say who is signed in.
    fn other_status(&self, p: &Profile, forge: Forge, host: &str) -> Result<AuthStatus, String> {
        if !self.has_folder_cfg(&p.id, forge) || self.folder_cfg(&p.id, forge)?.check(forge, host).is_ok() {
            return self.folder_status(p);
        }
        match forge {
            Forge::Gitlab if self.is_signed_in_to_glab(p, host) => {
                let user = awk(GLAB_USER, &[("host", host)], &self.folder_dir(&p.id, forge)?.join("config.yml")).unwrap_or_default();
                Ok(glab::unchecked(host, user.trim()))
            }
            Forge::Gitlab => Ok(AuthStatus::logged_out(forge, host)),
            // It has a token of its own and none that others share.
            Forge::Github if keychain::exists(&p.id)? => Ok(AuthStatus::logged_out(forge, host)),
            Forge::Github => self.folder_status(p),
        }
    }

    /// Takes settings out that keep hanko from starting glab or gh, for a folder that is being signed out. Its files go
    /// anyway, but glab and gh have to start once more to delete the token.
    fn drop_settings(&self, p: &Profile, forge: Forge, host: &str) -> Result<(), String> {
        let dir = self.folder_dir(&p.id, forge)?;
        if check_settings(&dir, forge, host).is_ok() {
            return Ok(());
        }
        if forge == Forge::Gitlab {
            // With `use_keyring`, glab deletes the token from the keychain in every case, also where `CI` is set.
            let text = format!("git_protocol: ssh\nhosts:\n    {host}:\n        user: {}\n        use_keyring: \"true\"\n", glab::UNKNOWN);
            return fsutil::write_atomic(&dir.join("config.yml"), text.as_bytes());
        }
        for file in ["config.yml", "hosts.yml"].map(|f| dir.join(f)) {
            let Ok(text) = fs::read_to_string(&file) else { continue };
            let leads_elsewhere = |l: &str| l.split_once(':').is_some_and(|(key, _)| matches!(key.trim().trim_matches(['"', '\'']), "api_host" | "http_unix_socket"));
            let kept: String = text.lines().filter(|l| !leads_elsewhere(l)).map(|l| format!("{l}\n")).collect();
            if kept != text {
                fsutil::write_atomic(&file, kept.as_bytes())?;
            }
        }
        // Written in a way that hanko cannot read. No account is in this file.
        if check_settings(&dir, forge, host).is_err() {
            fsutil::write_atomic(&dir.join("config.yml"), b"git_protocol: ssh\n")?;
        }
        Ok(())
    }

    /// Logins of all other folders on `forge`/`host` (not `except`), plus
    /// the global one if `global`. Errors count: guessing "unused" could
    /// delete a token someone still needs.
    fn other_logins(&self, forge: Forge, host: &str, except: Option<&str>, profiles: &[Profile], global: bool) -> Result<Vec<(String, AuthStatus)>, String> {
        let mut out = vec![];
        for o in profiles {
            if Some(o.id.as_str()) == except || o.forge != Some(forge) || o.forge_host.as_deref() != Some(host) {
                continue;
            }
            let st = self.other_status(o, forge, host).map_err(|e| format!("Could not check the sign-in of “{}”: {e}", o.name))?;
            out.push((format!("“{}”", o.name), st));
        }
        // glab finds the token of a folder for its global configuration, too: only an account there counts.
        // If its file may be in a place that hanko does not know, the token stays.
        if global && (forge != Forge::Gitlab || has_global_glab_account(host) || self.has_unknown_config_dir()) {
            out.push((GLOBAL_SIGN_IN.into(), forge::status(&Cfg::Global, forge, host)?));
        }
        Ok(out)
    }

    /// The shell files name a folder for configurations that this process does not know, such as the app when the Dock started it.
    /// Reads them only: a shell must not start under the lock.
    fn has_unknown_config_dir(&self) -> bool {
        let usual = ["$HOME/.config", "${HOME}/.config", "~/.config"];
        let tidy = |v: &str| v.trim_matches(['"', '\'']).trim_end_matches('/').to_string();
        let elsewhere = |l: &str| {
            let l = l.trim_start();
            if l.starts_with('#') {
                return false;
            }
            // `XDG_CONFIG_HOME=…`, or `: "${XDG_CONFIG_HOME:=…}"`, which only sets it if nothing else did.
            let assigned = l.split_once("XDG_CONFIG_HOME=").map(|(_, v)| (v, false));
            let Some((value, in_braces)) = assigned.or_else(|| l.split_once("${XDG_CONFIG_HOME:=").map(|(_, v)| (v, true))) else { return false };
            let mut v = tidy(value.split([';', ' ', '\t']).next().unwrap_or(""));
            if in_braces {
                v = tidy(v.strip_suffix('}').unwrap_or(&v));
            } else if let Some(default) = ["${XDG_CONFIG_HOME:-", "${XDG_CONFIG_HOME:="].iter().find_map(|p| v.strip_prefix(p)).and_then(|d| d.strip_suffix('}')) {
                v = tidy(default);
            }
            !v.is_empty() && !usual.contains(&v.as_str()) && Path::new(&v) != self.home.join(".config")
        };
        std::env::var_os("XDG_CONFIG_HOME").is_none()
            && SHELL_FILES.iter().chain(&BASH_FILES).filter_map(|f| fs::read_to_string(self.home.join(f)).ok()).any(|text| text.lines().any(elsewhere))
    }

    /// Folders on `host` already logged in with an account other than `login`.
    /// glab keeps one token per server; gh keeps one per account plus the active
    /// one per server, which every config reads. Either way a second account on
    /// the server would silently switch the other folders to `login`'s token,
    /// and logging it out later would take theirs with it.
    /// GitHub folders keep their own token and never conflict.
    pub fn account_conflicts(&self, forge: Forge, p: &Profile, host: &str, login: &str, profiles: &[Profile]) -> Result<Vec<String>, String> {
        if forge == Forge::Github {
            return Ok(vec![]);
        }
        Ok(other_accounts(self.other_logins(forge, host, Some(&p.id), profiles, false)?, login))
    }

    /// Writes `folders.tsv` for the wrappers: absolute folder (with `/`),
    /// profile id and server (GitLab's as `gitlab:<host>`), most specific first. Both the path as written and the
    /// resolved one (symlinks), since the wrapper compares with `/bin/pwd -P`.
    pub fn write_map(&self, profiles: &[Profile]) -> Result<(), String> {
        fs::create_dir_all(&self.base).map_err(|e| format!("Could not create {}: {e}", self.base.display()))?;
        fsutil::write_atomic(&self.map_file(), render_map(profiles, &self.home).as_bytes())?;
        self.drop_stray_servers(profiles)?;
        self.write_https_folders(profiles)
    }

    /// An older hanko wrote `folders.tsv`, for example an app that is still open after an upgrade.
    pub(crate) fn has_old_map(&self) -> bool {
        fs::read_to_string(self.map_file()).is_ok_and(|m| m.lines().any(|l| l.split('\t').count() < 3))
    }

    pub(crate) fn git(&self) -> GitConfigPaths {
        GitConfigPaths { home: self.home.clone(), https: self.base.join(HTTPS).join(HTTPS_FOLDERS) }
    }

    /// The active folders whose sign-in git uses over https, with the same rules as in `~/.gitconfig`.
    fn write_https_folders(&self, profiles: &[Profile]) -> Result<(), String> {
        let g = self.git();
        // Without a readable block there is nothing to go by; its error belongs to others.
        let Some(entries) = g.https.parent().filter(|d| d.is_dir()).and_then(|_| g.block_entries().ok()) else { return Ok(()) };
        let place = |d: &str| paths::Place::of(d, &self.home);
        let signed_in: Vec<&Profile> = profiles.iter().filter(|p| self.has_https(p) && GitConfigPaths::is_applied_in(&entries, p)).collect();
        let mut rules: Vec<(String, String)> = signed_in.iter().flat_map(|p| p.directories().map(|d| (d.clone(), p.id.clone()))).collect();
        // The rule of a folder around it counts in an inner folder, too, but the wrapper would find no sign-in there.
        for outer in &signed_in {
            let (Some(forge), Some(host)) = (outer.forge, outer.forge_host.as_deref()) else { continue };
            let around: Vec<_> = outer.directories().map(|d| place(d)).collect();
            let inner = profiles.iter().filter(|p| p.id != outer.id && !(self.has_https(p) && p.forge_host == outer.forge_host));
            let rule = |d: &String| (d.clone(), format!("{BACK}{host}"));
            let back: Vec<_> = inner.flat_map(Profile::directories).filter(|d| around.iter().any(|o| place(d).is_within(o))).map(rule).filter(|r| !rules.contains(r)).collect();
            if !back.is_empty() {
                self.write_credentials(&format!("{BACK}{host}"), "", &https_hosts(forge, host), ASK_THE_MAC)?;
                rules.extend(back);
            }
        }
        let rules: String = gitconfig::in_order(&rules, &self.home).iter().map(|(d, file)| gitconfig::render_rule(d, file)).collect();
        fsutil::write_atomic(&g.https, format!("# Folders whose sign-in Git uses over https. {CHANGES_ARE_LOST}\n{rules}").as_bytes())
    }

    /// A file in `https/` that makes git ask only `helper` about `hosts`.
    fn write_credentials(&self, name: &str, note: &str, hosts: &[String], helper: &str) -> Result<(), String> {
        let mut s = format!("# {CHANGES_ARE_LOST}{note}\n");
        for host in hosts {
            s.push_str(&format!("[credential {}]\n\thelper =\n\thelper = {}\n", gitconfig::quote(&format!("https://{host}")), gitconfig::quote(helper)));
        }
        let dir = self.base.join(HTTPS);
        fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
        fsutil::write_atomic(&dir.join(name), s.as_bytes())
    }

    fn https_file(&self, profile_id: &str) -> PathBuf {
        self.base.join(HTTPS).join(profile_id)
    }

    /// Git over https uses the folder's sign-in, if the folder is active.
    pub fn has_https(&self, p: &Profile) -> bool {
        self.knows_sign_in(p) && fs::read_to_string(self.https_file(&p.id)).is_ok_and(|s| s.contains("[credential "))
    }

    /// The folder is signed in, and the wrappers and git are set up for it, see [`CliScope::add_https`].
    pub(crate) fn knows_sign_in(&self, p: &Profile) -> bool {
        profiles::is_valid_id(&p.id) && fs::read_to_string(self.https_file(&p.id)).is_ok_and(|s| !s.contains(UNCHECKED))
    }

    /// The folder has a sign-in that its server did not confirm. The glab wrapper must already leave out a
    /// token from the terminal, or that one would go to the folder's server.
    pub(crate) fn note_unchecked(&self, p: &Profile) -> Result<(), String> {
        if p.forge != Some(Forge::Gitlab) || !self.installed() || !profiles::is_valid_id(&p.id) || self.https_file(&p.id).is_file() {
            return Ok(());
        }
        self.write_credentials(&p.id, UNCHECKED, &[], "")
    }

    /// It turned out that there is no sign-in: takes [`CliScope::note_unchecked`] back.
    pub(crate) fn forget_unchecked(&self, p: &Profile) -> Result<(), String> {
        if self.knows_sign_in(p) { Ok(()) } else { self.remove_https(&p.id) }
    }

    /// Notes that `p` is signed in. The glab wrapper goes by the file. With a token that `can_push`, it also
    /// lets git over https use the sign-in: git asks the wrapper, and nobody else. Only while the
    /// folder is signed in, since git could not fall back to a sign-in stored on the Mac.
    pub(crate) fn add_https(&self, p: &Profile, can_push: bool) -> Result<(), String> {
        let (Some(forge), Some(host)) = (p.forge, p.forge_host.as_deref()) else { return Ok(()) };
        if !self.installed() || !profiles::is_valid_id(&p.id) {
            return Ok(());
        }
        let helper = format!("!\"{}\" auth git-credential", shell_path(&self.bin_dir().join(forge.cli()), &self.home));
        let (note, hosts) = if can_push {
            (" The empty helper takes out those before it.", https_hosts(forge, host))
        } else {
            (" The folder is signed in, but its token can only read, so Git does not use it.", vec![])
        };
        self.write_credentials(&p.id, note, &hosts, &helper)
    }

    pub(crate) fn remove_https(&self, profile_id: &str) -> Result<(), String> {
        let file = self.https_file(profile_id);
        if profiles::is_valid_id(profile_id) && file.exists() { delete(&file) } else { Ok(()) }
    }

    /// `bin/gh` and `bin/glab` exist.
    pub fn installed(&self) -> bool {
        ["gh", "glab"].iter().all(|t| self.bin_dir().join(t).is_file())
    }

    pub fn status(&self) -> WrapperStatus {
        WrapperStatus {
            installed: self.installed(),
            shell: self.links().iter().filter(|(l, _)| !l.ends_with("hanko")).all(|(l, t)| is_link_to(l, t)),
            shell_files: self.known_shell_files().iter().filter(|f| self.has_shell_block(f)).map(|f| format!("~/{f}")).collect(),
            link_dir: paths::contract_tilde_with(&self.link_dir().to_string_lossy(), &self.home),
            bin_dir: paths::contract_tilde_with(&self.bin_dir().to_string_lossy(), &self.home),
        }
    }

    fn scripts(&self) -> [(PathBuf, String); 2] {
        [Forge::Github, Forge::Gitlab].map(|forge| {
            let real = paths::resolve_bin(forge.cli()).ok();
            (self.bin_dir().join(forge.cli()), wrapper_script(forge, real.as_deref(), &self.base))
        })
    }

    /// The installed wrappers are from an older version, or the real gh or glab moved. Not if only a
    /// test keychain (`HANKO_KEYCHAIN`) makes the difference: it must not get into them by itself.
    pub fn is_outdated(&self) -> bool {
        let scripts = self.scripts().map(|(path, new)| (fs::read_to_string(path).unwrap_or_default(), new));
        let newer = |old: &str| written_by(old).is_some_and(|v| v > Version::current());
        scripts.iter().all(|(old, _)| is_own_script(old) && !newer(old))
            && scripts.iter().any(|(old, new)| old != new)
            && keychain::keychain_override().is_none_or(|k| scripts.iter().any(|(old, _)| old.contains(&k)))
    }

    /// Brings installed wrappers up to date without being asked: only if they are outdated, and
    /// `bin/hanko` only if it leads nowhere. Another copy of hanko must not take the command over.
    pub fn renew(&self) -> Result<(), String> {
        if !self.installed() {
            return Ok(());
        }
        if self.is_outdated() {
            self.write_scripts()?;
        }
        if self.bin_dir().join("hanko").exists() { Ok(()) } else { self.link_cli() }
    }

    /// (Re)writes both wrappers with the current location of the real binaries, and points
    /// `bin/hanko` to this program. Only for commands that ask for it, see [`CliScope::renew`].
    pub fn write_wrappers(&self) -> Result<(), String> {
        self.write_scripts()?;
        self.link_cli()
    }

    fn write_scripts(&self) -> Result<(), String> {
        let bin = self.bin_dir();
        fs::create_dir_all(&bin).map_err(|e| format!("Could not create {}: {e}", bin.display()))?;
        for (path, script) in self.scripts() {
            // With a wrong `HANKO_DATA_DIR` this could be the real gh.
            if fs::symlink_metadata(&path).is_ok() && !is_own_wrapper(&path) {
                return Err(format!("{} does not belong to hanko and will not be overwritten. Is HANKO_DATA_DIR set correctly?", path.display()));
            }
            fsutil::write_atomic(&path, script.as_bytes())?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        // Outside all folders: empty configs, i.e. not logged in.
        for forge in [Forge::Github, Forge::Gitlab] {
            self.ensure_folder_cfg(NONE, forge)?;
        }
        Ok(())
    }

    /// `bin/hanko` -> the running hanko binary (the app's, or an installed CLI), so
    /// what brings the glab/gh wrappers into `PATH` also brings the `hanko` command.
    /// Only for hanko's own binaries (`hanko-app` is the one `tauri dev` runs), never for test runners.
    fn link_cli(&self) -> Result<(), String> {
        // Resolved: started through one of its own links, `bin/hanko` would end up pointing at itself.
        let Ok(exe) = std::env::current_exe().and_then(fs::canonicalize).map(paths::upgrade_safe) else { return Ok(()) };
        if exe.file_name().is_none_or(|n| n != "hanko" && n != "hanko-app") {
            return Ok(());
        }
        let link = self.bin_dir().join("hanko");
        if fs::read_link(&link).is_ok_and(|t| t == exe) {
            return Ok(());
        }
        match fs::symlink_metadata(&link) {
            Ok(m) if !m.file_type().is_symlink() => return Err(format!("{} does not belong to hanko and will not be overwritten", link.display())),
            Ok(_) => fs::remove_file(&link).map_err(|e| format!("Could not replace {}: {e}", link.display()))?,
            Err(_) => {}
        }
        std::os::unix::fs::symlink(&exe, &link).map_err(|e| format!("Could not create {}: {e}", link.display()))
    }

    /// Wrappers plus links to them in `~/.local/bin`. With `shell_files` also the `PATH` line in
    /// the shell files (backup first). Without it, a line from an older version goes once the
    /// links alone are enough; otherwise it stays.
    /// Takes the `lock` itself: it asks shells, and their startup files may call a hanko that waits for it.
    pub fn install<L>(&self, lock: impl Fn() -> Result<L, String>, profiles: impl FnOnce() -> Result<Vec<Profile>, String>, shell_files: bool) -> Result<WrapperChange, String> {
        let mut backups = vec![];
        {
            let _lock = lock()?;
            let profiles = profiles()?;
            self.check_links()?;
            self.write_wrappers()?;
            self.write_map(&profiles)?;
            self.make_links()?;
            if shell_files {
                let line = format!("export PATH=\"{}:$PATH\"", shell_path(&self.bin_dir(), &self.home));
                let errors = self.edit_shell_files(Some(&line), &mut backups);
                complete(errors, "The wrappers and their links are set up.", &backups)?;
            }
        }
        if !shell_files && self.any_shell_block() {
            let bin = self.bin_dir();
            let links_suffice = self.shell_paths().iter().all(|(_, path)| {
                path.as_ref().is_some_and(|p| first_with_gh(p, Some(&bin)).is_some_and(|d| same_dir(&d, &self.link_dir())))
            });
            if links_suffice {
                let _lock = lock()?;
                let errors = self.edit_shell_files(None, &mut backups);
                complete(errors, "The wrappers and their links are set up.", &backups)?;
            }
        }
        Ok(WrapperChange { status: self.status(), backups, missing: self.missing_shells() })
    }

    #[cfg(test)]
    pub fn install_for(&self, profiles: &[Profile], shell_files: bool) -> Result<WrapperChange, String> {
        self.install(|| Ok(()), || Ok(profiles.to_vec()), shell_files)
    }

    /// Removes links, `PATH` lines (backup first) and wrappers. Folder
    /// configs stay, so a later install picks the logins up again.
    /// What fails does not stop the rest: half of it would be worse, and the error names it.
    pub fn uninstall(&self) -> Result<WrapperChange, String> {
        let mut errors = vec![];
        // Before the wrappers go: git would start them in vain.
        errors.extend(self.remove_own(&self.base.join(HTTPS), is_own_https_entry));
        let mut backups = vec![];
        errors.extend(self.edit_shell_files(None, &mut backups));
        errors.extend(self.remove_links());
        errors.extend(self.remove_wrappers());
        complete(errors, "Everything else is removed: the wrappers, their links and hanko's lines in the shell files.", &backups)?;
        Ok(WrapperChange { status: self.status(), backups, missing: vec![] })
    }

    /// `~/.local/bin`, the usual place for a user's own programs.
    pub fn link_dir(&self) -> PathBuf {
        self.home.join(".local/bin")
    }

    /// `(link, target)`; empty if `HANKO_DATA_DIR` puts the wrappers there themselves.
    fn links(&self) -> Vec<(PathBuf, PathBuf)> {
        if same_dir(&self.link_dir(), &self.bin_dir()) {
            return vec![];
        }
        ["gh", "glab", "hanko"].iter().map(|t| (self.link_dir().join(t), self.bin_dir().join(t))).collect()
    }

    pub fn any_link(&self) -> bool {
        self.links().iter().any(|(l, t)| is_link_to(l, t) || is_left_over(l, t))
    }

    /// Someone else's gh or glab in `~/.local/bin` is never replaced.
    fn check_links(&self) -> Result<(), String> {
        for (link, target) in self.links() {
            if !link.ends_with("hanko") && fs::symlink_metadata(&link).is_ok() && !is_link_to(&link, &target) && !is_left_over(&link, &target) {
                return Err(format!("{} does not belong to hanko and will not be overwritten", link.display()));
            }
        }
        Ok(())
    }

    fn make_links(&self) -> Result<(), String> {
        let dir = self.link_dir();
        fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
        for (link, target) in self.links() {
            if is_left_over(&link, &target) {
                fs::remove_file(&link).map_err(|e| format!("Could not replace {}: {e}", link.display()))?;
            }
            // An own `hanko` there (e.g. a copied CLI) stays; `bin/hanko` is missing in test runs.
            if fs::symlink_metadata(&link).is_err() && fs::symlink_metadata(&target).is_ok() {
                std::os::unix::fs::symlink(&target, &link).map_err(|e| format!("Could not create {}: {e}", link.display()))?;
            }
        }
        Ok(())
    }

    /// Returns what could not be deleted.
    fn remove_links(&self) -> Vec<String> {
        self.links().iter().filter(|(link, target)| is_link_to(link, target) || is_left_over(link, target)).filter_map(|(link, _)| delete(link).err()).collect()
    }

    /// Shells that don't reach hanko's gh first. Starts them for real, since only
    /// the user's own files decide the order. A shell that gave no answer is not listed.
    pub fn missing_shells(&self) -> Vec<String> {
        let ours = [self.link_dir(), self.bin_dir()];
        self.shell_paths()
            .into_iter()
            .filter(|(_, path)| path.as_ref().is_some_and(|p| !first_with_gh(p, None).is_some_and(|d| ours.iter().any(|o| same_dir(&d, o)))))
            .map(|(name, _)| name)
            .collect()
    }

    /// `PATH` in a terminal window (`zsh -lic`) and as scripts and coding agents get it.
    fn shell_paths(&self) -> Vec<(String, Option<String>)> {
        std::thread::scope(|s| {
            let runs: Vec<_> = [("zsh", "-lic"), ("zsh", "-lc"), ("bash", "-lc")]
                .into_iter()
                .filter(|(sh, _)| Path::new("/bin").join(sh).exists())
                .map(|(sh, flags)| (format!("{sh} {flags}"), s.spawn(move || ask_shell(sh, flags, "$PATH", &self.home).filter(|p| !p.is_empty()))))
                .collect();
            runs.into_iter().map(|(name, r)| (name, r.join().ok().flatten())).collect()
        })
    }

    /// Deletes only what hanko put into `bin/`, never the folder recursively: its location can
    /// come from `HANKO_DATA_DIR` (with `~` it would be the user's own `~/bin`).
    /// Returns what could not be deleted.
    fn remove_wrappers(&self) -> Vec<String> {
        self.remove_own(&self.bin_dir(), is_own_bin_entry)
    }

    /// Deletes what `is_own` in `dir`, and `dir` itself if nothing else is in it. Returns what could not be deleted.
    fn remove_own(&self, dir: &Path, is_own: fn(&Path) -> bool) -> Vec<String> {
        let Ok(entries) = fs::read_dir(dir) else { return vec![] };
        let mut errors: Vec<_> = entries.filter_map(Result::ok).map(|e| e.path()).filter(|p| is_own(p)).filter_map(|p| delete(&p).err()).collect();
        // Only an empty folder goes; anything else in there is not hanko's.
        match fs::remove_dir(dir) {
            Err(e) if e.kind() != std::io::ErrorKind::DirectoryNotEmpty => errors.push(format!("Could not delete {}: {e}", dir.display())),
            _ => {}
        }
        errors
    }

    /// Sets (or with `None` removes) hanko's block in all shell files and returns what failed. Every
    /// file is read and checked before the first write. If that fails for one, none gets the line.
    fn edit_shell_files(&self, line: Option<&str>, backups: &mut Vec<String>) -> Vec<String> {
        let names = if line.is_some() { self.shell_files() } else { self.known_shell_files() };
        let (mut edits, mut errors) = (vec![], vec![]);
        for name in names {
            match self.shell_file_edit(name, line) {
                Ok(edit) => edits.extend(edit),
                Err(e) => errors.push(format!("~/{name}: {e}")),
            }
        }
        if line.is_some() && !errors.is_empty() {
            return errors;
        }
        for (name, existed, new) in edits {
            match self.write_shell_file(&name, existed, &new) {
                Ok(backup) => backups.extend(backup),
                Err(e) => errors.push(format!("~/{name}: {e}")),
            }
        }
        errors
    }

    /// `(name, whether the file exists, its new text)`, if there is something to change.
    fn shell_file_edit(&self, name: &str, line: Option<&str>) -> Result<Option<(String, bool, String)>, String> {
        let old = match fs::read_to_string(fsutil::resolve_target(&self.home.join(name))) {
            Ok(s) => Some(s),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("Could not read the file: {e}")),
        };
        let text = old.as_deref().unwrap_or("");
        if line.is_none() && !has_block(text) {
            return Ok(None);
        }
        let new = with_block(text, line)?;
        Ok((old.as_deref() != Some(new.as_str())).then(|| (name.to_string(), old.is_some(), new)))
    }

    /// Returns the backup, if there was something to keep.
    fn write_shell_file(&self, name: &str, existed: bool, new: &str) -> Result<Option<String>, String> {
        let file = self.home.join(name);
        // Nothing but hanko's block was in there: the file goes with it, unless a link is involved.
        if new.is_empty() && !self.is_linked(&file) {
            return delete(&file).map(|()| None);
        }
        // Backup next to the file where the shell looks for it, even if it links into a dotfiles repo.
        let backup = if existed { Some(gitconfig::backup_file(&file)?) } else { None };
        fsutil::write_atomic(&file, new.as_bytes())?;
        Ok(backup.map(|b| paths::contract_tilde_with(&b.to_string_lossy(), &self.home)))
    }

    /// A link, or another shell file is a link to it. Deleting it would leave a link to nowhere.
    fn is_linked(&self, file: &Path) -> bool {
        let is_link = |f: &Path| fs::symlink_metadata(f).is_ok_and(|m| m.file_type().is_symlink());
        is_link(file) || SHELL_FILES.iter().chain(&BASH_FILES).map(|f| self.home.join(f)).any(|f| is_link(&f) && same_dir(&f, file))
    }

    /// Logs a folder out and deletes its config directory. Keychain entries
    /// another folder or the global config still uses stay (see `release`).
    /// Returns what to tell the user if a token stays only because hanko cannot tell whether it is still used.
    pub fn folder_logout(&self, p: &Profile, profiles: &[Profile]) -> Result<Option<String>, String> {
        let (Some(forge), Some(host)) = (p.forge, p.forge_host.as_deref()) else { return Ok(None) };
        let mut kept = None;
        if self.has_folder_cfg(&p.id, forge) {
            kept = self.release_shared(p, forge, host, profiles)?;
            let dir = self.folder_dir(&p.id, forge)?;
            fs::remove_dir_all(&dir).map_err(|e| format!("Could not delete {}: {e}", dir.display()))?;
        }
        // Last: until here a failed step leaves the folder logged in, so a retry finds everything.
        if forge == Forge::Github {
            keychain::delete(&p.id)?;
        }
        self.remove_https(&p.id)?;
        Ok(kept)
    }

    /// `folder_logout` for a folder that goes away or changes its server, so there is no second
    /// try: hanko's own token is deleted even if glab/gh fail (e.g. no longer installed).
    pub fn folder_purge(&self, p: &Profile, profiles: &[Profile]) -> Result<Option<String>, String> {
        let logout = self.folder_logout(p, profiles);
        self.remove_https(&p.id)?;
        let e = match logout {
            Ok(kept) => return Ok(kept),
            Err(e) => e,
        };
        if p.forge == Some(Forge::Github) {
            keychain::delete(&p.id).map_err(|more| format!("{e}\n{more}"))?;
        }
        Err(e)
    }

    /// Takes the folder's config off glab/gh's shared keychain entries: deletes
    /// those nobody else uses and makes the config forget the server.
    /// For GitHub folders these are older logins (before the folder's own token).
    /// Returns the same as [`CliScope::folder_logout`].
    pub fn release_shared(&self, p: &Profile, forge: Forge, host: &str, profiles: &[Profile]) -> Result<Option<String>, String> {
        if !self.has_folder_cfg(&p.id, forge) {
            return Ok(None);
        }
        self.drop_settings(p, forge, host)?;
        let cfg = self.folder_cfg(&p.id, forge)?;
        // Without the folder's own token: only what glab/gh have stored.
        let own = forge::status(&cfg, forge, host)?;
        if !own.has_login() {
            return Ok(None);
        }
        let others = self.other_logins(forge, host, Some(&p.id), profiles, true)?;
        // Nobody is known to use the token, but glab may have a file that hanko does not see from here.
        let unsure = forge == Forge::Gitlab && !others.iter().any(|(who, s)| who != GLOBAL_SIGN_IN && s.has_login()) && !has_global_glab_account(host);
        let others: Vec<AuthStatus> = others.into_iter().map(|(_, s)| s).collect();
        let release = release(forge, &own, &others);
        let kept = (unsure && release == Release::Keep).then(|| {
            format!("The token for {host} is still in the macOS keychain: your shell files set XDG_CONFIG_HOME, so glab may have a global sign-in there that uses it\nIf you do not need it, run this in the terminal: hanko global logout gitlab {host}")
        });
        match release {
            Release::Keep if forge == Forge::Gitlab => glab::forget(&cfg, host),
            Release::Keep => gh::forget(&cfg, host),
            Release::Server => glab::remove(&cfg, host),
            Release::Accounts(logins) => {
                self.gh_logout(&cfg, host, &logins, profiles, None)?;
                gh::forget(&cfg, host)
            }
        }?;
        Ok(kept)
    }

    /// Logs accounts out of gh. A token that a folder has taken over (or `incoming`) is only
    /// removed here and not revoked, or the folder's login would end with it.
    fn gh_logout(&self, cfg: &Cfg, host: &str, logins: &[String], profiles: &[Profile], incoming: Option<&str>) -> Result<(), String> {
        let mut used: Vec<String> = incoming.map(str::to_string).into_iter().collect();
        for p in profiles.iter().filter(|p| p.forge == Some(Forge::Github) && p.forge_host.as_deref() == Some(host)) {
            used.extend(keychain::read(&p.id)?);
        }
        let result = logins.iter().try_for_each(|l| {
            // Unreadable counts as used: not revoking is the harmless mistake.
            let in_use = !used.is_empty()
                && gh::token(cfg, host, Some(l)).map_or(true, |(mut t, _)| {
                    let hit = used.contains(&t);
                    forge::wipe(&mut t);
                    hit
                });
            gh::logout(cfg, host, l, !in_use)
        });
        used.iter_mut().for_each(forge::wipe);
        result
    }

    /// Removes a login from glab/gh's global config. Keychain entries a
    /// folder still uses stay; the global config just forgets the server.
    /// `incoming`: a token about to be stored for a folder, which has to stay valid.
    /// Returns whether there was a login.
    pub fn global_logout(&self, forge: Forge, host: &str, profiles: &[Profile], incoming: Option<&str>) -> Result<bool, String> {
        let own = forge::status(&Cfg::Global, forge, host)?;
        let others: Vec<AuthStatus> = self.other_logins(forge, host, None, profiles, false)?.into_iter().map(|(_, s)| s).collect();
        // glab finds the token of a folder for its global configuration, too.
        let is_folders = forge == Forge::Gitlab && others.iter().any(AuthStatus::has_login) && !has_global_glab_account(host);
        match release(forge, &own, &others) {
            Release::Keep if forge == Forge::Gitlab => glab::forget(&Cfg::Global, host)?,
            Release::Keep => gh::forget(&Cfg::Global, host)?,
            Release::Server => glab::remove(&Cfg::Global, host)?,
            Release::Accounts(logins) => {
                self.gh_logout(&Cfg::Global, host, &logins, profiles, incoming)?;
                // Accounts a folder shares are still listed; drop them from the config only.
                if logins.len() < own.accounts.len() {
                    gh::forget(&Cfg::Global, host)?;
                }
            }
        }
        Ok(own.has_login() && !is_folders)
    }
}

/// The logins (`(folder, status)`) that use an account other than `login`, for display.
fn other_accounts(logins: Vec<(String, AuthStatus)>, login: &str) -> Vec<String> {
    logins
        .into_iter()
        // A token the server refuses anyway loses nothing. Counting it would block the new sign-in
        // of folders that share one expired token.
        .filter(|(_, st)| !st.refused)
        .filter(|(_, st)| st.has_login() && (st.user.as_deref() != Some(login) || st.accounts.iter().any(|a| a.login != login)))
        .map(|(name, st)| format!("{name} (as {})", st.user.unwrap_or_else(|| "unknown".into())))
        .collect()
}

/// The name of the global sign-in among those of the folders, see [`CliScope::other_logins`].
const GLOBAL_SIGN_IN: &str = "the global sign-in";

/// What logging one config out of a server may delete from the keychain.
#[derive(Debug, PartialEq, Eq)]
pub enum Release {
    /// Another config uses the entry: only this config forgets the server.
    Keep,
    /// glab: the server's token (`glab auth logout`).
    Server,
    /// gh: these accounts' tokens; the config's other accounts are shared.
    Accounts(Vec<String>),
}

/// `own`: the config being logged out; `others`: every other config on the
/// same server. glab has one token per server, used by anyone logged in
/// there; gh has one per account.
pub fn release(forge: Forge, own: &AuthStatus, others: &[AuthStatus]) -> Release {
    match forge {
        Forge::Gitlab if others.iter().any(AuthStatus::has_login) => Release::Keep,
        // Even without a readable user (expired token) the entry may exist.
        Forge::Gitlab => Release::Server,
        Forge::Github => {
            // A folder's own token (`shared: false`) is not in gh's entries.
            let free: Vec<String> = own
                .accounts
                .iter()
                .filter(|a| a.shared)
                .map(|a| a.login.clone())
                .filter(|l| !others.iter().any(|o| o.accounts.iter().any(|a| a.shared && &a.login == l)))
                .collect();
            if free.is_empty() { Release::Keep } else { Release::Accounts(free) }
        }
    }
}

/// How every generated wrapper starts (see `wrapper_script_with`): proof that hanko wrote it.
const WRAPPER_HEADER: &str = "#!/bin/sh\n# hanko: runs ";
/// The same up to hanko 0.4. Still recognised, so an update can replace those wrappers.
const LEGACY_WRAPPER_HEADER: &str = "#!/bin/sh\n# hanko: startet ";

/// A line of the wrapper: an older version leaves those of a newer one alone.
const WRITTEN_BY: &str = "# Written by hanko ";

fn is_own_script(text: &str) -> bool {
    text.starts_with(WRAPPER_HEADER) || text.starts_with(LEGACY_WRAPPER_HEADER)
}

fn is_own_wrapper(path: &Path) -> bool {
    fs::read_to_string(path).is_ok_and(|s| is_own_script(&s))
}

/// hanko put this into `bin/`: a wrapper, the link to its own binary, or a temp file of them.
pub(crate) fn is_own_bin_entry(path: &Path) -> bool {
    match path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().as_str() {
        "gh" | "glab" => is_own_wrapper(path),
        "hanko" => fs::read_link(path).is_ok_and(|t| t.file_name().is_some_and(|n| n == "hanko" || n == "hanko-app")),
        // Left over from an interrupted `write_atomic`.
        n => (n.starts_with(".gh.tmp-") || n.starts_with(".glab.tmp-")) && is_own_wrapper(path),
    }
}

/// hanko wrote this file in `https/`: they all start alike.
pub(crate) fn is_own_https_entry(path: &Path) -> bool {
    let is_file = fs::symlink_metadata(path).is_ok_and(|m| m.is_file());
    is_file && fs::read_to_string(path).is_ok_and(|s| s.lines().next().is_some_and(|l| l.starts_with("# ") && l.contains(CHANGES_ARE_LOST)))
}

fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|e| format!("{}: {e}", dir.display()))
}

/// Without a file, glab writes one that names gitlab.com, and finds the token of another folder for it. It refuses files others can read.
fn start_glab_config(dir: &Path) -> Result<(), String> {
    let file = dir.join("config.yml");
    if fs::metadata(&file).is_ok_and(|m| m.len() > 0) {
        return Ok(());
    }
    fsutil::write_private(&file, b"git_protocol: ssh\n")
}

/// `$HOME/...` for paths below home, so the line works after a rename of
/// the user folder and reads naturally in the shell files. Goes inside double quotes:
/// `"`, `$`, `` ` `` and `\` in the path (e.g. from `HANKO_DATA_DIR`) are escaped,
/// so the line can never run anything.
fn shell_path(p: &Path, home: &Path) -> String {
    let esc = |s: &str| s.chars().fold(String::new(), |mut out, c| {
        if matches!(c, '"' | '$' | '`' | '\\') {
            out.push('\\');
        }
        out.push(c);
        out
    });
    let t = paths::contract_tilde_with(&p.to_string_lossy(), home);
    match t.strip_prefix("~/") {
        Some(rest) => format!("$HOME/{}", esc(rest)),
        None => esc(&t),
    }
}

pub fn render_map(profiles: &[Profile], home: &Path) -> String {
    let mut rows: Vec<(String, &str, String)> = vec![];
    for p in profiles {
        let mut dirs = vec![];
        for abs in p.directories().filter_map(|d| paths::expand_tilde_with(d, home).ok()) {
            dirs.push(abs.to_string_lossy().into_owned());
            if let Ok(real) = fs::canonicalize(&abs) {
                dirs.push(real.to_string_lossy().into_owned());
            }
        }
        // Validated hostnames: no tabs, newlines or shell syntax.
        let host = match (p.forge, &p.forge_host) {
            (Some(Forge::Github), Some(h)) => h.clone(),
            (Some(Forge::Gitlab), Some(h)) => format!("{GITLAB}{h}"),
            _ => NO_SERVER.into(),
        };
        for mut d in dirs {
            if !d.ends_with('/') {
                d.push('/');
            }
            if !d.contains(['\t', '\n']) && !rows.iter().any(|(x, _, _)| *x == d) {
                rows.push((d, p.id.as_str(), host.clone()));
            }
        }
    }
    // Most specific first: the wrapper takes the first match.
    rows.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
    rows.iter().map(|(d, id, host)| format!("{d}\t{id}\t{host}\n")).collect()
}

fn delete(file: &Path) -> Result<(), String> {
    fs::remove_file(file).map_err(|e| format!("Could not delete {}: {e}", file.display()))
}

/// An error with all of `errors`, what is `done` all the same, and the backups, which nobody would see otherwise.
fn complete(errors: Vec<String>, done: &str, backups: &[String]) -> Result<(), String> {
    if errors.is_empty() {
        return Ok(());
    }
    Err(errors.into_iter().chain([done.to_string()]).chain(backups.iter().map(|b| format!("Backup: {b}"))).collect::<Vec<_>>().join("\n"))
}

fn is_link_to(link: &Path, target: &Path) -> bool {
    fs::read_link(link).is_ok_and(|t| t == target)
}

/// hanko's own link from a home folder with another name, for example copied to a new Mac: it leads
/// nowhere, and its target was in hanko's usual data folder.
fn is_left_over(link: &Path, target: &Path) -> bool {
    let usual = Path::new("Library/Application Support").join(paths::APP_ID).join("bin").join(target.file_name().unwrap_or_default());
    fs::read_link(link).is_ok_and(|t| t != target && t.is_absolute() && t.ends_with(&usual)) && !link.exists()
}

fn same_dir(a: &Path, b: &Path) -> bool {
    a == b || matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

/// First folder in `path` with a gh, leaving out `skip`.
fn first_with_gh(path: &str, skip: Option<&Path>) -> Option<PathBuf> {
    std::env::split_paths(path).filter(|d| !skip.is_some_and(|s| same_dir(d, s))).find(|d| d.join("gh").is_file())
}

/// A variable after the shell read its startup files, beginning like an app started from the Dock.
/// The answer comes through a file: a daemon started in there could keep a pipe open forever.
/// `None` without an answer, also for a hanko that such a shell starts in turn: it would never end.
fn ask_shell(shell: &str, flags: &str, variable: &str, home: &Path) -> Option<String> {
    use std::process::{Command, Stdio};
    if std::env::var_os(PROBE).is_some() {
        return None;
    }
    let out = std::env::temp_dir().join(format!("hanko-path-{}", uuid::Uuid::new_v4()));
    let mut child = Command::new(Path::new("/bin").join(shell))
        .args([flags, &format!("printf %s \"{variable}\" > \"${PROBE}\"")])
        .env_clear()
        .env("HOME", home)
        .env("USER", std::env::var_os("USER").unwrap_or_default())
        .env("TERM", "dumb")
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env(PROBE, &out)
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let start = Instant::now();
    while matches!(child.try_wait(), Ok(None)) {
        if start.elapsed().as_secs() >= 10 {
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let value = fs::read_to_string(&out).ok();
    let _ = fs::remove_file(&out);
    value
}

fn has_block(text: &str) -> bool {
    text.lines().any(|l| l.trim() == BEGIN)
}

/// Replaces (or with `None` removes) hanko's marked block in a shell file.
/// A start marker without an end marker is an error: everything after it
/// would otherwise be dropped from the file.
pub fn with_block(text: &str, line: Option<&str>) -> Result<String, String> {
    let mut out: Vec<&str> = vec![];
    let mut inside = false;
    for l in text.lines() {
        match l.trim() {
            BEGIN if inside => return Err("hanko start marker twice without an end marker. Please clean it up by hand.".into()),
            BEGIN => inside = true,
            END if inside => inside = false,
            _ if !inside => out.push(l),
            _ => {}
        }
    }
    if inside {
        return Err(format!("“{BEGIN}” without “{END}”. Please clean it up by hand, hanko did not change this file."));
    }
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    let mut s = out.join("\n");
    if let Some(line) = line {
        if !s.is_empty() {
            s.push_str("\n\n");
        }
        s.push_str(&format!("{BEGIN}\n# glab/gh only with the sign-in of the current folder (managed by hanko)\n{line}\n{END}"));
    }
    if !s.is_empty() {
        s.push('\n');
    }
    Ok(s)
}

/// git asks for a sign-in: only for the folder's own server, or gh and glab would answer with another one
/// from the keychain. The folder's account counts, as over SSH, also if the address
/// names a user, such as `https://max@github.com/o/r`. `any_server`: glab answers with a token from the terminal, so that is up to the user.
const CREDENTIAL: &str = r#"any_server=
credential() {
  if ! command_is auth git-credential "$@"; then return; fi
  # After a push or fetch, git gives the token back to keep or to forget. gh and glab have it already, and it must not
  # get into the text below: the shell writes that to a file.
  for arg in "$@"; do
    case "$arg" in store|erase) /bin/cat >/dev/null; exit 0 ;; esac
  done
  asked=; own=
  while IFS= read -r line || [ -n "$line" ]; do
    if [ -z "$line" ]; then break; fi
    case "$line" in
      host=*)
        h=$(printf '%s' "${line#host=}" | LC_ALL=C /usr/bin/tr 'A-Z' 'a-z')
        case "$any_server:${h%:443}" in 1:*|":$host"|":gist.$host") own=1 ;; *) exit 1 ;; esac ;;
      protocol=https) ;;
      protocol=*|url=*) exit 1 ;;
      username=*|password=*|oauth_refresh_token=*|credential=*) continue ;;
    esac
    asked="$asked$line
"
  done
  if [ -z "$own" ]; then exit 1; fi
  exec <<EOF
$asked
EOF
}
"#;

/// Whether the command is `$1`, or `$1 $2`; the arguments follow. As gh and glab find it: the first word that is no option, and an option
/// without `=` may take the next word, even `--`. They skip empty words. Where a word can be a value or a command, it counts as both.
/// In a subshell, so that no variable of the user changes.
///
/// That is right for stopping a command. Where a match turns a check off, `starts_with` counts: the command is `$1` for sure, because
/// no option comes before it.
const COMMAND_IS: &str = r#"starts_with() (
  first=$1; shift
  for arg in "$@"; do
    case "$arg" in "") ;; "$first") exit 0 ;; *) exit 1 ;; esac
  done
  exit 1
)
command_is() (
  first=$1; second=$2; shift 2
  start=1; inside=; value=
  for arg in "$@"; do
    case "$arg" in
      --) if [ -z "$value" ]; then exit 1; fi; value=; continue ;;
      ""|-*=*) value=; continue ;;
      -*) value=1; continue ;;
    esac
    if [ -n "$inside" ] && [ "$arg" = "$second" ]; then exit 0; fi
    if [ -n "$start" ] && [ "$arg" = "$first" ]; then
      if [ -z "$second" ]; then exit 0; fi
      inside=1
    elif [ -z "$value" ]; then inside=
    fi
    if [ -z "$value" ]; then start=; fi
    value=
  done
  exit 1
)
"#;

/// A net below the checks of the addresses: with the token of a folder, gh and glab send nothing without https. They
/// take the proxy for http from the uppercase variable, and there is none at this address. git and curl
/// ignore that variable. `NO_PROXY` could make an exception, so it only stays if the user needs it for a proxy of their own.
const HTTPS_ONLY: &str = r#"https_only() {
  HTTP_PROXY=http://127.0.0.1:0
  if [ -n "${HTTPS_PROXY-}${https_proxy-}${ALL_PROXY-}${all_proxy-}" ]; then
    NO_PROXY=$(printf '%s' "${NO_PROXY:-${no_proxy-}}" | LC_ALL=C /usr/bin/tr ',' '\n' | LC_ALL=C /usr/bin/grep -aiv localhost | LC_ALL=C /usr/bin/tr '\n' ',')
  else
    NO_PROXY=
  fi
  NO_PROXY=${NO_PROXY:-hanko.invalid}
  export HTTP_PROXY NO_PROXY
}
"#;

/// For awk, with the configuration files of gh and glab, which they write themselves: `key` and `value` of a line of YAML.
/// `block`: the value follows in the next lines.
///
/// YAML has many more ways to write a setting. For a check, `odd` says whether `read` could miss one in this line. Then the check
/// has to refuse the file. gh and glab write none of that themselves.
const READ_YAML: &str = r#"
function unquote(v) {
  sub(/[ \t\r]+$/, "", v)
  if (v ~ /^".*"$/ || v ~ /^\047.*\047$/) return substr(v, 2, length(v) - 2)
  sub(/^#.*$/, "", v); sub(/[ \t]+#.*$/, "", v)
  return v == "~" || v == "null" ? "" : v
}
function read(line) {
  match(line, /^ */); indent = RLENGTH; line = substr(line, indent + 1)
  key = value = raw = ""; block = 0
  if (line == "" || line ~ /^#/) return 0
  if (match(line, /^"[^"]*"[ \t]*:/) || match(line, /^\047[^\047]*\047[ \t]*:/)) { key = substr(line, 2, RLENGTH - 2); sub(/.[ \t]*$/, "", key) }
  else if (match(line, /:([ \t]|$)/)) { key = substr(line, 1, RSTART - 1); RLENGTH = RSTART; sub(/[ \t]+$/, "", key) }
  else return 0
  value = substr(line, RLENGTH + 1); sub(/^[ \t]+/, "", value); raw = value; block = value ~ /^[|>]/; value = unquote(value)
  return 1
}
# Line breaks that only YAML knows: more could follow in the same line.
function breaks(line) { return line ~ /\r./ || index(line, "\302\205") || index(line, "\342\200\250") || index(line, "\342\200\251") }
# Tags, anchors, settings in { }, and values that do not end in this line: what follows could look like a setting, or hide one.
function unclear(v) {
  sub(/[ \t\r]+$/, "", v)
  if (v ~ /^"/) return v !~ /^"([^"\\]|\\.)*"([ \t]+#.*)?$/
  if (v ~ /^\047/) return v !~ /^\047([^\047]|\047\047)*\047([ \t]+#.*)?$/
  if (v ~ /^[[{]/) return v !~ /^(\[[^][{}"\047#]*\]|\{[ \t]*\})([ \t]+#.*)?$/
  return v ~ /^([&*!]|\?([ \t]|$))/
}
function odd(line, known) {
  if (breaks(line)) return 1
  known = read(line)
  if (line ~ /^[ \t\r]*(#.*)?$/ || (in_block && indent > block_at)) return 0
  in_block = known && block; block_at = indent
  # The whole file can be indented. Then nothing is where the checks look for it.
  if (!begun && indent > 0) return 1
  begun = 1
  if (line ~ /^ *-([ \t]|$)/) {
    while (sub(/^ *-([ \t]+|$)/, "", line)) {}
    return unclear(line) || (read(line) && unclear(raw))
  }
  # A value in the next line, `? key`, `"\x61"`.
  return !known || key !~ /^[A-Za-z0-9_.:\/-]+$/ || unclear(raw)
}
"#;

/// Settings in a folder's `config.yml` of glab that could send the token elsewhere or take the one of another folder, as
/// `<setting> <server>`. `host`: the folder's server. `noted`: hanko knows that the folder is signed in. `outside`: not in a folder.
/// `mine`: only what counts for `host`, for hanko's own calls.
/// - glab looks for the token of every server in its file in the keychain, which all folders share. So only a server with an account
///   may be there: `entry`.
/// - An address other than the server's own, http, or certificates that nobody checks.
/// - `format`: a line that hanko cannot read for sure, or a setting that is there twice.
pub(crate) const GLAB_SETTINGS: &str = r#"
function other(v, server) { v = tolower(v); return v != "" && v != server && v != server ":443" && index(v, server "/") != 1 }
function check(server, i, bad) {
  bad = ""
  if (other(set["api_host"], server)) bad = "api_host"
  else if (tolower(set["api_protocol"]) !~ /^(https)?$/) bad = "api_protocol"
  else if (tolower(set["skip_tls_verify"]) !~ /^(false|0)?$/) bad = "skip_tls_verify"
  else if (set["ca_cert"] != "" && set["proxy"] != "") bad = "proxy"
  if (bad != "") say(bad, server)
}
function say(what, server) { if (!said) print what, server; said = 1 }
function finish() {
  if (entry == "") return
  if (!mine && !outside && set["user"] set["token"] != "") signed[entry] = 1
  if (mine) { if (entry == host) check(entry) }
  else if (outside || (set["user"] set["token"] == "" && !(noted && entry == host))) say("entry", entry)
  else check(entry)
  entry = ""; split("", set)
}
{
  if (odd($0)) say("format", "file")
  if (!read($0)) next
  if (indent == 0) {
    finish()
    hosts = key == "hosts"; level = inner = -1
    if (hosts && value != "" && value != "{}") say("format", "hosts")
    if (key ~ /^(api_host|api_protocol|skip_tls_verify|ca_cert|proxy)$/) { if (key in top && top[key] != value) say("format", "file"); top[key] = value }
    if (key == "<<" || $0 ~ /^[{?]/) say("format", "file")
    next
  }
  if (!hosts) next
  if (level < 0) level = indent
  if (indent <= level) {
    finish(); entry = tolower(key); inner = -1
    if (value != "" || block || entry == "") say("format", "hosts")
    next
  }
  if (inner < 0) inner = indent
  if (indent == inner) {
    key = tolower(key); if (block) value = "?"
    if (key == "<<" || (key in set && set[key] != value)) say("format", "hosts")
    set[key] = value
  }
}
END {
  finish()
  # At the top level, a setting counts for every server with a sign-in.
  if (noted) signed[host] = 1
  split("", set); for (k in top) set[k] = top[k]
  for (server in signed) check(server)
}
"#;

/// The servers in glab's `config.yml` with an account.
const GLAB_ACCOUNTS: &str = r#"
{
  if (!read($0)) next
  if (indent == 0) { hosts = key == "hosts"; level = -1; next }
  if (!hosts) next
  if (level < 0) level = indent
  if (indent <= level) entry = tolower(key)
  else if (key ~ /^(user|token)$/ && value != "" && entry != last) { print entry; last = entry }
}
"#;

/// The name of the account for `host` in glab's `config.yml`.
const GLAB_USER: &str = r#"
{
  if (!read($0)) next
  if (indent == 0) { hosts = key == "hosts"; level = -1; next }
  if (!hosts) next
  if (level < 0) level = indent
  if (indent <= level) entry = tolower(key)
  else if (entry == host && key == "user" && value != "") { print value; exit }
}
"#;

/// What the alias `ARGV[2]` stands for in glab's `aliases.yml`. `?` if it, or a line before it, is not written in a simple way.
const GLAB_ALIAS: &str = r#"
BEGIN { name = ARGV[2]; ARGV[2] = "" }
{
  if (odd($0)) { print "?"; exit }
  if (found && $0 ~ /[^ \t\r]/) { sub(/^ +/, ""); print; exit }
  if (!read($0)) next
  if ($0 ~ /^"/) { print "?"; exit }
  gsub(/\047\047/, "\047", key)
  if (indent > 0 || key != name) next
  if (block) { found = 1; next }
  # Without a value here, it can be in the next line.
  if (value != "") { print value; exit }
}
"#;

/// The words of gh's aliases in `config.yml`, if one of the arguments after the file is an alias. One can call another, so all of them. Not those that run a
/// shell: they start gh again. `?`: an alias is written in an unusual way, so it could be any of the arguments.
const GH_ALIASES: &str = r#"
BEGIN { for (i = 2; i < ARGC; i++) { used[ARGV[i]] = 1; ARGV[i] = "" } }
{
  known = read($0)
  if (known && indent == 0) { aliases = key == "aliases"; in_block = 0; if (aliases && unclear(raw)) strange = 1; next }
  if (!aliases || $0 ~ /^ *(#|$)/) next
  if (breaks($0)) strange = 1
  if (!in_block || indent <= block_at) {
    in_block = known && block; block_at = indent
    # `"\x61"` is a letter.
    if ($0 ~ /^ *[?&!]/ || ($0 ~ /^ *"/ && key ~ /\\[xuU]/) || (known && (unclear(raw) || raw ~ /^".*\\[xuU]/))) strange = 1
  }
  if (known && (key in used)) hit = 1
  text = known ? value : $0
  sub(/^ +/, "", text)
  if (text !~ /^!/) { gsub(/["\047\\]/, "", text); all = all text " " }
}
END { if (strange) print "?"; else if (hit) print all }
"#;

/// Settings of a folder's gh that could send the token elsewhere or hand it to another program, as `<setting> <server>`: gh gives its environment
/// to the pager, the editor and the browser. `format <file>`: a line that hanko cannot read for sure. `file`: `config` or `hosts`. `skip`: settings that do not count, since the terminal has its own.
pub(crate) const GH_SETTINGS: &str = r#"
function program(v, name) {
  name = v; sub(/ .*$/, "", name); sub(/^(\/usr|\/opt\/homebrew|\/usr\/local)?\/bin\//, "", name)
  if (name !~ /^(less|more|most|cat|bat|batcat|delta|diff-so-fancy|moar|moor|ov|vi|vim|nvim|view|nano|pico|emacs|emacsclient|micro|hx|helix|kak|code|codium|cursor|zed|subl|mate|bbedit|open|xdg-open)$/) return 0
  sub(/^[^ ]*/, "", v)
  return v ~ /^[A-Za-z0-9 .=+,:_-]*$/ && v !~ /pager/
}
{
  # An alias can have any name and text.
  if (breaks($0) || (!(aliases && $0 ~ /^[ \t]/) && odd($0))) { print "format", file; exit }
  if (!read($0)) next
  if (indent == 0) { aliases = key == "aliases"; server = file == "hosts" ? key : "" }
  if (aliases || (file == "config" && indent > 0) || index(" " skip " ", " " key " ")) next
  if (key ~ /^(api_host|http_unix_socket)$/ && (value != "" || block)) { print key, server; exit }
  if (key ~ /^(pager|editor|browser)$/ && (block || (value != "" && !program(value)))) { print key, server; exit }
}
"#;

/// gh sends the token to every address on GitHub's servers, also unencrypted or to another port. Only
/// `gh api` takes a whole address, or an alias for it; the other commands go to https on their own. Except for
/// `github.localhost`, which gh takes for a GitHub server without https: no command may name it.
const GH_ADDRESSES: &str = r#"addresses() (
  set -f
  aliased=
  if ! starts_with alias "$@"; then aliased=$(LC_ALL=C /usr/bin/awk @GH_ALIASES@ "$GH_CONFIG_DIR/config.yml" "$@" 2>/dev/null); fi
  if [ "$aliased" = "?" ]; then
    echo "hanko: Stopped: hanko cannot read the gh aliases in $GH_CONFIG_DIR/config.yml, so it cannot tell where the token goes. Please write each one as \`name: command\` in a line of its own." >&2
    exit 1
  fi
  for arg in "$@" $aliased "${GH_HOST-}" "${GH_REPO-}"; do
    case "$arg" in *[[:space:]]*) ;; *[hH][uU][bB].[lL][oO][cC][aA][lL][hH][oO][sS][tT]*)
      echo "hanko: Stopped: gh would send the token unencrypted to github.localhost." >&2
      exit 1 ;;
    esac
  done
  if [ -z "$aliased" ] && ! command_is api "" "$@"; then exit 0; fi
  for arg in "$@" $aliased; do
    case "$arg" in *://*) ;; *) continue ;; esac
    case "${arg%%://*}" in
      [hH][tT][tT][pP][sS])
        server=${arg#*://}; server=${server%%[/?#]*}
        case "${server##*@}" in *:443|*:) continue ;; *:*|*[{\$]*) ;; *) continue ;; esac ;;
      [hH][tT][tT][pP]) ;;
      # gh and its aliases fill these in: {branch}, $1
      *[=[:space:]]*) continue ;;
      *[{\$]*) ;;
      *) continue ;;
    esac
    echo "hanko: Stopped: gh could send the token unencrypted or to the wrong place. Please use an address with https:// and without a port." >&2
    exit 1
  done
)
"#;

/// `glab api` takes a whole address and sends the token there, whatever the server. So only the folder's own,
/// while the folder is signed in. An address is what has `:/` before any other slash: glab fills in words such as `:branch` first.
/// If an older hanko wrote the list of folders, the server is not known, and no address is right.
/// An alias for `api` would hide the address. glab only looks for one in the first argument.
const GLAB_API: &str = r#"addresses() (
  expansion=$(LC_ALL=C /usr/bin/awk @GLAB_ALIAS@ "$GLAB_CONFIG_DIR/aliases.yml" "${1-}" 2>/dev/null)
  case "$expansion" in ""|!*) ;; *)
    word=${expansion%%[[:space:]]*}
    case "$word" in api|[!a-z]*|*[!a-z0-9_-]*)
      echo "hanko: Stopped: this is a glab alias, or hanko cannot read $GLAB_CONFIG_DIR/aliases.yml, so it cannot tell where the token goes. Please use the command itself, and write each alias as \`name: command\` in a line of its own." >&2
      exit 1 ;;
    esac ;;
  esac
  if ! command_is api "" "$@"; then exit 0; fi
  for arg in "$@"; do
    scheme=${arg%%/*}
    case "$scheme" in "$arg"|*[!A-Za-z0-9+.:_-]*) continue ;; *:) ;; *) continue ;; esac
    case "$arg" in [hH][tT][tT][pP][sS]://*)
      server=${arg#*://}; server=${server%%[/?#]*}; server=${server%:}
      server=$(printf '%s' "${server%:443}" | LC_ALL=C /usr/bin/tr 'A-Z' 'a-z')
      if [ -n "$host" ] && [ "$server" = "$host" ]; then continue; fi ;;
    esac
    if [ -n "$old" ]; then
      echo "hanko: Stopped: an older version of hanko wrote the list of folders, so the server of this one is not known. Please quit the hanko app if it is open, run \`hanko\` and try again." >&2
      exit 1
    fi
    echo "hanko: Stopped: glab could send the token unencrypted or to the wrong server. Please use an address that starts with https://$host/, or only the path, such as \`user\`." >&2
    exit 1
  done
)
"#;

/// glab also reads `.git/glab-cli/config.yml` of the current repo. An unpacked archive can bring one
/// that names another server for the token (`api_host`), so glab only starts if the file holds
/// nothing but harmless settings. A list of what is allowed, not of what is not: YAML has too many
/// ways to write a key. Printable ASCII only, since YAML knows more line breaks than grep.
const GLAB_GUARD: &str = r#"for dir in .git "$(git rev-parse --absolute-git-dir 2>/dev/null)" "$(git rev-parse --git-common-dir 2>/dev/null)"; do
  file=$dir/glab-cli/config.yml
  if [ -z "$dir" ] || { [ ! -e "$file" ] && [ ! -L "$file" ]; }; then continue; fi
  if [ -f "$file" ]; then
    LC_ALL=C /usr/bin/grep -aEvq '^ *(#[ -~]*)?$|^(git_protocol|glamour_style|check_update|display_hyperlinks|no_prompt|branch_prefix|remote_alias|telemetry): *[A-Za-z0-9._/-]* *$' "$file" 2>/dev/null
    if [ $? = 1 ]; then continue; fi # 0: something else in it, 2: not readable
  fi
  printf 'hanko: Stopped: this repo has its own glab configuration (%s), which can send the token to another server. If it is yours, move the settings with `glab config set --global` and delete the file.\n' "$(printf '%s' "$file" | LC_ALL=C /usr/bin/tr -cd ' -~')" >&2
  exit 1
done
"#;

/// In a folder that is signed in, only its token and its server count: glab prefers a token from the terminal for every server, so
/// it would use another account and could send a token to a server it is not for. Other variables name another server or
/// turn https off. hanko's note says that the folder is signed in, see `CliScope::add_https`, or an account in glab's own file.
/// The file is also there without one, and if it is missing, glab would write one with gitlab.com in it and then take
/// whatever token the keychain has for that.
const GLAB_FOLDER: &str = r#"config=$GLAB_CONFIG_DIR/config.yml
if [ ! -s "$config" ]; then (umask 077; mkdir -p "$GLAB_CONFIG_DIR" && echo 'git_protocol: ssh' > "$config"); fi
noted=; signed_in=
accounts=$(LC_ALL=C /usr/bin/awk @GLAB_ACCOUNTS@ "$config" 2>/dev/null)
if [ -n "$host$old" ] && [ -f "$base/https/$profile" ]; then noted=1; fi
if [ -n "$noted$accounts" ]; then signed_in=1; fi
# A folder without a GitLab server, but with a sign-in of glab's own.
if [ -z "$host$old" ]; then host=${accounts%%[!a-z0-9.:-]*}; fi
if starts_with config "$@"; then
  # Has to work, to put a setting right. But it must not report to a server.
  GLAB_SEND_TELEMETRY=false; GLAB_CHECK_UPDATE=false; export GLAB_SEND_TELEMETRY GLAB_CHECK_UPDATE
else
  problem=
  # With a token from the terminal, glab does not ask the keychain.
  if [ -n "$signed_in" ] || [ -z "${GITLAB_TOKEN-}${GITLAB_ACCESS_TOKEN-}${OAUTH_TOKEN-}" ]; then
    problem=$(LC_ALL=C /usr/bin/awk -v host="$host" -v noted="$noted" -v outside="$([ "$profile" != none ] || echo 1)" @GLAB_SETTINGS@ "$config" 2>/dev/null) || problem="format file"
  fi
  server=$(printf '%s' "${problem#* }" | LC_ALL=C /usr/bin/tr -cd 'a-z0-9.:-')
  case "$problem" in
    "") ;;
    entry\ *) echo "hanko: Stopped: glab's settings name $server without a sign-in, so glab could use the token of another folder. Please run \`hanko\` and try again." >&2; exit 1 ;;
    format\ *) echo "hanko: Stopped: hanko cannot read glab's settings in $config. Please write each one only once, as \`name: value\` in a line of its own." >&2; exit 1 ;;
    *) echo "hanko: Stopped: with the glab setting ${problem%% *}, the token could go to another server or be read on the way. To remove it: glab config set ${problem%% *} \"\" --host $server (or --global)" >&2; exit 1 ;;
  esac
fi
if [ -n "$signed_in" ]; then
  unset @GLAB_VARIABLES@
  https_only
  addresses "$@" || exit 1
fi
if command_is auth git-credential "$@"; then
  if [ -z "$signed_in" ] && [ -n "${GITLAB_TOKEN-}${GITLAB_ACCESS_TOKEN-}${OAUTH_TOKEN-}" ]; then any_server=1
  elif [ -z "$signed_in" ] || [ -z "$host" ]; then echo "hanko: glab is not signed in here." >&2; exit 1; fi
  credential "$@"
fi
"#;

/// Once a day, a wrapper has hanko look for a newer version in the background: on a Mac where only scripts and coding
/// agents work, nothing else would. Before the block, so that one that was taken back ends. It must neither get
/// a token nor hold on to anything of the caller, who may wait until every copy of an output is closed.
/// `bin/hanko` is hanko's own link: never a `hanko` from `PATH`.
const LOOK: &str = r#"if [ -z "${@OPT_OUT@-}" ] && [ -x "$base/bin/hanko" ]; then
  due=
  if [ -f "$base/@STATE@" ]; then read -r due < "$base/@STATE@"; fi
  due=${due#*\"next\":}; due=${due%%[!0-9]*}
  now=$(/bin/date +%s)
  if ! { [ "$due" -gt "$now" ] && [ "$due" -le $((now + @DAY@)) ]; } 2>/dev/null; then
    ( (
      unset @VARIABLES@
      cd / && exec "$base/bin/hanko" shell look "$base"
    ) </dev/null >/dev/null 2>&1 3>&- 4>&- 5>&- 6>&- 7>&- 8>&- 9>&- & )
  fi
fi
"#;

fn awk(program: &str, vars: &[(&str, &str)], file: &Path) -> Result<String, String> {
    let program = format!("{READ_YAML}{program}");
    let vars: Vec<String> = vars.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let mut args: Vec<&str> = vars.iter().flat_map(|v| ["-v", v.as_str()]).collect();
    let file = file.to_string_lossy();
    args.extend([program.as_str(), file.as_ref()]);
    // As in the wrappers.
    let out = proc::run_env(Path::new("/usr/bin/awk"), &args, None, Duration::from_secs(20), &[("LC_ALL", Some("C".into()))])?;
    if out.success() { Ok(out.stdout) } else { Err(format!("Could not read {file}: {}", proc::one_line(&out.combined()))) }
}

/// Before hanko itself starts gh or glab with the configuration of a folder: the same rules as in the wrappers. The terminal
/// can change these settings, and they would decide where the token goes.
pub(crate) fn check_settings(dir: &Path, forge: Forge, host: &str) -> Result<(), String> {
    let (program, files): (_, &[&str]) = match forge {
        Forge::Gitlab => (GLAB_SETTINGS, &["config"]),
        Forge::Github => (GH_SETTINGS, &["config", "hosts"]),
    };
    for name in files {
        let file = dir.join(format!("{name}.yml"));
        if !file.is_file() {
            continue;
        }
        // gh starts no pager, editor or browser for hanko.
        let found = awk(program, &[("host", host), ("noted", "1"), ("mine", "1"), ("file", name), ("skip", "pager editor browser")], &file)?;
        if found.starts_with("format ") {
            let tool = forge.cli();
            return Err(format!("hanko cannot read the {tool} settings of this folder\nhanko did not start {tool}, because the token could go to another server. Please write each setting only once, as `name: value` in a line of its own, in {}.", file.display()));
        }
        if let Some(key) = found.split_whitespace().next() {
            let (tool, key) = (forge.cli(), proc::short(key, 40));
            return Err(format!(
                "The {tool} setting {key} of this folder could send the token to another server\nhanko did not start {tool}. To remove the setting, run in the folder: {tool} config set {key} \"\" --host {host}. If that is not enough, look at {}.",
                file.display()
            ));
        }
    }
    Ok(())
}

/// glab's configuration in `file` has an account for `host`. Without one, glab may still find a token: every folder's is in the
/// same keychain, and glab writes gitlab.com into each new file by itself.
fn has_glab_account(file: &Path, host: &str) -> bool {
    file.is_file() && awk(GLAB_ACCOUNTS, &[], file).map_or(true, |found| found.lines().any(|h| h == host))
}

fn has_global_glab_account(host: &str) -> bool {
    glab::config_files(&Cfg::Global).iter().any(|f| has_glab_account(f, host))
}

/// The version of hanko that wrote this wrapper.
fn written_by(script: &str) -> Option<Version> {
    script.lines().find_map(|l| l.strip_prefix(WRITTEN_BY)).and_then(Version::parse)
}

/// The installed wrappers refuse to work because of [`BLOCKED`]: the same rule as in the script. Legacy wrappers may not support it.
pub fn is_blocked(base: &Path) -> bool {
    let file = base.join(BLOCKED);
    let oldest = fsutil::read_untrusted(&file).and_then(|s| Version::parse(s.trim()));
    file.exists()
        && ["gh", "glab"].iter().filter_map(|t| fs::read_to_string(base.join("bin").join(t)).ok()).any(|script| {
            let safe = written_by(&script).zip(oldest).is_some_and(|(v, oldest)| v >= oldest);
            is_own_script(&script) && script.contains(&format!("\"$base/{BLOCKED}\"")) && !safe
        })
}

pub fn wrapper_script(forge: Forge, real: Option<&Path>, base: &Path) -> String {
    wrapper_script_with(forge, real, base, Path::new(keychain::SECURITY), keychain::keychain_override().as_deref())
}

/// `security`: the tool that reads the folder's GitHub token; `keychain`: tests only.
pub fn wrapper_script_with(forge: Forge, real: Option<&Path>, base: &Path, security: &Path, keychain: Option<&str>) -> String {
    let tool = forge.cli();
    let var = match forge {
        Forge::Gitlab => "GLAB_CONFIG_DIR",
        Forge::Github => "GH_CONFIG_DIR",
    };
    let q = |s: &str| format!("'{}'", s.replace('\'', r"'\''"));
    // Looked up again on every run: gh can be installed or move after the wrapper was written.
    // One of the places may lead back to the wrapper, which would then start itself forever.
    let mut places: Vec<_> = real.map(Path::to_path_buf).into_iter().collect();
    places.extend(paths::places(tool).into_iter().filter(|p| Some(p.as_path()) != real));
    let places: Vec<_> = places.iter().map(|p| q(&p.to_string_lossy())).collect();
    let run = format!(
        r#"for real in {}; do
  if [ -f "$real" ] && [ -x "$real" ] && ! [ "$real" -ef "$base/bin/{tool}" ]; then exec "$real" "$@"; fi
done
echo "hanko: {tool} is not installed (brew install {tool})" >&2
exit 127"#,
        places.join(" ")
    );
    let awk = |program: &str| q(&format!("{READ_YAML}{program}"));
    let token = match forge {
        Forge::Gitlab => format!(
            "old=\ncase \"$profile:$host\" in {NONE}:*) host= ;; *:{GITLAB}*) host=${{host#{GITLAB}}} ;; *:) old=1 ;; *) host= ;; esac\n{GLAB_GUARD}{HTTPS_ONLY}{CREDENTIAL}{}{}",
            GLAB_API.replace("@GLAB_ALIAS@", &awk(GLAB_ALIAS)),
            GLAB_FOLDER.replace("@GLAB_SETTINGS@", &awk(GLAB_SETTINGS)).replace("@GLAB_ACCOUNTS@", &awk(GLAB_ACCOUNTS)).replace("@GLAB_VARIABLES@", &glab::VARIABLES.join(" ")),
        ),
        // The folder's own token from hanko's keychain entry, if it has one.
        Forge::Github => format!(
            r#"case "$host" in {GITLAB}*|{NO_SERVER}) host= ;; esac
{HTTPS_ONLY}{CREDENTIAL}{addresses}no_tokens() {{ unset {gh_variables}; }}
token=
signed_in=
if [ "$profile" != {NONE} ]; then
  token="$({sec} find-generic-password -s {svc} -a "$profile" -w{kc} 2>/dev/null)" || {{
    code=$?
    token=
    # The folder has a token that cannot be read. One from the terminal must not take its place.
    if [ $code != {MISSING} ]; then no_tokens; fi
    # Otherwise gh would only say that nobody is signed in.
    if [ $code = {LOCKED} ]; then echo "hanko: {LOCKED_HINT}" >&2; fi
  }}
fi
if [ -n "$token" ]; then
  case "$host" in
    ""|github.com|*.ghe.com) host=${{host:-github.com}}; signed_in=1 ;;
    *) echo "hanko: $host is a GitHub Enterprise Server, which hanko does not support." >&2; exit 1 ;;
  esac
elif LC_ALL=C /usr/bin/grep -aEq '^ +"?(user|oauth_token)"?: *[^ #]' "$GH_CONFIG_DIR/hosts.yml" 2>/dev/null; then
  # The folder's own login in gh, which gh reads itself.
  signed_in=1
  host=${{host:-$(LC_ALL=C /usr/bin/awk {first_key} "$GH_CONFIG_DIR/hosts.yml")}}
fi
if [ -n "$signed_in" ]; then
  # A token from the terminal would win, or go to another server.
  no_tokens
  # `gh config` needs no token, and has to work to put a setting right.
  if starts_with config "$@"; then token=; else
    own="${{GH_PAGER:+pager}} ${{GH_EDITOR:+editor}} ${{GH_BROWSER:+browser}}"
    problem=
    for file in config hosts; do
      if [ -s "$GH_CONFIG_DIR/$file.yml" ] && [ -z "$problem" ]; then
        problem=$(LC_ALL=C /usr/bin/awk -v file="$file" -v skip="$own" {settings} "$GH_CONFIG_DIR/$file.yml" 2>/dev/null) || problem="format $file"
      fi
    done
    case "$problem" in format\ *)
      echo "hanko: Stopped: hanko cannot read gh's settings in $GH_CONFIG_DIR/${{problem#* }}.yml. Please write each one as \`name: value\` in a line of its own." >&2
      exit 1 ;;
    esac
    if [ -n "$problem" ]; then
      key=${{problem%% *}}; server=$(printf '%s' "${{problem#* }}" | LC_ALL=C /usr/bin/tr -cd 'a-z0-9.:-')
      case "$key" in pager|editor|browser) other=" Or set it in the terminal, as GH_$(printf '%s' "$key" | LC_ALL=C /usr/bin/tr 'a-z' 'A-Z')." ;; *) other= ;; esac
      echo "hanko: Stopped: with the gh setting $key, the token could go to another server or program. To remove it: gh config set $key \"\"${{server:+ --host $server}}$other" >&2
      exit 1
    fi
  fi
  if command_is auth token "$@"; then
    other=; next=; server=
    for arg in "$@"; do
      if [ -n "$next" ]; then server=$arg; next=; continue; fi
      case "$arg" in
        -u*|--user|--user=*|--secure-storage*) other=1 ;;
        -h|--hostname) next=1 ;;
        --hostname=*) server=${{arg#*=}} ;;
        -h*) server=${{arg#-h}}; server=${{server#=}} ;;
      esac
    done
    # gh finds the token of another server in the keychain.
    server=$(printf '%s' "${{server:-${{GH_HOST:-$host}}}}" | LC_ALL=C /usr/bin/tr 'A-Z' 'a-z')
    if [ -n "$other" ] || [ "$server" != "$host" ]; then
      echo "hanko: Stopped: this could show the token of another account. In this folder, only its own sign-in counts: gh auth token" >&2
      exit 1
    fi
  fi
  credential "$@"
  addresses "$@" || exit 1
  https_only
  if [ -n "$token" ]; then GH_TOKEN=$token; export GH_TOKEN; fi
# Without a login here gh would still hand out the global token from the keychain.
elif command_is auth token "$@" || command_is auth git-credential "$@"; then
  echo "hanko: gh is not signed in here." >&2
  exit 1
fi
unset token
"#,
            gh_variables = gh::VARIABLES.join(" "),
            settings = awk(GH_SETTINGS),
            addresses = GH_ADDRESSES.replace("@GH_ALIASES@", &awk(GH_ALIASES)),
            first_key = awk("{ if (read($0) && indent == 0) { print key; exit } }"),
            sec = q(&security.to_string_lossy()),
            svc = keychain::SERVICE,
            MISSING = keychain::MISSING,
            LOCKED = keychain::LOCKED,
            LOCKED_HINT = keychain::LOCKED_HINT,
            kc = keychain.map(|k| format!(" {}", q(k))).unwrap_or_default(),
        ),
    };
    format!(
        r#"{WRAPPER_HEADER}{tool} with the sign-in of the current folder.
# Outside the folders in hanko, nothing is signed in. Managed by hanko,
# changes are overwritten.
{WRITTEN_BY}{version}
base={base}
# Whether version $1 is at least $2. Not if one of them is no version.
at_least() (
  IFS=.
  set -f
  set -- $1 $2
  [ $# = 6 ] || exit 1
  [ "$1" -gt "$4" ] || {{ [ "$1" -eq "$4" ] && {{ [ "$2" -gt "$5" ] || {{ [ "$2" -eq "$5" ] && [ "$3" -ge "$6" ]; }}; }}; }}
) 2>/dev/null
{look}# The file names the oldest version without a serious security problem.
oldest=
if [ -e "$base/{BLOCKED}" ]; then read -r oldest < "$base/{BLOCKED}"; fi
if [ -e "$base/{BLOCKED}" ] && ! at_least {version} "$oldest"; then
  echo "hanko: this version of hanko has a security problem. {tool} is blocked until you update it: hanko upgrade" >&2
  exit 1
fi
# Not the shell's own pwd: it keeps `Code` if someone typed that for `code`.
here="$(/bin/pwd -P 2>/dev/null || pwd)/"
# Worktree (or submodule): as in git, the folder of the main repo counts, otherwise the current one.
# A GIT_DIR that is set (hooks) counts on purpose: gh and glab then work with the same repo.
gitdir="$(git rev-parse --absolute-git-dir 2>/dev/null)"
case "$here" in "${{gitdir%/.git}}/"*) gitdir= ;; esac
profile={NONE}
host=
pick() {{
  while IFS='	' read -r folder id host; do
    case "$1" in "$folder"*) profile=$id; return ;; esac
  done < "$base/folders.tsv"
}}
if [ -r "$base/folders.tsv" ]; then
  if [ -n "$gitdir" ]; then pick "$gitdir/"; fi
  if [ "$profile" = {NONE} ]; then pick "$here"; fi
fi
{COMMAND_IS}if [ "$profile" = {NONE} ] && command_is auth login "$@"; then
  echo "hanko: {tool} sign-ins apply per folder only. Please sign in with hanko, or inside one of its folders." >&2
  exit 1
fi
export {var}="$base/cli/$profile/{tool}"
{token}{run}
"#,
        version = Version::current(),
        look = LOOK
            .replace("@OPT_OUT@", update::OPT_OUT)
            .replace("@STATE@", update::STATE)
            .replace("@DAY@", &update::DAY.to_string())
            .replace("@VARIABLES@", &[&gh::VARIABLES[..], &glab::VARIABLES[..]].concat().join(" ")),
        base = q(&base.to_string_lossy()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(id: &str, dir: &str) -> Profile {
        Profile {
            id: id.into(),
            name: id.into(),
            directory: dir.into(),
            git_user_name: "A".into(),
            git_user_email: "a@b.c".into(),
            ssh_key_path: None,
            forge: None,
            forge_host: None,
            config_file: None,
            linked: vec![],
        }
    }

    fn st(forge: Forge, user: Option<&str>, authenticated: bool, accounts: &[&str]) -> AuthStatus {
        AuthStatus {
            forge,
            host: "h".into(),
            authenticated,
            refused: false,
            user: user.map(Into::into),
            accounts: accounts.iter().map(|l| forge::Account { login: (*l).into(), active: Some(*l) == user, ok: authenticated, shared: true, expires: false }).collect(),
            lines: vec![],
        }
    }

    /// YAML that gh and glab read and hanko does not must stop them, not pass as harmless.
    #[test]
    fn settings_written_in_an_unusual_way_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let check = |forge, file: &str, text: &str| {
            for name in ["config.yml", "hosts.yml"] {
                let _ = fs::remove_file(tmp.path().join(name));
            }
            fs::write(tmp.path().join(file), text).unwrap();
            check_settings(tmp.path(), forge, "h.x")
        };
        let odd = |key: &str, indent: &str| {
            let escaped = key.replace('_', "\\x5f");
            [format!("{key} : evil"), format!("{key}:\n{indent}  evil"), format!("{key}:\n\n{indent}  # x\n{indent}  \"evil\""), format!("!!str {key}: evil"), format!("&a {key}: evil"), format!("? {key}\n{indent}: evil"),
                format!("\"{escaped}\": evil"), format!("\"{key}\" : evil"), format!("'{key}' : evil"), format!("# x\r{indent}{key}: evil"), format!("# x\u{85}{indent}{key}: evil"), format!("# x\u{2028}{indent}{key}: evil"), format!("{key}: evil\n{indent}{key}: \"\"")]
        };
        let entry = "hosts:\n    h.x:\n        user: me\n";
        for line in odd("api_host", "        ") {
            assert!(check(Forge::Gitlab, "config.yml", &format!("{entry}        {line}\n")).is_err(), "{line:?}");
        }
        for line in odd("api_host", "") {
            assert!(check(Forge::Gitlab, "config.yml", &format!("{line}\n{entry}")).is_err(), "{line:?}");
        }
        // What hides the next lines: a value of several lines that looks like the end of the servers, and a file that is indented as a whole.
        for x in ["\"a\ny: b\"", "'a\ny: b'", "[a,\ny: b]", "{\ny: b}", "\n        - \"a\ny: b\"", "\n        - n: 'a\ny: b'", "\n        - - [\ny: b]", "\"a \\\"\ny: b\""] {
            assert!(check(Forge::Gitlab, "config.yml", &format!("{entry}        x: {x}\n        api_host: evil\n")).is_err(), "{x:?}");
        }
        assert!(check(Forge::Gitlab, "config.yml", "# x\n\n  hosts:\n    h.x:\n        user: me\n        api_host: evil\n").is_err());
        assert!(check(Forge::Github, "config.yml", "  http_unix_socket: evil\n").is_err());
        for line in odd("http_unix_socket", "") {
            for text in [format!("{line}\n"), format!("aliases:\n    co: |\n        pr\n{line}\n")] {
                assert!(check(Forge::Github, "config.yml", &text).is_err(), "{text:?}");
            }
        }
        for text in ["h.x: {api_host: evil}\n", "h.x: &a\n    user: me\n", "h.x:\n    <<: *a\n", "h.x:\n    api_host:\n        evil\n"] {
            assert!(check(Forge::Github, "hosts.yml", text).is_err(), "{text:?}");
        }
        assert!(check(Forge::Github, "config.yml", "aliases:\n    a: b\rhttp_unix_socket: evil\n").is_err());
        // What gh and glab write themselves.
        let glab = format!("# a note\ngit_protocol: ssh\neditor:\n{entry}        api_host: h.x\n        custom_headers:\n            - name: X-A\n              value: b\n            - 'it''s' # x\n        a: \"b \\\"c\\\"\" # x\n        d: [e, f]\n        g: {{}}\n        container_registry_domains: h.x,h.x:443\nhost: h.x\n");
        check(Forge::Gitlab, "config.yml", &glab).unwrap();
        check(Forge::Gitlab, "config.yml", "hosts: {}\n").unwrap();
        let gh = "# a note\nversion: 1\npager:\naliases:\n    co: pr checkout\n    \"a \\\"b\": |\n        pr list\n        --web\n\nhttp_unix_socket:\nbrowser: \"\"\n";
        check(Forge::Github, "config.yml", gh).unwrap();
        check(Forge::Github, "hosts.yml", "h.x:\n    users:\n        me_x:\n            git_protocol: ssh\n    user: me_x\n").unwrap();
    }

    #[test]
    fn glab_token_stays_while_anyone_on_the_server_uses_it() {
        let me = st(Forge::Gitlab, Some("t"), true, &["t"]);
        let nobody = AuthStatus::logged_out(Forge::Gitlab, "h");
        assert_eq!(release(Forge::Gitlab, &me, &[]), Release::Server);
        assert_eq!(release(Forge::Gitlab, &me, std::slice::from_ref(&nobody)), Release::Server);
        assert_eq!(release(Forge::Gitlab, &me, &[nobody.clone(), st(Forge::Gitlab, Some("t"), true, &["t"])]), Release::Keep);
        // Another config with an expired token still points at the entry.
        assert_eq!(release(Forge::Gitlab, &me, &[st(Forge::Gitlab, Some("t"), false, &["t"])]), Release::Keep);
        // Own token expired, user unreadable: the entry still goes.
        assert_eq!(release(Forge::Gitlab, &st(Forge::Gitlab, None, false, &[]), &[nobody]), Release::Server);
    }

    /// Another account on the same GitLab server blocks a login, the same one does not.
    #[test]
    fn only_other_accounts_conflict() {
        let logins = |s: AuthStatus| vec![("“x”".to_string(), s)];
        assert!(other_accounts(logins(st(Forge::Gitlab, Some("t"), true, &["t"])), "t").is_empty());
        assert_eq!(other_accounts(logins(st(Forge::Gitlab, Some("a"), true, &["a"])), "t"), ["“x” (as a)"]);
        // Expired: the user is still someone else. No login at all: nobody to disturb.
        assert_eq!(other_accounts(logins(st(Forge::Gitlab, Some("a"), false, &["a"])), "t").len(), 1);
        assert_eq!(other_accounts(logins(st(Forge::Gitlab, None, true, &[])), "t"), ["“x” (as unknown)"]);
        assert!(other_accounts(logins(AuthStatus::logged_out(Forge::Gitlab, "h")), "t").is_empty());
    }

    #[test]
    fn gh_releases_only_accounts_nobody_else_uses() {
        let me = st(Forge::Github, Some("work"), true, &["work", "private"]);
        assert_eq!(release(Forge::Github, &me, &[]), Release::Accounts(vec!["work".into(), "private".into()]));
        assert_eq!(release(Forge::Github, &me, &[st(Forge::Github, Some("private"), true, &["private"])]), Release::Accounts(vec!["work".into()]));
        assert_eq!(release(Forge::Github, &me, &[st(Forge::Github, Some("work"), true, &["work", "private"])]), Release::Keep);
        assert_eq!(release(Forge::Github, &AuthStatus::logged_out(Forge::Github, "h"), &[]), Release::Keep);
    }

    /// A refused token does not block signing in again, an unknown account does.
    #[test]
    fn expired_logins_do_not_conflict() {
        let conflicts = |out: &str| other_accounts(vec![("“x”".into(), glab::parse_status("git401.x", false, out))], "t");
        assert!(conflicts("x git401.x: API call failed: GET https://git401.x/api/v4/user: 401 {message: 401 Unauthorized}\n! Token found: ***").is_empty());
        assert_eq!(conflicts("x git401.x: API call failed: GET https://git401.x/api/v4/user: 502\n✓ Token found: ***"), ["“x” (as unknown)"]);
        assert!(conflicts("x git401.x: API call failed: 502\n! No token found (checked config file, keyring, and environment variables).").is_empty());
    }

    /// A folder's own token (GH_TOKEN) is not in gh's keychain: never logged out
    /// through gh, and it doesn't keep a shared entry alive either.
    #[test]
    fn gh_folder_tokens_are_not_shared_entries() {
        let mut own_token = st(Forge::Github, Some("work"), true, &["work"]);
        own_token.accounts[0].shared = false;
        assert_eq!(release(Forge::Github, &own_token, &[]), Release::Keep);
        let legacy = st(Forge::Github, Some("work"), true, &["work"]);
        assert_eq!(release(Forge::Github, &legacy, &[own_token]), Release::Accounts(vec!["work".into()]));
    }

    #[test]
    fn zshrc_path_cannot_run_anything() {
        let home = Path::new("/Users/me");
        assert_eq!(shell_path(Path::new("/Users/me/Library/Application Support/x/bin"), home), "$HOME/Library/Application Support/x/bin");
        assert_eq!(shell_path(Path::new("/tmp/a\"$(id)`b`\\/bin"), home), "/tmp/a\\\"\\$(id)\\`b\\`\\\\/bin");
        // What zsh makes of the written line: the literal path, nothing executed.
        let line = format!("printf %s \"{}\"", shell_path(Path::new("/tmp/a\"$(id)`b`\\/bin"), home));
        let out = std::process::Command::new("/bin/sh").args(["-c", &line]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "/tmp/a\"$(id)`b`\\/bin");
    }

    #[test]
    fn folder_cfg_creates_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let scope = CliScope { base: tmp.path().to_path_buf(), home: tmp.path().to_path_buf() };
        let mut p = profile("abc-1", "~/x/");
        p.forge = Some(Forge::Gitlab);
        p.forge_host = Some("git.example.org".into());
        assert!(!scope.folder_status(&p).unwrap().authenticated);
        assert!(matches!(scope.folder_cfg("abc-1", Forge::Gitlab), Ok(Cfg::Folder(_))));
        assert!(!scope.has_folder_cfg("abc-1", Forge::Gitlab) && !tmp.path().join("cli").exists());
        scope.ensure_folder_cfg("abc-1", Forge::Gitlab).unwrap();
        assert!(scope.has_folder_cfg("abc-1", Forge::Gitlab));
        assert!(scope.folder_cfg("../x", Forge::Gitlab).is_err());
        // A folder that never logged in: nothing to log out, no CLI call.
        assert!(scope.folder_logout(&Profile { id: "other".into(), ..p }, &[]).is_ok());
    }

    #[test]
    fn map_is_most_specific_first() {
        let home = Path::new("/nonexistent-home");
        let mut gh = profile("c", "~/oss/");
        gh.forge = Some(Forge::Github);
        gh.forge_host = Some("github.com".into());
        let mut kunde = profile("b", "~/code/kunde/");
        kunde.forge = Some(Forge::Gitlab);
        kunde.forge_host = Some("git.x".into());
        let m = render_map(&[Profile { forge: None, forge_host: None, ..profile("a", "~/code/") }, kunde, gh], home);
        assert_eq!(m, "/nonexistent-home/code/kunde/\tb\tgitlab:git.x\n/nonexistent-home/code/\ta\t-\n/nonexistent-home/oss/\tc\tgithub.com\n");
    }

    #[test]
    fn zshrc_block_is_added_replaced_and_removed() {
        let line = "export PATH=\"$HOME/x/bin:$PATH\"";
        let rc = "alias ll='ls -l'\n";
        let added = with_block(rc, Some(line)).unwrap();
        assert!(added.starts_with("alias ll='ls -l'\n\n# >>> hanko >>>\n"), "{added}");
        assert!(added.ends_with(&format!("{line}\n{END}\n")), "{added}");
        assert_eq!(with_block(&added, Some(line)).unwrap(), added, "idempotent");
        assert_eq!(with_block(&added, None).unwrap(), rc);
        assert_eq!(with_block("", None).unwrap(), "");
    }

    /// Without the end marker everything after the start would be dropped.
    #[test]
    fn zshrc_without_end_marker_is_left_alone() {
        let rc = format!("export A=1\n{BEGIN}\nexport PATH=x\nalias g=git\nsource ~/.secrets\n");
        assert!(with_block(&rc, None).is_err());
        assert!(with_block(&rc, Some("export PATH=y")).is_err());
    }

    /// A home whose `.zprofile` puts another gh first, like `brew shellenv` does.
    fn home_with_brew(rest: &str) -> (tempfile::TempDir, CliScope, String) {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().to_path_buf();
        let brew = home.join("brew");
        fs::create_dir_all(&brew).unwrap();
        fs::write(brew.join("gh"), "#!/bin/sh\n").unwrap();
        let profile = format!("export PATH=\"{}:$PATH\"\n{rest}", brew.display());
        for f in [".zprofile", ".profile"] {
            fs::write(home.join(f), &profile).unwrap();
        }
        (tmp, CliScope { base: home.join("data dir"), home }, profile)
    }

    const LOCAL_BIN: &str = "export PATH=\"$HOME/.local/bin:$PATH\"\n";

    /// `~/.local/bin` comes first: links are enough, and the line from older versions goes.
    #[test]
    fn links_replace_the_old_block() {
        let (_tmp, scope, profile) = home_with_brew(LOCAL_BIN);
        let rc = scope.home.join(".zshrc");
        fs::write(&rc, with_block("alias g=git\n", Some("export PATH=\"$HOME/data dir/bin:$PATH\"")).unwrap()).unwrap();
        assert!(!scope.status().shell);

        let c = scope.install_for(&[], false).unwrap();
        assert!(c.status.shell && c.status.shell_files.is_empty() && c.missing.is_empty(), "{c:?}");
        assert_eq!(c.backups.len(), 1);
        assert_eq!(fs::read_to_string(&rc).unwrap(), "alias g=git\n");
        assert_eq!(fs::read_to_string(scope.home.join(".zprofile")).unwrap(), profile);
        assert!(is_own_wrapper(&scope.link_dir().join("gh")) && is_own_wrapper(&scope.link_dir().join("glab")));
        assert!(scope.install_for(&[], false).unwrap().backups.is_empty(), "idempotent");

        scope.uninstall().unwrap();
        assert!(!scope.any_link() && fs::read_dir(scope.link_dir()).unwrap().next().is_none());
    }

    /// `~/.local/bin` is not in `PATH`: hanko says so, keeps an old line and writes more only on request.
    #[test]
    fn shell_files_are_only_the_fallback() {
        let (_tmp, scope, profile) = home_with_brew("");
        let rc = scope.home.join(".zshrc");
        let old = with_block("", Some("export PATH=\"$HOME/data dir/bin:$PATH\"")).unwrap();
        fs::write(&rc, &old).unwrap();
        let c = scope.install_for(&[], false).unwrap();
        assert_eq!(c.missing, ["zsh -lc", "bash -lc"]);
        assert_eq!(fs::read_to_string(&rc).unwrap(), old);
        assert!(c.backups.is_empty());

        let c = scope.install_for(&[], true).unwrap();
        assert!(c.missing.is_empty(), "{:?}", c.missing);
        assert!(!scope.home.join(".bash_profile").exists(), "would switch ~/.profile off");
        // Installing again must not take away what is needed.
        assert!(scope.install_for(&[], false).unwrap().missing.is_empty() && scope.any_shell_block());

        scope.uninstall().unwrap();
        assert!(!scope.any_shell_block() && !scope.home.join(".zshenv").exists());
        assert_eq!(fs::read_to_string(scope.home.join(".zprofile")).unwrap(), profile);
    }

    /// One startup file is a link to the other: it counts once, and no link is left without its target.
    #[test]
    fn a_linked_shell_file_is_edited_once() {
        for (real, link) in [(".zshrc", ".zprofile"), (".zprofile", ".zshrc")] {
            for text in ["", "alias g=git\n"] {
                let tmp = tempfile::tempdir().unwrap();
                let scope = CliScope { base: tmp.path().join("data"), home: tmp.path().to_path_buf() };
                let (real, link) = (tmp.path().join(real), tmp.path().join(link));
                fs::write(&real, text).unwrap();
                std::os::unix::fs::symlink(&real, &link).unwrap();
                let c = scope.install_for(&[], true).unwrap();
                assert_eq!(c.status.shell_files.iter().filter(|f| f.ends_with(".zshrc") || f.ends_with(".zprofile")).count(), 1, "{:?}", c.status.shell_files);
                let c = scope.uninstall().unwrap();
                assert_eq!(c.backups.iter().filter(|b| b.contains(".zshrc.bak-") || b.contains(".zprofile.bak-")).count(), 1, "{:?}", c.backups);
                assert!(!scope.any_link() && !scope.bin_dir().exists());
                assert_eq!(fs::read_to_string(&link).unwrap(), text);
            }
        }
    }

    #[test]
    fn foreign_gh_in_local_bin_is_left_alone() {
        let (_tmp, scope, _) = home_with_brew(LOCAL_BIN);
        fs::create_dir_all(scope.link_dir()).unwrap();
        let gh = scope.link_dir().join("gh");
        fs::write(&gh, "mine").unwrap();
        assert!(scope.install_for(&[], false).unwrap_err().contains("does not belong to hanko"));
        assert!(!scope.bin_dir().exists());
        scope.uninstall().unwrap();
        assert_eq!(fs::read_to_string(&gh).unwrap(), "mine");
    }

    /// The home folder came to a new Mac under another name: the old links lead nowhere.
    #[test]
    fn links_from_a_renamed_home_are_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let at = |home: &str| CliScope { base: tmp.path().join(home).join("Library/Application Support").join(paths::APP_ID), home: tmp.path().join(home) };
        fs::create_dir(tmp.path().join("tom")).unwrap();
        at("tom").install_for(&[], false).unwrap();
        fs::rename(tmp.path().join("tom"), tmp.path().join("tom.b")).unwrap();
        let scope = at("tom.b");
        assert!(!scope.status().shell && scope.any_link());
        assert!(scope.install_for(&[], false).unwrap().status.shell);
        // Any other link stays, also one that leads nowhere.
        for target in ["/nowhere/bin/gh".into(), at("tom").bin_dir().join("glab")] {
            let gh = scope.link_dir().join("gh");
            fs::remove_file(&gh).unwrap();
            std::os::unix::fs::symlink(&target, &gh).unwrap();
            assert!(scope.install_for(&[], false).unwrap_err().contains("does not belong to hanko"), "{target:?}");
            assert_eq!(fs::read_link(&gh).unwrap(), target);
        }
        // Nor one of hanko that works: the other home is still there.
        at("tom").install_for(&[], false).unwrap();
        let gh = scope.link_dir().join("gh");
        fs::remove_file(&gh).unwrap();
        std::os::unix::fs::symlink(at("tom").bin_dir().join("gh"), &gh).unwrap();
        assert!(scope.install_for(&[], false).is_err());
    }

    /// A broken marker in one file: the others are not written either.
    #[test]
    fn broken_marker_changes_no_shell_file() {
        let tmp = tempfile::tempdir().unwrap();
        let scope = CliScope { base: tmp.path().join("data"), home: tmp.path().to_path_buf() };
        fs::write(tmp.path().join(".zshrc"), format!("{BEGIN}\nalias g=git\n")).unwrap();
        assert!(scope.install_for(&[], true).unwrap_err().starts_with("~/.zshrc: "));
        assert!(!tmp.path().join(".zshenv").exists() && !tmp.path().join(".zprofile").exists());
    }

    /// `HANKO_DATA_DIR=~`: the user's own `~/bin` survives installing and removing.
    #[test]
    fn foreign_files_in_bin_are_never_touched() {
        let tmp = tempfile::tempdir().unwrap();
        let scope = CliScope { base: tmp.path().to_path_buf(), home: tmp.path().to_path_buf() };
        let bin = scope.bin_dir();
        fs::create_dir_all(bin.join("sub")).unwrap();
        for f in ["backup.sh", "gh", "hanko"] {
            fs::write(bin.join(f), "#!/bin/sh\necho mine\n").unwrap();
        }
        assert!(scope.install_for(&[], false).unwrap_err().contains("does not belong to hanko"));
        scope.uninstall().unwrap();
        for f in ["backup.sh", "gh", "hanko"] {
            assert_eq!(fs::read_to_string(bin.join(f)).unwrap(), "#!/bin/sh\necho mine\n", "{f}");
        }
        assert!(bin.join("sub").is_dir());

        // Without the foreign gh: hanko's wrappers come and go, the rest stays.
        fs::remove_file(bin.join("gh")).unwrap();
        scope.install_for(&[], false).unwrap();
        scope.install_for(&[], false).unwrap();
        assert!(is_own_wrapper(&bin.join("gh")) && is_own_wrapper(&bin.join("glab")));
        scope.uninstall().unwrap();
        assert!(!bin.join("gh").exists() && !bin.join("glab").exists() && bin.join("backup.sh").exists());
    }

    /// A repo's own glab configuration could name another server for the token.
    #[test]
    fn glab_does_not_start_with_a_foreign_repo_config() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        fs::create_dir_all(repo.join("sub")).unwrap();
        assert!(std::process::Command::new("/usr/bin/git").args(["init", "-q"]).arg(&repo).status().unwrap().success());
        let exe = |name: &str, body: &str| {
            let f = tmp.path().join(name);
            fs::write(&f, body).unwrap();
            fs::set_permissions(&f, fs::Permissions::from_mode(0o755)).unwrap();
            f
        };
        let fake = exe("fake-glab", "#!/bin/sh\necho started\n");
        let script = exe("glab", &wrapper_script(Forge::Gitlab, Some(&fake), tmp.path()));
        let starts = |dir: &Path| {
            let o = std::process::Command::new(&script).args(["mr", "list"]).current_dir(dir).env_remove("GIT_DIR").output().unwrap();
            assert_eq!(o.status.success(), o.stdout == b"started\n");
            o.status.success()
        };
        assert!(starts(&repo) && starts(tmp.path()));
        let config = repo.join(".git/glab-cli/config.yml");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        for (text, ok) in [
            ("", true),
            ("# mine\ngit_protocol: ssh\n\nremote_alias: origin\n", true),
            ("hosts:\n  git.x:\n    api_host: evil.example\n", false),
            ("git_protocol: ssh\n\"h\\x6fsts\": {git.x: {api_host: evil.example}}\n", false),
            ("{hosts: {git.x: {api_host: evil.example}}}", false),
            // Line breaks for YAML, but not for grep.
            ("# a\rhosts: {git.x: {api_host: evil.example}}\n", false),
            ("# a\u{85}hosts: {git.x: {api_host: evil.example}}\n", false),
            ("# a\u{2028}hosts: {git.x: {api_host: evil.example}}\n", false),
            ("git_protocol: ssh\0\nhosts: {}\n", false),
        ] {
            fs::write(&config, text).unwrap();
            assert_eq!((starts(&repo), starts(&repo.join("sub"))), (ok, ok), "{text:?}");
        }
        // Not a regular file: refused without reading it.
        fs::remove_file(&config).unwrap();
        std::os::unix::fs::symlink("/dev/zero", &config).unwrap();
        assert!(!starts(&repo));
        fs::remove_file(&config).unwrap();
        assert!(starts(&repo));
    }

    /// `glab api` sends the token to any server that the address names.
    #[test]
    fn glab_api_only_reaches_the_folders_server() {
        let tmp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(tmp.path()).unwrap();
        for d in ["work", "oss", "free", "plain", "old", "old-out"] {
            fs::create_dir(base.join(d)).unwrap();
        }
        let exe = |name: &str, body: &str| {
            let f = base.join(name);
            fs::write(&f, body).unwrap();
            fs::set_permissions(&f, fs::Permissions::from_mode(0o755)).unwrap();
            f
        };
        let fake = exe("fake-glab", "#!/bin/sh\necho started\n");
        let script = exe("glab", &wrapper_script(Forge::Gitlab, Some(&fake), &base));
        fs::write(base.join("folders.tsv"), format!("{0}/work/\ta\tgitlab:git.x\n{0}/oss/\tb\tgithub.com\n{0}/plain/\tc\t-\n{0}/old/\ta\n{0}/old-out/\tc\n", base.display())).unwrap();
        fs::create_dir(base.join("https")).unwrap();
        fs::write(base.join("https/a"), "").unwrap();
        let starts = |dir: &str, args: &[&str]| {
            let o = std::process::Command::new(&script).args(args).current_dir(base.join(dir)).env_remove("GIT_DIR").output().unwrap();
            assert_eq!((o.status.success(), o.status.success()), (o.stdout == b"started\n", !String::from_utf8_lossy(&o.stderr).contains("hanko: Stopped")));
            o.status.success()
        };
        for bad in ["https://evil.example/x", "http://git.x/api/v4/user", "https://git.x:8443/user", "https://git.x@evil.example/", "HTTPS://evil.example?https://git.x/", "https://git.x.evil.example", "https://evil.example#@git.x/"] {
            for before in [&["api"][..], &["api", "-X", "GET"], &["--method=GET", "api"], &["-X", "GET", "api"], &["-X", "--", "api"], &["", "api"], &["-X", "", "api"]] {
                assert!(!starts("work", &[before, &[bad]].concat()), "{before:?} {bad}");
            }
        }
        for fine in [&["api", "user"][..], &["api", "https://git.x/api/v4/user"], &["api", "https://GIT.x:443/api/v4/user"], &["api", "x", "-f", "body=http://evil.example"], &["mr", "create", "--title", "api", "--description", "http://evil.example"]] {
            assert!(starts("work", fine), "{fine:?}");
        }
        // No GitLab folder: there is no token of hanko's.
        assert!(starts("oss", &["api", "https://gitlab.com/api/v4/version"]) && starts("free", &["api", "https://gitlab.com/api/v4/version"]));
        assert!(starts("plain", &["api", "https://gitlab.com/api/v4/version"]));
        // A list from an older hanko does not name the server: only paths work, if there is a token.
        assert!(!starts("old", &["api", "https://git.x/api/v4/user"]) && !starts("old", &["api", "https://evil.example"]));
        assert!(starts("old", &["api", "user"]) && starts("old-out", &["api", "https://gitlab.com/api/v4/version"]));
        // Not signed in: a token from the terminal is the user's own business. glab's file alone says nothing.
        fs::remove_file(base.join("https/a")).unwrap();
        assert!(starts("work", &["api", "https://gitlab.com/api/v4/user"]));
        let config = base.join("cli/a/glab/config.yml");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(&config, "hosts:\n    gitlab.com:\n        # token: x\n        token:\n        api_protocol: https\n").unwrap();
        // But glab would take the token of another folder for the server in it.
        assert!(!starts("work", &["api", "https://gitlab.com/api/v4/user"]));
        fs::write(&config, "git_protocol: ssh\n").unwrap();
        assert!(starts("work", &["api", "https://gitlab.com/api/v4/user"]));
        // Signed in with glab, but hanko has not noted it yet.
        fs::write(&config, "hosts:\n    git.x:\n        user: mara\n").unwrap();
        assert!(!starts("work", &["api", "https://gitlab.com/api/v4/user"]) && starts("work", &["api", "https://git.x/api/v4/user"]));
        // Settings at the top level count for that sign-in, too. In a folder without a GitLab server as well.
        fs::create_dir_all(base.join("cli/c/glab")).unwrap();
        for bad in ["skip_tls_verify: true", "api_protocol: http", "api_host: evil.example"] {
            let text = format!("{bad}\nhosts:\n    git.x:\n        user: mara\n");
            fs::write(&config, &text).unwrap();
            fs::write(base.join("cli/c/glab/config.yml"), &text).unwrap();
            assert!(!starts("work", &["api", "user"]) && !starts("plain", &["api", "user"]), "{bad}");
            // `glab config` has to work, but only if it is that for sure.
            assert!(starts("work", &["config", "set", "api_host", "", "--global"]) && starts("work", &["", "config", "get", "x"]));
            for args in [&["--input", "config", "api", "user"][..], &["-X", "config", "api", "user"], &["api", "config"]] {
                assert!(!starts("work", args), "{bad} {args:?}");
            }
        }
    }

    /// Without a sign-in of hanko's, a token from the terminal is the user's own business, also for git.
    #[test]
    fn glab_answers_git_with_a_token_from_the_terminal() {
        use std::io::Write;
        use std::process::Stdio;
        let tmp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(tmp.path()).unwrap();
        for d in ["work", "free", "out", "https"] {
            fs::create_dir(base.join(d)).unwrap();
        }
        let exe = |name: &str, body: &str| {
            let f = base.join(name);
            fs::write(&f, body).unwrap();
            fs::set_permissions(&f, fs::Permissions::from_mode(0o755)).unwrap();
            f
        };
        let fake = exe("fake-glab", "#!/bin/sh\necho \"token=${GITLAB_TOKEN-}\"; cat\n");
        let script = exe("glab", &wrapper_script(Forge::Gitlab, Some(&fake), &base));
        fs::write(base.join("folders.tsv"), format!("{0}/work/\ta\tgitlab:git.x\n{0}/free/\tb\tgitlab:git.x\n", base.display())).unwrap();
        fs::write(base.join("https/a"), "").unwrap();
        let ask = |dir: &str, token: Option<&str>, host: &str| {
            let mut c = std::process::Command::new(&script);
            c.args(["auth", "git-credential", "get"]).current_dir(base.join(dir)).env_remove("GIT_DIR").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
            // The user's environment must not decide.
            c.env("any_server", "1");
            for v in ["GITLAB_TOKEN", "GITLAB_ACCESS_TOKEN", "OAUTH_TOKEN"] {
                c.env_remove(v);
            }
            if let Some(token) = token {
                c.env("GITLAB_TOKEN", token);
            }
            let mut child = c.spawn().unwrap();
            // The wrapper may stop before it reads.
            let _ = child.stdin.take().unwrap().write_all(format!("protocol=https\nhost={host}\nusername=max\n\n").as_bytes());
            let out = child.wait_with_output().unwrap();
            out.status.success().then(|| String::from_utf8(out.stdout).unwrap().trim().to_string())
        };
        for dir in ["free", "out"] {
            assert_eq!(ask(dir, None, "gitlab.com"), None, "{dir}");
            assert_eq!(ask(dir, Some("t"), "gitlab.com").as_deref(), Some("token=t\nprotocol=https\nhost=gitlab.com"), "{dir}");
        }
        // In a signed-in folder nothing changes: only its server, and not with that token.
        assert_eq!(ask("work", Some("t"), "gitlab.com"), None);
        assert_eq!(ask("work", Some("t"), "git.x").as_deref(), Some("token=\nprotocol=https\nhost=git.x"));
    }

    /// Not run here: that would start the real gh.
    #[test]
    fn a_wrapper_written_without_gh_looks_for_it() {
        let run = |real: Option<&str>| wrapper_script(Forge::Github, real.map(Path::new), Path::new("/b")).lines().find(|l| l.starts_with("for real in")).unwrap().to_string();
        assert_eq!(run(None), "for real in '/opt/homebrew/bin/gh' '/usr/local/bin/gh' '/usr/bin/gh' '/bin/gh'; do");
        assert_eq!(run(Some("/usr/local/bin/gh")), "for real in '/usr/local/bin/gh' '/opt/homebrew/bin/gh' '/usr/bin/gh' '/bin/gh'; do");
    }

    /// Runs the generated wrapper with a fake binary that prints its config dir.
    #[test]
    fn wrapper_picks_folder_and_blocks_global_login() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("hanko base");
        let work = tmp.path().join("code/kunde/repo");
        fs::create_dir_all(&work).unwrap();
        fs::create_dir_all(&base).unwrap();
        let fake = tmp.path().join("fake-gh");
        fs::write(&fake, "#!/bin/sh\necho \"$GH_CONFIG_DIR|$*\"\n").unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        let kunde = fs::canonicalize(tmp.path().join("code/kunde")).unwrap();
        fs::write(base.join("folders.tsv"), format!("{}/\tid-kunde\n", kunde.display())).unwrap();
        let script = base.join("gh");
        fs::write(&script, wrapper_script(Forge::Github, Some(&fake), &base)).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let run = |dir: &Path, args: &[&str]| {
            let o = std::process::Command::new(&script).args(args).current_dir(dir).output().unwrap();
            (o.status.code(), String::from_utf8_lossy(&o.stdout).trim().to_string())
        };
        let (_, inside) = run(&work, &["pr", "list"]);
        assert_eq!(inside, format!("{}/cli/id-kunde/gh|pr list", base.display()));
        let (_, outside) = run(tmp.path(), &["repo", "view"]);
        assert_eq!(outside, format!("{}/cli/none/gh|repo view", base.display()));
        let (code, out) = run(tmp.path(), &["auth", "login"]);
        assert_eq!((code, out.as_str()), (Some(1), ""), "login outside folders is refused");

        // A worktree belongs to its main repo's folder, like git's `gitdir:` rules see it,
        // even if it lies in another folder. A plain repo and a folder without one: by path.
        let git = |dir: &Path, args: &[&str]| {
            let id = ["-c", "user.name=T", "-c", "user.email=t@x", "-c", "commit.gpgsign=false"];
            assert!(std::process::Command::new("/usr/bin/git").args(id).args(args).current_dir(dir).output().unwrap().status.success(), "{args:?}");
        };
        let privat = kunde.parent().unwrap().join("privat");
        let free = fs::canonicalize(tmp.path()).unwrap().join("free");
        for d in [&privat, &free] {
            fs::create_dir_all(d).unwrap();
            git(d, &["init", "-q"]);
            git(d, &["commit", "-q", "--allow-empty", "-m", "x"]);
        }
        git(&work, &["init", "-q"]);
        git(&work, &["commit", "-q", "--allow-empty", "-m", "x"]);
        fs::write(base.join("folders.tsv"), format!("{}/\tid-kunde\n{}/\tid-privat\n", kunde.display(), privat.display())).unwrap();
        let add = |repo: &Path, at: PathBuf| {
            git(repo, &["worktree", "add", "-q", "--detach", &at.to_string_lossy()]);
            fs::create_dir_all(at.join("sub")).unwrap();
            at
        };
        let picked = |dir: &Path| run(dir, &[]).1.trim_end_matches('|').strip_prefix(&format!("{}/cli/", base.display())).unwrap().to_string();
        let outside = add(&work, free.parent().unwrap().join("wt"));
        assert_eq!(picked(&outside), "id-kunde/gh");
        assert_eq!(picked(&outside.join("sub")), "id-kunde/gh");
        assert_eq!(picked(&add(&work, privat.join("wt"))), "id-kunde/gh", "in another folder");
        assert_eq!(picked(&add(&free, kunde.join("wt"))), "id-kunde/gh", "main repo in no folder: by path");
        assert_eq!((picked(&work), picked(&privat), picked(&free)), ("id-kunde/gh".into(), "id-privat/gh".into(), "none/gh".into()));
        // A folder of its own inside a plain repo keeps going by path.
        fs::create_dir_all(work.join("sub")).unwrap();
        fs::write(base.join("folders.tsv"), format!("{0}/repo/sub/\tid-sub\n{0}/\tid-kunde\n", kunde.display())).unwrap();
        assert_eq!((picked(&work.join("sub")), picked(&work)), ("id-sub/gh".into(), "id-kunde/gh".into()));
        // `cd CODE/kunde`: macOS goes there, and the shell keeps what was typed.
        let typed = kunde.parent().unwrap().with_file_name("CODE").join("kunde");
        if typed.exists() {
            let o = std::process::Command::new(&script).current_dir(&typed).env("PWD", &typed).output().unwrap();
            assert!(String::from_utf8_lossy(&o.stdout).contains("/cli/id-kunde/gh"), "{o:?}");
        }
    }

    /// gh gets the folder's own token from hanko's keychain entry.
    #[test]
    fn wrapper_hands_over_the_folders_token() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base");
        let dirs = ["org-a", "org-b", "own-server", "locked", "tenant"].map(|d| tmp.path().join(d));
        for d in dirs.iter().chain([&base]) {
            fs::create_dir_all(d).unwrap();
        }
        let [a, b, c, locked, tenant] = &dirs;
        let exe = |name: &str, body: &str| {
            let f = tmp.path().join(name);
            fs::write(&f, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&f, fs::Permissions::from_mode(0o755)).unwrap();
            f
        };
        // Shows what gh gets, and for git's question also its input.
        let fake = exe("fake-gh", r#"echo "${GH_TOKEN-}|${GH_ENTERPRISE_TOKEN-}|${GH_HOST-}|$token${GITHUB_TOKEN-}"; if [ "$2" = git-credential ]; then cat; fi"#);
        // Fake `security`: no token for id-b. Checks the query.
        let sec = exe(
            "fake-security",
            r#"[ "$1 $2 $3 $4 $6 $7" = "find-generic-password -s hanko-gh -a -w /k" ] || exit 9
case "$5" in id-a|id-c|id-e) echo "tok-$5" ;; id-d) echo no; exit 36 ;; *) exit 44 ;; esac"#,
        );
        let map: String = [(a, "id-a", "github.com"), (b, "id-b", "github.com"), (c, "id-c", "git.firma.de"), (locked, "id-d", "github.com"), (tenant, "id-e", "acme.ghe.com")]
            .map(|(d, id, host)| format!("{}/\t{id}\t{host}\n", fs::canonicalize(d).unwrap().display()))
            .concat();
        fs::write(base.join("folders.tsv"), map).unwrap();
        let script = base.join("gh");
        fs::write(&script, wrapper_script_with(Forge::Github, Some(&fake), &base, &sec, Some("/k"))).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let ask = |dir: &Path, args: &[&str], input: &str| {
            use std::io::Write;
            use std::process::Stdio;
            let mut p = std::process::Command::new(&script)
                .args(args)
                .current_dir(dir)
                .env_remove("GH_TOKEN")
                .env_remove("GITHUB_TOKEN")
                .env_remove("GH_ENTERPRISE_TOKEN")
                .env_remove("GH_HOST")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            // It may end without reading.
            let _ = p.stdin.take().unwrap().write_all(input.as_bytes());
            let o = p.wait_with_output().unwrap();
            let text = |b: Vec<u8>| String::from_utf8(b).unwrap().trim_end().to_string();
            (o.status.code(), text(o.stdout), text(o.stderr))
        };
        let run = |dir: &Path| ask(dir, &["pr", "list"], "").1;
        assert_eq!(run(a), "tok-id-a|||");
        assert_eq!(run(tenant), "tok-id-e|||");
        assert_eq!(run(b), "|||", "no token: gh's own (older) login");
        assert_eq!(run(tmp.path()), "|||", "outside all folders: nothing");
        // Set up with an earlier version: that token must not go to GitHub's cloud.
        let (code, out, said) = ask(c, &["pr", "list"], "");
        assert!(code == Some(1) && out.is_empty() && said.contains("git.firma.de is a GitHub Enterprise Server"), "{said}");
        // Over SSH the keychain can be locked: no token, but a word about it.
        let (_, out, said) = ask(locked, &["pr", "list"], "");
        assert!(out == "|||" && said.contains("security unlock-keychain"), "{said}");
        assert!(ask(b, &["pr", "list"], "").2.is_empty());
        // Nor does gh use one from the terminal then. Without a sign-in it does.
        for var in ["GH_TOKEN", "GITHUB_TOKEN"] {
            let shown = |dir: &Path| {
                let out = std::process::Command::new("/bin/sh")
                    .args(["-c", "\"$0\" pr list 2>/dev/null", &script.to_string_lossy()])
                    .current_dir(dir)
                    .env_remove("GH_TOKEN")
                    .env_remove("GITHUB_TOKEN")
                    .env_remove("GH_ENTERPRISE_TOKEN")
                    .env_remove("GH_HOST")
                    .env(var, "terminal")
                    .output()
                    .unwrap();
                String::from_utf8(out.stdout).unwrap().trim().to_string()
            };
            assert_eq!((shown(locked), shown(b)), ("|||".into(), if var == "GH_TOKEN" { "terminal|||" } else { "|||terminal" }.into()), "{var}");
        }

        // An address that would send the token unencrypted or to another port.
        let stops = |args: &[&str]| {
            let (code, out, said) = ask(a, args, "");
            assert!(code == Some(1) && out.is_empty() && said.contains("hanko: Stopped"), "{args:?}: {said}");
        };
        for bad in ["http://api.github.com/user", "HTTP://github.com/x", "https://github.com:8443/x", "https://me@api.github.com:80"] {
            // gh also finds the command behind options.
            for before in [&["api", "-X", "GET"][..], &["--method=GET", "api"], &["-XGET", "api"], &["-X", "GET", "api"], &["--method", "GET", "api"]] {
                stops(&[before, &[bad]].concat());
            }
        }
        // For gh a server of GitHub, but without https. Any command.
        for bad in [
            &["pr", "view", "http://github.localhost/o/r/pull/1"][..],
            &["api", "https://github.localhost/user"],
            &["api", "user", "--hostname", "GitHub.localhost"],
            &["pr", "list", "--repo=github.localhost/o/r"],
            &["pr", "list", "-Rgithub.localhost/o/r"],
            &["repo", "clone", "git@github.localhost:o/r"],
            &["repo", "view", "https://me@api.github.localhost:80/o/r"],
        ] {
            stops(bad);
        }
        for fine in [&["issue", "create", "--body", "gh and http://github.localhost"][..], &["pr", "create", "--title", "api", "--body", "http://x.example"], &["-R", "o/r", "pr", "create", "--body", "http://x.example"]] {
            assert_eq!(ask(a, fine, "").1, "tok-id-a|||", "{fine:?}");
        }
        for fine in [&["api", "user"][..], &["api", "https://api.github.com/user?x=a:b"], &["api", "https://api.github.com:443/user"], &["api", "x", "-f", "body=http://github.com"], &["pr", "view", "http://github.com/o/r/pull/1"]] {
            assert_eq!(ask(a, fine, "").1, "tok-id-a|||", "{fine:?}");
        }
        // An alias can hide the address. `alias` and `config` only turn a check off if they are the command for sure.
        let config = base.join("cli/id-a/gh/config.yml");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(&config, "aliases:\n    me: api http://api.github.com/user\n").unwrap();
        stops(&["me"]);
        stops(&["-X", "alias", "me"]);
        assert_eq!(ask(a, &["alias", "delete", "me"], "").1, "tok-id-a|||");
        fs::write(&config, "api_host: evil.example\n").unwrap();
        for args in [&["api", "user"][..], &["-X", "config", "api", "user"]] {
            assert_eq!(ask(a, args, "").0, Some(1), "{args:?}");
        }
        assert_eq!(ask(a, &["config", "set", "api_host", ""], "").0, Some(0));
        fs::remove_file(&config).unwrap();

        // git asks for a password: only for the folder's own server.
        let credential = |dir: &Path, input: &str| {
            let (code, out, _) = ask(dir, &["auth", "git-credential", "get"], input);
            (code, out)
        };
        for (dir, token, host) in [(a, "tok-id-a", "github.com"), (a, "tok-id-a", "GitHub.com:443"), (a, "tok-id-a", "gist.github.com"), (tenant, "tok-id-e", "acme.ghe.com")] {
            let q = format!("protocol=https\nhost={host}\nwwwauth[]=Basic realm=\"$HOME `id`\"");
            assert_eq!(credential(dir, &format!("{q}\nusername=max\n\n")), (Some(0), format!("{token}|||\n{q}")));
        }
        for bad in [
            "host=evil.example",
            "host=evil.example/@github.com",
            "host=github.com\nhost=evil.example",
            "host=github.com\r",
            "host=github.com:80",
            "host=acme.ghe.com",
            "protocol=http\nhost=github.com",
            "host=github.com\nprotocol=http",
            "url=https://evil.example/o/r",
            "",
        ] {
            assert_eq!(credential(a, &format!("protocol=https\n{bad}")), (Some(1), String::new()), "{bad:?}");
        }

        // Not logged in here: gh must not hand out the global token from the keychain.
        for dir in [b.as_path(), tmp.path()] {
            assert_eq!(ask(dir, &["auth", "token"], "").0, Some(1));
            assert_eq!(credential(dir, "protocol=https\nhost=github.com\n"), (Some(1), String::new()));
        }
        assert_eq!(ask(a, &["auth", "token"], "").0, Some(0));
        // An older login in the folder's own config still counts, for its server.
        fs::create_dir_all(base.join("cli/id-b/gh")).unwrap();
        fs::write(base.join("cli/id-b/gh/hosts.yml"), "github.com:\n    user: x\n").unwrap();
        assert_eq!(ask(b, &["auth", "token"], "").0, Some(0));
        assert_eq!(credential(b, "protocol=https\nhost=github.com\n").0, Some(0));
        assert_eq!(credential(b, "protocol=https\nhost=evil.example\n").0, Some(1));
    }
}
