//! Reading the user's native git configuration: the global identity and
//! every `include` / `includeIf` rule in `~/.gitconfig` (inside and outside
//! the app's block), together with the identity each rule points to.
//!
//! For writes outside the managed block see `gitconfig.rs`.

use crate::gitconfig::{is_begin, is_end, EVERY_REPO};
use crate::profiles::{self, Profile};
use crate::paths::{self, Place};
use crate::proc;
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// One `[include]` / `[includeIf "<condition>"]` section as written in the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawRule {
    /// Empty for a plain `[include]`.
    pub condition: String,
    pub paths: Vec<String>,
    /// Inside the app's marker block.
    pub managed: bool,
    /// 1-based line of the section header.
    pub line: usize,
}

pub(crate) fn unquote(value: &str) -> String {
    let mut out = String::new();
    let mut in_quotes = false;
    let mut chars = value.trim().chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => in_quotes = !in_quotes,
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(o) => out.push(o),
                None => {}
            },
            '#' | ';' if !in_quotes => break,
            _ => out.push(c),
        }
    }
    out.trim_end().to_string()
}

/// Where the `]` of a section header is. Not one in quotes, nor in a comment behind the header.
pub(crate) fn header_end(line: &str) -> Option<usize> {
    let (mut quoted, mut escaped) = (false, false);
    line.char_indices().find_map(|(i, c)| {
        let plain = !std::mem::replace(&mut escaped, false);
        match c {
            '\\' if plain => escaped = true,
            '"' if plain => quoted = !quoted,
            ']' if !quoted => return Some(i),
            _ => {}
        }
        None
    })
}

/// `[includeIf "gitdir:~/x/"]` -> Some(("includeif", Some("gitdir:~/x/"))).
pub(crate) fn parse_header(line: &str) -> Option<(String, Option<String>)> {
    let line = line.trim();
    let inner = line[..header_end(line)?].strip_prefix('[')?;
    match inner.find('"') {
        None => Some((inner.trim().to_ascii_lowercase(), None)),
        Some(q) => {
            let name = inner[..q].trim().to_ascii_lowercase();
            let rest = inner[q + 1..].strip_suffix('"')?;
            Some((name, Some(rest.replace("\\\"", "\"").replace("\\\\", "\\"))))
        }
    }
}

/// Minimal parser for the parts of a git config file this app cares about.
pub fn parse_rules(content: &str) -> Vec<RawRule> {
    let mut rules: Vec<RawRule> = vec![];
    let mut in_block = false;
    let mut current: Option<usize> = None;
    for (idx, raw) in content.lines().enumerate() {
        let line = raw.trim();
        if is_begin(line) {
            in_block = true;
            continue;
        }
        if is_end(line) {
            in_block = false;
            current = None;
            continue;
        }
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            current = match parse_header(line) {
                // hanko's own file for https is not a rule.
                Some((_, Some(sub))) if in_block && sub == EVERY_REPO => None,
                Some((name, sub)) if name == "include" && sub.is_none() || name == "includeif" && sub.is_some() => {
                    rules.push(RawRule { condition: sub.unwrap_or_default(), paths: vec![], managed: in_block, line: idx + 1 });
                    Some(rules.len() - 1)
                }
                _ => None,
            };
            continue;
        }
        if let (Some(i), Some((key, value))) = (current, line.split_once('='))
            && key.trim().eq_ignore_ascii_case("path") {
                rules[i].paths.push(unquote(value));
            }
    }
    rules
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    #[serde(serialize_with = "as_shown")]
    pub name: Option<String>,
    #[serde(serialize_with = "as_shown")]
    pub email: Option<String>,
    /// `-i <key>` from `core.sshCommand`.
    #[serde(serialize_with = "as_shown")]
    pub ssh_key: Option<String>,
    #[serde(serialize_with = "as_shown")]
    pub ssh_command: Option<String>,
    #[serde(serialize_with = "as_shown")]
    pub signing_key: Option<String>,
}

/// The file can come from a repo. The window and `--json` get what people can see, hanko itself the real value.
fn as_shown<S: serde::Serializer>(value: &Option<String>, s: S) -> Result<S::Ok, S::Error> {
    value.as_deref().map(proc::one_line).serialize(s)
}

/// What a `core.sshCommand` gives ssh besides the key, such as `-o ProxyJump=…`. `None` if it is
/// another program, or needs a shell to be read.
pub fn ssh_options(cmd: &str, home: &Path) -> Option<Vec<String>> {
    let mut words = cmd.split_whitespace();
    let ssh = words.next().is_some_and(|w| w == "ssh" || w == "/usr/bin/ssh");
    if !ssh || cmd.contains(|c: char| "\"'\\$`;&|<>(){}*?!#".contains(c) || is_no_separator(c)) {
        return None;
    }
    let mut out = vec![];
    while let Some(w) = words.next() {
        match w {
            "-i" => drop(words.next()),
            w if w.starts_with("-i") => {}
            // As the shell does for git.
            w if w.starts_with("~/") => out.push(paths::expand_tilde_with(w, home).ok()?.to_string_lossy().into_owned()),
            w => out.push(w.to_string()),
        }
    }
    Some(out)
}

/// Between words, the shell knows only spaces and tabs. Rust would also take other blanks for that, and hanko a harmless
/// key for the one that git uses.
fn is_no_separator(c: char) -> bool {
    c != '\t' && (c.is_control() || c.is_whitespace() && c != ' ')
}

/// Nothing in it means something to the shell, which could start another program. Only the home folder may be a variable.
fn is_plain_path(key: &str) -> bool {
    let rest = ["$HOME/", "${HOME}/"].iter().find_map(|v| key.strip_prefix(v)).unwrap_or(key);
    !rest.contains(|c: char| "\\$`;&|<>(){}[]*?!#".contains(c))
}

/// The key that `-i` names. `None` also if hanko cannot say for sure which one the shell makes of it.
pub fn ssh_key_from_command(cmd: &str) -> Option<String> {
    if cmd.contains(is_no_separator) {
        return None;
    }
    let mut words = cmd.split_ascii_whitespace();
    while let Some(w) = words.next() {
        // ssh would try the keys of both.
        if w.starts_with("-i") && words.clone().skip(usize::from(w == "-i")).any(|w| w.starts_with("-i")) {
            return None;
        }
        let key = match w.strip_prefix("-i") {
            Some("") => words.next()?,
            Some(rest) if !rest.starts_with('-') => rest,
            _ => continue,
        };
        let Some(quote) = key.chars().next().filter(|c| matches!(c, '"' | '\'')) else {
            return (!key.contains(['"', '\'']) && is_plain_path(key)).then(|| key.to_string());
        };
        // A blank in the quotes ends the word here, but not for the shell. And in quotes, `~` is no home folder.
        let inner = key[1..].strip_suffix(quote).filter(|k| !k.contains(['"', '\'']) && !k.starts_with('~'))?;
        return ((quote == '"' || !inner.contains('$')) && is_plain_path(inner)).then(|| inner.to_string());
    }
    None
}

/// [`ssh_key_from_command`] if the command is ssh and nothing else. `options`: others, such as `-o ProxyJump=…`, are fine.
pub fn plain_ssh_key(cmd: &str, home: &Path, options: bool) -> Option<String> {
    let key = ssh_key_from_command(cmd)?;
    // `$HOME/…` and quotes around the key do no harm.
    let rest = cmd.replacen(&format!("\"{key}\""), "KEY", 1).replacen(&format!("'{key}'"), "KEY", 1).replacen(&key, "KEY", 1);
    let others = ssh_options(&rest, home)?.join(" ").replace("-o IdentitiesOnly=yes", "");
    (options || others.trim().is_empty()).then_some(key)
}

/// All keys of one config file (without following its includes), via
/// `git config --file <f> --list -z`. Keys are lower-cased by git.
pub fn read_file_values(file: &Path) -> Result<HashMap<String, String>, String> {
    let git = paths::resolve_bin("git")?;
    let f = file.to_string_lossy();
    let out = proc::run(&git, &["config", "--file", &f, "--list", "-z"], None, proc::GIT_TIMEOUT)?;
    if !out.success() {
        return Err(format!("Could not read {}: {}", file.display(), out.combined()));
    }
    let mut map = HashMap::new();
    for entry in out.stdout.split('\0').filter(|e| !e.is_empty()) {
        let (k, v) = entry.split_once('\n').unwrap_or((entry, ""));
        map.insert(k.to_string(), v.to_string());
    }
    Ok(map)
}

/// The keys a file sets, also through its own `[include]`s. Of rules in it only their `includeif.….path`.
pub fn read_file_keys(file: &Path) -> Result<Vec<String>, String> {
    let git = paths::resolve_bin("git")?;
    let out = proc::run(&git, &["config", "--file", &file.to_string_lossy(), "--includes", "--name-only", "--list", "-z"], None, proc::GIT_TIMEOUT)?;
    if !out.success() {
        return Err(format!("Could not read {}: {}", file.display(), out.combined()));
    }
    Ok(out.stdout.split_terminator('\0').map(str::to_string).collect())
}

pub fn identity_of(values: &HashMap<String, String>) -> Identity {
    let get = |k: &str| values.get(k).cloned().filter(|v| !v.is_empty());
    let ssh_command = get("core.sshcommand");
    Identity {
        name: get("user.name"),
        email: get("user.email"),
        ssh_key: ssh_command.as_deref().and_then(ssh_key_from_command),
        ssh_command,
        signing_key: get("user.signingkey"),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    /// The condition as written (`gitdir:…`, `hasconfig:…`, …); empty for `[include]`.
    pub condition: String,
    /// `gitdir`, `gitdir/i`, `onbranch`, `hasconfig`, `include` or `other`.
    pub kind: String,
    /// For `gitdir` rules: the directory, contracted to `~/…`.
    pub directory: Option<String>,
    pub path: String,
    /// The included file, resolved and contracted to `~/…`.
    pub file: String,
    pub exists: bool,
    pub managed: bool,
    pub line: usize,
    /// App profile this rule belongs to (managed) or collides with (native).
    pub profile_id: Option<String>,
    pub identity: Option<Identity>,
    pub adoptable: bool,
    /// In hanko's block, and the folder is there, but hanko does not know it, for example because
    /// `~/.gitconfig` came with the dotfiles of another Mac. Set by [`crate::Hanko::overview`].
    pub unknown: bool,
    /// The short name for setting up a folder that is only in hanko's block. Also if the folder is not there.
    pub short_name: Option<String>,
    /// Folder of a later rule that replaces this one's e-mail (git: the last match wins).
    pub overridden_by: Option<String>,
    /// Why it cannot be adopted, conflicts, …
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitOverview {
    pub gitconfig: String,
    pub global: Identity,
    pub rules: Vec<Rule>,
}

pub fn kind_of(condition: &str) -> &'static str {
    if condition.is_empty() {
        "include"
    } else if condition.starts_with("gitdir:") {
        "gitdir"
    } else if condition.starts_with("gitdir/i:") {
        "gitdir/i"
    } else if condition.starts_with("onbranch:") {
        "onbranch"
    } else if condition.starts_with("hasconfig:") {
        "hasconfig"
    } else {
        "other"
    }
}

/// Resolves an include path the way git does: `~/` against HOME, relative
/// paths against the directory of the including file (`~`).
pub fn resolve_include(path: &str, home: &Path) -> PathBuf {
    if path.starts_with('~') {
        paths::expand_tilde_with(path, home).unwrap_or_else(|_| PathBuf::from(path))
    } else if path.starts_with('/') {
        PathBuf::from(path)
    } else {
        home.join(path)
    }
}

/// The folder of a `gitdir:` / `gitdir/i:` rule without wildcards, as `~/…` where possible.
/// Unlike [`plain_gitdir`] also for folders hanko cannot manage (spaces, …).
pub fn rule_dir(condition: &str, home: &Path) -> Option<String> {
    let dir = condition.strip_prefix("gitdir:").or_else(|| condition.strip_prefix("gitdir/i:"))?;
    (dir.ends_with('/') && !dir.contains(['*', '?', '['])).then(|| paths::contract_tilde_with(dir, home))
}

/// The file sets something hanko manages: name, e-mail or SSH command.
pub fn sets_identity(file: &Path) -> bool {
    file.is_file() && read_file_values(file).is_ok_and(|v| {
        let i = identity_of(&v);
        i.name.is_some() || i.email.is_some() || i.ssh_command.is_some()
    })
}

/// The directory of a `gitdir:` rule if it is a plain folder the app can
/// manage (no globs, trailing `/`), contracted to `~/…`.
fn plain_gitdir(condition: &str, home: &Path) -> Option<String> {
    let pattern = condition.strip_prefix("gitdir:")?;
    if pattern.contains(['*', '?', '[']) || !pattern.ends_with('/') {
        return None;
    }
    let dir = paths::contract_tilde_with(pattern, home);
    profiles::is_safe_dir(&dir).then_some(dir).filter(|d| d != "~/" && d != "/")
}

/// No key, or a plain absolute / `~/` key path hanko can store and write back as it is.
fn ssh_key_supported(i: &Identity, home: &Path) -> bool {
    let command = i.ssh_command.as_deref().unwrap_or_default();
    // There may be a key that hanko cannot read.
    let Some(key) = &i.ssh_key else { return !command.split_whitespace().any(|w| w.starts_with("-i")) };
    let quoted = command.contains(['"', '\'', '\\']);
    let k = paths::tidy_with(key, home);
    !quoted && profiles::is_safe_path(&k) && !k.ends_with('/')
}

pub fn build_overview(content: &str, home: &Path, profiles: &[Profile]) -> GitOverview {
    let raw = parse_rules(content);
    // Each file is a call of git, so all at once and each only once.
    let mut files: Vec<PathBuf> = raw.iter().flat_map(|r| &r.paths).map(|p| resolve_include(p, home)).collect();
    files.sort();
    files.dedup();
    let read = proc::for_each(&files, |f| f.is_file().then(|| read_file_values(f).ok()).flatten().map(|v| identity_of(&v)));
    let identities: HashMap<PathBuf, Option<Identity>> = files.into_iter().zip(read).collect();
    let folders: Vec<(&Profile, &String, Place)> = profiles.iter().flat_map(|p| p.directories().map(move |d| (p, d, Place::of(d, home)))).collect();
    let places: Vec<Option<Place>> = raw.iter().map(|r| r.condition.strip_prefix("gitdir:").map(|d| Place::of(d, home))).collect();
    let mut rules = vec![];
    for (r, place) in raw.iter().zip(&places) {
        let kind = kind_of(&r.condition);
        let directory = if kind == "gitdir" {
            r.condition
                .strip_prefix("gitdir:")
                .map(|d| paths::contract_tilde_with(d, home))
        } else {
            None
        };
        // Also another rule for the folder in another spelling, unless it means the same identity.
        let same = |o: &RawRule, at: &Option<Place>| o.condition == r.condition || o.paths != r.paths && place.as_ref().zip(at.as_ref()).is_some_and(|(a, b)| a.is_same(b));
        let duplicates = raw.iter().zip(&places).filter(|(o, at)| !o.managed && same(o, at)).count();
        for path in &r.paths {
            let resolved = resolve_include(path, home);
            let file = paths::contract_tilde_with(&resolved.to_string_lossy(), home);
            let exists = resolved.is_file();
            let identity = identities.get(&resolved).cloned().flatten();
            let mut notes = vec![];
            let profile_id = if r.managed {
                profiles
                    .iter()
                    .find(|p| p.directories().any(|d| Some(d) == directory.as_ref()) && p.include_path() == *path)
                    .map(|p| p.id.clone())
            } else {
                place.as_ref().and_then(|d| folders.iter().find(|(_, _, x)| x.is_same(d))).map(|(p, _, _)| p.id.clone())
            };
            if !r.managed
                && let Some(d) = place {
                    for (p, dir, x) in folders.iter().filter(|(_, _, x)| x.is_within(d) || d.is_within(x)) {
                        let block_wins = raw.iter().any(|o| o.managed && o.line > r.line);
                        notes.push(if x.is_same(d) && block_wins {
                            format!("Same folder as “{}”. The hanko block comes later in the file and wins.", p.name)
                        } else {
                            format!("Overlaps with “{}” ({dir})", p.name)
                        });
                    }
                }
            let plain = plain_gitdir(&r.condition, home);
            // The key must survive `profiles::normalize`, or adopting would fail (or rewrite it).
            let key_ok = identity.as_ref().is_none_or(|i| ssh_key_supported(i, home));
            let readable = identity.as_ref().is_none_or(|i| [&i.name, &i.email].into_iter().flatten().all(|v| proc::one_line(v) == *v));
            let adoptable = !r.managed
                && readable
                && plain.is_some()
                && exists
                && r.paths.len() == 1
                && duplicates == 1
                && profile_id.is_none()
                && profiles::is_safe_dir(&file)
                && key_ok
                && identity.as_ref().is_some_and(|i| i.email.is_some());
            if !r.managed && !adoptable {
                if kind != "gitdir" {
                    notes.push("Shown only: hanko manages just gitdir rules".into());
                } else if plain.is_none() {
                    notes.push("Shown only: the pattern has wildcards or special characters, or no / at the end".into());
                } else if !exists {
                    notes.push("The included file does not exist".into());
                } else if r.paths.len() > 1 || duplicates > 1 {
                    notes.push("Several entries for the same folder. Please merge them by hand.".into());
                } else if identity.as_ref().is_some_and(|i| i.email.is_none()) {
                    notes.push("The file does not set user.email".into());
                } else if !readable {
                    notes.push("The name or email has characters that cannot be seen. Please correct them in the file.".into());
                } else if !profiles::is_safe_dir(&file) {
                    notes.push("File paths with special characters are not supported".into());
                } else if !key_ok {
                    notes.push("The SSH key in core.sshCommand must be an absolute path or ~/…, without quotes, variables, spaces or special characters".into());
                }
            }
            rules.push(Rule {
                condition: r.condition.clone(),
                kind: kind.to_string(),
                directory: directory.clone(),
                path: path.clone(),
                file,
                exists,
                managed: r.managed,
                line: r.line,
                profile_id,
                identity,
                adoptable,
                unknown: false,
                short_name: None,
                overridden_by: None,
                notes,
            });
        }
    }
    // Editing a file shared by several rules affects all of them.
    // Linked folders share theirs on purpose.
    let files: Vec<(String, usize, Option<String>)> = rules.iter().map(|r| (r.file.clone(), r.line, r.profile_id.clone().filter(|_| r.managed))).collect();
    for r in &mut rules {
        let others = files.iter().filter(|(f, l, p)| *f == r.file && *l != r.line && !(r.managed && p.is_some() && *p == r.profile_id)).count();
        if others > 0 && r.kind == "gitdir" {
            r.notes.push(format!("{} is also included by {others} other rule(s)", r.file));
        }
    }
    let emails: Vec<Option<(String, Place, usize)>> = rules
        .iter()
        .map(|r| {
            r.identity.as_ref()?.email.as_ref()?;
            let dir = rule_dir(&r.condition, home)?;
            let place = Place::of(&dir, home);
            Some((dir, place, r.line))
        })
        .collect();
    for (r, own) in rules.iter_mut().zip(&emails) {
        let Some((_, place, line)) = own else { continue };
        let Some((by, outer, _)) = emails.iter().flatten().rfind(|(_, outer, l)| l > line && place.is_within(outer) && (place.is_same(outer) || outer.is_direct() || !place.is_direct())) else { continue };
        r.overridden_by = Some(by.clone());
        if !place.is_same(outer) {
            r.notes.push(format!("Has no effect right now: the rule for {by} comes later in ~/.gitconfig, so Git uses its identity"));
        }
    }
    GitOverview { gitconfig: "~/.gitconfig".into(), global: Identity::default(), rules }
}

fn file_stem_name(file: &str) -> String {
    let base = file.rsplit('/').next().unwrap_or(file);
    let base = base.strip_prefix(".gitconfig-").or_else(|| base.strip_prefix(".gitconfig_")).unwrap_or(base);
    let base = [".gitconfig", ".config", ".conf", ".inc", ".ini", ".cfg"].iter().find_map(|end| base.strip_suffix(end).filter(|b| !b.is_empty())).unwrap_or(base);
    let cleaned: String = base
        .trim_start_matches('.')
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '-' })
        .collect();
    let cleaned = cleaned.trim_matches(['-', '.', '_']).to_string();
    if cleaned.is_empty() { "folder".into() } else { cleaned }
}

/// What an adopted folder is called: after its file, or after the folder if the file's name says
/// nothing, such as `~/code/work/.gitconfig`.
pub(crate) fn name_for(rule: &Rule) -> String {
    let name = file_stem_name(&rule.file);
    let leaf = rule.directory.as_deref().map(paths::leaf);
    match leaf.and_then(profiles::short_name) {
        Some(folder) if ["gitconfig", "config", "git", "identity", "user", "folder"].contains(&name.as_str()) => folder,
        _ => name,
    }
}

/// A profile prefilled from an adoptable native rule.
pub fn profile_from_rule(rule: &Rule, global: &Identity, existing: &[Profile]) -> Result<Profile, String> {
    if !rule.adoptable {
        return Err(format!("The rule {:?} cannot be adopted", rule.condition));
    }
    let identity = rule.identity.clone().unwrap_or_default();
    let base = name_for(rule);
    let mut name = base.clone();
    let mut n = 2;
    while existing.iter().any(|p| p.name.eq_ignore_ascii_case(&name)) {
        name = format!("{base}-{n}");
        n += 1;
    }
    let email = identity.email.ok_or("The file does not set user.email")?;
    let forge = email.ends_with("users.noreply.github.com").then_some(crate::forge::Forge::Github);
    Ok(Profile {
        id: String::new(),
        name,
        directory: rule.directory.clone().ok_or("The rule has no folder")?,
        git_user_name: identity
            .name
            .or_else(|| global.name.clone())
            .ok_or_else(|| {
                // A shell does not expand `~` in quotes.
                let (home, rest) = rule.file.strip_prefix("~/").map_or(("", rule.file.as_str()), |rest| ("~/", rest));
                format!("No name is set for {}, neither in {} nor in ~/.gitconfig\nTo set it: git config --file {home}{} user.name \"First Last\"", rule.condition, rule.file, paths::shell_arg(rest))
            })?,
        git_user_email: email,
        ssh_key_path: identity.ssh_key,
        forge,
        forge_host: forge.and_then(|f| f.default_host()).map(str::to_string),
        config_file: Some(rule.file.clone()),
        linked: vec![],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"[user]
	name = Global
	email = global@example.org
[includeIf "hasconfig:remote.*.url:git@github.com:*/**"]
	path = /home/me/.config/git/github

[includeIf "gitdir:/home/me/code/u/"]
	path = /home/me/.config/git/u ; comment
[IncludeIf "gitdir:~/code/glob/**"]
	path = "~/.config/git/glob"
[include]
	path = extra.inc
# >>> git-identity-manager >>>
[includeIf "gitdir:~/code/m/"]
    path = ~/.gitconfig-m
# <<< git-identity-manager <<<
"#;

    #[test]
    fn ssh_options_are_what_git_gives_ssh() {
        let of = |cmd: &str| ssh_options(cmd, Path::new("/h")).map(|o| o.join(" "));
        assert_eq!(of("ssh -i ~/.ssh/k -o IdentitiesOnly=yes").as_deref(), Some("-o IdentitiesOnly=yes"));
        assert_eq!(of("ssh -o ProxyJump=me@jump -F ~/.ssh/work -i~/.ssh/k").as_deref(), Some("-o ProxyJump=me@jump -F /h/.ssh/work"));
        // Another program, or something only a shell can read.
        for cmd in ["", "plink -i k", "ssh -i k -o 'ProxyCommand=nc %h %p'", "ssh $OPTS", "ssh -i k; rm x", "ssh `x`"] {
            assert_eq!(of(cmd), None, "{cmd}");
        }
    }

    #[test]
    fn parses_rules() {
        let r = parse_rules(SAMPLE);
        assert_eq!(r.len(), 5);
        assert_eq!(r[0].condition, "hasconfig:remote.*.url:git@github.com:*/**");
        assert_eq!(r[1].paths, vec!["/home/me/.config/git/u"]);
        assert_eq!(r[1].line, 7);
        assert_eq!(r[2].paths, vec!["~/.config/git/glob"]);
        assert_eq!(r[3].condition, "");
        assert!(!r[3].managed);
        assert!(r[4].managed);
        assert_eq!(r[4].paths, vec!["~/.gitconfig-m"]);
    }

    #[test]
    fn ssh_key_parsing() {
        assert_eq!(ssh_key_from_command("ssh -i ~/.ssh/id_x -o IdentitiesOnly=yes").as_deref(), Some("~/.ssh/id_x"));
        assert_eq!(ssh_key_from_command("ssh -i\"/k\"").as_deref(), Some("/k"));
        assert_eq!(ssh_key_from_command("ssh -o IdentitiesOnly=yes"), None);
    }

    #[test]
    fn overview_and_adoption() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        std::fs::create_dir_all(home.join(".config/git")).unwrap();
        std::fs::write(
            home.join(".config/git/u"),
            "[user]\n\temail = u@example.org\n[core]\n\tsshCommand = ssh -i ~/.ssh/id_u -o IdentitiesOnly=yes\n",
        )
        .unwrap();
        let content = format!(
            "[includeIf \"gitdir:{h}/code/u/\"]\n\tpath = {h}/.config/git/u\n[includeIf \"onbranch:main\"]\n\tpath = x\n",
            h = home.display()
        );
        let o = build_overview(&content, home, &[]);
        assert_eq!(o.rules.len(), 2);
        let u = &o.rules[0];
        assert_eq!(u.directory.as_deref(), Some("~/code/u/"));
        assert_eq!(u.file, "~/.config/git/u");
        assert!(u.adoptable, "{:?}", u.notes);
        assert!(!o.rules[1].adoptable);

        let global = Identity { name: Some("Global".into()), ..Default::default() };
        let p = profile_from_rule(u, &global, &[]).unwrap();
        assert_eq!(p.name, "u");
        assert_eq!(p.git_user_name, "Global");
        assert_eq!(p.ssh_key_path.as_deref(), Some("~/.ssh/id_u"));
        assert_eq!(p.config_file.as_deref(), Some("~/.config/git/u"));

        // Once a profile owns the folder, the native rule is a conflict, not adoptable.
        let o = build_overview(&content, home, &[Profile { id: "1".into(), ..p }]);
        assert!(!o.rules[0].adoptable);
        assert_eq!(o.rules[0].profile_id.as_deref(), Some("1"));
        assert!(!o.rules[0].notes.is_empty());
    }

    #[test]
    fn unsupported_ssh_keys_are_not_adoptable() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let mut content = String::new();
        for (n, cmd) in ["ssh -i $HOME/.ssh/k", "ssh -i \\\"/x/my key\\\"", "ssh -i id_rel", "ssh -i /x/.ssh/k -o ProxyJump=b"].iter().enumerate() {
            std::fs::write(home.join(format!("f{n}")), format!("[user]\n\temail = a@b.c\n[core]\n\tsshCommand = {cmd}\n")).unwrap();
            content += &format!("[includeIf \"gitdir:~/c{n}/\"]\n\tpath = ~/f{n}\n");
        }
        let o = build_overview(&content, home, &[]);
        let adoptable: Vec<bool> = o.rules.iter().map(|r| r.adoptable).collect();
        assert_eq!(adoptable, [false, false, false, true], "{:?}", o.rules.iter().map(|r| &r.notes).collect::<Vec<_>>());
    }

    #[test]
    fn names_a_key_only_if_the_shell_reads_the_same() {
        let home = Path::new("/h");
        // A blank that only Rust takes for one, a blank in quotes, `~` in quotes, two quotes in one word.
        for cmd in ["ssh\u{a0}-i /k", "ssh -i\u{2003}/k", "ssh -i \"/my key\"", "ssh -i '~/k'", "ssh -i /k'x'", "ssh -i '$HOME/k'", "ssh -i /k -i /evil", "ssh -i/k -o IdentitiesOnly=yes -i/evil"] {
            assert_eq!(ssh_key_from_command(cmd), None, "{cmd}");
        }
        // The shell would start something else, or make another path of it.
        for key in ["~/.ssh/k;/tmp/evil", "/k&/tmp/x", "/k|x", "/k$(/tmp/evil)", "/k`x`", "\"/k$(x)\"", "$OTHER/k", "/k$HOME/", "/k>x", "/k*"] {
            assert_eq!(ssh_key_from_command(&format!("ssh -i {key}")), None, "{key}");
            assert_eq!(plain_ssh_key(&format!("ssh -i {key}"), home, true), None, "{key}");
        }
        for (key, named) in [("${HOME}/k", "${HOME}/k"), ("\"$HOME/k\"", "$HOME/k"), ("'/k'", "/k")] {
            assert_eq!(plain_ssh_key(&format!("ssh -i {key}"), home, false).as_deref(), Some(named), "{key}");
        }
        assert_eq!(plain_ssh_key("ssh -i /k -o IdentitiesOnly=yes", home, false).as_deref(), Some("/k"));
        assert_eq!(plain_ssh_key("ssh -i $HOME/k", home, false).as_deref(), Some("$HOME/k"));
        assert_eq!(plain_ssh_key("ssh -i /k -o ProxyJump=b", home, true).as_deref(), Some("/k"));
        for cmd in ["/tmp/x -i /k", "ssh -i /k; x", "ssh -i /k -o ProxyJump=b", "sh -c x -i /k"] {
            assert_eq!(plain_ssh_key(cmd, home, false), None, "{cmd}");
        }
    }

    #[test]
    fn stem_names() {
        assert_eq!(file_stem_name("~/.gitconfig-work"), "work");
        assert_eq!(file_stem_name("~/.config/git/firma"), "firma");
        assert_eq!(file_stem_name("~/x/my file"), "my-file");
        assert_eq!(file_stem_name("~/work.gitconfig"), "work");
        assert_eq!(file_stem_name("~/work.inc"), "work");
        assert_eq!(file_stem_name("~/.config/git/v1.2"), "v1.2");
    }

    #[test]
    fn a_file_without_a_telling_name_leaves_it_to_the_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let name = |file: &str| {
            let path = tmp.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "[user]\n\temail = a@b.c\n").unwrap();
            let o = build_overview(&format!("[includeIf \"gitdir:~/code/Büro/\"]\n\tpath = ~/{file}\n"), tmp.path(), &[]);
            name_for(&o.rules[0])
        };
        assert_eq!(name("code/Büro/.gitconfig"), "Buero");
        assert_eq!(name(".config/git/config"), "Buero");
        assert_eq!(name(".gitconfig-mine"), "mine");
    }
}

#[cfg(test)]
mod real {
    /// Read-only look at the real ~/.gitconfig: `cargo test native::real -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn print_real_overview() {
        let home = crate::paths::home_dir().unwrap();
        let content = std::fs::read_to_string(home.join(".gitconfig")).unwrap();
        for r in super::build_overview(&content, &home, &[]).rules {
            println!("{:<10} {:<45} -> {:<24} adoptable={} email={:?} notes={:?}", r.kind, r.condition, r.file, r.adoptable, r.identity.and_then(|i| i.email), r.notes);
        }
        for s in crate::glab::status_all(&crate::forge::Cfg::Global).unwrap().into_iter().chain(crate::gh::status_all(&crate::forge::Cfg::Global).unwrap()) {
            println!("{:?} {} auth={} user={:?}", s.forge, s.host, s.authenticated, s.user);
        }
    }
}
