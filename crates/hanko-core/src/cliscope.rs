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
use crate::update::{Version, BLOCKED};
use crate::{fsutil, gh, gitconfig, glab, keychain, paths};
use serde::Serialize;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const BEGIN: &str = "# >>> hanko >>>";
pub const END: &str = "# <<< hanko <<<";
const NONE: &str = "none";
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
        Ok(Cfg::Folder(dir))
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
        forge::status(&self.folder_cfg(&p.id, forge)?, forge, host)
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
            let st = self.folder_status(o).map_err(|e| format!("Could not check the sign-in of “{}”: {e}", o.name))?;
            out.push((format!("“{}”", o.name), st));
        }
        if global {
            out.push(("the global sign-in".into(), forge::status(&Cfg::Global, forge, host)?));
        }
        Ok(out)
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
            ensure_private_dir(&self.base.join("cli").join(NONE).join(forge.cli()))?;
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
        let https = self.base.join(HTTPS);
        if https.is_dir()
            && let Err(e) = fs::remove_dir_all(&https)
        {
            errors.push(format!("Could not delete {}: {e}", https.display()));
        }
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
        let bin = self.bin_dir();
        let Ok(entries) = fs::read_dir(&bin) else { return vec![] };
        let mut errors: Vec<_> = entries.filter_map(Result::ok).map(|e| e.path()).filter(|p| is_own_bin_entry(p)).filter_map(|p| delete(&p).err()).collect();
        // Only an empty folder goes; anything else in there is not hanko's.
        match fs::remove_dir(&bin) {
            Err(e) if e.kind() != std::io::ErrorKind::DirectoryNotEmpty => errors.push(format!("Could not delete {}: {e}", bin.display())),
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
    pub fn folder_logout(&self, p: &Profile, profiles: &[Profile]) -> Result<(), String> {
        let (Some(forge), Some(host)) = (p.forge, p.forge_host.as_deref()) else { return Ok(()) };
        if self.has_folder_cfg(&p.id, forge) {
            self.release_shared(p, forge, host, profiles)?;
            let dir = self.folder_dir(&p.id, forge)?;
            fs::remove_dir_all(&dir).map_err(|e| format!("Could not delete {}: {e}", dir.display()))?;
        }
        // Last: until here a failed step leaves the folder logged in, so a retry finds everything.
        if forge == Forge::Github {
            keychain::delete(&p.id)?;
        }
        self.remove_https(&p.id)
    }

    /// `folder_logout` for a folder that goes away or changes its server, so there is no second
    /// try: hanko's own token is deleted even if glab/gh fail (e.g. no longer installed).
    pub fn folder_purge(&self, p: &Profile, profiles: &[Profile]) -> Result<(), String> {
        let logout = self.folder_logout(p, profiles);
        self.remove_https(&p.id)?;
        if logout.is_err() && p.forge == Some(Forge::Github) {
            keychain::delete(&p.id).map_err(|e| format!("{}\n{e}", logout.as_ref().unwrap_err()))?;
        }
        logout
    }

    /// Takes the folder's config off glab/gh's shared keychain entries: deletes
    /// those nobody else uses and makes the config forget the server.
    /// For GitHub folders these are older logins (before the folder's own token).
    pub fn release_shared(&self, p: &Profile, forge: Forge, host: &str, profiles: &[Profile]) -> Result<(), String> {
        if !self.has_folder_cfg(&p.id, forge) {
            return Ok(());
        }
        let cfg = self.folder_cfg(&p.id, forge)?;
        // Without the folder's own token: only what glab/gh have stored.
        let own = forge::status(&cfg, forge, host)?;
        if !own.has_login() {
            return Ok(());
        }
        let others: Vec<AuthStatus> = self.other_logins(forge, host, Some(&p.id), profiles, true)?.into_iter().map(|(_, s)| s).collect();
        match release(forge, &own, &others) {
            Release::Keep if forge == Forge::Gitlab => glab::forget(&cfg, host),
            Release::Keep => gh::forget(&cfg, host),
            Release::Server => glab::remove(&cfg, host),
            Release::Accounts(logins) => {
                self.gh_logout(&cfg, host, &logins, profiles, None)?;
                gh::forget(&cfg, host)
            }
        }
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
        Ok(own.has_login())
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

fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|e| format!("{}: {e}", dir.display()))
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

/// git asks gh for a sign-in: only for the folder's own server, or gh would answer with a global login
/// that is still in the keychain. The folder's account counts, as over SSH, also if the address
/// names a user, such as `https://max@github.com/o/r`.
const GH_CREDENTIAL: &str = r#"credential() {
  if [ "$1:$2:$3" != auth:git-credential:get ]; then return; fi
  asked=; own=
  while IFS= read -r line || [ -n "$line" ]; do
    if [ -z "$line" ]; then break; fi
    case "$line" in
      host=*)
        h=$(printf '%s' "${line#host=}" | LC_ALL=C /usr/bin/tr 'A-Z' 'a-z')
        case "${h%:443}" in "$host"|"gist.$host") own=1 ;; *) exit 1 ;; esac ;;
      protocol=https) ;;
      protocol=*|url=*) exit 1 ;;
      username=*) continue ;;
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

/// Whether the command is `api`. As gh and glab find it: the first word that is no option, and an option
/// without `=` may take the next word, even `--`. They skip empty words. In a subshell, so that no variable of the user changes.
const IS_API: &str = r#"is_api() (
  value=
  for arg in "$@"; do
    case "$arg" in
      --) if [ -z "$value" ]; then exit 1; fi; value= ;;
      "") value= ;;
      -*=*) value= ;;
      -*) value=1 ;;
      api) exit 0 ;;
      *) if [ -z "$value" ]; then exit 1; fi; value= ;;
    esac
  done
  exit 1
)
"#;

/// gh sends the token to every address on GitHub's servers, also unencrypted or to another port. Only
/// `gh api` takes a whole address; the other commands go to https on their own. Except for
/// `github.localhost`, which gh takes for a GitHub server without https: no command may name it.
const GH_ADDRESSES: &str = r#"addresses() (
  for arg in "$@" "${GH_HOST-}" "${GH_REPO-}"; do
    case "$arg" in *[lL][oO][cC][aA][lL][hH][oO][sS][tT]*) ;; *) continue ;; esac
    a=$(printf '%s' "$arg" | LC_ALL=C /usr/bin/tr 'A-Z' 'a-z')
    case "$a" in --*=*) a=${a#*=} ;; -[!-]*) a=${a#-?}; a=${a#=} ;; esac
    case "${a%%://*}" in *[!a-z+]*) ;; *) a=${a#*://} ;; esac
    a=${a%%[/?#]*}; a=${a##*@}
    case "${a%%:*}" in github.localhost|*.github.localhost)
      echo "hanko: Stopped: gh would send the token unencrypted to github.localhost." >&2
      exit 1 ;;
    esac
  done
  if ! is_api "$@"; then exit 0; fi
  for arg in "$@"; do
    case "$arg" in
      [hH][tT][tT][pP]://*) ;;
      [hH][tT][tT][pP][sS]://*)
        server=${arg#*://}; server=${server%%[/?#]*}
        case "${server##*@}" in *:443|*:) continue ;; *:*) ;; *) continue ;; esac ;;
      *) continue ;;
    esac
    echo "hanko: Stopped: gh could send the token unencrypted or to the wrong place. Please use an address with https:// and without a port." >&2
    exit 1
  done
)
"#;

/// `glab api` takes a whole address and sends the token there, whatever the server. So only the folder's own,
/// while the folder is signed in: hanko's note says so (see [`GLAB_OWN_TOKEN`]), or glab's own file.
/// If an older hanko wrote the list of folders, the server is not known, and no address is right.
const GLAB_API: &str = r#"addresses() (
  if [ -z "$host$old" ] || ! is_api "$@"; then exit 0; fi
  if [ ! -f "$base/https/$profile" ] && ! LC_ALL=C /usr/bin/grep -aEq '^ *"?(user|token)"?: *[^ #]' "$GLAB_CONFIG_DIR/config.yml" 2>/dev/null; then exit 0; fi
  for arg in "$@"; do
    case "$arg" in
      [hH][tT][tT][pP]://*) ;;
      [hH][tT][tT][pP][sS]://*)
        server=${arg#*://}; server=${server%%[/?#]*}; server=${server##*@}; server=${server%:}
        server=$(printf '%s' "${server%:443}" | LC_ALL=C /usr/bin/tr 'A-Z' 'a-z')
        if [ -n "$host" ] && [ "$server" = "$host" ]; then continue; fi ;;
      *) continue ;;
    esac
    if [ -n "$old" ]; then
      echo "hanko: Stopped: an older version of hanko wrote the list of folders, so the server of this one is not known. Please quit the hanko app if it is open, run \`hanko\` and try again." >&2
      exit 1
    fi
    echo "hanko: Stopped: glab could send the token unencrypted or to the wrong server. Please use an address that starts with https://$host/, or only the path, such as \`user\`." >&2
    exit 1
  done
)
addresses "$@" || exit 1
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
  printf 'hanko: Stopped: this repo has its own glab configuration (%s), which can send the token to another server. If it is yours, move the settings with `glab config set --global` and delete the file.\n' "$(printf '%s' "$file" | LC_ALL=C /usr/bin/tr -d '\000-\037\177')" >&2
  exit 1
done
"#;

/// glab prefers a token from the terminal, for every server: in a folder that is signed in, it would use
/// another account and could send a token to a server it is not for. The file is there while the
/// folder is signed in, see `CliScope::add_https`; glab's own files are also there without.
const GLAB_OWN_TOKEN: &str = r#"if [ -f "$base/https/$profile" ]; then unset GITLAB_TOKEN GITLAB_ACCESS_TOKEN OAUTH_TOKEN; fi
"#;

/// glab refuses to answer git for another user name than its own, which an address such as
/// `https://oauth2@gitlab.com/o/r` can hold. The folder's account counts, as over SSH.
const GLAB_CREDENTIAL: &str = r#"if [ "$1:$2:$3" = auth:git-credential:get ]; then
  asked=
  while IFS= read -r line && [ -n "$line" ]; do
    case "$line" in username=*) ;; *) asked="$asked$line
" ;; esac
  done
  exec <<EOF
$asked
EOF
fi
"#;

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
    // gh: the folder's own token from hanko's keychain entry, if it has one.
    let token = match forge {
        Forge::Gitlab => format!("old=\ncase \"$profile:$host\" in {NONE}:*) host= ;; *:{GITLAB}*) host=${{host#{GITLAB}}} ;; *:) old=1 ;; *) host= ;; esac\n{IS_API}{GLAB_GUARD}{GLAB_OWN_TOKEN}{GLAB_API}{GLAB_CREDENTIAL}"),
        Forge::Github => format!(
            r#"case "$host" in {GITLAB}*|{NO_SERVER}) host= ;; esac
{GH_CREDENTIAL}{IS_API}{GH_ADDRESSES}token=
if [ "$profile" != {NONE} ]; then
  token="$({sec} find-generic-password -s {svc} -a "$profile" -w{kc} 2>/dev/null)" || {{
    code=$?
    token=
    # The folder has a token that cannot be read. One from the terminal must not take its place.
    if [ $code != {MISSING} ]; then unset GH_TOKEN GITHUB_TOKEN GH_ENTERPRISE_TOKEN GITHUB_ENTERPRISE_TOKEN; fi
    # Otherwise gh would only say that nobody is signed in.
    if [ $code = {LOCKED} ]; then echo "hanko: {LOCKED_HINT}" >&2; fi
  }}
fi
if [ -n "$token" ]; then
  case "$host" in
    ""|github.com|*.ghe.com) host=${{host:-github.com}}; credential "$@"; addresses "$@" || exit 1; GH_TOKEN=$token; export GH_TOKEN ;;
    *) echo "hanko: $host is a GitHub Enterprise Server, which hanko does not support." >&2; exit 1 ;;
  esac
elif [ -n "$host" ] && [ -s "$base/cli/$profile/gh/hosts.yml" ]; then
  # An older login of the folder, which gh reads itself. A token from the terminal would win.
  unset GH_TOKEN GITHUB_TOKEN GH_ENTERPRISE_TOKEN GITHUB_ENTERPRISE_TOKEN
  credential "$@"
  addresses "$@" || exit 1
fi
# Without a login here gh would still hand out the global token from the keychain.
if [ -z "$token" ] && [ ! -s "$base/cli/$profile/gh/hosts.yml" ] && [ "$1" = auth ]; then
  case "$2" in token|git-credential)
    echo "hanko: gh is not signed in here." >&2
    exit 1 ;;
  esac
fi
unset token
"#,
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
# The file names the oldest version without a serious security problem.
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
if [ "$profile" = {NONE} ] && [ "$1" = auth ] && [ "$2" = login ]; then
  echo "hanko: {tool} sign-ins apply per folder only. Please sign in with hanko, or inside one of its folders." >&2
  exit 1
fi
export {var}="$base/cli/$profile/{tool}"
{token}{run}
"#,
        version = Version::current(),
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
        assert!(starts("work", &["api", "https://gitlab.com/api/v4/user"]));
        // Signed in with glab, but hanko has not noted it yet.
        fs::write(&config, "hosts:\n    git.x:\n        user: mara\n").unwrap();
        assert!(!starts("work", &["api", "https://gitlab.com/api/v4/user"]) && starts("work", &["api", "https://git.x/api/v4/user"]));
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
