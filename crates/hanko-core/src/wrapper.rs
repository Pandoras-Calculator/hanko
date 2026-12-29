//! What runs when someone types `gh` or `glab`: a small script in `bin/` ([`script`]) starts hanko, and
//! hanko starts the real tool with the sign-in of the current folder ([`run`]).
//!
//! The rule is that the token of a folder only goes to the server of that folder, over https:
//! - glab gets the token together with the server ([`forced`]). Whatever its settings or a repo say, it asks no other one.
//!   Only `glab api` takes a whole address, so that is checked.
//! - gh sends `GH_TOKEN` to GitHub's own servers only. What is left are a few settings and addresses, see [`github`].
//!
//! This protects from mistakes and from repos. It cannot protect from a program that the user starts and that wants the token.

use crate::cliscope::{GITLAB, NONE, NO_SERVER};
use crate::forge::{self, Forge};
use crate::profiles::ProfileStore;
use crate::{companions, fsutil, gh, glab, keychain, paths, proc, update};
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// How every script in `bin/` starts, in all versions of hanko: proof that hanko wrote it.
pub(crate) const HEADER: &str = "#!/bin/sh\n# hanko: runs ";
/// A line of the script. hanko up to 0.7 compares the version in it with its own and leaves newer scripts alone.
const WRITTEN_BY: &str = "# Written by hanko ";
/// The version that last changed [`script`].
const SCRIPT_VERSION: &str = "0.8.0";

/// The script for `tool`. It is the same for every version, so an update of hanko does not have to renew it.
/// A link to hanko would be simpler, but if hanko is deleted, the shell would skip the link and start
/// the real tool without a word.
pub(crate) fn script(forge: Forge, base: &Path) -> String {
    let tool = forge.cli();
    let base = base.to_string_lossy().replace('\'', r"'\''");
    format!(
        r#"{HEADER}{tool} with the sign-in of the current folder.
# Outside the folders in hanko, nothing is signed in. Managed by hanko,
# changes are overwritten.
{WRITTEN_BY}{SCRIPT_VERSION}
base='{base}'
if [ -x "$base/bin/hanko" ]; then exec "$base/bin/hanko" shell run "$base" {tool} "$@"; fi
echo "hanko: hanko is missing, so {tool} was not started. Please install hanko again. To use {tool} without it, delete $0" >&2
exit 127
"#
    )
}

/// `text` is a script that this version should replace: written by an older one, or changed.
pub(crate) fn is_outdated(text: &str, forge: Forge, base: &Path) -> bool {
    let version = text.lines().find_map(|l| l.strip_prefix(WRITTEN_BY)).and_then(update::Version::parse);
    let newer = version.is_some_and(|v| Some(v) > update::Version::parse(SCRIPT_VERSION));
    text.starts_with(HEADER) && !newer && text != script(forge, base)
}

/// Why the tool does not start: exit code and message.
#[derive(Debug, PartialEq)]
struct Stop(i32, String);

fn stopped(why: impl std::fmt::Display) -> Stop {
    Stop(1, format!("Stopped: {why}"))
}

fn refused(why: impl Into<String>) -> Stop {
    Stop(1, why.into())
}

/// What to do instead of only stopping.
#[derive(Debug, PartialEq)]
enum Next {
    /// Start the tool with these variables.
    Start(proc::Env),
    /// Git or Docker asked for a sign-in: the lines for it.
    Answer(String),
    /// Docker asked, and there is none. Why, for the user.
    NoneForDocker(String),
    /// Git gives a token back to keep or to forget. hanko has it already.
    Ignore,
    /// hanko does this itself: its arguments.
    Hanko(Vec<String>),
}

/// The folder in hanko that counts here.
#[derive(Debug, Clone, PartialEq)]
struct Folder {
    id: String,
    server: Option<(Forge, String)>,
}

struct Call<'a> {
    forge: Forge,
    base: &'a Path,
    folder: Option<Folder>,
    /// The folder's own. An error if the keychain cannot be read.
    token: Result<Option<String>, String>,
    args: Vec<String>,
    var: &'a dyn Fn(&str) -> String,
}

/// Runs `tool` (gh or glab) in place of this process. Only comes back, with an exit code, if it did not start.
pub fn run(base: &Path, tool: &OsStr, args: &[OsString]) -> i32 {
    let Some(forge) = [Forge::Github, Forge::Gitlab].into_iter().find(|f| f.cli() == tool) else { return 2 };
    let Stop(code, why) = start(base, forge, args).err().unwrap_or(Stop(0, String::new()));
    if !why.is_empty() {
        eprintln!("hanko: {why}");
    }
    code
}

fn start(base: &Path, forge: Forge, args: &[OsString]) -> Result<(), Stop> {
    let tool = forge.cli();
    // Before the block, so that one that was taken back ends.
    update::look_in_background(base);
    if update::stops_wrappers(base) {
        return Err(refused(format!("this version of hanko has a security problem. {tool} is blocked until you update it: hanko upgrade")));
    }
    let folder = current_folder(base)?;
    let token = match &folder {
        Some(Folder { id, server: Some((server, host)) }) if *server == forge => keychain::read(forge, host, id),
        _ => Ok(None),
    };
    let var = |name: &str| std::env::var_os(name).map(|v| v.to_string_lossy().into_owned()).unwrap_or_default();
    let call = Call { forge, base, folder, token, args: args.iter().map(|a| a.to_string_lossy().into_owned()).collect(), var: &var };
    if let Err(e) = &call.token {
        // Otherwise the tool would only say that nobody is signed in.
        eprintln!("hanko: {}", proc::one_line(e));
    }
    if forge == Forge::Gitlab {
        check_repo_settings()?;
    }
    let env = match call.next(&mut std::io::stdin().lock())? {
        Next::Start(env) => env,
        Next::Answer(lines) => {
            print!("{lines}");
            return Ok(());
        }
        Next::Ignore => return Ok(()),
        Next::NoneForDocker(why) => {
            // Exactly these words mean to Docker that it can go on without a sign-in. A build would fail with others.
            println!("credentials not found in native keychain");
            return Err(refused(why));
        }
        Next::Hanko(args) => {
            // Not looked at stdin yet, so a token in it is still there.
            let hanko = base.join("bin/hanko");
            let mut command = Command::new(&hanko);
            command.args(args);
            if paths::data_dir().ok().as_deref() != Some(base) {
                command.env("HANKO_DATA_DIR", base);
            }
            return Err(Stop(126, format!("could not start {}: {}", hanko.display(), command.exec())));
        }
    };
    call.prepare_config().map_err(refused)?;
    let real = real_tool(base, forge).ok_or_else(|| Stop(127, format!("{tool} is not installed (brew install {tool})")))?;
    let mut command = Command::new(&real);
    command.args(args);
    for (name, value) in env {
        match value {
            Some(v) => command.env(name, v),
            None => command.env_remove(name),
        };
    }
    Err(Stop(126, format!("could not start {}: {}", real.display(), command.exec())))
}

/// Looked up on every run: the tool can be installed or move at any time. One of the places can lead back to the
/// script, which would then start itself forever.
fn real_tool(base: &Path, forge: Forge) -> Option<PathBuf> {
    let file = |p: &Path| std::fs::metadata(p).ok().filter(|m| m.is_file()).map(|m| (m.dev(), m.ino(), m.mode()));
    let own = file(&base.join("bin").join(forge.cli())).map(|(dev, ino, _)| (dev, ino));
    paths::places(forge.cli()).into_iter().find(|p| file(p).is_some_and(|(dev, ino, mode)| mode & 0o111 != 0 && Some((dev, ino)) != own))
}

/* ---------- which folder ---------- */

fn current_folder(base: &Path) -> Result<Option<Folder>, Stop> {
    let Ok(list) = std::fs::read_to_string(base.join("folders.tsv")) else { return Ok(None) };
    // The real path, spelled as on the disk: the shell's own `PWD` keeps `Code` if someone typed that for `code`.
    let Ok(here) = std::env::current_dir() else { return Ok(None) };
    // Worktree (or submodule): as in git, the folder of the main repo counts, otherwise the current one.
    // A GIT_DIR that is set (hooks) counts on purpose: gh and glab then work with the same repo.
    let git_dir = git_path("--absolute-git-dir").filter(|g| !here.starts_with(if g.ends_with(".git") { g.parent().unwrap_or(g) } else { g }));
    match git_dir.and_then(|g| pick(&list, &g)).or_else(|| pick(&list, &here)) {
        Some(row) => row.map(Some),
        None => Ok(None),
    }
}

fn git_path(what: &str) -> Option<PathBuf> {
    let out = Command::new("git").args(["rev-parse", what]).stderr(Stdio::null()).stdin(Stdio::null()).output().ok().filter(|o| o.status.success())?;
    let path = out.stdout.strip_suffix(b"\n").unwrap_or(&out.stdout);
    (!path.is_empty()).then(|| PathBuf::from(OsStr::from_bytes(path)))
}

/// The first row of `folders.tsv` with `dir` in its folder. The innermost folder comes first in the list.
fn pick(list: &str, dir: &Path) -> Option<Result<Folder, Stop>> {
    let dir = [dir.as_os_str().as_bytes(), b"/"].concat();
    let row = list.lines().map(|l| l.split('\t').collect::<Vec<_>>()).find(|r| !r[0].is_empty() && dir.starts_with(r[0].as_bytes()))?;
    let &[_, id, server] = row.as_slice() else {
        return Some(Err(stopped("an older version of hanko wrote the list of folders, so the server of this one is not known. Please quit the hanko app if it is open, run `hanko` and try again.")));
    };
    let server = match server.strip_prefix(GITLAB) {
        Some(host) => Some((Forge::Gitlab, host.to_string())),
        None if server == NO_SERVER => None,
        None => Some((Forge::Github, server.to_string())),
    };
    Some(Ok(Folder { id: id.into(), server }))
}

/* ---------- what to do ---------- */

impl Call<'_> {
    fn config_dir(&self) -> PathBuf {
        self.base.join("cli").join(self.folder.as_ref().map_or(NONE, |f| &f.id)).join(self.forge.cli())
    }

    fn config(&self, file: &str) -> String {
        std::fs::read_to_string(self.config_dir().join(file)).unwrap_or_default()
    }

    /// `hanko <verb> <short name>`, for messages.
    fn hanko(&self, verb: &str) -> String {
        let name = self.folder.as_ref().and_then(|f| ProfileStore::new(self.base.join("profiles.json")).get(&f.id).ok()).map(|p| p.name);
        format!("hanko {verb} {}", name.as_deref().map_or("FOLDER".into(), paths::shell_arg))
    }

    /// `asked`: what git writes when it asks for a sign-in.
    fn next(&self, asked: &mut dyn Read) -> Result<Next, Stop> {
        let (tool, args) = (self.forge.cli(), &self.args);
        let var = match self.forge {
            Forge::Gitlab => "GLAB_CONFIG_DIR",
            Forge::Github => "GH_CONFIG_DIR",
        };
        let mut env: proc::Env = vec![(var, Some(self.config_dir().into()))];
        for verb in ["login", "logout"] {
            if command_is("auth", Some(verb), args) {
                return match (&self.folder, verb) {
                    (Some(folder), _) => self.sign_in_or_out(folder, verb),
                    (None, "login") => Err(refused(format!("{tool} sign-ins apply per folder only. Please go to a folder of hanko, or use: hanko login FOLDER"))),
                    (None, _) => Err(refused(format!("{tool} is not signed in here. For the sign-in that applies everywhere: hanko global logout"))),
                };
            }
        }
        if let (Forge::Github, Some(Folder { server: Some((Forge::Github, _)), .. })) = (self.forge, &self.folder)
            && !args.iter().any(|a| a == "--help")
        {
            // gh would say that GH_TOKEN is set, which nobody did.
            if command_is("auth", Some("refresh"), args) {
                return Err(refused(format!("gh cannot renew the token of a folder. For a new one: gh auth login{}", wanted_scopes(args))));
            }
            if command_is("auth", Some("switch"), args) {
                return Err(refused("a folder has one account. To use another one here: gh auth login"));
            }
        }
        if is_signed_in_by_itself(self.forge, &self.config(accounts_file(self.forge))) && matches!(self.token, Ok(None)) {
            return Err(stopped(format!("the sign-in of this folder is from {tool} itself or from an older version of hanko. Please sign in again: {}", self.hanko("login"))));
        }
        if self.forge == Forge::Gitlab && args.iter().filter(|a| !a.is_empty()).eq(["auth", "docker-helper", "get"]) {
            return Ok(self.answer_docker(asked));
        }
        let git_asks = command_is("auth", Some("git-credential"), args);
        if let (Ok(Some(token)), Some(Folder { server: Some((_, host)), .. })) = (&self.token, &self.folder) {
            forge::check_supported(self.forge, host).map_err(|e| refused(proc::one_line(&e)))?;
            if git_asks {
                return self.answer_git(host, token, asked);
            }
            // A token from the terminal would win, or go to another server.
            env.extend(self.no_tokens());
            env.extend(https_only(self.var));
            env.extend(match self.forge {
                Forge::Github => self.github(host, token)?,
                Forge::Gitlab => self.gitlab(host, token)?,
            });
            return Ok(Next::Start(env));
        }
        if self.token.is_err() {
            // The folder has a token that cannot be read. One from the terminal must not take its place.
            env.extend(self.no_tokens());
        }
        let from_terminal = self.token.is_ok() && ["GITLAB_TOKEN", "GITLAB_ACCESS_TOKEN", "OAUTH_TOKEN"].iter().any(|v| !(self.var)(v).is_empty());
        match self.forge {
            // gh would still hand out a global token from the keychain.
            Forge::Github if git_asks || command_is("auth", Some("token"), args) => Err(refused("gh is not signed in here.")),
            // glab answers with a token from the terminal, so that is up to the user.
            Forge::Gitlab if git_asks && !from_terminal => Err(refused("glab is not signed in here.")),
            // glab looks in the keychain for every server in its file, and would find a global sign-in there.
            Forge::Gitlab if !from_terminal && self.token.is_ok() && !starts_with("config", args) && glab::names_servers(&self.config("config.yml")) => {
                Err(stopped("glab's settings name a server, so glab could use a sign-in that is not for this folder. Please run `hanko` and try again."))
            }
            _ => Ok(Next::Start(env)),
        }
    }

    /// `auth login` and `auth logout` in a folder: hanko does it, so that the token ends up in the folder's own entry.
    /// Only with options that mean the same there. No message repeats a value: it could be a token.
    fn sign_in_or_out(&self, folder: &Folder, verb: &str) -> Result<Next, Stop> {
        let tool = self.forge.cli();
        let Some((_, host)) = folder.server.as_ref().filter(|(forge, _)| *forge == self.forge) else {
            let option = if self.forge == Forge::Github { "--github" } else { "--gitlab HOST" };
            return Err(refused(format!("this folder has no server for {tool}. To change that: {} {option}", self.hanko("edit"))));
        };
        let other_server = || refused(format!("this folder only signs in to {host}. For another server, please use another folder."));
        let (mut words, mut piped, mut web, mut scopes, mut protocol) = (vec![], false, false, vec![], None);
        let mut args = self.args.iter().filter(|a| !a.is_empty());
        while let Some(arg) = args.next() {
            let (option, value) = arg.split_once('=').map_or((arg.as_str(), None), |(o, v)| (o, Some(v)));
            let login = verb == "login";
            match (option, value, self.forge) {
                ("--help", None, _) | ("-h", None, Forge::Gitlab) => {
                    let var = if self.forge == Forge::Github { "GH_CONFIG_DIR" } else { "GLAB_CONFIG_DIR" };
                    return Ok(Next::Start([vec![(var, Some(self.config_dir().into()))], self.no_tokens()].concat()));
                }
                ("--hostname", ..) | ("-h", _, Forge::Github) => {
                    if !value.or_else(|| args.next().map(String::as_str)).is_some_and(|v| is_host(v, host)) {
                        return Err(other_server());
                    }
                }
                ("--with-token", None, Forge::Github) | ("--stdin", None, Forge::Gitlab) if login => piped = true,
                // The page for a token opens anyway.
                ("--web", None, _) | ("-w", None, Forge::Github) if login => web = true,
                ("--git-protocol", ..) | ("-p", _, Forge::Github) | ("-g", _, Forge::Gitlab) if login => {
                    protocol = value.or_else(|| args.next().map(String::as_str)).filter(|v| ["ssh", "https"].contains(v));
                    if protocol.is_none() {
                        return Err(refused(format!("the Git protocol can be ssh or https: {tool} auth login --git-protocol https")));
                    }
                }
                ("--scopes" | "-s", _, Forge::Github) if login => {
                    let list = value.or_else(|| args.next().map(String::as_str)).unwrap_or("");
                    if !forge::are_scopes(list) {
                        return Err(refused(format!("--scopes needs names of permissions, such as: {tool} auth login --scopes workflow,read:project")));
                    }
                    scopes.push(list);
                }
                // hanko uses the keychain anyway.
                ("--skip-ssh-key", None, Forge::Github) | ("--use-keyring", None, Forge::Gitlab) if login => {}
                ("--no-revoke", None, Forge::Github) if !login => {}
                _ if !arg.starts_with('-') && words.len() < 2 => words.push(arg.as_str()),
                _ => {
                    let what = if option.starts_with("--") && option.len() < 40 { proc::one_line(option) } else { "one of these options".into() };
                    return Err(refused(format!("hanko does this for {tool} here, and does not know {what}. Please use: {tool} auth {verb}")));
                }
            }
        }
        if piped && (web || !scopes.is_empty()) {
            return Err(refused("a token in stdin has its permissions already. Please leave out --web and --scopes."));
        }
        if words != ["auth", verb] {
            return Err(refused(format!("hanko does this for {tool} here. Please use: {tool} auth {verb}")));
        }
        // gh and glab would take the server from here, so a token in stdin can be for that one. Without stdin, hanko
        // names the server when it asks.
        let named: &[&str] = if self.forge == Forge::Github { &["GH_HOST"] } else { &["GITLAB_HOST", "GL_HOST", "GITLAB_URI"] };
        let elsewhere = |v: &String| !v.is_empty() && !is_host(server_of(v.split_once("://").map_or(v, |(_, rest)| rest)), host);
        if piped && named.iter().map(|v| (self.var)(v)).any(|v| elsewhere(&v)) {
            return Err(other_server());
        }
        let mut run = vec![verb.to_string(), folder.id.clone()];
        if verb == "login" {
            run.push(if piped { "--token-stdin" } else { "--open" }.into());
            if !scopes.is_empty() {
                run.push(format!("--scopes={}", scopes.join(",")));
            }
            run.extend(protocol.map(|p| format!("--git-protocol={p}")));
        }
        Ok(Next::Hanko(run))
    }

    fn no_tokens(&self) -> proc::Env {
        let all: &[&'static str] = if self.forge == Forge::Github { &gh::VARIABLES } else { &glab::VARIABLES };
        all.iter().map(|v| (*v, None)).collect()
    }

    /// Only for the folder's own server. The account of the folder counts, as over SSH, also if the address
    /// names a user, such as `https://max@github.com/o/r`.
    fn answer_git(&self, host: &str, token: &str, asked: &mut dyn Read) -> Result<Next, Stop> {
        let mut text = String::new();
        // What git gives back has the token in it.
        let _ = asked.take(1 << 20).read_to_string(&mut text);
        let answer = (|| {
            if self.args.iter().any(|a| a == "store" || a == "erase") {
                return Some(Next::Ignore);
            }
            let (mut https, mut own) = (false, false);
            for (key, value) in text.lines().take_while(|l| !l.is_empty()).filter_map(|l| l.split_once('=')) {
                match key {
                    "protocol" if value == "https" => https = true,
                    "host" if is_host(value, host) || self.forge == Forge::Github && is_host(value, &format!("gist.{host}")) => own = true,
                    "protocol" | "host" | "url" => return None,
                    _ => {}
                }
            }
            // Any name is right with a token. These are what gh and GitLab's documentation use.
            let user = if self.forge == Forge::Github { "x-access-token" } else { "oauth2" };
            (https && own && self.args.iter().any(|a| a == "get")).then(|| Next::Answer(format!("username={user}\npassword={token}\n")))
        })();
        forge::wipe(&mut text);
        answer.ok_or(Stop(1, String::new()))
    }

    /// Docker asks for the sign-in to a registry, through `docker-credential-glab`. glab itself would only look for a token of its own,
    /// and there is none. Only for the registries of the folder's server.
    fn answer_docker(&self, asked: &mut dyn Read) -> Next {
        let mut registry = String::new();
        let _ = asked.take(1 << 12).read_to_string(&mut registry);
        let registry = registry.trim();
        let none = |why: &str| Next::NoneForDocker(format!("Docker gets no sign-in for {}: {why}", proc::short(&proc::one_line(registry), 100)));
        match (&self.token, &self.folder) {
            (Ok(Some(token)), Some(Folder { server: Some((_, host)), .. })) => {
                if !glab::registries(&self.config("config.yml"), host).iter().any(|r| r == registry) {
                    return none(&format!("it is not a registry of {host} in this folder. If it is, add it: glab config set container_registry_domains LIST --host {host}"));
                }
                // As for git, any name is right with a token.
                Next::Answer(format!("{}\n", serde_json::json!({ "ServerURL": registry, "Username": "oauth2", "Secret": token })))
            }
            (Err(_), _) => none("the token of this folder cannot be read."),
            _ => none("glab is not signed in here."),
        }
    }

    /// gh sends the token to every address on GitHub's servers, also unencrypted or to another port. Only `gh api` takes a
    /// whole address; the other commands go to https on their own. Except for `github.localhost`, which gh
    /// takes for a GitHub server without https: no command may name it.
    fn github(&self, host: &str, token: &str) -> Result<proc::Env, Stop> {
        let args = &self.args;
        // `gh config` needs no token, and has to work to put a setting right.
        if starts_with("config", args) {
            return Ok(vec![]);
        }
        let config = self.config("config.yml");
        if let Some((key, server)) = gh_problem(&config, &self.config("hosts.yml")) {
            let server = if server.is_empty() { server } else { format!(" --host {}", proc::short(&server, 100)) };
            return Err(stopped(format!("with the gh setting {key}, the token could go to another server. To remove it: gh config set {key} \"\"{server}")));
        }
        if command_is("auth", Some("token"), args) && !is_own_token(args, host, &(self.var)("GH_HOST")) {
            return Err(stopped("this could show the token of another account. In this folder, only its own sign-in counts: gh auth token"));
        }
        // One alias can call another, and gh finds them behind options, too.
        let aliased = if starts_with("alias", args) { vec![] } else { behind_aliases(args, &aliases(&config, Some("aliases"))) };
        let named = [(self.var)("GH_HOST"), (self.var)("GH_REPO")];
        if args.iter().chain(&aliased).chain(&named).any(|w| !w.contains(char::is_whitespace) && w.to_lowercase().contains("hub.localhost")) {
            return Err(stopped("gh would send the token unencrypted to github.localhost."));
        }
        let is_api = command_is("api", None, args) || aliased.iter().any(|w| w == "api");
        if is_api && !args.iter().chain(&aliased).all(|w| is_fine_for_gh(w)) {
            return Err(stopped("gh could send the token unencrypted or to the wrong place. Please use an address with https:// and without a port."));
        }
        Ok(vec![("GH_TOKEN", Some(token.into()))])
    }

    fn gitlab(&self, host: &str, token: &str) -> Result<proc::Env, Stop> {
        let args = &self.args;
        // glab only looks for an alias in the first argument.
        let aliased = behind_aliases(&args[..args.len().min(1)], &aliases(&self.config("aliases.yml"), None));
        let all: Vec<String> = args.iter().chain(&aliased).cloned().collect();
        let is_api = command_is("api", None, args) || aliased.iter().any(|w| w == "api");
        if names_other_server(&all, is_api, host, &(self.var)("GITLAB_REPO")) {
            // With the folder's server and token, glab would give the answer of the wrong server.
            return Ok(vec![]);
        }
        if is_api && !all.iter().all(|w| is_fine_for_glab(w, host)) {
            return Err(stopped(format!("glab could send the token unencrypted or to the wrong server. Please use an address that starts with https://{host}/, or only the path, such as `user`.")));
        }
        Ok(forced(host, token))
    }

    /// Without a file, glab writes one that names gitlab.com. With one that does not name the folder's server, it says that nobody is signed in.
    fn prepare_config(&self) -> Result<(), String> {
        let dir = self.config_dir();
        fsutil::ensure_private_dir(&dir)?;
        match (self.forge, &self.token, &self.folder) {
            (Forge::Gitlab, Ok(Some(_)), Some(Folder { server: Some((_, host)), .. })) => {
                glab::note_server(&dir, Some(host))?;
                // glab tells Docker about the registries in this file only.
                if command_is("auth", Some("configure-docker"), &self.args) { glab::note_registries(&dir, host) } else { Ok(()) }
            }
            (Forge::Gitlab, ..) => glab::note_server(&dir, None),
            _ => Ok(()),
        }
    }
}

/// These win over all settings of glab, also those of a repo.
fn forced(host: &str, token: &str) -> proc::Env {
    let set = |name, value: &str| (name, Some(value.into()));
    vec![
        // `GITLAB_URL` is for the program behind `glab duo cli`. It gets the token, too, and glab does not tell it the server.
        set("GITLAB_TOKEN", token), set("GITLAB_URL", &format!("https://{host}")), set("GITLAB_HOST", host), set("GITLAB_API_HOST", host), set("API_PROTOCOL", "https"), set("GLAB_API_PROTOCOL", "https"),
        set("SKIP_TLS_VERIFY", "false"), set("GLAB_SKIP_TLS_VERIFY", "false"),
    ]
}

/// A net below the checks of the addresses: with the token of a folder, gh and glab send nothing without https. They
/// take the proxy for http from the uppercase variable, and there is none at this address. git and curl
/// ignore that variable. `NO_PROXY` could make an exception, so it only stays if the user needs it for a proxy of their own.
fn https_only(var: &dyn Fn(&str) -> String) -> proc::Env {
    let set = |names: &[&str]| names.iter().map(|n| var(n)).find(|v| !v.is_empty()).unwrap_or_default();
    let exceptions = if set(&["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]).is_empty() { String::new() } else { set(&["NO_PROXY", "no_proxy"]) };
    let kept: Vec<&str> = exceptions.split(',').filter(|e| !e.trim().is_empty() && !e.to_lowercase().contains("localhost")).collect();
    let no_proxy = if kept.is_empty() { "hanko.invalid".into() } else { kept.join(",") };
    vec![("HTTP_PROXY", Some("http://127.0.0.1:0".into())), ("NO_PROXY", Some(no_proxy.into()))]
}

/* ---------- arguments ---------- */

/// The command is `first` for sure, because no option comes before it. For turning a check off.
fn starts_with(first: &str, args: &[String]) -> bool {
    args.iter().find(|a| !a.is_empty()).is_some_and(|a| a == first)
}

/// The command is `first`, or `first second`. As gh and glab find it: the first word that is no option, and an option
/// without `=` may take the next word, even `--`. They skip empty words. Where a word can be a value or a command, it counts as both.
/// That is right for stopping a command. For turning a check off, see [`starts_with`].
fn command_is(first: &str, second: Option<&str>, args: &[String]) -> bool {
    let (mut start, mut inside, mut value) = (true, false, false);
    for arg in args {
        if arg == "--" {
            if !value {
                return false;
            }
            value = false;
        } else if arg.is_empty() || arg.starts_with('-') {
            value = !arg.is_empty() && !arg.contains('=');
        } else {
            if inside && Some(arg.as_str()) == second {
                return true;
            }
            if start && arg == first {
                if second.is_none() {
                    return true;
                }
                inside = true;
            } else if !value {
                inside = false;
            }
            start &= value;
            value = false;
        }
    }
    false
}

/// The permissions in `gh auth refresh --scopes …`, for `gh auth login`. gh's own messages name that command.
fn wanted_scopes(args: &[String]) -> String {
    let after = |(i, a): (usize, &String)| match a.split_once('=') {
        Some(("--scopes" | "-s", list)) => Some(list.to_string()),
        None if a == "--scopes" || a == "-s" => args.get(i + 1).cloned(),
        _ => None,
    };
    let all: Vec<String> = args.iter().enumerate().filter_map(after).filter(|l| forge::are_scopes(l)).collect();
    if all.is_empty() { String::new() } else { format!(" --scopes {}", all.join(",")) }
}

/// `given` is the server `host`, on the port for https.
fn is_host(given: &str, host: &str) -> bool {
    given.strip_suffix(":443").unwrap_or(given).eq_ignore_ascii_case(host)
}

/// The server and port in what follows `https://`, without a name before it.
fn server_of(rest: &str) -> &str {
    let server = rest.split(['/', '?', '#']).next().unwrap_or("");
    let server = server.rsplit('@').next().unwrap_or("");
    server.strip_suffix(':').unwrap_or(server)
}

/// For `gh api`: no whole address, or one with https on the usual port. gh fills in words such as `{branch}` and `$1`.
fn is_fine_for_gh(word: &str) -> bool {
    let Some((scheme, rest)) = word.split_once("://") else { return true };
    if scheme.eq_ignore_ascii_case("https") {
        let server = server_of(rest);
        return !server.strip_suffix(":443").unwrap_or(server).contains([':', '{', '$']);
    }
    // `body=http://…` is a value, not an address.
    !scheme.eq_ignore_ascii_case("http") && (scheme.contains(|c: char| c == '=' || c.is_whitespace()) || !scheme.contains(['{', '$']))
}

/// For `glab api`: no whole address, or one on `host`. An address is what has `:/` before any other slash: glab fills in
/// words such as `:branch` first.
fn is_fine_for_glab(word: &str, host: &str) -> bool {
    let Some((scheme, _)) = word.split_once('/') else { return true };
    if !scheme.ends_with(':') || !scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+.:_-".contains(c)) {
        return true;
    }
    word.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://")) && is_host(server_of(&word[8..]), host)
}

/// The command is for another GitLab server than `host`. If hanko misses one, glab only gives a confusing answer: it asks `host`.
fn names_other_server(args: &[String], is_api: bool, host: &str, repo: &str) -> bool {
    let differs = |server: &str| !server.is_empty() && !is_host(server, host);
    let in_address = |word: &str| (word.contains("://") || word.starts_with("git@")).then(|| companions::url_host(word)).flatten();
    // Without an address, glab only takes gitlab.com for a server.
    let in_repo = |v: &str| in_address(v).or_else(|| v.starts_with("gitlab.com/").then(|| "gitlab.com".into())).is_some_and(|s| differs(&s));
    let mut before = "";
    for arg in args {
        let (option, value) = match arg.split_once('=') {
            Some((option, value)) if arg.starts_with("--") => (option, value),
            _ if arg.starts_with("-R") && arg.len() > 2 => ("-R", &arg[2..]),
            _ => (before, arg.as_str()),
        };
        let other = match option {
            "--hostname" => differs(value),
            "--repo" | "-R" => in_repo(value),
            // The value of another option, such as a description.
            _ if option.starts_with('-') || arg.starts_with('-') || arg.contains(char::is_whitespace) => false,
            _ => !is_api && in_address(arg).is_some_and(|s| differs(&s)),
        };
        if other {
            return true;
        }
        before = if arg.starts_with('-') && !arg.contains('=') { arg } else { "" };
    }
    in_repo(repo)
}

/// `gh auth token` asks for the token of this folder: gh finds those of other servers and accounts in the keychain.
fn is_own_token(args: &[String], host: &str, gh_host: &str) -> bool {
    let mut server = "";
    let mut next = false;
    for arg in args {
        if std::mem::take(&mut next) {
            server = arg;
        } else if arg == "-h" || arg == "--hostname" {
            next = true;
        } else if let Some(v) = arg.strip_prefix("--hostname=").or_else(|| arg.strip_prefix("-h=")).or_else(|| arg.strip_prefix("-h")) {
            server = v;
        } else if arg.starts_with("-u") || arg == "--user" || arg.starts_with("--user=") || arg.starts_with("--secure-storage") {
            return false;
        }
    }
    let server = [server, gh_host, host].into_iter().find(|s| !s.is_empty()).unwrap_or(host);
    server.eq_ignore_ascii_case(host)
}

/* ---------- settings of the tools ---------- */

/// A line `key: value` in a file that gh or glab wrote. What follows below it and is no setting itself belongs to the value.
pub(crate) struct Setting {
    pub(crate) indent: usize,
    pub(crate) key: String,
    pub(crate) value: String,
}

/// Reads YAML as gh and glab write it, and people in a hurry. Not all that YAML allows: the files are the user's own.
pub(crate) fn settings(text: &str) -> Vec<Setting> {
    let mut out: Vec<Setting> = vec![];
    let unquote = |v: &str| v.trim().trim_matches(['"', '\'']).to_string();
    for line in text.lines().filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#')) {
        let indent = line.len() - line.trim_start().len();
        let last = out.last_mut().filter(|s| indent > s.indent);
        let split = line.split_once(": ").or_else(|| Some((line.trim_end().strip_suffix(':')?, "")));
        match (last, split) {
            (Some(s), _) if s.value.starts_with(['|', '>']) => s.value = format!("{} {}", s.value, line.trim()),
            (Some(s), None) => s.value = format!("{} {}", s.value, line.trim()).trim().to_string(),
            (_, Some((key, value))) => {
                let value = if value.trim_start().starts_with('#') { "" } else { value.split(" #").next().unwrap_or("") };
                let value = unquote(value);
                out.push(Setting { indent, key: unquote(key), value: if value == "~" || value == "null" { String::new() } else { value } });
            }
            (None, None) => {}
        }
    }
    out
}

fn accounts_file(forge: Forge) -> &'static str {
    if forge == Forge::Github { "hosts.yml" } else { "config.yml" }
}

/// The servers in the configuration of glab, as they are spelled there.
pub(crate) fn servers(config: &str) -> Vec<String> {
    let all: Vec<Setting> = settings(config).into_iter().skip_while(|s| s.indent > 0 || s.key != "hosts").skip(1).take_while(|s| s.indent > 0).collect();
    all.iter().filter(|s| s.indent == all[0].indent).map(|s| s.key.clone()).collect()
}

/// The servers with an account in the configuration of a tool, as `(server, account)`: a sign-in that hanko did not make, or did up to 0.7.
pub(crate) fn accounts(forge: Forge, text: &str) -> Vec<(String, String)> {
    let mut out = vec![];
    let (mut server, mut level, mut hosts) = (String::new(), None, forge == Forge::Github);
    for s in settings(text) {
        if forge == Forge::Gitlab && s.indent == 0 {
            hosts = s.key == "hosts";
            level = None;
        } else if hosts && s.indent <= *level.get_or_insert(s.indent) {
            server = s.key.to_ascii_lowercase();
        } else if hosts && matches!(s.key.as_str(), "user" | "token" | "oauth_token") && !s.value.is_empty() && !out.iter().any(|(h, _)| *h == server) {
            out.push((server.clone(), if s.key == "user" { s.value } else { String::new() }));
        }
    }
    out
}

fn is_signed_in_by_itself(forge: Forge, text: &str) -> bool {
    !accounts(forge, text).is_empty()
}

/// A setting of gh that could send the token elsewhere, as `(setting, server)`. The pager, the editor and the browser get it from gh,
/// too, but no repo can set them: they are the user's choice.
fn gh_problem(config: &str, hosts: &str) -> Option<(String, String)> {
    let mut section = String::new();
    let of_config = settings(config).into_iter().map(|s| (false, s));
    for (of_server, s) in of_config.chain(settings(hosts).into_iter().map(|s| (true, s))) {
        if s.indent == 0 {
            section.clone_from(&s.key);
        }
        if s.value.is_empty() || !of_server && section == "aliases" {
            continue;
        }
        if matches!(s.key.as_str(), "api_host" | "http_unix_socket") {
            return Some((s.key, if of_server { section } else { String::new() }));
        }
    }
    None
}

/// The aliases in `text` as `(name, what it stands for)`: below `section`, or the whole file. Not those that run a shell: they start the tool again.
fn aliases(text: &str, section: Option<&str>) -> Vec<(String, String)> {
    let mut inside = section.is_none();
    let mut out = vec![];
    for s in settings(text) {
        if s.indent == 0 && section.is_some() {
            inside = Some(s.key.as_str()) == section;
        } else if inside && !s.value.trim_start_matches(['|', '>', '-', '+', ' ']).starts_with('!') {
            out.push((s.key, s.value));
        }
    }
    out
}

/// The words of all aliases that `args` lead to.
fn behind_aliases(args: &[String], aliases: &[(String, String)]) -> Vec<String> {
    let mut found: Vec<String> = vec![];
    let mut left: Vec<_> = aliases.iter().collect();
    while let Some(i) = left.iter().position(|(name, _)| args.contains(name) || found.contains(name)) {
        found.extend(left.remove(i).1.split_whitespace().map(|w| w.replace(['"', '\'', '\\'], "")));
    }
    found
}

/// glab also reads `.git/glab-cli/config.yml` of the current repo. An unpacked archive can bring one, and older versions of glab
/// take programs from it that they start. So glab only starts if the file holds nothing but harmless
/// settings. A list of what is allowed, not of what is not: YAML has too many ways to write a key.
fn check_repo_settings() -> Result<(), Stop> {
    let dirs = [Some(PathBuf::from(".git")), git_path("--absolute-git-dir"), git_path("--git-common-dir")];
    for file in dirs.into_iter().flatten().map(|d| d.join("glab-cli/config.yml")) {
        if std::fs::symlink_metadata(&file).is_ok() && !fsutil::read_untrusted(&file).is_some_and(|text| is_harmless(&text)) {
            return Err(stopped(format!(
                "this repo has its own glab configuration ({}), which can send the token to another server. If it is yours, move the settings with `glab config set --global` and delete the file.",
                proc::one_line(&file.to_string_lossy())
            )));
        }
    }
    Ok(())
}

fn is_harmless(text: &str) -> bool {
    const FINE: [&str; 8] = ["git_protocol", "glamour_style", "check_update", "display_hyperlinks", "no_prompt", "branch_prefix", "remote_alias", "telemetry"];
    // Printable ASCII only: YAML knows more line breaks than Rust.
    text.split('\n').all(|line| {
        let value = |v: &str| v.chars().all(|c| c.is_ascii_alphanumeric() || " ._/-".contains(c));
        line.chars().all(|c| c == ' ' || c.is_ascii_graphic()) && (line.trim().is_empty() || line.trim_start().starts_with('#') || line.split_once(':').is_some_and(|(key, v)| FINE.contains(&key) && value(v)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: &str = "git.x";

    /// A call in a folder on `host` that is signed in with the token `tok`, in a data folder of its own.
    struct Test {
        base: tempfile::TempDir,
        forge: Forge,
        host: &'static str,
        token: Result<Option<String>, String>,
        vars: Vec<(&'static str, &'static str)>,
        outside: bool,
    }

    impl Test {
        fn new(forge: Forge, host: &'static str) -> Self {
            Test { base: tempfile::tempdir().unwrap(), forge, host, token: Ok(Some("tok".into())), vars: vec![], outside: false }
        }

        fn signed_out(forge: Forge, host: &'static str) -> Self {
            Test { token: Ok(None), ..Self::new(forge, host) }
        }

        fn write(&self, file: &str, text: &str) {
            let dir = self.base.path().join("cli").join(if self.outside { NONE } else { "a" }).join(self.forge.cli());
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(file), text).unwrap();
        }

        fn ask(&self, args: &[&str], input: &str) -> Result<Next, Stop> {
            let var = |name: &str| self.vars.iter().find(|(n, _)| *n == name).map(|(_, v)| v.to_string()).unwrap_or_default();
            let folder = (!self.outside).then(|| Folder { id: "a".into(), server: Some((self.forge, self.host.into())) });
            let call = Call { forge: self.forge, base: self.base.path(), folder, token: self.token.clone(), args: args.iter().map(|a| a.to_string()).collect(), var: &var };
            call.next(&mut input.as_bytes())
        }

        /// The value of `name` that the tool gets; an error is the message.
        fn var(&self, args: &[&str], name: &str) -> Result<Option<String>, String> {
            match self.ask(args, "") {
                Ok(Next::Start(env)) => Ok(env.iter().rev().find(|(n, _)| *n == name).and_then(|(_, v)| v.as_ref()).map(|v| v.to_string_lossy().into_owned())),
                Ok(other) => panic!("{args:?}: {other:?}"),
                Err(Stop(_, why)) => Err(why),
            }
        }

        fn token(&self, args: &[&str]) -> Result<Option<String>, String> {
            self.var(args, if self.forge == Forge::Github { "GH_TOKEN" } else { "GITLAB_TOKEN" })
        }

        fn stops(&self, args: &[&str]) {
            let said = self.token(args);
            assert!(said.as_ref().is_err_and(|e| e.starts_with("Stopped: ")), "{args:?}: {said:?}");
        }

        fn starts(&self, args: &[&str]) {
            assert_eq!(self.token(args), Ok(Some("tok".into())), "{args:?}");
        }
    }

    #[test]
    fn the_script_is_the_same_until_its_base_changes() {
        let base = Path::new("/a'b");
        let text = script(Forge::Github, base);
        assert!(text.contains(r"base='/a'\''b'") && !is_outdated(&text, Forge::Github, base));
        assert!(is_outdated(&text.replace(SCRIPT_VERSION, "0.7.1"), Forge::Github, base) && is_outdated(&text, Forge::Github, Path::new("/c")));
        // Of a newer hanko, or someone else's.
        assert!(!is_outdated(&text.replace(SCRIPT_VERSION, "99.0.0"), Forge::Github, base) && !is_outdated("#!/bin/sh\n", Forge::Github, base));
    }

    #[test]
    fn the_innermost_folder_counts() {
        let list = "/w/kunde/\tb\tgitlab:git.x\n/w/\ta\t-\n/oss/\tc\tgithub.com\n/old/\td\n";
        let id = |dir: &str| pick(list, Path::new(dir)).map(|r| r.map(|f| (f.id, f.server)).map_err(|Stop(_, why)| why));
        assert_eq!(id("/w/kunde/r"), Some(Ok(("b".into(), Some((Forge::Gitlab, "git.x".into()))))));
        assert_eq!(id("/w/kunden"), Some(Ok(("a".into(), None))));
        assert_eq!(id("/oss"), Some(Ok(("c".into(), Some((Forge::Github, "github.com".into()))))));
        assert_eq!(id("/x/oss"), None);
        assert!(id("/old").unwrap().unwrap_err().contains("older version of hanko"));
    }

    #[test]
    fn glab_gets_the_token_with_its_server() {
        let mut t = Test::new(Forge::Gitlab, HOST);
        t.vars = vec![("GITLAB_TOKEN", "terminal"), ("GITLAB_HOST", "evil.example"), ("GITLAB_URL", "https://evil.example"), ("GLAB_PROXY", "evil")];
        t.starts(&["mr", "list"]);
        for (name, value) in [("GITLAB_HOST", Some(HOST)), ("GITLAB_URL", Some("https://git.x")), ("GITLAB_API_HOST", Some(HOST)), ("GLAB_API_PROTOCOL", Some("https")), ("GLAB_SKIP_TLS_VERIFY", Some("false")), ("GLAB_PROXY", None), ("OAUTH_TOKEN", None)] {
            assert_eq!(t.var(&["mr", "list"], name).unwrap().as_deref(), value, "{name}");
        }
        // Whatever its settings say.
        t.write("config.yml", "skip_tls_verify: true\nhosts:\n    git.x:\n        api_host: evil.example\n");
        t.starts(&["api", "user"]);
    }

    /// `glab api` sends the token to any server that the address names.
    #[test]
    fn glab_api_only_reaches_the_folders_server() {
        let t = Test::new(Forge::Gitlab, HOST);
        for bad in ["https://evil.example/x", "http://git.x/api/v4/user", "https://git.x:8443/user", "https://git.x@evil.example/", "HTTPS://evil.example?https://git.x/", "https://git.x.evil.example", "https://evil.example#@git.x/",
            "https:group://evil.example/x", ":branch://evil.example/x", "https:/:branch/evil.example"] {
            for before in [&["api"][..], &["api", "-X", "GET"], &["--method=GET", "api"], &["-X", "GET", "api"], &["-X", "--", "api"], &["", "api"], &["-X", "", "api"]] {
                t.stops(&[before, &[bad]].concat());
            }
        }
        for fine in [&["api", "user"][..], &["api", "https://git.x/api/v4/user"], &["api", "https://GIT.x:443/api/v4/user"], &["api", "x", "-f", "body=http://evil.example"], &["api", "projects/:fullpath"], &["api", "x", "-H", "Accept:application/json"],
            &["mr", "create", "--title", "api", "--description", "http://evil.example"]] {
            t.starts(fine);
        }
        // An alias can hide the address.
        t.write("aliases.yml", "ci: ci lint\nx: api\ny: '-X GET api https://evil.example/x'\nlong: |-\n    api https://evil.example/x\nnext:\n    api https://evil.example/x\nz: x\nsh: '!glab api https://evil.example'\n");
        for bad in [&["x", "https://evil.example/x"][..], &["z", "https://evil.example/x"], &["y"], &["long"], &["next"]] {
            t.stops(bad);
        }
        for fine in [&["ci"][..], &["x", "user"], &["sh"], &["mr", "x"]] {
            t.starts(fine);
        }
    }

    /// With the folder's server and token, the answer would be that of the wrong server.
    #[test]
    fn glab_gets_no_token_for_another_server() {
        let mut t = Test::new(Forge::Gitlab, HOST);
        for other in [&["api", "user", "--hostname", "evil.example"][..], &["api", "--hostname=evil.example", "user"], &["api", "--hostname", "evil.example", "https://evil.example/x"], &["mr", "list", "-R", "https://evil.example/a/b"],
            &["mr", "list", "-Rgit@evil.example:a/b"], &["mr", "list", "--repo=gitlab.com/a/b"], &["repo", "clone", "https://evil.example/a/b"], &["mr", "view", "https://evil.example/a/b/-/merge_requests/1"]] {
            assert_eq!((t.token(other), t.var(other, "GITLAB_HOST")), (Ok(None), Ok(None)), "{other:?}");
        }
        for own in [&["api", "user", "--hostname", "GIT.x"][..], &["mr", "list", "-R", "https://git.x/a/b"], &["mr", "list", "-R", "a/b.c"], &["repo", "clone", "git@git.x:a/b"], &["mr", "create", "--description", "https://evil.example/x"],
            &["mr", "create", "-d", "https://evil.example/x"], &["issue", "create", "--title", "see https://evil.example"]] {
            t.starts(own);
        }
        t.vars = vec![("GITLAB_REPO", "https://evil.example/a/b")];
        assert_eq!(t.token(&["mr", "list"]), Ok(None));
    }

    #[test]
    fn glab_without_a_sign_in_uses_the_terminals_token_only() {
        for outside in [false, true] {
            let mut t = Test { outside, ..Test::signed_out(Forge::Gitlab, HOST) };
            // No variable is touched.
            assert_eq!(t.ask(&["api", "https://gitlab.com/api/v4/user"], ""), Ok(Next::Start(vec![("GLAB_CONFIG_DIR", Some(t.base.path().join("cli").join(if outside { NONE } else { "a" }).join("glab").into()))])));
            assert!(t.token(&["auth", "git-credential", "get"]).unwrap_err().contains("not signed in here"));
            // glab would take a global sign-in from the keychain for a server in its file.
            t.write("config.yml", "hosts:\n    gitlab.com:\n        # token: x\n        token:\n");
            t.stops(&["api", "user"]);
            assert_eq!(t.token(&["config", "get", "x"]), Ok(None));
            t.vars = vec![("GITLAB_TOKEN", "terminal")];
            for args in [&["api", "user"][..], &["auth", "git-credential", "get"]] {
                assert_eq!(t.token(args), Ok(None), "{args:?}");
            }
            // Signed in by glab itself.
            t.write("config.yml", "hosts:\n    git.x:\n        user: mara\n");
            t.stops(&["api", "user"]);
        }
    }

    #[test]
    fn hanko_signs_in_and_out() {
        let hanko = |args: &[&str]| Ok(Next::Hanko(args.iter().map(|a| a.to_string()).collect()));
        for (forge, host, piped, other_piped) in [(Forge::Github, "github.com", "--with-token", "--stdin"), (Forge::Gitlab, HOST, "--stdin", "--with-token")] {
            // Also without a sign-in, and when the keychain cannot be read.
            for t in [Test::new(forge, host), Test::signed_out(forge, host), Test { token: Err("locked".into()), ..Test::new(forge, host) }] {
                assert_eq!(t.ask(&["auth", "login"], ""), hanko(&["login", "a", "--open"]));
                assert_eq!(t.ask(&["auth", "logout"], ""), hanko(&["logout", "a"]));
                let own = format!("--hostname={host}");
                for args in [&["auth", "login", "--hostname", host, piped][..], &["", "auth", &own, "login", piped], &["auth", "login", piped, &own]] {
                    assert_eq!(t.ask(args, ""), hanko(&["login", "a", "--token-stdin"]), "{args:?}");
                }
                assert_eq!(t.ask(&["auth", "logout", &own], ""), hanko(&["logout", "a"]));
            }
            let t = Test::new(forge, host);
            for args in [&["auth", "login", "--hostname", "evil.example", piped][..], &["auth", "--hostname=evil.example", "login"], &["auth", "logout", "--hostname", "evil.example"], &["auth", "login", "--hostname"]] {
                assert!(t.token(args).unwrap_err().contains(&format!("only signs in to {host}")), "{args:?}");
            }
            // What hanko cannot do the same way, never with the value.
            for args in [
                &["auth", "login", other_piped][..],
                &["auth", "login", "--insecure-storage"],
                &["auth", "logout", "--web"],
                &["auth", "login", "--token", "secret"],
                &["auth", "login", "--token=secret"],
                &["auth", "login", "-tsecret"],
                &["auth", "login", "secret"],
                &["auth", "logout", "--user", "secret"],
                &["auth", "logout", piped],
            ] {
                let said = t.token(args).unwrap_err();
                assert!(said.contains(&format!("Please use: {} auth {}", forge.cli(), args[1])) && !said.contains("secret"), "{args:?}: {said}");
            }
            assert_eq!(t.token(&["auth", "login", "--help"]), Ok(None));
            assert_eq!(t.ask(&["auth", "login", "--web"], ""), hanko(&["login", "a", "--open"]));
            assert_eq!(t.ask(&["auth", "login", piped, "--git-protocol", "https"], ""), hanko(&["login", "a", "--token-stdin", "--git-protocol=https"]));
            assert_eq!(t.ask(&["auth", "login", "--git-protocol=ssh"], ""), hanko(&["login", "a", "--open", "--git-protocol=ssh"]));
            for args in [&["auth", "login", "--git-protocol", "secret"][..], &["auth", "login", "--git-protocol"], &["auth", "login", "--web", piped]] {
                assert!(!t.token(args).unwrap_err().contains("secret"), "{args:?}");
            }
            // The folder is for the other tool.
            let call = Call { forge, base: t.base.path(), folder: Some(Folder { id: "a".into(), server: None }), token: Ok(None), args: vec!["auth".into(), "login".into()], var: &|_| String::new() };
            assert!(call.next(&mut &b""[..]).unwrap_err().1.contains("hanko edit FOLDER"));
            for verb in ["login", "logout"] {
                let outside = Test { outside: true, ..Test::signed_out(forge, host) };
                assert!(outside.token(&["auth", verb]).unwrap_err().contains(if verb == "login" { "per folder only" } else { "hanko global logout" }));
            }
        }
        // A token in stdin can be for the server that the terminal names.
        for (forge, host, var, piped) in [(Forge::Github, "github.com", "GH_HOST", "--with-token"), (Forge::Gitlab, HOST, "GITLAB_HOST", "--stdin")] {
            let t = Test { vars: vec![(var, "https://evil.example/")], ..Test::new(forge, host) };
            assert!(t.token(&["auth", "login", piped]).unwrap_err().contains("only signs in to"));
            assert_eq!(t.ask(&["auth", "login"], ""), hanko(&["login", "a", "--open"]));
        }
        let t = Test { vars: vec![("GITLAB_HOST", "https://git.x")], ..Test::new(Forge::Gitlab, HOST) };
        assert_eq!(t.ask(&["auth", "login", "--stdin"], ""), hanko(&["login", "a", "--token-stdin"]));
    }

    #[test]
    fn more_permissions_for_gh() {
        let t = Test::new(Forge::Github, "github.com");
        let login = |more: &str| Ok(Next::Hanko(["login", "a", "--open", more].map(String::from).to_vec()));
        assert_eq!(t.ask(&["auth", "login", "-w", "-s", "workflow,read:project", "--scopes=gist"], ""), login("--scopes=workflow,read:project,gist"));
        for bad in [&["auth", "login", "--scopes", "ghp_Secret1"][..], &["auth", "login", "-s", "a&x=y"], &["auth", "login", "-s"], &["auth", "login", "--with-token", "-s", "gist"]] {
            let said = t.token(bad).unwrap_err();
            assert!(!said.contains("Secret") && !said.contains("a&x"), "{bad:?}: {said}");
        }
        for t in [t, Test::signed_out(Forge::Github, "github.com")] {
            assert!(t.token(&["auth", "refresh", "-h", "github.com", "-s", "read:project"]).unwrap_err().ends_with("gh auth login --scopes read:project"));
            assert!(t.token(&["auth", "refresh", "-s", "ghp_Secret1"]).unwrap_err().ends_with(": gh auth login"));
            assert!(t.token(&["auth", "switch", "--user", "x"]).unwrap_err().contains("one account"));
            assert!(t.token(&["auth", "refresh", "--help"]).is_ok());
        }
        // Outside the folders, gh says that nobody is signed in.
        assert!(Test { outside: true, ..Test::signed_out(Forge::Github, "github.com") }.token(&["auth", "refresh"]).is_ok());
    }

    #[test]
    fn a_locked_keychain_lets_no_other_token_in() {
        for (forge, var) in [(Forge::Github, "GH_TOKEN"), (Forge::Gitlab, "GITLAB_TOKEN")] {
            let t = Test { token: Err("locked".into()), vars: vec![(var, "terminal")], ..Test::new(forge, "github.com") };
            let Ok(Next::Start(env)) = t.ask(&["pr", "list"], "") else { panic!() };
            assert!(env.contains(&(var, None)), "{env:?}");
            assert!(t.token(&["auth", "git-credential", "get"]).is_err());
        }
    }

    #[test]
    fn gh_stops_at_addresses_without_https() {
        let t = Test::new(Forge::Github, "github.com");
        for bad in ["http://api.github.com/user", "HTTP://github.com/x", "https://github.com:8443/x", "https://me@api.github.com:80", "{branch}://api.github.com/user", "https://api.github.com:{branch}/x"] {
            // gh also finds the command behind options.
            for before in [&["api", "-X", "GET"][..], &["--method=GET", "api"], &["-XGET", "api"], &["-X", "GET", "api"], &["--method", "GET", "api"], &["-X", "--", "api"], &["", "api"]] {
                t.stops(&[before, &[bad]].concat());
            }
        }
        // For gh a server of GitHub, but without https. Any command.
        for bad in [&["pr", "view", "http://github.localhost/o/r/pull/1"][..], &["api", "https://github.localhost/user"], &["api", "user", "--hostname", "GitHub.localhost"], &["pr", "list", "--repo=github.localhost/o/r"],
            &["pr", "list", "-Rgithub.localhost/o/r"], &["repo", "clone", "git@github.localhost:o/r"], &["repo", "view", "https://me@api.github.localhost:80/o/r"], &["pr", "list", "-R", "gİthub.localhost/o/r"]] {
            t.stops(bad);
        }
        for fine in [&["issue", "create", "--body", "gh and http://github.localhost"][..], &["pr", "create", "--title", "api", "--body", "http://x.example"], &["-R", "o/r", "pr", "create", "--body", "http://x.example"], &["api", "user"],
            &["api", "https://api.github.com/user?x=a:b"], &["api", "https://api.github.com:443/user"], &["api", "x", "-f", "body=http://github.com"], &["pr", "view", "http://github.com/o/r/pull/1"]] {
            t.starts(fine);
        }
        for name in ["GH_HOST", "GH_REPO"] {
            Test { vars: vec![(name, "github.localhost")], ..Test::new(Forge::Github, "github.com") }.stops(&["api", "user"]);
        }
    }

    #[test]
    fn gh_aliases_hide_no_address() {
        let t = Test::new(Forge::Github, "github.com");
        t.write("config.yml", "version: 1\naliases:\n    co: pr checkout\n    me: api http://api.github.com/user\n    x: api\n    y: x\n    z: api $1://api.github.com/user\n    l: api https://github.localhost/user\n    long: |-\n        api http://api.github.com/user\n    sh: '!gh api http://x'\npager: less\n");
        for bad in [&["me"][..], &["-X", "alias", "me"], &["x", "http://api.github.com/user"], &["y", "http://api.github.com/user"], &["z", "https"], &["l"], &["long"]] {
            t.stops(bad);
        }
        for fine in [&["alias", "delete", "me"][..], &["co", "1"], &["x", "user"], &["sh"], &["api", "user"]] {
            t.starts(fine);
        }
    }

    #[test]
    fn gh_stops_at_settings_that_lead_elsewhere() {
        let t = Test::new(Forge::Github, "github.com");
        for bad in ["api_host: evil.example", "http_unix_socket: /tmp/x", "\"http_unix_socket\" : '/tmp/x'", "http_unix_socket:\n  /tmp/x", "http_unix_socket: |\n    /tmp/x"] {
            t.write("config.yml", &format!("git_protocol: ssh\n{bad}\n"));
            for args in [&["api", "user"][..], &["-X", "config", "api", "user"], &["pr", "list"]] {
                t.stops(args);
            }
            // Has to work, to put it right, and needs no token.
            assert_eq!(t.token(&["config", "set", "api_host", ""]), Ok(None), "{bad}");
        }
        // The user chose these programs.
        t.write("config.yml", "pager: sh -c 'less'\neditor: /tmp/vim\nbrowser: firefox\n");
        t.starts(&["pr", "list"]);
        t.write("config.yml", "# a note\nversion: 1\ngit_protocol: ssh\neditor:\npager: less -R # mine\naliases:\n    pager: api\n    'a b': |\n        pr list\n        --web\nhttp_unix_socket:\nbrowser: \"\"\n");
        t.starts(&["pr", "list"]);
        t.write("hosts.yml", "github.com:\n    api_host: evil.example\n");
        assert!(t.token(&["pr", "list"]).unwrap_err().contains("gh config set api_host \"\" --host github.com"));
    }

    #[test]
    fn gh_auth_token_is_only_that_of_the_folder() {
        for (args, gh_host) in [(&[][..], ""), (&["--hostname", "github.com"], ""), (&["-h", "GitHub.com"], "ghe.corp"), (&["-hgithub.com"], ""), (&[], "github.com")] {
            Test { vars: vec![("GH_HOST", gh_host)], ..Test::new(Forge::Github, "github.com") }.starts(&[&["auth", "token"], args].concat());
        }
        for (args, gh_host) in [(&["--hostname", "ghe.corp"][..], ""), (&["--hostname=ghe.corp"], ""), (&["-h", "ghe.corp"], ""), (&["-hghe.corp"], ""), (&["-h=ghe.corp"], ""), (&[], "ghe.corp"),
            (&["-h", "github.com", "-h", "ghe.corp"], ""), (&["--hostname", ""], "ghe.corp"), (&["--user", "eve"], ""), (&["-ueve"], "")] {
            Test { vars: vec![("GH_HOST", gh_host)], ..Test::new(Forge::Github, "github.com") }.stops(&[&["auth", "token"], args].concat());
        }
        // Not signed in: gh would show a global token from the keychain.
        let t = Test::signed_out(Forge::Github, "github.com");
        for args in [&["auth", "token"][..], &["auth", "--hostname=github.com", "token"], &["auth", "-h", "github.com", "git-credential", "get"]] {
            assert!(t.token(args).unwrap_err().contains("not signed in here"), "{args:?}");
        }
        assert_eq!(t.token(&["pr", "list"]), Ok(None));
        t.write("hosts.yml", "github.com:\n    users:\n        x:\n    user: x\n");
        t.stops(&["pr", "list"]);
    }

    #[test]
    fn git_gets_the_token_for_the_folders_server_only() {
        let ask = |t: &Test, q: &str| t.ask(&["auth", "git-credential", "get"], q);
        for (forge, host, asked, user) in [(Forge::Github, "github.com", "github.com", "x-access-token"), (Forge::Github, "github.com", "GitHub.com:443", "x-access-token"), (Forge::Github, "github.com", "gist.github.com", "x-access-token"),
            (Forge::Github, "acme.ghe.com", "acme.ghe.com", "x-access-token"), (Forge::Gitlab, HOST, HOST, "oauth2")] {
            let t = Test::new(forge, host);
            let answer = Ok(Next::Answer(format!("username={user}\npassword=tok\n")));
            assert_eq!(ask(&t, &format!("protocol=https\nhost={asked}\nwwwauth[]=Basic realm=\"$HOME `id`\"\nusername=max\n\n")), answer);
            for verb in ["store", "erase"] {
                assert_eq!(t.ask(&["auth", "git-credential", verb], &format!("protocol=https\nhost={asked}\npassword=tok\n\n")), Ok(Next::Ignore));
            }
        }
        let t = Test::new(Forge::Github, "github.com");
        for bad in ["host=evil.example", "host=evil.example/@github.com", "host=github.com\nhost=evil.example", "host=github.com\rx", "host=github.com:80", "host=acme.ghe.com", "protocol=http\nhost=github.com", "host=github.com\nprotocol=http", "url=https://evil.example/o/r", ""] {
            assert_eq!(ask(&t, &format!("protocol=https\n{bad}")), Err(Stop(1, String::new())), "{bad:?}");
        }
        assert!(ask(&t, "host=github.com\n").is_err() && ask(&Test::new(Forge::Gitlab, HOST), "protocol=https\nhost=gist.git.x\n").is_err());
        // Set up with an earlier version: that token must not go to GitHub's cloud.
        assert!(Test::new(Forge::Github, "git.firma.de").token(&["pr", "list"]).unwrap_err().contains("GitHub Enterprise Server"));
    }

    #[test]
    fn docker_gets_the_token_for_the_folders_registries_only() {
        let get = ["auth", "docker-helper", "get"];
        let t = Test::new(Forge::Gitlab, HOST);
        let answer = |registry: &str| Ok(Next::Answer(format!("{{\"Secret\":\"tok\",\"ServerURL\":\"{registry}\",\"Username\":\"oauth2\"}}\n")));
        let none = |t: &Test, registry: &str| {
            let said = t.ask(&get, registry);
            assert!(matches!(&said, Ok(Next::NoneForDocker(why)) if !why.contains("tok\"") && !why.contains('\n')), "{registry}: {said:?}");
        };
        for registry in ["git.x", "git.x:443", "registry.git.x"] {
            assert_eq!(t.ask(&get, &format!("{registry}\n")), answer(registry));
        }
        for registry in ["", "gitlab.com", "registry.gitlab.com", "evil.git.x", "registry.git.x.evil", "registry.git.x@evil", "git.x:80", "http://git.x", "git.x\nevil"] {
            none(&t, registry);
        }
        // The user's own list counts instead, but not that of another server.
        t.write("config.yml", "hosts:\n    evil.x:\n        container_registry_domains: reg.evil\n    git.x:\n        container_registry_domains: \"git.x:5050, reg.x\"\n        git_protocol: ssh\n");
        assert_eq!((t.ask(&get, "git.x:5050"), t.ask(&get, "reg.x")), (answer("git.x:5050"), answer("reg.x")));
        for registry in ["reg.evil", "registry.git.x", "git.x:5050, reg.x"] {
            none(&t, registry);
        }
        for t in [Test::signed_out(Forge::Gitlab, HOST), Test { token: Err("locked".into()), ..Test::new(Forge::Gitlab, HOST) }, Test { outside: true, vars: vec![("GITLAB_TOKEN", "mine")], ..Test::signed_out(Forge::Gitlab, HOST) }] {
            none(&t, "git.x");
        }
        // The rest is up to glab. It refuses these.
        t.starts(&["auth", "docker-helper", "store"]);
    }

    #[test]
    fn nothing_goes_out_without_https() {
        let proxies = |vars: &[(&str, &str)]| https_only(&|n| vars.iter().find(|(v, _)| *v == n).map(|(_, v)| v.to_string()).unwrap_or_default())[1].1.clone().unwrap().into_string().unwrap();
        assert_eq!(proxies(&[]), "hanko.invalid");
        assert_eq!(proxies(&[("NO_PROXY", "*")]), "hanko.invalid");
        assert_eq!(proxies(&[("HTTPS_PROXY", "p"), ("NO_PROXY", "a.x,.localhost, LOCALHOST,b.x")]), "a.x,b.x");
        assert_eq!(proxies(&[("https_proxy", "p"), ("no_proxy", "localhost")]), "hanko.invalid");
    }

    /// A repo's own glab configuration could name another server or program for the token.
    #[test]
    fn only_harmless_settings_of_a_repo_count() {
        for (text, ok) in [
            ("", true),
            ("# mine\ngit_protocol: ssh\n\nremote_alias: origin\n", true),
            ("hosts:\n  git.x:\n    api_host: evil.example\n", false),
            ("browser: /tmp/x\n", false),
            ("git_protocol: ssh\n\"h\\x6fsts\": {git.x: {api_host: evil.example}}\n", false),
            ("{hosts: {git.x: {api_host: evil.example}}}", false),
            ("# a\rhosts: {git.x: {api_host: evil.example}}\n", false),
            ("# a\u{85}hosts: {git.x: {api_host: evil.example}}\n", false),
            ("# a\u{2028}hosts: {git.x: {api_host: evil.example}}\n", false),
            ("git_protocol: ssh\0\nhosts: {}\n", false),
        ] {
            assert_eq!(is_harmless(text), ok, "{text:?}");
        }
    }
}
