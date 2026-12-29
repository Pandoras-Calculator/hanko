//! glab/gh logins per folder instead of globally.
//!
//! Every folder gets its own glab/gh config directory below hanko's data
//! folder (`cli/<profile-id>/<gh|glab>`), without any secrets, and its own token in the keychain
//! ([`keychain`]).
//!
//! In the terminal, small wrapper scripts (`bin/gh`, `bin/glab`) start hanko, which finds the folder in `folders.tsv` and
//! starts the real tool with its sign-in, see [`wrapper`]. Outside all folders there is no
//! sign-in at all. `bin/hanko` links to the hanko binary itself, so the CLI comes along.
//! Links in `~/.local/bin` bring them into `PATH`, no shell file is touched. Where that folder
//! does not come first, a marked `PATH` line in the shell files ([`SHELL_FILES`]) is the
//! fallback; hanko writes it only on request and backs the files up first.
//!
//! The keychain entries of gh and glab themselves are only for the global sign-in.

use crate::forge::{self, AuthStatus, Cfg, Forge};
use crate::gitconfig::GitConfigPaths;
use crate::profiles::{self, Profile};
use crate::{fsutil, gh, gitconfig, glab, keychain, paths, update, wrapper};
use serde::Serialize;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const BEGIN: &str = "# >>> hanko >>>";
pub const END: &str = "# <<< hanko <<<";
pub(crate) const NONE: &str = "none";
/// In `folders.tsv`, for a folder without a server. In the lists of an older hanko, there is nothing.
pub(crate) const NO_SERVER: &str = "-";

/// Before the server of a GitLab folder in `folders.tsv`.
pub(crate) const GITLAB: &str = "gitlab:";

/// zsh reads `.zshenv` always, `.zprofile` in login shells and `.zshrc` in interactive ones.
/// All three are needed: scripts and coding agents run `zsh -c` or `zsh -lc`, which skip
/// `.zshrc`, and in login shells `/etc/zprofile` and `brew shellenv` (in `.zprofile`) put
/// their folders in front of what `.zshenv` set.
/// `.profile` does the same for login shells of sh and bash.
pub const SHELL_FILES: [&str; 4] = [".zshenv", ".zprofile", ".zshrc", ".profile"];
/// bash reads only the first of these instead of `.profile`. hanko never creates them:
/// that would switch the user's `.profile` off.
pub(crate) const BASH_FILES: [&str; 2] = [".bash_profile", ".bash_login"];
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
/// In the file of a folder whose token cannot push.
const READ_ONLY: &str = " The folder is signed in, but its token can only read, so Git does not use it.";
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

    pub(crate) fn folder_dir(&self, profile_id: &str, forge: Forge) -> Result<PathBuf, String> {
        if !profiles::is_valid_id(profile_id) {
            return Err(format!("Invalid profile ID {profile_id:?}"));
        }
        Ok(self.base.join("cli").join(profile_id).join(forge.cli()))
    }

    /// The folder's own config for this CLI. Does not create anything.
    pub fn folder_cfg(&self, profile_id: &str, forge: Forge) -> Result<Cfg, String> {
        Ok(Cfg::Folder(self.folder_dir(profile_id, forge)?))
    }

    /// The folder is signed in, or still has a sign-in from an older version. Errors count as yes.
    pub fn has_folder_login(&self, p: &Profile) -> bool {
        self.has_token(p) || self.old_account(p).is_some()
    }

    pub(crate) fn has_token(&self, p: &Profile) -> bool {
        p.forge.zip(p.forge_host.as_deref()).is_some_and(|(forge, host)| keychain::exists(forge, host, &p.id).unwrap_or(true))
    }

    /// Deletes all of the folder's config directories (not the token).
    pub fn remove_folder_dirs(&self, profile_id: &str) -> Result<(), String> {
        let dir = self.base.join("cli").join(profile_id);
        if !profiles::is_valid_id(profile_id) || !dir.exists() {
            return Ok(());
        }
        fs::remove_dir_all(&dir).map_err(|e| format!("Could not delete {}: {e}", dir.display()))
    }

    /// The folder's sign-in, checked with its server.
    pub fn folder_status(&self, p: &Profile) -> Result<AuthStatus, String> {
        let (Some(forge), Some(host)) = (p.forge, p.forge_host.as_deref()) else {
            return Err(format!("“{}” has no sign-in (GitLab/GitHub) set up", p.name));
        };
        let Some(mut token) = keychain::read(forge, host, &p.id)? else { return Ok(AuthStatus::logged_out(forge, host)) };
        let status = forge::token_status(forge, host, &token);
        forge::wipe(&mut token);
        Ok(status)
    }

    /// Writes `folders.tsv` for the wrappers: absolute folder (with `/`),
    /// profile id and server (GitLab's as `gitlab:<host>`), most specific first. Both the path as written and the
    /// resolved one (symlinks), since the wrapper compares with the real one.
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
        profiles::is_valid_id(&p.id) && fs::read_to_string(self.https_file(&p.id)).is_ok_and(|s| s.contains("[credential "))
    }

    /// Git is set up for the folder's sign-in, or must not use it, see [`CliScope::add_https`].
    pub(crate) fn knows_sign_in(&self, p: &Profile) -> bool {
        profiles::is_valid_id(&p.id) && fs::read_to_string(self.https_file(&p.id)).is_ok_and(|s| s.contains("[credential ") || s.contains(READ_ONLY))
    }

    /// With a token that `can_push`, lets
    /// git over https use the sign-in of `p`: git asks the wrapper, and nobody else. Only while the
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
            (READ_ONLY, vec![])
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

    fn scripts(&self) -> [(PathBuf, Forge); 2] {
        [Forge::Github, Forge::Gitlab].map(|forge| (self.bin_dir().join(forge.cli()), forge))
    }

    /// The installed wrappers are from an older version. Not if one of them is not hanko's or from a newer one.
    pub fn is_outdated(&self) -> bool {
        self.scripts().iter().any(|(path, forge)| fs::read_to_string(path).is_ok_and(|s| wrapper::is_outdated(&s, *forge, &self.base))) && self.scripts().iter().all(|(path, _)| is_own_wrapper(path))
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

    /// (Re)writes both wrappers, and points `bin/hanko` to this program. Only for commands that ask for it, see [`CliScope::renew`].
    pub fn write_wrappers(&self) -> Result<(), String> {
        self.write_scripts()?;
        self.link_cli()
    }

    fn write_scripts(&self) -> Result<(), String> {
        let bin = self.bin_dir();
        fs::create_dir_all(&bin).map_err(|e| format!("Could not create {}: {e}", bin.display()))?;
        for (path, forge) in self.scripts() {
            // With a wrong `HANKO_DATA_DIR` this could be the real gh.
            if fs::symlink_metadata(&path).is_ok() && !is_own_wrapper(&path) {
                return Err(format!("{} does not belong to hanko and will not be overwritten. Is HANKO_DATA_DIR set correctly?", path.display()));
            }
            fsutil::write_atomic(&path, wrapper::script(forge, &self.base).as_bytes())?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).map_err(|e| format!("{}: {e}", path.display()))?;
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

    /// Signs a folder out: its token, its configuration and what lets git use it. Every step is tried, also if one fails: a folder that goes
    /// away has no second try. Returns what to tell the user if a token may still be there.
    pub fn folder_logout(&self, p: &Profile) -> Result<Option<String>, String> {
        let (Some(forge), Some(host)) = (p.forge, p.forge_host.as_deref()) else { return Ok(None) };
        let kept = self.old_account(p).map(|_| {
            let which = if forge == Forge::Github { "github" } else { "gitlab" };
            format!("A token for {host} from an older version of hanko may still be in the macOS keychain\nTo remove it, also for a global sign-in: hanko global logout {which} {host}")
        });
        let deleted = keychain::delete(forge, host, &p.id).map(|_| ());
        let dir = self.folder_dir(&p.id, forge)?;
        let removed = if dir.exists() { fs::remove_dir_all(&dir).map_err(|e| format!("Could not delete {}: {e}", dir.display())) } else { Ok(()) };
        let errors: Vec<String> = [deleted, removed, self.remove_https(&p.id)].into_iter().filter_map(Result::err).collect();
        if errors.is_empty() { Ok(kept) } else { Err(errors.join("\n")) }
    }

    /// Removes a sign-in from glab/gh's global configuration and the keychain. A token that a folder has taken over (or `incoming`, one that
    /// it is about to get) is only removed here and not revoked, or the sign-in of the folder would end with it.
    /// Returns whether there was one.
    pub fn global_logout(&self, forge: Forge, host: &str, profiles: &[Profile], incoming: Option<&str>) -> Result<bool, String> {
        let own = forge::status(&Cfg::Global, forge, host)?;
        if forge == Forge::Gitlab {
            glab::remove(&Cfg::Global, host)?;
            return Ok(own.has_login());
        }
        let mut used: Vec<String> = incoming.map(str::to_string).into_iter().collect();
        for p in profiles.iter().filter(|p| p.forge == Some(Forge::Github) && p.forge_host.as_deref() == Some(host)) {
            used.extend(keychain::read(Forge::Github, host, &p.id)?);
        }
        let result = own.accounts.iter().try_for_each(|a| {
            // Unreadable counts as used: not revoking is the harmless mistake.
            let in_use = !used.is_empty()
                && gh::token(&Cfg::Global, host, Some(&a.login)).map_or(true, |(mut t, _)| {
                    let hit = used.contains(&t);
                    forge::wipe(&mut t);
                    hit
                });
            gh::logout(&Cfg::Global, host, &a.login, !in_use)
        });
        used.iter_mut().for_each(forge::wipe);
        result.map(|()| own.has_login())
    }
}

/// How the wrappers started up to hanko 0.4. Still recognised, so that `hanko shell install` can replace them.
const LEGACY_WRAPPER_HEADER: &str = "#!/bin/sh\n# hanko: startet ";

fn is_own_wrapper(path: &Path) -> bool {
    fs::read_to_string(path).is_ok_and(|s| s.starts_with(wrapper::HEADER) || s.starts_with(LEGACY_WRAPPER_HEADER))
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

/// The installed wrappers refuse to work, see [`update::BLOCKED`]. Those of hanko up to 0.7 compare the version themselves, so they
/// may do that even if this version is safe, until they are renewed.
pub fn is_blocked(base: &Path) -> bool {
    let own: Vec<String> = ["gh", "glab"].iter().filter(|t| is_own_wrapper(&base.join("bin").join(t))).filter_map(|t| fs::read_to_string(base.join("bin").join(t)).ok()).collect();
    !own.is_empty() && (update::stops_wrappers(base) || base.join(update::BLOCKED).exists() && own.iter().any(|s| !s.contains(" shell run ")))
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
        assert!(!tmp.path().join("cli").exists());
        assert!(scope.folder_cfg("../x", Forge::Gitlab).is_err());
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
}
