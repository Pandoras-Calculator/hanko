//! Per-profile health checks, shown as a traffic light.

use crate::companions::{common_git_dir, git_dir_of, is_server_of, own_git_dir, url_host, walk};
use crate::hanko::Hanko;
use crate::profiles::Profile;
use crate::{cliscope, forge, native, paths, proc, ssh};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Ok,
    Skip,
    Warn,
    Fail,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Check {
    pub id: &'static str,
    pub label: String,
    pub level: Level,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckReport {
    pub overall: Level,
    /// To show, also with `jq -r`: a repo from an unpacked archive can have any name.
    pub test_repo: Option<String>,
    pub checks: Vec<Check>,
}

/// Most characters of foreign text (a repo's setting, a server's answer) in a message.
const MAX_QUOTE: usize = 300;

/// The same for the path of a repo. Its name can hold hundreds of spaces, and wrap into something like a line of hanko's own.
const MAX_PATH: usize = 1000;

/// How long hanko looks at all repos together. Usually milliseconds, but an unpacked archive can bring
/// hundreds of repos that git hangs on.
const LOOK_TIMEOUT: Duration = Duration::from_secs(60);

/// How deep hanko looks for repos: `<folder>/<group>/<subgroup>/<repo>`.
const REPO_DEPTH: usize = 3;

/// See [`repos_of`].
struct Repos {
    /// Should use the folder's identity, the nearest first. Worktrees come last.
    own: Vec<PathBuf>,
    /// Worktrees whose main repo belongs to another folder: git uses the identity of that one.
    foreign: Vec<PathBuf>,
    /// Their `.git` leads nowhere.
    broken: Vec<PathBuf>,
}

/// The repos in the folder and its linked ones. Not those in a folder inside it that has a rule of its own.
fn repos_of(h: &Hanko, p: &Profile) -> Result<Repos, String> {
    let real = |d: &str| h.normalize_dir(Path::new(d));
    let views: Vec<_> = h.profiles()?.into_iter().filter(|v| v.in_block || v.profile.id == p.id).collect();
    let others = views.iter().filter(|v| v.profile.id != p.id);
    let mut skip: Vec<PathBuf> = others.flat_map(|v| v.profile.directories()).filter_map(|d| real(d)).collect();
    let own_rules = h.overview()?.rules;
    let own_rules = own_rules.iter().filter(|r| (!r.managed || r.unknown) && r.overridden_by.is_none() && r.identity.as_ref().is_some_and(|i| i.email.is_some()));
    skip.extend(own_rules.filter_map(|r| real(&native::rule_dir(&r.condition, &h.home)?)));

    let mut r = Repos { own: vec![], foreign: vec![], broken: vec![] };
    let mut worktrees: Vec<PathBuf> = vec![];
    for dir in p.directories().filter_map(|d| real(d)) {
        let mut found = vec![];
        walk(&dir, REPO_DEPTH, &skip, &mut |d| {
            let repo = d.to_path_buf();
            if own_git_dir(d).is_some() {
                if !r.own.contains(&repo) {
                    found.push(repo);
                }
            } else if let Some(g) = git_dir_of(d) {
                match h.containing(&views, &g).first() {
                    Some(o) if o.profile.id != p.id => r.foreign.push(repo),
                    _ => worktrees.push(repo),
                }
            } else if std::fs::symlink_metadata(d.join(".git")).is_ok() {
                r.broken.push(repo);
            }
        });
        found.sort_by_key(|r| (r.components().count(), r.clone()));
        r.own.extend(found);
    }
    for list in [&mut worktrees, &mut r.foreign, &mut r.broken] {
        list.sort();
        list.dedup();
    }
    r.own.extend(worktrees);
    Ok(r)
}

/// What git uses in a repo.
#[derive(PartialEq, Eq)]
struct Used {
    /// `user.email`, empty if not set.
    email: String,
    /// The repo sets the email itself.
    own_email: bool,
    /// `author.email` and `committer.email`, if the repo sets another one than the folder's. git prefers them.
    other_author: Vec<(&'static str, String)>,
    /// The same from outside the repo, mostly from `~/.gitconfig`: setting, email and file.
    author_elsewhere: Vec<(&'static str, String, String)>,
    /// Names that differ from the folder's: setting, value and whether the repo sets it itself.
    other_name: Vec<(&'static str, String, bool)>,
    /// The SSH key in words, if it is not the folder's, and whether the repo sets it itself.
    other_key: Option<(String, bool)>,
}

impl Used {
    /// The settings with which the repo itself replaces the folder's email, and their values. The one
    /// git uses for the author comes first.
    fn replaced(&self, p: &Profile) -> Vec<(&'static str, &str)> {
        let mut all: Vec<_> = self.other_author.iter().map(|(key, email)| (*key, email.as_str())).collect();
        if self.own_email && self.email != p.git_user_email {
            all.push(("user.email", &self.email));
        }
        all.sort_by_key(|(key, _)| ["author.email", "user.email", "committer.email"].iter().position(|k| k == key));
        all
    }
}

type Repo = (PathBuf, Result<Used, String>);

fn look_at(h: &Hanko, p: &Profile, repo: &Path) -> Result<Used, String> {
    // git would wait forever for a pipe that an unpacked archive put there.
    if own_git_dir(repo).and_then(|g| std::fs::metadata(g.join("config")).ok()).is_some_and(|m| !m.is_file()) {
        return Err("The settings of the repo (.git/config) are not a normal file".into());
    }
    let out = h.git_run(repo, &["config", "--show-scope", "--show-origin", "-z", "--get-regexp", r"^((user|author|committer)\.(name|email)|core\.sshcommand)$"])?;
    // 1: not set.
    if !out.success() && out.code != Some(1) {
        return Err(format!("Git cannot read the repo: {}", proc::short(&out.combined(), MAX_QUOTE)));
    }
    let mut used = Used { email: String::new(), own_email: false, other_author: vec![], author_elsewhere: vec![], other_name: vec![], other_key: None };
    let mut names = [("user.name", None), ("author.name", None), ("committer.name", None)];
    let (mut author, mut committer) = (None, None);
    let mut parts = out.stdout.split('\0');
    // The last one wins.
    while let (Some(scope), Some(origin), Some(entry)) = (parts.next(), parts.next(), parts.next()) {
        let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
        let own = matches!(scope, "local" | "worktree");
        if let Some((_, name)) = names.iter_mut().find(|(k, _)| *k == key) {
            *name = Some((value.trim().to_string(), own));
        } else if key == "user.email" {
            (used.email, used.own_email) = (value.trim().to_string(), own);
        } else if key == "author.email" {
            author = Some((own, value.trim().to_string(), origin));
        } else if key == "committer.email" {
            committer = Some((own, value.trim().to_string(), origin));
        } else {
            used.other_key = other_key(h, p, value, own).map(|k| (k, own));
        }
    }
    for (key, set) in names {
        // git takes an empty author or committer as not set.
        if let Some((name, own)) = set.filter(|(n, _)| *n != p.git_user_name && (key == "user.name" || !n.is_empty())) {
            used.other_name.push((key, name, own));
        }
    }
    for (key, set) in [("author.email", author), ("committer.email", committer)] {
        match set {
            // git takes an empty one as not set.
            Some((_, email, _)) if email.is_empty() || email == p.git_user_email => {}
            Some((true, email, _)) => used.other_author.push((key, email)),
            Some((false, email, origin)) => used.author_elsewhere.push((key, email, origin.strip_prefix("file:").unwrap_or_default().to_string())),
            None => {}
        }
    }
    // `git config` answers as if there were no repo when git refuses it.
    if used.email != p.git_user_email && !used.own_email {
        let out = h.git_run(repo, &["rev-parse", "--git-dir"])?;
        // Homebrew's git translates its messages, but not this name.
        if out.combined().contains("safe.directory") {
            let trust = match repo.to_str().and_then(paths::command_arg) {
                // Git reads `/*` at the end as all repos in the folder around it.
                _ if repo.file_name().is_some_and(|n| n == "*") => "Rename its folder first: Git would take the name “*” for all repos next to it".into(),
                Some(path) => format!("If you trust it: git config --global --add safe.directory {path}"),
                None => "If you trust it, open the repo in the terminal and run: git config --global --add safe.directory \"$(pwd -P)\"".into(),
            };
            return Err(format!("Git refuses the repo, because it belongs to another user\n{trust}"));
        }
        if !out.success() {
            return Err(format!("Git cannot read the repo: {}", proc::short(&out.combined(), MAX_QUOTE)));
        }
    }
    Ok(used)
}

/// The key a `core.sshCommand` names, if it is not the folder's. In a command that the repo itself sets
/// (`by_repo`), nothing else may differ either: it can name another program, a proxy or a second key.
fn other_key(h: &Hanko, p: &Profile, command: &str, by_repo: bool) -> Option<String> {
    let Some(own) = p.ssh_key_path.as_deref() else {
        let named = native::ssh_key_from_command(command).map_or("another SSH command".into(), |k| format!("SSH key {}", proc::short(&k, MAX_QUOTE)));
        return (by_repo && !command.trim().is_empty()).then_some(named);
    };
    let real = |k: &str| {
        let k = ["$HOME/", "${HOME}/"].iter().find_map(|v| k.strip_prefix(v)).map_or(k.to_string(), |rest| format!("~/{rest}"));
        paths::expand_tilde_with(&k, &h.home).ok().map(|k| k.canonicalize().unwrap_or(k))
    };
    match native::ssh_key_from_command(command) {
        Some(k) if real(&k).is_some() && real(&k) == real(own) => (by_repo && !only_names_the_key(h, p, command)).then(|| "another SSH command".into()),
        Some(k) => Some(format!("SSH key {}", proc::short(&k, MAX_QUOTE))),
        None => Some("another SSH command".into()),
    }
}

/// The command is plain ssh with one key, and at most the options that the folder uses, too.
fn only_names_the_key(h: &Hanko, p: &Profile, command: &str) -> bool {
    let (mut keys, mut rest) = (0, vec![]);
    let mut words = command.split_ascii_whitespace();
    while let Some(w) = words.next() {
        match w {
            "-i" => {
                keys += 1;
                words.next();
            }
            w if w.starts_with("-i") => keys += 1,
            w => rest.push(w),
        }
    }
    // Without it, ssh also offers the keys of the agent, and git may work as another account.
    let own = own_ssh_options(h, p);
    let only_this_key = |options: &str| options.to_ascii_lowercase().replace("-oidentitiesonly", "-o identitiesonly").contains("-o identitiesonly=yes");
    if (p.config_file.is_none() || only_this_key(&own.join(" "))) && !only_this_key(command) {
        return false;
    }
    let others = |options: Vec<String>| options.join(" ").replace("-o IdentitiesOnly=yes", "").split_whitespace().map(str::to_string).collect::<Vec<_>>();
    keys == 1 && native::ssh_options(&rest.join(" "), &h.home).is_some_and(|o| {
        let o = others(o);
        o.is_empty() || o == others(own.clone())
    })
}

/// How a repo that sets `settings` itself gets that of the folder.
fn unset(what: &str, settings: &[&str]) -> String {
    let commands: Vec<_> = settings.iter().map(|s| format!("git config --unset-all {s}")).collect();
    format!("To use the folder’s {what}, run this in the repo: {}", commands.join(" && "))
}

/// `author.email to a@x and user.email to b@x`, and how to get rid of them.
fn sets(own: &[(&str, &str)]) -> (String, String) {
    let each: Vec<_> = own.iter().map(|(key, email)| format!("{key} to {}", if email.is_empty() { "nothing".into() } else { proc::short(email, MAX_QUOTE) })).collect();
    (each.join(" and "), unset("email", &own.iter().map(|(key, _)| *key).collect::<Vec<_>>()))
}

/// `author.email` or `committer.email` from outside the repo, which git prefers to the folder's email.
fn elsewhere(h: &Hanko, p: &Profile, set: &[(&'static str, String, String)]) -> String {
    let mut lines = vec![];
    for (key, email, file) in set {
        let role = if *key == "author.email" { "author" } else { "committer" };
        let file = proc::one_line(&paths::contract_tilde_with(file, &h.home));
        let place = if file.is_empty() { "outside the repo".into() } else { format!("in {file}") };
        lines.push(format!("Git uses {} as the {role} instead of {}, because {key} is set {place}", proc::short(email, MAX_QUOTE), proc::short(&p.git_user_email, MAX_QUOTE)));
        if !file.is_empty() {
            lines.push(format!("To use the folder’s email: git config --file {} --unset-all {key}", paths::shell_arg(&file)));
        }
    }
    lines.join("\n")
}

/// The name of a repo may come from an unpacked archive and hold anything.
fn display(h: &Hanko, repo: &Path) -> String {
    let home = h.normalize_dir(&h.home).unwrap_or_else(|| h.home.clone());
    proc::short(&paths::contract_tilde_with(&repo.to_string_lossy(), &home), MAX_PATH)
}

/// A worktree in which git uses the same as in its main repo, or in another worktree of it, is not listed again: they share their settings.
fn look_at_all(h: &Hanko, p: &Profile, repos: Vec<PathBuf>) -> Vec<Repo> {
    let start = Instant::now();
    let used = proc::for_each(&repos, |r| if start.elapsed() < LOOK_TIMEOUT { look_at(h, p, r) } else { Err("Git took too long for the other repos".into()) });
    let mut all: Vec<(Option<PathBuf>, Repo)> = vec![];
    for (repo, used) in repos.into_iter().zip(used) {
        let common = common_git_dir(&repo);
        if common.is_none() || !all.iter().any(|(c, (_, u))| *c == common && *u == used) {
            all.push((common, (repo, used)));
        }
    }
    all.into_iter().map(|(_, repo)| repo).collect()
}

/// Variables of this terminal that git uses instead of the given settings, e.g. from direnv. Only
/// their names: a command can hold anything.
pub fn overriding_variables(name: Option<&str>, email: Option<&str>, ssh_key: Option<&str>) -> Vec<&'static str> {
    let differs = |var: &str, value: Option<&str>| std::env::var_os(var).is_some_and(|v| !v.is_empty() && value.is_none_or(|x| v != x));
    let mut found: Vec<_> = [("GIT_AUTHOR_EMAIL", email), ("GIT_COMMITTER_EMAIL", email), ("GIT_AUTHOR_NAME", name), ("GIT_COMMITTER_NAME", name)]
        .into_iter()
        .filter(|(var, value)| differs(var, *value))
        .map(|(var, _)| var)
        .collect();
    if ssh_key.is_some() && differs("GIT_SSH_COMMAND", None) {
        found.push("GIT_SSH_COMMAND");
    }
    found
}

/// A rule the user wrote below hanko's part of `~/.gitconfig`: the last one wins, also one that goes
/// by the server or the branch.
fn own_rule(h: &Hanko, repo: &Path) -> Option<String> {
    // Not `author.email`, which can come from elsewhere.
    h.identity_by(repo, &["user.email"]).ok().filter(|i| i.source == "handmade")?.folder.map(|f| proc::short(&f, MAX_QUOTE))
}

/// Why nothing can be said about the repos in one of the folders: it is gone, or closed for hanko.
fn no_look_into(h: &Hanko, p: &Profile, folder: &str) -> Option<String> {
    let dir = h.normalize_dir(Path::new(folder));
    if dir.as_ref().is_some_and(|d| std::fs::read_dir(d).is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied)) {
        return Some(format!("hanko cannot look into {folder}\nIf macOS asked for access and you said no: allow it for your terminal, or for hanko, under System Settings → Privacy & Security → Files and Folders."));
    }
    if dir.is_some_and(|d| d.is_dir()) {
        return None;
    }
    Some(if folder == p.directory {
        format!("The folder {folder} does not exist\nIf you moved it: hanko edit {} --dir PATH", p.name)
    } else {
        format!("The linked folder {folder} does not exist\nTo take it out: hanko unlink {}\nIf you moved it, then link the new one: hanko link {} PATH", paths::shell_arg(folder), p.name)
    })
}

/// The folders that are gone come first: the repos of the others say nothing about them.
fn check_email(h: &Hanko, p: &Profile, repo: Option<&Repo>, foreign: bool, broken: bool, active: bool) -> Check {
    let mut check = check_email_in(h, p, repo, foreign, broken, active);
    let mut lines: Vec<String> = p.directories().filter_map(|d| no_look_into(h, p, d)).collect();
    if !lines.is_empty() {
        if repo.is_some() || check.level == Level::Fail || no_look_into(h, p, &p.directory).is_none() {
            lines.push(format!("In the folders that are there: {}", check.message));
        }
        check.level = check.level.max(Level::Warn);
        check.message = lines.join("\n");
    }
    check
}

fn check_email_in(h: &Hanko, p: &Profile, repo: Option<&Repo>, foreign: bool, broken: bool, active: bool) -> Check {
    let check = |level, message| Check { id: "email", label: "Git email".into(), level, message };
    if let Some(now) = h.spelled_now(p) {
        return check(
            Level::Fail,
            format!("The folder is spelled {now} on the disk. Git tells upper and lower case apart and does not apply its identity\nTo change that: hanko edit {} --dir {}", p.name, paths::shell_arg(&now)),
        );
    }
    if let Some(real) = h.behind_link(p) {
        return check(
            Level::Fail,
            format!("{} is a link to {}. Git goes by the real folder, so editors and other apps do not get the identity\nTo change that: hanko edit {} --dir {}", p.directory, proc::one_line(&real), p.name, paths::shell_arg(&real)),
        );
    }
    let Some((repo, used)) = repo else {
        let why = if broken {
            "No repo here that Git can read, only a .git that leads nowhere"
        } else if foreign {
            "Only worktrees here whose main repo belongs to another folder. Git uses the identity of that folder"
        } else {
            "No Git repo found in the folder"
        };
        return check(Level::Warn, why.into());
    };
    let variables = overriding_variables(Some(&p.git_user_name), Some(&p.git_user_email), p.ssh_key_path.as_deref());
    match used {
        Ok(u) if u.email == p.git_user_email && !variables.is_empty() => check(
            Level::Fail,
            format!("The folder is set up, but this terminal sets {}, and Git uses that instead\nTo use the folder’s identity: unset {}\nIf it comes back, look in your shell files or in .envrc.", variables.join(", "), variables.join(" ")),
        ),
        Ok(u) if !u.other_author.is_empty() && (u.own_email || u.email == p.git_user_email) => {
            let (what, undo) = sets(&u.replaced(p));
            check(Level::Fail, format!("The repo sets {what}, and Git uses that instead of {}\n{undo}", proc::short(&p.git_user_email, MAX_QUOTE)))
        }
        Ok(u) if u.email == p.git_user_email && !u.author_elsewhere.is_empty() => check(Level::Fail, elsewhere(h, p, &u.author_elsewhere)),
        // The same email can come from elsewhere, but not the name and the key.
        Ok(u) if u.email == p.git_user_email && !active => check(
            Level::Fail,
            format!("{} is right, but the folder is not active, so Git may use another name or SSH key\nTo activate it: hanko activate {}", u.email, p.name),
        ),
        Ok(u) if u.email == p.git_user_email => check(Level::Ok, format!("{} ✓", proc::short(&u.email, MAX_QUOTE))),
        Ok(Used { own_email: false, .. }) if let Some(why) = h.config_unread() => check(Level::Fail, why),
        Ok(u) if u.email.is_empty() => check(Level::Fail, "user.email is not set".into()),
        // The repo may set it itself, so it can hold anything, terminal escapes included.
        Ok(u) => {
            let what = format!("Git returns {}, expected {}.", proc::short(&u.email, MAX_QUOTE), proc::short(&p.git_user_email, MAX_QUOTE));
            let why = if u.own_email {
                format!("The repo sets it itself\n{}", unset("email", &["user.email"]))
            } else if let Some(rule) = active.then(|| own_rule(h, repo)).flatten() {
                format!("Your own rule for {rule} sets it: it stands below hanko’s part of ~/.gitconfig, and the last one wins\nTo use the folder’s email, move your rule above the line “{}”.", crate::gitconfig::BEGIN)
            } else {
                format!("Is the folder active?\nTo activate it again: hanko activate {}", p.name)
            };
            let also = if u.other_author.is_empty() {
                String::new()
            } else {
                let (what, undo) = sets(&u.replaced(p));
                format!("\nThe repo also sets {what}\n{undo}")
            };
            check(Level::Fail, format!("{what} {why}{also}"))
        }
        Err(e) => check(Level::Fail, e.clone()),
    }
}

/// Most repos named in the report. The number covers all.
const MAX_LISTED: usize = 10;

/// Repos where git uses another email or SSH key, mostly because they set it themselves. That can be on
/// purpose, so it is a warning. The first one's email has a check of its own.
fn check_repos(h: &Hanko, p: &Profile, repos: &[Repo], foreign: &[PathBuf], broken: &[PathBuf]) -> Check {
    let check = |level, message| Check { id: "repos", label: "Other repos".into(), level, message };
    let mut lines = vec![];
    let (mut own_emails, mut own_names, mut own_key) = (vec![], vec![], false);
    for (n, (repo, used)) in repos.iter().enumerate() {
        // Asks git again, so only for those that are shown.
        let from = |own: bool| match own {
            true => "set in the repo itself".to_string(),
            false if lines.len() < MAX_LISTED => own_rule(h, repo).map_or("from another Git setting".into(), |r| format!("from your own rule for {r}")),
            false => String::new(),
        };
        let mut why = vec![];
        match used {
            Err(e) if n > 0 => why.push(format!("could not be checked: {}", proc::short(e.lines().next().unwrap_or(""), MAX_QUOTE))),
            Err(_) => {}
            Ok(u) => {
                if n > 0 && u.email.is_empty() {
                    why.push("user.email is not set".into());
                } else if n > 0 && u.email != p.git_user_email {
                    why.push(format!("{}, {}", proc::short(&u.email, MAX_QUOTE), from(u.own_email)));
                }
                for (setting, email) in u.replaced(p).into_iter().filter(|_| n > 0) {
                    if setting != "user.email" {
                        why.push(format!("{} as {setting}, set in the repo itself", proc::short(email, MAX_QUOTE)));
                    }
                    if !own_emails.contains(&setting) {
                        own_emails.push(setting);
                    }
                }
                // From `~/.gitconfig` it is the same everywhere, and the check of the email says so.
                let same = |x: &(&str, String, String)| matches!(&repos[0].1, Ok(first) if first.author_elsewhere.contains(x));
                for (setting, email, _) in u.author_elsewhere.iter().filter(|x| !same(x)) {
                    why.push(format!("{} as {setting}, from another Git setting", proc::short(email, MAX_QUOTE)));
                }
                for (setting, name, own) in &u.other_name {
                    // From `~/.gitconfig`, `author.name` is the same everywhere.
                    if !own && *setting != "user.name" && n > 0 {
                        continue;
                    }
                    let shown = if name.is_empty() { "nothing".into() } else { proc::short(name, MAX_QUOTE) };
                    why.push(format!("“{shown}” as {setting}, {}", if *own { "set in the repo itself" } else { "from another Git setting" }));
                    if *own && !own_names.contains(setting) {
                        own_names.push(*setting);
                    }
                }
                if let Some((key, own)) = &u.other_key {
                    own_key |= own;
                    why.push(format!("{key}, {}", if *own { "set in the repo itself" } else { "from another Git setting" }));
                }
            }
        }
        if !why.is_empty() {
            lines.push(format!("{}: {}", display(h, repo), why.join("; ")));
        }
    }
    let differ = lines.len();
    // Not among those that use the folder's identity, so the report must not look as if they were.
    let list = |repos: &[PathBuf], what: &str| {
        let shown: Vec<String> = repos.iter().take(MAX_LISTED).map(|r| display(h, r)).collect();
        let more = repos.len().saturating_sub(MAX_LISTED);
        (!repos.is_empty()).then(|| format!("{what}: {}{}", shown.join(", "), if more > 0 { format!(" … and {more} more") } else { String::new() }))
    };
    let extra: Vec<String> = [
        list(foreign, "Worktrees of repos in another folder, whose identity Git uses there"),
        list(broken, "Not checked, because .git leads nowhere"),
    ]
    .into_iter()
    .flatten()
    .collect();
    if differ == 0 && !extra.is_empty() {
        return check(Level::Warn, extra.join("\n"));
    }
    if differ == 0 {
        return match repos.len() {
            0 | 1 => check(Level::Skip, "No other repos found in the folder".into()),
            2 => check(Level::Ok, "1 more repo uses the same".into()),
            n => check(Level::Ok, format!("{} more repos use the same", n - 1)),
        };
    }
    if differ > MAX_LISTED {
        lines.truncate(MAX_LISTED);
        lines.push(format!("… and {} more", differ - MAX_LISTED));
    }
    lines.insert(0, format!("Another name, email or SSH key in {differ} of {} repos", repos.len()));
    lines.extend(own_emails.iter().map(|setting| unset("email", &[*setting])));
    lines.extend(own_names.iter().map(|setting| unset("name", &[*setting])));
    lines.extend(own_key.then(|| unset("key", &["core.sshCommand"])));
    lines.extend(extra);
    check(Level::Warn, lines.join("\n"))
}

/// What to say when a folder becomes active: repos in it that set another email themselves keep it.
/// Or that a rule of the user replaces the whole folder.
pub(crate) fn own_emails(h: &Hanko, p: &Profile) -> Option<String> {
    if let Some(by) = h.replaced_by(p) {
        return Some(format!("Your own rule for {by} replaces this: it stands below hanko’s part of ~/.gitconfig, and the last one wins\nTo use the folder’s identity, move your rule above the line “{}”.", crate::gitconfig::BEGIN));
    }
    // Most repos set none, and a look at their file is quicker than starting git in each.
    let may_set = |r: &PathBuf| {
        // Then the settings are in another place, and only git knows which.
        if own_git_dir(r).is_some_and(|g| std::fs::symlink_metadata(g.join("commondir")).is_ok()) {
            return true;
        }
        let config = common_git_dir(r).and_then(|g| crate::fsutil::read_untrusted(&g.join("config"))).map(|c| c.to_ascii_lowercase());
        config.is_none_or(|c| ["email", "include", "worktreeconfig"].iter().any(|k| c.contains(k)))
    };
    let repos = look_at_all(h, p, repos_of(h, p).ok()?.own.into_iter().filter(may_set).collect());
    let own: Vec<(&Path, Vec<(&str, &str)>)> = repos.iter().filter_map(|(r, u)| Some((r.as_path(), u.as_ref().ok()?.replaced(p)))).filter(|(_, own)| !own.is_empty()).collect();
    let unread: Vec<&Repo> = repos.iter().filter(|(_, u)| u.is_err()).collect();
    let not_checked = unread.first().map(|(r, _)| match unread.len() {
        1 => format!("One repo could not be checked: {}\nTo see why: hanko check {}", display(h, r), p.name),
        n => format!("{n} repos could not be checked, such as {}\nTo see why: hanko check {}", display(h, r), p.name),
    });
    let Some((repo, settings)) = own.first() else { return not_checked };
    let (_, email) = settings.first()?;
    let first = format!("{} ({})", display(h, repo), proc::short(email, MAX_QUOTE));
    let said = match own.len() {
        1 => format!("One repo sets another email itself and keeps it: {first}\n{}", sets(settings).1),
        n => format!("{n} repos set another email themselves and keep it, such as {first}\nTo see them all: hanko check {}", p.name),
    };
    Some(not_checked.map_or(said.clone(), |n| format!("{said}\n{n}")))
}

/// `git remote -v` of each repo. From git, so that rules like `url.<base>.insteadOf` count. Empty if git
/// cannot read the repo.
fn remotes_of(h: &Hanko, repos: &[Repo]) -> Vec<String> {
    let start = Instant::now();
    proc::for_each(repos, |(r, used)| {
        let ask = used.is_ok() && start.elapsed() < LOOK_TIMEOUT;
        ask.then(|| h.git_run(r, &["remote", "-v"]).ok()).flatten().map(|o| o.stdout).unwrap_or_default()
    })
}

/// Name and address of the remotes a repo pushes to, from `git remote -v`.
fn pushes(remotes: &str) -> impl Iterator<Item = (&str, &str)> {
    remotes.lines().filter_map(|l| l.strip_suffix(" (push)")?.split_once('\t'))
}

/// The server a repo pushes to over SSH, whichever it is: that of `origin` before other remotes.
fn ssh_server(remotes: &str) -> Option<String> {
    let is_ssh = |url: &str| url.split_once("://").map_or(!url.contains("::"), |(scheme, _)| matches!(scheme, "ssh" | "git+ssh" | "ssh+git"));
    let all = pushes(remotes).filter(|(_, url)| is_ssh(url)).filter_map(|(name, url)| Some((name != "origin", url_host(url)?)));
    all.min_by_key(|(other, _)| *other).map(|(_, server)| server)
}

/// Where the folder's server answers SSH: some use another port or a name like `ssh.example.com`.
#[derive(Debug, Clone, PartialEq)]
struct SshAddress {
    host: String,
    /// `None`: the usual one.
    port: Option<u16>,
}

impl SshAddress {
    /// From `ssh://git@host:port/path`, `[git@host:port]:path` or `git@host:path`, if it is a server of
    /// the folder.
    fn in_url(url: &str, p: &Profile) -> Option<Self> {
        let host = url_host(url).filter(|h| is_server_of(p, h) && crate::profiles::is_valid_host(h))?;
        let server = match (url.strip_prefix("ssh://"), url.strip_prefix('[')) {
            (Some(rest), _) => rest.split('/').next()?,
            (_, Some(rest)) => rest.split(']').next()?,
            _ => return (!url.contains("://")).then_some(Self { host, port: None }),
        };
        let port = server.rsplit('@').next()?.split_once(':').map(|(_, port)| port.parse()).transpose().ok()?;
        (port != Some(0)).then_some(Self { host, port: port.filter(|p| *p != 22) })
    }

    /// The one that most of the folder's repos use, otherwise the plain server. One old repo must not
    /// decide for all. `remotes`: see [`remotes_of`].
    fn of(p: &Profile, remotes: &[String]) -> Option<Self> {
        let host = p.forge_host.clone()?;
        let found = remotes.iter().filter_map(|r| Self::in_remotes(r, p)).collect();
        Some(Self::most_common(found, &host).unwrap_or(Self { host, port: None }))
    }

    /// The address a repo pushes to, from `git remote -v`: that of `origin` before other remotes.
    fn in_remotes(remotes: &str, p: &Profile) -> Option<Self> {
        let all = pushes(remotes).filter_map(|(name, url)| Some((name != "origin", Self::in_url(url, p)?)));
        all.min_by_key(|(other, _)| *other).map(|(_, address)| address)
    }

    /// If there are as many of each, the usual port and then the plain server.
    fn most_common(found: Vec<Self>, host: &str) -> Option<Self> {
        let count = |a: &Self| found.iter().filter(|b| *b == a).count();
        found.iter().max_by_key(|a| (count(a), a.port.is_none(), a.host == host, a.port)).cloned()
    }

    /// The arguments for ssh, with `own` options of the folder. ssh takes the first of two values.
    fn args(&self, own: &[String]) -> Vec<String> {
        let port = self.port.map(|p| ["-p".to_string(), p.to_string()]);
        port.into_iter().flatten().chain(["-T".into()]).chain(own.iter().cloned()).chain([format!("git@{}", self.host)]).collect()
    }

    /// The same for a command to copy. The options may name files.
    fn shown_args(&self, own: &[String]) -> String {
        self.args(own).iter().map(|a| if paths::command_arg(a).is_some() { a } else { "PATH" }).collect::<Vec<_>>().join(" ")
    }
}

/// Runs ssh so that it never asks: `BatchMode` does not reach the ssh that it starts for a jump host,
/// but these variables do. On the way there, the user's own settings count, as for git.
fn run_ssh(args: &[String], timeout: Duration) -> Result<proc::Output, String> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let env = [("SSH_ASKPASS", Some("/usr/bin/false".into())), ("SSH_ASKPASS_REQUIRE", Some("force".into()))];
    proc::run_env(&paths::resolve_bin("ssh")?, &args, None, timeout, &env)
}

/// Published host keys of the public forges
/// (docs.github.com "GitHub's SSH key fingerprints", docs.gitlab.com
/// "SSH host keys fingerprints"), so the check never trusts a first contact.
/// Both use the same key for SSH over the HTTPS port.
pub const PINNED_HOST_KEYS: &str = "\
github.com,[ssh.github.com]:443 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl
gitlab.com,[altssh.gitlab.com]:443 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAfuCHKVTjquxvt6CM6tdG4SLp1Btn/nOeHHE5UOzRdf
";

/// `UserKnownHostsFile` for the check: hanko's pinned keys (written to
/// `pinned`) plus the user's own files. ssh only connects to hosts already
/// known there (`StrictHostKeyChecking=yes`) and never adds new ones.
fn known_hosts_option(pinned: Option<&Path>) -> String {
    let own = "~/.ssh/known_hosts ~/.ssh/known_hosts2";
    // Written only when missing or changed: parallel checks then just read the same file.
    let current = |p: &Path| std::fs::read(p).is_ok_and(|b| b == PINNED_HOST_KEYS.as_bytes());
    let pinned = pinned
        .filter(|p| !p.to_string_lossy().contains('"'))
        .filter(|p| current(p) || crate::fsutil::write_atomic(p, PINNED_HOST_KEYS.as_bytes()).is_ok() || current(p));
    match pinned {
        Some(p) => format!("UserKnownHostsFile=\"{}\" {own}", p.display()),
        None => format!("UserKnownHostsFile={own}"),
    }
}

/// hanko knows the server's key. For a name without a port, ssh takes it for every port.
fn is_pinned(host: &str, port: u16) -> bool {
    let with_port = format!("[{host}]:{port}");
    PINNED_HOST_KEYS.lines().filter_map(|l| l.split(' ').next()).flat_map(|names| names.split(',')).any(|n| n == host || n == with_port)
}

/// ssh refused the server's host key: unknown, or different from the known one. `command` shows it.
fn host_key_message(address: &SshAddress, port: u16, command: &str, text: &str) -> Option<String> {
    if !text.contains("Host key verification failed") {
        return None;
    }
    let host = &address.host;
    Some(if text.contains("IDENTIFICATION HAS CHANGED") {
        format!(
            "The host key of {host} does not match the saved one\nThis can be an attack, or the server has moved. Please ask the admin of {host} before you change ~/.ssh/known_hosts."
        )
    } else if is_pinned(host, port) {
        // Never a normal first contact.
        format!(
            "The host key of {host} is not the published one\nThis can be an attack in your network. Do not confirm with “yes”. Check again in another network, and compare with the fingerprints in the documentation of {host}."
        )
    } else {
        format!(
            "The host key of {host} is not known yet\nhanko trusts no server on first contact. Run `{command}` in the terminal once, compare the fingerprint with the one from your admin and confirm with “yes”."
        )
    })
}

/// What a failed connection means and what to do, for the usual reasons.
fn ssh_failure(p: &Profile, host: &str, key: &str, accepted: &[(String, String)], text: &str) -> Option<String> {
    let says = |any: &[&str]| any.iter().any(|t| text.contains(t));
    // The server knows the key, but ssh could not use it.
    let known = || ssh::fingerprint(key).is_some_and(|own| accepted.iter().any(|(_, print)| *print == own));
    if ssh::is_public(key) && says(&["Permission denied"]) && known() {
        return Some(format!("ssh does not get the private key for {key}\nOpen the app that keeps it, such as 1Password, and turn on its SSH agent. If the private key is a file, set that one with `hanko edit {} --ssh-key PATH`.", p.name));
    }
    // ssh then goes on without the key, so the server refuses it as well.
    if !ssh::is_public(key) && says(&["UNPROTECTED PRIVATE KEY FILE", "bad permissions"]) {
        return Some(format!("Others can read the SSH key {key}, so ssh does not use it\nTo change that: chmod 600 {key}"));
    }
    if says(&["Permission denied"]) && known() {
        return Some(format!("ssh cannot unlock the SSH key {key}\nTo let it: ssh-add --apple-use-keychain {key}"));
    }
    if says(&["Permission denied"]) {
        let passphrase = if ssh::has_passphrase(key) { format!("\nIt has a passphrase. If ssh does not know it yet: ssh-add --apple-use-keychain {key}") } else { String::new() };
        return Some(format!("{host} does not accept the SSH key {key}\nIf it is not there yet, copy it with `hanko key {} --copy` and add it under Settings → SSH Keys.{passphrase}", p.name));
    }
    says(&["Could not resolve hostname", "timed out", "Connection refused", "Network is unreachable", "No route to host"]).then(|| format!("{host} cannot be reached with SSH"))
}

/// What `ssh -v` tells: the keys the server accepted, as path and fingerprint, and the text without
/// the lines that only `-v` adds. ssh goes on after a key it cannot unlock, so the last one counts.
fn split_verbose(text: &str) -> (Vec<(String, String)>, String) {
    let extra = ["debug1: ", "OpenSSH_", "Authenticated to ", "Transferred: ", "Bytes per second: "];
    let accepted = text.lines().filter_map(|l| {
        let (key, rest) = l.strip_prefix("debug1: Server accepts key: ")?.rsplit_once(" SHA256:")?;
        let path = key.rsplit_once(' ').map_or(key, |(path, _kind)| path);
        Some((path.to_string(), format!("SHA256:{}", rest.split_whitespace().next()?)))
    });
    let said: Vec<&str> = text.lines().filter(|l| !extra.iter().any(|e| l.starts_with(e))).collect();
    (accepted.collect(), said.join("\n").trim().to_string())
}

/// The server let ssh in, but with another key than the folder's, for example one that
/// `~/.ssh/config` names for all servers. Git then works as that account.
fn let_in_by_another(p: &Profile, host: &str, key: &str, accepted: &[(String, String)], out: &str) -> Option<String> {
    let (used, print) = accepted.last()?;
    if paths::expand_tilde(key).is_ok_and(|k| k.to_string_lossy() == used.as_str()) {
        return None;
    }
    // The same key under another name is fine. Without its fingerprint nothing is certain.
    let own = ssh::fingerprint(key).filter(|own| own != print)?;
    let used = proc::short(&paths::home_dir().map_or_else(|_| used.clone(), |h| paths::contract_tilde_with(used, &h)), MAX_QUOTE);
    // ssh first tries the keys that its agent has, and stops at the first one that works.
    // It names a key without a `.pub` file only as tried.
    let own_path = paths::expand_tilde(key).ok()?;
    let tried = out.lines().filter_map(|l| l.strip_prefix("debug1: Trying private key: ")).any(|k| own_path == Path::new(k.trim_end()));
    let mut offered = out.lines().filter(|l| l.starts_with("debug1: Offering public key: ")).peekable();
    if !tried && offered.peek().is_some() && !offered.any(|l| l.split_whitespace().any(|w| w == own)) {
        return Some(format!("ssh got into {host} with {used} before it tried the folder’s SSH key {key}, so Git works with that account\nYour SSH settings name that key for {host} too. In ~/.ssh/config, limit its line IdentityFile to the servers that need it, then check again."));
    }
    let what = ssh_failure(p, host, key, accepted, &format!("{out}\nPermission denied"))?;
    let (first, rest) = what.split_once('\n').unwrap_or((&what, ""));
    Some(format!("{first}. It used {used} instead, so Git works with that account\n{rest}"))
}

/// ssh went through a jump host. Its own line: a server can write the same words, which ssh then
/// repeats in the middle of another one.
fn through_jump_host(out: &str) -> bool {
    out.lines().any(|l| l.starts_with("debug1: Executing proxy "))
}

/// Options that an adopted identity file gives ssh, for example for a jump host. Without them the
/// check would take another way than git.
fn own_ssh_options(h: &Hanko, p: &Profile) -> Vec<String> {
    let file = p.config_file.as_ref().and_then(|_| h.git().identity_file(p).ok());
    let values = file.and_then(|f| native::read_file_values(&f).ok());
    values.and_then(|v| native::identity_of(&v).ssh_command).and_then(|c| native::ssh_options(&c, &h.home)).unwrap_or_default()
}

fn check_ssh(p: &Profile, address: Option<&SshAddress>, own: &[String], pinned: Option<&Path>) -> Check {
    let label = "SSH connection".to_string();
    let Some(key) = &p.ssh_key_path else {
        return Check { id: "ssh", label, level: Level::Skip, message: "No SSH key set".into() };
    };
    // ssh only warns about it and goes on without a key.
    if ssh::key_exists(key).is_ok_and(|there| !there) {
        return Check { id: "ssh", label, level: Level::Fail, message: match ssh::only_public(key) {
            Some(public) => format!("The SSH key {key} does not exist, only {public}\nIf an app such as 1Password keeps the private key: hanko edit {} --ssh-key {public}", p.name),
            None => format!("The SSH key {key} does not exist"),
        } };
    }
    let (Some(forge), Some(address)) = (p.forge, address) else {
        return Check { id: "ssh", label, level: Level::Skip, message: format!("The key was not tested, because no server is set\nTo test it, set one and sign in: hanko edit {} --gitlab HOST, or --github", p.name) };
    };
    let host = &address.port.map_or(address.host.clone(), |port| format!("{}:{port}", address.host));
    let command = format!("ssh {}", address.shown_args(own));
    let connect = || {
        let key = paths::expand_tilde(key)?.to_string_lossy().into_owned();
        let known = known_hosts_option(pinned);
        // Tells which key the server accepts.
        let mut args = vec!["-v".to_string(), "-i".into(), key];
        // An open connection could be one with another key.
        for o in ["IdentitiesOnly=yes", "ControlPath=none", "ConnectTimeout=8", "BatchMode=yes", "StrictHostKeyChecking=yes", "UpdateHostKeys=no", &known] {
            args.extend(["-o".to_string(), o.to_string()]);
        }
        // ssh takes the first of two values, but these win wherever they are.
        let mut own_options = vec![];
        let mut words = own.iter();
        while let Some(o) = words.next() {
            match o.as_str() {
                "-q" => {}
                "-S" => drop(words.next()),
                o if o.starts_with("-S") => {}
                _ => own_options.push(o.clone()),
            }
        }
        args.extend(address.args(&own_options));
        run_ssh(&args, Duration::from_secs(20))
    };
    match connect() {
        Ok(out) => {
            // The server writes most of this. Only single lines of it get into the report.
            let all = out.combined();
            let (accepted, text) = split_verbose(&all);
            // The server can write the words of a welcome, and those of ssh, before anyone is signed in. But if it then lets
            // nobody in, ssh exits with 255.
            let let_in = !out.timed_out && out.code.is_some_and(|c| c != 255);
            let signed_in = let_in && all.lines().any(|l| l.starts_with("Authenticated to ") && l.contains(" using \"publickey\""));
            let welcome = text.lines().filter(|_| signed_in).find(|l| l.contains(forge.ssh_success_marker())).map(str::trim);
            match welcome {
                Some(w) if let Some(m) = let_in_by_another(p, host, key, &accepted, &all) => Check { id: "ssh", label, level: Level::Fail, message: format!("{m}\nssh says: {}", proc::short(w, MAX_QUOTE)) },
                Some(w) => Check { id: "ssh", label, level: Level::Ok, message: proc::short(w, MAX_QUOTE) },
                None if out.timed_out => Check { id: "ssh", label, level: Level::Fail, message: format!("{host} cannot be reached with SSH\nIt did not answer in time.") },
                // ssh says the same for both servers, so the reason could be the wrong one.
                None if through_jump_host(&all) => Check { id: "ssh", label, level: Level::Fail, message: format!(
                    "{host} did not accept the connection, or ssh did not get past the jump host on the way\nTo see which one, run `{command}` in the terminal.{}\nssh says: {}",
                    if text.contains("Host key verification failed") { " If it asks about a host key, that can be an attack: do not confirm with “yes” before you compared the fingerprint." } else { "" },
                    proc::short(&text, MAX_QUOTE)
                ) },
                None if let Some(m) = host_key_message(address, address.port.unwrap_or(22), &command, &text) => Check { id: "ssh", label, level: Level::Fail, message: m },
                None => Check {
                    id: "ssh",
                    label,
                    level: Level::Fail,
                    message: match ssh_failure(p, host, key, &accepted, &text) {
                        _ if text.is_empty() => format!("ssh exited with {:?}", out.code),
                        // For a `.pub` file, ssh first warns about its permissions, which are fine.
                        Some(m) => format!("{m}\nssh says: {}", proc::short(if ssh::is_public(key) { text.lines().last().unwrap_or("") } else { &text }, MAX_QUOTE)),
                        None => format!("ssh says: {}", proc::short(&text, MAX_QUOTE)),
                    },
                },
            }
        }
        Err(e) => Check { id: "ssh", label, level: Level::Fail, message: e },
    }
}

fn check_cli(h: &Hanko, p: &Profile, status: impl FnOnce() -> Result<forge::AuthStatus, String>) -> Check {
    let Some(forge) = p.forge.filter(|_| p.forge_host.is_some()) else {
        return Check { id: "cli", label: "CLI sign-in".into(), level: Level::Skip, message: "No GitLab or GitHub set up".into() };
    };
    let label = format!("{} sign-in", forge.cli());
    let advice = || h.git().helper_advice(p, &cliscope::https_hosts(forge, p.forge_host.as_deref()?));
    match status() {
        // Such as from `gh auth setup-git`, which writes to the end of the file.
        Ok(s) if s.authenticated && h.has_https(p) && let Some(advice) = advice() => Check {
            id: "cli",
            label,
            level: Level::Warn,
            message: format!("Signed in, but Git may use another sign-in over https: a credential.helper stands below hanko’s part of ~/.gitconfig\n{advice}"),
        },
        Ok(s) if s.authenticated => Check {
            id: "cli",
            label,
            level: Level::Ok,
            message: {
                let who = s.user.map_or("Signed in".into(), |u| format!("Signed in as {}", proc::short(&u, 100)));
                h.scopes(p).map_or(who.clone(), |s| format!("{who}\n{}", forge::permissions_note(forge, &s)))
            },
        },
        Ok(s) => Check {
            id: "cli",
            label,
            level: Level::Fail,
            message: {
                let says = s.lines.first().map(|l| format!("\n{}", proc::short(l.trim_start_matches("x "), MAX_QUOTE))).unwrap_or_default();
                if s.unchecked() {
                    format!("Could not check the sign-in to {}{says}", s.host)
                } else if s.refused {
                    format!("{} no longer accepts the sign-in. To sign in again: hanko login {}{says}", s.host, p.name)
                } else {
                    format!("Not signed in to {}. To sign in: hanko login {}", s.host, p.name)
                }
            },
        },
        Err(e) => Check { id: "cli", label, level: Level::Fail, message: e },
    }
}

/// Without a server set up, the key can still be tested where the folder's repos use it: on the server
/// that more than half of those with an SSH address push to. Only the two public servers are tested:
/// any other address may come from an unpacked archive, and ssh would show that server the key.
fn on_public_server<'a>(p: &Profile, remotes: impl Iterator<Item = &'a String>) -> Option<Profile> {
    if p.forge.is_some() || p.ssh_key_path.is_none() {
        return None;
    }
    let servers: Vec<String> = remotes.filter_map(|r| ssh_server(r)).collect();
    [(forge::Forge::Github, "github.com"), (forge::Forge::Gitlab, "gitlab.com")]
        .map(|(forge, host)| Profile { forge: Some(forge), forge_host: Some(host.into()), ..p.clone() })
        .into_iter()
        .find(|q| servers.iter().filter(|s| is_server_of(q, s)).count() * 2 > servers.len())
}

/// `cli_status`: the folder's own glab/gh login. `pinned_hosts`: where the
/// pinned forge host keys are written for ssh (hanko's data folder).
pub(crate) fn run(
    h: &Hanko,
    p: &Profile,
    pinned_hosts: Option<&Path>,
    cli_status: impl FnOnce() -> Result<forge::AuthStatus, String> + Send,
) -> Result<CheckReport, String> {
    let Repos { own: found, foreign, broken } = repos_of(h, p)?;
    let mut repos = look_at_all(h, p, found);
    // A repo with an email of its own says nothing about the folder's rule. It is among the others.
    if let Some(i) = repos.iter().position(|(_, u)| !matches!(u, Ok(u) if u.own_email || !u.other_author.is_empty())) {
        repos[..=i].rotate_right(1);
    }
    let active = h.profiles()?.iter().any(|v| v.applied && v.profile.id == p.id);
    // An inactive folder applies nowhere yet, and without any repo there is nothing to add: the first check says so.
    let any = !(repos.is_empty() && foreign.is_empty() && broken.is_empty());
    let others = (active && any).then(|| check_repos(h, p, &repos, &foreign, &broken));
    let remotes = if p.ssh_key_path.is_some() { remotes_of(h, &repos) } else { vec![] };
    // A repo with another key says nothing about the folder's.
    let public = on_public_server(p, remotes.iter().zip(&repos).filter(|(_, (_, u))| u.as_ref().is_ok_and(|u| u.other_key.is_none())).map(|(r, _)| r));
    let on_server = public.as_ref().unwrap_or(p);
    let address = SshAddress::of(on_server, &remotes);
    let own = own_ssh_options(h, p);
    // Run the slow network checks in parallel.
    let (ssh, cli) = std::thread::scope(|s| {
        let ssh = s.spawn(|| check_ssh(on_server, address.as_ref(), &own, pinned_hosts));
        let cli = s.spawn(|| check_cli(h, p, cli_status));
        (ssh.join().expect("ssh check"), cli.join().expect("cli check"))
    });
    let mut checks = vec![check_email(h, p, repos.first(), !foreign.is_empty(), foreign.is_empty() && !broken.is_empty(), active)];
    checks.extend(others);
    checks.push(ssh);
    checks.push(cli);
    let overall = checks.iter().map(|c| c.level).filter(|l| *l != Level::Skip).max().unwrap_or(Level::Skip);
    Ok(CheckReport {
        overall,
        test_repo: repos.first().map(|(r, _)| proc::short(&r.to_string_lossy(), MAX_PATH)),
        checks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbose_lines_of_ssh_only_name_the_key() {
        let text = "OpenSSH_9.9p2, LibreSSL 3.3.6\ndebug1: Offering public key: /h/work ED25519 SHA256:aa explicit\n\
            debug1: Server accepts key: /h/my key ED25519 SHA256:b+/b explicit agent\nAuthenticated to x ([1.2.3.4]:22) using \"publickey\".\n\
            Welcome to GitLab, @ann!\nTransferred: sent 1, received 2 bytes, in 0.0 seconds\nBytes per second: sent 1.0, received 2.0";
        assert_eq!(split_verbose(text), (vec![("/h/my key".into(), "SHA256:b+/b".into())], "Welcome to GitLab, @ann!".into()));
        assert_eq!(split_verbose("a\nb"), (vec![], "a\nb".into()));
    }

    #[test]
    fn a_server_cannot_pretend_to_be_a_jump_host() {
        assert!(through_jump_host("OpenSSH_9.9p2\ndebug1: Executing proxy command: exec ssh -W x:22 hop"));
        assert!(!through_jump_host("debug1: kex_exchange_identification: banner line 0: debug1: Executing proxy x\nHost key verification failed."));
    }

    #[test]
    fn ssh_addresses_come_from_the_repos() {
        let p: Profile = serde_json::from_value(serde_json::json!({
            "id": "1", "name": "a", "directory": "~/a/", "gitUserName": "N", "gitUserEmail": "a@x", "forge": "gitlab", "forgeHost": "git.x.de"
        }))
        .unwrap();
        let of = |url: &str| SshAddress::in_url(url, &p).map(|a| a.args(&[]).join(" "));
        let is = |args: &str| Some(args.to_string());
        assert_eq!(of("ssh://git@git.x.de:2222/a/b.git"), is("-p 2222 -T git@git.x.de"));
        assert_eq!(of("ssh://git@ssh.git.x.de:22/a"), is("-T git@ssh.git.x.de"));
        assert_eq!(of("git@ssh.git.x.de:a/b"), is("-T git@ssh.git.x.de"));
        assert_eq!(of("[git@ssh.git.x.de:443]:a/b"), is("-p 443 -T git@ssh.git.x.de"));
        // Other servers, other ways, and what is no port.
        for url in ["ssh://git@git.x.de:0/a", "ssh://git@git.x.de:70000/a", "[git@git.x.de:0]:a", "ssh://git@evil.de:2222/a", "ssh://git@evil.git.x.de/a", "https://git.x.de:8443/a", "ssh://git@git.x.de:-oX/a", "/local/repo"] {
            assert_eq!(of(url), None, "{url}");
        }
    }

    #[test]
    fn most_repos_decide_the_ssh_address() {
        let p: Profile = serde_json::from_value(serde_json::json!({
            "id": "1", "name": "a", "directory": "~/a/", "gitUserName": "N", "gitUserEmail": "a@x", "forge": "gitlab", "forgeHost": "git.x.de"
        }))
        .unwrap();
        let of = |remotes: &str| SshAddress::in_remotes(remotes, &p);
        let at = |host: &str, port| SshAddress { host: host.into(), port };
        let backup = "backup\tssh://git@git.x.de:2222/a (fetch)\nbackup\tssh://git@git.x.de:2222/a (push)\n";
        assert_eq!(of(&format!("{backup}origin\tgit@git.x.de:a (push)\n")), Some(at("git.x.de", None)));
        assert_eq!(of(&format!("{backup}origin\thttps://git.x.de/a (push)\n")), Some(at("git.x.de", Some(2222))));

        let (plain, old, alt) = (at("git.x.de", None), at("git.x.de", Some(2222)), at("ssh.git.x.de", None));
        let most = |found: &[&SshAddress]| SshAddress::most_common(found.iter().map(|a| (*a).clone()).collect(), "git.x.de");
        assert_eq!(most(&[&old, &plain, &plain]), Some(plain.clone()));
        assert_eq!(most(&[&old, &plain, &old]), Some(old.clone()));
        for found in [[&old, &plain, &alt], [&alt, &plain, &old], [&plain, &alt, &old]] {
            assert_eq!(most(&found), Some(plain.clone()));
        }
        assert_eq!(most(&[]), None);
    }

    #[test]
    fn explains_host_key_refusals() {
        let at_port = |host: &str, port: u16, text: &str| host_key_message(&SshAddress { host: host.into(), port: Some(port) }, port, "ssh -T x", text);
        let host_key_message = |host: &str, text: &str| at_port(host, 22, text);
        assert!(host_key_message("git.x.de", "Permission denied (publickey).").is_none());
        let unknown = "No ED25519 host key is known for git.x.de and you have requested strict checking.\nHost key verification failed.";
        assert!(host_key_message("git.x.de", unknown).unwrap().contains("not known yet"));
        let pinned = host_key_message("github.com", &unknown.replace("git.x.de", "github.com")).unwrap();
        assert!(pinned.contains("not the published one") && !pinned.contains("ssh -T"), "{pinned}");
        for (host, port, published) in [("github.com", 2222, true), ("gitlab.com", 443, true), ("ssh.github.com", 443, true), ("altssh.gitlab.com", 443, true), ("ssh.github.com", 22, false), ("git.x.de", 443, false)] {
            assert_eq!(at_port(host, port, unknown).unwrap().contains("not the published one"), published, "{host}:{port}");
        }
        let changed = "@@@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @@@\nHost key verification failed.";
        assert!(host_key_message("git.x.de", changed).unwrap().contains("does not match"));
    }

    #[test]
    fn pins_forge_keys_next_to_the_users_own() {
        let tmp = tempfile::tempdir().unwrap();
        let pinned = tmp.path().join("with space/known_hosts");
        let opt = known_hosts_option(Some(&pinned));
        assert_eq!(opt, format!("UserKnownHostsFile=\"{}\" ~/.ssh/known_hosts ~/.ssh/known_hosts2", pinned.display()));
        assert_eq!(std::fs::read_to_string(&pinned).unwrap(), PINNED_HOST_KEYS);
        // A path ssh could not parse is left out instead of breaking the option.
        assert_eq!(known_hosts_option(Some(Path::new("/a\"b/k"))), "UserKnownHostsFile=~/.ssh/known_hosts ~/.ssh/known_hosts2");
    }
}
