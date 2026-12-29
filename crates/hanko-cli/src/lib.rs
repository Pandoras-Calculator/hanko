//! The `hanko` command: everything the window (`hanko app`) does, from the terminal. Both run on
//! [`hanko_core::Hanko`] and share one data folder, so a folder set up here shows up in the
//! window and the other way round.

use clap::{Args, Parser, Subcommand, ValueEnum};
use hanko_core::checks::Level;
use hanko_core::cliscope;
use hanko_core::forge::{self, AuthStatus, Forge};
use hanko_core::proc::{one_line, short};
use hanko_core::paths::{command_arg, leaf, shell_arg};
use hanko_core::profiles::{short_name, validate_host, Profile, TOO_LARGE};
use hanko_core::reuse::LoginSource;
use hanko_core::setup::{NewLogin, SetUp};
use hanko_core::update::{self, Homebrew, Update};
use hanko_core::{Hanko, ProfileView};
use serde_json::json;
use std::ffi::OsString;
use std::io::{IsTerminal, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// Most characters of a name, email or key from a file in the text output.
const MAX_VALUE: usize = 200;

const ABOUT: &str = "The right Git identity in every folder: name, email, SSH key and glab/gh sign-in, \
depending on where you work. Writes includeIf rules to ~/.gitconfig.";

const AFTER: &str = "Examples:
  hanko                                    Overview of all folders
  hanko add ~/code/work --email you@work.example --new-key --gitlab gitlab.work.example
  hanko login work                         Enter the glab/gh token of this folder
  hanko which                              Which identity applies here?
  hanko check                              Does everything work in this folder?
  hanko shell install                      glab/gh (and hanko) per folder in the terminal
  hanko app                                Open the app in a window
  hanko upgrade                            Update to the newest version

Exit codes: 0 success, 1 error or failed check, 2 wrong usage";

#[derive(Parser)]
#[command(name = "hanko", version, about = ABOUT, after_help = AFTER, disable_help_subcommand = true)]
struct Cli {
    /// Machine-readable output (JSON), errors included
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Overview: all folders with identity, SSH key and sign-in (default)
    Status {
        /// Do not ask glab/gh for the sign-in status (faster)
        #[arg(long)]
        offline: bool,
    },
    /// All folders hanko manages
    #[command(visible_alias = "ls")]
    List,
    /// Which identity applies in this folder? (default: current folder)
    Which {
        /// The folder or repo to ask about
        path: Option<PathBuf>,
    },
    /// Set up a folder and activate it
    Add(AddArgs),
    /// Change a folder
    Edit(EditArgs),
    /// Write the rule of a folder to ~/.gitconfig
    Activate {
        /// Short name or path of the folder
        folder: String,
    },
    /// Remove a folder from hanko (SSH keys stay)
    #[command(visible_alias = "rm")]
    Remove {
        /// Short name or path of the folder
        folder: String,
        /// Do not ask for confirmation
        #[arg(short, long)]
        yes: bool,
    },
    /// Give another folder the same identity and sign-in, such as a mate companion
    ///
    /// Without arguments: show all mate companions and their folder. hanko links the clear cases itself.
    /// Worktrees do not need this, the folder of their main repo applies to them.
    Link {
        /// Short name or path of the folder
        #[arg(requires = "path")]
        folder: Option<String>,
        /// The other folder; applies to all Git repos inside
        path: Option<PathBuf>,
    },
    /// Unlink a folder linked with `hanko link`
    Unlink {
        /// The linked folder
        path: PathBuf,
    },
    /// Sign in to glab/gh for this folder (asks for the token)
    Login {
        /// Short name or path of the folder
        folder: String,
        /// Read the token from stdin, for example from a password manager
        #[arg(long)]
        token_stdin: bool,
        /// First open the page for creating a token
        #[arg(long)]
        open: bool,
        /// More permissions to fill in on that page, for example `workflow,read:project`
        #[arg(long, value_name = "LIST", conflicts_with = "token_stdin")]
        scopes: Option<String>,
        /// What gh or glab uses for Git, for example to clone (default: ssh, or what is set already)
        #[arg(long, value_name = "PROTOCOL", value_parser = ["ssh", "https"])]
        git_protocol: Option<String>,
        /// Reuse a sign-in instead of a new token: a folder, `global` or `global:ACCOUNT`
        #[arg(long, value_name = "SOURCE", conflicts_with_all = ["token_stdin", "open", "scopes", "git_protocol"])]
        from: Option<String>,
    },
    /// Sign out of glab/gh for this folder
    Logout {
        /// Short name or path of the folder
        folder: String,
    },
    /// Check that commits, SSH and sign-in really work in this folder (default: the one you are in)
    #[command(visible_alias = "doctor")]
    Check {
        /// Short name or path of the folder
        folder: Option<String>,
        /// All folders
        #[arg(long, conflicts_with = "folder")]
        all: bool,
    },
    /// Show, create or copy the public key of a folder (default: the one you are in)
    Key {
        /// Short name or path of the folder
        folder: Option<String>,
        /// Create the key (at the path set for the folder)
        #[arg(long)]
        generate: bool,
        /// Copy to the clipboard
        #[arg(long)]
        copy: bool,
    },
    /// All rules in ~/.gitconfig, including those you set up by hand
    Rules,
    /// Take over a rule you set up by hand (folder or condition)
    Adopt {
        /// The folder or condition, as `hanko rules` shows it
        rule: String,
    },
    /// Default identity and global glab/gh sign-ins (apply outside all folders)
    Global {
        #[command(subcommand)]
        action: Option<GlobalCmd>,
    },
    /// glab and gh per folder in the terminal (wrappers plus links in ~/.local/bin)
    Shell {
        #[command(subcommand)]
        action: Option<ShellCmd>,
    },
    /// Update hanko to the newest version (through Homebrew)
    #[command(visible_alias = "update")]
    Upgrade {
        /// Only look, install nothing
        #[arg(long)]
        check: bool,
    },
    /// Undo everything hanko changed (SSH keys and backups stay)
    Uninstall {
        /// Do not ask for confirmation
        #[arg(short, long)]
        yes: bool,
    },
    /// Open the app in a window
    App {
        /// Keep running in the terminal until the window is closed (shows error messages)
        #[arg(long)]
        foreground: bool,
    },
}

#[derive(Subcommand)]
enum GlobalCmd {
    /// Set the default identity
    Set {
        /// Name in commits
        #[arg(long)]
        name: String,
        /// Email in commits
        #[arg(long)]
        email: String,
    },
    /// Remove a global sign-in
    Logout {
        /// Which kind of server
        forge: ForgeArg,
        /// The server, for example gitlab.com
        host: String,
    },
}

#[derive(Subcommand)]
enum ShellCmd {
    /// Show whether glab and gh are set up per folder (default)
    Status,
    /// Set up glab and gh per folder
    Install {
        /// Also write a PATH line to the startup files of zsh and bash (with a backup), if ~/.local/bin does not come first
        #[arg(long)]
        shell_files: bool,
    },
    /// Remove the wrappers and links again
    Remove,
    /// Bring existing wrappers up to this version (after `hanko upgrade`)
    #[command(hide = true)]
    Refresh,
    /// Look for a newer version, at most once a day (the wrappers in this data folder start it in the background)
    #[command(hide = true)]
    Look {
        /// The data folder of the wrapper
        base: PathBuf,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum ForgeArg {
    Gitlab,
    Github,
}

impl From<ForgeArg> for Forge {
    fn from(f: ForgeArg) -> Self {
        match f {
            ForgeArg::Gitlab => Forge::Gitlab,
            ForgeArg::Github => Forge::Github,
        }
    }
}

#[derive(Args)]
struct AddArgs {
    /// The folder; applies to all Git repos inside
    dir: PathBuf,
    /// Email in commits
    #[arg(long)]
    email: String,
    /// Name in commits (default: your default identity)
    #[arg(long)]
    name: Option<String>,
    /// Short name in hanko (default: name of the folder)
    #[arg(long)]
    short: Option<String>,
    /// Use an existing SSH key
    #[arg(long, conflicts_with = "new_key")]
    ssh_key: Option<String>,
    /// Create a new SSH key (~/.ssh/id_ed25519_<short name>)
    #[arg(long)]
    new_key: bool,
    /// glab sign-in for this folder, on this server (default: gitlab.com)
    #[arg(long, value_name = "HOST", num_args = 0..=1, default_missing_value = "gitlab.com", conflicts_with = "github")]
    gitlab: Option<String>,
    /// gh sign-in for this folder (default: github.com)
    #[arg(long, value_name = "HOST", num_args = 0..=1, default_missing_value = "github.com")]
    github: Option<String>,
    /// Reuse a sign-in: a folder, `global` or `global:ACCOUNT` (same server; `global` needs --gitlab/--github)
    #[arg(long, value_name = "SOURCE")]
    login_from: Option<String>,
    /// Only create it, do not write the rule to ~/.gitconfig yet
    #[arg(long)]
    no_activate: bool,
}

#[derive(Args)]
struct EditArgs {
    /// Short name or path of the folder
    folder: String,
    /// Name in commits
    #[arg(long)]
    name: Option<String>,
    /// Email in commits
    #[arg(long)]
    email: Option<String>,
    /// Short name in hanko
    #[arg(long)]
    short: Option<String>,
    /// Another folder
    #[arg(long)]
    dir: Option<PathBuf>,
    /// Use this SSH key
    #[arg(long, conflicts_with_all = ["no_ssh_key", "new_key"])]
    ssh_key: Option<String>,
    /// Create a new SSH key (~/.ssh/id_ed25519_<short name>)
    #[arg(long, conflicts_with = "no_ssh_key")]
    new_key: bool,
    /// No SSH key of its own any more
    #[arg(long)]
    no_ssh_key: bool,
    /// glab sign-in for this folder, on this server (default: gitlab.com)
    #[arg(long, value_name = "HOST", num_args = 0..=1, default_missing_value = "gitlab.com", conflicts_with_all = ["github", "no_login"])]
    gitlab: Option<String>,
    /// gh sign-in for this folder (default: github.com)
    #[arg(long, value_name = "HOST", num_args = 0..=1, default_missing_value = "github.com", conflicts_with = "no_login")]
    github: Option<String>,
    /// No glab/gh sign-in for this folder any more
    #[arg(long)]
    no_login: bool,
}

/// Runs the command line `args` (program name first) and returns the exit code: 0 for success, 1 for
/// an error, 2 for wrong usage. `window` opens the window and returns
/// when it is closed; `None` in a build without it.
pub fn run(args: impl IntoIterator<Item = OsString>, window: Option<fn() -> Result<(), String>>) -> i32 {
    let mut args: Vec<OsString> = args.into_iter().collect();
    // The wrappers: `hanko shell run DATA-FOLDER gh …`. Before clap, because everything after it belongs to gh or glab.
    if let [_, shell, run, base, tool, rest @ ..] = args.as_slice()
        && shell == "shell"
        && run == "run"
    {
        return hanko_core::run_tool(Path::new(base), tool, rest);
    }
    // `hanko help add`, as in git, gh and brew. Not a command of its own in the list.
    if args.get(1).is_some_and(|a| a == "help") {
        args.remove(1);
        args.push("--help".into());
    }
    let cli = match Cli::try_parse_from(&args) {
        Ok(cli) => cli,
        Err(e) => {
            // `--help` and `--version` are not errors. After a wrong flag, nobody has read `--json` yet.
            if e.use_stderr() && args.iter().skip(1).take_while(|a| *a != "--").any(|a| a == "--json") {
                eprintln!("{}", error_json(&usage_error(&e.to_string())));
            } else {
                let _ = e.print();
            }
            return if e.use_stderr() { 2 } else { 0 };
        }
    };
    let out = Out::new(cli.json);
    if !matches!(cli.command, Some(Cmd::App { .. })) {
        stop_without_a_reader();
    }
    let result = match cli.command.unwrap_or(Cmd::Status { offline: false }) {
        Cmd::App { foreground } => open_window(window, foreground),
        cmd => Hanko::open().and_then(|h| {
            // The overview shows the result; the others may have just made it possible, or were canceled.
            let (before, after) = match cmd {
                // Scripts poll `--json`: that only reads.
                Cmd::Status { .. } => (!out.json, false),
                Cmd::Add(_) | Cmd::Edit(_) | Cmd::Remove { .. } | Cmd::Activate { .. } | Cmd::Adopt { .. } | Cmd::Shell { action: Some(ShellCmd::Install { .. }) } => (false, true),
                _ => (false, false),
            };
            let by_itself = || {
                // No reason to stop: the old ones still work, and `hanko shell install` shows the error.
                let _ = h.renew_wrappers();
                sync_companions(&h, &out);
            };
            if before {
                by_itself();
            }
            dispatch(&h, &out, cmd)?;
            if after {
                by_itself();
            }
            Ok(())
        }),
    };
    match result {
        Ok(()) => 0,
        Err(e) => {
            // May quote a server or another tool.
            let e = hanko_core::proc::strip_ansi(&e);
            if out.json {
                // On stderr: stdout holds the result, which some commands have even if they fail.
                eprintln!("{}", error_json(&e));
                return 1;
            }
            // First line is the message, the rest (if any) details, as in the app's error panel.
            let (msg, details) = match (e.find('\n'), e.find(forge::DETAILS)) {
                (Some(line), marker) if marker != Some(line) => (&e[..line], &e[line..]),
                (_, Some(marker)) => (&e[..marker], &e[marker..]),
                _ => (&e[..], ""),
            };
            eprintln!("{} {msg}", out.paint("31;1", "Error:"));
            if !details.trim().is_empty() {
                eprintln!("{}", out.paint("2", &error_body(details)));
            }
            1
        }
    }
}

/// `hanko | head` closes the output early. Rust takes that for a crash and says so at length; other
/// tools just stop, with the exit code of SIGPIPE. Not the signal itself: hanko writes to tools it
/// starts, and one that ends early must not end hanko.
fn stop_without_a_reader() {
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let text = info.payload().downcast_ref::<String>().map_or("", String::as_str);
        if text.starts_with("failed printing to std") && text.contains("(os error 32)") {
            std::process::exit(128 + 13);
        }
        usual(info);
    }));
}

fn dispatch(h: &Hanko, out: &Out, cmd: Cmd) -> Result<(), String> {
    match cmd {
        Cmd::Status { offline } => status(h, out, offline),
        Cmd::List => list(h, out),
        Cmd::Which { path } => which(h, out, path),
        Cmd::Add(a) => add(h, out, a),
        Cmd::Edit(a) => edit(h, out, a),
        Cmd::Activate { folder } => {
            let p = h.find(&folder)?;
            let r = h.apply(&p.id)?;
            out.json_or(&r, || {
                println!("{} “{}” is active: commits in {} are made as {} <{}>", out.ok(), p.name, p.directory, p.git_user_name, p.git_user_email);
                backups(out, [&r.backup, &r.file_backup]);
                warn(out, r.warning.as_deref());
                warn(out, h.own_emails(&p).as_deref());
                warn(out, h.config_unread().as_deref());
            })
        }
        Cmd::Remove { folder, yes } => {
            let p = h.find(&folder)?;
            let after = match &p.config_file {
                Some(f) => format!("An active rule with {f} goes back to your part of ~/.gitconfig."),
                None => "Repos inside then use what applies without this folder (usually your default identity).".to_string(),
            };
            let linked = if p.linked.is_empty() { String::new() } else { format!(" {} will also lose the identity and sign-in of this folder.", p.linked.join(", ")) };
            if !yes && out.json {
                return Err("--json needs --yes here".into());
            }
            if !yes && !confirm(&format!("Remove “{}” ({}) from hanko? {after}{linked}", p.name, p.directory))? {
                return Err("Canceled. Nothing was changed.".into());
            }
            let r = h.delete_profile(&p.id)?;
            out.json_or(&r, || {
                println!("{} Removed “{}”", out.ok(), p.name);
                if r.restored {
                    println!("  The folder uses your own rule with {} again", p.config_file.as_deref().unwrap_or("?"));
                }
                if let Some(b) = &r.backup {
                    println!("  Its identity file had settings of your own. Backup: {b}");
                }
                warn(out, r.warning.as_deref());
            })
        }
        Cmd::Link { folder: Some(folder), path: Some(path) } => {
            let p = h.find(&folder)?;
            let before = p.linked.clone();
            let r = h.link(&p.id, &path)?;
            out.json_or(&r, || {
                let p = &r.profile.profile;
                match p.linked.iter().find(|d| !before.contains(d)) {
                    Some(dir) => println!("{} {dir} now belongs to “{}”", out.ok(), p.name),
                    None => println!("{} Stays with “{}”, even if your folders change", out.ok(), p.name),
                }
                if r.profile.applied {
                    println!("  Commits in repos inside are made as {} <{}>", p.git_user_name, p.git_user_email);
                } else {
                    println!("  Not active yet. Run `hanko activate {}`", p.name);
                }
                warn(out, r.warning.as_deref());
            })
        }
        Cmd::Link { .. } => companions(h, out),
        Cmd::Unlink { path } => {
            let r = h.unlink(&path)?;
            out.json_or(&r, || {
                match &r.folder {
                    Some(f) => println!("{} {} no longer belongs to “{f}”", out.ok(), r.path),
                    None => println!("{} hanko no longer links {} by itself", out.ok(), r.path),
                }
            })
        }
        Cmd::Login { folder, from: Some(from), .. } => {
            let p = h.find(&folder)?;
            let r = h.login_from(&p.id, &login_source(h, &from)?.0)?;
            out.json_or(&r, || logged_in(out, &p, &r))
        }
        Cmd::Login { folder, token_stdin, open, scopes, git_protocol, .. } => login(h, out, &folder, token_stdin, open, scopes.as_deref().unwrap_or(""), git_protocol.as_deref()),
        Cmd::Logout { folder } => {
            let p = h.find(&folder)?;
            let r = h.logout(&p.id)?;
            out.json_or(&r, || {
                println!("{} “{}” is signed out of {}", out.ok(), p.name, r.status.host);
                warn(out, r.warning.as_deref());
            })
        }
        Cmd::Check { all: true, .. } => check_all(h, out),
        Cmd::Check { folder, .. } => check(h, out, folder.as_deref()),
        Cmd::Key { folder, generate, copy } => {
            let p = folder_or_here(h, folder.as_deref(), "key")?;
            let key = if generate {
                h.generate_ssh_key(&p.id)?
            } else if copy {
                h.copy_public_key(&p.id)?
            } else {
                h.public_key(&p.id)?
            };
            if generate && copy {
                h.copy_public_key(&p.id)?;
            }
            out.json_or(&json!({ "folder": p.name, "path": p.ssh_key_path, "publicKey": key.trim() }), || {
                if folder.is_none() {
                    eprintln!("{}", out.paint("2", &format!("Folder “{}”", p.name)));
                }
                if generate {
                    eprintln!("{} Created key: {}", out.ok(), p.ssh_key_path.as_deref().unwrap_or("?"));
                }
                if copy {
                    eprintln!("{} Copied public key", out.ok());
                }
                println!("{}", key.trim());
                if generate {
                    eprintln!("{}", out.paint("2", &hint_ssh(&p)));
                    eprintln!("{}", out.paint("2", &hint_passphrase(p.ssh_key_path.as_deref().unwrap_or("?"))));
                }
            })
        }
        Cmd::Rules => rules(h, out),
        Cmd::Adopt { rule } => {
            let o = h.overview()?;
            // Also `gitdir/i:`, which hanko cannot take over: to say why instead of denying it.
            let dir_of = |r: &hanko_core::native::Rule| r.directory.clone().or_else(|| hanko_core::native::rule_dir(&r.condition, &h.home));
            let named = |r: &&hanko_core::native::Rule| !r.managed && (r.condition == rule || dir_of(r).is_some_and(|d| h.is_same_dir(Path::new(&rule), &d)));
            let mut all: Vec<_> = o.rules.iter().filter(named).collect();
            // The overview shows such a folder by its last part.
            if all.is_empty() {
                all = o.rules.iter().filter(|r| !r.managed && dir_of(r).is_some_and(|d| leaf(&d) == rule)).collect();
                if all.iter().any(|r| r.adoptable) {
                    all.retain(|r| r.adoptable);
                }
                let dirs: Vec<String> = all.iter().filter_map(|r| dir_of(r)).collect();
                if dirs.iter().any(|d| !h.is_same_dir(Path::new(&dirs[0]), d)) {
                    let commands: Vec<String> = dirs.iter().map(|d| format!("hanko adopt {}", shell_arg(d))).collect();
                    return Err(format!("You set up several folders called “{}” by hand\nPlease choose one:\n{}", one_line(&rule), commands.join("\n")));
                }
            }
            let found = all.iter().find(|r| r.adoptable).or(all.first()).ok_or_else(|| format!("No rule set up by hand for “{}”. `hanko rules` lists all rules.", one_line(&rule)))?;
            if !found.adoptable {
                return Err(format!("hanko cannot take over the rule {}\n{}", found.condition, found.notes.join("\n")));
            }
            let r = h.adopt_rule(&found.condition)?;
            out.json_or(&r, || {
                println!("{} Took over “{}”: hanko now manages the rule, the file {} stays where it is", out.ok(), r.profile.profile.name, found.file);
                backups(out, [&r.backup]);
            })
        }
        Cmd::Global { action } => global(h, out, action),
        Cmd::Shell { action: Some(ShellCmd::Refresh) } => h.refresh(),
        Cmd::Shell { action: Some(ShellCmd::Look { base }) } => {
            h.look_for_wrapper(&base);
            Ok(())
        }
        Cmd::Shell { action } => shell(h, out, action.unwrap_or(ShellCmd::Status)),
        Cmd::Upgrade { check } => upgrade(h, out, check),
        Cmd::Uninstall { yes } => uninstall(h, out, yes),
        Cmd::App { .. } => unreachable!("handled in run"),
    }
}

/// On stderr, so `--json` stays clean. Never fails the command it comes with.
fn sync_companions(h: &Hanko, out: &Out) {
    let r = match h.sync_companions() {
        Ok(r) => r,
        Err(e) => return eprintln!("{} Could not check mate companions: {}", out.dot(Level::Warn), one_line(&e)),
    };
    for c in r.assigned {
        eprintln!("{} mate companion {} now belongs to “{}” {}", out.ok(), c.path, c.folder, out.paint("2", &format!("(undo: hanko unlink {})", shell_arg(&c.path))));
    }
    for c in r.released {
        eprintln!("{} mate companion {} now fits several folders and uses your default identity again. Link it with", out.dot(Level::Warn), c.path);
        for f in c.candidates {
            eprintln!("  hanko link {f} {}", shell_arg(&c.path));
        }
    }
    for c in r.failed {
        eprintln!("{} Could not link mate companion {}: {}", out.dot(Level::Warn), c.path, one_line(&c.error.replacen('\n', ". ", 1)));
        eprintln!("  {}", out.paint("2", &format!("To stop trying: hanko unlink {}", shell_arg(&c.path))));
    }
}

/// All companions with their folder, or the command that assigns them.
fn companions(h: &Hanko, out: &Out) -> Result<(), String> {
    let found = h.companions()?;
    out.json_or(&found, || {
        if found.is_empty() {
            println!("No mate companions found.");
        }
        for c in &found {
            println!("{} {}", out.dot(if c.folder.is_some() { Level::Ok } else { Level::Warn }), c.path);
            match &c.folder {
                Some(f) => println!("  {}", out.paint("2", &format!("belongs to “{f}”"))),
                None => {
                    let why = if c.opted_out { "unlinked by you. Link it again with" } else { "in no folder. Link it with" };
                    println!("  {}", out.paint("33", why));
                    // Not clear by its server: every folder linking to it is a candidate.
                    let folders = c.suggested.as_ref().map_or(c.linked_from.clone(), |s| vec![s.clone()]);
                    for f in if folders.is_empty() { vec!["<folder>".to_string()] } else { folders } {
                        println!("  {}", out.paint("1", &format!("hanko link {f} {}", shell_arg(&c.path))));
                    }
                }
            }
        }
    })
}

/* ---------- overview ---------- */

fn auth_of(h: &Hanko, views: &[ProfileView], offline: bool) -> Vec<Option<Result<AuthStatus, String>>> {
    if offline {
        return views.iter().map(|_| None).collect();
    }
    std::thread::scope(|s| {
        let jobs: Vec<_> = views.iter().map(|v| v.profile.forge.is_some().then(|| s.spawn(|| h.auth_status(&v.profile.id)))).collect();
        jobs.into_iter().map(|j| j.map(|j| j.join().unwrap_or_else(|_| Err("The query crashed".into())))).collect()
    })
}

fn status(h: &Hanko, out: &Out, offline: bool) -> Result<(), String> {
    let views = h.profiles()?;
    let o = h.overview()?;
    // Only for someone reading along: scripts get neither the wait nor the request.
    let look = !out.json && !offline && std::io::stdout().is_terminal();
    let (auth, newer) = out.while_waiting("Asking glab and gh", || {
        std::thread::scope(|s| {
            let newer = look.then(|| s.spawn(|| update::hint(&h.data_dir)));
            (auth_of(h, &views, offline), newer.and_then(|j| j.join().ok().flatten()))
        })
    });
    let shell = h.wrapper_status();
    let handmade: Vec<_> = o.rules.iter().filter(|r| r.adoptable).collect();
    let unknown: Vec<_> = o.rules.iter().filter(|r| r.unknown).collect();

    if out.json {
        let folders: Vec<_> = views
            .iter()
            .zip(&auth)
            .map(|(v, a)| json!({ "folder": v, "auth": a.as_ref().and_then(|a| a.as_ref().ok()), "authError": a.as_ref().and_then(|a| a.as_ref().err()).map(|e| error_value(e)) }))
            .collect();
        return out.print_json(&json!({ "folders": folders, "handmade": handmade, "unknown": unknown, "global": o.global, "shell": shell, "security": update::is_unsafe(&h.data_dir), "blocked": cliscope::is_blocked(&h.data_dir) }));
    }

    for (v, a) in views.iter().zip(&auth) {
        if let Some(Ok(s)) = a {
            h.notice_sign_in(&v.profile.id, s);
        }
    }
    println!("{}  {}", out.seal(), out.paint("1", "Git identity per folder"));
    if let Some(why) = h.config_unread() {
        println!();
        warn(out, Some(&why));
    }
    if views.is_empty() && handmade.is_empty() && unknown.is_empty() {
        println!("\n  No folders yet. Set one up with:\n  {}", out.paint("1", "hanko add ~/code/work --email you@work.example"));
    }
    let width = views.iter().map(|v| v.profile.name.chars().count()).chain(handmade.iter().chain(&unknown).map(|r| leaf(r.directory.as_deref().unwrap_or("")).chars().count())).max().unwrap_or(0);
    for (v, a) in views.iter().zip(&auth) {
        let p = &v.profile;
        println!();
        let replaced_by = |dir: &str| o.rules.iter().find(|r| r.managed && r.directory.as_deref() == Some(dir)).and_then(|r| r.overridden_by.as_deref());
        let replaced = replaced_by(&p.directory);
        let state = if v.applied && v.exists && replaced.is_none() { out.dot(Level::Ok) } else { out.dot(Level::Warn) };
        println!("  {state} {}  {}", out.paint("1", &pad(&p.name, width)), out.paint("2", &p.directory));
        let indent = " ".repeat(width + 6);
        for d in &p.linked {
            println!("{indent}{}", out.paint("2", &also(h, p, d)));
            if let Some(by) = replaced_by(d) {
                println!("{indent}  {}", out.paint("33", &format!("Your own rule for {by} replaces it there")));
            }
        }
        if v.applied {
            println!("{indent}{} <{}>", p.git_user_name, p.git_user_email);
        } else {
            println!("{indent}{}", out.paint("33", &format!("Not active: your default settings apply here. Run `hanko activate {}`", p.name)));
        }
        if let Some(by) = replaced {
            println!("{indent}{}", out.paint("33", &format!("Your own rule for {by} replaces this. To see what to do: `hanko check {}`", p.name)));
        }
        if !v.exists {
            let text = match h.spelled_now(p) {
                Some(now) => format!("The folder is spelled {now} on the disk, so Git does not apply this. Run `hanko edit {} --dir {}`", p.name, shell_arg(&now)),
                None => format!("Folder not found. If you moved it: `hanko edit {} --dir PATH`", p.name),
            };
            println!("{indent}{}", out.paint("33", &text));
        }
        if let Some(real) = h.behind_link(p) {
            println!("{indent}{}", out.paint("33", &format!("This is a link to {}, and Git goes by the real folder. Run `hanko edit {} --dir {}`", one_line(&real), p.name, shell_arg(&real))));
        }
        match &p.ssh_key_path {
            Some(k) if key_missing(p) => println!("{indent}{} {k}: {}", out.dot(Level::Warn), hint_missing_key(p)),
            Some(k) => println!("{indent}{} {k}", out.dot(Level::Ok)),
            None => println!("{indent}{} {}", out.dot(Level::Skip), out.paint("2", "No SSH key of its own")),
        }
        if let (Some(f), Some(host)) = (p.forge, p.forge_host.as_deref()) {
            let line = match a {
                None => format!("{} {} · {host}", out.dot(Level::Skip), f.cli()),
                Some(Ok(st)) if st.authenticated => format!("{} {} · {host} as {}", out.dot(Level::Ok), f.cli(), st.user.as_deref().unwrap_or("?")),
                Some(Ok(st)) if st.unchecked() => format!("{} {} · {host}: could not check the sign-in", out.dot(Level::Warn), f.cli()),
                Some(Ok(st)) if st.refused => format!("{} {} · {host} no longer accepts the sign-in. Run `hanko login {}`", out.dot(Level::Fail), f.cli(), p.name),
                Some(Ok(_)) => format!("{} {} · {host}: not signed in. Run `hanko login {}`", out.dot(Level::Fail), f.cli(), p.name),
                Some(Err(e)) => format!("{} {} · {host}: {}", out.dot(Level::Warn), f.cli(), e.lines().next().unwrap_or("")),
            };
            println!("{indent}{line}");
        }
    }
    for r in &handmade {
        let id = r.identity.clone().unwrap_or_default();
        println!();
        println!(
            "  {} {}  {}  {}",
            out.dot(if r.overridden_by.is_some() { Level::Warn } else { Level::Ok }),
            out.paint("1", &pad(leaf(r.directory.as_deref().unwrap_or("")), width)),
            out.paint("2", r.directory.as_deref().unwrap_or("")),
            out.paint("3;2", "by hand")
        );
        let indent = " ".repeat(width + 6);
        // As git does: what the file does not set comes from the default identity.
        println!("{indent}{} <{}>", short(&id.name.or(o.global.name.clone()).unwrap_or_default(), MAX_VALUE), short(&id.email.unwrap_or_default(), MAX_VALUE));
        if let Some(by) = &r.overridden_by {
            println!("{indent}{}", out.paint("33", &format!("Has no effect right now: Git uses the identity of {by}, whose rule comes later")));
        }
        println!("{indent}{}", out.paint("2", &format!("Take over with `hanko adopt {}`", shell_arg(r.directory.as_deref().unwrap_or(&r.condition)))));
    }
    for r in &unknown {
        let dir = r.directory.as_deref().unwrap_or("");
        let id = r.identity.clone().unwrap_or_default();
        println!();
        println!("  {} {}  {}", out.dot(Level::Warn), out.paint("1", &pad(leaf(dir), width)), out.paint("2", dir));
        let indent = " ".repeat(width + 6);
        match &id.email {
            Some(email) => println!("{indent}{} <{}>", short(id.name.as_ref().or(o.global.name.as_ref()).map_or("", |n| n), MAX_VALUE), short(email, MAX_VALUE)),
            None if r.exists => println!("{indent}{}", out.paint("33", &format!("{} sets no email, so commits use your default one", r.file))),
            None => println!("{indent}{}", out.paint("33", &format!("Not active: {} is missing, so commits use your default identity", r.file))),
        }
        println!("{indent}{}", out.paint("33", "hanko's part of ~/.gitconfig has this folder, but hanko does not know it, for example on a new Mac. Set it up again:"));
        if let Some(by) = &r.overridden_by {
            println!("{indent}{}", out.paint("33", &format!("Has no effect right now: Git uses the identity of {by}, whose rule comes later")));
        }
        // It shares the file of a folder that hanko knows: a link is what it was.
        if let Some(v) = views.iter().find(|v| r.exists && v.profile_file == r.file) {
            println!("{indent}{}", out.paint("1", &format!("hanko link {} {}", v.profile.name, shell_arg(dir))));
            continue;
        }
        let short = r.short_name.as_ref().filter(|n| short_name(leaf(dir)).as_ref() != Some(n)).map_or(String::new(), |n| format!(" --short {n}"));
        let name = id.name.as_ref().filter(|n| o.global.name.as_ref() != Some(n)).map_or(String::new(), |n| format!(" --name {}", command_arg(n).unwrap_or("NAME".into())));
        let key = id.ssh_key.as_ref().map_or(String::new(), |k| format!(" --ssh-key {}", shell_arg(k)));
        println!("{indent}{}", out.paint("1", &format!("hanko add {}{short}{name} --email {}{key}", shell_arg(dir), id.email.as_deref().and_then(command_arg).unwrap_or("EMAIL".into()))));
    }
    println!();
    let g = [o.global.name.as_deref().map(|n| short(n, MAX_VALUE)), o.global.email.as_deref().map(|e| format!("<{}>", short(e, MAX_VALUE)))].into_iter().flatten().collect::<Vec<_>>().join(" ");
    println!("  {} {}", out.paint("1", "Everywhere else:"), if g.is_empty() { out.paint("33", "no default identity. Run `hanko global set`") } else { g });
    if !(shell.installed && shell.shell) {
        println!("  {} {}", out.paint("1", "Terminal:"), out.paint("33", "glab/gh are still global. Run `hanko shell install`"));
    }
    // Also without a look for updates: gh and glab stay blocked in the meantime.
    let blocked = cliscope::is_blocked(&h.data_dir);
    let problem = if newer.as_ref().map_or_else(|| update::is_unsafe(&h.data_dir), |u| u.security) {
        Some(format!("{}. Run `hanko upgrade`", security_problem(blocked)))
    } else {
        blocked.then(|| "the wrappers for gh and glab are still those of an unsafe version, and blocked. Run `hanko shell install`".into())
    };
    if let Some(problem) = problem {
        println!("  {} {}", out.paint("1", "Security:"), out.paint("31", &problem));
    }
    if let Some(u) = newer {
        println!("  {} {}", out.paint("1", "Update:"), out.paint("33", &format!("hanko {} is available (installed: {}). Run `hanko upgrade`", u.latest, u.current)));
    }
    Ok(())
}

fn security_problem(blocked: bool) -> &'static str {
    if blocked { "this version has a security problem. The wrappers for gh and glab are blocked until you update" } else { "this version has a security problem" }
}

fn list(h: &Hanko, out: &Out) -> Result<(), String> {
    let views = h.profiles()?;
    out.json_or(&views, || {
        let width = views.iter().map(|v| v.profile.name.chars().count()).max().unwrap_or(0);
        for v in &views {
            let p = &v.profile;
            println!("{} {}  {}  {}", out.dot(if v.applied && v.exists { Level::Ok } else { Level::Warn }), pad(&p.name, width), p.directory, out.paint("2", &p.git_user_email));
            for d in &p.linked {
                println!("  {}  {}", pad("", width), out.paint("2", &also(h, p, d)));
            }
        }
    })
}

fn which(h: &Hanko, out: &Out, path: Option<PathBuf>) -> Result<(), String> {
    let path = match path {
        Some(p) => p,
        None => here()?,
    };
    let folders = h.folders_for(&path)?;
    // Git only knows active folders; an inactive one inside it changes nothing yet.
    let inactive = folders.first().filter(|v| !v.applied);
    let missing = !hanko_core::paths::expand_tilde_with(&path.to_string_lossy(), &h.home).is_ok_and(|p| p.exists());
    let identity = h.identity_at(&path)?;
    let mut result = serde_json::to_value(&identity).map_err(|e| e.to_string())?;
    // Inside a repo the values can come from its own `.git/config`, i.e. from a stranger. Cleaned
    // for JSON too: `jq -r` in a shell prompt would turn `\u001b` back into a real escape. `altered`
    // tells which values are not exactly what git has.
    let mut altered = vec![];
    for (k, v) in result.as_object_mut().into_iter().flatten() {
        if let Some(clean) = v.as_str().map(one_line).filter(|c| v != c) {
            *v = json!(clean);
            altered.push(k.clone());
        }
    }
    result["altered"] = json!(altered);
    result["inactive"] = json!(inactive.map(|v| v.profile.name.clone()));
    out.json_or(&result, || {
        // A repo can pad its values until they wrap into something like a line of hanko's own.
        let s = |k: &str| short(result[k].as_str().unwrap_or(""), MAX_VALUE);
        let email = Some(s("email")).filter(|e| !e.is_empty()).map(|e| format!("<{e}>"));
        // From the name itself: the marks for characters that cannot be seen, such as `<U+202E>`, have to stay.
        let name = short(&identity.name.as_deref().unwrap_or("").replace(['<', '>'], ""), MAX_VALUE);
        let who = [Some(name).filter(|n| !n.is_empty()), email].into_iter().flatten().collect::<Vec<_>>().join(" ");
        println!("{}", if who.is_empty() { "No identity" } else { &who });
        match s("source").as_str() {
            "folder" if result["unknown"] == true => println!("{}", out.paint("33", &format!("from hanko's rule for {}, a folder hanko does not know\nTo see how to set it up again: hanko status", s("folder")))),
            "folder" => println!("{}", out.paint("2", &format!("from the hanko folder “{}”", s("folder")))),
            "handmade" => println!("{}", out.paint("2", &format!("from your own rule for {}", s("folder")))),
            "repo" => println!("{}", out.paint("2", "set in this repo itself (.git/config)")),
            _ if s("email").is_empty() => println!("{}", out.paint("33", "No email is set here. Set your default identity: hanko global set --name NAME --email EMAIL")),
            _ => println!("{}", out.paint("2", "default identity (no active hanko folder)")),
        }
        let variables = hanko_core::checks::overriding_variables(identity.name.as_deref(), identity.email.as_deref(), identity.ssh_key.as_deref());
        if !variables.is_empty() {
            println!("{}", out.paint("33", &format!("But this terminal sets {}, and Git uses that instead. To undo it: unset {}", variables.join(", "), variables.join(" "))));
        }
        if missing {
            println!("{}", out.paint("33", "This folder does not exist (yet)"));
        }
        if s("source") == "global" {
            warn(out, h.config_unread().as_deref());
        }
        if let Some(v) = inactive {
            println!("{}", out.paint("33", &format!("“{}” is not active yet. Run `hanko activate {}`", v.profile.name, v.profile.name)));
        }
        if result["sshKey"].is_string() {
            println!("{}", out.paint("2", &format!("SSH: {}", s("sshKey"))));
        } else if identity.other_ssh_command {
            println!("{}", out.paint("33", "SSH: another SSH command, so hanko cannot say which key Git uses"));
        }
        let own: Vec<&str> = identity.repo_sets.iter().map(String::as_str).filter(|_| identity.source != "repo").collect();
        if !own.is_empty() {
            println!("{}", out.paint("33", &format!("But this repo sets {} itself (.git/config)", own.join(", "))));
        }
    })
}

fn rules(h: &Hanko, out: &Out) -> Result<(), String> {
    let o = h.overview()?;
    out.json_or(&o, || {
        println!("{}", out.paint("1", &o.gitconfig));
        for r in &o.rules {
            let who = r.identity.as_ref().map(|i| [i.name.clone(), i.email.clone()].into_iter().flatten().collect::<Vec<_>>().join(" · ")).unwrap_or_default();
            let tag = if r.managed { out.paint("31", "hanko") } else if r.adoptable { out.paint("3", "by hand") } else { out.paint("2", &r.kind) };
            let cond = if r.condition.is_empty() { "[include]".to_string() } else { r.condition.clone() };
            println!("  {tag}  {cond} → {}", r.file);
            if !who.is_empty() {
                println!("        {}", out.paint("2", &one_line(&who)));
            }
            for n in &r.notes {
                println!("        {}", out.paint("2", n));
            }
        }
    })
}

/* ---------- folders ---------- */

fn add(h: &Hanko, out: &Out, a: AddArgs) -> Result<(), String> {
    let dir = dir_arg(&a.dir)?;
    // In hanko's block already, for example on a new Mac: what is not given stays as it is there.
    let before = h.unknown_rule(&dir)?;
    let id = before.as_ref().and_then(|r| r.identity.clone()).unwrap_or_default();
    let kept_key = id.ssh_key.filter(|_| a.ssh_key.is_none() && !a.new_key);
    let short = match a.short.or(before.and_then(|r| r.short_name)) {
        Some(s) => s,
        None if matches!(leaf(&dir), "" | "~") => return Err(TOO_LARGE.into()),
        None => short_name(leaf(&dir)).ok_or_else(|| format!("No short name can be made from “{}”: please add --short NAME", leaf(&dir)))?,
    };
    let name = match a.name.or(id.name) {
        Some(n) => n,
        None => h.overview()?.global.name.ok_or("No name given and no default identity set: please add --name \"First Last\"")?,
    };
    let link = hanko_core::paths::behind_link(&dir, &h.home).map(|_| dir.clone());
    let (mut forge, mut host) = forge_args(a.gitlab, a.github);
    // Checked before anything is created. The server is the source folder's; a flag may only repeat it.
    let source = a.login_from.as_deref().map(|f| login_source(h, f)).transpose()?;
    match &source {
        Some((_, Some(from))) => {
            let (Some(from_forge), Some(from_host)) = (from.forge, &from.forge_host) else {
                return Err(format!("“{}” has no sign-in to reuse", from.name));
            };
            let wanted = host.as_deref().map(validate_host).transpose()?;
            if forge.is_some_and(|f| f != from_forge) || wanted.is_some_and(|w| w != *from_host) {
                return Err(format!(
                    "“{}” uses {} on {from_host}, not the server you gave\nWithout --gitlab/--github, the server of “{0}” applies. Nothing was created.",
                    from.name,
                    from_forge.label()
                ));
            }
            (forge, host) = (Some(from_forge), Some(from_host.clone()));
        }
        Some((_, None)) if forge.is_none() => {
            return Err("With --login-from global, please also give the server: --gitlab HOST or --github".into());
        }
        _ => {}
    }
    let draft = Profile {
        id: String::new(),
        name: short,
        directory: dir,
        git_user_name: name,
        git_user_email: a.email,
        ssh_key_path: a.ssh_key.or(kept_key.clone()),
        forge,
        forge_host: host,
        config_file: None,
        linked: vec![],
    };
    let options = SetUp { new_key: a.new_key, no_activate: a.no_activate, login: source.map(|(s, _)| NewLogin::From(s)) };
    let r = h.set_up(draft, options, |_| {}).map_err(|e| e.message)?;
    let p = &r.folder.profile;
    let mut result = json!(r);
    result["loginError"] = json!(r.login_error.as_deref().map(error_value));
    out.json_or(&result, || {
        println!("{} Set up “{}”: {}", out.ok(), p.name, p.directory);
        if let Some(link) = &link {
            println!("  {}", out.paint("2", &format!("{link} is a link to this folder. Git goes by the real one, so both work.")));
        }
        match &r.applied {
            Some(a) => {
                println!("  Commits inside are made as {} <{}>", p.git_user_name, p.git_user_email);
                backups(out, [&a.backup, &a.file_backup]);
            }
            None => println!("  Not active yet. Run `hanko activate {}`", p.name),
        }
        if let Some(key) = &kept_key {
            println!("  The SSH key stays as it was: {key}");
        }
        for d in &p.linked {
            println!("  {}", also(h, p, d));
        }
        note_new_folder(out, &r.folder, true);
        warn(out, r.warning.as_deref());
        warn(out, h.config_unread().as_deref());
        show_new_key(out, p, r.public_key.as_deref(), r.key_reused);
        warn_missing_key(out, p);
        if let Some(l) = &r.login {
            logged_in(out, p, l);
        } else if p.forge.is_some() {
            println!("\n  Next: `hanko login {}`", p.name);
        }
    })?;
    match &r.login_error {
        Some(e) => {
            // The folder is active all the same. With `--json`, stderr is only for the error.
            if out.json {
                let _ = h.sync_companions();
            } else {
                sync_companions(h, out);
            }
            Err(format!("The folder is set up, but not signed in yet\n{e}"))
        }
        None => Ok(()),
    }
}

/// `--from` / `--login-from`: a folder (also returned), `global` or `global:<account>`.
fn login_source(h: &Hanko, from: &str) -> Result<(LoginSource, Option<Profile>), String> {
    let global = |user: Option<&str>| LoginSource { profile_id: None, user: user.map(str::to_string) };
    match from.split_once(':') {
        Some(("global", user)) => Ok((global(Some(user)), None)),
        _ if from == "global" => match h.find(from) {
            Ok(p) if p.name == from => Err(format!(
                "“global” is ambiguous: a folder has that name too\nUse {} for the folder, or global:ACCOUNT for the global sign-in.",
                shell_arg(&p.directory)
            )),
            _ => Ok((global(None), None)),
        },
        _ => {
            let p = h.find(from)?;
            Ok((LoginSource { profile_id: Some(p.id.clone()), user: None }, Some(p)))
        }
    }
}

fn logged_in(out: &Out, p: &Profile, r: &hanko_core::FolderLogin) {
    let st = &r.result.status;
    println!("{} “{}” is signed in to {} as {}", out.ok(), p.name, st.host, st.user.as_deref().unwrap_or("?"));
    if !r.removed_global.is_empty() {
        println!("  Removed the global sign-in ({}), because it would have applied everywhere.", r.removed_global.join(", "));
    }
    if let Some(scopes) = &r.result.scopes {
        println!("  {}", hanko_core::forge::permissions_note(st.forge, scopes));
    }
    warn(out, r.result.warning.as_deref());
}

fn edit(h: &Hanko, out: &Out, a: EditArgs) -> Result<(), String> {
    let mut p = h.find(&a.folder)?;
    let server = (p.forge, p.forge_host.clone());
    let options = [&a.name, &a.email, &a.short, &a.ssh_key, &a.gitlab, &a.github].iter().any(|o| o.is_some()) || a.dir.is_some() || a.new_key || a.no_ssh_key || a.no_login;
    if let Some(v) = a.name {
        p.git_user_name = v;
    }
    if let Some(v) = a.email {
        p.git_user_email = v;
    }
    if let Some(v) = a.short {
        p.name = v;
    }
    let new_dir = a.dir.is_some();
    if let Some(d) = a.dir {
        p.directory = dir_arg(&d)?;
    }
    if a.no_ssh_key {
        p.ssh_key_path = None;
    } else if let Some(k) = a.ssh_key {
        p.ssh_key_path = Some(k);
    }
    if a.no_login {
        (p.forge, p.forge_host) = (None, None);
    } else if a.gitlab.is_some() || a.github.is_some() {
        (p.forge, p.forge_host) = forge_args(a.gitlab, a.github);
    }
    // Without a new key, the JSON has no fields for one.
    let (r, key) = if a.new_key {
        let r = h.save_with_new_key(p)?;
        (r.saved, Some((r.public_key, r.key_reused)))
    } else {
        (h.save_profile(p)?, None)
    };
    let mut result = json!(r);
    if let Some((public, reused)) = &key {
        result["publicKey"] = json!(public);
        result["keyReused"] = json!(reused);
    }
    out.json_or(&result, || {
        if !options {
            return println!("Nothing changed in “{0}”. Say what to change, for example: hanko edit {0} --email EMAIL\nAll options: hanko edit --help", r.profile.profile.name);
        }
        println!("{} Saved “{}”{}", out.ok(), r.profile.profile.name, if r.profile.applied { "" } else { " (not active yet)" });
        note_new_folder(out, &r.profile, new_dir);
        warn_missing_key(out, &r.profile.profile);
        warn(out, r.warning.as_deref());
        let p = &r.profile.profile;
        if let Some((public, reused)) = &key {
            show_new_key(out, p, public.as_deref(), *reused);
        }
        // The old sign-in went with the old server.
        if p.forge.is_some() && (p.forge, &p.forge_host) != (server.0, &server.1) {
            println!("\n  Next: `hanko login {}`", p.name);
        }
    })
}

fn login(h: &Hanko, out: &Out, folder: &str, token_stdin: bool, open: bool, scopes: &str, git_protocol: Option<&str>) -> Result<(), String> {
    if !scopes.is_empty() && !forge::are_scopes(scopes) {
        return Err("--scopes needs names of permissions\nSeparate them with commas, for example: --scopes workflow,read:project".into());
    }
    let p = h.find(folder)?;
    let (Some(forge), Some(host)) = (p.forge, p.forge_host.clone()) else {
        return Err(format!("“{}” has no sign-in set up. Run `hanko edit {} --gitlab HOST` or use `--github`", p.name, p.name));
    };
    // Before a page opens for nothing.
    if !token_stdin && !std::io::stdin().is_terminal() {
        return Err(format!("No terminal to enter the token\nPass it with: hanko login {} --token-stdin", p.name));
    }
    if open && let Err(e) = forge::open_token_page(forge, &host, scopes) {
        // The address follows, so it goes on without the page.
        eprintln!("{}", hanko_core::proc::one_line(&e));
    }
    let mut token = if token_stdin {
        let mut t = String::new();
        std::io::stdin().read_to_string(&mut t).map_err(|e| e.to_string())?;
        t
    } else {
        eprintln!("Token for {} on {host} ({}). The input stays hidden.", forge.cli(), forge.token_page_url(&host, scopes));
        rpassword::prompt_password("Token: ").map_err(|e| e.to_string())?
    };
    let result = out.while_waiting(&format!("Asking {host}"), || h.login(&p.id, token.trim()));
    forge::wipe(&mut token);
    let mut r = result?;
    if let Some(Err(e)) = git_protocol.map(|protocol| h.set_git_protocol(&p.id, protocol)) {
        r.result.warning.get_or_insert(e);
    }
    out.json_or(&r, || {
        logged_in(out, &p, &r);
        if h.has_https(&p) {
            println!("Git also uses this sign-in for repos with an https address");
        }
    })
}

/// The named folder, otherwise the one the terminal is in.
fn folder_or_here(h: &Hanko, folder: Option<&str>, command: &str) -> Result<Profile, String> {
    if let Some(f) = folder {
        return h.find(f);
    }
    let found = h.folder_for(&here()?)?;
    Ok(found.ok_or_else(|| format!("You are not in a folder of hanko\nPlease name one: hanko {command} FOLDER. `hanko list` shows all.{}", if command == "check" { "\nTo check every folder: hanko check --all" } else { "" }))?.profile)
}

fn check(h: &Hanko, out: &Out, folder: Option<&str>) -> Result<(), String> {
    let p = folder_or_here(h, folder, "check")?;
    let r = out.while_waiting(&format!("Checking “{}”", p.name), || h.run_checks(&p.id))?;
    out.json_or(&r, || print_report(out, &p.name, &r))?;
    if r.overall == Level::Fail {
        return Err("At least one check failed".into());
    }
    Ok(())
}

fn check_all(h: &Hanko, out: &Out) -> Result<(), String> {
    let folders = h.profiles()?;
    if folders.is_empty() {
        return Err("hanko does not manage any folders yet".into());
    }
    let reports = out.while_waiting("Checking all folders", || hanko_core::proc::for_each(&folders, |v| h.run_checks(&v.profile.id)));
    let reports: Vec<_> = folders.iter().map(|v| v.profile.name.as_str()).zip(reports).map(|(name, r)| Ok((name, r?))).collect::<Result<_, String>>()?;
    let overall = reports.iter().map(|(_, r)| r.overall).max().unwrap_or(Level::Ok);
    let list: Vec<_> = reports
        .iter()
        .map(|(name, r)| {
            let mut report = json!(r);
            report["folder"] = json!(name);
            report
        })
        .collect();
    out.json_or(&json!({ "overall": overall, "folders": list }), || {
        for (i, (name, r)) in reports.iter().enumerate() {
            if i > 0 {
                println!();
            }
            print_report(out, name, r);
        }
    })?;
    let failed: Vec<_> = reports.iter().filter(|(_, r)| r.overall == Level::Fail).map(|(name, _)| *name).collect();
    if failed.is_empty() { Ok(()) } else { Err(format!("At least one check failed in: {}", failed.join(", "))) }
}

fn print_report(out: &Out, name: &str, r: &hanko_core::checks::CheckReport) {
    println!("{}  {}", out.dot(r.overall), out.paint("1", &format!("Checking “{name}”")));
    if let Some(repo) = &r.test_repo {
        println!("   {}", out.paint("2", &format!("Test repo: {}", one_line(repo))));
    }
    for c in &r.checks {
        println!("   {} {}: {}", out.dot(c.level), c.label, out.paint("2", &error_body(&c.message).replace('\n', "\n     ")));
    }
}

/* ---------- global, shell, uninstall, app ---------- */

fn global(h: &Hanko, out: &Out, action: Option<GlobalCmd>) -> Result<(), String> {
    match action {
        None => {
            let o = h.overview()?;
            let logins = Hanko::global_logins()?;
            let hosts: Vec<&AuthStatus> = logins.iter().flat_map(|f| &f.hosts).filter(|s| s.has_login()).collect();
            // Not checked is not "none": a login there would still count.
            let failed: Vec<_> = logins.iter().filter_map(|f| f.error.as_deref().map(|e| (f.cli, e))).collect();
            let errors: Vec<_> = failed.iter().map(|(cli, e)| json!({ "cli": cli, "error": e })).collect();
            out.json_or(&json!({ "identity": o.global, "logins": hosts, "errors": errors }), || {
                let id = [o.global.name.clone(), o.global.email.clone().map(|e| format!("<{e}>"))].into_iter().flatten().collect::<Vec<_>>().join(" ");
                println!("{} {}", out.paint("1", "Default identity:"), if id.is_empty() { "none".into() } else { id });
                if hosts.is_empty() {
                    println!("{} {}", out.paint("1", "Global sign-ins:"), if failed.is_empty() { "none" } else { "unknown" });
                } else {
                    println!("{}", out.paint("1", "Global sign-ins (apply wherever a folder has none of its own):"));
                    for s in hosts {
                        let who = match s.user.as_deref() {
                            Some(u) => format!(" as {u}"),
                            None if s.unchecked() => ": could not check whose".into(),
                            None => String::new(),
                        };
                        println!("  {} {} · {}{who}  {}", out.dot(Level::Warn), s.forge.cli(), s.host, out.paint("2", &format!("`hanko global logout {} {}`", forge_name(s.forge), s.host)));
                    }
                }
                for (cli, e) in &failed {
                    println!("  {} Could not check {cli}: {}", out.dot(Level::Warn), error_body(e).replace('\n', "\n    "));
                }
            })
        }
        Some(GlobalCmd::Set { name, email }) => {
            let backup = h.set_global_identity(&name, &email)?;
            out.json_or(&json!({ "backup": backup }), || {
                println!("{} Default identity: {name} <{email}>", out.ok());
                backups(out, [&backup]);
            })
        }
        Some(GlobalCmd::Logout { forge, host }) => {
            let forge: Forge = forge.into();
            let removed = h.global_logout(forge, &host)?;
            out.json_or(&json!({ "removed": removed.then(|| format!("{}@{host}", forge.cli())) }), || {
                if removed {
                    println!("{} Removed the global {} sign-in to {host}", out.ok(), forge.cli());
                } else {
                    println!("{} has no global sign-in to {host}. Those there are: hanko global", forge.cli());
                }
            })
        }
    }
}

fn shell(h: &Hanko, out: &Out, action: ShellCmd) -> Result<(), String> {
    let (st, saved, missing) = match action {
        ShellCmd::Status => {
            let st = h.wrapper_status();
            let missing = if st.installed && st.shell { h.wrapper_missing() } else { vec![] };
            (st, vec![], missing)
        }
        ShellCmd::Install { shell_files } => {
            let c = h.wrapper_install(shell_files)?;
            (c.status, c.backups, c.missing)
        }
        ShellCmd::Refresh | ShellCmd::Look { .. } => unreachable!("handled in dispatch"),
        ShellCmd::Remove => {
            let c = h.wrapper_remove()?;
            (c.status, c.backups, c.missing)
        }
    };
    out.json_or(&json!({ "status": st, "backups": saved, "missing": missing }), || {
        if matches!(action, ShellCmd::Remove) {
            println!("{} Removed the wrappers. In new terminal windows, glab and gh use their global sign-in again", out.ok());
        } else if !(st.installed && st.shell) {
            println!("{} glab and gh are not fully set up per folder. Run `hanko shell install`", out.dot(Level::Warn));
        } else if missing.is_empty() {
            println!("{} glab and gh use the sign-in of the folder in the terminal. {}", out.ok(), out.paint("2", &format!("(links in {})", st.link_dir)));
        } else {
            println!("{} These shells find another gh first: {}", out.dot(Level::Warn), missing.join(", "));
            if st.shell_files.is_empty() {
                println!("  {} does not come first in their PATH. Move it to the front yourself, or let hanko write a line to", st.link_dir);
                println!("  the startup files of zsh and bash (with a backup): `hanko shell install --shell-files`");
            } else {
                println!("  hanko's line is in {}, but these shells do not read it, or put another folder first", st.shell_files.join(", "));
                println!("  later. `hanko shell install --shell-files` adds it where it is missing. If it is there already, put this at the end of");
                println!("  your own startup file: export PATH=\"$HOME/{}:$PATH\"", st.link_dir.trim_start_matches("~/"));
            }
        }
        if matches!(action, ShellCmd::Install { .. }) {
            println!("  Applies to new terminal windows. Restart running agents and editors.");
        }
        for b in &saved {
            println!("  {}", out.paint("2", &format!("Backup: {b}")));
        }
    })
}

fn upgrade(h: &Hanko, out: &Out, check: bool) -> Result<(), String> {
    let (mut u, blocked) = update::check(&h.data_dir)?;
    if let Err(e) = blocked {
        eprintln!("{} {e}", out.dot(Level::Warn));
    }
    // Legacy wrappers may not support the block. A plain `brew upgrade` leaves the old wrappers in place,
    // maybe blocked: then `--check` renews them too, since it can be all that runs on this Mac.
    if u.security || u.blocked || (!check && !u.available) {
        if let Err(e) = h.renew_wrappers() {
            eprintln!("{} The wrappers for glab and gh are still the old ones: {e}", out.dot(Level::Warn));
        }
        u.blocked = cliscope::is_blocked(&h.data_dir);
    }
    let report = |u: &Update, upgraded: bool, text: String| {
        #[derive(serde::Serialize)]
        struct Report<'a> {
            #[serde(flatten)]
            update: &'a Update,
            upgraded: bool,
        }
        out.json_or(&Report { update: u, upgraded }, || println!("{text}"))
    };
    if !u.available {
        return report(&u, false, format!("{} hanko {} is up to date", out.ok(), u.current));
    }
    if check {
        let why = if u.security { format!("\n  {} {}", out.paint("1", "Security:"), security_problem(u.blocked)) } else { String::new() };
        return report(&u, false, format!("{} hanko {} is available (installed: {}). Update with `hanko upgrade`{why}\n  {}", out.dot(Level::Warn), u.latest, u.current, u.url));
    }
    let brew = Homebrew::of_this_program().ok_or_else(|| {
        format!(
            "hanko {} is available, but this hanko ({}) was not installed with Homebrew\n\
             Please update it the way you installed it: build it again, or download the archive from\n  {}\n\
             Or switch to Homebrew: brew install pandoras-calculator/tap/hanko",
            u.latest, u.current, u.url
        )
    })?;
    eprintln!("hanko {} → {}", u.current, u.latest);
    brew.upgrade(&u.latest)?;
    // The wrappers are written by hanko, so the new version has to bring its own.
    // It runs in another folder, where a relative `HANKO_DATA_DIR` would mean another place.
    let env = std::env::var_os("HANKO_DATA_DIR").filter(|d| !d.is_empty()).map(|_| ("HANKO_DATA_DIR", Some(h.data_dir.clone().into_os_string())));
    let refreshed = hanko_core::proc::run_env(&brew.hanko(), &["shell", "refresh"], None, Duration::from_secs(30), env.as_slice());
    if !refreshed.is_ok_and(|o| o.success()) {
        eprintln!("{} Could not renew everything for glab and gh. Run `hanko shell install`", out.dot(Level::Warn));
    }
    if hanko_core::instance::lock_window(&h.data_dir).is_ok_and(|l| l.is_none()) {
        eprintln!("{} The open hanko window is still the old version: please close it and open it again with `hanko app`", out.dot(Level::Warn));
    }
    // The new version is safe: the formula never asks for more than it has.
    u.security = false;
    u.blocked = cliscope::is_blocked(&h.data_dir);
    report(&u, true, format!("{} hanko {} is installed", out.ok(), u.latest))
}

fn uninstall(h: &Hanko, out: &Out, yes: bool) -> Result<(), String> {
    // First: it makes sure that the data folder is hanko's, before the lock file goes there.
    let plan = h.uninstall_plan()?;
    // Held to the end. An open window would go on working on the deleted folder, and with its
    // lock file gone a second one could open.
    let _window = hanko_core::instance::lock_window(&h.data_dir)?
        .ok_or("The hanko window is still open. Please close it and try again.\nNothing was changed.")?;
    if !yes {
        if out.json {
            return Err("--json needs --yes here".into());
        }
        println!("{}", out.paint("1", "Remove hanko completely:"));
        if plan.gitconfig_block {
            println!("  • Remove the hanko block from ~/.gitconfig");
        }
        for (dir, file) in &plan.restore_rules {
            println!("  • Give your own rule back: {dir} → {file}");
        }
        for f in &plan.managed_files {
            let backup = if plan.own_settings.contains(f) { " (it has settings of your own, so hanko makes a backup first)" } else { "" };
            println!("  • Delete {f}{backup}");
        }
        if plan.shell_block || plan.wrapper {
            println!("  • Remove the glab/gh wrappers, their links in ~/.local/bin and hanko’s lines in shell files");
        }
        for l in &plan.logins {
            println!("  • Sign out of {} · {} in “{}”", l.cli, l.host, l.folder);
        }
        println!("  • Delete {}", plan.data_dir);
        if !plan.ssh_keys.is_empty() {
            println!("  Will stay: {}", plan.ssh_keys.join(", "));
        }
        if !confirm("Continue?")? {
            return Err("Canceled. Nothing was changed.".into());
        }
    }
    let r = h.uninstall_all()?;
    out.json_or(&r, || {
        for d in &r.done {
            println!("{} {d}", out.ok());
        }
        for e in &r.errors {
            println!("{} {e}", out.dot(Level::Fail));
        }
        backups(out, r.backups.iter().map(|b| Some(b.clone())).collect::<Vec<_>>().iter());
        if r.errors.is_empty() {
            println!("\nThe program itself is still there. To delete it: {}", out.paint("1", &r.remove_program));
        }
    })?;
    if r.errors.is_empty() { Ok(()) } else { Err("Not everything could be removed, see above".into()) }
}

/// Opens the window in a process of its own, so the prompt is free again and the window
/// survives closing the terminal. With `foreground` in this process.
fn open_window(window: Option<fn() -> Result<(), String>>, foreground: bool) -> Result<(), String> {
    let window = window.ok_or("This hanko was built without the app. To build it with the app: `bun run tauri build`, see the README.")?;
    if foreground {
        return window();
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut child = Command::new(exe)
        .args(["app", "--foreground"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Own process group: Ctrl-C and closing the terminal don't reach it.
        .process_group(0)
        .spawn()
        .map_err(|e| format!("Could not open the window: {e}"))?;
    // Long enough to notice a start that fails (e.g. over SSH, without a screen).
    // Success this early means that a window was open already and has come to the front.
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(100));
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            return if status.success() { Ok(()) } else { Err("The window could not be opened. `hanko app --foreground` shows more.".into()) };
        }
    }
    Ok(())
}

/* ---------- helpers ---------- */

fn forge_args(gitlab: Option<String>, github: Option<String>) -> (Option<Forge>, Option<String>) {
    match (gitlab, github) {
        (Some(h), _) => (Some(Forge::Gitlab), Some(h)),
        (_, Some(h)) => (Some(Forge::Github), Some(h)),
        _ => (None, None),
    }
}

fn forge_name(f: Forge) -> &'static str {
    match f {
        Forge::Gitlab => "gitlab",
        Forge::Github => "github",
    }
}

/// The folder the terminal is in.
fn here() -> Result<PathBuf, String> {
    std::env::current_dir().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "The folder you are in no longer exists\nPlease go to another one, for example with `cd ~`.".into(),
        _ => format!("Could not read the folder you are in: {e}"),
    })
}

fn absolute(p: &Path) -> PathBuf {
    if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir().map(|c| c.join(p)).unwrap_or_else(|_| p.to_path_buf()) }
}

/// A folder argument as hanko stores it: absolute (or `~/…`), with a trailing `/`.
fn dir_arg(p: &Path) -> Result<String, String> {
    let s = p.to_string_lossy();
    let abs = if s.starts_with('~') { s.to_string() } else { absolute(p).to_string_lossy().to_string() };
    // `./x`, `../x` and `a//b` resolved, so the short name and the rule are right.
    let abs = hanko_core::paths::tidy_with(&abs, &hanko_core::paths::home_dir()?);
    Ok(if abs.ends_with('/') { abs } else { format!("{abs}/") })
}

/// A linked folder in the lists, with a note if it is gone.
fn also(h: &Hanko, p: &Profile, dir: &str) -> String {
    if hanko_core::paths::expand_tilde_with(dir, &h.home).is_ok_and(|d| d.is_dir()) {
        return format!("also {dir}");
    }
    format!("also {dir} (not found. If you moved it: `hanko unlink {}`, then `hanko link {} PATH`)", shell_arg(dir), p.name)
}

fn pad(s: &str, width: usize) -> String {
    format!("{s}{}", " ".repeat(width.saturating_sub(s.chars().count())))
}

fn hint_ssh(p: &Profile) -> String {
    match p.forge_host.as_deref() {
        Some(host) => format!("Add it on {host} under Settings → SSH Keys (`hanko key {} --copy`).", p.name),
        None => format!("Add it on your Git server under Settings → SSH Keys (`hanko key {} --copy`).", p.name),
    }
}

/// Setting up a folder before it is there is fine, but it may also be a typo. One that was there
/// before (not `new`) was probably moved.
fn note_new_folder(out: &Out, v: &ProfileView, new: bool) {
    let p = &v.profile;
    let text = match new {
        _ if v.exists => return,
        true if v.applied => format!("{} does not exist yet. The identity applies as soon as it does.", p.directory),
        true => format!("{} does not exist yet.", p.directory),
        false => format!("The folder {} does not exist. If you moved it: `hanko edit {} --dir PATH`", p.directory, p.name),
    };
    println!("  {}", out.paint("33", &text));
}

/// The folder has an SSH key set, but there is no such file.
fn key_missing(p: &Profile) -> bool {
    p.ssh_key_path.as_deref().is_some_and(|k| hanko_core::ssh::key_exists(k).is_ok_and(|there| !there))
}

fn hint_missing_key(p: &Profile) -> String {
    if let Some(public) = p.ssh_key_path.as_deref().and_then(hanko_core::ssh::only_public) {
        return format!("no such file, only {public}. If an app such as 1Password keeps the private key: `hanko edit {} --ssh-key {public}`", p.name);
    }
    // hanko creates keys directly in ~/.ssh only.
    let creatable = p.ssh_key_path.as_deref().and_then(|k| k.strip_prefix("~/.ssh/")).is_some_and(|k| !k.contains('/') && !hanko_core::ssh::is_public(k));
    let create = if creatable { format!("Create it with `hanko key {} --generate`, or set", p.name) } else { "Set".to_string() };
    format!("no such file. {create} another key with `hanko edit {} --ssh-key PATH`", p.name)
}

fn warn_missing_key(out: &Out, p: &Profile) {
    if let (true, Some(k)) = (key_missing(p), &p.ssh_key_path) {
        warn(out, Some(&format!("SSH key {k}: {}", hint_missing_key(p))));
    }
}

/// The key made or found for `--new-key`, and what to do with it. Nothing without one.
fn show_new_key(out: &Out, p: &Profile, public: Option<&str>, reused: bool) {
    let key = p.ssh_key_path.as_deref().unwrap_or("");
    if let Some(public) = public {
        let what = if reused { "Existing SSH key" } else { "New SSH key" };
        println!("\n  {what} {key}. Public key:\n  {public}\n  {}", out.paint("2", &hint_ssh(p)));
        if !reused {
            println!("  {}", out.paint("2", &hint_passphrase(key)));
        }
    } else if reused {
        println!("\n  Existing SSH key {key}, without a .pub file. To create it:\n    ssh-keygen -y -f {key} > {key}.pub");
    }
}

/// New keys have no passphrase (`ssh-keygen -N ""`): what that means and how to add one.
fn hint_passphrase(key: &str) -> String {
    format!(
        "No passphrase: anyone who copies the file can sign in with it. To protect it and remember the passphrase in the keychain:\n    \
         ssh-keygen -p -f {key} && ssh-add --apple-use-keychain {key}\n  \
         To make it last after a restart, add these lines at the end of ~/.ssh/config:\n    \
         Host *\n      UseKeychain yes"
    )
}

fn confirm(question: &str) -> Result<bool, String> {
    if !std::io::stdin().is_terminal() {
        return Err(format!("{question}\nNo terminal to ask in: confirm with --yes"));
    }
    eprint!("{question} [y/N] ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).map_err(|e| e.to_string())?;
    Ok(matches!(line.trim().to_lowercase().as_str(), "y" | "yes"))
}

fn backups<'a>(out: &Out, list: impl IntoIterator<Item = &'a Option<String>>) {
    for b in list.into_iter().flatten() {
        println!("  {}", out.paint("2", &format!("Backup: {b}")));
    }
}

/// The rest of an error message. What follows the details marker comes from a server or another
/// tool, so every line of it is marked: none can pass for advice from hanko.
fn error_body(text: &str) -> String {
    let (own, quoted) = text.split_once(forge::DETAILS).unwrap_or((text, ""));
    let mut out = own.trim().to_string();
    if !quoted.trim().is_empty() {
        out.push_str("\nAnswer of the server or tool:");
        for l in quoted.trim().lines() {
            out.push_str(&format!("\n  | {l}"));
        }
    }
    out.trim().to_string()
}

/// An error for `--json`: the message, what hanko adds to it, and the answer of a server or tool.
fn error_value(e: &str) -> serde_json::Value {
    let (own, quoted) = e.split_once(forge::DETAILS).unwrap_or((e, ""));
    let (message, hint) = own.trim().split_once('\n').unwrap_or((own.trim(), ""));
    let some = |s: &str| Some(s.trim().to_string()).filter(|s| !s.is_empty());
    json!({ "message": message, "hint": some(hint), "details": some(quoted) })
}

/// clap's text in the form of hanko's own errors: what is wrong on the first line, then the usage.
fn usage_error(text: &str) -> String {
    let (what, usage) = text.trim().trim_start_matches("error: ").split_once("\n\n").unwrap_or((text.trim(), ""));
    format!("{}\n{usage}", what.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// One line, so that it can be told from notes before it on stderr.
fn error_json(e: &str) -> String {
    json!({ "error": error_value(e) }).to_string()
}

fn warn(out: &Out, w: Option<&str>) {
    if let Some(w) = w {
        println!("{} {}", out.dot(Level::Warn), error_body(w).replace('\n', "\n  "));
    }
}

/// Output mode: JSON, or text with colour when stdout is a terminal (and `NO_COLOR` is unset).
struct Out {
    json: bool,
    color: bool,
}

impl Out {
    fn new(json: bool) -> Self {
        Out { json, color: !json && std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none() }
    }

    fn paint(&self, code: &str, s: &str) -> String {
        if self.color { format!("\x1b[{code}m{s}\x1b[0m") } else { s.to_string() }
    }

    fn dot(&self, level: Level) -> String {
        match level {
            Level::Ok => self.paint("32", "●"),
            Level::Warn => self.paint("33", "●"),
            Level::Fail => self.paint("31", "●"),
            Level::Skip => self.paint("2", "○"),
        }
    }

    fn ok(&self) -> String {
        self.paint("32", "✓")
    }

    /// The wordmark's seal, vermilion.
    fn seal(&self) -> String {
        if self.color { "\x1b[38;2;232;54;31m判\x1b[0m hanko".into() } else { "hanko".into() }
    }

    /// Runs `work`. If it takes a while, `what` stands in the terminal until it is done, because a
    /// server without an answer can take many seconds. Only for someone who watches.
    fn while_waiting<R>(&self, what: &str, work: impl FnOnce() -> R) -> R {
        if !self.color || !std::io::stderr().is_terminal() {
            return work();
        }
        let (done, wait) = std::sync::mpsc::channel::<()>();
        std::thread::scope(|s| {
            s.spawn(move || {
                if wait.recv_timeout(Duration::from_millis(500)) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                    eprint!("\x1b[2m{what} …\x1b[0m");
                    let _ = wait.recv();
                    eprint!("\r\x1b[2K");
                }
            });
            let result = work();
            drop(done);
            result
        })
    }

    fn print_json(&self, v: &impl serde::Serialize) -> Result<(), String> {
        println!("{}", serde_json::to_string_pretty(v).map_err(|e| e.to_string())?);
        Ok(())
    }

    /// JSON when asked for, otherwise the text from `text`.
    fn json_or(&self, v: &impl serde::Serialize, text: impl FnOnce()) -> Result<(), String> {
        if self.json {
            self.print_json(v)
        } else {
            text();
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn help_explains_everything() {
        fn look(c: &clap::Command, missing: &mut Vec<String>) {
            missing.extend(c.get_about().is_none().then(|| c.get_name().to_string()));
            missing.extend(c.get_arguments().filter(|a| a.get_help().is_none()).map(|a| format!("{} {}", c.get_name(), a.get_id())));
            c.get_subcommands().for_each(|c| look(c, missing));
        }
        let mut missing = Vec::new();
        look(&Cli::command(), &mut missing);
        assert!(missing.is_empty(), "without help: {missing:?}");
    }

    #[test]
    fn server_text_is_marked_line_by_line() {
        let e = format!("Explanation{}<html>\n\nPlease run: x\n", forge::DETAILS);
        assert_eq!(error_body(&e), "Explanation\nAnswer of the server or tool:\n  | <html>\n  | \n  | Please run: x");
        assert_eq!(error_body("\nonly hanko\nsecond line"), "only hanko\nsecond line");
    }

    #[test]
    fn json_errors_have_three_parts() {
        let e = format!("Title\nWhat to do.\nMore.{}HTTP 401\n{{}}", forge::DETAILS);
        assert_eq!(error_value(&e), json!({ "message": "Title", "hint": "What to do.\nMore.", "details": "HTTP 401\n{}" }));
        assert_eq!(usage_error("error: missing:\n  --name <N>\n\nUsage: x\n"), "missing: --name <N>\nUsage: x");
        assert_eq!(error_json("Title"), r#"{"error":{"details":null,"hint":null,"message":"Title"}}"#);
    }

    #[test]
    fn folder_arguments_end_with_a_slash() {
        assert_eq!(dir_arg(Path::new("~/code/x")).unwrap(), "~/code/x/");
        assert_eq!(dir_arg(Path::new("/abs/y/")).unwrap(), "/abs/y/");
        assert_eq!(dir_arg(Path::new("/abs/./y//../z")).unwrap(), "/abs/z/");
        assert!(dir_arg(Path::new("./rel/.")).unwrap().ends_with("/rel/"));
        assert!(dir_arg(Path::new("rel")).unwrap().ends_with("/rel/"));
        assert_eq!(leaf("~/code/firma/"), "firma");
    }

    #[test]
    fn login_flags_pick_the_forge() {
        let p = Cli::try_parse_from(["hanko", "add", "~/x", "--email", "a@b.de", "--gitlab"]).unwrap();
        let Some(Cmd::Add(a)) = p.command else { panic!() };
        assert_eq!(forge_args(a.gitlab, a.github), (Some(Forge::Gitlab), Some("gitlab.com".into())));
        let p = Cli::try_parse_from(["hanko", "add", "~/x", "--email", "a@b.de", "--github", "acme.ghe.com"]).unwrap();
        let Some(Cmd::Add(a)) = p.command else { panic!() };
        assert_eq!(forge_args(a.gitlab, a.github), (Some(Forge::Github), Some("acme.ghe.com".into())));
        assert!(Cli::try_parse_from(["hanko", "add", "~/x", "--email", "a@b.de", "--gitlab", "--github"]).is_err());
    }
}
