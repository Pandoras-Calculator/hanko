//! Sign-ins of folders from hanko up to 0.7, or made in a folder with gh and glab themselves. Their tokens are in the
//! keychain entries that gh and glab share between all configurations. hanko moves each one to the folder's own entry, once.
//! Whatever goes wrong here, nothing is lost: the wrappers and `hanko` ask for a new sign-in.

use crate::cliscope::{BASH_FILES, CliScope, NONE, SHELL_FILES};
use crate::forge::{self, Cfg, Forge};
use crate::profiles::Profile;
use crate::{gh, glab, keychain, wrapper};
use std::fs;
use std::path::{Path, PathBuf};

fn text_of(files: &[PathBuf]) -> impl Iterator<Item = String> {
    files.iter().filter_map(|f| fs::read_to_string(f).ok())
}

/// The account for `host` in the files of gh or glab. Empty if they do not name it.
fn account(forge: Forge, cfg: &Cfg, host: &str) -> Option<String> {
    let files = if forge == Forge::Github { gh::config_files(cfg) } else { glab::config_files(cfg) };
    text_of(&files).flat_map(|text| wrapper::accounts(forge, &text)).find(|(h, _)| h == host).map(|(_, user)| user)
}

impl CliScope {
    /// The folder's sign-in is still an old one: its account.
    pub(crate) fn old_account(&self, p: &Profile) -> Option<String> {
        let (forge, host) = (p.forge?, p.forge_host.as_deref()?);
        account(forge, &self.folder_cfg(&p.id, forge).ok()?, host)
    }

    /// glab's settings where nobody is signed in with hanko, and that name a server: glab up to hanko 0.7.0 wrote gitlab.com into all of them.
    fn stray_settings(&self, profiles: &[Profile]) -> Vec<PathBuf> {
        let signed_in = |p: &Profile| p.forge == Some(Forge::Gitlab) && (self.old_account(p).is_some() || self.has_token(p));
        let dirs = profiles.iter().map(|p| (p.id.as_str(), Some(p))).chain([(NONE, None)]).filter_map(|(id, p)| Some((self.folder_dir(id, Forge::Gitlab).ok()?, p)));
        dirs.filter(|(dir, p)| fs::read_to_string(dir.join("config.yml")).is_ok_and(|text| glab::names_servers(&text)) && !p.is_some_and(signed_in)).map(|(dir, _)| dir).collect()
    }

    /// There is something for [`CliScope::move_sign_ins`].
    pub(crate) fn has_old_sign_ins(&self, profiles: &[Profile]) -> bool {
        profiles.iter().any(|p| self.old_account(p).is_some()) || !self.stray_settings(profiles).is_empty()
    }

    /// Asks no server. What does not work, for example because the keychain is locked, stays for the next time.
    pub(crate) fn move_sign_ins(&self, profiles: &[Profile]) {
        let old: Vec<(&Profile, Forge, &str, String)> = profiles.iter().filter_map(|p| Some((p, p.forge?, p.forge_host.as_deref()?, self.old_account(p)?))).collect();
        let done: Vec<_> = old.iter().filter(|(p, forge, host, user)| self.move_token(p, *forge, host, user).is_ok()).collect();
        for (p, forge, host, user) in &done {
            let Ok(dir) = self.folder_dir(&p.id, *forge) else { continue };
            let cfg = Cfg::Folder(dir.clone());
            // The shared entry goes with the last folder that used it.
            let is_last = self.old_account(p).is_some() && !old.iter().any(|(o, f, h, u)| o.id != p.id && (f, h) == (forge, host) && (*f == Forge::Gitlab || u == user) && self.old_account(o).is_some());
            if is_last && !self.may_be_global(*forge, host) {
                let _ = match forge {
                    Forge::Gitlab => glab::logout(&cfg, host).map(|_| ()),
                    // Not revoked: the folder uses it.
                    Forge::Github => gh::logout(&cfg, host, user, false),
                };
            }
            let _ = match forge {
                Forge::Gitlab => glab::forget_account(&dir),
                Forge::Github => gh::forget(&cfg, host),
            };
        }
        for dir in self.stray_settings(profiles) {
            let _ = glab::forget_servers(&dir);
        }
    }

    /// Copies the folder's token to its own entry. One that gh or glab keep renewing would soon stop working there, so that folder
    /// has to sign in again.
    fn move_token(&self, p: &Profile, forge: Forge, host: &str, user: &str) -> Result<(), String> {
        if keychain::exists(forge, host, &p.id)? {
            return Ok(());
        }
        let cfg = self.folder_cfg(&p.id, forge)?;
        let (mut token, expires) = match forge {
            Forge::Gitlab => (glab::token(&cfg, host)?, glab::is_oauth(&cfg, host)?),
            Forge::Github => gh::token(&cfg, host, None)?,
        };
        let stored = if expires { Ok(()) } else { keychain::store(forge, host, &p.id, &keychain::label(p, user), &token) };
        forge::wipe(&mut token);
        stored
    }

    /// A global sign-in uses the shared entry, or hanko cannot tell: the app does not know a folder for configurations that only the
    /// shell files name.
    pub(crate) fn may_be_global(&self, forge: Forge, host: &str) -> bool {
        let is_usual = |l: &str| l.split_once("/.config").is_some_and(|(_, rest)| !rest.trim_start_matches('/').starts_with(|c: char| c.is_alphanumeric()));
        let elsewhere = |l: &str| ["XDG_CONFIG_HOME", "GH_CONFIG_DIR", "GLAB_CONFIG_DIR"].iter().any(|v| l.contains(v)) && !l.trim_start().starts_with('#') && !is_usual(l);
        let names_a_folder = |f: &&str| fs::read_to_string(self.home.join(Path::new(f))).is_ok_and(|text| text.lines().any(elsewhere));
        account(forge, &Cfg::Global, host).is_some() || SHELL_FILES.iter().chain(&BASH_FILES).any(names_a_folder)
    }
}
