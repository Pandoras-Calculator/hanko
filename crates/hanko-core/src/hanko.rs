//! [`Hanko`]: every operation the CLI and the desktop app offer, on one data folder.
//!
//! Writes to profiles.json, `~/.gitconfig` and the glab/gh folder configs run under an
//! exclusive lock on `<data folder>/.lock`, so the app and any number of `hanko` processes
//! never write at the same time.

use crate::cliscope::{self, CliScope};
use crate::forge::{self, Cfg, Forge};
use crate::gitconfig::{self, Conflict, GitConfigPaths, IDENTITY_KEYS, Overriding};
use crate::profiles::{self, Profile, ProfileStore};
use crate::{checks, fsutil, gh, glab, keychain, native, paths, proc, ssh, uninstall, update};
use serde::Serialize;
use std::collections::HashMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileView {
    #[serde(flatten)]
    pub profile: Profile,
    /// The folder's rule is in hanko's block in `~/.gitconfig`, its identity file is there, and
    /// nothing below the block overrides it.
    pub applied: bool,
    /// The folder is there, spelled like this. If not, it may have been moved or renamed, and its
    /// repos use another identity now.
    pub exists: bool,
    pub profile_file: String,
    /// The real folder, if `directory` leads there through a link. Git goes by the real one.
    pub behind_link: Option<String>,
    /// Like `applied`, but also if something below the block overrides (part of) it.
    #[serde(skip)]
    pub in_block: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyResult {
    pub profile_file: String,
    /// Backup of `~/.gitconfig`, if it changed.
    pub backup: Option<String>,
    /// Backup of an adopted native identity file, if it changed.
    pub file_backup: Option<String>,
    /// The adopted identity file was missing, and only a part of it could be written again.
    pub warning: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveResult {
    #[serde(flatten)]
    pub profile: ProfileView,
    /// Something on the side went wrong, e.g. the old login could not be removed.
    pub warning: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteResult {
    /// The folder went back to the user's own rule in `~/.gitconfig`.
    pub restored: bool,
    /// Copy of the folder's identity file, if it had settings of the user in it.
    pub backup: Option<String>,
    pub warning: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdoptResult {
    pub profile: ProfileView,
    pub backup: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderLogin {
    #[serde(flatten)]
    pub result: forge::LoginResult,
    /// Global logins for this server that were removed first, e.g. "timosg@github.com".
    pub removed_global: Vec<String>,
}

/// Result of [`Hanko::logout`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderLogout {
    #[serde(flatten)]
    pub status: forge::AuthStatus,
    /// A token stayed in the keychain because something that hanko cannot see may use it.
    pub warning: Option<String>,
}

/// The identity commits get in one place (see [`Hanko::identity_at`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentityAt {
    /// `folder` (hanko), `handmade` (the user's own rule), `repo` (set in the repo itself) or `global`.
    pub source: &'static str,
    /// Short name of hanko's folder, or folder/condition of the user's own rule.
    pub folder: Option<String>,
    /// `folder` is not a short name but a folder in hanko's block that hanko does not know.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unknown: bool,
    pub name: Option<String>,
    pub email: Option<String>,
    /// Only if git starts nothing but ssh with this key.
    pub ssh_key: Option<String>,
    /// `core.sshCommand` is another program, or the repo itself adds options such as a proxy.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub other_ssh_command: bool,
    /// Settings of the identity that the repo sets itself, whatever `source` says about the email.
    pub repo_sets: Vec<String>,
}

pub struct Hanko {
    /// `~/Library/Application Support/io.github.timosg.hanko` (see [`paths::data_dir`]).
    pub data_dir: PathBuf,
    pub home: PathBuf,
    pub(crate) store: ProfileStore,
    pub(crate) scope: CliScope,
}

struct Lock(File);

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// What a folder's server says about its sign-in, see [`Hanko::use_https`].
enum SignIn {
    Works { can_push: bool },
    /// It did not answer, or no longer takes the token.
    Unchecked,
    Missing,
}

impl Hanko {
    /// With the data folder from [`paths::data_dir`].
    pub fn open() -> Result<Self, String> {
        Self::at(paths::data_dir()?)
    }

    pub fn at(data_dir: PathBuf) -> Result<Self, String> {
        let home = paths::home_dir()?;
        Ok(Self {
            store: ProfileStore::new(data_dir.join("profiles.json")),
            scope: CliScope { base: data_dir.clone(), home: home.clone() },
            data_dir,
            home,
        })
    }

    /// Keeps the wrappers' view of the folders, the real glab/gh binaries and the `hanko`
    /// command in the wrapper folder current: afterwards it is this program.
    pub fn refresh(&self) -> Result<(), String> {
        self.locked(|| {
            self.scope.write_map(&self.store.load()?)?;
            if self.scope.installed() {
                self.scope.write_wrappers()?;
            }
            // Before the servers are asked: that can fail or take long.
            update::unblock(&self.data_dir);
            self.use_https(&self.store.load()?)
        })
    }

    /// Like [`Hanko::refresh`], but nobody asked for it, so it leaves more alone (see
    /// [`CliScope::renew`]). Asks no server, since the app runs it on the main thread on every start:
    /// folders signed in with an older version are for [`Hanko::notice_sign_in`].
    pub fn refresh_quietly(&self) -> Result<(), String> {
        self.locked_by_itself(|| {
            let outdated = self.scope.installed() && self.scope.is_outdated();
            self.scope.write_map(&self.store.load()?)?;
            self.scope.renew()?;
            // The wrappers are this version's now.
            update::unblock(&self.data_dir);
            if outdated { self.connect_https() } else { Ok(()) }
        })
    }

    /// Lets git over https use the sign-in of those of `profiles` that have one. Under the lock.
    fn use_https(&self, profiles: &[Profile]) -> Result<(), String> {
        if !self.scope.installed() {
            return Ok(());
        }
        let missing: Vec<&Profile> = profiles.iter().filter(|p| !self.scope.knows_sign_in(p) && self.scope.has_folder_login(p)).collect();
        // Asked, because a folder can be there without a sign-in: glab creates it whenever it runs.
        let found = proc::for_each(&missing, |p| match self.scope.folder_status(p) {
            Ok(s) if s.authenticated => SignIn::Works { can_push: self.can_push(p) },
            Ok(s) if !s.has_login() => SignIn::Missing,
            _ => SignIn::Unchecked,
        });
        missing.iter().zip(found).try_for_each(|(p, found)| match found {
            SignIn::Works { can_push } => self.scope.add_https(p, can_push),
            SignIn::Unchecked => self.scope.note_unchecked(p),
            SignIn::Missing => self.scope.forget_unchecked(p),
        })?;
        self.connect_https()
    }

    /// Catches up on [`Hanko::use_https`] for a folder that was signed in with an older version, or whose
    /// server could not be reached before, now that
    /// it says the folder is signed in. Or notes that it could not say so. Nobody asked for it, so errors do not matter: the next time tries again.
    pub fn notice_sign_in(&self, profile_id: &str, status: &forge::AuthStatus) {
        if !self.scope.installed() {
            return;
        }
        let _ = self.locked_by_itself(|| {
            let p = self.store.get(profile_id)?;
            match status {
                _ if self.scope.knows_sign_in(&p) => Ok(()),
                s if s.authenticated => self.use_https(&[p]),
                s if s.has_login() => self.scope.note_unchecked(&p),
                _ => self.scope.forget_unchecked(&p),
            }
        });
    }

    /// What the token of a folder that is signed in may do. Asks the server.
    pub(crate) fn scopes(&self, p: &Profile) -> Option<Vec<String>> {
        let (forge, host) = (p.forge?, p.forge_host.as_deref()?);
        let mut token = match forge {
            Forge::Gitlab => glab::token(&self.scope.folder_cfg(&p.id, forge).ok()?, host).ok()?,
            Forge::Github => keychain::read(&p.id).ok()??,
        };
        let scopes = forge::token_scopes(forge, host, &token);
        forge::wipe(&mut token);
        scopes
    }

    pub(crate) fn can_push(&self, p: &Profile) -> bool {
        p.forge.is_some_and(|f| f == Forge::Github || forge::can_push(f, self.scopes(p).as_deref()))
    }

    /// Makes `~/.gitconfig` and the list of folders fit: the block of an older version does not include the
    /// list, and something below it may take the sign-in over.
    fn connect_https(&self) -> Result<(), String> {
        let (g, profiles) = (self.git(), self.store.load()?);
        self.scope.write_map(&profiles)?;
        if profiles.iter().any(|p| self.scope.has_https(p)) && g.has_block()? {
            g.write_block(&g.block_entries()?)?;
        }
        Ok(())
    }

    /// Git over https uses the sign-in of this active folder.
    pub fn has_https(&self, p: &Profile) -> bool {
        self.scope.has_https(p) && self.git().block_entries().is_ok_and(|e| GitConfigPaths::is_applied_in(&e, p))
    }

    /// [`Hanko::refresh_quietly`] only if the wrappers or their list of folders are outdated. `brew upgrade` cannot do it.
    pub fn renew_wrappers(&self) -> Result<(), String> {
        if self.scope.installed() && (self.scope.is_outdated() || self.scope.has_old_map() || self.store.load().is_ok_and(|p| self.scope.has_stray_servers(&p))) {
            return self.refresh_quietly();
        }
        update::unblock(&self.data_dir);
        Ok(())
    }

    /// The daily look for a newer version that a wrapper in `base` starts in the background. Nobody reads along.
    pub fn look_for_wrapper(&self, base: &Path) {
        let Some(_only) = update::lock(base) else { return };
        // After a plain `brew upgrade`, this version is safe and the wrappers may not be: they go first. Only in
        // the usual data folder of this `HOME`: a sandbox can have another one, and the list of folders would be written for that.
        if self.data_dir == base && paths::is_usual_data_dir(base, &self.home) {
            let _ = self.renew_wrappers();
        }
        let _ = update::hint(base);
    }

    pub(crate) fn git(&self) -> GitConfigPaths {
        self.scope.git()
    }

    /// Runs `f` while holding the exclusive lock on the data folder. Not reentrant: calling a
    /// public method of [`Hanko`] in `f` that locks as well (most do) would hang forever.
    pub(crate) fn locked<T>(&self, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        self.locked_with(GitConfigPaths::keep_one_backup, f)
    }

    /// [`Hanko::locked`] for changes nobody asked for. They must not cost the user the backup that the
    /// command before has just named.
    pub(crate) fn locked_by_itself<T>(&self, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        self.locked_with(GitConfigPaths::keep_older_backup, f)
    }

    fn locked_with<T>(&self, tidy: fn(&GitConfigPaths, &[PathBuf]), f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        let _lock = self.lock()?;
        let (g, before) = (self.git(), self.git().backups());
        let result = f();
        // After an error, a backup may be the way back.
        if result.is_ok() {
            tidy(&g, &before);
        }
        result
    }

    /// The lock of [`Hanko::locked`], until it is dropped.
    fn lock(&self) -> Result<Lock, String> {
        fs::create_dir_all(&self.data_dir).map_err(|e| format!("Could not create {}: {e}", self.data_dir.display()))?;
        let path = self.data_dir.join(".lock");
        let file = File::options().create(true).truncate(false).write(true).open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        file.lock().map_err(|e| format!("Could not lock {}: {e}", path.display()))?;
        Ok(Lock(file))
    }

    fn tilde(&self, p: Option<PathBuf>) -> Option<String> {
        p.map(|b| paths::contract_tilde_with(&b.to_string_lossy(), &self.home))
    }

    fn view(&self, entries: &[(String, String)], overriding: Option<&Overriding>, p: Profile) -> ProfileView {
        let exists = paths::expand_tilde_with(&p.directory, &self.home).is_ok_and(|d| d.is_dir()) && self.spelled_now(&p).is_none();
        let overridden = overriding.is_some_and(|o| !o.hits(&p).is_empty());
        // Without the identity file, git skips the rule and says nothing.
        let has_file = self.git().identity_file(&p).is_ok_and(|f| f.is_file());
        let in_block = GitConfigPaths::is_applied_in(entries, &p) && has_file;
        ProfileView { exists, behind_link: self.behind_link(&p), in_block, applied: in_block && !overridden, profile_file: p.include_path(), profile: p }
    }

    /// The folder's name on the disk if only its spelling differs, e.g. `~/code/` for `~/Code/`.
    /// macOS finds the folder all the same, but git does not apply the rule.
    pub fn spelled_now(&self, p: &Profile) -> Option<String> {
        Some(paths::as_on_disk(&p.directory, &self.home)).filter(|now| *now != p.directory)
    }

    /// The real folder if the way to `p`'s folder is a symlink, and it is there. New folders are stored without.
    pub fn behind_link(&self, p: &Profile) -> Option<String> {
        paths::behind_link(&p.directory, &self.home).filter(|_| self.normalize_dir(Path::new(&p.directory)).is_some_and(|d| d.is_dir()) && self.spelled_now(p).is_none())
    }

    /* ---------- folders ---------- */

    pub fn profiles(&self) -> Result<Vec<ProfileView>, String> {
        self.locked(|| {
            let (entries, overriding) = (self.git().block_entries()?, self.git().overriding()?);
            Ok(self.store.load()?.into_iter().map(|p| self.view(&entries, overriding.as_ref(), p)).collect())
        })
    }

    pub fn profile(&self, id: &str) -> Result<Profile, String> {
        self.locked(|| self.store.get(id))
    }

    /// A folder by id, short name, directory (`~/code/x`, `./x`, `.`) or the directory's own name, if
    /// nothing else in the overview has it: linked folders and the user's own rules count as well.
    pub fn find(&self, query: &str) -> Result<Profile, String> {
        let all = self.locked(|| self.store.load())?;
        if let Some(p) = all.iter().find(|p| p.id == query || p.name == query) {
            return Ok(p.clone());
        }
        // Never stands for the whole folder: `hanko rm <companion>` would remove that.
        let only_linked = |dir: &str, p: &Profile| {
            format!("{} is only linked to “{1}”\nTo unlink it: hanko unlink {2}\nFor the whole folder, use “{1}”.", proc::one_line(dir), p.name, paths::shell_arg(dir))
        };
        let dir = self.normalize_dir(Path::new(query));
        if let Some(dir) = &dir {
            let is = |d: &String| self.normalize_dir(Path::new(d)).as_ref() == Some(dir);
            if let Some(p) = all.iter().find(|p| is(&p.directory)) {
                return Ok(p.clone());
            }
            if let Some(p) = all.iter().find(|p| p.linked.iter().any(is)) {
                return Err(only_linked(query, p));
            }
        }
        // The overview shows folders hanko does not manage like all others.
        let overview = self.overview()?;
        let mut others: Vec<(String, &native::Rule)> = vec![];
        for r in overview.rules.iter().filter(|r| !r.managed || r.unknown) {
            let Some(d) = native::rule_dir(&r.condition, &self.home).filter(|d| d.starts_with(['/', '~'])) else { continue };
            let known = all.iter().flat_map(Profile::directories).chain(others.iter().map(|(d, _)| d)).any(|k| self.is_same_dir(Path::new(&d), k));
            if !known {
                others.push((d, r));
            }
        }
        if let Some((d, r)) = others.iter().find(|(d, _)| self.is_same_dir(Path::new(query), d)) {
            return Err(not_managed(d, r));
        }
        // Not taken for the folder around it either: `hanko rm` would remove that.
        if let Some(dir) = dir.filter(|d| d.exists())
            && let Some(p) = self.folder_for(&dir)?.map(|v| v.profile)
        {
            return Err(format!("{} is not a folder of its own, but inside “{1}” ({2})\nFor the whole folder, use “{1}”.", proc::one_line(query), p.name, p.directory));
        }
        // By the name on the disk: an adopted folder is called after its file, not after the folder.
        let is_called = |d: &str| paths::leaf(d) == query;
        let main: Vec<&Profile> = all.iter().filter(|p| is_called(&p.directory)).collect();
        let linked: Vec<(&String, &Profile)> = all.iter().flat_map(|p| p.linked.iter().map(move |d| (d, p))).filter(|(d, _)| is_called(d)).collect();
        others.retain(|(d, _)| is_called(d));
        match (&main[..], &linked[..], &others[..]) {
            ([], [], []) => {}
            ([p], [], []) => return Ok((*p).clone()),
            ([], [(d, p)], []) => return Err(only_linked(d, p)),
            ([], [], [(d, r)]) => return Err(not_managed(d, r)),
            _ => {
                let main = main.iter().map(|p| format!("{} is “{1}”. Please use that name", proc::one_line(&p.directory), p.name));
                let linked = linked.iter().map(|(d, p)| format!("{} is linked to “{}”. To unlink it: hanko unlink {}", proc::one_line(d), p.name, paths::shell_arg(d)));
                let others = others.iter().map(|(d, r)| not_managed(d, r).replace('\n', ". "));
                let found: Vec<String> = main.chain(linked).chain(others).collect();
                return Err(format!("Several folders are called “{}”, so hanko does not know which one you mean\n{}", proc::one_line(query), found.join("\n")));
            }
        }
        let names: Vec<&str> = all.iter().map(|p| p.name.as_str()).collect();
        Err(if names.is_empty() {
            format!("No folder “{}”: hanko does not manage any folders yet", proc::one_line(query))
        } else {
            format!("No folder “{}”. Known folders: {}", proc::one_line(query), names.join(", "))
        })
    }

    /// The managed folder that contains `path` (the most specific one), if any.
    pub fn folder_for(&self, path: &Path) -> Result<Option<ProfileView>, String> {
        Ok(self.folders_for(path)?.into_iter().next())
    }

    /// Every managed folder that contains `path`, the most specific first. In a worktree the
    /// main repo counts, as for git and the glab/gh wrappers, unless it is in no folder.
    pub fn folders_for(&self, path: &Path) -> Result<Vec<ProfileView>, String> {
        let Some(here) = self.normalize_dir(path) else { return Ok(vec![]) };
        let views = self.profiles()?;
        if let Some(git_dir) = self.git_dir(&here) {
            let root = if git_dir.ends_with(".git") { git_dir.parent().unwrap_or(&git_dir) } else { &git_dir };
            let found = if here.starts_with(root) { vec![] } else { self.containing(&views, &git_dir) };
            if !found.is_empty() {
                return Ok(found);
            }
        }
        Ok(self.containing(&views, &here))
    }

    /// The folders `target` (a real path) lies in, linked ones included, the most specific first.
    pub(crate) fn containing(&self, views: &[ProfileView], target: &Path) -> Vec<ProfileView> {
        let mut found: Vec<(usize, ProfileView)> = views
            .iter()
            .filter_map(|v| {
                let len = v.profile.directories().filter_map(|d| self.normalize_dir(Path::new(d))).filter(|d| target.starts_with(d)).map(|d| d.as_os_str().len()).max()?;
                Some((len, v.clone()))
            })
            .collect();
        found.sort_by_key(|(n, _)| std::cmp::Reverse(*n));
        found.into_iter().map(|(_, v)| v).collect()
    }

    /// `path` is `dir` or inside it. Both may use `~`, relative parts or symlinks.
    pub fn is_within(&self, path: &Path, dir: &str) -> bool {
        matches!((self.normalize_dir(path), self.normalize_dir(Path::new(dir))), (Some(p), Some(d)) if p.starts_with(&d))
    }

    /// `a` and `b` name the same folder.
    pub fn is_same_dir(&self, a: &Path, b: &str) -> bool {
        matches!((self.normalize_dir(a), self.normalize_dir(Path::new(b))), (Some(x), Some(y)) if x == y)
    }

    pub(crate) fn normalize_dir(&self, path: &Path) -> Option<PathBuf> {
        paths::real_dir(&path.to_string_lossy(), &self.home)
    }

    /// Creates (`id` empty) or updates a folder. An applied folder stays in sync with its edits;
    /// a new one is not applied yet (see [`Hanko::apply`]). If the applied folder cannot be
    /// updated in `~/.gitconfig`, nothing changes.
    pub fn save_profile(&self, mut profile: Profile) -> Result<SaveResult, String> {
        let mut before = None;
        let mut result = self.locked(|| {
            // The adopted identity file is only ever set by `adopt_rule`, never by a caller:
            // otherwise anyone could point git's writer at an arbitrary file (`~/.ssh/config`, …).
            // Linked folders likewise: the window's form does not know them.
            let old = Some(&profile.id).filter(|id| !id.is_empty()).and_then(|id| self.store.get(id).ok());
            before = old.as_ref().map(|o| (o.git_user_email.clone(), o.directory.clone()));
            self.check_new(old.as_ref(), &mut profile)?;
            (profile.config_file, profile.linked) = match old {
                Some(o) => (o.config_file, o.linked),
                None => self.kept_from_block(&profile)?,
            };
            self.save_locked(profile)
        })?;
        let p = &result.profile.profile;
        if result.profile.applied && before.is_some_and(|(email, dir)| email != p.git_user_email || dir != p.directory)
            && let Some(own) = self.own_emails(p)
        {
            result.warning = Some(result.warning.map_or(own.clone(), |w| format!("{w}\n{own}")));
        }
        Ok(result)
    }

    /// Refuses if hanko's block has a rule for `dir` that no folder of hanko has, for example on a new Mac,
    /// and `p` would replace it by its own identity file and lose settings such as signing.
    pub(crate) fn keep_settings(&self, p: &Profile, dir: &str) -> Result<(), String> {
        let (g, is_dir) = (self.git(), |d: &String| self.is_same_dir(Path::new(dir), d));
        if self.store.load()?.iter().any(|o| o.directories().any(is_dir)) {
            return Ok(());
        }
        let file = g.block_entries()?.iter().rfind(|(d, _)| is_dir(d)).map(|(_, path)| native::resolve_include(path, &self.home));
        let Some(file) = file.filter(|f| f.is_file() && !g.identity_file(p).is_ok_and(|own| g.is_same_file(&own, f))) else { return Ok(()) };
        let lost = gitconfig::other_settings(&file)?;
        if lost.is_empty() {
            return Ok(());
        }
        let [shown, lost] = [paths::contract_tilde_with(&file.to_string_lossy(), &self.home), lost.join(", ")].map(|s| proc::one_line(&s));
        Err(format!("{} would lose settings that hanko does not take over\nThey are in {shown}: {lost}. To keep them, set the folder up on its own: hanko add {}\nIf you do not need them, remove the rule for this folder from ~/.gitconfig first. Nothing was changed.", proc::one_line(dir), paths::shell_arg(dir)))
    }

    /// Identity file and linked folders of a new folder, if hanko's block has a rule for it already,
    /// for example on a new Mac: the file stays, with all that is in it. Refuses if the folder needs
    /// another file and would lose settings by that.
    fn kept_from_block(&self, p: &Profile) -> Result<(Option<String>, Vec<String>), String> {
        let (g, p) = (self.git(), profiles::normalize(p.clone(), &self.home)?);
        let all = self.store.load()?;
        let place = |d: &str| paths::Place::of(d, &self.home);
        let known: Vec<_> = all.iter().flat_map(Profile::directories).map(|d| place(d)).collect();
        let mut rules = g.block_entries()?;
        rules.retain(|(d, _)| !known.iter().any(|k| k.is_same(&place(d))));
        let is_own = |d: &str| place(d).is_same(&place(&p.directory));
        let file = rules.iter().rfind(|(d, _)| is_own(d)).map(|(_, path)| native::resolve_include(path, &self.home));
        let Some(file) = file.filter(|f| f.is_file()) else { return Ok(Default::default()) };
        let shown = paths::contract_tilde_with(&file.to_string_lossy(), &self.home);

        // Several rules of hanko with one file: they were linked.
        let linked: Vec<String> = rules.iter().filter(|(d, path)| !is_own(d) && profiles::is_safe_dir(d) && g.is_same_file(&native::resolve_include(path, &self.home), &file)).map(|(d, _)| d.clone()).collect();
        let dirs: Vec<&str> = linked.iter().map(String::as_str).chain([p.directory.as_str()]).collect();
        let now = native::identity_of(&native::read_file_values(&file)?);
        let same = now.email.as_ref() == Some(&p.git_user_email)
            && now.name.as_ref().is_none_or(|n| *n == p.git_user_name)
            && now.ssh_key.as_deref().map(|k| paths::tidy_with(k, &self.home)) == p.ssh_key_path;
        let owner = all.iter().find(|o| g.identity_file(o).is_ok_and(|f| g.is_same_file(&f, &file)));
        // hanko's own file is called after the folder.
        let name = shown.strip_prefix("~/.gitconfig-").filter(|_| GitConfigPaths::is_managed_file(&file));
        let named = name.is_none_or(|n| n == p.name);
        let alone = linked.is_empty() && !g.is_used_elsewhere(&file, &dirs);
        if owner.is_none() && named && (same || alone) && profiles::is_safe_dir(&shown) {
            return Ok((name.is_none().then_some(shown), linked));
        }

        // It would write that file, and with it change the other folders.
        if name.is_some() && named && !alone {
            return Err(format!("{}\nNothing was changed.", g.taken(&file, &p)));
        }
        let lost = gitconfig::other_settings(&file)?;
        if lost.is_empty() {
            return Ok(Default::default());
        }
        let advice = match (owner, name) {
            (Some(o), _) => format!("The file belongs to “{0}”. To use its identity here as well: hanko link {0} {1}", o.name, paths::shell_arg(&p.directory)),
            (None, Some(n)) if !named => format!("To keep them, please use the short name “{n}” (in the terminal: `--short {n}`)."),
            _ => "Other folders use this file, too. To keep the settings, please use the name, email and SSH key that are in it.".into(),
        };
        let [shown, lost] = [shown, lost.join(", ")].map(|s| proc::one_line(&s));
        Err(format!("{} would lose settings that hanko does not take over\nThey are in {shown}: {lost}. {advice}\nIf you do not need them, remove the rule for this folder from ~/.gitconfig first. Nothing was changed.", p.directory))
    }

    /// A short name for setting up the folder of `rule` again, whose file no other folder uses.
    fn name_for_unknown(&self, g: &GitConfigPaths, rule: &native::Rule, profiles: &[Profile]) -> String {
        let dirs: Vec<&str> = rule.directory.as_deref().into_iter().collect();
        let free = |n: &str| !profiles.iter().any(|p| p.name.eq_ignore_ascii_case(n));
        let file = |n: &str| self.home.join(format!(".gitconfig-{n}"));
        // The name from before. If the file is missing, writing it must not wake up another rule.
        if let Some(n) = rule.file.strip_prefix("~/.gitconfig-")
            && profiles::short_name(n).as_deref() == Some(n)
            && free(n)
            && (rule.exists || !g.is_used_elsewhere(&file(n), &dirs))
        {
            return n.to_string();
        }
        let base = native::name_for(rule);
        let names = std::iter::once(base.clone()).chain((2..).map(|i| format!("{base}-{i}")));
        names.into_iter().find(|n| free(n) && !file(n).exists() && !g.is_used_elsewhere(&file(n), &dirs)).unwrap_or(base)
    }

    /// The rule hanko's block has for `dir`, if hanko does not know that folder.
    pub fn unknown_rule(&self, dir: &str) -> Result<Option<native::Rule>, String> {
        Ok(self.overview()?.rules.into_iter().rfind(|r| r.short_name.is_some() && r.directory.as_deref().is_some_and(|d| self.is_same_dir(Path::new(dir), d))))
    }

    /// Puts the real folder in place of a link to it. Git goes by that one, and by the link only
    /// right after `cd`.
    fn follow_link(&self, p: &mut Profile) -> Result<(), String> {
        let Some(real) = paths::behind_link(&p.directory, &self.home) else { return Ok(()) };
        // The home folder is in it, and with it everything.
        if self.is_within(&self.home, &real) {
            return Err(profiles::TOO_LARGE.into());
        }
        // Otherwise the refusal would name a character the user did not type.
        if !profiles::is_safe_dir(&real) {
            let [link, real] = [&p.directory, &real].map(|d| proc::one_line(d));
            return Err(format!("{link} is a link to {real}, and hanko cannot use a folder with such a name\nPlease rename that folder, or choose another one."));
        }
        p.directory = real;
        Ok(())
    }

    /// What only counts for a new folder, email or server, so that an older entry can still be edited.
    fn check_new(&self, old: Option<&Profile>, p: &mut Profile) -> Result<(), String> {
        if old.is_none_or(|o| o.directory != p.directory) {
            self.follow_link(p)?;
            if let Ok(dir) = paths::expand_tilde_with(&p.directory, &self.home) {
                // Without the trailing `/`, with which a file does not count as one.
                if dir.components().collect::<PathBuf>().is_file() {
                    return Err(format!("{} is a file, not a folder", proc::one_line(p.directory.trim_end_matches('/'))));
                }
                if dir.is_absolute() && self.is_within(&self.home, &dir.to_string_lossy()) {
                    return Err(profiles::TOO_LARGE.into());
                }
            }
        }
        if old.is_none_or(|o| o.git_user_email != p.git_user_email) {
            profiles::check_typed_email(&p.git_user_email)?;
        }
        let server = |p: &Profile| (p.forge, p.forge_host.as_deref().and_then(|h| profiles::validate_host(h).ok()));
        let (forge, host) = server(p);
        if old.is_none_or(|o| server(o) != (forge, host.clone())) {
            match (forge, host.as_deref()) {
                (Some(Forge::Gitlab), Some("github.com")) => return Err("github.com is GitHub, not GitLab\nPlease choose GitHub. In the terminal: --github".into()),
                (Some(Forge::Github), Some("gitlab.com")) => return Err("gitlab.com is GitLab, not GitHub\nPlease choose GitLab. In the terminal: --gitlab".into()),
                (Some(f), Some(h)) => forge::check_supported(f, h)?,
                _ => {}
            }
        }
        if old.is_some_and(|o| o.directory != p.directory) {
            self.keep_settings(p, &p.directory)?;
        }
        Ok(())
    }

    /// The same checks before a new key is made for a folder that is there already. Changes nothing.
    pub(crate) fn check_edit(&self, p: &mut Profile) -> Result<(), String> {
        self.locked(|| self.check_new(Some(&self.store.get(&p.id)?), p))
    }

    /// Stores `profile` as it is and brings an applied folder up to date. Under the lock.
    /// The keychain entry of a GitHub token does not say which server it is for. So before the
    /// folder moves to another one, the token is gone: if hanko is interrupted, the folder is
    /// signed out, and the old token never goes to the new server.
    pub(crate) fn save_locked(&self, profile: Profile) -> Result<SaveResult, String> {
        let Some((prev, mut token)) = self.withdraw_token(&profile)? else { return self.save_moved(profile) };
        let result = self.save_moved(profile);
        // Back only if the folder is still at the old server.
        let stayed = result.is_err() && self.store.get(&prev.id).is_ok_and(|p| (p.forge, &p.forge_host) == (prev.forge, &prev.forge_host));
        let host = prev.forge_host.as_deref().unwrap_or_default();
        let back = if stayed { keychain::store(&prev.id, &format!("hanko: GitHub token for {} ({host})", prev.name), &token) } else { Ok(()) };
        forge::wipe(&mut token);
        match (result, back) {
            (Err(e), Err(_)) => Err(with_note(&e, "The GitHub token of the folder could not be restored. Please sign in again.")),
            (r, _) => r,
        }
    }

    /// Takes the folder's GitHub token out of the keychain if `new` is on another server.
    fn withdraw_token(&self, new: &Profile) -> Result<Option<(Profile, String)>, String> {
        let Ok(prev) = self.store.get(&new.id) else { return Ok(None) };
        let draft = profiles::normalize(new.clone(), &self.home)?;
        if prev.forge != Some(Forge::Github) || (prev.forge, &prev.forge_host) == (draft.forge, &draft.forge_host) {
            return Ok(None);
        }
        let refuse = |e: String| {
            format!("Could not delete the current GitHub token\nIt would go to the new server otherwise. The folder stays with its current server.{}{e}", forge::DETAILS)
        };
        let Some(mut token) = keychain::read(&prev.id).map_err(refuse)? else { return Ok(None) };
        if let Err(e) = keychain::delete(&prev.id) {
            forge::wipe(&mut token);
            return Err(refuse(e));
        }
        Ok(Some((prev, token)))
    }

    /// [`Hanko::save_locked`] once no token can go to a wrong server any more.
    fn save_moved(&self, profile: Profile) -> Result<SaveResult, String> {
        let g = self.git();
        let (s, scope) = (&self.store, &self.scope);
        let entries = g.block_entries()?;
        let was_applied = s.get(&profile.id).is_ok_and(|o| GitConfigPaths::is_applied_in(&entries, &o));
        // Renamed and active: the new identity file must be free, checked before anything is stored.
        if was_applied && profile.config_file.is_none() {
            let draft = profiles::normalize(profile.clone(), &g.home)?;
            let file = g.identity_file(&draft)?;
            if file.exists() && !GitConfigPaths::is_managed_file(&file) {
                return Err(format!("{}\nNothing was changed.", g.taken(&file, &draft)));
            }
        }
        // Every file the update below may touch, as it is now, so a failure can put them back.
        let snapshot = match s.get(&profile.id).ok().filter(|_| was_applied) {
            Some(old) => {
                let draft = profiles::normalize(profile.clone(), &g.home)?;
                let mut files = vec![g.gitconfig(), g.identity_file(&old)?, g.identity_file(&draft)?];
                files.dedup();
                Some(Snapshot::take(&files)?)
            }
            None => None,
        };
        let (saved, previous) = s.upsert(profile, &g.home)?;
        let mut warning = None;
        if let (Some(prev), Some(snapshot)) = (previous.as_ref().filter(|_| was_applied), &snapshot) {
            let result = g.conflicts().and_then(|known| self.apply_profile(&g, &saved, Some(prev), &known, &mut None)).and_then(|applied| {
                warning = applied.warning;
                let (old, new) = (g.identity_file(prev)?, g.identity_file(&saved)?);
                // `work` and `Work` are one file on most Macs.
                if old != new && !fsutil::is_one_file(&old, &new) { g.remove_managed_file(prev) } else { Ok(()) }
            });
            if let Err(e) = result {
                // Back to the folder as it was: ~/.gitconfig, both identity files, the store.
                let restored = snapshot.restore();
                let _ = s.upsert(prev.clone(), &g.home);
                return Err(match restored {
                    Ok(()) => unchanged(&e),
                    Err(r) => with_note(&e, &format!("Could not undo the change: {r}")),
                });
            }
        }
        // Another server or forge: the old folder login no longer applies.
        if let Some(prev) = previous.as_ref().filter(|prev| prev.forge.is_some() && (prev.forge, &prev.forge_host) != (saved.forge, &saved.forge_host)) {
            let others: Vec<Profile> = s.load()?.into_iter().filter(|o| o.id != prev.id).collect();
            // What a failed sign-out leaves would still count as a sign-in, and glab would go on with it.
            let purged = scope.folder_purge(prev, &others).or_else(|e| scope.remove_folder_dirs(&prev.id).map_err(|more| format!("{e}\n{more}")).and(Err(e)));
            let failed = purged.unwrap_or_else(|e| Some(logout_warning(prev, &e)));
            warning = [warning, failed].into_iter().flatten().reduce(|a, b| format!("{a}\n{b}"));
        }
        scope.write_map(&s.load()?)?;
        Ok(SaveResult { profile: self.view(&g.block_entries()?, g.overriding()?.as_ref(), saved), warning })
    }

    /// Removes a folder from hanko. A folder adopted from the user's own rule gets that rule
    /// back, so it keeps working as before hanko; others fall back to the global identity.
    pub fn delete_profile(&self, profile_id: &str) -> Result<DeleteResult, String> {
        let g = self.git();
        self.locked(|| {
            let (s, scope) = (&self.store, &self.scope);
            let removed = s.get(profile_id)?;
            let mut entries = g.block_entries()?;
            let was_applied = GitConfigPaths::is_applied_in(&entries, &removed);
            let own = removed.entries();
            entries.retain(|e| !own.contains(e));
            // First, so that nothing has changed if it fails.
            let file = g.identity_file(&removed)?;
            let lost = removed.config_file.is_none() && GitConfigPaths::is_managed_file(&file) && crate::uninstall::has_own_settings(&file);
            let backup = if lost { Some(paths::contract_tilde_with(&gitconfig::backup_file(&file)?.to_string_lossy(), &self.home)) } else { None };
            let native = removed.config_file.as_ref().filter(|_| was_applied && g.identity_file(&removed).is_ok_and(|f| f.exists()));
            match native {
                Some(file) => g.release_rule(&entries, &removed.directory, file)?,
                None => g.write_block(&entries)?,
            };
            g.remove_managed_file(&removed)?;
            s.remove(profile_id)?;
            let rest = s.load()?;
            scope.write_map(&rest)?;
            // Logout last: if a step above fails, the folder is still complete, login included.
            // glab/gh login of the folder: gone with it (shared keychain entries stay).
            let mut warning = scope.folder_purge(&removed, &rest).unwrap_or_else(|e| Some(logout_warning(&removed, &e)));
            if let Err(e) = scope.remove_folder_dirs(&removed.id) {
                warning = Some(warning.map_or(e.clone(), |w| format!("{w}\n{e}")));
            }
            Ok(DeleteResult { restored: native.is_some(), backup, warning })
        })
    }

    /// Undoes [`Hanko::save_profile`] for a new folder that is not active yet. Unlike
    /// [`Hanko::delete_profile`], a rule that was in hanko's block before stays.
    pub(crate) fn forget_new(&self, profile_id: &str) -> Result<(), String> {
        self.locked(|| {
            self.store.remove(profile_id)?;
            self.scope.write_map(&self.store.load()?)
        })
    }

    /// Writes the folder's identity file and its `includeIf` rule ("Activate"). If that fails,
    /// everything is as before.
    pub fn apply(&self, profile_id: &str) -> Result<ApplyResult, String> {
        let g = self.git();
        self.locked(|| {
            let old = self.store.get(profile_id)?;
            let checked = checked(&old, &g.home)?;
            let snapshot = Snapshot::take(&[g.gitconfig(), g.identity_file(&old)?, g.identity_file(&checked)?])?;
            let before = self.store.load()?;
            let (mut backup, mut file_backup) = (None, None);
            let result = (|| {
                let (new, prev) = if checked == old {
                    (checked, None)
                } else {
                    // Not in the form hanko writes, so not written by hanko: store what gets applied,
                    // or the folder would not count as active. Rules in the old form go away with it.
                    let (new, _) = self.store.upsert(checked, &g.home)?;
                    self.scope.write_map(&self.store.load()?)?;
                    (new, Some(&old))
                };
                let applied = self.apply_profile(&g, &new, prev, &g.conflicts()?, &mut file_backup)?;
                backup = applied.backup.as_deref().map(|b| paths::expand_tilde_with(b, &self.home)).transpose()?;
                // Not a success if something still overrides the folder.
                g.held_up(&new, &IDENTITY_KEYS)?.map_or(Ok(applied), Err)
            })();
            let result = result.map(|mut applied| {
                if let Err(e) = self.store.get(profile_id).and_then(|p| self.use_https(&[p])) {
                    applied.warning = Some(applied.warning.map_or(https_warning(&e), |w| format!("{w}\n{}", https_warning(&e))));
                }
                applied
            });
            result.map_err(|e| {
                // The next try has to know the old form again.
                let _ = self.store.save_all(&before).and_then(|()| self.scope.write_map(&before));
                if let Err(r) = snapshot.restore() {
                    return with_note(&e, &format!("Could not undo the change: {r}"));
                }
                for b in [&backup, &file_backup].into_iter().flatten() {
                    let _ = fs::remove_file(b);
                }
                e
            })
        })
    }

    /// Writes the identity file and puts the profile into the block, replacing
    /// a previous version of it (`prev`) and any stale entry for its folder.
    /// Refuses, before writing anything, if a nested folder would get another identity by it;
    /// `known`: such conflicts from before the change, which are not this call's business.
    /// `file_backup` gets the backup of an adopted identity file as soon as it exists,
    /// so a caller can put the file back even if a later step fails.
    fn apply_profile(&self, g: &GitConfigPaths, p: &Profile, prev: Option<&Profile>, known: &[Conflict], file_backup: &mut Option<PathBuf>) -> Result<ApplyResult, String> {
        // Only the checked copy is used from here on: normalising drops what stands before a `..`,
        // so a raw path can hold more than the check has seen.
        let p = &checked(p, &g.home)?;
        let mut entries = g.block_entries()?;
        let stale = prev.map(Profile::entries).unwrap_or_default();
        // Also a rule that names one of the folders through a link, unless it is another folder's.
        let others: Vec<_> = self.store.load()?.iter().filter(|o| o.id != p.id).flat_map(Profile::entries).collect();
        let own: Vec<_> = p.directories().map(|d| paths::Place::of(d, &g.home)).collect();
        let replaced = |e: &(String, String)| p.directories().any(|d| *d == e.0) || !others.contains(e) && own.iter().any(|o| o.is_same(&paths::Place::of(&e.0, &g.home)));
        let file = g.identity_file(p)?;
        // Another rule may wait for that file, for example of a folder hanko does not know.
        let had_it = |e: &(String, String)| (replaced(e) || stale.contains(e)) && g.is_same_file(&native::resolve_include(&e.1, &g.home), &file);
        let dirs: Vec<&str> = p.directories().map(String::as_str).collect();
        if p.config_file.is_none() && !entries.iter().any(had_it) && g.is_used_elsewhere(&file, &dirs) {
            return Err(g.taken(&file, p));
        }
        let missing = p.config_file.is_some() && !file.is_file();
        entries.retain(|e| !replaced(e) && !stale.contains(e));
        entries.extend(p.entries());
        g.check_block(&entries, known)?;
        *file_backup = g.write_identity(p, prev)?;
        let backup = g.write_block(&entries)?;
        let warning = missing.then(|| {
            format!("{} was missing. hanko wrote it again, but only with the name, email and SSH key\nIf it had other settings, such as a key for signing, add them again or put a backup of the file back.", p.include_path())
        });
        Ok(ApplyResult { profile_file: p.include_path(), backup: self.tilde(backup), file_backup: self.tilde(file_backup.clone()), warning })
    }

    /* ---------- ~/.gitconfig ---------- */

    fn overview_of(&self, g: &GitConfigPaths, profiles: &[Profile]) -> Result<native::GitOverview, String> {
        let content = g.read_gitconfig()?.unwrap_or_default();
        let mut o = native::build_overview(&content, &g.home, profiles);
        // Git itself, outside every repo: it can also come from `~/.config/git/config` or an included file.
        let global = self.git_identity(Path::new("/"))?;
        o.global = native::identity_of(&global.into_iter().map(|(key, (_, _, value))| (key, value)).collect());
        for r in o.rules.iter_mut().filter(|r| r.managed && r.profile_id.is_none()) {
            let known = |d: &str| profiles.iter().any(|p| p.directories().any(|x| x == d || self.is_same_dir(Path::new(d), x)));
            let Some(dir) = r.directory.as_deref().filter(|d| !known(d)) else { continue };
            r.unknown = self.normalize_dir(Path::new(dir)).is_some_and(|d| d.is_dir());
            r.short_name = Some(self.name_for_unknown(g, r, profiles));
        }
        Ok(o)
    }

    /// Global identity and every include rule in `~/.gitconfig`.
    pub fn overview(&self) -> Result<native::GitOverview, String> {
        let g = self.git();
        self.locked(|| self.overview_of(&g, &self.store.load()?))
    }

    /// Who commits in `path`. Inside a repo git itself answers, so every rule, its order and the
    /// repo's own settings count. Elsewhere: the last matching folder rule, as in a new repo.
    pub fn identity_at(&self, path: &Path) -> Result<IdentityAt, String> {
        // git prefers `author.*` to `user.*`.
        self.identity_by(path, &["author.email", "user.email"])
    }

    /// [`Hanko::identity_at`] with the email from the first of `emails` that is set in a repo.
    pub(crate) fn identity_by(&self, path: &Path, emails: &[&str]) -> Result<IdentityAt, String> {
        let o = self.overview()?;
        let profiles = self.profiles()?;
        let of_rule = |r: &native::Rule| match profiles.iter().find(|v| r.managed && Some(&v.profile.id) == r.profile_id.as_ref()) {
            Some(v) => ("folder", Some(v.profile.name.clone()), false),
            None => (if r.managed { "folder" } else { "handmade" }, Some(r.directory.clone().unwrap_or_else(|| r.condition.clone())).filter(|f| !f.is_empty()), r.managed),
        };
        // Inside a repo git compares its rules with the git folder, for a worktree the main repo's.
        let git_dir = self.git_dir(path);
        // Outside a repo git would answer too, but without the rules for folders.
        let mut set = git_dir.as_ref().map(|_| self.git_identity(path)).transpose()?.unwrap_or_default();
        // git takes an empty one as not set.
        set.retain(|key, (_, _, value)| !((key.starts_with("author.") || key.starts_with("committer.")) && value.is_empty()));
        let is_own = |scope: &str| matches!(scope, "local" | "worktree");
        let mut repo_sets: Vec<String> = set.iter().filter(|(_, (scope, ..))| is_own(scope)).map(|(key, _)| key.replace("core.sshcommand", "core.sshCommand").replace("signingkey", "signingKey")).collect();
        repo_sets.sort();
        let target = git_dir.unwrap_or_else(|| path.to_path_buf());
        let applies = |r: &&native::Rule| r.directory.as_deref().is_none_or(|d| self.is_within(&target, d));

        if let Some((scope, file, email)) = emails.iter().find_map(|key| set.remove(*key)) {
            let file = paths::contract_tilde_with(&file, &self.home);
            let (source, folder, unknown) = match o.rules.iter().rev().filter(applies).find(|r| r.file == file) {
                Some(r) => of_rule(r),
                None if is_own(&scope) => ("repo", None, false),
                None => ("global", None, false),
            };
            let command = set.remove("core.sshcommand").filter(|(_, _, c)| !c.is_empty());
            let ssh_key = command.as_ref().and_then(|(scope, _, c)| native::plain_ssh_key(c, &self.home, !is_own(scope)));
            let mut value = |key| set.remove(key).map(|(_, _, v)| v);
            return Ok(IdentityAt { source, folder, unknown, name: value("author.name").or_else(|| value("user.name")), email: Some(email), other_ssh_command: command.is_some() && ssh_key.is_none(), ssh_key, repo_sets });
        }
        let rule = o.rules.iter().rev().filter(|r| r.directory.is_some()).filter(applies).find(|r| r.identity.as_ref().is_some_and(|i| i.email.is_some()));
        let (source, folder, unknown) = rule.map_or(("global", None, false), of_rule);
        let own = rule.and_then(|r| r.identity.clone()).unwrap_or_default();
        let command = own.ssh_command.or(o.global.ssh_command);
        let ssh_key = command.as_ref().and_then(|c| native::plain_ssh_key(c, &self.home, true));
        Ok(IdentityAt { source, folder, unknown, name: own.name.or(o.global.name), email: own.email.or(o.global.email), other_ssh_command: command.is_some() && ssh_key.is_none(), ssh_key, repo_sets })
    }

    /// Output of git in `path`, `None` if it fails.
    pub(crate) fn git_in(&self, path: &Path, args: &[&str]) -> Option<String> {
        self.git_run(path, args).ok().filter(|o| o.success()).map(|o| o.stdout)
    }

    /// Runs git in `path`, for callers that need to know why it failed.
    pub(crate) fn git_run(&self, path: &Path, args: &[&str]) -> Result<proc::Output, String> {
        let git = paths::resolve_bin("git")?;
        let dir = paths::expand_tilde_with(&path.to_string_lossy(), &self.home)?;
        // git is started elsewhere (see `proc::run_env`).
        let dir = std::path::absolute(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let dir = dir.to_string_lossy();
        // `GIT_DIR` (set in hooks) would name another repo than `path`.
        let env = [("HOME", Some(self.home.clone().into_os_string())), ("GIT_DIR", None), ("GIT_WORK_TREE", None)];
        proc::run_env(&git, &[&["-C", &dir], args].concat(), None, proc::GIT_TIMEOUT, &env)
    }

    /// `GIT_CONFIG_GLOBAL` makes git read another file instead of `~/.gitconfig`. If that one does not
    /// include it, no folder of hanko applies in this terminal. In words, or `None` if all is well.
    pub fn config_unread(&self) -> Option<String> {
        std::env::var_os("GIT_CONFIG_GLOBAL")?;
        let rules = self.git().block_entries().ok()?;
        let seen = self.git_run(Path::new("/"), &["config", "--includes", "--get-regexp", r"^includeif\."]).ok()?.stdout;
        let unread = rules.iter().any(|(dir, _)| !seen.contains(&format!("gitdir:{dir}.path ")));
        unread.then(|| {
            "This terminal sets GIT_CONFIG_GLOBAL, so Git does not read ~/.gitconfig, and no folder of hanko applies\nTo use them here: unset GIT_CONFIG_GLOBAL, or let that file include ~/.gitconfig".into()
        })
    }

    /// The git folder of the repo at `path`: `<repo>/.git`, or `<main repo>/.git/worktrees/<name>`
    /// in a worktree. `None` outside a repo.
    pub(crate) fn git_dir(&self, path: &Path) -> Option<PathBuf> {
        let out = self.git_in(path, &["rev-parse", "--absolute-git-dir"])?;
        Some(PathBuf::from(out.trim_end_matches('\n')))
    }

    /// `(scope, file, value)` of every setting that says who commits at `path`, by its key in lower case. One call for all: `hanko which` may run for every shell prompt.
    fn git_identity(&self, path: &Path) -> Result<HashMap<String, (String, String, String)>, String> {
        let keys = r"^((user|author|committer)\.(name|email)|user\.signingkey|core\.sshcommand)$";
        let out = self.git_run(path, &["config", "--show-scope", "--show-origin", "-z", "--get-regexp", keys])?;
        // 1: none of them is set.
        if !out.success() && out.code != Some(1) {
            return Err(format!("Git cannot read its configuration{}{}", forge::DETAILS, out.combined()));
        }
        let mut parts = out.stdout.split('\0').map(str::to_string);
        let mut found = HashMap::new();
        while let (Some(scope), Some(origin), Some(entry)) = (parts.next(), parts.next(), parts.next()) {
            // Without a line break the key stands alone in the file. The last entry wins, as in git.
            let (key, value) = entry.split_once('\n').unwrap_or((&entry, ""));
            found.insert(key.to_string(), (scope, origin.strip_prefix("file:").unwrap_or(&origin).to_string(), value.to_string()));
        }
        Ok(found)
    }

    /// Turns a native `gitdir:` rule into a folder: the rule moves from the user's part of
    /// `~/.gitconfig` into hanko's block (one backup before); the included file stays.
    pub fn adopt_rule(&self, condition: &str) -> Result<AdoptResult, String> {
        let g = self.git();
        self.locked(|| {
            let (s, scope) = (&self.store, &self.scope);
            let profiles = s.load()?;
            let o = self.overview_of(&g, &profiles)?;
            let rule = o
                .rules
                .iter()
                .find(|r| !r.managed && r.condition == condition)
                .ok_or_else(|| format!("Rule {condition:?} not found"))?;
            let mut draft = native::profile_from_rule(rule, &o.global, &profiles)?;
            self.follow_link(&mut draft)?;
            // Backup first: if it fails, nothing has been touched yet.
            let backup = g.backup()?;
            let (saved, _) = match s.upsert(draft, &g.home) {
                Ok(r) => r,
                Err(e) => {
                    let _ = fs::remove_file(&backup);
                    return Err(e);
                }
            };
            // The original ~/.gitconfig and the user's identity file, to put back if a step fails.
            let snapshot = match g.identity_file(&saved).and_then(|f| Snapshot::take(&[g.gitconfig(), f])) {
                Ok(s) => s,
                Err(e) => {
                    let _ = s.remove(&saved.id);
                    return Err(unchanged(&e));
                }
            };
            let result = g.conflicts().and_then(|known| {
                let (effect, keys) = (g.effect_of(condition)?, g.keys_of(condition)?);
                let later = g.later_than(condition, &keys)?;
                g.remove_native_section(condition)?;
                self.apply_profile(&g, &saved, None, &known, &mut None)?;
                // What had an effect in the user's own rule must keep it.
                if let Some(why) = g.held_up(&saved, &effect)? {
                    return Err(why);
                }
                match g.later_than(&format!("gitdir:{}", saved.directory), &keys)?.into_iter().find(|l| !later.contains(l)) {
                    None => Ok(()),
                    Some(l) => Err(format!(
                        "hanko cannot take over this rule yet\nIn ~/.gitconfig, {l} comes before it. In the hanko block, your rule would come first and lose. Please move it above the hanko block by hand."
                    )),
                }
            });
            if let Err(e) = result {
                let restored = snapshot.restore();
                let _ = s.remove(&saved.id);
                return Err(match restored {
                    Ok(()) => unchanged(&e),
                    Err(r) => with_note(&e, &format!("Could not undo the change: {r}")),
                });
            }
            scope.write_map(&s.load()?)?;
            Ok(AdoptResult { profile: self.view(&g.block_entries()?, g.overriding()?.as_ref(), saved), backup: self.tilde(Some(backup)) })
        })
    }

    /// `[user]` in `~/.gitconfig`: the identity outside all folders. Returns the backup.
    pub fn set_global_identity(&self, name: &str, email: &str) -> Result<Option<String>, String> {
        profiles::check_typed_email(email)?;
        let (name, email) = profiles::validate_identity(name, email)?;
        let g = self.git();
        self.locked(|| {
            let before = Snapshot::take(&[g.gitconfig()])?;
            let undo = |backup: Option<PathBuf>| {
                before.restore()?;
                backup.map_or(Ok(()), |b| fs::remove_file(&b).map_err(|e| format!("{}: {e}", b.display())))
            };
            let failed = |e: String, backup| match undo(backup) {
                Ok(()) => unchanged(&e),
                Err(r) => with_note(&e, &format!("Could not undo the change: {r}")),
            };
            let mut backup = None;
            // Set in another file as well that git reads later?
            let set = match g.set_global_identity(&name, &email, &mut backup).and_then(|()| self.git_identity(Path::new("/"))) {
                Ok(set) => set,
                Err(e) => return Err(failed(e, backup)),
            };
            let other = [("user.name", &name), ("user.email", &email)].iter().find_map(|(key, value)| match set.get(*key) {
                Some((_, _, v)) if v == *value => None,
                found => Some(found.map(|(_, file, _)| proc::one_line(&paths::contract_tilde_with(file, &self.home)))),
            });
            let Some(file) = other else { return Ok(self.tilde(backup)) };
            undo(backup)?;
            Err(match file {
                Some(file) => format!("The default identity was not changed: {file} sets another one, and Git reads that later\nPlease change it in {file}, or remove it there and try again."),
                // Not even ours: git reads another file.
                None => "The default identity was not changed: this terminal sets GIT_CONFIG_GLOBAL, so Git does not read ~/.gitconfig\nPlease run it again after: unset GIT_CONFIG_GLOBAL".into(),
            })
        })
    }

    /* ---------- glab / gh ---------- */

    /// Logins in glab/gh's global configuration. With the wrapper they no longer apply in the
    /// terminal, but tools calling glab/gh directly still see them.
    pub fn global_logins() -> Result<Vec<forge::ForgeAccounts>, String> {
        let t = std::thread::spawn(|| forge::accounts(&Cfg::Global, Forge::Gitlab, &[]));
        let github = forge::accounts(&Cfg::Global, Forge::Github, &[]);
        let mut gitlab = t.join().map_err(|_| "The glab query crashed".to_string())?;
        // glab lists gitlab.com even without any login; only real logins count.
        gitlab.hosts.retain(|h| !h.accounts.is_empty() || h.authenticated);
        Ok(vec![gitlab, github])
    }

    /// Removes a global login for one server: from the config, and from the keychain unless
    /// a folder still uses the entry. Returns whether there was one.
    pub fn global_logout(&self, forge: Forge, host: &str) -> Result<bool, String> {
        let host = profiles::validate_host(host)?;
        self.locked(|| self.scope.global_logout(forge, &host, &self.store.load()?, None))
    }

    /// glab/gh login of one folder, read from the folder's own config.
    pub fn auth_status(&self, profile_id: &str) -> Result<forge::AuthStatus, String> {
        let p = self.profile(profile_id)?;
        self.scope.folder_status(&p)
    }

    /// Folder of a rule the user wrote below hanko's part of `~/.gitconfig` that replaces this one.
    pub fn replaced_by(&self, p: &Profile) -> Option<String> {
        self.overview().ok()?.rules.into_iter().find(|r| r.managed && r.directory.as_ref() == Some(&p.directory))?.overridden_by
    }

    /// Repos in an active folder that set another email themselves, in words. `None` if there are none.
    pub fn own_emails(&self, p: &Profile) -> Option<String> {
        checks::own_emails(self, p)
    }

    /// Logs the folder in. The caller wipes `token` afterwards.
    /// 1. Ask the server whose token it is; nothing changes if it says no.
    /// 2. GitLab: refuse if another folder on the server uses another account: glab has
    ///    one token per server; it would switch silently. GitHub folders each keep their
    ///    own token, so any number of tokens (e.g. one per organisation) can coexist.
    /// 3. Remove a global login for the server: it would apply everywhere.
    /// 4. Store the token for the folder: glab in its own config (keychain), GitHub in
    ///    hanko's keychain entry for the folder, then drop an older gh login of the folder.
    pub fn login(&self, profile_id: &str, token: &str) -> Result<FolderLogin, String> {
        self.locked(|| {
            let (s, scope) = (&self.store, &self.scope);
            let (p, forge, host) = folder_cli(s, profile_id)?;
            let info = forge::check_token(forge, &host, token)?;
            let profiles = s.load()?;
            self.check_account(&p, forge, &host, &info.login, &profiles)?;
            let mut removed_global = vec![];
            // Unknown is not "none": it would stay unnoticed, and with GitLab use the new token.
            let global = forge::status(&Cfg::Global, forge, &host).map_err(|e| {
                format!("Could not check the global sign-in to {host}\nIt would still apply everywhere. The folder is not signed in, and nothing was changed. Please try again.{}{e}", forge::DETAILS)
            })?;
            if global.has_login() {
                let removed = scope
                    .global_logout(forge, &host, &profiles, Some(token))
                    .map_err(|e| format!("Could not remove the global sign-in to {host}\nThe folder is not signed in. If there are several global accounts, some may already be signed out.{}{e}", forge::DETAILS))?;
                // glab also finds the token of another folder here.
                if removed {
                    removed_global = global.accounts.iter().map(|a| format!("{}@{host}", a.login)).collect();
                }
            }
            let result = self.store_login(&p, forge, &host, &info, token, &profiles).map_err(|e| {
                if removed_global.is_empty() {
                    return e;
                }
                with_note(&e, &format!("The global sign-in ({}) was already removed.", removed_global.join(", ")))
            })?;
            Ok(FolderLogin { result, removed_global })
        })
    }

    /// Refuses `login` if another folder on the GitLab server uses another account.
    pub(crate) fn check_account(&self, p: &Profile, forge: Forge, host: &str, login: &str, profiles: &[Profile]) -> Result<(), String> {
        let taken = self.scope.account_conflicts(forge, p, host, login, profiles)?;
        if taken.is_empty() {
            return Ok(());
        }
        Err(format!(
            "{host} is already signed in with another account\n{} uses one account per server for all folders. Signed in: {}. \
             The token belongs to {login}. Please sign out there first, or use a token of that account. Nothing was changed.",
            forge.cli(),
            taken.join(", ")
        ))
    }

    /// Stores a checked token for the folder. Under the lock.
    pub(crate) fn store_login(&self, p: &Profile, forge: Forge, host: &str, info: &forge::TokenInfo, token: &str, profiles: &[Profile]) -> Result<forge::LoginResult, String> {
        // The gh wrapper reads the server from here: after an interrupted change it may be the old one.
        self.scope.write_map(profiles)?;
        let cfg = self.scope.ensure_folder_cfg(&p.id, forge)?;
        let mut result = match forge {
            Forge::Gitlab => forge::login(&cfg, forge, host, token),
            Forge::Github => gh::login_folder(&cfg, &p.id, &format!("hanko: GitHub token for {} ({}@{host})", p.name, info.login), host, token).map(|mut r| {
                // Older login of the folder in gh's shared entries: no longer used.
                if let Err(e) = self.scope.release_shared(p, forge, host, profiles) {
                    r.warning = Some(format!("Could not remove the old gh sign-in of the folder: {e}"));
                }
                r
            }),
        }?;
        result.scopes = info.scopes.clone();
        // With a token that can only read, git keeps the sign-in it had: a push would fail.
        let https = self.scope.add_https(p, forge::can_push(forge, info.scopes.as_deref()));
        if let Err(e) = https.and_then(|()| self.connect_https()) {
            result.warning = Some(result.warning.map_or(https_warning(&e), |w| format!("{w}\n{}", https_warning(&e))));
        }
        Ok(result)
    }

    /// Logs the folder out; a keychain entry another folder still uses stays.
    pub fn logout(&self, profile_id: &str) -> Result<FolderLogout, String> {
        self.locked(|| {
            let (p, _, _) = folder_cli(&self.store, profile_id)?;
            let profiles = self.store.load()?;
            let warning = self.scope.folder_logout(&p, &profiles)?;
            self.scope.write_map(&profiles)?;
            Ok(FolderLogout { status: self.scope.folder_status(&p)?, warning })
        })
    }

    pub fn wrapper_status(&self) -> cliscope::WrapperStatus {
        self.scope.status()
    }

    /// Shells that find another gh before hanko's. Starts them, so it takes a moment.
    pub fn wrapper_missing(&self) -> Vec<String> {
        self.scope.missing_shells()
    }

    /// Wrappers for glab/gh (and `hanko`) plus links in `~/.local/bin`; with `shell_files`
    /// also a marked `PATH` line in the shell files (backup first).
    pub fn wrapper_install(&self, shell_files: bool) -> Result<cliscope::WrapperChange, String> {
        let change = self.scope.install(|| self.lock(), || self.store.load(), shell_files)?;
        self.locked(|| self.use_https(&self.store.load()?))
            .map_err(|e| format!("The wrappers are set up, but Git over https does not use the sign-ins of the folders{}{e}", forge::DETAILS))?;
        Ok(change)
    }

    pub fn wrapper_remove(&self) -> Result<cliscope::WrapperChange, String> {
        self.locked(|| self.scope.uninstall())
    }

    /* ---------- SSH, checks, uninstall ---------- */

    fn key_of(&self, profile_id: &str) -> Result<(Profile, String), String> {
        let p = self.profile(profile_id)?;
        let key = p.ssh_key_path.clone().ok_or_else(|| {
            let n = &p.name;
            format!("“{n}” has no SSH key of its own\nFor a new one: `hanko edit {n} --new-key`. For one you have: `hanko edit {n} --ssh-key PATH`.")
        })?;
        Ok((p, key))
    }

    /// Generates a key at the folder's `sshKeyPath`; returns the public key.
    pub fn generate_ssh_key(&self, profile_id: &str) -> Result<String, String> {
        let (p, key) = self.key_of(profile_id)?;
        ssh::generate(&key, &p.git_user_email)
    }

    pub fn public_key(&self, profile_id: &str) -> Result<String, String> {
        ssh::read_public_key(&self.key_of(profile_id)?.1)
    }

    /// Copies the public key to the clipboard and returns it.
    pub fn copy_public_key(&self, profile_id: &str) -> Result<String, String> {
        ssh::copy_public_key(&self.key_of(profile_id)?.1)
    }

    pub fn run_checks(&self, profile_id: &str) -> Result<checks::CheckReport, String> {
        let p = self.profile(profile_id)?;
        let scope = self.scope.clone();
        let pinned = self.data_dir.join("known_hosts");
        checks::run(self, &p, Some(&pinned), || scope.folder_status(&p))
    }

    /// What "Remove hanko completely" would do.
    pub fn uninstall_plan(&self) -> Result<uninstall::Plan, String> {
        let g = self.git();
        // Before the lock: taking it would create `.lock` in a folder that is not hanko's.
        uninstall::check_data_dir(&self.data_dir, &self.home)?;
        self.locked(|| uninstall::plan(&g, &self.scope, &self.store.load()?))
    }

    /// Undoes everything hanko changed. SSH keys and backups stay.
    pub fn uninstall_all(&self) -> Result<uninstall::Report, String> {
        let g = self.git();
        // Before the lock: taking it would create `.lock` in a folder that is not hanko's.
        uninstall::check_data_dir(&self.data_dir, &self.home)?;
        self.locked(|| uninstall::run(&g, &self.scope, &self.store.load()?))
    }
}

/// An error message with one more sentence of hanko's own, before the details.
pub(crate) fn with_note(e: &str, note: &str) -> String {
    match e.split_once(forge::DETAILS) {
        Some((msg, details)) => format!("{msg}\n{note}{}{details}", forge::DETAILS),
        None => format!("{e}\n{note}"),
    }
}

/// The profile plus its forge and server.
pub(crate) fn folder_cli(store: &ProfileStore, profile_id: &str) -> Result<(Profile, Forge, String), String> {
    let p = store.get(profile_id)?;
    let (Some(forge), Some(host)) = (p.forge, p.forge_host.clone()) else {
        return Err(format!("“{}” has no sign-in (GitLab/GitHub) set up", p.name));
    };
    Ok((p, forge, profiles::validate_host(&host)?))
}

/// Why no command can change the folder `dir` of the rule `r`, which hanko does not manage, and what to do.
fn not_managed(dir: &str, r: &native::Rule) -> String {
    let shown = proc::one_line(dir);
    if r.unknown {
        return format!("{shown} is in hanko's part of ~/.gitconfig, but hanko does not know it\nTo see how to set it up again: hanko status");
    }
    if r.adoptable {
        return format!("You set up {shown} by hand, so hanko does not manage it yet\nTo let hanko manage it: hanko adopt {}", paths::shell_arg(dir));
    }
    let why: Vec<String> = r.notes.iter().map(|n| proc::one_line(n)).collect();
    format!("You set up {shown} by hand, and hanko cannot take it over\n{}", why.join("\n")).trim_end().to_string()
}

/// An error after which everything is as before.
fn unchanged(e: &str) -> String {
    if e.contains("Nothing was changed.") { e.to_string() } else { with_note(e, "Nothing was changed.") }
}

/// Files as they were, to put back after a failed multi-file update.
/// `None`: the file did not exist (and is removed again on restore).
struct Snapshot(Vec<(PathBuf, Option<Vec<u8>>)>);

impl Snapshot {
    fn take(files: &[PathBuf]) -> Result<Self, String> {
        files
            .iter()
            .map(|f| {
                let target = fsutil::resolve_target(f);
                match fs::read(&target) {
                    Ok(b) => Ok((target, Some(b))),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((target, None)),
                    Err(e) => Err(format!("Could not read {}: {e}", f.display())),
                }
            })
            .collect::<Result<_, _>>()
            .map(Self)
    }

    fn restore(&self) -> Result<(), String> {
        let mut errors = vec![];
        for (path, content) in &self.0 {
            let r = match content {
                Some(b) if fs::read(path).ok().as_ref() != Some(b) => fsutil::write_atomic(path, b),
                Some(_) => Ok(()),
                None if path.exists() => fs::remove_file(path).map_err(|e| format!("Could not delete {}: {e}", path.display())),
                None => Ok(()),
            };
            errors.extend(r.err());
        }
        if errors.is_empty() { Ok(()) } else { Err(errors.join("\n")) }
    }
}

/// profiles.json may have been edited or copied from elsewhere, and the key path ends up in
/// `core.sshCommand`, which git runs through a shell. So a folder is checked again before writing.
fn checked(p: &Profile, home: &Path) -> Result<Profile, String> {
    profiles::normalize(p.clone(), home).map_err(|e| format!("“{}” in profiles.json is not valid: {e}", proc::one_line(&p.name)))
}

/// Warning for a folder that is signed in, but not for git over https.
fn https_warning(e: &str) -> String {
    format!("Git over https does not use the sign-in of the folder: {e}")
}

/// Warning for a folder login that could not be removed.
fn logout_warning(p: &Profile, e: &str) -> String {
    let cli = p.forge.map_or("CLI", |f| f.cli());
    let host = p.forge_host.as_deref().unwrap_or("?");
    format!("Could not remove the {cli} sign-in of “{}” to {host}. The token may still be in the macOS keychain.\n{e}", p.name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rollback after a failed save: changed files get their bytes back, new ones go away.
    #[test]
    fn snapshot_restores_changed_deleted_and_new_files() {
        let tmp = tempfile::tempdir().unwrap();
        let (changed, deleted, new) = (tmp.path().join("a"), tmp.path().join("b"), tmp.path().join("c"));
        fs::write(&changed, "old a").unwrap();
        fs::write(&deleted, "old b").unwrap();
        let snap = Snapshot::take(&[changed.clone(), deleted.clone(), new.clone()]).unwrap();
        fs::write(&changed, "new a").unwrap();
        fs::remove_file(&deleted).unwrap();
        fs::write(&new, "new c").unwrap();
        snap.restore().unwrap();
        assert_eq!(fs::read_to_string(&changed).unwrap(), "old a");
        assert_eq!(fs::read_to_string(&deleted).unwrap(), "old b");
        assert!(!new.exists());
    }

    fn draft(name: &str, dir: &str) -> Profile {
        Profile {
            id: String::new(),
            name: name.into(),
            directory: dir.into(),
            git_user_name: "Max Muster".into(),
            git_user_email: format!("max@{name}.example"),
            ssh_key_path: None,
            forge: None,
            forge_host: None,
            config_file: None,
            linked: vec![],
        }
    }

    fn hanko_in(home: &Path) -> Hanko {
        let data = home.join("data");
        Hanko { data_dir: data.clone(), home: home.into(), store: ProfileStore::new(data.join("profiles.json")), scope: CliScope { base: data, home: home.into() } }
    }

    fn read(p: PathBuf) -> String {
        fs::read_to_string(p).unwrap()
    }

    /// `~/.gitconfig` with the user's own rules `(folder, file)`, each file with `<file>@x`.
    fn own_rules(home: &Path, rules: &[(&str, &str)]) {
        let mut c = "[user]\n\tname = G\n\temail = global@x\n".to_string();
        for (dir, file) in rules {
            c += &format!("[includeIf \"gitdir:{dir}\"]\n\tpath = ~/{file}\n");
            fs::write(home.join(file), format!("[user]\n\tname = N\n\temail = {file}@x\n")).unwrap();
        }
        fs::write(home.join(".gitconfig"), c).unwrap();
    }

    /// An active folder can be edited; renaming it onto a file that is not hanko's is refused
    /// and leaves everything as it was.
    #[test]
    fn active_folder_is_edited_but_never_onto_a_foreign_file() {
        let tmp = tempfile::tempdir().unwrap();
        let h = hanko_in(tmp.path());
        let p = h.save_profile(draft("work", "~/code/work/")).unwrap().profile.profile;
        h.apply(&p.id).unwrap();
        let p = h.save_profile(Profile { git_user_email: "new@work.example".into(), ..p }).unwrap().profile.profile;
        assert!(read(tmp.path().join(".gitconfig-work")).contains("new@work.example"));

        fs::write(tmp.path().join(".gitconfig-mine"), "[user]\n\tname = mine\n").unwrap();
        let before = read(tmp.path().join(".gitconfig"));
        let e = h.save_profile(Profile { name: "mine".into(), ..p.clone() }).unwrap_err();
        assert!(e.contains("not managed by hanko"), "{e}");
        assert_eq!(read(tmp.path().join(".gitconfig-mine")), "[user]\n\tname = mine\n");
        assert_eq!(read(tmp.path().join(".gitconfig")), before);
        assert_eq!(h.profile(&p.id).unwrap(), p);
    }

    /// `~/.gitconfig` links into a folder that cannot be written: the new identity file is
    /// already there when the update fails, and has to go again.
    #[test]
    fn failed_save_rolls_everything_back() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let dotfiles = home.join("dotfiles");
        fs::create_dir(&dotfiles).unwrap();
        fs::write(dotfiles.join("gitconfig"), "").unwrap();
        std::os::unix::fs::symlink(dotfiles.join("gitconfig"), home.join(".gitconfig")).unwrap();
        let h = hanko_in(home);
        let p = h.save_profile(draft("work", "~/code/work/")).unwrap().profile.profile;
        h.apply(&p.id).unwrap();
        let (config, identity) = (read(home.join(".gitconfig")), read(home.join(".gitconfig-work")));

        fs::set_permissions(&dotfiles, fs::Permissions::from_mode(0o500)).unwrap();
        let result = h.save_profile(Profile { name: "renamed".into(), git_user_email: "new@x.example".into(), ..p.clone() });
        fs::set_permissions(&dotfiles, fs::Permissions::from_mode(0o700)).unwrap();

        assert!(result.unwrap_err().contains("Nothing was changed"));
        assert!(!home.join(".gitconfig-renamed").exists());
        assert_eq!(read(home.join(".gitconfig")), config);
        assert_eq!(read(home.join(".gitconfig-work")), identity);
        assert_eq!(h.profile(&p.id).unwrap(), p);
    }

    /// The enclosing folder's rule would override the nested one. adopt has already taken the
    /// rule out of the user's part by then, so this also covers its rollback.
    #[test]
    fn adopting_over_a_nested_rule_is_refused_and_rolled_back() {
        let tmp = tempfile::tempdir().unwrap();
        let h = hanko_in(tmp.path());
        own_rules(tmp.path(), &[("~/code/", "parent"), ("~/code/kunde/", "child")]);
        let before = read(tmp.path().join(".gitconfig"));
        let e = h.adopt_rule("gitdir:~/code/").unwrap_err();
        assert!(e.contains("hanko adopt ~/code/kunde/") && e.contains("Nothing was changed"), "{e}");
        assert_eq!(read(tmp.path().join(".gitconfig")), before);
        assert!(h.profiles().unwrap().is_empty());
        // The nested one first works, then the enclosing one too.
        h.adopt_rule("gitdir:~/code/kunde/").unwrap();
        h.adopt_rule("gitdir:~/code/").unwrap();
    }

    /// Rules already in the wrong order (an older hanko did that) can still be adopted, in
    /// either order, and are right afterwards.
    #[test]
    fn adopting_repairs_an_old_wrong_order() {
        for order in [["gitdir:~/code/", "gitdir:~/code/kunde/"], ["gitdir:~/code/kunde/", "gitdir:~/code/"]] {
            let tmp = tempfile::tempdir().unwrap();
            let h = hanko_in(tmp.path());
            own_rules(tmp.path(), &[("~/code/kunde/", "child"), ("~/code/", "parent")]);
            let o = h.overview().unwrap();
            assert_eq!(o.rules[0].overridden_by.as_deref(), Some("~/code/"));
            assert_eq!(o.rules[1].overridden_by, None);
            for c in order {
                h.adopt_rule(c).unwrap();
            }
            assert!(h.overview().unwrap().rules.iter().all(|r| r.overridden_by.is_none()));
        }
    }

    /// Removing an adopted folder gives the user's own rule back.
    #[test]
    fn deleting_an_adopted_folder_restores_the_own_rule() {
        let tmp = tempfile::tempdir().unwrap();
        let h = hanko_in(tmp.path());
        own_rules(tmp.path(), &[("~/code/kunde/", "child")]);
        let p = h.adopt_rule("gitdir:~/code/kunde/").unwrap().profile.profile;
        assert!(h.delete_profile(&p.id).unwrap().restored);
        let o = h.overview().unwrap();
        assert_eq!(o.rules.iter().map(|r| (r.condition.as_str(), r.managed)).collect::<Vec<_>>(), [("gitdir:~/code/kunde/", false)]);
        assert!(tmp.path().join("child").exists());
    }

    /// Enclosing and nested folder both in the block: the one in between has no right place.
    #[test]
    fn middle_folder_is_removed_after_the_nested_one() {
        let tmp = tempfile::tempdir().unwrap();
        let h = hanko_in(tmp.path());
        own_rules(tmp.path(), &[("~/a/", "a"), ("~/a/b/", "b"), ("~/a/b/c/", "c")]);
        let [c, b, _] = ["~/a/b/c/", "~/a/b/", "~/a/"].map(|d| h.adopt_rule(&format!("gitdir:{d}")).unwrap().profile.profile.id);
        let before = read(tmp.path().join(".gitconfig"));
        assert!(h.delete_profile(&b).unwrap_err().contains("~/a/b/c/"));
        assert_eq!(read(tmp.path().join(".gitconfig")), before);
        h.delete_profile(&c).unwrap();
        h.delete_profile(&b).unwrap();
        assert!(h.overview().unwrap().rules.iter().all(|r| r.overridden_by.is_none()));
    }

    /// A key path with shell syntax in a tampered profiles.json never reaches `core.sshCommand`.
    #[test]
    fn apply_refuses_a_tampered_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let h = Hanko { data_dir: data.clone(), home: tmp.path().into(), store: ProfileStore::new(data.join("profiles.json")), scope: CliScope { base: data, home: tmp.path().into() } };
        let p = Profile { id: "abc".into(), ssh_key_path: Some("~/.ssh/k;touch /tmp/x".into()), ..draft("work", "~/code/work/") };
        h.store.save_all(&[p]).unwrap();
        assert!(h.apply("abc").unwrap_err().contains("SSH key"));
        assert!(!tmp.path().join(".gitconfig-work").exists() && !tmp.path().join(".gitconfig").exists());

        // `$(…)/..` vanishes when the path is checked, so it must not be written either.
        let p = Profile { id: "abc".into(), ssh_key_path: Some("~/.ssh/$(id>pwn)/../k".into()), ..draft("work", "~/code/x\"]\n[core]/../work") };
        h.store.save_all(&[p]).unwrap();
        h.apply("abc").unwrap();
        let written = [".gitconfig-work", ".gitconfig"].map(|f| fs::read_to_string(tmp.path().join(f)).unwrap());
        assert!(written[0].contains("ssh -i ~/.ssh/k ") && !written.concat().contains("pwn") && !written.concat().contains("x\""), "{written:?}");
        let view = &h.profiles().unwrap()[0];
        assert!(view.applied && view.profile.directory == "~/code/work/", "{view:?}");
    }

    #[test]
    fn finds_folders_by_name_and_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("code/work");
        let nested = work.join("inner");
        fs::create_dir_all(&nested).unwrap();
        let h = Hanko { data_dir: tmp.path().join("data"), home: tmp.path().into(), store: ProfileStore::new(tmp.path().join("data/profiles.json")), scope: CliScope { base: tmp.path().join("data"), home: tmp.path().into() } };
        let saved = h.save_profile(draft("work", &work.to_string_lossy())).unwrap().profile.profile;
        h.save_profile(draft("inner", &nested.to_string_lossy())).unwrap();

        assert_eq!(h.find("work").unwrap().id, saved.id);
        assert_eq!(h.find(&saved.id).unwrap().name, "work");
        assert_eq!(h.find("~/code/work").unwrap().id, saved.id);
        assert!(h.find("nope").unwrap_err().contains("Known folders: work, inner"));

        // The most specific folder wins.
        assert_eq!(h.folder_for(&nested.join("repo")).unwrap().unwrap().profile.name, "inner");
        assert_eq!(h.folder_for(&work.join("x")).unwrap().unwrap().profile.name, "work");
        assert!(h.folder_for(tmp.path()).unwrap().is_none());

        // Also inside a plain repo around both.
        assert!(std::process::Command::new("/usr/bin/git").args(["init", "-q"]).arg(&work).status().unwrap().success());
        assert_eq!(h.folder_for(&nested).unwrap().unwrap().profile.name, "inner");

        // A caller's profile, such as an old one from the window's form, never undoes a link.
        let other = tmp.path().join("other");
        fs::create_dir_all(&other).unwrap();
        h.link(&saved.id, &other).unwrap();
        assert_eq!(h.save_profile(saved.clone()).unwrap().profile.profile.linked, ["~/other/"]);

        // `~`, symlinked temp folders (/var vs /private/var) and folders not created yet.
        assert!(h.is_within(&nested.join("repo"), "~/code/work/"));
        assert!(!h.is_within(tmp.path(), "~/code/work/"));
        assert!(h.is_same_dir(&work, "~/code/work/"));
        assert!(h.is_same_dir(&tmp.path().join("code/new"), "~/code/new"));
    }
}
