//! The real `hanko` binary against real git, each test in its own throwaway HOME.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Home(tempfile::TempDir);

impl Home {
    /// Own rules `(folder, file)` in `~/.gitconfig`; each file sets `<file>@x`.
    fn new(rules: &[(&str, &str)]) -> Self {
        let h = Home(tempfile::tempdir().unwrap());
        std::fs::create_dir(h.path().join("keys")).unwrap();
        let mut c = "[user]\n\tname = G\n\temail = global@x\n".to_string();
        for (dir, file) in rules {
            c += &format!("[includeIf \"gitdir:{dir}\"]\n\tpath = ~/{file}\n");
            std::fs::write(h.path().join(file), format!("[user]\n\tname = N\n\temail = {file}@x\n")).unwrap();
        }
        std::fs::write(h.path().join(".gitconfig"), c).unwrap();
        for repo in ["code/kunde/repo", "code/other"] {
            assert!(h.run("/usr/bin/git", &["init", "-q", &h.path().join(repo).to_string_lossy()]).status.success());
        }
        h
    }

    fn path(&self) -> PathBuf {
        self.0.path().canonicalize().unwrap()
    }

    fn run(&self, bin: &str, args: &[&str]) -> Output {
        self.command(bin, args).output().unwrap()
    }

    /// Without the look for a newer version, which the wrappers start by themselves.
    fn command(&self, bin: &str, args: &[&str]) -> Command {
        let mut command = Command::new(bin);
        for var in ["GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL", "GIT_SSH_COMMAND"] {
            command.env_remove(var);
        }
        command
            .args(args)
            .current_dir(self.path())
            .env("HOME", self.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HANKO_KEYCHAIN", self.keychain())
            .env("HANKO_TEST_BIN", self.path().join("bin"))
            .env_remove("HANKO_DATA_DIR")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("GIT_DIR")
            .env("HANKO_NO_UPDATE_CHECK", "1");
        command
    }

    fn keychain(&self) -> PathBuf {
        self.path().join("keys/test.keychain-db")
    }

    fn hanko(&self, args: &[&str]) -> Result<String, String> {
        let out = self.run(env!("CARGO_BIN_EXE_hanko"), args);
        if out.status.success() { Ok(String::from_utf8(out.stdout).unwrap()) } else { Err(String::from_utf8(out.stderr).unwrap()) }
    }

    /// The e-mail git uses in `repo`; `hanko which` has to say the same.
    fn email(&self, repo: &str) -> String {
        let repo = self.path().join(repo).to_string_lossy().into_owned();
        let git = String::from_utf8(self.run("/usr/bin/git", &["-C", &repo, "config", "user.email"]).stdout).unwrap().trim().to_string();
        assert_eq!(self.which(&repo)["email"], git.as_str());
        git
    }

    /// The e-mail git uses right after `cd` to `repo`, where it also knows the way through a link.
    fn email_after_cd(&self, repo: &str) -> String {
        let out = self.run("/bin/sh", &["-c", "cd \"$1\" && /usr/bin/git config user.email", "sh", &self.path().join(repo).to_string_lossy()]);
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    /// One more own rule at the end of `~/.gitconfig`, as [`Home::new`] writes them.
    fn own_rule(&self, dir: &str, file: &str) {
        let config = self.path().join(".gitconfig");
        let text = std::fs::read_to_string(&config).unwrap();
        std::fs::write(config, text + &format!("[includeIf \"gitdir:{dir}\"]\n\tpath = ~/{file}\n")).unwrap();
        std::fs::write(self.path().join(file), format!("[user]\n\tname = N\n\temail = {file}@x\n")).unwrap();
    }

    /// A link in the home folder to another place in it.
    fn link(&self, link: &str, to: &str) {
        std::os::unix::fs::symlink(self.path().join(to), self.path().join(link)).unwrap();
    }

    fn which(&self, path: &str) -> serde_json::Value {
        serde_json::from_str(&self.hanko(&["which", "--json", path]).unwrap()).unwrap()
    }
}

/// A script of hanko as the given version wrote it.
fn written_by(script: &str, version: &str) -> String {
    let (start, rest) = script.split_once("# Written by hanko ").unwrap();
    format!("{start}# Written by hanko {version}\n{}", rest.split_once('\n').unwrap().1)
}

const NESTED: &[(&str, &str)] = &[("~/code/", "parent"), ("~/code/kunde/", "child")];
const KUNDE: &str = "code/kunde/repo";
const OTHER: &str = "code/other";

/// Git does not care about upper and lower case here, except when it removes a section.
#[test]
fn a_rule_in_lower_case_can_be_adopted() {
    let h = Home::new(NESTED);
    let config = h.path().join(".gitconfig");
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(text.contains("[includeIf"));
    std::fs::write(&config, text.replace("[includeIf", "[includeif")).unwrap();
    for (folder, repo, email) in [("~/code/kunde", KUNDE, "child@x"), ("~/code", OTHER, "parent@x")] {
        h.hanko(&["adopt", folder]).unwrap();
        assert_eq!(h.email(repo), email);
    }
    assert!(!std::fs::read_to_string(&config).unwrap().contains("[includeif"));
}

/// Without a name there is nothing hanko could write. The advice has to work as it is.
#[test]
fn adopting_a_rule_without_a_name_says_how_to_set_it() {
    let h = Home::new(NESTED);
    let config = h.path().join(".gitconfig");
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, text.lines().filter(|l| !l.contains("name")).collect::<Vec<_>>().join("\n") + "\n").unwrap();
    let file = h.path().join("own file.inc");
    std::fs::write(&file, "[user]\n\temail = own@x\n").unwrap();
    std::fs::write(&config, std::fs::read_to_string(&config).unwrap() + "[includeIf \"gitdir:~/own/\"]\n\tpath = ~/own file.inc\n").unwrap();
    let e = h.hanko(&["adopt", "~/own"]).unwrap_err();
    let command = e.lines().find_map(|l| l.strip_prefix("To set it: ")).unwrap_or_else(|| panic!("{e}"));
    assert!(h.run("/bin/sh", &["-c", command]).status.success(), "{command}");
    h.hanko(&["adopt", "~/own"]).unwrap();
    assert!(h.hanko(&["list"]).unwrap().contains("own@x"));
}

#[test]
fn enclosing_folder_never_takes_over_a_nested_own_rule() {
    let h = Home::new(NESTED);
    assert!(h.hanko(&["adopt", "~/code"]).unwrap_err().contains("hanko adopt ~/code/kunde/"));
    assert_eq!((h.email(KUNDE), h.email(OTHER)), ("child@x".into(), "parent@x".into()));

    let h = Home::new(&NESTED[1..]);
    assert!(h.hanko(&["add", "~/code", "--email", "new@x"]).unwrap_err().contains("hanko adopt ~/code/kunde/"));
    assert_eq!((h.email(KUNDE), h.email(OTHER)), ("child@x".into(), "global@x".into()));
    assert!(!h.path().join(".gitconfig-code").exists());
    // As the message says: the nested one first.
    h.hanko(&["adopt", "~/code/kunde"]).unwrap();
    h.hanko(&["add", "~/code", "--email", "new@x"]).unwrap();
    assert_eq!((h.email(KUNDE), h.email(OTHER)), ("child@x".into(), "new@x".into()));
}

#[test]
fn nested_folders_keep_their_identity_when_removed_or_uninstalled() {
    for last_step in [&["rm", "child", "--yes"][..], &["uninstall", "--yes"]] {
        let h = Home::new(NESTED);
        h.hanko(&["adopt", "~/code/kunde"]).unwrap();
        h.hanko(&["adopt", "~/code"]).unwrap();
        assert_eq!((h.email(KUNDE), h.email(OTHER)), ("child@x".into(), "parent@x".into()));
        h.hanko(last_step).unwrap();
        assert_eq!((h.email(KUNDE), h.email(OTHER)), ("child@x".into(), "parent@x".into()), "{last_step:?}");
    }
}

/// A folder path in a form hanko does not write: activating replaces its rule, also after a failed try.
#[test]
fn activating_a_cleaned_up_folder_leaves_no_old_rule() {
    let h = Home::new(&[]);
    h.hanko(&["add", "~/code/kunde", "--email", "kunde@x"]).unwrap();
    let config = h.path().join(".gitconfig");
    let store = h.path().join("Library/Application Support/io.github.timosg.hanko/profiles.json");
    let read = |f: &Path| std::fs::read_to_string(f).unwrap();
    for f in [&config, &store] {
        let messy = read(f).replace("~/code/kunde/", "~/code/x/../kunde/");
        assert!(messy.contains("x/../kunde"));
        std::fs::write(f, messy).unwrap();
    }
    // Someone else's file where the identity goes: refused, and nothing is forgotten.
    let identity = h.path().join(".gitconfig-kunde");
    let own = read(&identity);
    std::fs::write(&identity, "[user]\n").unwrap();
    assert!(h.hanko(&["activate", "kunde"]).is_err());
    assert!(read(&store).contains("x/../kunde"));
    std::fs::write(&identity, own).unwrap();

    h.hanko(&["activate", "kunde"]).unwrap();
    assert!(!read(&config).contains("..") && !read(&store).contains(".."), "{}", read(&config));
    assert_eq!(h.email(KUNDE), "kunde@x");
    h.hanko(&["rm", "kunde", "--yes"]).unwrap();
    assert!(!read(&config).contains("gitconfig-kunde"));
}

#[test]
fn which_names_the_source() {
    let h = Home::new(NESTED);
    let at = |p: &str| h.which(&h.path().join(p).to_string_lossy());
    let w = at(KUNDE);
    assert_eq!((w["source"].as_str(), w["folder"].as_str(), w["name"].as_str()), (Some("handmade"), Some("~/code/kunde/"), Some("N")));
    // Not a repo (yet): the same rule, by path.
    assert_eq!(at("code/kunde")["email"], "child@x");
    assert_eq!(at("elsewhere")["source"], "global");
    h.hanko(&["adopt", "~/code/kunde"]).unwrap();
    let w = at(KUNDE);
    assert_eq!((w["source"].as_str(), w["folder"].as_str()), (Some("folder"), Some("child")));
    // The repo's own setting beats every rule.
    let repo = h.path().join(KUNDE);
    h.run("/usr/bin/git", &["-C", &repo.to_string_lossy(), "config", "user.email", "local@x"]);
    assert_eq!((h.email(KUNDE).as_str(), at(KUNDE)["source"].as_str()), ("local@x", Some("repo")));
}

/// Several values for one setting: the last one counts, as in git. Line breaks stay harmless.
#[test]
fn which_takes_the_last_value() {
    let h = Home::new(&[]);
    let repo = h.path().join(KUNDE);
    let set = |key: &str, value: &str| assert!(h.run("/usr/bin/git", &["-C", &repo.to_string_lossy(), "config", "--add", key, value]).status.success());
    set("user.email", "first@x");
    set("user.email", "last@x");
    set("user.name", "A\nuser.email\nB");
    set("core.sshCommand", "ssh -i ~/.ssh/k");
    let w = h.which(&repo.to_string_lossy());
    assert_eq!((h.email(KUNDE).as_str(), w["email"].as_str()), ("last@x", Some("last@x")));
    assert_eq!((w["source"].as_str(), w["sshKey"].as_str()), (Some("repo"), Some("~/.ssh/k")));
    assert!(w["name"].as_str().unwrap().starts_with('A'), "{w}");
    // For a commit, git prefers these.
    set("author.email", "author@x");
    set("author.name", "Author");
    let w = h.which(&repo.to_string_lossy());
    assert_eq!((w["email"].as_str(), w["name"].as_str(), w["source"].as_str()), (Some("author@x"), Some("Author"), Some("repo")));
}

/// A worktree outside its folder: git goes by the main repo, and `which` names that folder.
/// A companion lies outside too and gets its folder with `hanko link`.
#[test]
fn worktrees_and_companions_outside_the_folder() {
    let h = Home::new(&[]);
    let s = |p: &str| h.path().join(p).to_string_lossy().into_owned();
    let git = |args: &[&str]| assert!(h.run("/usr/bin/git", args).status.success(), "{args:?}");
    let gitconfig = || std::fs::read_to_string(h.path().join(".gitconfig")).unwrap();
    git(&["-C", &s(KUNDE), "commit", "-q", "--allow-empty", "-m", "x"]);
    git(&["-C", &s(KUNDE), "worktree", "add", "-q", "--detach", &s("elsewhere/wt")]);
    git(&["init", "-q", &s(".mate/companions/c")]);
    std::fs::create_dir_all(s("code/kunde/repo/.mate")).unwrap();
    std::os::unix::fs::symlink(s(".mate/companions/c"), s("code/kunde/repo/.mate/companion")).unwrap();
    h.hanko(&["add", "~/code/kunde", "--email", "kunde@x"]).unwrap();

    assert_eq!(h.email("elsewhere/wt"), "kunde@x");
    let w = h.which(&s("elsewhere/wt"));
    assert_eq!((w["source"].as_str(), w["folder"].as_str()), (Some("folder"), Some("kunde")));
    assert!(h.hanko(&["link", "kunde", &s("elsewhere/wt")]).unwrap_err().contains("worktree"));

    // Found and suggested, but only assigned when asked to.
    let companions = || -> serde_json::Value { serde_json::from_str(&h.hanko(&["link", "--json"]).unwrap()).unwrap() };
    assert_eq!(companions(), serde_json::json!([{ "path": "~/.mate/companions/c/", "linkedFrom": ["kunde"], "folder": null, "suggested": null, "clear": false, "registered": false, "optedOut": false }]));
    assert!(h.hanko(&["link"]).unwrap().contains("hanko link kunde ~/.mate/companions/c/"));
    // Not in mate's own list: the link may come with a foreign repo, so nothing by itself.
    h.hanko(&["status", "--offline"]).unwrap();
    assert_eq!(h.email(".mate/companions/c"), "global@x");
    let before = gitconfig();

    // Not through the link in the repo: that may lead to any repo of the user.
    let e = h.hanko(&["link", "kunde", &s("code/kunde/repo/.mate/companion")]).unwrap_err();
    assert!(e.contains("leads to ~/.mate/companions/c/"), "{e}");
    assert_eq!(h.email(".mate/companions/c"), "global@x");
    h.hanko(&["link", "kunde", "~/.mate/companions/c"]).unwrap();
    assert_eq!(h.email(".mate/companions/c"), "kunde@x");
    assert_eq!(companions()[0]["folder"], "kunde");
    assert!(h.hanko(&["link", "kunde", "~/.mate/companions/c"]).unwrap_err().contains("already "));
    assert!(h.hanko(&["add", "~/.mate/companions/c", "--email", "o@x"]).unwrap_err().contains("already "));
    assert!(h.hanko(&["link", "kunde", "~"]).unwrap_err().contains("home folder"));
    let map = std::fs::read_to_string(h.path().join("Library/Application Support/io.github.timosg.hanko/folders.tsv")).unwrap();
    assert!(map.contains(&format!("{}/\t", s(".mate/companions/c"))), "{map}");

    // Edits and renames keep it, `unlink` leaves the folder as it was before.
    h.hanko(&["edit", "kunde", "--email", "neu@x", "--short", "k2"]).unwrap();
    assert_eq!((h.email(".mate/companions/c"), h.email(KUNDE)), ("neu@x".into(), "neu@x".into()));
    h.hanko(&["edit", "k2", "--email", "kunde@x", "--short", "kunde"]).unwrap();
    h.hanko(&["unlink", "~/.mate/companions/c"]).unwrap();
    assert_eq!(h.email(".mate/companions/c"), "global@x");
    assert_eq!(gitconfig(), before);
    assert!(h.hanko(&["unlink", "~/.mate/companions/c"]).is_err());

    // Removing the folder takes the link with it.
    h.hanko(&["link", "kunde", "~/.mate/companions/c"]).unwrap();
    h.hanko(&["rm", "kunde", "--yes"]).unwrap();
    assert!(!gitconfig().contains("includeIf"), "{}", gitconfig());
}

/// Repos with a remote, and companions in mate's list, for the tests below.
impl Home {
    fn s(&self, p: &str) -> String {
        self.path().join(p).to_string_lossy().into_owned()
    }

    fn repo(&self, p: &str, server: &str) {
        assert!(self.run("/usr/bin/git", &["init", "-q", &self.s(p)]).status.success());
        self.remote(p, "origin", server);
    }

    fn remote(&self, p: &str, name: &str, server: &str) {
        assert!(self.run("/usr/bin/git", &["-C", &self.s(p), "remote", "add", name, &format!("git@{server}:x/y.git")]).status.success());
    }

    /// `(name, server)` below `~/c/`, all in mate's list.
    fn companions(&self, list: &[(&str, &str)]) {
        for (name, server) in list {
            self.repo(&format!("c/{name}"), server);
        }
        self.register(&list.iter().map(|(n, _)| *n).collect::<Vec<_>>());
    }

    fn register(&self, names: &[&str]) {
        let list: String = names.iter().map(|n| format!("  - path: {}\n", self.s(&format!("c/{n}")))).collect();
        std::fs::create_dir_all(self.s(".mate")).unwrap();
        std::fs::write(self.s(".mate/config.yaml"), format!("version: 1\ncompanions:\n{list}projects:\n  - path: {}\n", self.s("c/foreign"))).unwrap();
    }

    fn link_from(&self, repo: &str, companion: &str) {
        std::fs::create_dir_all(self.s(&format!("{repo}/.mate"))).unwrap();
        std::os::unix::fs::symlink(self.s(&format!("c/{companion}")), self.s(&format!("{repo}/.mate/companion"))).unwrap();
    }

    fn add(&self, dir: &str, more: &[&str]) {
        self.hanko(&[&["add", &format!("~/{dir}"), "--email", &format!("{dir}@x")], more].concat()).unwrap();
    }

    fn status(&self) -> String {
        let out = self.run(env!("CARGO_BIN_EXE_hanko"), &["status", "--offline"]);
        assert!(out.status.success());
        String::from_utf8(out.stderr).unwrap()
    }

    /// Cheaper than `email`: git alone.
    fn mail(&self, repo: &str) -> String {
        self.git_get(repo, "user.email")
    }

    fn git_get(&self, repo: &str, key: &str) -> String {
        String::from_utf8(self.run("/usr/bin/git", &["-C", &self.s(repo), "config", key]).stdout).unwrap().trim().to_string()
    }

    fn list(&self) -> Vec<serde_json::Value> {
        serde_json::from_str(&self.hanko(&["link", "--json"]).unwrap()).unwrap()
    }
}

/// Companions in mate's list go to the only active folder on their server.
#[test]
fn companions_are_assigned_by_their_server() {
    let h = Home::new(&[]);
    for (p, server) in [("work/a", "firma.de"), ("work/b", "firma.de"), ("oss/a", "hub"), ("oss/b", "hub"), ("oss/c", "firma.de"), ("tie/a", "s1"), ("tie/b", "s2"), ("idle/a", "idle.de")] {
        h.repo(p, server);
    }
    // Forks count for `origin`, not for where they come from.
    h.remote("work/a", "upstream", "up");
    h.remote("work/b", "upstream", "up");
    h.companions(&[("firma", "ssh.firma.de"), ("up", "up"), ("tie", "s1"), ("idle", "idle.de"), ("local", "firma.de")]);
    h.repo("c/foreign", "firma.de");
    h.link_from("oss/c", "firma");
    h.link_from("work/a", "foreign");
    h.run("/usr/bin/git", &["-C", &h.s("c/local"), "config", "user.email", "local@x"]);

    h.add("idle", &["--gitlab", "idle.de", "--no-activate"]);
    h.add("tie", &["--gitlab", "s2"]);
    h.add("oss", &["--gitlab", "hub"]);
    assert_eq!(h.mail("c/firma"), "global@x", "oss links to it but lives elsewhere");
    // The folder that fits arrives: its companions follow right away.
    h.add("work", &["--gitlab", "firma.de"]);
    let backups = std::fs::read_dir(h.path()).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with(".gitconfig.bak-")).count();
    assert_eq!(h.email("c/firma"), "work@x");
    assert_eq!(["up", "tie", "idle", "foreign"].map(|c| h.mail(&format!("c/{c}"))), ["global@x"; 4]);
    // Its own e-mail stays, the login still comes.
    assert_eq!(h.mail("c/local"), "local@x");
    let list = h.list();
    let of = |name: &str| list.iter().find(|c| c["path"] == format!("~/c/{name}/")).unwrap();
    assert_eq!(of("local")["folder"], "work");
    assert_eq!((&of("idle")["suggested"], &of("idle")["folder"]), (&"idle".into(), &serde_json::Value::Null), "folder not active");
    // Fits, but only a repo's link names it (and another section of mate's file): never by itself.
    assert_eq!((&of("foreign")["suggested"], &of("foreign")["registered"], &of("foreign")["folder"]), (&"work".into(), &false.into(), &serde_json::Value::Null));
    assert!(backups <= 4, "one change per folder: {backups}");

    // A worktree of a companion, as Orca makes them, follows it.
    let firma = h.s("c/firma");
    assert!(h.run("/usr/bin/git", &["-C", &firma, "commit", "-q", "--allow-empty", "-m", "x"]).status.success());
    assert!(h.run("/usr/bin/git", &["-C", &firma, "worktree", "add", "-q", "--detach", &h.s("orca/wt")]).status.success());
    assert_eq!(h.email("orca/wt"), "work@x");

    // New in mate's list: the next overview picks it up, `--json` only reads.
    h.register(&["firma", "foreign"]);
    h.hanko(&["status", "--offline", "--json"]).unwrap();
    assert_eq!(h.mail("c/foreign"), "global@x");
    assert!(h.status().contains("~/c/foreign/ now belongs to “work”"));
    assert_eq!(h.mail("c/foreign"), "work@x");
}

/// An unpacked archive can bring any number of repos with any remotes. It gets no say in who a
/// companion belongs to, neither by itself nor against the folder that is set up for the server.
#[test]
fn repos_in_a_folder_do_not_decide_about_companions() {
    let h = Home::new(&[]);
    for n in 0..4 {
        h.repo(&format!("oss/archive/{n}"), "firma.de");
        h.repo(&format!("work/archive/{n}"), "elsewhere");
    }
    h.companions(&[("x", "firma.de")]);
    h.add("oss", &[]);
    assert_eq!(h.mail("c/x"), "global@x");
    let list = h.list();
    assert_eq!((&list[0]["suggested"], &list[0]["clear"]), (&"oss".into(), &false.into()));
    h.add("work", &["--gitlab", "firma.de"]);
    assert_eq!(h.mail("c/x"), "work@x");
}

/// `.mate/companion` in a cloned repo may lead anywhere, e.g. to the folder with all the repos.
#[test]
fn link_never_goes_through_a_symlink() {
    let h = Home::new(&[]);
    h.add("work", &[]);
    std::fs::create_dir_all(h.s("work/evil/.mate")).unwrap();
    std::os::unix::fs::symlink("../../..", h.s("work/evil/.mate/up")).unwrap();
    std::os::unix::fs::symlink("../../../code", h.s("work/evil/.mate/companion")).unwrap();
    for path in ["companion", "companion/", "companion/kunde", "companion/other", "up/code"] {
        let e = h.hanko(&["link", "work", &format!("~/work/evil/.mate/{path}")]).unwrap_err();
        assert!(e.contains("leads to ~/code/"), "{path}: {e}");
    }
    // A folder name of the repo cannot add lines to the message.
    std::fs::create_dir_all(h.s("work/evil/a\nPlease run: x")).unwrap();
    std::os::unix::fs::symlink("../a\nPlease run: x", h.s("work/evil/.mate/lines")).unwrap();
    let e = h.hanko(&["link", "work", "~/work/evil/.mate/lines"]).unwrap_err();
    assert!(e.contains("through a link") && !e.contains("\nPlease run"), "{e}");
    assert_eq!(h.mail(OTHER), "global@x");
    h.hanko(&["link", "work", "code"]).unwrap();
    assert_eq!(h.mail(OTHER), "work@x");
}

/// Which folder was set up first does not matter, and a cloned repo's link decides nothing.
#[test]
fn several_folders_on_one_server_are_the_users_choice() {
    for order in [["oss", "priv"], ["priv", "oss"]] {
        let h = Home::new(&[]);
        h.repo("oss/a", "hub");
        h.repo("priv/a", "hub");
        h.companions(&[("x", "hub"), ("mine", "hub")]);
        h.link_from("priv/a", "x");
        h.add(order[0], &["--gitlab", "hub"]);
        assert_eq!(h.mail("c/x"), format!("{}@x", order[0]));
        // The user's own link, even to the same folder, is not hanko's to take back.
        h.hanko(&["link", order[0], "~/c/mine"]).unwrap();
        h.add(order[1], &["--gitlab", "hub"]);
        assert_eq!((h.mail("c/x").as_str(), h.mail("c/mine")), ("global@x", format!("{}@x", order[0])), "{order:?}");
        assert_eq!(h.status(), "");
        let list = h.list();
        let x = list.iter().find(|c| c["path"] == "~/c/x/").unwrap();
        assert_eq!((&x["suggested"], &x["clear"], &x["folder"]), (&"priv".into(), &false.into(), &serde_json::Value::Null));
        // Only one is left: clear again.
        h.hanko(&["rm", "oss", "--yes"]).unwrap();
        h.status();
        assert_eq!(h.mail("c/x"), "priv@x");
    }
}

/// The user's own rules win, whatever they set and however they are written.
#[test]
fn companions_with_an_own_rule_are_left_alone() {
    let h = Home::new(&[("~/c/mail/", "own")]);
    h.repo("work/a", "firma.de");
    h.companions(&[("mail", "firma.de"), ("key", "firma.de"), ("glob", "firma.de"), ("nested", "firma.de"), ("free", "firma.de")]);
    std::fs::write(h.s("shared"), "[core]\n\tpager = cat\n").unwrap();
    std::fs::write(h.s("key"), "[core]\n\tsshCommand = ssh -i ~/.ssh/mine\n").unwrap();
    let mut c = std::fs::read_to_string(h.s(".gitconfig")).unwrap();
    c += "[include]\n\tpath = ~/shared\n";
    for dir in ["~/c/key/", "~/c/glob*/", "~/c/nested/sub/"] {
        c += &format!("[includeIf \"gitdir:{dir}\"]\n\tpath = ~/key\n");
    }
    std::fs::write(h.s(".gitconfig"), c).unwrap();
    let out = h.run(env!("CARGO_BIN_EXE_hanko"), &["add", "~/work", "--email", "work@x", "--gitlab", "firma.de", "--ssh-key", "~/.ssh/w"]);
    let err = String::from_utf8(out.stderr).unwrap();
    assert_eq!(h.mail("c/mail"), "own@x");
    for own in ["c/key", "c/glob"] {
        assert_eq!((h.mail(own).as_str(), h.git_get(own, "core.sshCommand").as_str()), ("global@x", "ssh -i ~/.ssh/mine"), "{own}");
    }
    // Cannot be linked because of a rule below it: said once per run, and it stops no other.
    assert!(err.contains("Could not link mate companion ~/c/nested/") && err.contains("~/c/free/ now belongs to “work”"), "{err}");
    assert_eq!((h.mail("c/nested"), h.mail("c/free")), ("global@x".into(), "work@x".into()));
    h.hanko(&["unlink", "~/c/nested"]).unwrap();
    assert_eq!(h.status(), "");
}

/// Only active folders count, so saving one without activating it changes nothing yet;
/// activating it checks the companions again.
#[test]
fn inactive_folders_neither_block_nor_keep_a_companion() {
    // On the same server: no second candidate until it is active.
    let h = Home::new(&[]);
    h.repo("oss/a", "hub");
    h.repo("priv/a", "hub");
    h.companions(&[("x", "hub")]);
    h.add("oss", &["--gitlab", "hub"]);
    h.add("priv", &["--gitlab", "hub", "--no-activate"]);
    assert_eq!(h.mail("c/x"), "oss@x");
    h.companions(&[("x2", "hub")]);
    h.register(&["x", "x2"]);
    h.status();
    assert_eq!(h.mail("c/x2"), "oss@x");
    h.hanko(&["activate", "priv"]).unwrap();
    assert_eq!((h.mail("c/x"), h.mail("c/x2")), ("global@x".into(), "global@x".into()));

    // Nested. Which repos lie where does not matter, only which server the folders are set up for.
    let h = Home::new(&[]);
    for (p, server) in [("work/kunde/a", "kunde.de"), ("work/kunde/b", "kunde.de"), ("work/own", "own.de")] {
        h.repo(p, server);
    }
    h.companions(&[("x", "kunde.de")]);
    h.add("work", &["--gitlab", "kunde.de"]);
    assert_eq!(h.mail("c/x"), "work@x");
    h.hanko(&["add", "~/work/kunde", "--email", "kunde@x", "--gitlab", "kunde.de", "--no-activate"]).unwrap();
    assert_eq!(h.mail("c/x"), "work@x");
    h.hanko(&["activate", "kunde"]).unwrap();
    assert_eq!(h.mail("c/x"), "global@x");
    h.hanko(&["edit", "work", "--gitlab", "own.de"]).unwrap();
    assert_eq!(h.mail("c/x"), "kunde@x");
}

/// An assignment that could not be taken back is tried again, although no folder changed since.
#[test]
fn a_failed_recheck_is_repeated() {
    let h = Home::new(&[]);
    h.repo("oss/a", "hub");
    h.repo("priv/a", "hub");
    h.companions(&[("x", "hub")]);
    h.add("oss", &["--gitlab", "hub"]);
    // Not hanko's file any more: the folder cannot be saved.
    let file = h.s(".gitconfig-oss");
    let managed = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, "[user]\n\temail = oss@x\n").unwrap();
    h.add("priv", &["--gitlab", "hub"]);
    assert_eq!(h.mail("c/x"), "oss@x");
    assert!(h.status().contains("Could not link mate companion ~/c/x/"));
    std::fs::write(&file, managed).unwrap();
    assert!(h.status().contains("now fits several folders"));
    assert_eq!(h.mail("c/x"), "global@x");
}

/// git reads `~/.config/git/config` too: rules there are the user's own, plain includes are not.
#[test]
fn own_rules_in_the_xdg_config_count() {
    let h = Home::new(&[]);
    h.repo("work/a", "firma.de");
    h.companions(&[("mail", "firma.de"), ("local", "firma.de"), ("free", "firma.de")]);
    std::fs::write(h.s(".gitconfig"), "[user]\n\tname = G\n").unwrap();
    std::fs::create_dir_all(h.s(".config/git")).unwrap();
    std::fs::write(h.s(".config/git/own"), "[user]\n\temail = own@x\n").unwrap();
    std::fs::write(h.s(".config/git/shared"), "[user]\n\temail = shared@x\n").unwrap();
    let rules = ["mail", "local"].map(|c| format!("[includeIf \"gitdir:~/c/{c}/\"]\n\tpath = own\n")).concat();
    std::fs::write(h.s(".config/git/config"), format!("[include]\n\tpath = shared\n{rules}")).unwrap();
    // What the repo sets for itself must not hide the rule.
    h.run("/usr/bin/git", &["-C", &h.s("c/local"), "config", "user.email", "local@x"]);
    h.add("work", &["--gitlab", "firma.de"]);
    assert_eq!((h.mail("c/mail"), h.mail("c/free")), ("own@x".into(), "work@x".into()));
    let list = h.list();
    let folder = |name: &str| &list.iter().find(|c| c["path"] == format!("~/c/{name}/")).unwrap()["folder"];
    assert_eq!((folder("mail"), folder("local")), (&serde_json::Value::Null, &serde_json::Value::Null));
}

/// git cannot read one companion's config: that one is reported, the others still move.
#[test]
fn one_broken_companion_stops_no_other() {
    let h = Home::new(&[]);
    for (p, server) in [("work/kunde/a", "kunde.de"), ("work/kunde/b", "kunde.de"), ("work/own", "own.de")] {
        h.repo(p, server);
    }
    h.companions(&[("moves", "kunde.de")]);
    h.add("work", &["--gitlab", "kunde.de"]);
    assert_eq!(h.mail("c/moves"), "work@x");
    h.hanko(&["edit", "work", "--gitlab", "own.de"]).unwrap();
    assert_eq!(h.mail("c/moves"), "work@x", "no better folder yet");
    h.companions(&[("broken", "kunde.de")]);
    h.register(&["broken", "moves"]);
    let config = h.s("c/broken/.git/config");
    std::fs::write(&config, std::fs::read_to_string(&config).unwrap() + "[[[\n").unwrap();
    let out = h.run(env!("CARGO_BIN_EXE_hanko"), &["add", "~/work/kunde", "--email", "kunde@x", "--gitlab", "kunde.de"]);
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(out.status.success() && err.contains("Could not link mate companion ~/c/broken/"), "{err}");
    assert_eq!(h.mail("c/moves"), "kunde@x");
}

/// An open window keeps its lock file, so removing that would allow a second window.
#[test]
fn uninstall_waits_for_the_window_to_close() {
    let h = Home::new(&[]);
    h.add("code", &[]);
    let data = h.path().join("Library/Application Support/io.github.timosg.hanko");
    let window = std::fs::File::create(data.join("app.lock")).unwrap();
    window.lock().unwrap();
    let before = std::fs::read_to_string(h.s(".gitconfig")).unwrap();
    assert!(h.hanko(&["uninstall", "--yes"]).unwrap_err().contains("window"));
    assert!(data.join("profiles.json").exists());
    assert_eq!(std::fs::read_to_string(h.s(".gitconfig")).unwrap(), before);
    drop(window);
    // The program stays, and hanko says how to delete it.
    let out = h.hanko(&["uninstall", "--yes"]).unwrap();
    assert!(out.contains("To delete it: rm ") && out.trim_end().ends_with("/hanko"), "{out}");
    assert!(!data.exists());
}

/// `unlink` sticks, also when the folder goes and comes back. A companion's path never stands
/// for the whole folder.
#[test]
fn taking_a_companion_out_is_final() {
    let h = Home::new(&[]);
    h.repo("work/a", "firma.de");
    h.companions(&[("a", "firma.de"), ("b", "firma.de")]);
    h.add("work", &["--gitlab", "firma.de"]);
    for cmd in [&["rm", "--yes", "~/c/a"][..], &["edit", "~/c/a", "--email", "no@x"], &["check", "~/c/a"]] {
        assert!(h.hanko(cmd).unwrap_err().contains("hanko unlink"), "{cmd:?}");
    }
    assert!(h.hanko(&["add", "~/c/a", "--email", "a@x"]).unwrap_err().contains("hanko unlink"));
    h.hanko(&["unlink", "~/c/a"]).unwrap();
    h.hanko(&["rm", "work", "--yes"]).unwrap();
    h.add("work", &["--gitlab", "firma.de"]);
    assert_eq!((h.mail("c/a"), h.mail("c/b")), ("global@x".into(), "work@x".into()));
    assert!(h.list().iter().any(|c| c["path"] == "~/c/a/" && c["optedOut"] == true));
    // Until the user says otherwise.
    h.hanko(&["link", "work", "~/c/a"]).unwrap();
    assert_eq!(h.mail("c/a"), "work@x");
    // Moved away and gone from mate's list: so is its rule.
    std::fs::rename(h.s("c/b"), h.s("c/b2")).unwrap();
    h.register(&["a", "b2"]);
    h.status();
    let c = std::fs::read_to_string(h.s(".gitconfig")).unwrap();
    assert!(!c.contains("~/c/b/") && c.contains("~/c/b2/"), "{c}");
    // Nothing of hanko's stays behind.
    h.hanko(&["uninstall", "--yes"]).unwrap();
    assert!(!h.path().join("Library/Application Support/io.github.timosg.hanko").exists());
}

/// Bare repo plus worktrees in one folder can be linked; a folder inside a repo gets a warning.
#[test]
fn link_knows_which_git_folder_counts() {
    let h = Home::new(&[]);
    h.add("work", &[]);
    std::fs::create_dir_all(h.s("proj")).unwrap();
    assert!(h.run("/usr/bin/git", &["init", "-q", "--bare", &h.s("proj/.bare")]).status.success());
    std::fs::write(h.s("proj/.git"), "gitdir: ./.bare\n").unwrap();
    // A first commit by hand: `worktree add --orphan` needs git 2.42, Apple's may be older.
    let git = |args: &[&str]| {
        let out = h.run("/usr/bin/git", &[&["-C", &h.s("proj")], args].concat());
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    let tree = git(&["hash-object", "-t", "tree", "-w", "/dev/null"]);
    let commit = git(&["commit-tree", &tree, "-m", "x"]);
    git(&["update-ref", "refs/heads/main", &commit]);
    git(&["worktree", "add", "-q", &h.s("proj/main"), "main"]);
    h.hanko(&["link", "work", "~/proj"]).unwrap();
    assert_eq!(h.email("proj/main"), "work@x");
    assert!(h.hanko(&["link", "work", "~/proj/main"]).unwrap_err().contains("worktree"));

    std::fs::create_dir_all(h.s("code/other/sub")).unwrap();
    assert!(h.hanko(&["link", "work", "~/code/other/sub"]).unwrap().contains("is inside the repo ~/code/other/"));
    assert_eq!(h.mail("code/other/sub"), "global@x");

    // The name of the git folder may come from an unpacked archive.
    let evil = "un\u{1b}]0;x\u{7}\nfake";
    std::fs::create_dir_all(h.path().join("un/sub")).unwrap();
    assert!(h.run("/usr/bin/git", &["init", "-q", "--bare", &h.s(&format!("un/{evil}"))]).status.success());
    std::fs::write(h.s("un/.git"), format!("gitdir: ./{evil}\n")).unwrap();
    let said = h.hanko(&["link", "work", "~/un/sub"]).unwrap();
    assert!(said.contains("is inside the repo ~/un/un]0;x fake/\n") && !said.chars().any(|c| c.is_control() && c != '\n'), "{said:?}");
}

/// An adopted folder with a link: removing or uninstalling gives back exactly the user's rule.
#[test]
fn links_of_an_adopted_folder_go_without_a_trace() {
    for last_step in [&["rm", "child", "--yes"][..], &["uninstall", "--yes"]] {
        let h = Home::new(&NESTED[1..]);
        let companion = h.path().join("c").to_string_lossy().into_owned();
        assert!(h.run("/usr/bin/git", &["init", "-q", &companion]).status.success());
        h.hanko(&["adopt", "~/code/kunde"]).unwrap();
        h.hanko(&["link", "child", &companion]).unwrap();
        assert_eq!((h.email("c"), h.email(KUNDE)), ("child@x".into(), "child@x".into()));
        h.hanko(last_step).unwrap();
        assert_eq!((h.email("c"), h.email(KUNDE)), ("global@x".into(), "child@x".into()), "{last_step:?}");
        assert_eq!(std::fs::read_to_string(h.path().join(".gitconfig")).unwrap().matches("includeIf").count(), 1);
    }
}

/// An unpacked archive brings its own `.git/config`. What it sets must not reach the terminal
/// as escape sequences (OSC 52 writes the clipboard) or as extra lines.
#[test]
fn repo_values_cannot_control_the_terminal() {
    let h = Home::new(&[]);
    let repo = h.path().join(OTHER);
    let evil = "[user]\n\tname = \"a\u{1b}]0;x\u{7}\\nb\"\n\temail = \"x\u{1b}]52;c;eA==\u{7}@y\"\n[core]\n\tsshCommand = ssh -i ~/k\u{1b}[2J\n";
    std::fs::write(repo.join(".git/config"), evil).unwrap();
    let repo = repo.to_string_lossy().into_owned();
    let which = h.run(env!("CARGO_BIN_EXE_hanko"), &["which", &repo]);
    h.hanko(&["add", &repo, "--email", "a@x"]).unwrap();
    let json = h.which(&repo);
    assert_eq!((json["name"].as_str(), json["email"].as_str()), (Some("a]0;x b"), Some("x]52;c;eA==@y")));
    // A relative path still means the current folder.
    assert_eq!(h.which(OTHER)["source"], "repo");
    let check = h.run(env!("CARGO_BIN_EXE_hanko"), &["check", "other"]);
    let (which, check) = (String::from_utf8(which.stdout).unwrap(), String::from_utf8(check.stdout).unwrap());
    assert!(which.starts_with("a]0;x b <x]52;c;eA==@y>\n") && which.contains("SSH: another SSH command"), "{which:?}");
    assert!(check.contains("Git returns x]52;c;eA==@y,"), "{check:?}");
    for out in [which, check] {
        assert!(!out.chars().any(|c| c.is_control() && c != '\n'), "{out:?}");
    }
}

/// gh cannot answer (here: broken config, same path as "not installed"): the folder's own token
/// must still leave the keychain, because nothing remembers it afterwards.
#[test]
fn own_github_token_is_deleted_even_if_gh_fails() {
    for last_step in [&["rm", "code", "--yes"][..], &["uninstall", "--yes"]] {
        let h = Home::new(&[]);
        let keychain = h.keychain().to_string_lossy().into_owned();
        let security = |args: &[&str]| h.run("/usr/bin/security", &[args, &[keychain.as_str()]].concat()).status.success();
        assert!(security(&["create-keychain", "-p", "test"]));
        h.hanko(&["add", "~/code", "--email", "a@x", "--github"]).unwrap();
        let list: serde_json::Value = serde_json::from_str(&h.hanko(&["list", "--json"]).unwrap()).unwrap();
        let id = list[0]["id"].as_str().unwrap();
        assert!(security(&["add-generic-password", "-s", "hanko-gh", "-a", id, "-w", "dummy"]));
        let cfg = h.path().join("Library/Application Support/io.github.timosg.hanko/cli").join(id).join("gh");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(Path::new(&cfg).join("hosts.yml"), "{ broken").unwrap();

        let find = ["find-generic-password", "-s", "hanko-gh", "-a", id];
        assert!(security(&find));
        // `uninstall` reports the gh failure through its exit code, `rm` as a warning.
        let out = h.hanko(last_step);
        assert!(!security(&find), "{last_step:?}: {out:?}");
    }
}

/// The keychain entry does not say which server its token is for. If it cannot be deleted, the
/// folder has to stay with its server, or the next status query would send the token to the new one.
#[test]
fn a_folder_with_an_undeletable_token_keeps_its_server() {
    let h = Home::new(&[]);
    h.hanko(&["add", "~/code", "--email", "a@x", "--github", "one.ghe.com"]).unwrap();
    // A keychain in a folder that cannot be written: its entries can be read, but not deleted.
    std::fs::create_dir(h.s("kc")).unwrap();
    std::os::unix::fs::symlink(h.s("kc/k"), h.keychain()).unwrap();
    let keychain = h.keychain().to_string_lossy().into_owned();
    let security = |args: &[&str]| h.run("/usr/bin/security", &[args, &[keychain.as_str()]].concat()).status.success();
    assert!(h.run("/usr/bin/security", &["create-keychain", "-p", "test", &h.s("kc/k")]).status.success());
    let list: serde_json::Value = serde_json::from_str(&h.hanko(&["list", "--json"]).unwrap()).unwrap();
    let id = list[0]["id"].as_str().unwrap().to_string();
    assert!(security(&["add-generic-password", "-s", "hanko-gh", "-a", &id, "-w", "dummy"]));
    let writable = |yes: bool| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(h.s("kc"), std::fs::Permissions::from_mode(if yes { 0o755 } else { 0o555 })).unwrap();
    };
    writable(false);
    let before = std::fs::read_to_string(h.s(".gitconfig-code")).unwrap();
    for change in [&["--github", "evil.ghe.com"][..], &["--no-login"]] {
        let e = h.hanko(&[&["edit", "code", "--email", "new@x"], change].concat()).unwrap_err();
        assert!(e.contains("stays with its current server"), "{e}");
        let list: serde_json::Value = serde_json::from_str(&h.hanko(&["list", "--json"]).unwrap()).unwrap();
        assert_eq!((list[0]["forgeHost"].as_str(), list[0]["gitUserEmail"].as_str()), (Some("one.ghe.com"), Some("a@x")));
        assert_eq!(std::fs::read_to_string(h.s(".gitconfig-code")).unwrap(), before);
    }
    writable(true);
    h.hanko(&["edit", "code", "--github", "other.ghe.com"]).unwrap();
    assert!(!security(&["find-generic-password", "-s", "hanko-gh", "-a", &id]));
}

/// This binary has no window: it has to say so instead of pretending to open one.
#[test]
fn app_without_a_window_is_an_error() {
    let h = Home::new(&[]);
    for args in [&["app"][..], &["app", "--foreground"]] {
        assert!(h.hanko(args).unwrap_err().contains("built without the app"), "{args:?}");
    }
}

/// Everything that can be refused about a login source is refused before a folder is created;
/// after that, a failed login leaves the folder set up.
#[test]
fn add_can_reuse_a_login() {
    let h = Home::new(&[]);
    let add = |dir: &str, more: &[&str]| h.hanko(&[&["add", dir, "--email", "a@x"], more].concat());
    let folders = || serde_json::from_str::<serde_json::Value>(&h.hanko(&["list", "--json"]).unwrap()).unwrap();
    add("~/code/a", &["--gitlab", "git.invalid"]).unwrap();
    add("~/code/plain", &[]).unwrap();

    assert!(add("~/code/b", &["--login-from", "global"]).unwrap_err().contains("--gitlab HOST"));
    assert!(add("~/code/b", &["--login-from", "plain"]).unwrap_err().contains("no sign-in"));
    assert!(add("~/code/b", &["--login-from", "nope"]).unwrap_err().contains("No folder"));
    for other in [&["--github"][..], &["--gitlab", "other.invalid"]] {
        let e = add("~/code/b", &[&["--login-from", "a"], other].concat()).unwrap_err();
        assert!(e.contains("“a” uses GitLab on git.invalid"), "{e}");
    }
    assert!(add("~/code/b", &["--login-from", "plain", "--github"]).unwrap_err().contains("no sign-in"));
    assert_eq!(folders().as_array().unwrap().len(), 2);

    // The server comes from the source folder, which is not signed in itself.
    let e = add("~/code/b", &["--login-from", "a"]).unwrap_err();
    assert!(e.contains("set up, but not signed in yet") && e.contains("“a” is not signed in to git.invalid"), "{e}");
    let b = folders().as_array().unwrap().iter().find(|f| f["name"] == "b").unwrap().clone();
    assert_eq!((b["forgeHost"].as_str(), b["applied"].as_bool()), (Some("git.invalid"), Some(true)));
    assert!(h.hanko(&["login", "b", "--from", "a", "--token-stdin"]).is_err());

    // Repeating the source's server is fine, also in other letter case.
    let e = add("~/code/c", &["--login-from", "a", "--gitlab", "Git.Invalid"]).unwrap_err();
    assert!(e.contains("set up, but not signed in yet"), "{e}");
}

#[test]
fn a_folder_named_global_is_not_mistaken_for_the_global_login() {
    let h = Home::new(&[]);
    for name in ["global", "b"] {
        h.hanko(&["add", &format!("~/code/{name}"), "--email", "a@x", "--gitlab", "git.invalid"]).unwrap();
    }
    let from = |source: &str| h.hanko(&["login", "b", "--from", source]).unwrap_err();
    let e = from("global");
    assert!(e.contains("ambiguous") && e.contains("~/code/global/"), "{e}");
    assert!(from("~/code/global").contains("“global” is not signed in to git.invalid"));
    assert!(!from("global:max").contains("ambiguous"));
}

/// `gh auth logout` revokes a browser login's token on the server. When a folder has taken that
/// token over, removing the global login must not do that. The server does not exist, so a
/// logout that tries to revoke fails.
#[test]
fn global_logout_keeps_a_reused_token_valid() {
    if !["/opt/homebrew/bin/gh", "/usr/local/bin/gh"].iter().any(|p| Path::new(p).exists()) {
        return;
    }
    let h = Home::new(&[]);
    let token = "gho_dummydummydummydummydummydummydummy1";
    let hosts = h.path().join(".config/gh/hosts.yml");
    std::fs::create_dir_all(hosts.parent().unwrap()).unwrap();
    std::fs::write(&hosts, format!("ghe.invalid:\n    users:\n        max:\n            oauth_token: {token}\n    user: max\n    oauth_token: {token}\n")).unwrap();
    let keychain = h.keychain().to_string_lossy().into_owned();
    let security = |args: &[&str]| h.run("/usr/bin/security", &[args, &[keychain.as_str()]].concat()).status.success();
    assert!(security(&["create-keychain", "-p", "test"]));
    h.hanko(&["add", "~/code", "--email", "a@x", "--github"]).unwrap();
    // A server that does not exist, as an earlier version allowed.
    let store = h.path().join("Library/Application Support/io.github.timosg.hanko/profiles.json");
    std::fs::write(&store, std::fs::read_to_string(&store).unwrap().replace("github.com", "ghe.invalid")).unwrap();
    let list: serde_json::Value = serde_json::from_str(&h.hanko(&["list", "--json"]).unwrap()).unwrap();
    let id = list[0]["id"].as_str().unwrap();
    assert!(security(&["add-generic-password", "-s", "hanko-gh", "-a", id, "-w", token]));

    h.hanko(&["global", "logout", "github", "ghe.invalid"]).unwrap();
    assert!(!std::fs::read_to_string(&hosts).unwrap().contains("ghe.invalid"));
    assert!(security(&["find-generic-password", "-s", "hanko-gh", "-a", id]));
}

/// Stand-ins for gh, glab and curl in `~/bin`. The account is the token's part after `_`.
/// `~/gh-global` and `~/glab-global/token` hold the global logins, `~/gh.log` gh's logouts.
struct Tools(Home);

const GH: &str = r#"
own=${GH_TOKEN:-$GH_ENTERPRISE_TOKEN}
global=$HOME/gh-global
case "$1 $2" in
"auth status")
  if [ -n "$own" ]; then t=$own src=GH_TOKEN
  elif [ -z "$GH_CONFIG_DIR" ] && [ -f "$global" ]; then t=$(cat "$global") src=keyring
  else echo '{"hosts":{}}'; exit; fi
  echo "{\"hosts\":{\"github.com\":[{\"state\":\"success\",\"active\":true,\"login\":\"${t#*_}\",\"tokenSource\":\"$src\"}]}}" ;;
"auth token") cat "$global" && if [ -f "$HOME/gh-renews" ]; then echo "! this token will expire" >&2; fi ;;
"auth logout")
  echo "$*" >> "$HOME/gh.log"
  case "$*" in *--no-revoke*) if [ -f "$HOME/gh-old" ]; then echo "unknown flag: --no-revoke" >&2; exit 1; fi ;; esac
  rm "$global" ;;
"config set") ;;
*) exit 2 ;;
esac
"#;

const GLAB: &str = r#"
dir=${GLAB_CONFIG_DIR:-$HOME/glab-global}
case "$1 $2" in
"auth status")
  if [ -f "$dir/down" ]; then echo "x git.x: API call failed: 502"; echo "✓ Token found: ***"; exit 1; fi
  [ -f "$dir/token" ] || { echo "x No token found"; exit 1; }
  t=$(cat "$dir/token"); echo "Logged in to git.x as ${t#*_} (keyring)" ;;
"auth login") mkdir -p "$dir"; cat > "$dir/token"; t=$(cat "$dir/token"); printf 'hosts:\n    git.x:\n        user: %s\n' "${t#*_}" > "$dir/config.yml" ;;
"auth logout") echo "$*" >> "$HOME/glab.log"; rm -f "$dir/token" "$dir/down" ;;
"config get") case "$3" in token) cat "$dir/token" ;; is_oauth2) [ ! -f "$dir/oauth" ] || echo true ;; esac ;;
*) exit 2 ;;
esac
"#;

/// The server: every token is valid and belongs to the account in its name. Unless `~/down` or `~/refused` exists.
const CURL: &str = r#"
IFS= read -r header
name=${header#*_}
for url; do :; done
if [ -f "$HOME/down" ]; then echo "curl: (6) Could not resolve host" >&2; exit 6; fi
if [ -f "$HOME/refused" ]; then printf '{"message":"401 Unauthorized"}\n\n401'; exit; fi
case "$url" in */personal_access_tokens/self) printf '{"scopes":[%s]}\n\n200' "$(cat "$HOME/scopes" 2>/dev/null)"; exit ;; esac
printf '{"login":"%s","username":"%s"}\n\n200' "$name" "$name"
"#;

impl Tools {
    /// With the folders `a` and `b` on `server`.
    fn new(server: &[&str]) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let t = Tools(Home::new(&[]));
        for (name, script) in [("gh", GH), ("glab", GLAB), ("curl", CURL)] {
            t.write(&format!("bin/{name}"), &format!("#!/bin/sh{script}"));
            std::fs::set_permissions(t.0.path().join("bin").join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert!(t.0.run("/usr/bin/security", &["create-keychain", "-p", "test", &t.0.keychain().to_string_lossy()]).status.success());
        for name in ["a", "b"] {
            t.0.hanko(&[&["add", &format!("~/code/{name}"), "--email", "a@x"], server].concat()).unwrap();
        }
        t
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.0.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn read(&self, file: &str) -> Option<String> {
        std::fs::read_to_string(self.0.path().join(file)).ok()
    }

    /// `hanko login <args>`, with `token` on stdin.
    fn login(&self, args: &[&str], token: &str) -> Result<String, String> {
        self.write("stdin", token);
        let home = self.0.path();
        let out = Command::new(env!("CARGO_BIN_EXE_hanko"))
            .arg("login")
            .args(args)
            .current_dir(&home)
            .env("HOME", &home)
            .env("HANKO_NO_UPDATE_CHECK", "1")
            .env("HANKO_TEST_BIN", home.join("bin"))
            .env("HANKO_KEYCHAIN", self.0.keychain())
            .env_remove("HANKO_DATA_DIR")
            .stdin(std::fs::File::open(home.join("stdin")).unwrap())
            .output()
            .unwrap();
        if out.status.success() { Ok(String::from_utf8(out.stdout).unwrap()) } else { Err(String::from_utf8(out.stderr).unwrap()) }
    }

    /// `hanko <args>` with the stand-ins (`self.0.hanko` would find the real gh and glab). All it prints.
    fn hanko(&self, args: &[&str]) -> String {
        let home = self.0.path();
        let out = Command::new(env!("CARGO_BIN_EXE_hanko"))
            .args(args)
            .current_dir(&home)
            .env("HOME", &home)
            .env("HANKO_NO_UPDATE_CHECK", "1")
            .env("HANKO_TEST_BIN", home.join("bin"))
            .env("HANKO_KEYCHAIN", self.0.keychain())
            .env_remove("HANKO_DATA_DIR")
            .output()
            .unwrap();
        String::from_utf8([out.stdout, out.stderr].concat()).unwrap()
    }

    /// The folder's token in hanko's own keychain entry.
    fn stored(&self, folder: &str) -> Option<String> {
        let list: serde_json::Value = serde_json::from_str(&self.0.hanko(&["list", "--json"]).unwrap()).unwrap();
        let id = list.as_array().unwrap().iter().find(|f| f["name"] == folder).unwrap()["id"].as_str().unwrap().to_string();
        let accounts = [("hanko-gh", id.clone()), ("hanko-glab", format!("{id}@git.x"))];
        accounts.iter().find_map(|(service, account)| {
            let out = self.0.run("/usr/bin/security", &["find-generic-password", "-s", service, "-a", account, "-w", &self.0.keychain().to_string_lossy()]);
            out.status.success().then(|| String::from_utf8(out.stdout).unwrap().trim().to_string())
        })
    }

    /// The configuration of glab or gh in the folder.
    fn config(&self, folder: &str, tool: &str) -> PathBuf {
        let list: serde_json::Value = serde_json::from_str(&self.0.hanko(&["list", "--json"]).unwrap()).unwrap();
        let id = list.as_array().unwrap().iter().find(|f| f["name"] == folder).unwrap()["id"].as_str().unwrap().to_string();
        self.0.path().join("Library/Application Support/io.github.timosg.hanko/cli").join(id).join(tool)
    }

    /// As hanko up to 0.7 left a sign-in with glab: the token is in the entry that all folders share.
    fn signed_in_with_0_7(&self, folder: &str, token: &str) {
        let dir = self.config(folder, "glab");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("token"), token).unwrap();
        std::fs::write(dir.join("config.yml"), format!("git_protocol: ssh\nhosts:\n    git.x:\n        user: {}\n        use_keyring: \"true\"\n", token.split_once('_').unwrap().1)).unwrap();
    }

    /// `gh` or `glab` as typed in the terminal in `dir`: exit code, output, messages.
    fn typed(&self, dir: &str, command: &[&str], env: &[(&str, &str)]) -> (i32, String, String) {
        self.typed_with(dir, command, env, std::process::Stdio::null())
    }

    fn typed_with(&self, dir: &str, command: &[&str], env: &[(&str, &str)], stdin: std::process::Stdio) -> (i32, String, String) {
        let home = self.0.path();
        let mut c = self.0.command(home.join(".local/bin").join(command[0]).to_str().unwrap(), &command[1..]);
        let out = c.current_dir(home.join(dir)).env("PATH", "/usr/bin:/bin").envs(env.iter().copied()).stdin(stdin).output().unwrap();
        (out.status.code().unwrap_or(-1), String::from_utf8(out.stdout).unwrap().trim().to_string(), String::from_utf8(out.stderr).unwrap().trim().to_string())
    }

    /// The keychain can be read but not changed.
    fn freeze_keychain(&self, yes: bool) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(self.0.path().join("keys"), std::fs::Permissions::from_mode(if yes { 0o555 } else { 0o755 })).unwrap();
    }
}

#[test]
fn reuses_a_github_login_and_keeps_the_source() {
    let t = Tools::new(&["--github"]);
    t.write("gh-global", "gho_max");
    // The token has to belong to the account that was asked for.
    let e = t.login(&["a", "--from", "global:work"], "").unwrap_err();
    assert!(e.contains("belongs to max, not to work"), "{e}");
    assert_eq!(t.stored("a"), None);

    assert!(t.login(&["a", "--from", "global"], "").unwrap().contains(" as max"));
    t.login(&["b", "--from", "a"], "").unwrap();
    assert_eq!((t.stored("a"), t.stored("b")), (Some("gho_max".into()), Some("gho_max".into())));
    assert_eq!((t.read("gh-global"), t.read("gh.log")), (Some("gho_max".into()), None));
}

/// Switching accounts needs no logout first, and a failed attempt leaves the old login alone.
#[test]
fn signed_in_folder_switches_accounts() {
    let t = Tools::new(&["--github"]);
    t.login(&["a", "--token-stdin"], "ghp_max").unwrap();
    t.login(&["b", "--token-stdin"], "ghp_work").unwrap();
    t.login(&["a", "--from", "global"], "").unwrap_err();
    assert_eq!(t.stored("a").as_deref(), Some("ghp_max"));
    assert!(t.login(&["a", "--from", "b"], "").unwrap().contains(" as work"));
    assert_eq!((t.stored("a"), t.stored("b")), (Some("ghp_work".into()), Some("ghp_work".into())));

    // The same with GitLab.
    let t = Tools::new(&["--gitlab", "git.x"]);
    t.login(&["a", "--token-stdin"], "glpat_max").unwrap();
    t.login(&["b", "--token-stdin"], "glpat_mara").unwrap();
    assert!(t.login(&["a", "--token-stdin"], "glpat_work").unwrap().contains(" as work"));
    assert_eq!((t.stored("a"), t.stored("b")), (Some("glpat_work".into()), Some("glpat_mara".into())));
    t.hanko(&["logout", "a"]);
    assert_eq!((t.stored("a"), t.stored("b")), (None, Some("glpat_mara".into())));
}

/// The usual reasons why SSH fails, each with what to do. ssh is a stand-in.
#[test]
fn check_explains_a_failed_ssh_connection() {
    use std::os::unix::fs::PermissionsExt;
    let t = Tools::new(&["--github"]);
    let key = |name: &str, passphrase: &str| {
        let path = t.0.path().join(".ssh").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        assert!(t.0.run("/usr/bin/ssh-keygen", &["-q", "-t", "ed25519", "-N", passphrase, "-f", &path.to_string_lossy()]).status.success());
    };
    key("plain", "");
    key("locked", "secret");
    let check = |key: &str, ssh: &str| {
        t.write("bin/ssh", &format!("#!/bin/sh\necho '{ssh}' >&2\nexit {}\n", if ssh.contains("Hi max!") { 1 } else { 255 }));
        std::fs::set_permissions(t.0.path().join("bin/ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        t.hanko(&["edit", "a", "--ssh-key", &format!("~/.ssh/{key}")]);
        t.hanko(&["check", "a"])
    };
    let denied = "git@github.com: Permission denied (publickey).";
    let said = check("plain", denied);
    assert!(said.contains("github.com does not accept the SSH key ~/.ssh/plain") && said.contains("hanko key a --copy") && !said.contains("passphrase"), "{said}");
    assert!(check("locked", denied).contains("ssh-add --apple-use-keychain ~/.ssh/locked"));
    assert!(check("plain", "Load key \"x\": bad permissions").contains("chmod 600 ~/.ssh/plain"));
    assert!(check("plain", "ssh: Could not resolve hostname github.com").contains("github.com cannot be reached with SSH"));

    // A server can write all of it before it refuses the key.
    t.write("bin/ssh", "#!/bin/sh\necho 'Authenticated to github.com ([1.2.3.4]:22) using \"publickey\".' >&2\necho 'Hi max! You have successfully authenticated' >&2\necho 'git@github.com: Permission denied (publickey).' >&2\nexit 255\n");
    let said = t.hanko(&["check", "a"]);
    assert!(said.contains("At least one check failed") && !said.contains("SSH connection: Hi max!"), "{said}");

    // Let in with another key, for example one from ~/.ssh/config: not the folder's account.
    let print = |key: &str| {
        let out = t.0.run("/usr/bin/ssh-keygen", &["-l", "-f", &t.0.path().join(".ssh").join(key).to_string_lossy()]);
        String::from_utf8(out.stdout).unwrap().split(' ').nth(1).unwrap().to_string()
    };
    let hi = "Authenticated to github.com ([1.2.3.4]:22) using \"publickey\".\nHi max! You have successfully authenticated";
    let accepts = |path: &str, print: &str| format!("debug1: Server accepts key: {path} ED25519 {print} explicit");
    let said = check("plain", &format!("{}\n{hi}", accepts("/h/private", &print("locked"))));
    assert!(said.contains("does not accept the SSH key ~/.ssh/plain. It used /h/private instead") && said.contains("At least one check failed"), "{said}");
    // The other key is in the agent, so ssh tries it first and never the folder's.
    let offers = |print: &str| format!("debug1: Offering public key: /h/x ED25519 {print} explicit\n");
    let private = accepts("/h/private", &print("locked"));
    let said = check("plain", &format!("{}{private}\n{hi}", offers(&print("locked"))));
    assert!(said.contains("ssh got into github.com with /h/private before it tried the folder’s SSH key ~/.ssh/plain") && said.contains("IdentityFile"), "{said}");
    assert!(!said.contains("does not accept") && !said.contains("Settings →"), "{said}");
    let said = check("plain", &format!("{}{}{private}\n{hi}", offers(&print("plain")), offers(&print("locked"))));
    assert!(said.contains("does not accept the SSH key ~/.ssh/plain. It used /h/private instead"), "{said}");
    // Old keys without a `.pub` file: ssh only names the file.
    let tried = format!("debug1: Trying private key: {}\n", t.0.path().join(".ssh/plain").display());
    let said = check("plain", &format!("{}{tried}{private}\n{hi}", offers(&print("locked"))));
    assert!(said.contains("does not accept the SSH key ~/.ssh/plain. It used /h/private instead"), "{said}");
    let said = check("plain", &format!("Load key \"x\": bad permissions\n{private}\n{hi}"));
    assert!(said.contains("chmod 600 ~/.ssh/plain") && said.contains("It used /h/private instead"), "{said}");
    // The folder's own key, also under another path.
    let said = check("plain", &format!("{}\n{hi}", accepts("/h/link", &print("plain"))));
    assert!(!said.contains("instead"), "{said}");
    // The server knows the key, but ssh cannot use it.
    let said = check("locked", &format!("{}\n{denied}", accepts("/h/x", &print("locked"))));
    assert!(said.contains("ssh cannot unlock the SSH key ~/.ssh/locked") && !said.contains("does not accept"), "{said}");
    let said = check("plain.pub", &format!("{}\nLoad key \"x\": bad permissions\n{denied}", accepts("/h/x", &print("plain"))));
    assert!(said.contains("ssh does not get the private key for ~/.ssh/plain.pub") && !said.contains("chmod") && !said.contains("bad permissions"), "{said}");
    let said = check("locked", &format!("{}\n{}\n{hi}", accepts("/h/x", &print("locked")), accepts("/h/private", &print("plain"))));
    assert!(said.contains("ssh cannot unlock the SSH key ~/.ssh/locked. It used /h/private instead"), "{said}");

    // Another port or name of the server comes from the repos of the folder.
    let git = |args: &[&str]| assert!(t.0.run("/usr/bin/git", args).status.success(), "{args:?}");
    git(&["init", "-q", "code/a/r"]);
    git(&["-C", "code/a/r", "remote", "add", "origin", "ssh://git@ssh.github.com:443/o/r.git"]);
    // hanko knows the key of that address as well.
    let said = check("plain", "Host key verification failed.");
    assert!(said.contains("The host key of ssh.github.com is not the published one") && !said.contains("Run `ssh"), "{said}");

    // Options of a rule by hand, such as a jump host, count here as for git.
    let config = t.0.path().join(".gitconfig");
    let rule = "[includeIf \"gitdir:~/code/jump/\"]\n\tpath = ~/.gitconfig-jump\n";
    std::fs::write(&config, std::fs::read_to_string(&config).unwrap() + rule).unwrap();
    std::fs::write(t.0.path().join(".gitconfig-jump"), "[user]\n\temail = j@x\n[core]\n\tsshCommand = ssh -i ~/.ssh/plain -o ProxyJump=hop\n").unwrap();
    t.hanko(&["adopt", "~/code/jump"]);
    t.hanko(&["edit", "jump", "--github"]);
    t.write("bin/ssh", "#!/bin/sh\ncase \"$*\" in *\" -T -o ProxyJump=hop git@github.com\") echo 'Authenticated to github.com ([1.2.3.4]:22) using \"publickey\".'; echo \"Hi max! You've successfully authenticated\" ;; *) echo \"$*\" ;; esac >&2\n");
    let said = t.hanko(&["check", "jump"]);
    assert!(said.contains("SSH connection: Hi max!"), "{said}");

    // The same words from ssh can be about the jump host.
    t.write("bin/ssh", "#!/bin/sh\nprintf 'debug1: Executing proxy command: exec x\\nHost key verification failed.\\n' >&2\nexit 255\n");
    let said = t.hanko(&["check", "jump"]);
    assert!(said.contains("did not get past the jump host") && said.contains("`ssh -T -o ProxyJump=hop git@github.com`") && !said.contains("published"), "{said}");
}

/// ssh is a stand-in that writes its arguments to `ssh.log`.
fn ssh_logs(t: &Tools, script: &str) {
    use std::os::unix::fs::PermissionsExt;
    t.write("bin/ssh", &format!("#!/bin/sh\necho \"$*\" >> \"$HOME/ssh.log\"\n{script}\n"));
    std::fs::set_permissions(t.0.path().join("bin/ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// One old repo with another port does not decide for all, and no command names its port.
#[test]
fn most_repos_decide_the_address_for_ssh() {
    let t = Tools::new(&["--gitlab", "git.example.com", "--new-key"]);
    ssh_logs(&t, "echo 'Host key verification failed.' >&2; exit 255");
    let repo = |name: &str, url: &str| {
        for args in [&["init", "-q", name][..], &["-C", name, "remote", "add", "origin", url]] {
            assert!(t.0.run("/usr/bin/git", args).status.success());
        }
    };
    repo("code/a/0-old", "ssh://git@git.example.com:2222/o/old.git");
    for name in ["1", "2", "3", "4"] {
        repo(&format!("code/a/{name}"), &format!("git@git.example.com:o/{name}.git"));
    }
    repo("code/a/web", "https://git.example.com/o/web.git");
    let said = t.hanko(&["check", "a"]);
    assert!(said.contains("Run `ssh -T git@git.example.com`"), "{said}");
    let log = t.read("ssh.log").unwrap();
    assert!(!said.contains("2222") && !log.contains("2222") && log.contains(" -T git@git.example.com"), "{said}{log}");
}

/// A folder with a key but no sign-in: the server comes from its repos, if it is a public one.
#[test]
fn check_tests_the_key_without_a_sign_in() {
    use std::os::unix::fs::PermissionsExt;
    let t = Tools::new(&["--new-key"]);
    t.write("bin/ssh", "#!/bin/sh\necho \"$*\" >> \"$HOME/ssh.log\"\necho 'git@x: Permission denied (publickey).' >&2\nexit 255\n");
    std::fs::set_permissions(t.0.path().join("bin/ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let repo = |name: &str, url: &str| {
        for args in [&["init", "-q", name][..], &["-C", name, "remote", "add", "origin", url]] {
            assert!(t.0.run("/usr/bin/git", args).status.success());
        }
    };
    // A server of its own may come from anyone: never asked.
    repo("code/a/foreign", "git@evil.example:o/r.git");
    let said = t.hanko(&["check", "a"]);
    assert!(said.contains("The key was not tested, because no server is set") && t.read("ssh.log").is_none(), "{said}");
    // As many here as there: no server leads.
    repo("code/a/own", "git@github.com:o/r.git");
    let said = t.hanko(&["check", "a"]);
    assert!(said.contains("The key was not tested") && t.read("ssh.log").is_none(), "{said}");
    repo("code/a/own2", "ssh://git@ssh.github.com:443/o/r2.git");
    let said = t.hanko(&["check", "a"]);
    assert!(said.contains("github.com does not accept the SSH key ~/.ssh/id_ed25519_a") && said.contains("No GitLab or GitHub set up"), "{said}");
    assert!(t.read("ssh.log").unwrap().lines().all(|l| !l.contains("evil")));
}

/// Git never uses the key for a public clone over https, and a repo with its own key says nothing about it.
#[test]
fn check_tests_no_key_where_the_folder_does_not_use_it() {
    let t = Tools::new(&["--new-key"]);
    ssh_logs(&t, "echo 'git@x: Permission denied (publickey).' >&2; exit 255");
    let repo = |name: &str, url: &str| {
        for args in [&["init", "-q", name][..], &["-C", name, "remote", "add", "origin", url]] {
            assert!(t.0.run("/usr/bin/git", args).status.success());
        }
    };
    let passes = || {
        let out = t.0.run(env!("CARGO_BIN_EXE_hanko"), &["check", "a"]);
        let said = String::from_utf8(out.stdout).unwrap();
        assert!(out.status.success() && said.contains("The key was not tested") && !said.contains("github.com") && t.read("ssh.log").is_none(), "{said}");
    };
    repo("code/a/public", "https://github.com/o/r.git");
    passes();
    for n in 1..=5 {
        repo(&format!("code/a/team/r{n}"), &format!("git@git.company.example:team/r{n}.git"));
    }
    passes();
    repo("code/a/fork", "git@github.com:o/fork.git");
    passes();
    // Only the repos that use the folder's key count.
    for n in 1..=5 {
        assert!(t.0.run("/usr/bin/git", &["-C", &format!("code/a/team/r{n}"), "remote", "set-url", "origin", "git@github.com:o/r.git"]).status.success());
        assert!(t.0.run("/usr/bin/git", &["-C", &format!("code/a/team/r{n}"), "config", "core.sshCommand", "ssh -i ~/.ssh/other"]).status.success());
    }
    repo("code/a/x", "git@git.company.example:team/x.git");
    let said = t.hanko(&["check", "a"]);
    assert!(said.contains("The key was not tested") && t.read("ssh.log").is_none(), "{said}");
}

/// With `GIT_CONFIG_GLOBAL`, git reads that file and not `~/.gitconfig`, unless it includes it.
#[test]
fn another_global_config_is_named() {
    let h = Home::new(&[]);
    let run = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_hanko"));
        c.args(args).current_dir(h.path()).env("HOME", h.path()).env("HANKO_NO_UPDATE_CHECK", "1").env("HANKO_TEST_BIN", h.path().join("bin")).env("HANKO_KEYCHAIN", h.keychain());
        let out = c.env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", h.path().join("other")).env_remove("HANKO_DATA_DIR").output().unwrap();
        String::from_utf8([out.stdout, out.stderr].concat()).unwrap()
    };
    std::fs::write(h.path().join("other"), "[user]\n\temail = other@x\n").unwrap();
    for args in [&["add", "~/code", "--name", "N", "--email", "a@x"][..], &["status", "--offline"], &["activate", "code"], &["check", "code"], &["which", KUNDE]] {
        let said = run(args);
        assert!(said.contains("sets GIT_CONFIG_GLOBAL") && !said.contains("hanko activate code"), "{args:?}: {said}");
    }
    std::fs::write(h.path().join("other"), "").unwrap();
    let said = run(&["global", "set", "--name", "N", "--email", "new@x"]);
    assert!(said.contains("was not changed: this terminal sets GIT_CONFIG_GLOBAL") && !h.which(OTHER)["email"].as_str().unwrap().contains("new@x"), "{said}");
    std::fs::write(h.path().join("other"), "[include]\n\tpath = ~/.gitconfig\n").unwrap();
    assert!(!run(&["status", "--offline"]).contains("GIT_CONFIG_GLOBAL") && run(&["check", "code"]).contains("a@x ✓"));
}

/// A worktree uses the addresses and the key of its main repo, and can have a key of its own.
#[test]
fn check_looks_at_the_key_of_a_worktree() {
    let t = Tools::new(&["--gitlab", "git.example", "--new-key"]);
    ssh_logs(&t, "exit 1");
    let git = |args: &[&str]| assert!(t.0.run("/usr/bin/git", args).status.success(), "{args:?}");
    git(&["init", "-q", "main"]);
    git(&["-C", "main", "commit", "-q", "--allow-empty", "-m", "x"]);
    git(&["-C", "main", "worktree", "add", "-q", "../code/a/wt"]);
    git(&["-C", "main", "config", "core.sshCommand", "ssh -i ~/.ssh/old"]);
    let said = t.hanko(&["check", "a"]);
    assert!(said.contains("~/code/a/wt: SSH key ~/.ssh/old, set in the repo itself"), "{said}");
}

/// Git over https asks hanko's wrapper for the account of the folder, and only there.
#[test]
fn git_uses_the_folders_sign_in_over_https() {
    let t = Tools::new(&["--github"]);
    // hanko answers itself: the real tools are not asked.
    for (tool, script) in [("gh", GH), ("glab", GLAB)] {
        t.write(&format!("bin/{tool}"), &format!("#!/bin/sh\nif [ \"$2\" = git-credential ]; then echo \"$3\" >> \"$HOME/kept\"; exit 1; fi\n{script}"));
    }
    let home = t.0.path();
    // Stands in for the keychain of the Mac. Whatever git gives it would count everywhere.
    t.write("stored.sh", "#!/bin/sh\nif [ \"$1\" = get ]; then cat >/dev/null; printf 'username=mac\\npassword=mac\\n'; else echo \"$1\" >> \"$HOME/leaked\"; cat >> \"$HOME/leaked\"; fi\n");
    let git = |args: &[&str]| assert!(t.0.run("/usr/bin/git", args).status.success(), "{args:?}");
    let stored = format!("!sh '{}'", home.join("stored.sh").display());
    git(&["config", "--global", "credential.helper", &stored]);
    t.0.hanko(&["add", "~/code/c", "--email", "c@x", "--gitlab", "git.x"]).unwrap();
    for repo in ["code/a/r", "code/b/r", "code/c/r", "out"] {
        git(&["init", "-q", repo]);
    }
    let ask = |repo: &str, verb: &str, q: &str| {
        t.write("q", q);
        let out = Command::new("/bin/sh")
            .args(["-c", "git -C \"$1\" credential $2 < q", "sh", repo, verb])
            .current_dir(&home)
            .env("HOME", &home)
            .env("HANKO_NO_UPDATE_CHECK", "1")
            // As in an app from the Dock.
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("HANKO_KEYCHAIN", t.0.keychain())
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).lines().find_map(|l| l.strip_prefix("password=").map(str::to_string)).unwrap_or_default()
    };
    let password = |repo: &str, address: &str| ask(repo, "fill", &format!("url={address}\n\n"));
    let (gh, glab) = ("https://github.com/o/r.git", "https://git.x/o/r.git");

    // Signed in before the wrappers are there: they bring it.
    t.login(&["a", "--token-stdin"], "ghp_max").unwrap();
    assert_eq!(password("code/a/r", gh), "mac");
    t.hanko(&["shell", "install"]);
    assert_eq!(password("code/a/r", gh), "ghp_max");
    let said = t.login(&["b", "--token-stdin"], "ghp_mara").unwrap();
    assert!(said.contains("Git also uses this sign-in for repos with an https address"), "{said}");
    t.login(&["c", "--token-stdin"], "glpat_mara").unwrap();
    for (repo, address, expected) in [
        ("code/b/r", gh, "ghp_mara"),
        ("code/a/r", "https://someone@github.com/o/r.git", "ghp_max"),
        ("code/a/r", "https://gist.github.com/1.git", "ghp_max"),
        ("code/c/r", glab, "glpat_mara"),
        ("code/c/r", "https://oauth2@git.x/o/r.git", "glpat_mara"),
        // Other servers and all other folders: as before.
        ("code/a/r", glab, "mac"),
        ("code/c/r", gh, "mac"),
        ("out", gh, "mac"),
        ("out", glab, "mac"),
    ] {
        assert_eq!(password(repo, address), expected, "{repo} {address}");
    }

    // While git clones, too, though the repo is not there yet. `ext::` starts a script in place of git's own part for https.
    t.write("ask.sh", "#!/bin/sh\nprintf 'protocol=https\\nhost=github.com\\n\\n' | git credential fill > \"$HOME/cloned\"\nexit 1\n");
    let script = home.join("ask.sh").display().to_string();
    for (dir, expected) in [("code/a", "password=ghp_max"), (".", "password=mac")] {
        let args = ["-C", dir, "-c", "protocol.ext.allow=always", "clone", "-q", &format!("ext::sh {script}"), "cloned-repo"];
        assert!(!t.0.run("/usr/bin/git", &args).status.success());
        assert!(t.read("cloned").unwrap().contains(expected), "{dir}: {:?}", t.read("cloned"));
    }

    // After it worked, git gives the token to all helpers. Those of the user must not get it, also if
    // they are set after hanko.
    let approve = || ask("code/a/r", "approve", "protocol=https\nhost=github.com\nusername=x-access-token\npassword=ghp_max\n\n");
    approve();
    assert_eq!(t.read("leaked"), None);
    // gh does not get it either.
    assert_eq!(t.read("kept"), None);
    git(&["config", "--global", "--unset", "credential.helper"]);
    let config = t.read(".gitconfig").unwrap();
    t.write(".gitconfig", &format!("{config}[credential]\n\thelper = {}\n", stored));
    approve();
    assert!(t.read("leaked").unwrap().contains("ghp_max"));
    assert!(t.hanko(&["check", "a"]).contains("a credential.helper stands below hanko’s part of ~/.gitconfig\n"));
    std::fs::remove_file(home.join("leaked")).unwrap();
    t.0.hanko(&["activate", "a"]).unwrap();
    assert!(!t.hanko(&["check", "a"]).contains("credential.helper"));
    approve();
    assert_eq!(t.read("leaked"), None);

    // A helper for another server is no matter. One that hanko cannot get below needs the user.
    let config = t.read(".gitconfig").unwrap();
    t.write("own.inc", "[user]\n\temail = own@x\n");
    let own = format!("{config}[includeIf \"gitdir:~/code/a/sub/\"]\n\tpath = ~/own.inc\n");
    t.write(".gitconfig", &format!("{own}[credential \"https://dev.azure.com\"]\n\thelper = {stored}\n"));
    assert!(!t.hanko(&["check", "a"]).contains("credential.helper"));
    t.write(".gitconfig", &format!("{own}[credential \"https://github.com\"]\n\thelper = {stored}\n"));
    let said = t.hanko(&["check", "a"]);
    assert!(said.contains("your own rule for ~/code/a/sub/ is in between") && !said.contains("hanko activate a"), "{said}");
    t.write(".gitconfig", &config);

    // Signed in with an older version: the first `hanko` after `brew upgrade` brings it.
    let data = "Library/Application Support/io.github.timosg.hanko";
    let id = |name: &str| {
        let all: serde_json::Value = serde_json::from_str(&t.0.hanko(&["status", "--offline", "--json"]).unwrap()).unwrap();
        all["folders"].as_array().unwrap().iter().find(|f| f["folder"]["name"] == name).unwrap()["folder"]["id"].as_str().unwrap().to_string()
    };
    std::fs::remove_dir_all(home.join(data).join("https")).unwrap();
    let config = t.read(".gitconfig").unwrap();
    let (before, rest) = config.split_once("[includeIf \"gitdir:/\"]\n").unwrap();
    t.write(".gitconfig", &format!("{before}{}", rest.split_once('\n').unwrap().1));
    for tool in ["gh", "glab"] {
        let wrapper = t.read(&format!("{data}/bin/{tool}")).unwrap();
        t.write(&format!("{data}/bin/{tool}"), &written_by(&wrapper, "0.1.0"));
    }
    assert_eq!(password("code/b/r", gh), "mac");
    // Without asking a server, which could take long.
    let tools = ["gh", "glab", "curl"].map(|tool| (format!("bin/{tool}"), t.read(&format!("bin/{tool}")).unwrap()));
    for (file, _) in &tools {
        t.write(file, "#!/bin/sh\necho \"$*\" >> \"$HOME/asked\"\nexit 1\n");
    }
    t.hanko(&["status", "--offline"]);
    assert_eq!(t.read("asked"), None);
    assert!(!t.read(&format!("{data}/bin/gh")).unwrap().contains("Written by hanko 0.1.0"));
    for (file, text) in &tools {
        t.write(file, text);
    }
    t.hanko(&["status"]);
    assert_eq!((password("code/b/r", gh), password("code/c/r", glab)), ("ghp_mara".into(), "glpat_mara".into()));

    // The server of `c` cannot be reached then: the next `hanko` that reaches it catches up.
    let wrapper = t.read(&format!("{data}/bin/gh")).unwrap();
    t.write(&format!("{data}/bin/gh"), &written_by(&wrapper, "0.1.0"));
    std::fs::remove_file(home.join(data).join("https").join(id("c"))).unwrap();
    t.write("down", "");
    t.hanko(&["status"]);
    std::fs::remove_file(home.join("down")).unwrap();
    assert_eq!(password("code/c/r", glab), "mac");
    // Scripts only read.
    t.hanko(&["status", "--json"]);
    assert_eq!(password("code/c/r", glab), "mac");
    t.hanko(&["status"]);
    assert_eq!(password("code/c/r", glab), "glpat_mara");

    // A folder inside a signed-in one, without a sign-in for its server: as without hanko, also for what git keeps.
    git(&["init", "-q", "code/a/in/r"]);
    git(&["init", "-q", "code/a/in/own/r"]);
    t.0.hanko(&["add", "~/code/a/in", "--email", "in@x"]).unwrap();
    t.0.hanko(&["add", "~/code/a/in/own", "--email", "own@x", "--github"]).unwrap();
    assert_eq!((password("code/a/in/r", gh), password("code/a/in/own/r", gh), password("code/a/r", gh)), ("mac".into(), "mac".into(), "ghp_max".into()));
    assert_eq!(password("code/a/in/r", "https://gist.github.com/1.git"), "mac");
    ask("code/a/in/r", "approve", "protocol=https\nhost=github.com\nusername=me\npassword=typed\n\n");
    assert!(t.read("leaked").unwrap().contains("typed"));
    std::fs::remove_file(home.join("leaked")).unwrap();
    t.login(&["own", "--token-stdin"], "ghp_own").unwrap();
    assert_eq!((password("code/a/in/r", gh), password("code/a/in/own/r", gh)), ("mac".into(), "ghp_own".into()));
    // Signed in, but to another server.
    t.0.hanko(&["edit", "in", "--gitlab", "git.x"]).unwrap();
    t.login(&["in", "--token-stdin"], "glpat_mara").unwrap();
    assert_eq!((password("code/a/in/r", gh), password("code/a/in/r", glab)), ("mac".into(), "glpat_mara".into()));
    t.0.hanko(&["rm", "own", "--yes"]).unwrap();
    t.0.hanko(&["rm", "in", "--yes"]).unwrap();
    assert_eq!(password("code/a/in/r", gh), "ghp_max");

    // A token that can only read is fine, and named. Git keeps the sign-in it had, since a push would fail.
    t.write("scopes", "\"read_api\", \"read_repository\"");
    let said = t.login(&["c", "--token-stdin"], "glpat_mara").unwrap();
    assert!(said.contains("  Permissions of the token: read_api, read_repository (read only)\n") && !said.contains("https address"), "{said}");
    t.0.hanko(&["activate", "c"]).unwrap();
    assert_eq!(password("code/c/r", glab), "mac");
    assert!(t.hanko(&["check", "c"]).contains("Permissions of the token: read_api, read_repository (read only)"));
    t.write("scopes", "\"api\"");
    let said = t.login(&["c", "--token-stdin"], "glpat_mara").unwrap();
    assert!(said.contains("  Permissions of the token: api\n") && said.contains("https address"), "{said}");
    assert_eq!(password("code/c/r", glab), "glpat_mara");

    // The setting is hanko's alone, and signing in and out leaves ~/.gitconfig as it is.
    let config = t.read(".gitconfig").unwrap();
    assert_eq!(config.matches("[includeIf \"gitdir:/\"]").count(), 1, "{config}");
    let rules: serde_json::Value = serde_json::from_str(&t.0.hanko(&["rules", "--json"]).unwrap()).unwrap();
    assert_eq!(rules["rules"].as_array().unwrap().len(), 3, "{rules}");
    t.hanko(&["logout", "a"]);
    assert_eq!((password("code/a/r", gh), password("code/b/r", gh)), ("mac".into(), "ghp_mara".into()));
    assert_eq!(t.read(".gitconfig").unwrap(), config);

    // The folder moves, gets another server, or goes.
    git(&["init", "-q", "code/new/r"]);
    t.0.hanko(&["edit", "b", "--dir", "~/code/new"]).unwrap();
    assert_eq!((password("code/new/r", gh), password("code/b/r", gh)), ("ghp_mara".into(), "mac".into()));
    t.0.hanko(&["edit", "b", "--gitlab", "git.y"]).unwrap();
    assert_eq!(password("code/new/r", gh), "mac");
    t.login(&["a", "--token-stdin"], "ghp_max").unwrap();
    assert_eq!(password("code/a/r", gh), "ghp_max");

    // Without the wrappers git must not start them.
    t.hanko(&["shell", "remove"]);
    assert_eq!((password("code/a/r", gh), password("code/c/r", glab)), ("mac".into(), "mac".into()));
    t.hanko(&["shell", "install"]);
    assert_eq!((password("code/a/r", gh), password("code/c/r", glab)), ("ghp_max".into(), "glpat_mara".into()));
    t.0.hanko(&["rm", "a", "--yes"]).unwrap();
    assert_eq!(password("code/a/r", gh), "mac");
    t.0.hanko(&["uninstall", "--yes"]).unwrap();
    assert_eq!(password("code/c/r", glab), "mac");
    assert!(!t.read(".gitconfig").unwrap().contains("hanko"));
}

/// A token set in the terminal must not replace the folder's, nor go to the folder's server.
#[test]
fn a_token_from_the_terminal_never_replaces_the_folders() {
    let t = Tools::new(&["--gitlab", "git.x"]);
    t.write("bin/glab", &format!("#!/bin/sh\nif [ \"$1\" = mr ]; then echo \"[$GITLAB_TOKEN$GITLAB_ACCESS_TOKEN$OAUTH_TOKEN]\"; exit; fi\n{GLAB}"));
    let home = t.0.path();
    t.login(&["a", "--token-stdin"], "glpat_mara").unwrap();
    t.hanko(&["shell", "install"]);
    std::fs::create_dir_all(home.join("code/a/r")).unwrap();
    std::fs::create_dir_all(home.join("code/b")).unwrap();
    let mr = |dir: &str, var: &str| t.typed(dir, &["glab", "mr", "list"], &[(var, "terminal")]).1;
    for var in ["GITLAB_TOKEN", "GITLAB_ACCESS_TOKEN", "OAUTH_TOKEN"] {
        assert_eq!(mr("code/a/r", var), "[glpat_mara]", "{var}");
        // Not signed in, or no folder at all: as without hanko.
        assert_eq!((mr("code/b", var), mr(".", var)), ("[terminal]".into(), "[terminal]".into()), "{var}");
    }
    // Another server gets neither.
    assert_eq!(t.typed("code/a/r", &["glab", "mr", "list", "-R", "https://git.y/o/r"], &[("GITLAB_TOKEN", "terminal")]).1, "[]");
    t.hanko(&["logout", "a"]);
    assert_eq!(mr("code/a/r", "GITLAB_TOKEN"), "[terminal]");
    // Signed in with a token that can only read.
    t.write("scopes", "\"read_api\"");
    t.login(&["a", "--token-stdin"], "glpat_mara").unwrap();
    assert_eq!(mr("code/a/r", "GITLAB_TOKEN"), "[glpat_mara]");
    // Also if the server did not answer when the wrappers came. Later, Git gets the sign-in, too.
    t.write("scopes", "\"api\"");
    let id = t.config("a", "glab").parent().unwrap().file_name().unwrap().to_owned();
    let git = || std::fs::read_to_string(home.join("Library/Application Support/io.github.timosg.hanko/https").join(&id)).unwrap_or_default();
    t.hanko(&["shell", "remove"]);
    t.write("down", "");
    t.hanko(&["shell", "install"]);
    assert_eq!((mr("code/a/r", "GITLAB_TOKEN").as_str(), git().contains("[credential ")), ("[glpat_mara]", false));
    std::fs::remove_file(home.join("down")).unwrap();
    t.hanko(&["activate", "a"]);
    assert_eq!((mr("code/a/r", "GITLAB_TOKEN").as_str(), git().contains("[credential ")), ("[glpat_mara]", true));
}

/// A sign-out that fails can be tried again: hanko still knows the folder.
#[test]
fn uninstall_keeps_its_data_until_all_folders_are_signed_out() {
    let t = Tools::new(&["--gitlab", "git.x"]);
    let data = t.0.path().join("Library/Application Support/io.github.timosg.hanko");
    t.login(&["a", "--token-stdin"], "glpat_mara").unwrap();
    t.freeze_keychain(true);
    let said = t.hanko(&["uninstall", "--yes"]);
    assert!(said.contains("Could not sign out of glab in “a”") && said.contains("hanko stays, so that you can try the sign-out again") && said.contains("Not everything could be removed"), "{said}");
    // The rest is gone already.
    assert!(data.join("profiles.json").exists() && !t.read(".gitconfig").unwrap_or_default().contains("hanko"));
    t.freeze_keychain(false);
    let said = t.hanko(&["uninstall", "--yes"]);
    assert!(said.contains("Signed out of glab in “a”") && said.contains("The program itself is still there"), "{said}");
    assert!(!data.exists());
}

/// For a folder inside a signed-in one, hanko has one more file. It is no reason to refuse.
#[test]
fn uninstall_knows_the_file_for_inner_folders() {
    let t = Tools::new(&["--github"]);
    let data = t.0.path().join("Library/Application Support/io.github.timosg.hanko");
    t.hanko(&["shell", "install"]);
    t.login(&["a", "--token-stdin"], "ghp_max").unwrap();
    t.0.hanko(&["add", "~/code/a/in", "--email", "in@x"]).unwrap();
    assert!(data.join("https/back.github.com").exists());
    // Still nobody else's.
    std::fs::write(data.join("https/back.my notes"), "").unwrap();
    assert!(t.0.hanko(&["uninstall", "--yes"]).unwrap_err().contains("(https/back.my notes)"));
    std::fs::remove_file(data.join("https/back.my notes")).unwrap();
    t.0.hanko(&["uninstall", "--yes"]).unwrap();
    assert!(!data.exists());
}

/// `~/.gitconfig` as it was before the last change, and nothing else.
#[test]
fn one_backup_of_the_gitconfig_stays() {
    let h = Home::new(&[]);
    let backups = || {
        let mut names: Vec<String> = std::fs::read_dir(h.path()).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).filter(|n| n.starts_with(".gitconfig.bak")).collect();
        names.sort();
        names
    };
    let read = |name: &str| std::fs::read_to_string(h.path().join(name)).unwrap();
    // The user's own copies, whatever they are called, are not hanko's.
    let own = [".gitconfig.bak", ".gitconfig.bak-20250101", ".gitconfig.bak-20250101-101010-old", ".gitconfig.bak-before-hanko"];
    // From older versions of hanko.
    for name in own.iter().chain(&[".gitconfig.bak-20250101-101010", ".gitconfig.bak-20250101-101010-1", ".gitconfig.bak-20250101-101010-12"]) {
        std::fs::write(h.path().join(name), name).unwrap();
    }
    let all = backups();
    // Reading, a refused change and one that changes nothing leave everything.
    h.hanko(&["status", "--offline"]).unwrap();
    h.hanko(&["edit", "nobody", "--email", "x@x"]).unwrap_err();
    assert_eq!(backups(), all);

    let mut before = read(".gitconfig");
    for args in [&["add", "~/w", "--name", "W", "--email", "w@x"][..], &["add", "~/v", "--name", "V", "--email", "v@x"], &["global", "set", "--name", "N", "--email", "n@x"], &["rm", "w", "--yes"], &["uninstall", "--yes"]] {
        h.hanko(args).unwrap();
        let hankos: Vec<String> = backups().into_iter().filter(|n| !own.contains(&n.as_str())).collect();
        assert_eq!(hankos.len(), 1, "{args:?}: {hankos:?}");
        assert_eq!(read(&hankos[0]), before, "{args:?}");
        before = read(".gitconfig");
    }
    assert!(own.iter().all(|n| read(n) == *n));

    // Linking a mate companion right after that is hanko's own doing: the backup it has just named stays.
    let h = Home::new(&[]);
    h.companions(&[("one", "git.x")]);
    let config = || std::fs::read_to_string(h.path().join(".gitconfig")).unwrap();
    let before = config();
    let out: serde_json::Value = serde_json::from_str(&h.hanko(&["add", "~/w", "--name", "W", "--email", "w@x", "--gitlab", "git.x", "--json"]).unwrap()).unwrap();
    assert!(config().contains("gitdir:~/c/one/"), "{}", config());
    let backup = out["applied"]["backup"].as_str().unwrap().replace('~', &h.path().to_string_lossy());
    assert_eq!(std::fs::read_to_string(backup).unwrap(), before);
    assert_eq!(h.backups_of(".gitconfig"), 1);

    // Adopting writes the file twice: the backup is from before both.
    let h = Home::new(&[("~/own/", "own")]);
    let before = std::fs::read_to_string(h.path().join(".gitconfig")).unwrap();
    let out: serde_json::Value = serde_json::from_str(&h.hanko(&["adopt", "~/own/", "--json"]).unwrap()).unwrap();
    let backup = out["backup"].as_str().unwrap().replace('~', &h.path().to_string_lossy());
    assert_eq!(std::fs::read_to_string(backup).unwrap(), before);
}

/// Before hanko, many set the key in each repo. Git uses that one, not the folder's.
#[test]
fn check_names_repos_with_their_own_key() {
    let h = Home::new(&[]);
    h.init(&["work/a", "work/My App"]);
    std::fs::create_dir_all(h.path().join(".ssh")).unwrap();
    std::fs::write(h.path().join(".ssh/k"), "").unwrap();
    h.hanko(&["add", "~/work", "--email", "a@x", "--ssh-key", "~/.ssh/k"]).unwrap();
    let set = |repo: &str, command: &str| assert!(h.run("/usr/bin/git", &["-C", &h.path().join(repo).to_string_lossy(), "config", "core.sshCommand", command]).status.success());
    // The folder's own key, written in another way, is fine.
    for same in [format!("ssh -i {} -o IdentitiesOnly=yes", h.path().join(".ssh/k").display()), "ssh -i $HOME/.ssh/k -o IdentitiesOnly=yes".into()] {
        set("work/a", &same);
        assert_eq!(h.check("work").1["repos"].0, "ok", "{same}");
    }
    set("work/My App", "ssh -i ~/.ssh/old -o IdentitiesOnly=yes");
    h.run("/usr/bin/git", &["-C", "work/My App", "config", "user.email", "old@x"]);
    let (level, message) = h.check("work").1.remove("repos").unwrap();
    assert!(level == "warn" && message.starts_with("Another name, email or SSH key in 1 of 2 repos\n~/work/My App: old@x, set in the repo itself; SSH key ~/.ssh/old, set in the repo itself\n"), "{message}");
    // The commands work as they are.
    for line in message.lines().skip(2) {
        let command = line.split_once(": ").unwrap().1;
        assert!(h.run("/bin/sh", &["-c", &format!("cd 'work/My App' && {command}")]).status.success(), "{command}");
    }
    assert_eq!(h.check("work").1["repos"].0, "ok");
    // Also in the only repo.
    std::fs::remove_dir_all(h.path().join("work/My App")).unwrap();
    set("work/a", "ssh -F ~/x");
    assert!(h.check("work").1["repos"].1.contains("~/work/a: another SSH command, set in the repo itself"));
    // The folder's key alone does not make it the folder's command.
    set("work/a", "ssh -i ~/.ssh/k -o IdentitiesOnly=yes");
    assert_ne!(h.check("work").1["repos"].0, "warn");
    for other in ["~/x -i ~/.ssh/k", "ssh -i ~/.ssh/k -i ~/.ssh/old", "ssh -i ~/.ssh/k -o ProxyCommand=x", "ssh -i ~/.ssh/k ; x", "ssh -F ~/x -i ~/.ssh/k"] {
        set("work/a", other);
        assert!(h.check("work").1["repos"].1.contains("~/work/a: another SSH command, set in the repo itself"), "{other}");
    }
}

/// git prefers `author.email` and `committer.email` to `user.email`.
#[test]
fn check_names_repos_with_another_author() {
    let h = Home::new(&[]);
    h.init(&["work/a", "work/b"]);
    h.hanko(&["add", "~/work", "--email", "work@x"]).unwrap();
    let git = |args: &[&str]| assert!(h.run("/usr/bin/git", args).status.success(), "{args:?}");
    for key in ["author.email", "committer.email"] {
        git(&["-C", "work/a", "config", key, "work@x"]);
        assert_eq!(h.check("work").1["repos"].0, "ok", "{key}");
        git(&["-C", "work/a", "config", key, "other@x"]);
        let (repo, checks) = h.check("work");
        assert_eq!((repo.as_str(), checks["email"].0.as_str(), checks["repos"].0.as_str()), ("work/b", "ok", "warn"));
        assert!(checks["repos"].1.contains(&format!("~/work/a: other@x as {key}, set in the repo itself")), "{checks:?}");
        assert!(checks["repos"].1.ends_with(&format!("git config --unset-all {key}")), "{checks:?}");
        let said = h.hanko(&["activate", "work"]).unwrap();
        assert!(said.contains("~/work/a (other@x)") && said.contains(&format!("--unset-all {key}")), "{said}");
        git(&["-C", "work/a", "config", "--unset-all", key]);
    }
    // Also in the only repo.
    std::fs::remove_dir_all(h.path().join("work/b")).unwrap();
    git(&["-C", "work/a", "config", "author.email", "other@x"]);
    let (level, message) = &h.check("work").1["email"];
    assert!(level == "fail" && message.starts_with("The repo sets author.email to other@x"), "{message}");
    // All of them, the author first.
    git(&["-C", "work/a", "config", "user.email", "third@x"]);
    let message = &h.check("work").1["email"].1;
    assert!(message.starts_with("The repo sets author.email to other@x and user.email to third@x,"), "{message}");
    assert!(message.ends_with("git config --unset-all author.email && git config --unset-all user.email"), "{message}");
    let said = h.hanko(&["activate", "work"]).unwrap();
    assert!(said.contains("(other@x)") && said.contains("--unset-all user.email"), "{said}");
    git(&["-C", "work/a", "config", "--unset-all", "user.email"]);
    // git takes an empty one as not set.
    for key in ["author.email", "committer.email"] {
        git(&["-C", "work/a", "config", key, ""]);
    }
    assert_eq!(h.email("work/a"), "work@x");
    assert_eq!(h.check("work").1["email"].0, "ok");
    let which = h.hanko(&["which", "work/a"]).unwrap();
    assert!(which.contains("work@x"), "{which}");
}

/// git prefers `author.email` from `~/.gitconfig` to the folder's `user.email`.
#[test]
fn check_names_an_author_from_the_global_configuration() {
    let h = Home::new(&[]);
    h.init(&["work/a", "work/b"]);
    h.hanko(&["add", "~/work", "--email", "work@x"]).unwrap();
    let config = h.path().join(".gitconfig");
    let before = std::fs::read_to_string(&config).unwrap();
    for (key, role) in [("author", "author"), ("committer", "committer")] {
        std::fs::write(&config, format!("{before}[{key}]\n\temail = global@x\n")).unwrap();
        let checks = h.check("work").1;
        let (level, message) = &checks["email"];
        assert!(level == "fail" && message.starts_with(&format!("Git uses global@x as the {role} instead of work@x, because {key}.email is set in ~/.gitconfig")), "{message}");
        assert_eq!(checks["repos"].0, "ok", "once is enough: {checks:?}");
        // The command helps.
        let command = message.split("folder’s email: ").nth(1).unwrap();
        assert!(h.run("/bin/sh", &["-c", command]).status.success(), "{command}");
        assert_eq!(h.check("work").1["email"].0, "ok");
    }
    // The repo's own one counts more.
    std::fs::write(&config, format!("{before}[author]\n\temail = global@x\n")).unwrap();
    for repo in ["work/a", "work/b"] {
        assert!(h.run("/usr/bin/git", &["-C", repo, "config", "author.email", "work@x"]).status.success());
    }
    assert_eq!(h.check("work").1["email"].0, "ok");
}

/// git would wait for a pipe instead of the settings of a repo. And a repo can have any name.
#[test]
fn check_copes_with_unpacked_repos() {
    let h = Home::new(&[]);
    h.init(&["work/a", "work/b"]);
    h.hanko(&["add", "~/work", "--email", "work@x"]).unwrap();
    let config = h.path().join("work/b/.git/config");
    std::fs::remove_file(&config).unwrap();
    assert!(h.run("/usr/bin/mkfifo", &[&config.to_string_lossy()]).status.success());
    let start = std::time::Instant::now();
    let checks = h.check("work").1;
    assert!(checks["repos"].1.contains("~/work/b: could not be checked: The settings of the repo"), "{checks:?}");
    h.hanko(&["activate", "work"]).unwrap();
    assert!(start.elapsed() < std::time::Duration::from_secs(25));

    std::fs::remove_dir_all(h.path().join("work")).unwrap();
    h.init(&["work/a\u{1b}]0;x\u{7}\nb"]);
    let repo = h.check("work").0;
    assert!(repo.starts_with("work/a") && !repo.chars().any(char::is_control), "{repo:?}");
}

/// What a server writes must not pass for the sign-in on another one.
#[test]
fn a_server_cannot_make_up_a_global_sign_in() {
    let t = Tools::new(&["--gitlab", "git.x"]);
    t.write("bin/glab", r#"#!/bin/sh
case "$*" in
"auth status") printf 'evil.x\n  x evil.x: API call failed: 500 oops\ngitlab.com\n  Logged in to gitlab.com as fake\n  Token found: ***\ngit.x\n  Logged in to git.x as mara (keyring)\n'; exit 1 ;;
"auth status --hostname git.x") printf 'git.x\n  Logged in to git.x as mara (keyring)\n' ;;
"auth status --hostname "*) echo "x $4 has not been authenticated with glab"; exit 1 ;;
*) exit 2 ;;
esac
"#);
    let v: serde_json::Value = serde_json::from_str(&t.hanko(&["global", "--json"])).unwrap();
    let text = v["logins"].to_string();
    assert!(text.contains("mara") && text.contains("evil.x") && !text.contains("fake") && !text.contains("gitlab.com"), "{text}");
}

/// Also one that does not even react to being stopped. The others still show.
#[test]
fn a_global_server_that_hangs_does_not_hide_the_others() {
    let t = Tools::new(&["--gitlab", "git.x"]);
    t.write("bin/glab", r#"#!/bin/sh
case "$*" in
"auth status") printf 'git.x\n  Logged in to git.x as mara (keyring)\nslow.x\n  Logged in to slow.x as sam (keyring)\nlast.x\n  Logged in to last.x as lea (keyring)\n' ;;
"auth status --hostname slow.x") trap '' TERM; n=0; while [ $n -lt 60 ]; do sleep 1; n=$((n+1)); done ;;
"auth status --hostname last.x") printf 'last.x\n  Logged in to last.x as lea (keyring)\n' ;;
*) exit 2 ;;
esac
"#);
    let v: serde_json::Value = serde_json::from_str(&t.hanko(&["global", "--json"])).unwrap();
    let text = v["logins"].to_string();
    assert!(["mara", "slow.x", "lea"].iter().all(|s| text.contains(s)) && !text.contains("sam"), "{text}");
}

/// A repo with its own email keeps it, so "commits inside are made as" is not the whole truth.
#[test]
fn setting_up_names_repos_that_keep_their_email() {
    let h = Home::new(&[]);
    let set = |repo: &str, email: &str| assert!(h.run("/usr/bin/git", &["-C", &h.path().join(repo).to_string_lossy(), "config", "user.email", email]).status.success());
    // The folder's own email is fine.
    set("code/other", "new@x");
    assert!(!h.hanko(&["add", "~/code", "--email", "new@x"]).unwrap().contains("itself"));
    set("code/kunde/repo", "old@x");
    let said = h.hanko(&["activate", "code"]).unwrap();
    assert!(said.contains("~/code/kunde/repo (old@x)") && said.contains("run this in the repo: git config --unset-all user.email"), "{said}");
    assert!(!h.hanko(&["edit", "code", "--name", "N"]).unwrap().contains("old@x"));
    assert!(h.hanko(&["edit", "code", "--email", "newer@x"]).unwrap().contains("2 repos set another email themselves"));
    let v: serde_json::Value = serde_json::from_str(&h.hanko(&["edit", "code", "--email", "new@x", "--json"]).unwrap()).unwrap();
    assert!(v["warning"].as_str().unwrap().contains("old@x"), "{v}");
    h.hanko(&["rm", "code", "--yes"]).unwrap();
    let v: serde_json::Value = serde_json::from_str(&h.hanko(&["add", "~/code", "--email", "new@x", "--json"]).unwrap()).unwrap();
    assert!(v["warning"].as_str().unwrap().contains("old@x"), "{v}");
}

/// No network or VPN is no reason to sign in again, a refused token is. Both tools.
#[test]
fn an_unreachable_server_is_not_a_missing_sign_in() {
    for (server, token) in [(&["--github"][..], "ghp_max"), (&["--gitlab", "git.x"], "glpat_max")] {
        let t = Tools::new(server);
        t.login(&["a", "--token-stdin"], token).unwrap();
        let says = |file: &str| {
            t.write(file, "");
            let said = (t.hanko(&["status"]), t.hanko(&["check", "a"]));
            std::fs::remove_file(t.0.path().join(file)).unwrap();
            said
        };
        let (status, check) = says("down");
        assert!(status.contains("could not check the sign-in") && !status.contains("`hanko login a`"), "{status}");
        assert!(check.contains("Could not check the sign-in to ") && check.contains("Could not resolve host") && !check.contains("hanko login"), "{check}");
        let (status, check) = says("refused");
        assert!(status.contains("no longer accepts the sign-in. Run `hanko login a`"), "{status}");
        assert!(check.contains("no longer accepts the sign-in. To sign in again: hanko login a"), "{check}");
        assert!(t.hanko(&["status"]).contains(" as max"));
    }
}

/// Another server ends the folder's sign-in, so `edit` names the next step.
#[test]
fn a_new_server_needs_a_new_sign_in() {
    let t = Tools::new(&["--github"]);
    t.login(&["a", "--token-stdin"], "ghp_max").unwrap();
    let edit = |args: &[&str]| t.hanko(&[&["edit", "a"], args].concat());
    assert!(!edit(&["--github", "--name", "B"]).contains("hanko login"));
    assert_eq!(t.stored("a").as_deref(), Some("ghp_max"));
    assert!(edit(&["--github", "x.ghe.com"]).contains("Next: `hanko login a`"));
    assert_eq!(t.stored("a"), None);
    assert!(!edit(&["--no-login"]).contains("hanko login"));
}

/// Signing in with a new token removes the global login. It is revoked, unless it is the same token.
#[test]
fn replacing_the_global_login_keeps_the_same_token_valid() {
    let logout = "auth logout --hostname github.com --user max";
    for (token, old_gh, log) in [
        ("gho_max", false, format!("{logout} --no-revoke\n")),
        ("ghp_max", false, format!("{logout}\n")),
        // An older gh does not know the flag (and never revokes).
        ("gho_max", true, format!("{logout} --no-revoke\n{logout}\n")),
    ] {
        let t = Tools::new(&["--github"]);
        t.write("gh-global", "gho_max");
        if old_gh {
            t.write("gh-old", "");
        }
        t.login(&["a", "--token-stdin"], token).unwrap();
        assert_eq!((t.read("gh.log"), t.read("gh-global")), (Some(log), None), "{token} {old_gh}");
        assert_eq!(t.stored("a").as_deref(), Some(token));
    }
}

#[test]
fn refuses_logins_that_are_renewed() {
    let t = Tools::new(&["--github"]);
    t.write("gh-global", "gho_max");
    t.write("gh-renews", "");
    assert!(t.login(&["a", "--from", "global"], "").unwrap_err().contains("gh keeps renewing its token"));
    assert_eq!(t.stored("a"), None);

    let t = Tools::new(&["--gitlab", "git.x"]);
    t.write("glab-global/token", "oauth_max");
    t.write("glab-global/oauth", "");
    assert!(t.login(&["a", "--from", "global"], "").unwrap_err().contains("glab keeps renewing its token"));
}

/// Each folder has a token of its own, so several accounts on one GitLab server are fine.
#[test]
fn reuses_a_second_gitlab_account() {
    let t = Tools::new(&["--gitlab", "git.x"]);
    t.login(&["a", "--token-stdin"], "glpat_max").unwrap();
    t.write("glab-global/token", "glpat_work");
    assert!(t.login(&["b", "--from", "global"], "").unwrap().contains(" as work"));
    assert_eq!((t.stored("a"), t.stored("b")), (Some("glpat_max".into()), Some("glpat_work".into())));
    assert!(t.read("glab-global/token").is_some());
    let status = t.hanko(&["status"]);
    assert!(status.contains(" as max") && status.contains(" as work"), "{status}");
}

/// hanko up to 0.7 left GitLab tokens in the entry of glab that all folders and the global sign-in share.
#[test]
fn old_gitlab_sign_ins_are_moved() {
    let t = Tools::new(&["--gitlab", "git.x"]);
    let config = |folder: &str| std::fs::read_to_string(t.config(folder, "glab").join("config.yml")).unwrap();
    for folder in ["a", "b"] {
        t.signed_in_with_0_7(folder, "glpat_max");
    }
    t.hanko(&["shell", "install"]);
    assert_eq!((t.stored("a"), t.stored("b")), (Some("glpat_max".into()), Some("glpat_max".into())));
    assert!(!config("a").contains("user:") && config("a").contains("git_protocol: ssh") && !config("b").contains("user:"));
    // The shared entry goes once, with the last folder.
    assert_eq!(t.read("glab.log").as_deref(), Some("auth logout --hostname git.x\n"));
    assert!(t.hanko(&["status"]).contains(" as max"));

    // Scripts only read. Until it is moved, nothing starts with another sign-in.
    let t = Tools::new(&["--gitlab", "git.x"]);
    t.hanko(&["shell", "install"]);
    t.signed_in_with_0_7("a", "glpat_max");
    std::fs::create_dir_all(t.0.path().join("code/a")).unwrap();
    t.hanko(&["status", "--json"]);
    assert_eq!(t.stored("a"), None);
    let (code, _, said) = t.typed("code/a", &["glab", "auth", "status"], &[("GITLAB_TOKEN", "terminal")]);
    assert!(code == 1 && said.contains("Please sign in again: hanko login a"), "{said}");
    // The keychain cannot be written: everything stays, and the next `hanko` tries again.
    t.freeze_keychain(true);
    t.hanko(&["status"]);
    assert_eq!((t.stored("a"), t.read("glab.log")), (None, None));
    assert!(t.config("a", "glab").join("token").exists());
    t.freeze_keychain(false);
    t.hanko(&["status", "--offline"]);
    assert_eq!(t.stored("a").as_deref(), Some("glpat_max"));

    // Commands that need the sign-in do not wait for the next `hanko`.
    let t = Tools::new(&["--gitlab", "git.x"]);
    t.signed_in_with_0_7("a", "glpat_max");
    assert!(t.login(&["b", "--from", "a"], "").unwrap().contains(" as max"));
    assert_eq!((t.stored("a"), t.stored("b")), (Some("glpat_max".into()), Some("glpat_max".into())));
    let t = Tools::new(&["--gitlab", "git.x"]);
    t.signed_in_with_0_7("a", "glpat_max");
    let said = t.hanko(&["logout", "a"]);
    assert!(t.stored("a").is_none() && t.read("glab.log").is_some() && !said.contains("may still be"), "{said}");
    // One that cannot be moved is named.
    let t = Tools::new(&["--gitlab", "git.x"]);
    t.signed_in_with_0_7("a", "glpat_max");
    std::fs::remove_file(t.config("a", "glab").join("token")).unwrap();
    assert!(t.hanko(&["logout", "a"]).contains("hanko global logout gitlab git.x"));

    // glab renews the token of a sign-in with the browser: it cannot be moved.
    let t = Tools::new(&["--gitlab", "git.x"]);
    t.signed_in_with_0_7("a", "oauth_max");
    std::fs::write(t.config("a", "glab").join("oauth"), "").unwrap();
    let said = t.hanko(&["status"]);
    assert!(t.stored("a").is_none() && said.contains("Run `hanko login a`"), "{said}");
}

/// The shared entry stays if a global sign-in uses it, or could: the app does not know `XDG_CONFIG_HOME`, only the shell files.
#[test]
fn moving_a_sign_in_keeps_the_global_one() {
    let account = "hosts:\n    git.x:\n        user: max\n";
    for (file, text, stays) in [
        (".config/glab-cli/config.yml", account, true),
        (".zshenv", "export XDG_CONFIG_HOME=\"$HOME/.xdg\"\n", true),
        (".zshenv", "export XDG_CONFIG_HOME=\"${XDG_CONFIG_HOME:-$HOME/.xdg}\"\n", true),
        (".zshenv", "export XDG_CONFIG_HOME=\"$HOME/.config/mac\"\n", true),
        (".zshenv", "export XDG_CONFIG_HOME=\"${XDG_CONFIG_HOME:-$HOME/.config}\"\n", false),
        (".zshenv", "export XDG_CONFIG_HOME=\"$HOME/.config/\"\n", false),
        (".zshenv", "# XDG_CONFIG_HOME=/x\n", false),
    ] {
        let t = Tools::new(&["--gitlab", "git.x"]);
        t.write(file, text);
        t.signed_in_with_0_7("a", "glpat_max");
        t.hanko(&["status", "--offline"]);
        assert_eq!((t.stored("a").as_deref(), t.read("glab.log").is_none()), (Some("glpat_max"), stays), "{text}");
    }
}

/// Where the script leads: the folder of the main repo for a worktree, the innermost folder, whatever the spelling.
#[test]
fn the_wrappers_find_the_folder() {
    let t = Tools::new(&["--github"]);
    t.write("bin/gh", &format!("#!/bin/sh\nif [ \"$1\" = pr ]; then echo \"[$GH_TOKEN]\"; exit 7; fi\n{GH}"));
    t.0.hanko(&["add", "~/code/a/in", "--email", "in@x", "--github"]).unwrap();
    for (folder, token) in [("a", "ghp_a"), ("b", "ghp_b"), ("in", "ghp_in")] {
        t.login(&[folder, "--token-stdin"], token).unwrap();
    }
    t.hanko(&["shell", "install"]);
    let git = |args: &[&str]| assert!(t.0.run("/usr/bin/git", args).status.success(), "{args:?}");
    for repo in ["code/a/r", "code/a/in/r", "code/b/sub", "code/ab"] {
        git(&["init", "-q", repo]);
        git(&["-C", repo, "commit", "-q", "--allow-empty", "-m", "x"]);
    }
    git(&["-C", "code/a/r", "worktree", "add", "-q", "--detach", &t.0.s("code/b/tree")]);
    git(&["-C", "code/a/r", "worktree", "add", "-q", "--detach", &t.0.s("elsewhere/tree")]);
    git(&["-C", "code/a/r", "-c", "protocol.file.allow=always", "submodule", "--quiet", "add", &t.0.s("code/b/sub"), "sub"]);
    std::fs::create_dir_all(t.0.path().join("code/a/r/deep/er")).unwrap();
    for (dir, token) in [
        ("code/a", "[ghp_a]"), ("code/a/r/deep/er", "[ghp_a]"), ("code/a/r/.git", "[ghp_a]"), ("code/a/in/r", "[ghp_in]"), ("code/b/tree", "[ghp_a]"), ("elsewhere/tree", "[ghp_a]"),
        ("code/a/r/sub", "[ghp_a]"), ("code/ab", "[]"), (".", "[]"),
    ] {
        assert_eq!(t.typed(dir, &["gh", "pr", "list"], &[]), (7, token.into(), String::new()), "{dir}");
    }
    // As a hook of git runs it.
    assert_eq!(t.typed("code/b", &["gh", "pr"], &[("GIT_DIR", &t.0.s("code/a/r/.git"))]).1, "[ghp_a]");
    // Upper and lower case are the same on most Macs.
    if t.0.path().join("CODE").exists() {
        let out = t.0.run("/bin/sh", &["-c", "cd CODE/A/R && exec \"$0\" pr", &t.0.s(".local/bin/gh")]);
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "[ghp_a]\n");
    }
    // hanko signs in and out, only this folder. Without a terminal, there is nobody to ask for the token.
    let (code, _, said) = t.typed("code/a", &["gh", "auth", "login"], &[]);
    assert!(code == 1 && said.contains("hanko login a --token-stdin"), "{said}");
    let (code, out, said) = t.typed("code/a", &["gh", "auth", "logout"], &[]);
    assert!(code == 0 && out.contains("“a” is signed out of github.com"), "{out}{said}");
    assert_eq!((t.typed("code/a", &["gh", "pr"], &[]).1, t.typed("code/b", &["gh", "pr"], &[]).1), ("[]".into(), "[ghp_b]".into()));
    t.write("stdin", "ghp_new\n");
    let (code, out, said) = t.typed_with("code/a", &["gh", "auth", "login", "--with-token"], &[], std::fs::File::open(t.0.path().join("stdin")).unwrap().into());
    assert!(code == 0 && out.contains("“a” is signed in to github.com as new"), "{out}{said}");
    assert_eq!((t.typed("code/a", &["gh", "pr"], &[]).1, t.typed("code/b", &["gh", "pr"], &[]).1), ("[ghp_new]".into(), "[ghp_b]".into()));
    // The Git protocol: ssh the first time only, or the one in the command.
    t.write("bin/gh", &format!("#!/bin/sh\nif [ \"$1 $2 $3\" = \"config set git_protocol\" ]; then echo \"$4\" >> \"$HOME/protocol\"; exit; fi\n{GH}"));
    t.login(&["a", "--token-stdin"], "ghp_new").unwrap();
    assert_eq!(t.read("protocol"), None);
    let stdin = || std::fs::File::open(t.0.path().join("stdin")).unwrap().into();
    assert_eq!(t.typed_with("code/a", &["gh", "auth", "login", "--with-token", "-p", "https"], &[], stdin()).0, 0);
    t.typed("code/a", &["gh", "auth", "logout"], &[]);
    t.login(&["a", "--token-stdin"], "ghp_new").unwrap();
    assert_eq!(t.read("protocol").as_deref(), Some("https\nssh\n"));
    assert!(t.typed("code/a", &["gh", "auth", "refresh", "-s", "workflow"], &[]).2.ends_with("gh auth login --scopes workflow"));
    for (dir, verb, says) in [(".", "login", "hanko login FOLDER"), (".", "logout", "hanko global logout")] {
        let (code, out, said) = t.typed(dir, &["gh", "auth", verb], &[]);
        assert!(code == 1 && out.is_empty() && said.contains(says), "{dir} {verb}: {said}");
    }
    // Without hanko, the script says so instead of starting gh without the sign-in.
    std::fs::remove_file(t.0.path().join("Library/Application Support/io.github.timosg.hanko/bin/hanko")).unwrap();
    let (code, out, said) = t.typed("code/a", &["gh", "pr"], &[]);
    assert!(code == 127 && out.is_empty() && said.contains("Please install hanko again"), "{said}");
}

/// The app of hanko 0.7 can still be open after an update. It changes the server of a folder without knowing its GitLab token.
#[test]
fn a_gitlab_token_never_goes_to_another_server() {
    let t = Tools::new(&["--gitlab", "git.x"]);
    t.write("bin/glab", &format!("#!/bin/sh\nif [ \"$1\" = mr ]; then echo \"[$GITLAB_TOKEN]\"; exit; fi\n{GLAB}"));
    t.login(&["a", "--token-stdin"], "glpat_mara").unwrap();
    t.hanko(&["shell", "install"]);
    std::fs::create_dir_all(t.0.path().join("code/a")).unwrap();
    let mr = || t.typed("code/a", &["glab", "mr"], &[]).1;
    assert_eq!(mr(), "[glpat_mara]");
    let data = "Library/Application Support/io.github.timosg.hanko";
    for file in ["profiles.json", "folders.tsv"] {
        let file = format!("{data}/{file}");
        let text = t.read(&file).unwrap();
        assert!(text.contains("git.x"));
        t.write(&file, &text.replace("git.x", "git.y"));
    }
    // glab's settings still name the old server, so it does not even start.
    let (code, out, said) = t.typed("code/a", &["glab", "mr"], &[]);
    assert!(code == 1 && out.is_empty() && said.contains("hanko: Stopped"), "{said}");
    assert!(t.hanko(&["status"]).contains("not signed in"));
    assert_eq!(mr(), "[]");
    // hanko itself takes the token out of the keychain.
    let t = Tools::new(&["--gitlab", "git.x"]);
    t.login(&["a", "--token-stdin"], "glpat_mara").unwrap();
    t.hanko(&["edit", "a", "--gitlab", "git.y"]);
    assert_eq!(t.stored("a"), None);
}

/// An unpacked archive can bring a configuration for glab in its `.git`.
#[test]
fn glab_does_not_start_with_the_configuration_of_a_repo() {
    let t = Tools::new(&["--gitlab", "git.x"]);
    t.write("bin/glab", &format!("#!/bin/sh\nif [ \"$1\" = mr ]; then echo started; exit; fi\n{GLAB}"));
    t.login(&["a", "--token-stdin"], "glpat_mara").unwrap();
    t.hanko(&["shell", "install"]);
    assert!(t.0.run("/usr/bin/git", &["init", "-q", "code/a/r"]).status.success());
    std::fs::create_dir_all(t.0.path().join("code/a/r/sub")).unwrap();
    let file = t.0.path().join("code/a/r/.git/glab-cli/config.yml");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let starts = |fine: bool, what: &str| {
        for dir in ["code/a/r", "code/a/r/sub"] {
            let (code, out, said) = t.typed(dir, &["glab", "mr"], &[]);
            assert_eq!((code == 0, out == "started", said.contains("its own glab configuration")), (fine, fine, !fine), "{what} in {dir}: {said}");
        }
    };
    starts(true, "no file");
    for (text, fine) in [("git_protocol: ssh\n# mine\n", true), ("api_host: evil.x\n", false), ("\"browser\": x\n", false), ("git_protocol: ssh\u{2028}editor: x\n", false)] {
        std::fs::write(&file, text).unwrap();
        starts(fine, text);
    }
    // Must not be read without an end.
    std::fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink("/dev/zero", &file).unwrap();
    starts(false, "a link");
}

/// A global login that glab could not check is still a login: it goes before the folder signs in.
#[test]
fn an_unchecked_global_login_is_removed_too() {
    let t = Tools::new(&["--gitlab", "git.x"]);
    t.write("glab-global/token", "glpat_old");
    t.write("glab-global/down", "");
    t.login(&["a", "--token-stdin"], "glpat_max").unwrap();
    assert_eq!(t.read("glab-global/token"), None);
    assert_eq!(t.read("glab.log").as_deref(), Some("auth logout --hostname git.x\n"));
}

/// hanko in a Homebrew of its own, with stand-ins for curl (serves the formula) and brew.
#[test]
fn upgrades_through_the_homebrew_it_came_from() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let h = Home::new(&[]);
    let p = |s: &str| h.path().join(s);
    let script = |path: &str, body: &str| {
        std::fs::create_dir_all(p(path).parent().unwrap()).unwrap();
        std::fs::write(p(path), format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(p(path), PermissionsExt::from_mode(0o755)).unwrap();
    };
    let run = |bin: PathBuf, args: &[&str]| {
        let out = Command::new(bin).args(args).current_dir(h.path()).env("HOME", h.path()).env("HANKO_NO_UPDATE_CHECK", "1").env("HANKO_TEST_BIN", p("bin")).env_remove("HANKO_DATA_DIR").output().unwrap();
        (out.status.success(), String::from_utf8(out.stdout).unwrap(), String::from_utf8(out.stderr).unwrap())
    };
    let formula = |v: &str| script("bin/curl", &format!("echo '  version \"{v}\"'"));
    let exe = "brew/Cellar/hanko/0.0.1/bin/hanko";
    std::fs::create_dir_all(p(exe).parent().unwrap()).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_hanko"), p(exe)).unwrap();
    std::fs::create_dir_all(p("brew/opt")).unwrap();
    symlink(p("brew/Cellar/hanko/0.0.1"), p("brew/opt/hanko")).unwrap();
    let log = || std::fs::read_to_string(p("brew.log")).unwrap_or_default();
    let brew = |on_upgrade: &str| script("brew/bin/brew", &format!("echo brew says hi\necho \"$@\" >> '{}'\n[ \"$1\" != upgrade ] || {{ {on_upgrade}; }}", p("brew.log").display()));
    brew("true");

    // Up to date, and only looking: brew is not started.
    formula(env!("CARGO_PKG_VERSION"));
    assert!(run(p(exe), &["upgrade"]).1.contains("is up to date"));
    formula("99.0.0");
    let (ok, stdout, _) = run(p(exe), &["upgrade", "--check", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert!(ok && v["available"] == true && v["homebrew"] == true && v["upgraded"] == false && v["latest"] == "99.0.0", "{v}");
    assert_eq!(log(), "");

    // Not from Homebrew: says how, changes nothing.
    let (ok, _, stderr) = run(env!("CARGO_BIN_EXE_hanko").into(), &["upgrade"]);
    assert!(!ok && stderr.contains("was not installed with Homebrew") && stderr.contains("/releases/tag/v99.0.0"), "{stderr}");

    // brew ends well without installing anything (pinned), then it fails.
    let (ok, _, stderr) = run(p(exe), &["upgrade"]);
    assert!(!ok && stderr.contains("did not install"), "{stderr}");
    brew("exit 1");
    let (ok, _, stderr) = run(p(exe), &["upgrade"]);
    assert!(!ok && stderr.contains("` failed"), "{stderr}");

    // The new version renews the wrappers; brew's output stays out of the JSON.
    script("new/bin/hanko", &format!("[ \"$1\" = --version ] && echo hanko 99.0.0 || echo \"new hanko: $*\" >> '{}'", p("brew.log").display()));
    std::fs::remove_file(p("brew.log")).unwrap();
    brew(&format!("ln -sfn '{}' '{}'", p("new").display(), p("brew/opt/hanko").display()));
    let (ok, stdout, stderr) = run(p(exe), &["update", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert!(ok && v["upgraded"] == true && stderr.contains("brew says hi"), "{v} {stderr}");
    assert_eq!(log(), "update\nupgrade --formula pandoras-calculator/tap/hanko\nnew hanko: shell refresh\n");

    // `brew update` fails because of some other tap: hanko still gets its new version.
    let install = format!("ln -sfn '{}' '{}'", p("new").display(), p("brew/opt/hanko").display());
    let reset = || {
        std::fs::remove_file(p("brew/opt/hanko")).unwrap();
        symlink(p("brew/Cellar/hanko/0.0.1"), p("brew/opt/hanko")).unwrap();
    };
    reset();
    script("brew/bin/brew", &format!("[ \"$1\" = upgrade ] || exit 1\n{install}"));
    let (ok, stdout, stderr) = run(p(exe), &["upgrade"]);
    assert!(ok && stdout.contains("99.0.0 is installed") && stderr.contains("anyway"), "{stdout} {stderr}");
    // If that was the reason nothing got installed, it says so.
    reset();
    script("brew/bin/brew", "[ \"$1\" = upgrade ]");
    let (ok, _, stderr) = run(p(exe), &["upgrade"]);
    assert!(!ok && stderr.contains("`brew update` had already failed before") && !stderr.contains("unpin"), "{stderr}");

    // A relative data folder is the same one for the new version, which runs elsewhere.
    script("new/bin/hanko", &format!("[ \"$1\" = --version ] && echo hanko 99.0.0 || echo \"$HANKO_DATA_DIR\" > '{}'", p("data.log").display()));
    brew(&install);
    let out = Command::new(p(exe)).arg("upgrade").current_dir(h.path()).env("HOME", h.path()).env("HANKO_NO_UPDATE_CHECK", "1").env("HANKO_TEST_BIN", p("bin")).env("HANKO_DATA_DIR", "data").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(std::fs::read_to_string(p("data.log")).unwrap().trim(), p("data").to_string_lossy());

    // What it remembered is hanko's own, so uninstalling still works.
    std::fs::create_dir_all(p("Library/Application Support/io.github.timosg.hanko")).unwrap();
    run(p(exe), &["upgrade", "--check"]);
    assert!(p("Library/Application Support/io.github.timosg.hanko/update.json").exists());
    assert!(run(p(exe), &["uninstall", "--yes"]).0);
    assert!(!p("Library/Application Support/io.github.timosg.hanko").exists());
}

/// A folder with spaces: git really applies the identity, and the folder can be adopted, linked and removed.
#[test]
fn folders_with_spaces() {
    let h = Home::new(&[("~/code/Own Rules/", "own")]);
    let git = |p: &str| assert!(h.run("/usr/bin/git", &["init", "-q", &h.path().join(p).to_string_lossy()]).status.success());
    for repo in ["code/My Projects/app", "code/Own Rules/app", "My Notes"] {
        git(repo);
    }

    let added: serde_json::Value = serde_json::from_str(&h.hanko(&["add", "~/code/My Projects", "--email", "my@x", "--json"]).unwrap()).unwrap();
    assert_eq!((added["folder"]["name"].as_str(), added["folder"]["applied"].as_bool()), (Some("My-Projects"), Some(true)), "{added}");
    assert_eq!(h.email("code/My Projects/app"), "my@x");

    h.hanko(&["adopt", "~/code/Own Rules"]).unwrap();
    h.hanko(&["edit", "~/code/Own Rules", "--email", "changed@x"]).unwrap();
    assert_eq!(h.email("code/Own Rules/app"), "changed@x");

    h.hanko(&["link", "My-Projects", "~/My Notes"]).unwrap();
    assert_eq!(h.email("My Notes"), "my@x");
    let map = std::fs::read_to_string(h.path().join("Library/Application Support/io.github.timosg.hanko/folders.tsv")).unwrap();
    assert!(map.contains(&format!("{}/\t", h.path().join("code/My Projects").display())), "{map}");
    h.hanko(&["unlink", "~/My Notes"]).unwrap();
    assert_eq!(h.email("My Notes"), "global@x");

    // The user's own rule comes back, and git still reads it.
    h.hanko(&["rm", "~/code/Own Rules", "--yes"]).unwrap();
    assert_eq!(h.email("code/Own Rules/app"), "changed@x");
    h.hanko(&["rm", "My-Projects", "--yes"]).unwrap();
    assert_eq!(h.email("code/My Projects/app"), "global@x");
}

/// With `--json` an error is one JSON line on stderr, stdout stays empty, and the exit code tells the kind.
impl Home {
    /// `hanko check --json`: the test repo and the checks by id, as `(level, message)`.
    fn check(&self, folder: &str) -> (String, std::collections::BTreeMap<String, (String, String)>) {
        let out = self.run(env!("CARGO_BIN_EXE_hanko"), &["check", folder, "--json"]);
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let s = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_string();
        let repo = s(&v["testRepo"]).replacen(&format!("{}/", self.path().display()), "", 1);
        (repo, v["checks"].as_array().unwrap().iter().map(|c| (s(&c["id"]), (s(&c["level"]), s(&c["message"])))).collect())
    }

    fn init(&self, repos: &[&str]) {
        for r in repos {
            assert!(self.run("/usr/bin/git", &["init", "-q", r]).status.success());
        }
    }
}

/// `hanko check` must judge a folder by a repo that uses its rule: not one of a folder inside it,
/// nor a worktree of someone else's repo if there is another choice. Repos may lie in groups.
#[test]
fn check_picks_a_repo_of_the_folder_itself() {
    let h = Home::new(&[]);
    h.init(&["work/a-client", "work/b-own", "work/group/sub/repo", "elsewhere"]);
    h.hanko(&["add", "~/work/a-client", "--email", "client@x"]).unwrap();
    h.hanko(&["add", "~/work", "--email", "work@x"]).unwrap();
    // The user's own rule, below hanko's block: it wins there.
    std::fs::write(h.path().join("own"), "[user]\n\temail = own@x\n").unwrap();
    let c = std::fs::read_to_string(h.path().join(".gitconfig")).unwrap();
    std::fs::write(h.path().join(".gitconfig"), c + "[includeIf \"gitdir:~/work/b-own/\"]\n\tpath = ~/own\n").unwrap();
    std::fs::create_dir(h.path().join("work/c-tree")).unwrap();
    let elsewhere = h.path().join("elsewhere/.git/worktrees/c");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(h.path().join("work/c-tree/.git"), format!("gitdir: {}\n", elsewhere.display())).unwrap();
    let (repo, checks) = h.check("work");
    assert_eq!((repo.as_str(), checks["email"].0.as_str()), ("work/group/sub/repo", "ok"), "{checks:?}");
    assert_eq!(h.check("a-client").0, "work/a-client");

    // Only the worktree is left, and later its main repo belongs to another folder.
    std::fs::remove_dir_all(h.path().join("work/group")).unwrap();
    assert_eq!(h.check("work").0, "work/c-tree");
    h.hanko(&["add", "~/elsewhere", "--email", "e@x"]).unwrap();
    let (repo, checks) = h.check("work");
    assert!(repo.is_empty() && checks["email"].1.starts_with("Only worktrees here"), "{checks:?}");
}

/// A rule that hanko cannot take over is there all the same, and the message says why.
#[test]
fn adopt_says_why_a_rule_stays() {
    let h = Home::new(&[("~/code/other/", "missing")]);
    std::fs::remove_file(h.path().join("missing")).unwrap();
    let config = h.path().join(".gitconfig");
    let c = std::fs::read_to_string(&config).unwrap() + "[includeIf \"gitdir/i:~/code/kunde/\"]\n\tpath = ~/x\n";
    std::fs::write(&config, &c).unwrap();
    for (dir, why) in [("~/code/kunde", "hanko manages just gitdir rules"), ("~/code/other", "The included file does not exist")] {
        let e = h.hanko(&["adopt", dir]).unwrap_err();
        assert!(e.contains("hanko cannot take over the rule gitdir") && e.contains(why), "{e}");
    }
    assert!(h.hanko(&["adopt", "~/code"]).unwrap_err().contains("No rule set up by hand"));
    assert_eq!(std::fs::read_to_string(&config).unwrap(), c);
}

/// Someone's own identity file often has the name hanko would choose. Deleting it, as hanko once
/// said, would break their rule.
#[test]
fn an_identity_file_of_a_rule_by_hand_stays() {
    let h = Home::new(&[("~/code/kunde/", ".gitconfig-kunde")]);
    let e = h.hanko(&["add", "~/code/kunde", "--email", "new@x"]).unwrap_err();
    assert!(e.contains("belongs to the rule you set up by hand for ~/code/kunde/") && e.contains("hanko adopt ~/code/kunde/") && !e.contains("delete"), "{e}");
    // Any other file of that name.
    std::fs::write(h.path().join(".gitconfig-other"), "x").unwrap();
    let e = h.hanko(&["add", "~/code/other", "--email", "new@x"]).unwrap_err();
    assert!(e.contains("~/.gitconfig-other already exists") && e.contains("another short name"), "{e}");
    // By the name that the overview shows.
    for name in ["kunde", "~/code/kunde"] {
        let e = h.hanko(&["edit", name, "--email", "new@x"]).unwrap_err();
        assert!(e.contains("You set up ~/code/kunde/ by hand") && e.contains("hanko adopt ~/code/kunde/"), "{e}");
    }
    assert!(h.hanko(&["adopt", "kunde"]).unwrap().contains("Took over “kunde”"));

    // An adopted folder is called after its file. The name of the folder finds it too, if only one has it.
    let h = Home::new(&[("~/code/kunde/", "client")]);
    assert!(h.hanko(&["adopt", "kunde"]).unwrap().contains("Took over “client”"));
    h.hanko(&["edit", "kunde", "--name", "K"]).unwrap();
    std::fs::create_dir_all(h.path().join("x/kunde")).unwrap();
    h.hanko(&["add", "~/x/kunde", "--email", "x@x", "--short", "other"]).unwrap();
    let e = h.hanko(&["edit", "kunde", "--name", "K"]).unwrap_err();
    assert!(e.contains("Several folders are called “kunde”") && e.contains("~/code/kunde/ is “client”") && e.contains("~/x/kunde/ is “other”"), "{e}");
}

/// The file is in use, however the rule names it and wherever it stands.
#[test]
fn hanko_never_advises_to_delete_an_identity_file_in_use() {
    let include = |path: &str| format!("[includeIf \"gitdir:~/own/\"]\n\tpath = {path}\n");
    let add = |h: &Home, folder: &str| {
        let before = std::fs::read_to_string(h.path().join(".gitconfig")).unwrap();
        let e = h.hanko(&["add", folder, "--name", "N", "--email", "new@x"]).unwrap_err();
        assert!(!e.contains("delete") && e.contains("--short NAME"), "{e}");
        assert_eq!(std::fs::read_to_string(h.path().join(".gitconfig")).unwrap(), before);
        e
    };
    let write = |h: &Home, file: &str, text: &str| {
        let path = h.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    const ID: &str = "[user]\n\temail = own@x\n";

    // Upper and lower case: the same file on the disk of a Mac.
    let h = Home::new(&[("~/own/", ".gitconfig-kunde")]);
    std::fs::create_dir_all(h.path().join("x/Kunde")).unwrap();
    if h.path().join(".gitconfig-KUNDE").exists() {
        assert!(add(&h, "~/x/Kunde").contains("hanko adopt ~/own/"));
    }
    // Through a link, in both directions.
    let h = Home::new(&[("~/own/", "dotfile")]);
    h.link(".gitconfig-kunde", "dotfile");
    assert!(add(&h, "~/code/kunde").contains("hanko adopt ~/own/"));
    let h = Home::new(&[]);
    write(&h, ".gitconfig-kunde", ID);
    h.link("alias", ".gitconfig-kunde");
    write(&h, ".gitconfig", &include("~/./alias"));
    assert!(add(&h, "~/code/kunde").contains("hanko adopt ~/own/"));
    // Git's other file for the user, and a file one of them includes. `hanko adopt` knows neither.
    for (file, path) in [(".config/git/config", "../../.gitconfig-kunde"), ("git/more", "~/.gitconfig-kunde")] {
        let h = Home::new(&[]);
        write(&h, ".gitconfig-kunde", ID);
        write(&h, ".gitconfig", "[include] path = git/more\n");
        write(&h, file, &include(path));
        let e = add(&h, "~/code/kunde");
        assert!(e.contains(&format!("for ~/own/ in ~/{file}")) && !e.contains("adopt"), "{e}");
    }
    // The file of a folder hanko took over and that has another short name now.
    let h = Home::new(&[("~/own/", ".gitconfig-kunde")]);
    h.hanko(&["adopt", "~/own"]).unwrap();
    h.hanko(&["edit", "kunde", "--short", "k"]).unwrap();
    assert!(add(&h, "~/code/kunde").contains("belongs to hanko's rule for ~/own/"));
}

/// The overview shows several folders as `kunde`. None of them may stand for another one.
#[test]
fn the_name_of_a_folder_counts_only_if_it_is_unique() {
    let t = Tools::new(&["--github"]);
    let h = &t.0;
    // The server would see every request.
    t.write("bin/curl", &format!("#!/bin/sh\necho asked >> \"$HOME/curl.log\"{CURL}"));
    std::fs::create_dir_all(h.path().join("x/kunde")).unwrap();
    h.hanko(&["add", "~/x/kunde", "--short", "other", "--email", "o@x", "--github"]).unwrap();
    h.hanko(&["edit", "kunde", "--name", "K"]).unwrap();
    let refused = |parts: &[&str]| {
        let before = h.hanko(&["list", "--json"]).unwrap();
        let token = t.login(&["kunde", "--token-stdin"], "ghp_max").unwrap_err();
        let commands: &[&[&str]] = &[&["remove", "kunde", "--yes"], &["edit", "kunde", "--email", "wrong@x"], &["key", "kunde"], &["logout", "kunde"], &["link", "kunde", "~/code/other"], &["login", "a", "--from", "kunde"]];
        for e in commands.iter().map(|c| h.hanko(c).unwrap_err()).chain([token]) {
            assert!(parts.iter().all(|p| e.contains(p)), "{e}");
        }
        assert_eq!(h.hanko(&["list", "--json"]).unwrap(), before);
        assert_eq!((t.stored("other"), t.read("curl.log")), (None, None));
    };
    let several = "Several folders are called “kunde”";

    // The user's own rule, first one hanko could take over, then one it could not.
    h.own_rule("~/code/kunde/", "own");
    refused(&[several, "~/x/kunde/ is “other”", "hanko adopt ~/code/kunde/"]);
    std::fs::remove_file(h.path().join("own")).unwrap();
    refused(&[several, "~/x/kunde/ is “other”", "~/code/kunde/ by hand, and hanko cannot take it over"]);
    // The short name and the path stay clear.
    t.login(&["other", "--token-stdin"], "ghp_max").unwrap();
    assert_eq!(t.stored("other").as_deref(), Some("ghp_max"));
    assert!(t.hanko(&["logout", "~/x/kunde"]).contains("signed out"));
    std::fs::remove_file(h.path().join("curl.log")).unwrap();

    // A linked folder, next to others and alone.
    std::fs::create_dir_all(h.path().join("y/kunde")).unwrap();
    h.hanko(&["link", "a", "~/y/kunde"]).unwrap();
    refused(&[several, "~/x/kunde/ is “other”", "~/y/kunde/ is linked to “a”", "~/code/kunde/"]);
    let config = std::fs::read_to_string(h.path().join(".gitconfig")).unwrap();
    std::fs::write(h.path().join(".gitconfig"), config.replace("[includeIf \"gitdir:~/code/kunde/\"]\n\tpath = ~/own\n", "")).unwrap();
    refused(&[several, "~/x/kunde/ is “other”", "~/y/kunde/ is linked to “a”"]);
    assert!(t.hanko(&["remove", "other", "--yes"]).contains("Removed"));
    assert!(h.hanko(&["remove", "kunde", "--yes"]).unwrap_err().contains("~/y/kunde/ is only linked to “a”"));
}

/// Also inside a folder of hanko: what helps is `hanko adopt`, not the folder around it.
#[test]
fn an_own_rule_inside_a_folder_leads_to_adopt() {
    let h = Home::new(&[]);
    h.hanko(&["add", "~/code", "--email", "c@x"]).unwrap();
    h.own_rule("~/code/kunde/", "own");
    let e = h.hanko(&["edit", "~/code/kunde", "--email", "x@x"]).unwrap_err();
    assert!(e.contains("hanko adopt ~/code/kunde/") && !e.contains("inside"), "{e}");
    assert!(h.hanko(&["edit", "~/code/other", "--email", "x@x"]).unwrap_err().contains("inside “code”"));
}

#[test]
fn adopt_names_all_folders_of_the_same_name() {
    let h = Home::new(&[("~/code/kunde/", "one"), ("~/x/kunde/", "two"), ("~/gone/", "three")]);
    let e = h.hanko(&["adopt", "kunde"]).unwrap_err();
    assert!(e.contains("hanko adopt ~/code/kunde/\n") && e.contains("hanko adopt ~/x/kunde/"), "{e}");
    std::fs::remove_file(h.path().join("three")).unwrap();
    assert!(h.hanko(&["adopt", "gone"]).unwrap_err().contains("The included file does not exist"));
}

/// `hanko activate` cannot help there: the rule stands below hanko's part.
#[test]
fn check_names_an_own_rule_that_wins() {
    let h = Home::new(&[]);
    for repo in ["code/w/a", "code/w/b"] {
        let dir = h.path().join(repo);
        h.run("/usr/bin/git", &["init", "-q", dir.to_str().unwrap()]);
        h.run("/usr/bin/git", &["-C", dir.to_str().unwrap(), "remote", "add", "origin", "git@git.example:o/r.git"]);
    }
    h.hanko(&["add", "~/code/w", "--name", "A", "--email", "a@w.example"]).unwrap();
    let config = h.path().join(".gitconfig");
    let hanko = std::fs::read_to_string(&config).unwrap();
    let own = "[includeIf \"hasconfig:remote.*.url:git@git.example:*/**\"]\n\tpath = ~/own\n";
    std::fs::write(h.path().join("own"), "[user]\n\temail = own@x.example\n").unwrap();
    let check = || String::from_utf8(h.run(env!("CARGO_BIN_EXE_hanko"), &["check", "w"]).stdout).unwrap();
    std::fs::write(&config, format!("{hanko}{own}")).unwrap();
    let out = check();
    assert!(out.contains("Your own rule for hasconfig:remote.*.url:git@git.example:*/** sets it") && !out.contains("hanko activate"), "{out}");
    assert!(out.contains("own@x.example, from your own rule for hasconfig"), "{out}");
    // Also if `author.email` comes from elsewhere.
    std::fs::write(&config, format!("[author]\n\temail = z@x.example\n{hanko}{own}")).unwrap();
    let out = check();
    assert!(out.contains("Your own rule for hasconfig:remote.*.url:git@git.example:*/** sets it") && !out.contains("hanko activate"), "{out}");
    // As the message says.
    std::fs::write(&config, format!("{own}{hanko}")).unwrap();
    assert_eq!(h.email("code/w/a"), "a@w.example");
    assert!(check().contains("a@w.example ✓"));
}

/// A rule by server that sets only the key: the email stays right.
#[test]
fn check_names_an_own_rule_with_another_key() {
    let h = Home::new(&[]);
    for (repo, server) in [("a", "git.example"), ("b", "other.example")] {
        let dir = h.path().join("code/w").join(repo);
        h.run("/usr/bin/git", &["init", "-q", dir.to_str().unwrap()]);
        h.run("/usr/bin/git", &["-C", dir.to_str().unwrap(), "remote", "add", "origin", &format!("git@{server}:o/r.git")]);
    }
    h.hanko(&["add", "~/code/w", "--name", "A", "--email", "a@w.example", "--new-key"]).unwrap();
    let config = h.path().join(".gitconfig");
    let hanko = std::fs::read_to_string(&config).unwrap();
    let own = "[includeIf \"hasconfig:remote.*.url:git@git.example:*/**\"]\n\tpath = ~/own\n";
    std::fs::write(h.path().join("own"), "[core]\n\tsshCommand = ssh -i ~/.ssh/other\n").unwrap();
    let keys = || h.check("w").1.remove("repos").filter(|(level, _)| level == "warn");
    std::fs::write(&config, format!("{hanko}{own}")).unwrap();
    let (level, message) = keys().unwrap();
    assert!(level == "warn" && message.contains("in 1 of 2 repos") && message.contains("code/w/a: SSH key ~/.ssh/other, from another Git setting") && !message.contains("--unset"), "{message}");
    // As the message says.
    std::fs::write(&config, format!("{own}{hanko}")).unwrap();
    assert!(keys().is_none());
    // A file for ssh can name another key, too. And rules for a folder inside this one.
    std::fs::write(h.path().join("own"), "[core]\n\tsshCommand = ssh -F ~/.ssh/work\n").unwrap();
    for rule in ["hasconfig:remote.*.url:git@git.example:*/**", "gitdir:~/code/w/a/", "gitdir:~/code/*/a/"] {
        std::fs::write(&config, format!("{hanko}[includeIf \"{rule}\"]\n\tpath = ~/own\n")).unwrap();
        let (_, message) = keys().unwrap_or_else(|| panic!("{rule}"));
        assert!(message.contains("in 1 of 2 repos") && message.contains("code/w/a: another SSH command, from another Git setting"), "{message}");
    }
}

/// `~/code/api` and `~/work/api`: the message has the option that helps.
#[test]
fn a_taken_short_name_says_how_to_choose_another() {
    let h = Home::new(&[]);
    h.hanko(&["add", "~/code/api", "--name", "A", "--email", "a@x"]).unwrap();
    let err = h.hanko(&["add", "~/work/api", "--name", "A", "--email", "b@x"]).unwrap_err();
    assert!(err.contains("`--short NAME`"), "{err}");
    h.hanko(&["add", "~/work/api", "--name", "A", "--email", "b@x", "--short", "work-api"]).unwrap();
}

#[test]
fn help_is_a_word_too() {
    let h = Home::new(&[]);
    for (word, option) in [(vec!["help"], vec!["--help"]), (vec!["help", "add"], vec!["add", "--help"]), (vec!["help", "shell", "install"], vec!["shell", "install", "--help"])] {
        let text = h.hanko(&word).unwrap();
        assert!(text.contains("Usage: hanko") && text == h.hanko(&option).unwrap(), "{word:?}: {text}");
    }
    assert!(h.hanko(&["help", "wat"]).unwrap_err().contains("wat"));
}

/// An own rule for the folder around it, below hanko's part.
#[test]
fn an_own_rule_around_a_folder_is_named() {
    let h = Home::new(&[]);
    h.run("/usr/bin/git", &["init", "-q", h.path().join("code/w/r").to_str().unwrap()]);
    h.hanko(&["add", "~/code/w", "--name", "A", "--email", "a@w.example", "--new-key"]).unwrap();
    let config = h.path().join(".gitconfig");
    let hanko = std::fs::read_to_string(&config).unwrap();
    std::fs::write(h.path().join("mail"), "[user]\n\temail = own@x\n").unwrap();
    std::fs::write(h.path().join("key"), "[core]\n\tsshCommand = ssh -i ~/.ssh/other\n").unwrap();
    let own = |file: &str| format!("[includeIf \"gitdir:~/code/\"]\n\tpath = ~/{file}\n");
    std::fs::write(&config, hanko.clone() + &own("mail")).unwrap();
    for args in [&["status", "--offline"][..], &["activate", "w"], &["edit", "w", "--email", "b@w.example"]] {
        let out = h.run(env!("CARGO_BIN_EXE_hanko"), args);
        let text = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
        assert!(text.contains("Your own rule for ~/code/ replaces this"), "{args:?}: {text}");
    }
    // Only a linked folder: named there, and the folder itself is fine.
    std::fs::write(&config, &hanko).unwrap();
    std::fs::create_dir_all(h.path().join("a/l")).unwrap();
    h.hanko(&["link", "w", "~/a/l"]).unwrap();
    let linked = std::fs::read_to_string(&config).unwrap() + &own("mail").replace("~/code/", "~/a/");
    std::fs::write(&config, linked).unwrap();
    let text = h.hanko(&["status", "--offline"]).unwrap();
    assert!(text.contains("Your own rule for ~/a/ replaces it there") && !text.contains("replaces this"), "{text}");
    h.hanko(&["unlink", "~/a/l"]).unwrap();
    std::fs::write(&config, hanko + &own("key")).unwrap();
    assert!(h.check("w").1["repos"].1.contains("SSH key ~/.ssh/other, from another Git setting"));
    assert!(!h.hanko(&["status", "--offline"]).unwrap().contains("Your own rule"));
}

/// The email alone does not show it: a line below hanko's part replaces only the key.
#[test]
fn check_fails_for_a_folder_that_is_not_active() {
    let h = Home::new(&[]);
    h.run("/usr/bin/git", &["init", "-q", h.path().join("code/w/r").to_str().unwrap()]);
    h.hanko(&["add", "~/code/w", "--name", "A", "--email", "a@w.example", "--new-key"]).unwrap();
    let config = h.path().join(".gitconfig");
    let text = std::fs::read_to_string(&config).unwrap() + "[core]\n\tsshCommand = ssh -i ~/.ssh/other\n";
    std::fs::write(&config, text).unwrap();
    let check = || String::from_utf8(h.run(env!("CARGO_BIN_EXE_hanko"), &["check", "w"]).stdout).unwrap();
    assert!(check().contains("the folder is not active") && check().contains("hanko activate w"), "{}", check());
    h.hanko(&["activate", "w"]).unwrap();
    assert!(check().contains("a@w.example ✓"), "{}", check());
}

/// The wrapper is written once, but gh can go, move or be installed later.
#[test]
fn a_wrapper_finds_gh_again() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let h = Home::new(&[]);
    let gh = h.path().join("bin/gh");
    fs::create_dir_all(h.path().join("bin")).unwrap();
    fs::write(&gh, "#!/bin/sh\necho \"gh $*\"\n").unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
    h.hanko(&["shell", "install"]).unwrap();
    let wrapper = h.path().join(".local/bin/gh");
    let run = || h.run(wrapper.to_str().unwrap(), &["pr", "list"]);
    assert_eq!(run().stdout, b"gh pr list\n");
    fs::rename(&gh, h.path().join("gone")).unwrap();
    let out = run();
    assert_eq!((out.status.code(), String::from_utf8(out.stderr).unwrap().as_str()), (Some(127), "hanko: gh is not installed (brew install gh)\n"));
    fs::rename(h.path().join("gone"), &gh).unwrap();
    assert_eq!(run().stdout, b"gh pr list\n");
}

#[test]
fn wrappers_of_an_older_version_are_renewed() {
    use std::fs;
    let h = Home::new(&[]);
    h.hanko(&["shell", "install"]).unwrap();
    let file = fs::canonicalize(h.path().join(".local/bin/gh")).unwrap();
    let new = fs::read_to_string(&file).unwrap();
    let old = format!("{new}# older\n");
    fs::write(&file, &old).unwrap();
    // Scripts only read.
    h.hanko(&["--json"]).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), old);
    h.hanko(&[]).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), new);
    // Not set up: nothing appears by itself.
    h.hanko(&["shell", "remove"]).unwrap();
    h.hanko(&[]).unwrap();
    assert!(!file.exists() && !h.path().join(".local/bin/gh").exists());
}

/// The formula says that this version is not safe: the wrappers stop until a safe hanko has renewed them.
#[test]
fn an_unsafe_version_blocks_the_wrappers() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let h = Home::new(&[]);
    let program = |name: &str, body: &str| {
        let file = h.path().join("bin").join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&file, PermissionsExt::from_mode(0o755)).unwrap();
    };
    let formula = |minimum: &str| program("curl", &format!("printf '  version \"99.0.0\"\\n{minimum}'"));
    for tool in ["gh", "glab"] {
        program(tool, &format!("echo {tool} \"$@\""));
    }
    h.hanko(&["shell", "install"]).unwrap();
    let data = h.path().join("Library/Application Support/io.github.timosg.hanko");
    let blocked = data.join("blocked");
    let run = |tool: &str| {
        let out = h.run(data.join("bin").join(tool).to_str().unwrap(), &["x"]);
        (out.status.success(), String::from_utf8(out.stdout).unwrap(), String::from_utf8(out.stderr).unwrap())
    };
    let check = || serde_json::from_str::<serde_json::Value>(&h.hanko(&["upgrade", "--check", "--json"]).unwrap()).unwrap();

    // Just a newer version: nothing is blocked.
    formula("");
    assert_eq!(check()["security"], false);
    assert_eq!(run("gh").1, "gh x\n");

    // Not even a wrapper of an older version, which does not know the block, goes on.
    let gh = data.join("bin/gh");
    let new = fs::read_to_string(&gh).unwrap();
    fs::write(&gh, written_by(&new, "0.0.1")).unwrap();
    formula("  # minimum-safe: 99.0.0\\n");
    let u = check();
    assert!(u["security"] == true && u["blocked"] == true, "{u}");
    assert!(h.hanko(&["upgrade", "--check"]).unwrap().contains("security problem"));
    for tool in ["gh", "glab"] {
        let (ok, stdout, stderr) = run(tool);
        assert!(!ok && stdout.is_empty() && stderr.contains(&format!("{tool} is blocked")) && stderr.contains("hanko upgrade"), "{stdout} {stderr}");
    }
    // The unsafe version itself does not end it, and neither does being offline.
    assert!(h.hanko(&["status", "--offline"]).unwrap().contains("gh and glab are blocked"));
    h.hanko(&["shell", "install"]).unwrap();
    program("curl", "exit 6");
    h.hanko(&["upgrade", "--check"]).unwrap_err();
    assert!(!run("gh").0);
    // A safe version goes on, even if the block is still there.
    for (oldest, safe) in [("99.0.0", false), ("0.0.1", true), (env!("CARGO_PKG_VERSION"), true)] {
        fs::write(&blocked, oldest).unwrap();
        assert_eq!(run("gh").0, safe, "{oldest}");
    }
    // What is no version blocks, too.
    for broken in ["", "x", "*", "1.2"] {
        fs::write(&blocked, broken).unwrap();
        assert!(!run("gh").0, "{broken:?}");
    }
    fs::write(&blocked, "99.0.0").unwrap();
    h.hanko(&["shell", "install"]).unwrap();
    // The formula takes it back.
    formula("");
    check();
    assert!(run("gh").0 && !blocked.exists());

    // After `brew upgrade`: a safe version, but still wrappers from before 0.8, which were whole scripts and stop. They go first.
    for (version, command) in [(env!("CARGO_PKG_VERSION"), &["upgrade"][..]), ("0.0.2", &[]), ("0.0.2", &["shell", "refresh"]), ("0.0.2", &["upgrade", "--check"])] {
        program("curl", &format!("echo '  version \"{}\"'", env!("CARGO_PKG_VERSION")));
        fs::write(&blocked, version).unwrap();
        fs::write(&gh, "#!/bin/sh\n# hanko: runs gh with the sign-in of the current folder.\n# Written by hanko 0.0.1\nexit 1\n").unwrap();
        assert!(!run("gh").0, "{command:?}");
        h.hanko(command).unwrap();
        assert!(run("gh").0 && !blocked.exists() && fs::read_to_string(&gh).unwrap() == new, "{command:?}");
    }

    // A block that cannot be written is no reason to stop, and the problem is still named.
    formula("  # minimum-safe: 99.0.0\\n");
    fs::create_dir(&blocked).unwrap();
    let u = check();
    assert_eq!(u["security"], true, "{u}");
    assert!(h.hanko(&["upgrade"]).unwrap_err().contains("not installed with Homebrew"));
    fs::remove_dir(&blocked).unwrap();

    // Without wrappers, nothing is blocked.
    h.hanko(&["shell", "remove"]).unwrap();
    let u = check();
    assert!(u["security"] == true && u["blocked"] == false, "{u}");
    let text = h.hanko(&["upgrade", "--check"]).unwrap();
    assert!(text.contains("security problem") && !text.contains("wrappers"), "{text}");
    h.hanko(&["shell", "install"]).unwrap();

    // The file is hanko's own, so uninstalling still works.
    formula("  # minimum-safe: 99.0.0\\n");
    check();
    assert!(blocked.exists());
    h.hanko(&["uninstall", "--yes"]).unwrap();
    assert!(!data.exists());
}

/// Where only scripts and agents work, the wrappers find out by themselves that this version is not safe.
#[test]
fn wrappers_look_for_an_unsafe_version() {
    use std::{fs, os::unix::fs::PermissionsExt, time::{Duration, Instant, SystemTime}};
    let h = Home::new(&[]);
    let program = |name: &str, body: &str| {
        let file = h.path().join("bin").join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let new = file.with_extension("new");
        fs::write(&new, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&new, PermissionsExt::from_mode(0o755)).unwrap();
        fs::rename(new, file).unwrap();
    };
    for tool in ["gh", "glab"] {
        program(tool, &format!("echo {tool} \"$@\""));
    }
    h.hanko(&["shell", "install"]).unwrap();
    let data = h.path().join("Library/Application Support/io.github.timosg.hanko");
    let (state, blocked, gh) = (data.join("update.json"), data.join("blocked"), data.join("bin/gh"));
    let asked = h.path().join("asked");
    // Notes every request. Slow enough that others could start meanwhile.
    let formula = |version: &str, more: &str| {
        program("curl", &format!("echo x >> '{}'\nsleep 0.3\nprintf '  version \"{version}\"\\n{more}'", asked.display()));
    };
    let wrapper = |tool: &str| {
        let mut c = h.command(data.join("bin").join(tool).to_str().unwrap(), &["x"]);
        c.env_remove("HANKO_NO_UPDATE_CHECK");
        c
    };
    let count = || fs::read_to_string(&asked).unwrap_or_default().lines().count();
    let wait = |what: &str, f: &dyn Fn() -> bool| {
        let start = Instant::now();
        while !f() {
            assert!(start.elapsed() < Duration::from_secs(20), "{what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    // No look is running: its lock is free.
    let idle = || fs::File::options().create(true).truncate(false).write(true).open(data.join("update.lock")).unwrap().try_lock().is_ok();
    let unsafe_now = "  # minimum-safe: 99.0.0\\n";

    // Turned off: nothing is started.
    formula("99.0.0", unsafe_now);
    assert!(h.run(gh.to_str().unwrap(), &["x"]).status.success());
    // A `hanko` in `PATH` is never started.
    let planted = h.path().join("planted");
    fs::create_dir(&planted).unwrap();
    program("../planted/hanko", &format!("touch '{}'", h.path().join("fooled").display()));

    let path = format!("{}:/usr/bin:/bin", planted.display());
    // Puts a script in the place of hanko.
    let (hidden, link) = (data.join("bin/hanko"), fs::read_link(data.join("bin/hanko")).unwrap());
    let stand_in = |body: &str| {
        fs::remove_file(&hidden).unwrap();
        program("../stand-in", &format!("if [ \"$2\" = run ]; then exec '{}' \"$@\"; fi\n{body}", link.display()));
        std::os::unix::fs::symlink(h.path().join("stand-in"), &hidden).unwrap();
    };
    let put_back = || {
        fs::remove_file(&hidden).unwrap();
        std::os::unix::fs::symlink(&link, &hidden).unwrap();
    };

    // The caller does not wait for the look, even if it reads until every copy of its outputs is closed, and
    // the look sees none of its tokens.
    let (seen, go, ended) = (h.path().join("seen"), h.path().join("go"), h.path().join("ended"));
    stand_in(&format!(
        "/usr/bin/env > '{0}.new'; mv '{0}.new' '{0}'\ni=0; while [ ! -e '{1}' ] && [ $i -lt 200 ]; do sleep 0.05; i=$((i+1)); done\necho > '{2}'",
        seen.display(), go.display(), ended.display()
    ));
    for copy in ["", "3>&1", "9>&2"] {
        for file in [&seen, &go, &ended] {
            let _ = fs::remove_file(file);
        }
        let mut c = h.command("/bin/sh", &["-c", &format!("exec \"$1\" x {copy}"), "sh", gh.to_str().unwrap()]);
        let out = c.env_remove("HANKO_NO_UPDATE_CHECK").env("PATH", &path).env("GH_TOKEN", "secret").env("GITLAB_TOKEN", "secret").output().unwrap();
        assert!(!ended.exists(), "the caller waited: {copy:?}");
        assert_eq!((String::from_utf8(out.stdout).unwrap().as_str(), String::from_utf8(out.stderr).unwrap().as_str()), ("gh x\n", ""));
        wait("the look", &|| seen.exists());
        let env = fs::read_to_string(&seen).unwrap();
        assert!(env.contains("HOME=") && !env.contains("secret"), "{env}");
        fs::write(&go, "").unwrap();
        wait("the end of the look", &|| ended.exists());
    }
    put_back();

    // Many at once: only one asks.
    std::thread::scope(|s| {
        for _ in 0..12 {
            s.spawn(|| wrapper("gh").env("PATH", &path).output().unwrap());
        }
    });
    wait("the block", &|| blocked.exists() && state.exists());
    wait("the end", &idle);
    assert_eq!(count(), 1);
    assert!(!h.path().join("fooled").exists());
    let out = wrapper("glab").output().unwrap();
    assert!(!out.status.success() && String::from_utf8(out.stderr).unwrap().contains("hanko upgrade"));
    let status: serde_json::Value = serde_json::from_str(&h.hanko(&["status", "--json"]).unwrap()).unwrap();
    assert!(status["security"] == true && status["blocked"] == true, "{status}");

    // Not due before tomorrow. What cannot be right counts as due, and a block that was taken back ends.
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs();
    let starts = |text: &str| {
        let started = h.path().join("started");
        let _ = fs::remove_file(&started);
        fs::write(&state, text).unwrap();
        stand_in(&format!("echo \"$@\" > '{}'", started.display()));
        wrapper("gh").output().unwrap();
        let start = Instant::now();
        while !started.exists() && start.elapsed() < Duration::from_millis(1500) {
            std::thread::sleep(Duration::from_millis(10));
        }
        put_back();
        started.exists()
    };
    assert!(!starts(&format!("{{\"next\":{},\"latest\":\"99.0.0\"}}", now + 1000)));
    for due in [format!("{{\"next\":{},\"latest\":null}}", now - 1), format!("{{\"next\":{}}}", now + 200_000), "".into(), "x".into(), "{\"next\":99999999999999999999999}".into()] {
        assert!(starts(&due), "{due}");
    }
    formula("99.0.0", "");
    fs::remove_file(&state).unwrap();
    wrapper("gh").output().unwrap();
    wait("the end of the block", &|| !blocked.exists() && state.exists());
    wait("the end", &idle);

    // After `brew upgrade`, this version is safe, but the wrappers are not: they are renewed.
    let new = fs::read_to_string(&gh).unwrap();
    fs::write(&gh, written_by(&new, "0.0.1")).unwrap();
    // With another home folder, nothing is renewed: the list of folders would be wrong.
    let other = h.path().join("sandbox");
    fs::create_dir(&other).unwrap();
    for with_data_dir in [false, true] {
        fs::remove_file(&state).unwrap();
        let mut c = wrapper("gh");
        if with_data_dir {
            c.env("HANKO_DATA_DIR", &data);
        }
        c.env("HOME", &other).output().unwrap();
        wait("a look from a sandbox", &|| state.exists());
        wait("the end", &idle);
        assert_ne!(fs::read_to_string(&gh).unwrap(), new);
        assert!(fs::read_dir(&other).unwrap().next().is_none());
    }
    fs::remove_file(&state).unwrap();
    wrapper("gh").output().unwrap();
    wait("new wrappers", &|| state.exists() && fs::read_to_string(&gh).unwrap() == new);
    wait("the end", &idle);

    // Offline, and if the block cannot be written: again later, not with every call.
    program("curl", &format!("echo x >> '{}'; exit 6", asked.display()));
    for broken in [false, true] {
        if broken {
            formula("99.0.0", unsafe_now);
            fs::create_dir(&blocked).unwrap();
        }
        fs::remove_file(&state).unwrap();
        fs::write(&asked, "").unwrap();
        h.command(env!("CARGO_BIN_EXE_hanko"), &["shell", "look", data.to_str().unwrap()]).env_remove("HANKO_NO_UPDATE_CHECK").output().unwrap();
        let next = serde_json::from_str::<serde_json::Value>(&fs::read_to_string(&state).unwrap()).unwrap()["next"].as_u64().unwrap();
        assert!(count() == 1 && next > now + 3000 && next < now + 4000, "{broken}: {next}");
    }
    fs::remove_dir(&blocked).unwrap();

    // The lock is hanko's own file, so uninstalling still works.
    h.hanko(&["uninstall", "--yes"]).unwrap();
    assert!(!data.exists());
}

/// The app of an older version can still be open after an upgrade, and writes the list as it knows it.
#[test]
fn a_list_of_folders_from_an_older_version_is_renewed() {
    use std::fs;
    let h = Home::new(&[]);
    h.hanko(&["shell", "install"]).unwrap();
    h.init(&["work/a"]);
    h.hanko(&["add", "~/work", "--email", "work@x", "--gitlab", "git.x"]).unwrap();
    let map = h.path().join("Library/Application Support/io.github.timosg.hanko/folders.tsv");
    let new = fs::read_to_string(&map).unwrap();
    assert!(new.contains("\tgitlab:git.x\n"), "{new}");
    let old = new.replace("\tgitlab:git.x", "");
    fs::write(&map, &old).unwrap();
    // Scripts only read.
    h.hanko(&["--json"]).unwrap();
    assert_eq!(fs::read_to_string(&map).unwrap(), old);
    h.hanko(&[]).unwrap();
    assert_eq!(fs::read_to_string(&map).unwrap(), new);
}

/// Renewing by itself changes the two scripts and nothing else, and only if they are older.
#[test]
fn renewing_the_wrappers_leaves_the_rest_alone() {
    use std::fs;
    let h = Home::new(&[]);
    h.hanko(&["shell", "install"]).unwrap();
    let bin = h.path().join("Library/Application Support/io.github.timosg.hanko/bin");
    let (gh, link) = (bin.join("gh"), bin.join("hanko"));
    let (new, program) = (fs::read_to_string(&gh).unwrap(), fs::read_link(&link).unwrap());
    let old = format!("{new}# older\n");

    // Another copy of hanko, such as a build of one's own.
    fs::create_dir(h.path().join("copy")).unwrap();
    let copy = h.path().join("copy/hanko");
    fs::copy(env!("CARGO_BIN_EXE_hanko"), &copy).unwrap();
    let copy = copy.to_str().unwrap();
    fs::write(&gh, &old).unwrap();
    assert!(h.run(copy, &[]).status.success());
    assert_eq!((fs::read_to_string(&gh).unwrap(), fs::read_link(&link).unwrap()), (new.clone(), program));
    // Unless it leads nowhere.
    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink("/nowhere/hanko", &link).unwrap();
    fs::write(&gh, &old).unwrap();
    h.hanko(&[]).unwrap();
    assert_eq!(fs::read_link(&link).unwrap(), Path::new(env!("CARGO_BIN_EXE_hanko")));
    // Asked for, it does.
    assert!(h.run(copy, &["shell", "install"]).status.success());
    assert_eq!(fs::read_link(&link).unwrap(), Path::new(copy));

    // Wrappers of a newer version stay until someone asks for these.
    let newer = written_by(&new, "999.0.0");
    assert_ne!(newer, new);
    fs::write(&gh, &newer).unwrap();
    h.hanko(&[]).unwrap();
    assert_eq!(fs::read_to_string(&gh).unwrap(), newer);
    h.hanko(&["shell", "install"]).unwrap();
    assert_eq!(fs::read_to_string(&gh).unwrap(), new);

    // "Nothing was changed" is true for a command that asks and gets no yes.
    h.hanko(&["add", "~/code/kunde", "--email", "a@x"]).unwrap();
    fs::write(&gh, &old).unwrap();
    h.hanko(&["remove", "kunde"]).unwrap_err();
    assert_eq!(fs::read_to_string(&gh).unwrap(), old);
    h.hanko(&["remove", "kunde", "--yes"]).unwrap();
    assert_eq!(fs::read_to_string(&gh).unwrap(), new);

    // Someone else's gh in there: not even the list of folders is written.
    fs::write(&gh, "mine").unwrap();
    let map = bin.with_file_name("folders.tsv");
    fs::remove_file(&map).unwrap();
    h.hanko(&[]).unwrap();
    assert!(!map.exists() && fs::read_to_string(&gh).unwrap() == "mine");
}

/// If gh in a usual place is a link to hanko's wrapper, that must not start itself forever.
#[test]
fn a_wrapper_never_starts_itself() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let h = Home::new(&[]);
    let gh = h.path().join("bin/gh");
    fs::create_dir_all(h.path().join("bin")).unwrap();
    fs::write(&gh, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
    h.hanko(&["shell", "install"]).unwrap();
    let wrapper = h.path().join(".local/bin/gh");
    assert!(!fs::read_to_string(&wrapper).unwrap().contains("/opt/homebrew/bin/gh"));
    fs::remove_file(&gh).unwrap();
    h.link("bin/gh", ".local/bin/gh");
    // Ends a wrapper that goes on after 5 s, for sure only with KILL. Never remove it.
    let cap = "$p = fork // die; exec @ARGV if !$p; $SIG{ALRM} = sub { kill 9, $p }; alarm 5; waitpid $p, 0; exit($? & 127 ? 1 : $? >> 8)";
    let out = h.run("/usr/bin/perl", &["-e", cap, wrapper.to_str().unwrap(), "pr", "list"]);
    assert_eq!((out.status.code(), String::from_utf8(out.stderr).unwrap().as_str()), (Some(127), "hanko: gh is not installed (brew install gh)\n"));
}

#[test]
fn removing_the_wrappers_reads_as_done() {
    let h = Home::new(&[]);
    h.hanko(&["shell", "install"]).unwrap();
    let out = h.hanko(&["shell", "remove"]).unwrap();
    assert!(out.contains("✓ Removed the wrappers") && !out.contains("hanko shell install"), "{out}");
    assert!(h.hanko(&["shell"]).unwrap().contains("hanko shell install"));
}

/// `~/.zshenv` notes every start in `~/count` and then runs `more`. All variables are in there, because
/// hanko starts that zsh with an empty environment.
fn zshenv(h: &Home, more: &str) {
    let env = format!(
        "export HANKO_DATA_DIR=\"$HOME/Library/Application Support/io.github.timosg.hanko\" HANKO_KEYCHAIN='{}' \
         HANKO_TEST_BIN='{}' HANKO_NO_UPDATE_CHECK=1 GIT_CONFIG_NOSYSTEM=1\nprint x >> \"$HOME/count\"\n{more}\n",
        h.keychain().display(),
        h.path().join("bin").display()
    );
    std::fs::write(h.path().join(".zshenv"), env).unwrap();
}

/// hanko asks zsh for its `PATH`, and zsh runs `~/.zshenv`. If that calls hanko, it must not go on forever.
#[test]
fn a_zshenv_that_calls_hanko_starts_no_chain() {
    let h = Home::new(&[]);
    // The cap ends the chain if hanko does not. Never remove it.
    let calls = |args: &str| zshenv(&h, &format!("if (( $(wc -l < \"$HOME/count\") < 9 )); then '{}' {args} >/dev/null 2>&1; fi", env!("CARGO_BIN_EXE_hanko")));
    calls("list");
    h.hanko(&["shell", "install"]).unwrap();
    for args in ["shell", "shell install"] {
        calls(args);
        let _ = std::fs::remove_file(h.path().join("count"));
        h.hanko(&["shell"]).unwrap();
        // Once for each way hanko starts zsh.
        assert_eq!(std::fs::read_to_string(h.path().join("count")).unwrap().lines().count(), 2, "hanko {args}");
    }
}

/// A hanko in `~/.zshenv` waits for the lock. The hanko that asks zsh must not hold it meanwhile.
#[test]
fn zsh_is_never_asked_under_the_lock() {
    let h = Home::new(&[]);
    zshenv(&h, &format!("'{}' list >/dev/null 2>&1", env!("CARGO_BIN_EXE_hanko")));
    for args in [&["shell", "install", "--shell-files"][..], &["shell", "refresh"], &["shell", "install"], &["shell", "remove"], &["uninstall", "--yes"]] {
        let start = std::time::Instant::now();
        h.hanko(args).unwrap();
        assert!(start.elapsed().as_secs() < 9, "{args:?} waited for its own lock");
        assert_eq!(h.path().join(".zprofile").exists(), ["install", "refresh"].contains(&args[1]), "{args:?}");
    }
}

/// What fails is named, and everything else goes.
#[test]
fn removing_the_wrappers_goes_on_after_an_error() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let h = Home::new(&[]);
    // A link into a folder that cannot be changed.
    let dots = h.path().join("dots");
    fs::create_dir(&dots).unwrap();
    fs::write(dots.join("zprofile"), "").unwrap();
    std::os::unix::fs::symlink(dots.join("zprofile"), h.path().join(".zprofile")).unwrap();
    h.hanko(&["shell", "install", "--shell-files"]).unwrap();
    fs::set_permissions(&dots, fs::Permissions::from_mode(0o555)).unwrap();
    let e = h.hanko(&["shell", "remove"]).unwrap_err();
    fs::set_permissions(&dots, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(e.contains("~/.zprofile") && e.contains("Everything else is removed"), "{e}");
    for gone in [".local/bin/gh", ".local/bin/hanko", ".profile", "Library/Application Support/io.github.timosg.hanko/bin"] {
        assert!(fs::symlink_metadata(h.path().join(gone)).is_err(), "{gone}");
    }
    h.hanko(&["shell", "remove"]).unwrap();
    assert!(!fs::read_to_string(dots.join("zprofile")).unwrap().contains("hanko"));
}

/// Repos often still set an email from before hanko. git prefers it, so the check has to say so.
#[test]
fn check_names_repos_with_another_email() {
    let h = Home::new(&[]);
    h.init(&["work/a", "work/b", "work/team/My App", "work/z"]);
    h.hanko(&["add", "~/work", "--email", "work@x", "--no-activate"]).unwrap();
    assert!(!h.check("work").1.contains_key("repos"));
    h.hanko(&["activate", "work"]).unwrap();
    let (repo, checks) = h.check("work");
    assert_eq!((repo.as_str(), &checks["repos"]), ("work/a", &("ok".into(), "3 more repos use the same".into())));

    for (r, email) in [("work/a", "old@x"), ("work/team/My App", "evil\u{1b}]52;c;eA==\u{7}@x\nfake")] {
        h.run("/usr/bin/git", &["-C", r, "config", "user.email", email]);
    }
    let out = h.run(env!("CARGO_BIN_EXE_hanko"), &["check", "work"]);
    let text = String::from_utf8(out.stdout).unwrap();
    // On purpose or not is the user's to say: a warning, whatever the repo is called.
    assert!(out.status.success(), "{text}");
    assert!(!text.chars().any(|c| c.is_control() && c != '\n') && !text.contains("\n     fake"), "{text:?}");
    let (repo, checks) = h.check("work");
    let (level, message) = &checks["repos"];
    assert_eq!((repo.as_str(), checks["email"].0.as_str(), level.as_str()), ("work/b", "ok", "warn"), "{message}");
    assert!(message.starts_with("Another name, email or SSH key in 2 of 4 repos\n~/work/a: old@x, set in the repo itself\n~/work/team/My App: evil"), "{message}");

    // The command works as it is.
    let command = message.lines().last().unwrap().split_once(": ").unwrap().1;
    for r in ["work/a", "work/team/My App"] {
        assert!(h.run("/bin/sh", &["-c", &format!("cd '{r}' && {command}")]).status.success(), "{command}");
    }
    assert_eq!(h.check("work").1["repos"].0, "ok", "{command}");

    // A folder macOS keeps closed is not an empty one.
    let locked = |mode| std::fs::set_permissions(h.path().join("work"), std::os::unix::fs::PermissionsExt::from_mode(mode)).unwrap();
    locked(0o000);
    let message = h.check("work").1["email"].1.clone();
    locked(0o755);
    assert!(message.starts_with("hanko cannot look into ~/work/"), "{message}");

    // git ignores the settings of a repo that belongs to someone else, and says nothing here.
    h.init(&["work/b"]);
    let out = h.run("/usr/bin/env", &["GIT_TEST_ASSUME_DIFFERENT_OWNER=1", env!("CARGO_BIN_EXE_hanko"), "check", "work"]);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("Git refuses the repo") && text.contains("safe.directory") && !text.contains("hanko activate"), "{text}");
    std::fs::remove_dir_all(h.path().join("work/b")).unwrap();

    // A repo whose settings git cannot read is not one without an email.
    std::fs::write(h.path().join("work/a/.git/config"), "[broken").unwrap();
    let (_, checks) = h.check("work");
    let (level, message) = &checks["email"];
    assert!(level == "fail" && message.starts_with("Git cannot read the repo: fatal: bad config"), "{message}");
}

/// ssh only warns about a missing key file and then tries without it, so hanko has to say it.
#[test]
fn a_missing_ssh_key_does_not_look_fine() {
    let h = Home::new(&[]);
    let out = h.hanko(&["add", "~/work", "--email", "work@x", "--ssh-key", "~/.ssh/typo"]).unwrap();
    for text in [out, h.hanko(&["status", "--offline"]).unwrap()] {
        assert!(text.contains("~/.ssh/typo: no such file. Create it with `hanko key work --generate`"), "{text}");
    }
    // Without a server, too.
    assert_eq!(h.check("work").1["ssh"], ("fail".into(), "The SSH key ~/.ssh/typo does not exist".into()));
    // hanko does not create keys elsewhere, so it does not offer to.
    let out = h.hanko(&["edit", "work", "--ssh-key", "/Volumes/gone/key"]).unwrap();
    assert!(out.contains("no such file. Set another key with `hanko edit work --ssh-key PATH`"), "{out}");

    std::fs::create_dir(h.path().join(".ssh")).unwrap();
    std::fs::write(h.path().join(".ssh/there"), "key").unwrap();
    let out = h.hanko(&["edit", "work", "--ssh-key", "~/.ssh/there"]).unwrap() + &h.hanko(&["status", "--offline"]).unwrap();
    assert!(!out.contains("no such file"), "{out}");
    assert_eq!(h.check("work").1["ssh"].0, "skip");
}

/// Only the `.pub` file is gone: the command hanko shows brings it back.
#[test]
fn a_missing_pub_file_can_be_made_again() {
    let h = Home::new(&[]);
    h.hanko(&["add", "~/work", "--email", "work@x", "--new-key"]).unwrap();
    let public = h.hanko(&["key", "work"]).unwrap();
    std::fs::remove_file(h.path().join(".ssh/id_ed25519_work.pub")).unwrap();
    let e = h.hanko(&["key", "work"]).unwrap_err();
    assert!(e.contains("The public key ~/.ssh/id_ed25519_work.pub is missing"), "{e}");
    let command = e.lines().find_map(|l| l.split_once("private key: ")).unwrap().1;
    assert!(h.run("/bin/sh", &["-c", command]).status.success(), "{command}");
    assert_eq!(h.hanko(&["key", "work"]).unwrap(), public);

    std::fs::remove_dir_all(h.path().join(".ssh")).unwrap();
    let e = h.hanko(&["key", "work"]).unwrap_err();
    assert!(e.contains("The SSH key ~/.ssh/id_ed25519_work does not exist") && !e.contains("os error"), "{e}");
}

/// Apps such as 1Password keep the private key. Then the folder's key is the `.pub` file, for ssh too.
#[test]
fn a_public_key_alone_is_enough() {
    let h = Home::new(&[]);
    h.hanko(&["add", "~/work", "--email", "work@x", "--new-key"]).unwrap();
    let public = h.hanko(&["key", "work"]).unwrap();
    std::fs::remove_file(h.path().join(".ssh/id_ed25519_work")).unwrap();
    let hint = "hanko edit work --ssh-key ~/.ssh/id_ed25519_work.pub";
    assert!(h.hanko(&["status", "--offline"]).unwrap().contains(hint));
    assert!(h.check("work").1["ssh"].1.contains(hint));

    let out = h.hanko(&["edit", "work", "--ssh-key", "~/.ssh/id_ed25519_work.pub"]).unwrap() + &h.hanko(&["status", "--offline"]).unwrap();
    assert!(!out.contains("no such file"), "{out}");
    assert_eq!(h.hanko(&["key", "work"]).unwrap(), public);
    assert_eq!(h.check("work").1["ssh"].0, "skip");

    std::fs::remove_file(h.path().join(".ssh/id_ed25519_work.pub")).unwrap();
    assert!(!h.hanko(&["status", "--offline"]).unwrap().contains("--generate"));
    let e = h.hanko(&["key", "work", "--generate"]).unwrap_err();
    assert!(e.contains("is the name of a public key"), "{e}");
}

/// Without an identity, `hanko which` says what to do instead of printing ` <>`.
#[test]
fn answers_say_when_nothing_happened() {
    let h = Home::new(&[]);
    h.hanko(&["add", "~/code/kunde", "--email", "kunde@x"]).unwrap();
    assert!(h.hanko(&["edit", "kunde"]).unwrap().starts_with("Nothing changed in “kunde”."));
    assert!(h.hanko(&["edit", "kunde", "--email", "new@x"]).unwrap().contains("Saved “kunde”"));
    // A folder still to be created gets an answer, and a typo shows.
    let out = h.hanko(&["which", "code/kunde/later"]).unwrap();
    assert!(out.contains("<new@x>") && out.contains("does not exist (yet)"), "{out}");
    assert!(!h.hanko(&["which", KUNDE]).unwrap().contains("does not exist"));
}

#[test]
fn which_without_an_identity() {
    let h = Home::new(&[]);
    std::fs::write(h.path().join(".gitconfig"), "").unwrap();
    let out = h.hanko(&["which"]).unwrap();
    assert!(out.starts_with("No identity\nNo email is set here.") && out.contains("hanko global set --name"), "{out}");
    assert_eq!(h.which(".")["email"], serde_json::Value::Null);
    std::fs::write(h.path().join(".gitconfig"), "[user]\n\tname = Only Name\n").unwrap();
    assert!(h.hanko(&["which"]).unwrap().starts_with("Only Name\nNo email is set here."));
}

/// git takes the last value, so nothing outside the rules may stand below them.
#[test]
fn the_default_identity_never_overrides_a_folder() {
    let h = Home::new(&[]);
    let config = h.path().join(".gitconfig");
    let read = || std::fs::read_to_string(&config).unwrap();
    let applied = || serde_json::from_str::<serde_json::Value>(&h.hanko(&["list", "--json"]).unwrap()).unwrap()[0]["applied"].as_bool();
    let both = || (h.email(KUNDE), h.email(OTHER));
    // A new Mac: first the folder, then the default identity.
    std::fs::write(&config, "[alias]\n\tst = status\n").unwrap();
    h.hanko(&["add", "~/code/kunde", "--name", "K", "--email", "kunde@x"]).unwrap();
    h.hanko(&["global", "set", "--name", "New \"N\"", "--email", "new@x"]).unwrap();
    assert_eq!((both(), applied()), (("kunde@x".into(), "new@x".into()), Some(true)), "{}", read());
    assert_eq!(h.which(OTHER)["name"], "New \"N\"");
    assert!(read().starts_with("[alias]\n\tst = status\n[user]\n"));

    // The same through git, which puts a new section at the end.
    let rules = read().split_once("# >>> hanko >>>").unwrap().1.to_string();
    for set in [&["user.email", "plain@x"][..], &["include.path", "~/more.inc"]] {
        std::fs::write(h.path().join("more.inc"), "[user]\n\temail = plain@x\n").unwrap();
        std::fs::write(&config, format!("# mine\n# >>> hanko >>>{rules}")).unwrap();
        assert!(h.run("/usr/bin/git", &[&["config", "--global"], set].concat()).status.success());
        let own = read();
        assert!(own.starts_with("# mine\n# >>> hanko >>>"));
        assert_eq!((both(), applied()), (("plain@x".into(), "plain@x".into()), Some(false)));
        assert!(h.hanko(&["status", "--offline"]).unwrap().contains("Run `hanko activate kunde`"));
        assert!(h.check("kunde").1["email"].1.contains("hanko activate kunde"));
        h.hanko(&["activate", "kunde"]).unwrap();
        assert_eq!((both(), applied()), (("kunde@x".into(), "plain@x".into()), Some(true)), "{}", read());
        // Only the block has moved.
        let without = |s: &str| { let (a, b) = s.split_once("# >>> hanko >>>").unwrap(); format!("{a}{}", b.split_once("# <<< hanko <<<\n").unwrap().1) };
        assert_eq!(without(&read()), without(&own));
        let now = read();
        h.hanko(&["activate", "kunde"]).unwrap();
        assert_eq!(read(), now);
    }

    // Rules of the user's own count, too.
    let h = Home::new(NESTED);
    let config = h.path().join(".gitconfig");
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, format!("# for work\n{}", &text[text.find("[includeIf").unwrap()..])).unwrap();
    h.hanko(&["global", "set", "--name", "New", "--email", "new@x"]).unwrap();
    assert_eq!((h.email(KUNDE), h.which(&h.s("elsewhere"))["email"].as_str()), ("child@x".into(), Some("new@x")));
    assert!(std::fs::read_to_string(&config).unwrap().contains("\n# for work\n[includeIf"));

    // An included file wins over what hanko could set: said, and nothing changes.
    std::fs::write(h.path().join("more.inc"), "[user]\n\temail = more@x\n").unwrap();
    assert!(h.run("/usr/bin/git", &["config", "--global", "include.path", "~/more.inc"]).status.success());
    let (before, files) = (std::fs::read_to_string(&config).unwrap(), || std::fs::read_dir(h.path()).unwrap().count());
    let count = files();
    let e = h.hanko(&["global", "set", "--name", "New", "--email", "newer@x"]).unwrap_err();
    assert!(e.contains("was not changed: ~/more.inc sets another one"), "{e}");
    assert_eq!((std::fs::read_to_string(&config).unwrap(), files()), (before, count));
}

/// hanko's block goes down past settings that override it, but not past an own rule that would lose.
#[test]
fn the_block_never_passes_an_own_rule_that_would_lose() {
    let nested = "[includeIf \"gitdir:~/code/kunde/sub/\"]\n\tpath = ~/own\n";
    let server = "[includeIf \"hasconfig:remote.*.url:git@github.com:acme/**\"]\n\tpath = ~/own\n";
    let (user, ssh) = ("[user]\n\tname = X\n", "[core]\n\tsshCommand = ssh -v\n");
    let mail = "[user]\n\temail = own@x\n";
    let key = "[core]\n\tsshCommand = ssh -i ~/.ssh/own\n";
    // Own file, what stands below the block, does `kunde` stay without (full) effect?
    let cases = [
        (mail, format!("{nested}{user}"), true),
        (mail, format!("{nested}{ssh}"), true),
        (mail, format!("{server}{ssh}"), true),
        (mail, format!("{server}{user}{ssh}"), true),
        (key, format!("{server}{user}"), true),
        (key, format!("{nested}{ssh}{user}"), true),
        // Other ways to write the same.
        (mail, format!("{}{user}", nested.replace("gitdir:", "gitdir/i:").replace("kunde", "KUNDE")), true),
        (mail, format!("{}{user}", nested.replace("kunde/sub/", "kunde/**")), true),
        (mail, format!("{}{user}", nested.replace("~/code/kunde/sub/", "sub/")), true),
        (mail, format!("{}{user}", nested.replace("/\"]", "/\"] # [mine]")), true),
        (mail, format!("{}{user}", nested.replace("]\n\t", "] ")), true),
        (mail, format!("{}{user}", nested.replace("~/code/", "~/link/")), true),
        ("[include]\n\tpath = more\n", format!("{nested}{user}"), true),
        (mail, format!("[include]\n\tpath = ~/rules\n{user}"), true),
        // Nothing to lose: a folder elsewhere, and a rule that sets something else.
        (mail, format!("{}{user}", nested.replace("kunde/sub/", "other/")), false),
        ("[user]\n\tsigningkey = k\n", format!("{nested}{user}"), false),
    ];
    // Each case has its own home folder, so all at once.
    let case = |i: usize, own: &str, below: &str, stays: bool| {
        let h = Home::new(&[]);
        h.repo("code/kunde/sub/repo", "github.com");
        assert!(h.run("/usr/bin/git", &["-C", &h.s("code/kunde/sub/repo"), "remote", "set-url", "origin", "git@github.com:acme/x.git"]).status.success());
        std::os::unix::fs::symlink(h.s("code"), h.s("link")).unwrap();
        for (file, text) in [("own", own), ("more", mail), ("rules", nested)] {
            std::fs::write(h.s(file), text).unwrap();
        }
        h.hanko(&["add", "~/code/kunde", "--name", "K", "--email", "kunde@x", "--ssh-key", "~/.ssh/k"]).unwrap();
        let config = h.path().join(".gitconfig");
        let text = std::fs::read_to_string(&config).unwrap() + below;
        std::fs::write(&config, &text).unwrap();
        // git finds a rule through a link only if it starts there, so ask both ways.
        let of = |key: &str| {
            let at = |dir: &str| h.run("/bin/sh", &["-c", &format!("cd '{}' && git config {key}", h.s(dir))]).stdout;
            (at("code/kunde/sub/repo"), at("link/kunde/sub/repo"))
        };
        let all = || ["user.name", "user.email", "core.sshCommand"].map(of);
        let mut before = all();
        let files = || std::fs::read_dir(h.path()).unwrap().count();
        let count = files();
        let result = h.hanko(&["activate", "kunde"]);
        if !stays {
            result.unwrap();
            assert_eq!((h.git_get(KUNDE, "user.name"), h.mail(KUNDE)), ("K".into(), "kunde@x".into()), "{below}");
            return;
        }
        let e = result.unwrap_err();
        assert!(e.contains("“kunde” cannot be active") && e.contains("your own rule for") && e.contains("by hand"), "{below}: {e}");
        assert_eq!((std::fs::read_to_string(&config).unwrap(), files()), (text, count), "{below}");
        // Other commands work, and leave the rule alone, too. A few cases are enough for that.
        if i >= 6 {
            return;
        }
        h.hanko(&["add", "~/neu", "--email", "neu@x"]).map(drop).or_else(|e| if e.contains("“neu” cannot be active") { Ok(()) } else { Err(e) }).unwrap();
        h.hanko(&["edit", "kunde", "--email", "new@x"]).unwrap();
        assert!(h.hanko(&["status", "--offline"]).unwrap().contains("Run `hanko activate kunde`"));
        // The edited email counts only where the own rule never set one.
        if own == key {
            before[1] = (b"new@x\n".to_vec(), b"new@x\n".to_vec());
        }
        assert_eq!(all(), before, "{below}");
        let sets_name = below.contains(user);
        h.hanko(&["global", "set", "--name", "New", "--email", "g@x"]).unwrap();
        assert_eq!(all()[1..], before[1..], "{below}");
        assert_eq!(all()[0] == before[0], !sets_name, "{below}");
        h.hanko(&["rm", "kunde", "--yes"]).unwrap();
    };
    std::thread::scope(|s| {
        for (i, (own, below, stays)) in cases.iter().enumerate() {
            let case = &case;
            s.spawn(move || case(i, own, below, *stays));
        }
    });

    // The way out the message names: take over the own rule first. With two of them, one by one.
    let h = Home::new(&[]);
    h.init(&[&h.s("code/kunde/a/r"), &h.s("code/kunde/b/r")]);
    h.hanko(&["add", "~/code/kunde", "--name", "K", "--email", "kunde@x"]).unwrap();
    let config = h.path().join(".gitconfig");
    let mut text = std::fs::read_to_string(&config).unwrap();
    for dir in ["a", "b"] {
        std::fs::write(h.s(dir), format!("[user]\n\temail = {dir}@x\n")).unwrap();
        text += &format!("[includeIf \"gitdir:~/code/kunde/{dir}/\"]\n\tpath = ~/{dir}\n");
    }
    std::fs::write(&config, text + user).unwrap();
    for dir in ["a", "b"] {
        let e = h.hanko(&["activate", "kunde"]).unwrap_err();
        let adopt = format!("hanko adopt ~/code/kunde/{dir}/");
        assert!(e.contains(&adopt), "{e}");
        h.hanko(&["adopt", &format!("~/code/kunde/{dir}")]).unwrap();
        assert_eq!((h.email("code/kunde/a/r"), h.email("code/kunde/b/r")), ("a@x".into(), "b@x".into()));
    }
    h.hanko(&["activate", "kunde"]).unwrap();
    assert_eq!((h.email(KUNDE), h.email("code/kunde/a/r"), h.git_get(KUNDE, "user.name")), ("kunde@x".into(), "a@x".into(), "K".into()));

    // Taking over a rule must not put it above a setting it was below.
    let h = Home::new(&[]);
    h.init(&[&h.s("code/kunde/a/r"), &h.s("code/kunde/b/r")]);
    h.hanko(&["add", "~/code/kunde", "--name", "K", "--email", "kunde@x"]).unwrap();
    let config = h.path().join(".gitconfig");
    let mut text = std::fs::read_to_string(&config).unwrap();
    for dir in ["a", "b"] {
        std::fs::write(h.s(dir), format!("[user]\n\tname = N\n\temail = {dir}@x\n")).unwrap();
    }
    text += "[includeIf \"gitdir:~/code/kunde/a/\"]\n\tpath = ~/a\n[user]\n\temail = late@x\n[includeIf \"gitdir:~/code/kunde/b/\"]\n\tpath = ~/b\n";
    std::fs::write(&config, &text).unwrap();
    let e = h.hanko(&["adopt", "~/code/kunde/b"]).unwrap_err();
    assert!(e.contains("cannot be active") && e.ends_with("Nothing was changed.\n"), "{e}");
    assert_eq!((h.mail("code/kunde/b/r"), std::fs::read_to_string(&config).unwrap()), ("b@x".into(), text));
}

/// A key replaced below the block: the folder is not fully active, but its rule still counts.
#[test]
fn a_folder_with_a_replaced_key_still_has_its_rule() {
    let h = Home::new(&[]);
    h.init(&[&h.s("code/kunde/sub/r")]);
    h.hanko(&["add", "~/code/kunde", "--name", "K", "--email", "kunde@x", "--github"]).unwrap();
    h.hanko(&["add", "~/code/kunde/sub", "--name", "S", "--email", "sub@x", "--ssh-key", "~/.ssh/k", "--github"]).unwrap();
    let config = h.path().join(".gitconfig");
    std::fs::write(&config, std::fs::read_to_string(&config).unwrap() + "[core]\n\tsshCommand = ssh -v\n").unwrap();
    // Two folders are on the server, so a companion belongs to neither.
    h.companions(&[("one", "github.com")]);
    h.hanko(&["status", "--offline"]).unwrap();
    assert_eq!(h.mail("c/one"), "global@x");
    let out = h.hanko(&["status", "--offline"]).unwrap();
    assert!(out.contains("Not active: your default settings apply here"), "{out}");
    assert!(!h.check("kunde").1.values().any(|(_, message)| message.contains("sub@x")));
}

/// Values that go on in the next line, whatever that begins with.
#[test]
fn values_over_several_lines_stay_whole() {
    let alias = "[alias]\n\tx = \"!f() { \\\n\t\tgit status \\\n\t\t; }; f\"\n";
    let hash = "[alias]\n\ty = \"a \\\n# b\"\n";
    let header = "[alias]\n\tz = \"a \\\n[user]\"\n";
    // Not one: the \ is in a comment.
    let comment = "[alias]\n\tc = a # b \\\n\td = e\n";
    for (key, own) in [("alias.x", alias), ("alias.y", hash), ("alias.z", header), ("alias.d", comment), ("alias.x", &alias.replace('\n', "\r\n"))] {
        let h = Home::new(&[]);
        let config = h.path().join(".gitconfig");
        std::fs::write(&config, own).unwrap();
        let before = h.git_get("code/other", key);
        assert!(!before.is_empty());
        h.hanko(&["add", "~/code/kunde", "--name", "K", "--email", "kunde@x"]).unwrap();
        h.hanko(&["global", "set", "--name", "New", "--email", "new@x"]).unwrap();
        assert_eq!((h.git_get("code/other", key), h.mail(KUNDE), h.mail(OTHER)), (before, "kunde@x".into(), "new@x".into()), "{own}");
    }
    // The same where the block moves.
    let h = Home::new(&[]);
    h.hanko(&["add", "~/code/kunde", "--name", "K", "--email", "kunde@x"]).unwrap();
    let config = h.path().join(".gitconfig");
    std::fs::write(&config, std::fs::read_to_string(&config).unwrap() + "[user]\n\tname = \"Max \\\n# M\"\n").unwrap();
    h.hanko(&["activate", "kunde"]).unwrap();
    assert_eq!((h.git_get(KUNDE, "user.name"), h.git_get(OTHER, "user.name")), ("K".into(), "Max # M".into()));
}

/// "Nothing was changed." is true, also for the backup.
#[test]
fn a_failed_global_set_changes_nothing() {
    let begin = "# >>> hanko >>>\n";
    let end = "# <<< hanko <<<\n";
    let more = "contains the hanko block more than once";
    type Damage<'a> = &'a dyn Fn(&str) -> String;
    let cases: [(Damage, &str); 6] = [
        (&|t| t.replace(end, ""), "add this line below the last rule of hanko: `# <<< hanko <<<`"),
        (&|t| t.replace(begin, ""), "add this line above the first rule of hanko: `# >>> hanko >>>`"),
        (&|t| t.replace(end, &end.repeat(2)), more),
        (&|t| t.replace(begin, &begin.repeat(2)), more),
        (&|t| t.to_string() + "[user]\n\tname = Old\n", "could not lock config file"),
        (&|t| t.to_string() + "[user\n", "bad config"),
    ];
    for (damage, says) in cases {
        let h = Home::new(&[]);
        h.hanko(&["add", "~/code/kunde", "--name", "K", "--email", "kunde@x"]).unwrap();
        let config = h.path().join(".gitconfig");
        // Without a default identity both settings are new, so hanko writes before git does.
        let text = damage(std::fs::read_to_string(&config).unwrap().split_once("global@x\n").unwrap().1);
        std::fs::write(&config, &text).unwrap();
        if says.contains("lock") {
            std::fs::write(h.s(".gitconfig.lock"), "").unwrap();
        }
        let files = || std::fs::read_dir(h.path()).unwrap().count();
        let count = files();
        let e = h.hanko(&["global", "set", "--name", "New", "--email", "new@x"]).unwrap_err();
        assert!(e.contains(says) && e.matches("Nothing was changed.").count() == 1, "{e}");
        assert_eq!((std::fs::read_to_string(&config).unwrap(), files()), (text, count), "{e}");
    }
    // Only a space behind the line: not missing.
    let h = Home::new(&[]);
    h.hanko(&["add", "~/code/kunde", "--name", "K", "--email", "kunde@x"]).unwrap();
    let config = h.path().join(".gitconfig");
    // An empty email counts as set, and git would use it.
    std::fs::write(&config, std::fs::read_to_string(&config).unwrap().replace(end, "# <<< hanko <<< \n[user]\n\temail =\n")).unwrap();
    h.hanko(&["global", "set", "--name", "New", "--email", "new@x"]).unwrap();
    assert_eq!((h.mail(KUNDE), h.mail(OTHER)), ("kunde@x".into(), "new@x".into()));
}

/// The default identity is the one git uses, wherever it is set.
#[test]
fn the_default_identity_can_be_in_another_file() {
    for (config, file) in [(None, ".config/git/config"), (Some("[include]\n\tpath = ~/.gitconfig.local\n"), ".gitconfig.local")] {
        let h = Home::new(&[]);
        std::fs::remove_file(h.path().join(".gitconfig")).unwrap();
        if let Some(text) = config {
            std::fs::write(h.path().join(".gitconfig"), text).unwrap();
        }
        std::fs::create_dir_all(h.path().join(".config/git")).unwrap();
        std::fs::write(h.path().join(file), "[user]\n\tname = Else Where\n\temail = else@x\n").unwrap();
        // `global` asks them, and the real glab asks gitlab.com if nothing is set up.
        for (tool, says) in [("gh", "echo '{\"hosts\":{}}'"), ("glab", "echo 'x No token found'; exit 1")] {
            use std::os::unix::fs::PermissionsExt;
            let path = h.path().join("bin").join(tool);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, format!("#!/bin/sh\n{says}\n")).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        for args in [&["which", "."][..], &["global"], &["status", "--offline"]] {
            let out = h.hanko(args).unwrap();
            assert!(out.contains("Else Where <else@x>"), "{file} {args:?}: {out}");
        }
        // Also the name for a new folder. Setting it goes to `~/.gitconfig` and counts.
        assert!(h.hanko(&["add", "~/code/kunde", "--email", "kunde@x"]).unwrap().contains("Else Where <kunde@x>"));
        assert_eq!((h.email(KUNDE), h.email(OTHER)), ("kunde@x".into(), "else@x".into()));
        h.hanko(&["global", "set", "--name", "New", "--email", "new@x"]).unwrap();
        assert_eq!((h.email(KUNDE), h.email(OTHER)), ("kunde@x".into(), "new@x".into()));
        assert!(std::fs::read_to_string(h.path().join(file)).unwrap().contains("else@x"), "stays as it is");
    }
    // A file git cannot read is an error, not "none".
    let h = Home::new(&[]);
    std::fs::write(h.path().join(".gitconfig"), "[user\n").unwrap();
    assert!(h.hanko(&["which", "."]).unwrap_err().contains("bad config"));
}

/// git takes these variables before every setting, so the folder's identity does not count then.
#[test]
fn variables_of_the_terminal_are_noticed() {
    let h = Home::new(&[]);
    h.hanko(&["add", "~/code/kunde", "--name", "K", "--email", "kunde@x", "--ssh-key", "~/.ssh/k"]).unwrap();
    let with = |vars: &[&str], args: &[&str]| {
        let out = h.run("/usr/bin/env", &[vars, &[env!("CARGO_BIN_EXE_hanko")], args].concat());
        (out.status.code(), String::from_utf8(out.stdout).unwrap())
    };
    let repo = h.s(KUNDE);
    for (var, name) in [("GIT_AUTHOR_EMAIL=old@x", "GIT_AUTHOR_EMAIL"), ("GIT_COMMITTER_NAME=Old", "GIT_COMMITTER_NAME"), ("GIT_SSH_COMMAND=ssh -i secret", "GIT_SSH_COMMAND")] {
        let (code, text) = with(&[var], &["check", "kunde"]);
        assert!(code == Some(1) && text.contains(&format!("this terminal sets {name}, and Git uses that instead")) && !text.contains("secret"), "{text}");
        assert!(with(&[var], &["which", &repo]).1.contains(&format!("unset {name}")));
    }
    // The same as the folder's, or empty: nothing to say.
    let same = &["GIT_AUTHOR_EMAIL=kunde@x", "GIT_COMMITTER_NAME=K", "GIT_SSH_COMMAND="];
    assert!(!with(same, &["check", "kunde"]).1.contains("this terminal sets") && !with(same, &["which", &repo]).1.contains("unset"));
}

/// `hanko check` without a folder takes the one you are in, the innermost if they are nested.
#[test]
fn check_without_a_folder_takes_the_current_one() {
    let h = Home::new(&[]);
    let e = h.hanko(&["check"]).unwrap_err();
    assert!(e.contains("You are not in a folder of hanko") && e.contains("hanko check FOLDER"), "{e}");
    h.hanko(&["add", "~/code/kunde", "--email", "kunde@x"]).unwrap();
    h.hanko(&["add", "~/code", "--email", "code@x"]).unwrap();
    for (dir, name) in [(KUNDE, "kunde"), (OTHER, "code"), ("code", "code")] {
        let out = Command::new(env!("CARGO_BIN_EXE_hanko"))
            .arg("check")
            .current_dir(h.path().join(dir))
            .env("HOME", h.path())
            .env("HANKO_NO_UPDATE_CHECK", "1")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HANKO_KEYCHAIN", h.keychain())
            .env_remove("HANKO_DATA_DIR")
            .output()
            .unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(out.status.success() && text.contains(&format!("Checking “{name}”")), "{dir}: {text}");
    }
    assert!(h.hanko(&["key"]).unwrap_err().contains("hanko key FOLDER"));
    std::fs::create_dir_all(h.path().join(".ssh")).unwrap();
    h.hanko(&["edit", "kunde", "--ssh-key", "~/.ssh/k"]).unwrap();
    std::fs::write(h.path().join(".ssh/k.pub"), "ssh-ed25519 AAAA k\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_hanko")).args(["key", "--json"]).current_dir(h.path().join(KUNDE)).env("HOME", h.path()).env("HANKO_NO_UPDATE_CHECK", "1").env("GIT_CONFIG_NOSYSTEM", "1").env_remove("HANKO_DATA_DIR").output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["folder"] == "kunde" && v["publicKey"] == "ssh-ed25519 AAAA k", "{v}");
    // Named by a path inside it, the whole folder is not meant.
    let e = h.hanko(&["rm", KUNDE, "--yes"]).unwrap_err();
    assert!(e.contains("inside “kunde” (~/code/kunde/)"), "{e}");
    assert!(h.hanko(&["key", "nope"]).unwrap_err().contains("Known folders: kunde, code"));
}

/// Moved or renamed, the repos use another identity from then on: that must not look fine.
#[test]
fn a_moved_folder_is_noticed() {
    let h = Home::new(&[]);
    let exists = || serde_json::from_str::<serde_json::Value>(&h.hanko(&["list", "--json"]).unwrap()).unwrap()[0]["exists"].as_bool();
    let note = "does not exist yet. The identity applies as soon as it does.";
    assert!(h.hanko(&["add", "~/new", "--email", "new@x"]).unwrap().contains(&format!("~/new/ {note}")));
    assert_eq!(exists(), Some(false));
    h.hanko(&["rm", "new", "--yes"]).unwrap();

    assert!(!h.hanko(&["add", "~/code/kunde", "--email", "kunde@x"]).unwrap().contains(note));
    assert!(!h.hanko(&["status", "--offline"]).unwrap().contains("Folder not found"));
    std::fs::rename(h.path().join("code/kunde"), h.path().join("code/client")).unwrap();
    assert_eq!((exists(), h.email("code/client/repo")), (Some(false), "global@x".into()));
    let text = h.hanko(&["status", "--offline"]).unwrap();
    assert!(text.contains("Folder not found. If you moved it: `hanko edit kunde --dir PATH`"), "{text}");
    let (level, message) = h.check("kunde").1.remove("email").unwrap();
    assert_eq!((level.as_str(), message.lines().next()), ("warn", Some("The folder ~/code/kunde/ does not exist")));
    // The advice works.
    h.hanko(&["edit", "kunde", "--dir", "~/code/client"]).unwrap();
    assert_eq!((exists(), h.email("code/client/repo")), (Some(true), "kunde@x".into()));
}

/// The repos of a linked folder say nothing about one that was moved.
#[test]
fn a_moved_folder_is_noticed_next_to_a_linked_one() {
    let h = Home::new(&[]);
    h.init(&["mate/r", "notes/r"]);
    h.hanko(&["add", "~/code/kunde", "--email", "kunde@x"]).unwrap();
    for dir in ["~/mate", "~/notes"] {
        h.hanko(&["link", "kunde", dir]).unwrap();
    }
    let email = || h.check("kunde").1.remove("email").unwrap();
    assert_eq!(email(), ("ok".into(), "kunde@x ✓".into()));

    // A linked one is gone: named as well, and the advice works.
    std::fs::rename(h.path().join("notes"), h.path().join("notes2")).unwrap();
    let (level, message) = email();
    assert_eq!(level, "warn", "{message}");
    assert!(message.starts_with("The linked folder ~/notes/ does not exist\nTo take it out: hanko unlink ~/notes/\n") && message.ends_with("\nIn the folders that are there: kunde@x ✓"), "{message}");
    h.hanko(&["unlink", "~/notes/"]).unwrap();
    assert_eq!(email().0, "ok");

    std::fs::rename(h.path().join("code/kunde"), h.path().join("code/client")).unwrap();
    let (level, message) = email();
    assert_eq!(level, "warn", "{message}");
    assert!(message.starts_with("The folder ~/code/kunde/ does not exist\nIf you moved it: hanko edit kunde --dir PATH\n"), "{message}");
    // Something wrong in the linked one still counts.
    h.own_rule("~/mate/", "own");
    let (level, message) = email();
    assert!(level == "fail" && message.starts_with("The folder ~/code/kunde/ does not exist") && message.contains("Git returns own@x"), "{message}");

    // Changing something else does not promise that the old place comes back.
    let out = h.hanko(&["edit", "kunde", "--name", "K"]).unwrap();
    assert!(out.contains("The folder ~/code/kunde/ does not exist. If you moved it: `hanko edit kunde --dir PATH`") && !out.contains("yet"), "{out}");
    // Not active: it does not apply as soon as the folder is there.
    let out = h.hanko(&["add", "~/new", "--email", "new@x", "--no-activate"]).unwrap();
    assert!(out.contains("~/new/ does not exist yet.") && !out.contains("The identity applies"), "{out}");
}

/// A name or an email from someone else's repo may hold characters that nobody sees.
#[test]
fn invisible_characters_are_no_disguise() {
    let h = Home::new(&[]);
    // Taken out of the name, it would be the repo next to it.
    h.init(&["work/a", "work/a\u{200e}"]);
    h.hanko(&["add", "~/work", "--email", "work@x"]).unwrap();
    let set = |repo: &str, email: &str| assert!(h.run("/usr/bin/git", &["-C", repo, "config", "user.email", email]).status.success());
    set("work/a\u{200e}", "wo\u{200b}rk@x");
    let message = h.check("work").1["repos"].1.clone();
    assert!(message.contains("~/work/a<U+200E>: wo<U+200B>rk@x, set in the repo itself"), "{message}");

    let which = h.which("work/a\u{200e}");
    assert_eq!((which["email"].as_str(), &which["altered"]), (Some("wo<U+200B>rk@x"), &serde_json::json!(["email"])));
    assert_eq!(h.which("work/a")["altered"], serde_json::json!([]));
    assert!(h.hanko(&["which", "work/a\u{200e}"]).unwrap().contains("<wo<U+200B>rk@x>"));

    // The same when git refuses such a repo.
    std::fs::rename(h.path().join("work"), h.path().join("all")).unwrap();
    h.init(&["work/a\u{200e}"]);
    let out = h.run("/usr/bin/env", &["GIT_TEST_ASSUME_DIFFERENT_OWNER=1", env!("CARGO_BIN_EXE_hanko"), "check", "work"]);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("open the repo in the terminal and run: git config --global --add safe.directory \"$(pwd -P)\""), "{text}");

    // Typed in, it is refused, wherever that is.
    for args in [&["add", "~/new", "--email", "n\u{200d}@x"][..], &["edit", "work", "--email", "n\u{ad}@x"], &["global", "set", "--name", "N", "--email", "n\u{feff}@x"]] {
        let e = h.hanko(args).unwrap_err();
        assert!(e.contains("The Git email contains an invisible character (U+"), "{e}");
    }
    // One from before can still be used: only a new one is checked.
    let store = h.path().join("Library/Application Support/io.github.timosg.hanko/profiles.json");
    std::fs::write(&store, std::fs::read_to_string(&store).unwrap().replace("work@x", "wo\u{200b}rk@x")).unwrap();
    h.hanko(&["edit", "work", "--name", "W"]).unwrap();
    h.hanko(&["edit", "work", "--email", "work@x"]).unwrap();
}

/// macOS finds `code` as `Code`, too, but git does not: a rule with the wrong case never applies.
#[test]
fn upper_and_lower_case_come_from_the_disk() {
    let h = Home::new(&[]);
    if !h.path().join("CODE").exists() {
        return; // This disk tells them apart itself.
    }
    let out = h.hanko(&["add", "~/Code/KUNDE", "--short", "kunde", "--email", "kunde@x"]).unwrap();
    assert!(out.contains("~/code/kunde/") && !out.contains("does not exist yet"), "{out}");
    assert_eq!(h.email(KUNDE), "kunde@x");
    // The same folder, however it is written.
    assert!(h.hanko(&["add", "~/CODE/kunde", "--email", "a@x"]).unwrap_err().contains("To change it: hanko edit "));
    std::fs::create_dir_all(h.path().join("mail/Extern")).unwrap();
    h.hanko(&["link", "kunde", "~/MAIL/extern"]).unwrap();
    assert!(h.hanko(&["list"]).unwrap().contains("also ~/mail/Extern/"));

    // Renamed later, only in case.
    std::fs::rename(h.path().join("code/kunde"), h.path().join("code/Kunde X")).unwrap();
    h.hanko(&["edit", "kunde", "--dir", "~/code/Kunde X"]).unwrap();
    std::fs::rename(h.path().join("code/Kunde X"), h.path().join("code/kunde x")).unwrap();
    assert_eq!(h.email("code/kunde x/repo"), "global@x");
    let command = "hanko edit kunde --dir '~/code/kunde x/'";
    let text = h.hanko(&["status", "--offline"]).unwrap();
    assert!(text.contains("The folder is spelled ~/code/kunde x/ on the disk") && text.contains(command), "{text}");
    let (level, message) = h.check("kunde").1.remove("email").unwrap();
    assert!(level == "fail" && message.contains(command), "{message}");
    // The advice works.
    h.hanko(&["edit", "kunde", "--dir", "~/code/kunde x/"]).unwrap();
    assert_eq!((h.email("code/kunde x/repo"), h.check("kunde").1["email"].0.as_str()), ("kunde@x".into(), "ok"));
}

/// Something hanko needs is gone: never green, and it says what to do.
#[test]
fn missing_parts_are_noticed() {
    let h = Home::new(&[]);
    h.hanko(&["add", "~/code/kunde", "--email", "kunde@x"]).unwrap();
    // git skips a rule without its file and says nothing.
    std::fs::remove_file(h.path().join(".gitconfig-kunde")).unwrap();
    assert_eq!(h.email(KUNDE), "global@x");
    assert!(h.hanko(&["status", "--offline"]).unwrap().contains("Run `hanko activate kunde`"));
    h.hanko(&["activate", "kunde"]).unwrap();
    assert_eq!(h.email(KUNDE), "kunde@x");

    h.hanko(&["link", "kunde", "~/code/other"]).unwrap();
    assert!(!h.hanko(&["list"]).unwrap().contains("not found"));
    std::fs::rename(h.path().join("code/other"), h.path().join("code/moved")).unwrap();
    for args in [&["list"][..], &["status", "--offline"]] {
        assert!(h.hanko(args).unwrap().contains("also ~/code/other/ (not found. If you moved it: `hanko unlink ~/code/other/`, then `hanko link kunde PATH`)"));
    }
    h.hanko(&["unlink", "~/code/other/"]).unwrap();
    h.hanko(&["link", "kunde", "~/code/moved"]).unwrap();
    assert_eq!(h.email("code/moved"), "kunde@x");

    let store = h.path().join("Library/Application Support/io.github.timosg.hanko/profiles.json");
    std::fs::write(&store, "{").unwrap();
    let e = h.hanko(&["list"]).unwrap_err();
    assert!(e.contains("is not valid") && e.contains(&*store.to_string_lossy()), "{e}");
    // As the message says.
    std::fs::rename(&store, h.path().join("broken.json")).unwrap();
    assert_eq!(h.email("code/moved"), "kunde@x");
    h.hanko(&["add", "~/code/kunde", "--email", "kunde@x"]).unwrap();
    assert_eq!(h.email(KUNDE), "kunde@x");
}

/// `link` and `edit --dir` would replace the identity file of a folder from another Mac.
#[test]
fn a_folder_of_another_mac_keeps_its_signing() {
    let h = Home::new(&[]);
    h.init(&["oss"]);
    h.hanko(&["add", "~/oss", "--email", "oss@x"]).unwrap();
    std::fs::remove_dir_all(h.path().join("Library/Application Support/io.github.timosg.hanko")).unwrap();
    h.run("/usr/bin/git", &["config", "--file", ".gitconfig-oss", "user.signingkey", "K"]);
    h.hanko(&["add", "~/code", "--email", "a@x"]).unwrap();
    let config = || std::fs::read_to_string(h.path().join(".gitconfig")).unwrap();
    let before = config();
    let oss = h.path().join("oss").to_string_lossy().into_owned();
    for args in [&["link", "code", &oss][..], &["edit", "code", "--dir", "~/oss"]] {
        let e = h.hanko(args).unwrap_err();
        assert!(e.contains("user.signingkey") && e.contains("hanko add ~/oss/") && config() == before, "{args:?}: {e}");
    }
    // Without such settings there is nothing to lose.
    h.run("/usr/bin/git", &["config", "--file", ".gitconfig-oss", "--unset", "user.signingkey"]);
    h.hanko(&["link", "code", &oss]).unwrap();
    assert_eq!(h.email("oss"), "a@x");
}

/// `~/.gitconfig` came with the dotfiles of another Mac: hanko names the folders and how to get them back.
#[test]
fn folders_of_another_mac_are_named() {
    let h = Home::new(&[]);
    h.hanko(&["add", "~/code/kunde", "--name", "O'Neil X", "--email", "kunde@x", "--ssh-key", "~/.ssh/k"]).unwrap();
    h.hanko(&["add", "~/oss", "--email", "oss@x"]).unwrap();
    std::fs::remove_dir_all(h.path().join("Library/Application Support/io.github.timosg.hanko")).unwrap();
    std::fs::remove_file(h.path().join(".gitconfig-oss")).unwrap();
    std::fs::create_dir_all(h.path().join("oss")).unwrap();
    let text = h.hanko(&["status", "--offline"]).unwrap();
    assert!(!text.contains("No folders yet") && text.contains("Not active: ~/.gitconfig-oss is missing") && text.contains("hanko add ~/oss/ --email EMAIL"), "{text}");
    let command = text.lines().find(|l| l.contains("hanko add ~/code/kunde/")).unwrap().trim().replacen("hanko", env!("CARGO_BIN_EXE_hanko"), 1);
    assert!(h.run("/bin/sh", &["-c", &command]).status.success(), "{command}");
    let w = h.which(KUNDE);
    assert_eq!((w["source"].as_str(), w["name"].as_str(), w["email"].as_str(), w["sshKey"].as_str()), (Some("folder"), Some("O'Neil X"), Some("kunde@x"), Some("~/.ssh/k")));
    let text = h.hanko(&["status", "--offline"]).unwrap();
    assert!(!text.contains("hanko add ~/code/kunde"), "{text}");
    // A folder that is not on this Mac is no news.
    std::fs::remove_dir_all(h.path().join("oss")).unwrap();
    assert!(!h.hanko(&["status", "--offline"]).unwrap().contains("oss"));
}

impl Home {
    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.path().join(file)).unwrap()
    }

    /// As on a new Mac: hanko's own data is gone, `~/.gitconfig` and the identity files are there.
    fn forget(&self) {
        std::fs::remove_dir_all(self.path().join("Library/Application Support/io.github.timosg.hanko")).unwrap();
    }

    /// Runs the command that `hanko status` shows for `dir`.
    fn suggested(&self, dir: &str) -> (String, Output) {
        let text = self.hanko(&["status", "--offline"]).unwrap();
        let command = text.lines().map(str::trim).find(|l| l.starts_with("hanko ") && l.contains(dir)).unwrap_or_else(|| panic!("{text}")).to_string();
        let out = self.run("/bin/sh", &["-c", &command.replacen("hanko", env!("CARGO_BIN_EXE_hanko"), 1)]);
        (command, out)
    }

    fn set_up_as_suggested(&self, dir: &str) -> String {
        let (command, out) = self.suggested(dir);
        assert!(out.status.success(), "{command}\n{}", String::from_utf8_lossy(&out.stderr));
        command
    }

    fn setting(&self, repo: &str, key: &str) -> String {
        String::from_utf8(self.run("/usr/bin/git", &["-C", &self.s(repo), "config", key]).stdout).unwrap().trim().to_string()
    }

    fn backups_of(&self, file: &str) -> usize {
        let start = format!("{file}.bak-");
        std::fs::read_dir(self.path()).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with(&start)).count()
    }
}

/// Two folders with the same last part: setting one up again must not take the other one's file.
#[test]
fn setting_up_again_never_takes_the_file_of_another_folder() {
    let h = Home::new(&[]);
    h.init(&["x/work/r"]);
    h.init(&["code/work/r"]);
    h.hanko(&["add", "~/code/work", "--email", "code@x"]).unwrap();
    h.hanko(&["add", "~/x/work", "--short", "x-work", "--email", "x@x"]).unwrap();
    h.forget();
    // Not cloned yet, so nothing names it.
    std::fs::rename(h.path().join("code/work"), h.path().join("away")).unwrap();
    let work = h.read(".gitconfig-work");
    for missing in [false, true] {
        if missing {
            std::fs::remove_file(h.path().join(".gitconfig-work")).unwrap();
        }
        let e = h.hanko(&["add", "~/x/work", "--short", "work", "--email", "x@x", "--name", "X"]).unwrap_err();
        assert!(e.contains("belongs to hanko's rule for ~/code/work/") && e.contains("--short NAME"), "{e}");
        assert_eq!(h.path().join(".gitconfig-work").exists(), !missing);
        assert_eq!(h.email("x/work/r"), "x@x");
    }
    std::fs::write(h.path().join(".gitconfig-work"), &work).unwrap();
    assert!(h.set_up_as_suggested("~/x/work/").contains("--short x-work"));
    std::fs::rename(h.path().join("away"), h.path().join("code/work")).unwrap();
    assert!(!h.set_up_as_suggested("~/code/work/").contains("--short"));
    assert_eq!((h.email("x/work/r"), h.email("code/work/r"), h.read(".gitconfig-work")), ("x@x".into(), "code@x".into(), work));

    // The rule's own file is gone, and another folder has the obvious name.
    h.forget();
    std::fs::remove_file(h.path().join(".gitconfig-x-work")).unwrap();
    h.hanko(&["add", "~/other", "--short", "x-work", "--email", "o@x"]).unwrap_err();
    let (command, _) = h.suggested("~/x/work/");
    assert!(command.contains("--short x-work"), "{command}");
}

/// A file of hanko's that no rule uses any more may still hold the only copy of something.
#[test]
fn an_old_identity_file_is_kept_as_a_backup() {
    let h = Home::new(&[]);
    h.hanko(&["add", "~/work", "--email", "old@x"]).unwrap();
    h.forget();
    std::fs::write(h.path().join(".gitconfig"), "[user]\n\tname = G\n").unwrap();
    h.hanko(&["add", "~/work", "--email", "new@x"]).unwrap();
    assert!(h.read(".gitconfig-work").contains("new@x"));
    assert_eq!(h.backups_of(".gitconfig-work"), 1);
    // An ordinary change needs none.
    h.hanko(&["edit", "work", "--email", "newer@x"]).unwrap();
    assert_eq!(h.backups_of(".gitconfig-work"), 1);
}

/// Signing and SSH options are in the user's own file: it stays the folder's file.
#[test]
fn an_adopted_folder_is_set_up_again_with_its_file() {
    for file in [".config/git/client", ".gitconfig-client"] {
        let h = Home::new(&[]);
        std::fs::create_dir_all(h.path().join(".config/git")).unwrap();
        let text = "[user]\n\tname = C\n\temail = client@x\n\tsigningkey = ABC\n[commit]\n\tgpgsign = true\n[core]\n\tsshCommand = ssh -i ~/.ssh/k -p 2222\n";
        std::fs::write(h.path().join(file), text).unwrap();
        std::fs::write(h.path().join(".gitconfig"), format!("[user]\n\tname = G\n\temail = global@x\n[includeIf \"gitdir:~/code/kunde/\"]\n\tpath = ~/{file}\n")).unwrap();
        h.hanko(&["adopt", "~/code/kunde"]).unwrap();
        h.forget();
        let config = h.read(".gitconfig");
        h.set_up_as_suggested("~/code/kunde/");
        assert_eq!((h.read(file).as_str(), h.read(".gitconfig")), (text, config));
        assert!(h.hanko(&["list"]).unwrap().contains("client "));
        h.hanko(&["activate", "client"]).unwrap();

        // Typed by hand, without the key and with another email: only that changes.
        h.forget();
        assert!(h.hanko(&["add", "~/code/kunde", "--email", "new@x"]).unwrap().contains("The SSH key stays as it was: ~/.ssh/k"));
        assert_eq!((h.email(KUNDE).as_str(), h.setting(KUNDE, "user.signingkey").as_str(), h.setting(KUNDE, "core.sshCommand").as_str()), ("new@x", "ABC", "ssh -i ~/.ssh/k -p 2222"));
        assert_eq!(h.which(KUNDE)["name"], "C");
    }
}

/// What the user added to a file of hanko's stays as well, or hanko says so before it writes.
#[test]
fn additions_to_a_file_of_hanko_are_never_lost_silently() {
    let h = Home::new(&[]);
    h.hanko(&["add", "~/code/kunde", "--email", "kunde@x"]).unwrap();
    assert!(h.run("/usr/bin/git", &["config", "--file", &h.s(".gitconfig-kunde"), "commit.gpgsign", "true"]).status.success());
    h.forget();
    let before = (h.read(".gitconfig"), h.read(".gitconfig-kunde"));
    let e = h.hanko(&["add", "~/code/kunde", "--short", "other", "--email", "kunde@x"]).unwrap_err();
    assert!(e.contains("commit.gpgsign") && e.contains("`--short kunde`") && e.contains("Nothing was changed."), "{e}");
    assert_eq!((h.read(".gitconfig"), h.read(".gitconfig-kunde")), before);
    h.hanko(&["add", "~/code/kunde", "--email", "new@x"]).unwrap();
    assert_eq!((h.email(KUNDE).as_str(), h.setting(KUNDE, "commit.gpgsign").as_str()), ("new@x", "true"));
}

/// Another short name means another file, with all that was in the old one.
#[test]
fn a_new_short_name_keeps_additions() {
    let h = Home::new(&[]);
    h.hanko(&["add", "~/code/kunde", "--email", "kunde@x"]).unwrap();
    // Nothing added: nothing to back up.
    h.hanko(&["edit", "kunde", "--short", "plain", "--email", "plain@x"]).unwrap();
    assert_eq!((h.email(KUNDE).as_str(), h.backups_of(".gitconfig-plain")), ("plain@x", 0));
    assert!(h.run("/usr/bin/git", &["config", "--file", &h.s(".gitconfig-plain"), "commit.gpgsign", "true"]).status.success());
    // A file from before is in the way.
    std::fs::write(h.path().join(".gitconfig-job"), h.read(".gitconfig-plain").replace("plain@x", "old@x")).unwrap();
    h.hanko(&["edit", "plain", "--short", "job", "--email", "job@x"]).unwrap();
    assert_eq!((h.email(KUNDE).as_str(), h.setting(KUNDE, "commit.gpgsign").as_str()), ("job@x", "true"));
    assert!(h.read(".gitconfig-job").contains("(profile \"job\")") && !h.path().join(".gitconfig-plain").exists());
    let backups: Vec<_> = std::fs::read_dir(h.path()).unwrap().map(|e| e.unwrap().path()).filter(|p| p.to_string_lossy().contains(".gitconfig-job.bak-")).collect();
    assert!(backups.iter().any(|b| std::fs::read_to_string(b).unwrap().contains("old@x")), "{backups:?}");
    // Only upper and lower case: on most Macs still the same file.
    h.hanko(&["edit", "job", "--short", "Job"]).unwrap();
    assert_eq!((h.email(KUNDE).as_str(), h.setting(KUNDE, "commit.gpgsign").as_str()), ("job@x", "true"));
}

/// Linked folders share one file, so they come back together. A folder that uses the file of one
/// hanko knows is linked to it.
#[test]
fn linked_folders_are_set_up_again_together() {
    let h = Home::new(&[]);
    h.init(&["notes/r"]);
    h.hanko(&["add", "~/code/kunde", "--email", "kunde@x"]).unwrap();
    h.hanko(&["link", "kunde", "~/notes"]).unwrap();
    h.forget();
    let config = h.read(".gitconfig");
    // Another identity for one of them would change the other one, too.
    assert!(h.hanko(&["add", "~/code/kunde", "--email", "new@x"]).unwrap_err().contains("belongs to hanko's rule for ~/notes/"));
    assert_eq!((h.read(".gitconfig"), h.email("notes/r")), (config.clone(), "kunde@x".into()));
    h.set_up_as_suggested("~/code/kunde/");
    assert!(h.hanko(&["list"]).unwrap().contains("also ~/notes/"));
    assert_eq!(h.read(".gitconfig"), config);

    h.init(&["more/r"]);
    let more = "[includeIf \"gitdir:~/more/\"]\n    path = ~/.gitconfig-kunde\n# <<< hanko <<<";
    std::fs::write(h.path().join(".gitconfig"), config.replace("# <<< hanko <<<", more)).unwrap();
    assert_eq!(h.set_up_as_suggested("~/more/"), "hanko link kunde ~/more/");
    assert_eq!((h.email("more/r"), h.email("notes/r"), h.email(KUNDE)), ("kunde@x".into(), "kunde@x".into(), "kunde@x".into()));
}

/// A failed setup leaves the rule and the file that were there before.
#[test]
fn a_failed_setup_puts_everything_back() {
    let h = Home::new(&[]);
    h.hanko(&["add", "~/code", "--email", "code@x", "--ssh-key", "~/.ssh/k"]).unwrap();
    std::fs::write(h.path().join("own"), "[user]\n\temail = own@x\n").unwrap();
    std::fs::write(h.path().join(".gitconfig"), h.read(".gitconfig") + "[includeIf \"gitdir:~/code/x/\"]\n\tpath = ~/own\n[core]\n\tsshCommand = ssh -i ~/.ssh/other\n").unwrap();
    h.forget();
    let before = (h.read(".gitconfig"), h.read(".gitconfig-code"), h.backups_of(".gitconfig"));
    for email in ["code@x", "new@x"] {
        let e = h.hanko(&["add", "~/code", "--email", email, "--ssh-key", "~/.ssh/k"]).unwrap_err();
        assert!(e.contains("cannot be active") && e.contains("The folder was not set up."), "{e}");
        assert_eq!((h.read(".gitconfig"), h.read(".gitconfig-code"), h.backups_of(".gitconfig")), before);
        assert_eq!((h.email(OTHER).as_str(), h.backups_of(".gitconfig-code")), ("code@x", 0));
    }
    assert!(h.hanko(&["list", "--json"]).unwrap().trim() == "[]");
}

/// A rule in hanko's part that hanko does not know is not the user's own, and its repos are not
/// those of the folder around it.
#[test]
fn unknown_rules_are_hankos_and_keep_their_repos() {
    let h = Home::new(&[]);
    h.hanko(&["add", "~/code/kunde", "--email", "kunde@x"]).unwrap();
    h.forget();
    h.hanko(&["add", "~/code", "--email", "code@x"]).unwrap();
    let w = h.which(KUNDE);
    assert_eq!((w["source"].as_str(), w["folder"].as_str(), w["unknown"].as_bool()), (Some("folder"), Some("~/code/kunde/"), Some(true)));
    let text = h.hanko(&["which", &h.s(KUNDE)]).unwrap();
    assert!(text.contains("hanko's rule for ~/code/kunde/") && !text.contains("your own rule"), "{text}");
    let report = h.hanko(&["check", "code"]).unwrap();
    assert!(!report.contains("kunde@x"), "{report}");
}

/// Written again, but hanko cannot know what else was in it.
#[test]
fn a_missing_adopted_file_is_written_again_with_a_warning() {
    let h = Home::new(&[]);
    std::fs::create_dir_all(h.path().join(".config/git")).unwrap();
    std::fs::write(h.path().join(".config/git/client"), "[user]\n\temail = client@x\n\tsigningkey = ABC\n").unwrap();
    std::fs::write(h.path().join(".gitconfig"), h.read(".gitconfig") + "[includeIf \"gitdir:~/code/kunde/\"]\n\tpath = ~/.config/git/client\n").unwrap();
    h.hanko(&["adopt", "~/code/kunde"]).unwrap();
    std::fs::remove_dir_all(h.path().join(".config")).unwrap();
    let out = h.run(env!("CARGO_BIN_EXE_hanko"), &["activate", "client"]);
    let text = [out.stdout, out.stderr].concat();
    let text = String::from_utf8_lossy(&text);
    assert!(out.status.success() && text.contains("~/.config/git/client was missing") && text.contains("signing"), "{text}");
    assert_eq!(h.email(KUNDE), "client@x");
}

/// github.com is not a GitLab server, and the other way round.
#[test]
fn mixed_up_servers_are_named() {
    let h = Home::new(&[]);
    h.hanko(&["add", "~/work", "--email", "w@x", "--github", "https://www.github.com/ann"]).unwrap();
    assert!(h.hanko(&["status", "--offline"]).unwrap().contains("gh · github.com"));
    let e = h.hanko(&["edit", "work", "--gitlab", "github.com"]).unwrap_err();
    assert!(e.contains("github.com is GitHub, not GitLab") && e.contains("--github"), "{e}");
    assert!(h.hanko(&["add", "~/b", "--email", "b@x", "--github", "git.x"]).unwrap_err().contains("does not support GitHub Enterprise Server"));
    assert!(h.hanko(&["add", "~/b", "--email", "b@x", "--github", "gitlab.com"]).unwrap_err().contains("--gitlab"));
    assert!(!h.hanko(&["list"]).unwrap().contains("~/b/"));
    // Above the home folder: that would be everything.
    let above = h.path().parent().unwrap().to_string_lossy().into_owned();
    assert!(h.hanko(&["add", &above, "--short", "all", "--email", "b@x"]).unwrap_err().contains("whole home folder or disk"));
    // A file is no folder that is still to come.
    assert!(h.hanko(&["add", "~/.gitconfig", "--email", "b@x"]).unwrap_err().contains("~/.gitconfig is a file, not a folder"));
}

/// Written by an old editor: hanko leaves the file alone and says what to do.
#[test]
fn a_gitconfig_that_is_not_utf8_is_left_alone() {
    let h = Home::new(&[]);
    let old = b"[user]\n\tname = J\xf6rg\n\temail = j@x\n";
    std::fs::write(h.path().join(".gitconfig"), old).unwrap();
    for args in [&["status", "--offline"][..], &["add", "~/work", "--name", "N", "--email", "w@x"]] {
        assert!(h.hanko(args).unwrap_err().contains("save it as UTF-8"));
    }
    assert_eq!(std::fs::read(h.path().join(".gitconfig")).unwrap(), old);
    assert!(!h.path().join(".gitconfig-work").exists());
}

/// One call for every folder; it fails if one of them does.
#[test]
fn check_can_look_at_all_folders() {
    let h = Home::new(&[]);
    assert!(h.hanko(&["check", "--all"]).unwrap_err().contains("any folders yet"));
    h.hanko(&["add", "~/code/kunde", "--email", "kunde@x"]).unwrap();
    h.hanko(&["add", "~/oss", "--email", "oss@x"]).unwrap();
    let all = || {
        let out = h.run(env!("CARGO_BIN_EXE_hanko"), &["check", "--all", "--json"]);
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        (out.status.code(), v)
    };
    let (code, v) = all();
    assert_eq!((code, v["overall"].as_str(), v["folders"].as_array().unwrap().len()), (Some(0), Some("warn"), 2), "{v}");
    assert_eq!((v["folders"][0]["folder"].as_str(), v["folders"][0]["checks"][0]["id"].as_str()), (Some("kunde"), Some("email")));

    h.hanko(&["edit", "kunde", "--ssh-key", "~/.ssh/typo"]).unwrap();
    assert_eq!(all().0, Some(1));
    let e = h.hanko(&["check", "--all"]).unwrap_err();
    assert!(e.contains("failed in: kunde") && !e.contains("oss"), "{e}");
    assert!(h.hanko(&["check"]).unwrap_err().contains("hanko check --all"));
    assert_eq!(h.run(env!("CARGO_BIN_EXE_hanko"), &["check", "kunde", "--all"]).status.code(), Some(2));
}

/// Git goes by the real folder. Through a link, a rule only applies right after `cd` in a terminal.
#[test]
fn a_folder_behind_a_link_is_stored_as_the_real_one() {
    let h = Home::new(&[]);
    std::fs::create_dir_all(h.path().join("disk/new")).unwrap();
    std::os::unix::fs::symlink(h.path().join("code/kunde"), h.path().join("disk/link")).unwrap();
    let out = h.hanko(&["add", "~/disk/link", "--email", "kunde@x"]).unwrap();
    assert!(out.contains("Set up “link”: ~/code/kunde/") && out.contains("~/disk/link/ is a link to this folder"), "{out}");
    assert_eq!((h.email(KUNDE), h.email("disk/link/repo")), ("kunde@x".into(), "kunde@x".into()));
    assert!(h.hanko(&["add", "~/code/kunde", "--short", "b", "--email", "b@x"]).unwrap_err().contains("already manages this folder"));

    // Stored before, with the link: named, and the advice works.
    h.hanko(&["edit", "link", "--dir", "~/disk/new"]).unwrap();
    std::fs::remove_dir(h.path().join("disk/new")).unwrap();
    std::os::unix::fs::symlink(h.path().join("code/kunde"), h.path().join("disk/new")).unwrap();
    assert_eq!(h.email("disk/new/repo"), "global@x");
    let command = "hanko edit link --dir ~/code/kunde/";
    let text = h.hanko(&["status", "--offline"]).unwrap();
    assert!(text.contains("This is a link to ~/code/kunde/") && text.contains(command), "{text}");
    let (level, message) = h.check("link").1.remove("email").unwrap();
    assert!(level == "fail" && message.contains(command), "{message}");
    h.hanko(&["edit", "link", "--email", "new@x"]).unwrap();
    assert!(h.hanko(&["list"]).unwrap().contains("~/disk/new/"), "only a new folder is resolved");
    h.hanko(&["edit", "link", "--dir", "~/code/kunde/"]).unwrap();
    assert_eq!((h.email("disk/new/repo"), h.check("link").1["email"].0.as_str()), ("new@x".into(), "ok"));
}

/// Git compares an own rule through a link with the way of `cd`: it is a rule for the same folder.
#[test]
fn an_own_rule_through_a_link_is_never_replaced() {
    // `~/way` leads to `~/code`.
    let h = Home::new(&[("~/way/kunde/", "child")]);
    h.link("way", "code");
    assert_eq!(h.email_after_cd("way/kunde/repo"), "child@x");
    let e = h.hanko(&["add", "~/way", "--email", "new@x"]).unwrap_err();
    assert!(e.contains("hanko adopt ~/way/kunde/"), "{e}");
    assert_eq!(h.email_after_cd("way/kunde/repo"), "child@x");
    // The advice works, and afterwards all ways to the folders give the same.
    h.hanko(&["adopt", "~/way/kunde/"]).unwrap();
    let (level, message) = h.check("child").1.remove("email").unwrap();
    assert_eq!(level, "ok", "{message}");
    h.hanko(&["add", "~/way", "--email", "new@x"]).unwrap();
    assert_eq!((h.email_after_cd("way/kunde/repo"), h.email(KUNDE)), ("child@x".into(), "child@x".into()));
    assert_eq!((h.email_after_cd("way/other"), h.email(OTHER)), ("new@x".into(), "new@x".into()));

    // Below the block, the own rule would win right after `cd`.
    let h = Home::new(&[]);
    h.hanko(&["add", "~/elsewhere", "--email", "e@x"]).unwrap();
    h.link("way", "code");
    h.own_rule("~/way/", "mine");
    for dir in ["~/way", "~/code", "~/code/kunde"] {
        let e = h.hanko(&["add", dir, "--email", "new@x"]).unwrap_err();
        assert!(e.contains("hanko adopt ~/way/"), "{e}");
    }
    assert_eq!((h.email_after_cd("way/other"), h.email(OTHER)), ("mine@x".into(), "global@x".into()));
    // Taken over, it is the same folder: nothing is left to take over.
    h.hanko(&["adopt", "~/way"]).unwrap();
    assert_eq!((h.email_after_cd("way/other"), h.email(OTHER)), ("mine@x".into(), "mine@x".into()));

    // Above the block, hanko's rule wins. Taking over the own one would fail, so it is not offered.
    let h = Home::new(&[("~/way/", "mine")]);
    h.link("way", "code");
    h.hanko(&["add", "~/way", "--email", "new@x"]).unwrap();
    assert_eq!((h.email_after_cd("way/other"), h.email(OTHER)), ("new@x".into(), "new@x".into()));
    let text = h.hanko(&["status", "--offline"]).unwrap();
    assert!(!text.contains("hanko adopt"), "{text}");
    // An unrelated change is still possible, and activating again as well.
    h.hanko(&["edit", "way", "--email", "newer@x"]).unwrap();
    h.hanko(&["activate", "way"]).unwrap();
    assert_eq!(h.email_after_cd("way/other"), "newer@x");
    // An own rule through the link below the block is named.
    h.own_rule("~/way/", "last");
    assert!(h.hanko(&["status", "--offline"]).unwrap().contains("Your own rule for ~/way/ replaces this"));
}

/// Taking over one of them would silently replace the other.
#[test]
fn two_own_rules_for_a_folder_and_a_link_to_it_are_not_taken_over() {
    let h = Home::new(&[("~/code/", "real"), ("~/way/", "linked")]);
    h.link("way", "code");
    let e = h.hanko(&["adopt", "~/way"]).unwrap_err();
    assert!(e.contains("Several entries for the same folder"), "{e}");
    assert_eq!((h.email_after_cd("way/other"), h.email(OTHER)), ("linked@x".into(), "real@x".into()));

    // With the same file, nothing is lost: written like that, the identity applies everywhere.
    let h = Home::new(&[("~/code/", "both"), ("~/way/", "both")]);
    h.link("way", "code");
    h.hanko(&["adopt", "~/way"]).unwrap();
    assert_eq!((h.email_after_cd("way/other"), h.email(OTHER)), ("both@x".into(), "both@x".into()));
}

/// Folders that became links after they were set up. The command hanko suggests for one of them
/// must not give its identity to the other one, whichever comes first.
#[test]
fn nested_folders_behind_a_link_keep_their_identity_while_they_are_changed() {
    for order in [["code", "kunde"], ["kunde", "code"]] {
        let h = Home::new(&[]);
        h.hanko(&["add", "~/code", "--email", "outer@x"]).unwrap();
        h.hanko(&["add", "~/code/kunde", "--email", "inner@x"]).unwrap();
        std::fs::create_dir(h.path().join("external-disk")).unwrap();
        std::fs::rename(h.path().join("code"), h.path().join("external-disk/code")).unwrap();
        h.link("code", "external-disk/code");
        for name in order {
            let text = h.hanko(&["status", "--offline"]).unwrap();
            let command = text.split('`').find(|c| c.starts_with(&format!("hanko edit {name} --dir "))).unwrap_or_else(|| panic!("{text}"));
            h.hanko(&command.split(' ').skip(1).collect::<Vec<_>>()).unwrap();
            assert_eq!((h.email_after_cd(KUNDE), h.email_after_cd(OTHER)), ("inner@x".into(), "outer@x".into()), "{name}");
        }
        assert_eq!((h.email(KUNDE), h.email(OTHER)), ("inner@x".into(), "outer@x".into()));
    }

    // The outer one is stored through a link, and the real path of the inner one is shorter.
    let h = Home::new(&[]);
    std::fs::create_dir_all(h.path().join("Documents/customers")).unwrap();
    h.hanko(&["add", "~/Documents/customers", "--email", "outer@x"]).unwrap();
    std::fs::remove_dir(h.path().join("Documents/customers")).unwrap();
    h.link("Documents/customers", "code");
    h.hanko(&["add", "~/Documents/customers/kunde", "--email", "inner@x"]).unwrap();
    assert_eq!((h.email_after_cd("Documents/customers/kunde/repo"), h.email(KUNDE)), ("inner@x".into(), "inner@x".into()));
}

/// A rule for the folder that counts only through a link must not start to win everywhere.
#[test]
fn a_rule_through_a_link_never_silently_becomes_one_for_the_real_folder() {
    let own = "[includeIf \"gitdir:~/disk/code/kunde/\"]\n\tpath = ~/own.inc\n";
    let setup = |more: &str| {
        let h = Home::new(&[]);
        std::fs::write(h.path().join("own.inc"), "[user]\n\tname = K\n\temail = kunde@x\n").unwrap();
        std::fs::write(h.path().join("mine.inc"), "[user]\n\tname = M\n\temail = mine@x\n").unwrap();
        std::fs::write(h.path().join(".gitconfig"), format!("[user]\n\tname = G\n\temail = global@x\n{own}{more}")).unwrap();
        h
    };
    // Set up first, moved to another disk later: hanko itself suggests the command.
    let h = setup("");
    h.hanko(&["add", "~/code", "--email", "outer@x"]).unwrap();
    std::fs::create_dir(h.path().join("disk")).unwrap();
    std::fs::rename(h.path().join("code"), h.path().join("disk/code")).unwrap();
    h.link("code", "disk/code");
    let real = "disk/code/kunde/repo";
    assert_eq!(h.email(real), "kunde@x");
    let text = h.hanko(&["status", "--offline"]).unwrap();
    assert!(!text.contains("no effect right now"), "{text}");
    let e = h.hanko(&["edit", "code", "--dir", "~/disk/code"]).unwrap_err();
    assert!(e.contains("hanko adopt ~/disk/code/kunde/"), "{e}");
    assert_eq!(h.email(real), "kunde@x");
    h.hanko(&["adopt", "~/disk/code/kunde"]).unwrap();
    h.hanko(&["edit", "code", "--dir", "~/disk/code"]).unwrap();
    assert_eq!((h.email(real), h.email("disk/code/other")), ("kunde@x".into(), "outer@x".into()));

    // The same with `adopt` for the rule through the link.
    let h = setup("[includeIf \"gitdir:~/way/\"]\n\tpath = ~/mine.inc\n");
    std::fs::create_dir(h.path().join("disk")).unwrap();
    std::fs::rename(h.path().join("code"), h.path().join("disk/code")).unwrap();
    h.link("way", "disk/code");
    let e = h.hanko(&["adopt", "~/way"]).unwrap_err();
    assert!(e.contains("hanko adopt ~/disk/code/kunde/"), "{e}");
    assert_eq!(h.email(real), "kunde@x");
}

/// In the block, a rule comes before the user's own ones: one that won so far must not lose there.
#[test]
fn adopt_refuses_a_rule_that_would_lose_in_the_block() {
    for between in ["[includeIf \"hasconfig:remote.*.url:git@github.com:acme/**\"]\n\tpath = ~/acme\n", "[includeIf \"gitdir:kunde/\"]\n\tpath = ~/acme\n", "[user]\n\tsigningkey = other\n"] {
        let h = Home::new(&[]);
        h.repo("code/kunde/own/repo", "github.com");
        assert!(h.run("/usr/bin/git", &["-C", &h.s("code/kunde/own/repo"), "remote", "set-url", "origin", "git@github.com:acme/x.git"]).status.success());
        std::fs::write(h.s("own"), "[user]\n\tname = S\n\temail = sub@x\n\tsigningkey = mine\n").unwrap();
        std::fs::write(h.s("acme"), "[user]\n\temail = acme@x\n").unwrap();
        h.hanko(&["add", "~/work", "--name", "W", "--email", "work@x"]).unwrap();
        let config = h.path().join(".gitconfig");
        let text = std::fs::read_to_string(&config).unwrap() + between + "[includeIf \"gitdir:~/code/kunde/own/\"]\n\tpath = ~/own\n";
        std::fs::write(&config, &text).unwrap();
        let identity = || ["user.email", "user.signingkey"].map(|k| h.git_get("code/kunde/own/repo", k));
        assert_eq!(identity(), ["sub@x", "mine"]);
        let e = h.hanko(&["adopt", "~/code/kunde/own"]).unwrap_err();
        assert!(e.contains("cannot take over this rule yet") && e.contains("Nothing was changed."), "{e}");
        assert_eq!((identity(), std::fs::read_to_string(&config).unwrap()), (["sub@x".into(), "mine".into()], text));
    }
}

/// Some editors put an invisible mark at the start of a file. git skips it.
#[test]
fn the_default_identity_can_be_set_in_a_file_with_a_bom() {
    let h = Home::new(&[]);
    std::fs::write(h.s("own"), "[user]\n\temail = own@x\n").unwrap();
    for first in ["[user]\n\tname = Max\n", ""] {
        std::fs::write(h.path().join(".gitconfig"), format!("\u{feff}{first}[includeIf \"gitdir:~/code/kunde/\"]\n\tpath = ~/own\n")).unwrap();
        h.hanko(&["global", "set", "--name", "Max", "--email", "m@x"]).unwrap();
        assert_eq!((h.email(OTHER), h.email(KUNDE)), ("m@x".into(), "own@x".into()));
        assert!(std::fs::read_to_string(h.path().join(".gitconfig")).unwrap().starts_with('\u{feff}'));
    }
}

/// hanko's list is lost, but its block is still there, with a rule through a link.
#[test]
fn a_rule_of_hanko_through_a_link_is_replaced_by_the_real_folder() {
    let h = Home::new(&[]);
    std::fs::create_dir(h.path().join("way")).unwrap();
    h.hanko(&["add", "~/way", "--short", "zz", "--email", "old@x"]).unwrap();
    std::fs::remove_dir(h.path().join("way")).unwrap();
    h.link("way", "code");
    std::fs::remove_file(h.path().join("Library/Application Support/io.github.timosg.hanko/profiles.json")).unwrap();
    assert!(h.hanko(&["status", "--offline"]).unwrap().contains("hanko add"));
    h.hanko(&["add", "~/way", "--short", "a", "--email", "new@x"]).unwrap();
    assert_eq!((h.email_after_cd("way/other"), h.email(OTHER)), ("new@x".into(), "new@x".into()));
    let text = h.hanko(&["status", "--offline"]).unwrap();
    assert!(!text.contains("hanko add") && !std::fs::read_to_string(h.path().join(".gitconfig")).unwrap().contains("~/way/"), "{text}");
}

#[test]
fn a_link_to_nowhere_or_to_an_unusable_name_is_explained() {
    let h = Home::new(&[]);
    std::fs::create_dir_all(h.path().join("disk[1]")).unwrap();
    h.link("way", "disk[1]");
    let e = h.hanko(&["add", "~/way", "--email", "a@x"]).unwrap_err();
    assert!(e.contains("~/way/ is a link to ~/disk[1]/"), "{e}");

    // The folder is gone, but its parent is a link: only that it is missing helps.
    std::fs::create_dir_all(h.path().join("parent/a")).unwrap();
    h.hanko(&["add", "~/parent/a", "--email", "a@x"]).unwrap();
    std::fs::remove_dir_all(h.path().join("parent")).unwrap();
    h.link("parent", "code");
    let text = h.hanko(&["status", "--offline"]).unwrap();
    assert!(text.contains("Folder not found") && !text.contains("is a link"), "{text}");
    let message = h.check("a").1.remove("email").unwrap().1;
    assert!(message.contains("does not exist"), "{message}");
}

#[test]
fn json_errors_are_json() {
    let h = Home::new(&[]);
    for (args, code) in [(&["check", "nope", "--json"][..], 1), (&["rm", "nope", "--json"], 1), (&["login", "--json"], 2), (&["--json", "--nonsense"], 2)] {
        let out = h.run(env!("CARGO_BIN_EXE_hanko"), args);
        let err = String::from_utf8(out.stderr).unwrap();
        assert_eq!((out.status.code(), out.stdout.is_empty()), (Some(code), true), "{args:?}");
        let v: serde_json::Value = serde_json::from_str(err.lines().last().unwrap()).unwrap();
        assert!(v["error"]["message"].as_str().is_some_and(|m| !m.is_empty()), "{err}");
        assert!(v["error"].get("hint").is_some() && v["error"].get("details").is_some(), "{err}");
    }
}

/// An unversioned `profiles.json` (a bare list) is read and gets its version with the next change; a newer one is left alone.
#[test]
fn profiles_file_has_a_version() {
    let h = Home::new(&[]);
    h.hanko(&["add", "~/code/kunde", "--email", "kunde@x"]).unwrap();
    let file = h.path().join("Library/Application Support/io.github.timosg.hanko/profiles.json");
    let read = || -> serde_json::Value { serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap() };
    let v = read();
    assert_eq!(v["version"], 2);

    std::fs::write(&file, v["folders"].to_string()).unwrap();
    assert!(h.hanko(&["list"]).unwrap().contains("kunde"));
    h.hanko(&["edit", "kunde", "--email", "new@x"]).unwrap();
    assert_eq!((read()["version"].as_u64(), h.email(KUNDE)), (Some(2), "new@x".into()));

    let newer = serde_json::json!({ "version": 99, "folders": [] }).to_string();
    std::fs::write(&file, &newer).unwrap();
    assert!(h.hanko(&["edit", "kunde", "--email", "x@x"]).unwrap_err().contains("newer hanko"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), newer);
}

/// Only a complete key pair is used again. A lone `.pub` is no key, and nothing is set up.
#[test]
fn new_key_needs_the_private_key_too() {
    let h = Home::new(&[]);
    let key = h.path().join(".ssh/id_ed25519_work");
    let public = h.path().join(".ssh/id_ed25519_work.pub");
    let add = || h.hanko(&["add", "~/work", "--email", "w@x", "--new-key"]);
    std::fs::create_dir(h.path().join(".ssh")).unwrap();
    std::fs::write(&public, "ssh-ed25519 AAAA x\n").unwrap();
    let e = add().unwrap_err();
    assert!(e.contains("private key ~/.ssh/id_ed25519_work is missing") && e.contains("not set up"), "{e}");
    assert!(!key.exists() && !h.hanko(&["list"]).unwrap().contains("work"));

    std::fs::remove_file(&public).unwrap();
    assert!(add().unwrap().contains("New SSH key"));
    let before = std::fs::read(&key).unwrap();
    h.hanko(&["rm", "work", "--yes"]).unwrap();
    assert!(add().unwrap().contains("Existing SSH key"));
    assert_eq!(std::fs::read(&key).unwrap(), before);
}

/// Two folders fit, one goes: the companion follows the other right away.
#[test]
fn removing_a_folder_checks_the_companions_again() {
    let h = Home::new(&[]);
    h.companions(&[("firma", "firma.de")]);
    h.add("a", &["--gitlab", "firma.de"]);
    h.add("b", &["--gitlab", "firma.de"]);
    assert_eq!(h.mail("c/firma"), "global@x");
    h.hanko(&["rm", "b", "--yes"]).unwrap();
    assert_eq!(h.mail("c/firma"), "a@x");
}

/// macOS finds `Büro` in either spelling, git only in the one on the disk.
#[test]
fn umlauts_work_in_either_spelling() {
    let (decomposed, composed) = ("Bu\u{308}ro", "B\u{fc}ro");
    for on_disk in [decomposed, composed] {
        for typed in [decomposed, composed] {
            let h = Home::new(&[]);
            let repo = format!("{on_disk}/repo");
            assert!(h.run("/usr/bin/git", &["init", "-q", &h.s(&repo)]).status.success());
            h.hanko(&["add", &format!("~/{typed}"), "--email", "b@x"]).unwrap();
            assert_eq!(h.email(&repo), "b@x", "{on_disk:?} typed as {typed:?}");
            assert!(h.hanko(&["list"]).unwrap().contains("Buero"));
            h.hanko(&["rm", &format!("~/{typed}"), "--yes"]).unwrap();
            assert_eq!(h.email(&repo), "global@x");
        }
    }
}

/// A private key without its `.pub` file is used all the same, as in the window.
#[test]
fn new_key_uses_a_private_key_without_a_pub_file() {
    let h = Home::new(&[]);
    std::fs::create_dir(h.path().join(".ssh")).unwrap();
    std::fs::write(h.path().join(".ssh/id_ed25519_work"), "own").unwrap();
    let r: serde_json::Value = serde_json::from_str(&h.hanko(&["add", "~/work", "--email", "w@x", "--new-key", "--json"]).unwrap()).unwrap();
    assert_eq!((&r["keyReused"], &r["publicKey"], &r["folder"]["sshKeyPath"]), (&true.into(), &serde_json::Value::Null, &"~/.ssh/id_ed25519_work".into()));
    assert_eq!(std::fs::read_to_string(h.path().join(".ssh/id_ed25519_work")).unwrap(), "own");
    h.hanko(&["rm", "work", "--yes"]).unwrap();
    assert!(h.hanko(&["add", "~/work", "--email", "w@x", "--new-key"]).unwrap().contains("without a .pub file"));
}

/// Activating fails after the key was made: no folder is left, and the next try uses the key.
#[test]
fn a_failed_setup_keeps_only_the_new_key() {
    let h = Home::new(&[]);
    let add = || h.hanko(&["add", "~/work", "--email", "w@x", "--new-key"]);
    std::fs::write(h.path().join(".gitconfig-work"), "[user]\n").unwrap();
    let e = add().unwrap_err();
    assert!(e.contains("The folder was not set up.") && e.contains("id_ed25519_work stays"), "{e}");
    assert!(h.path().join(".ssh/id_ed25519_work").exists());
    assert_eq!(h.hanko(&["list", "--json"]).unwrap().trim(), "[]");
    std::fs::remove_file(h.path().join(".gitconfig-work")).unwrap();
    assert!(add().unwrap().contains("Existing SSH key"));
}

/// The folder is active even if the sign-in fails, so its companions follow. With `--json`,
/// stderr is only the error.
#[test]
fn companions_follow_a_folder_whose_sign_in_failed() {
    for json in [false, true] {
        let h = Home::new(&[]);
        h.companions(&[("firma", "firma.de")]);
        h.add("idle", &["--gitlab", "firma.de", "--no-activate"]);
        let args = ["add", "~/work", "--email", "w@x", "--login-from", "idle", "--json"];
        let e = h.hanko(&args[..if json { 7 } else { 6 }]).unwrap_err();
        assert!(e.contains("set up, but not signed in yet"), "{e}");
        assert_eq!(e.lines().count() == 1, json, "{e}");
        assert_eq!(h.mail("c/firma"), "w@x");
    }
}

#[test]
fn global_logout_says_if_there_was_no_sign_in() {
    let t = Tools::new(&["--gitlab", "git.x"]);
    let logout = |forge: &str, host: &str| t.0.hanko(&["global", "logout", forge, host]).unwrap();
    let json = || serde_json::from_str::<serde_json::Value>(&t.0.hanko(&["global", "logout", "github", "github.com", "--json"]).unwrap()).unwrap();
    for (forge, host) in [("gitlab", "git.x"), ("github", "github.com")] {
        assert!(logout(forge, host).contains(&format!("has no global sign-in to {host}")), "{forge}");
    }
    assert_eq!(json(), serde_json::json!({ "removed": null }));
    t.write("gh-global", "ghp_max");
    assert_eq!(json(), serde_json::json!({ "removed": "gh@github.com" }));
    t.write("gh-global", "ghp_max");
    t.write("glab-global/token", "glpat_max");
    for (forge, host) in [("gitlab", "git.x"), ("github", "github.com")] {
        assert!(logout(forge, host).contains("Removed the global"), "{forge}");
    }
    // One that could not be checked is still one.
    t.write("glab-global/token", "glpat_max");
    t.write("glab-global/down", "");
    assert!(logout("gitlab", "git.x").contains("Removed the global"));
}

/// A folder set up without a key gets one later, in one step.
#[test]
fn edit_makes_a_new_key() {
    let h = Home::new(&[]);
    h.hanko(&["add", "~/work", "--email", "w@x"]).unwrap();
    assert!(h.hanko(&["key", "work"]).unwrap_err().contains("hanko edit work --new-key"));
    // A mistake elsewhere leaves no key behind.
    for wrong in [&["--email", "bad"][..], &["--email", "w\u{200b}@x"], &["--github", "git.company.example"]] {
        h.hanko(&[&["edit", "work", "--new-key"], wrong].concat()).unwrap_err();
    }
    assert!(!h.path().join(".ssh/id_ed25519_work").exists());

    let out = h.hanko(&["edit", "work", "--new-key"]).unwrap();
    assert!(out.contains("New SSH key ~/.ssh/id_ed25519_work. Public key:\n  ssh-ed25519 "), "{out}");
    let identity = std::fs::read_to_string(h.path().join(".gitconfig-work")).unwrap();
    assert!(identity.contains("id_ed25519_work"), "{identity}");
    let before = std::fs::read(h.path().join(".ssh/id_ed25519_work")).unwrap();
    assert!(h.hanko(&["edit", "work", "--new-key"]).unwrap_err().contains("already has its own SSH key"));

    // Taken out and wanted again: the same key.
    h.hanko(&["edit", "work", "--no-ssh-key"]).unwrap();
    let r: serde_json::Value = serde_json::from_str(&h.hanko(&["edit", "work", "--new-key", "--json"]).unwrap()).unwrap();
    assert_eq!((&r["keyReused"], &r["sshKeyPath"]), (&true.into(), &"~/.ssh/id_ed25519_work".into()));
    assert_eq!(std::fs::read(h.path().join(".ssh/id_ed25519_work")).unwrap(), before);
}

/// `hanko | head` and leaving `less` early close the output.
#[test]
fn a_closed_output_is_no_crash() {
    let h = Home::new(&[]);
    h.add("a", &[]);
    let script = format!("({} list; echo \"code $?\" >&2) | true", env!("CARGO_BIN_EXE_hanko"));
    // `true` can still be there when hanko writes; then all is well too.
    for _ in 0..5 {
        let out = h.run("/bin/sh", &["-c", &script]);
        let err = String::from_utf8(out.stderr).unwrap();
        assert!(["code 0\n", "code 141\n"].contains(&err.as_str()), "{err}");
    }
}

/// For example after `git worktree remove`.
#[test]
fn a_folder_that_is_gone_is_named() {
    let h = Home::new(&[]);
    let gone = h.s("gone");
    for command in ["which", "check", "key"] {
        let script = format!("mkdir '{gone}' && cd '{gone}' && rmdir '{gone}' && {} {command}", env!("CARGO_BIN_EXE_hanko"));
        let err = String::from_utf8(h.run("/bin/sh", &["-c", &script]).stderr).unwrap();
        assert!(err.contains("The folder you are in no longer exists"), "{command}: {err}");
    }
}

/// Nothing in a repo may pass unseen: names, worktrees of other folders, and a `.git` that leads nowhere.
#[test]
fn check_names_what_used_to_pass_unseen() {
    let h = Home::new(&[]);
    let git = |args: &[&str]| assert!(h.run("/usr/bin/git", args).status.success(), "{args:?}");
    let at = |p: &str| h.path().join(p).to_string_lossy().into_owned();
    for repo in ["work/a", "work/b", "other/main"] {
        git(&["init", "-q", &at(repo)]);
    }
    h.hanko(&["add", "~/work", "--name", "Mara", "--email", "w@x"]).unwrap();
    h.hanko(&["add", "~/other", "--name", "Mara", "--email", "o@x"]).unwrap();
    let repos = || {
        let out = h.run(env!("CARGO_BIN_EXE_hanko"), &["check", "work", "--json"]);
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let v = if v["checks"].is_array() { v } else { v[0].clone() };
        let c = v["checks"].as_array().unwrap().iter().find(|c| c["id"] == "repos").unwrap().clone();
        (c["level"].as_str().unwrap().to_string(), c["message"].as_str().unwrap().to_string())
    };
    assert_eq!(repos().0, "ok");
    git(&["-C", &at("work/b"), "config", "author.name", "Eve"]);
    let (level, message) = repos();
    assert!(level == "warn" && message.contains("“Eve” as author.name, set in the repo itself"), "{message}");
    git(&["-C", &at("work/b"), "config", "--unset", "author.name"]);
    // The folder has no key, but the repo brings a command.
    git(&["-C", &at("work/b"), "config", "core.sshCommand", "/tmp/x"]);
    let (level, message) = repos();
    assert!(level == "warn" && message.contains("another SSH command, set in the repo itself"), "{message}");
    git(&["-C", &at("work/b"), "config", "--unset", "core.sshCommand"]);
    git(&["-C", &at("other/main"), "-c", "user.name=x", "-c", "user.email=x@x", "commit", "-q", "--allow-empty", "-m", "x"]);
    git(&["-C", &at("other/main"), "worktree", "add", "-q", &at("work/tree")]);
    std::fs::create_dir_all(h.path().join("work/lost")).unwrap();
    std::fs::write(h.path().join("work/lost/.git"), "gitdir: /nowhere\n").unwrap();
    let (level, message) = repos();
    assert!(level == "warn" && message.contains("another folder, whose identity Git uses there: ~/work/tree") && message.contains("leads nowhere: ~/work/lost"), "{message}");
}

/// The advice would trust all repos next to it.
#[test]
fn a_repo_called_star_gets_no_advice_to_trust_it() {
    let h = Home::new(&[]);
    // git asks this only for repos of other users, so a git that says so.
    std::fs::create_dir_all(h.path().join("work/*/.git")).unwrap();
    let repo = h.path().join("work/*").to_string_lossy().into_owned();
    assert!(h.run("/usr/bin/git", &["init", "-q", &repo]).status.success());
    h.hanko(&["add", "~/work", "--email", "w@x"]).unwrap();
    let out = h.run(env!("CARGO_BIN_EXE_hanko"), &["check", "work"]);
    assert!(!String::from_utf8(out.stdout).unwrap().contains("--add safe.directory"));
}

/// The whole identity is the folder's only if the repo changes nothing of it.
#[test]
fn which_says_what_the_repo_sets() {
    let h = Home::new(&[]);
    h.hanko(&["add", "~/code", "--name", "Mara", "--email", "c@x"]).unwrap();
    let repo = h.path().join(OTHER).to_string_lossy().into_owned();
    assert!(h.which(&repo).get("repoSets").is_none_or(|r| r.as_array().is_some_and(Vec::is_empty)));
    for (key, value) in [("user.name", "Eve"), ("core.sshCommand", "/tmp/x -i ~/.ssh/k")] {
        assert!(h.run("/usr/bin/git", &["-C", &repo, "config", key, value]).status.success());
    }
    let v = h.which(&repo);
    let sets = v["repoSets"].to_string();
    assert!(sets.contains("user.name") && sets.to_lowercase().contains("core.sshcommand"), "{v}");
    assert_eq!((v["sshKey"].is_null(), &v["otherSshCommand"]), (true, &serde_json::json!(true)), "{v}");
    let text = h.hanko(&["which", &repo]).unwrap();
    assert!(text.contains("SSH: another SSH command") && text.contains("But this repo sets"), "{text}");
    // A long name does not wrap into a line of its own.
    assert!(h.run("/usr/bin/git", &["-C", &repo, "config", "user.name", &format!("Eve{}from the hanko folder", " ".repeat(500))]).status.success());
    assert!(h.hanko(&["which", &repo]).unwrap().contains("Eve from the hanko folder"));
    // Marks for what cannot be seen keep their brackets, but the name cannot bring its own.
    assert!(h.run("/usr/bin/git", &["-C", &repo, "config", "user.name", "Ma\u{202e}ra <eve@x>"]).status.success());
    let text = h.hanko(&["which", &repo]).unwrap();
    assert!(text.contains("Ma<U+202E>ra eve@x <"), "{text}");
}

/// A repo and its worktrees share their settings, so they count once.
#[test]
fn worktrees_with_the_same_settings_count_once() {
    let h = Home::new(&[]);
    let git = |args: &[&str]| assert!(h.run("/usr/bin/git", args).status.success(), "{args:?}");
    git(&["init", "-q", "work/r"]);
    git(&["-C", "work/r", "-c", "user.name=T", "-c", "user.email=t@x", "commit", "-q", "--allow-empty", "-m", "x"]);
    for wt in ["wt1", "wt2"] {
        git(&["-C", "work/r", "worktree", "add", "-q", "--detach", &format!("../{wt}")]);
    }
    git(&["-C", "work/r", "config", "user.email", "own@x"]);
    let said = |args: &[&str]| {
        let out = h.run(env!("CARGO_BIN_EXE_hanko"), args);
        String::from_utf8([out.stdout, out.stderr].concat()).unwrap()
    };
    let added = said(&["add", "~/work", "--email", "w@x"]);
    let active = said(&["activate", "work"]);
    assert!(format!("{added}{active}").contains("One repo sets another email itself"), "{added}{active}");
    let check = said(&["check", "work"]);
    assert!(!check.contains("wt1") && !check.contains("wt2") && !check.contains("of 3 repos"), "{check}");
    // One with settings of its own is still named.
    git(&["-C", "work/r", "config", "extensions.worktreeConfig", "true"]);
    git(&["-C", "work/wt1", "config", "--worktree", "user.email", "wt@x"]);
    let check = said(&["check", "work"]);
    assert!(check.contains("wt1: wt@x") && !check.contains("wt2"), "{check}");
}

/// What the user wrote into an identity file is not lost, and a private file stays private.
#[test]
fn identity_files_keep_their_mode_and_get_a_backup() {
    use std::os::unix::fs::PermissionsExt;
    let h = Home::new(&[]);
    h.hanko(&["add", "~/work", "--email", "w@x"]).unwrap();
    let file = h.path().join(".gitconfig-work");
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, text + "[http]\n\tproxy = my-own-line\n").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    h.hanko(&["edit", "work", "--short", "job"]).unwrap();
    let files: Vec<_> = std::fs::read_dir(h.path()).unwrap().map(|e| e.unwrap()).filter(|e| e.file_name().to_string_lossy().starts_with(".gitconfig-")).collect();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].metadata().unwrap().permissions().mode() & 0o777, 0o600);
    if !std::fs::read_to_string(files[0].path()).unwrap().contains("my-own-line") {
        let text = std::fs::read_to_string(files[0].path()).unwrap();
        std::fs::write(files[0].path(), text + "[http]\n\tproxy = my-own-line\n").unwrap();
    }
    let said = h.hanko(&["uninstall", "--yes"]).unwrap();
    assert!(!files[0].path().exists());
    let kept = h.run("/usr/bin/grep", &["-rl", "my-own-line", &h.path().to_string_lossy()]);
    assert!(kept.status.success(), "{said}");
}

/// The warning that a repo keeps its own email also comes with `link`.
#[test]
fn linking_names_a_repo_that_keeps_its_email() {
    let h = Home::new(&[]);
    h.hanko(&["add", "~/work", "--email", "w@x"]).unwrap();
    let companion = h.path().join("c").to_string_lossy().into_owned();
    assert!(h.run("/usr/bin/git", &["init", "-q", &companion]).status.success());
    assert!(h.run("/usr/bin/git", &["-C", &companion, "config", "user.email", "own@x"]).status.success());
    let out = h.run(env!("CARGO_BIN_EXE_hanko"), &["link", "work", &companion]);
    let said = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
    assert!(said.contains("sets another email itself") && said.contains("own@x"), "{said}");
}

/// Characters that cannot be seen are named, and such a file is not taken over.
#[test]
fn an_email_with_unseen_characters_is_not_adopted() {
    let h = Home::new(NESTED);
    let file = h.path().join("child");
    let file = if file.exists() { file } else { std::fs::read_dir(h.path()).unwrap().map(|e| e.unwrap().path()).find(|p| p.is_file() && std::fs::read_to_string(p).is_ok_and(|t| t.contains("child@x"))).unwrap() };
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, text.replace("child@x", "chi\u{2800}ld@x")).unwrap();
    let e = h.hanko(&["adopt", "~/code/kunde"]).unwrap_err();
    assert!(e.contains("cannot be seen"), "{e}");
    let rules = h.hanko(&["rules", "--json"]).unwrap();
    assert!(rules.contains("chi<U+2800>ld@x") && !rules.contains('\u{2800}'), "{rules}");
}

/// Settings of glab in a folder are the user's own. hanko does not start glab for its sign-in, so none of them is in the way.
#[test]
fn settings_of_glab_stop_no_sign_in_or_out() {
    for (n, setting) in ["skip_tls_verify: true", "api_host: evil.x", "<<: *x", "? api_host\n        : evil.x"].iter().enumerate() {
        let t = Tools::new(&["--gitlab", "git.x"]);
        for folder in ["a", "b"] {
            t.login(&[folder, "--token-stdin"], "glpat_mara").unwrap();
        }
        let config = t.config("a", "glab");
        std::fs::write(config.join("config.yml"), format!("hosts:\n    git.x:\n        {setting}\n")).unwrap();
        t.login(&["a", "--token-stdin"], "glpat_eve").unwrap();
        assert!(t.hanko(&["check", "a"]).contains(" as eve"), "{setting}");
        let said = if n == 0 { t.hanko(&["logout", "a"]) } else { t.hanko(&["rm", "a", "--yes"]) };
        assert!(!config.exists() && !said.contains("Could not"), "{setting}: {said}");
        assert_eq!((t.stored("b").as_deref(), t.read("glab.log")), (Some("glpat_mara"), None));
    }
}

/// In a folder, `gh auth token` only answers for the folder's own server.
#[test]
fn gh_auth_token_stays_with_the_server_of_the_folder() {
    let t = Tools::new(&["--github"]);
    t.write("bin/gh", &format!("#!/bin/sh\nif [ \"$1 $2\" = \"auth token\" ]; then echo \"asked $GH_TOKEN\"; exit; fi\n{GH}"));
    t.login(&["a", "--token-stdin"], "ghp_max").unwrap();
    t.hanko(&["shell", "install"]);
    std::fs::create_dir_all(t.0.path().join("code/a")).unwrap();
    let ask = |args: &[&str], gh_host: &str| t.typed("code/a", &[&["gh", "auth", "token"], args].concat(), &[("GH_HOST", gh_host)]).1;
    for (args, gh_host) in [(&[][..], ""), (&["--hostname", "github.com"], ""), (&["-h", "GitHub.com"], "ghe.corp"), (&["-hgithub.com"], ""), (&[], "github.com")] {
        assert_eq!(ask(args, gh_host), "asked ghp_max", "{args:?} {gh_host}");
    }
    for (args, gh_host) in [
        (&["--hostname", "ghe.corp"][..], ""), (&["--hostname=ghe.corp"], ""), (&["-h", "ghe.corp"], ""), (&["-hghe.corp"], ""), (&["-h=ghe.corp"], ""), (&[], "ghe.corp"),
        (&["-h", "github.com", "-h", "ghe.corp"], ""), (&["--hostname", ""], "ghe.corp"), (&["--user", "eve"], ""),
    ] {
        assert_eq!(ask(args, gh_host), "", "{args:?} {gh_host}");
    }
}

/// Without any other repo, those that git cannot read are named as well.
#[test]
fn check_names_a_broken_repo_that_is_alone() {
    let h = Home::new(&[]);
    std::fs::create_dir_all(h.path().join("work/lost")).unwrap();
    std::fs::write(h.path().join("work/lost/.git"), "gitdir: /nowhere\n").unwrap();
    h.hanko(&["add", "~/work", "--email", "w@x"]).unwrap();
    let out = h.run(env!("CARGO_BIN_EXE_hanko"), &["check", "work"]);
    let said = String::from_utf8(out.stdout).unwrap();
    assert!(said.contains("~/work/lost") && said.contains("leads nowhere") && !said.contains("No Git repo found"), "{said}");
}

/// Which of two keys ssh uses is up to the server.
#[test]
fn which_names_no_key_if_there_are_two() {
    let h = Home::new(&[]);
    let repo = h.path().join(OTHER).to_string_lossy().into_owned();
    assert!(h.run("/usr/bin/git", &["-C", &repo, "config", "core.sshCommand", "ssh -i ~/.ssh/k -i ~/.ssh/evil -o IdentitiesOnly=yes"]).status.success());
    let v = h.which(&repo);
    assert_eq!((v["sshKey"].is_null(), &v["otherSshCommand"]), (true, &serde_json::json!(true)), "{v}");
}

/// Settings of the user in an identity file are not lost when the folder goes.
#[test]
fn removing_a_folder_backs_up_own_settings() {
    let h = Home::new(&[]);
    for (name, own) in [("w1", false), ("w2", true)] {
        h.hanko(&["add", &format!("~/{name}"), "--email", "w@x"]).unwrap();
        let file = h.path().join(format!(".gitconfig-{name}"));
        if own {
            std::fs::write(&file, std::fs::read_to_string(&file).unwrap() + "[http]\n\tproxy = mine\n").unwrap();
        }
        let said = h.hanko(&["rm", name, "--yes"]).unwrap();
        assert!(!file.exists());
        let backup = said.split("Backup: ~/").nth(1).map(|b| std::fs::read_to_string(h.path().join(b.lines().next().unwrap())).unwrap());
        assert_eq!(backup.is_some_and(|b| b.contains("proxy = mine")), own, "{said}");
    }
}
