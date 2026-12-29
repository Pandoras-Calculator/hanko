//! Writing identity files and the managed `includeIf` block in
//! `~/.gitconfig`.
//!
//! The block is rewritten by the app itself; bytes outside it stay
//! identical. Outside the block the app only changes things on explicit
//! request (adopting a rule, editing the global identity), via `git config --file`
//! (git's own writer); only a new `[user]` section above the rules it inserts itself.
//! The block as a whole can move down, past the user's lines. Every write of `~/.gitconfig`
//! or of an adopted native file is preceded by a timestamped backup.

use crate::{fsutil, native, paths, proc};
use crate::profiles::{self, Profile};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

pub const BEGIN: &str = "# >>> hanko >>>";
pub const END: &str = "# <<< hanko <<<";
const HEADER: &str = "# Managed by hanko";
// Names from before the app was called hanko. Still recognised, so existing blocks and
// files keep working; the next write replaces them with the new names.
const LEGACY_BEGIN: &str = "# >>> git-identity-manager >>>";
const LEGACY_END: &str = "# <<< git-identity-manager <<<";
const LEGACY_HEADER: &str = "# Managed by git-identity-manager";

/// Start line of the managed block, under its current or its old name.
pub fn is_begin(line: &str) -> bool {
    line == BEGIN || line == LEGACY_BEGIN
}

/// End line of the managed block, under its current or its old name.
pub fn is_end(line: &str) -> bool {
    line == END || line == LEGACY_END
}

pub(crate) fn quote(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

pub fn render_profile_config(p: &Profile) -> String {
    let mut s = format!(
        "{HEADER} (profile {:?}). Changes here are overwritten.\n[user]\n\tname = {}\n\temail = {}\n",
        p.name,
        quote(&p.git_user_name),
        quote(&p.git_user_email)
    );
    if let Some(key) = &p.ssh_key_path {
        s.push_str(&format!("[core]\n\tsshCommand = {}\n", ssh_command(key)));
    }
    s
}

/// An identity file of hanko's without its first line.
fn after_header(text: &str) -> &str {
    text.split_once('\n').map_or("", |(_, rest)| rest)
}

fn ssh_command(key: &str) -> String {
    format!("ssh -i {key} -o IdentitiesOnly=yes")
}

/// One rule as hanko writes it. The path is quoted only if it needs to be. The folder can come from a rule
/// that someone wrote into the block by hand, so it is escaped, too.
pub(crate) fn render_rule(dir: &str, path: &str) -> String {
    let path = if profiles::is_safe_path(path) { path.to_string() } else { quote(path) };
    format!("[includeIf {}]\n    path = {path}\n", quote(&format!("gitdir:{dir}")))
}

/// More specific folders last, so they win on nested folders. Through a link the longer path is not
/// always the inner folder.
pub(crate) fn in_order(entries: &[(String, String)], home: &Path) -> Vec<(String, String)> {
    let mut left: Vec<_> = entries.iter().map(|e| (paths::Place::of(&e.0, home), e)).collect();
    left.sort_by(|(_, a), (_, b)| a.0.len().cmp(&b.0.len()).then_with(|| a.0.cmp(&b.0)));
    let mut out = vec![];
    while !left.is_empty() {
        // The first one that is not inside another one still to come.
        let free = left.iter().position(|(p, _)| !left.iter().any(|(o, _)| p.is_within(o) && !p.is_same(o)));
        out.push(left.remove(free.unwrap_or(0)).1.clone());
    }
    out
}

pub fn render_block(entries: &[(String, String)], home: &Path) -> String {
    let mut s = format!("{BEGIN}\n");
    for (dir, path) in &in_order(entries, home) {
        s.push_str(&render_rule(dir, path));
    }
    s.push_str(END);
    s.push('\n');
    s
}

/// The condition of the rule that [`with_https`] adds. Every repo meets it. Not a plain `[include]`:
/// `git config --global include.path …` would add the user's own file to that, inside the block.
pub const EVERY_REPO: &str = "gitdir:/";

/// Lets the block include `file`, with which git over https uses the sign-ins of the folders (see
/// `CliScope::write_map`). Always there, so signing in and out does not change `~/.gitconfig`: git skips a missing file.
fn with_https(content: &str, file: &str) -> Result<String, String> {
    let Some((start, end)) = find_block(content)? else { return Ok(content.to_string()) };
    let (block, rest) = content[start..].split_at(end - start);
    let at = block.trim_end().rfind('\n').map_or(0, |n| n + 1);
    Ok(format!("{}{}[includeIf \"{EVERY_REPO}\"]\n    path = {}\n{}{rest}", &content[..start], &block[..at], quote(file), &block[at..]))
}

/// Git asks this setting for a sign-in over https.
fn is_helper(key: &str) -> bool {
    key.starts_with("credential.") && key.ends_with(".helper")
}

fn missing_line(line: &str, place: &str) -> String {
    format!("In ~/.gitconfig, a line of the hanko block is missing\nPlease open the file and add this line {place} rule of hanko: `{line}`. Nothing was changed.")
}

/// Byte range `[start, end)` of the managed block (end includes the
/// trailing newline of the END line, if any).
fn find_block(content: &str) -> Result<Option<(usize, usize)>, String> {
    let mut offset = 0;
    let mut begin: Option<usize> = None;
    let mut found: Option<(usize, usize)> = None;
    let twice = || format!("~/.gitconfig contains the hanko block more than once\nPlease open the file and keep one block, from `{BEGIN}` to `{END}`. Nothing was changed.");
    for line in content.split_inclusive('\n') {
        let trimmed = line.trim();
        if is_begin(trimmed) {
            if begin.is_some() || found.is_some() {
                return Err(twice());
            }
            begin = Some(offset);
        } else if is_end(trimmed) {
            let b = begin.take().ok_or_else(|| if found.is_some() { twice() } else { missing_line(BEGIN, "above the first") })?;
            found = Some((b, offset + line.len()));
        }
        offset += line.len();
    }
    if begin.is_some() {
        return Err(missing_line(END, "below the last"));
    }
    Ok(found)
}

/// Where a rule handed back to the user goes. git's last matching rule wins, so for nested
/// folders the side of the block matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Above,
    Below,
}

/// `update_block` plus a native `gitdir:` rule for `dir` outside the block, directly above or
/// below it. If the block disappears, the rule takes its place (without any block: the end).
pub fn release_in(content: &str, entries: &[(String, String)], dir: &str, path: &str, place: Place, home: &Path) -> Result<String, String> {
    // `update_block` never touches anything before the block, so this offset stays valid.
    let start = find_block(content)?.map(|(start, _)| start);
    let updated = update_block(content, entries, home)?;
    let at = match (find_block(&updated)?, place) {
        (Some((start, _)), Place::Above) => start,
        (Some((_, end)), Place::Below) => end,
        (None, _) => start.unwrap_or(updated.len()),
    };
    let (before, after) = updated.split_at(at);
    let newline = if before.is_empty() || before.ends_with('\n') { "" } else { "\n" };
    Ok(format!("{before}{newline}{}{after}", render_rule(dir, path)))
}

/// Two `gitdir:` rules for nested folders in the wrong order: git takes the last matching
/// rule, so in `loser` the identity of the enclosing (or same) folder `winner` applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub loser: String,
    pub winner: String,
    /// The loser is in hanko's block (then the winner is the user's own rule).
    loser_managed: bool,
    /// Of the loser and the winner.
    places: [paths::Place; 2],
}

impl Conflict {
    /// For the same two folders, however they are written, and `new` does no more harm than this one:
    /// a winner through a link becomes one that always wins if its real folder is written instead.
    fn covers(&self, new: &Self) -> bool {
        let ([loser, winner], [_, now]) = (&self.places, &new.places);
        self.places.iter().zip(&new.places).all(|(a, b)| a.is_same(b)) && (winner.is_direct() || !now.is_direct() || !loser.is_direct())
    }

    fn message(&self) -> String {
        let (own, side) = if self.loser_managed { (&self.winner, "above") } else { (&self.loser, "below") };
        format!(
            "Your own rule for {own} in ~/.gitconfig conflicts with this\n\
             Git uses the last matching rule, so {} would get the identity of {}. \
             Please let hanko take over {own} first (`hanko adopt {}`), or move the rule {side} the hanko block by hand.",
            self.loser, self.winner, paths::shell_arg(own)
        )
    }
}

/// hanko's whole footprint out of `~/.gitconfig`: adopted rules (`(dir, path)`)
/// go back above the block as the user's own, then the block disappears.
pub fn release_all_in(content: &str, entries: &[(String, String)], adopted: &[(String, String)], home: &Path) -> Result<String, String> {
    let mut c = content.to_string();
    let mut remaining = entries.to_vec();
    // Same order as in the block, so more specific folders still win.
    for (dir, path) in &in_order(adopted, home) {
        remaining.retain(|(d, f)| !(d == dir && f == path));
        c = release_in(&c, &remaining, dir, path, Place::Above, home)?;
    }
    update_block(&c, &[], home)
}

/// Returns the new file content. Bytes outside the block stay identical;
/// the only exception is a missing final newline before a newly appended
/// block.
pub fn update_block(content: &str, entries: &[(String, String)], home: &Path) -> Result<String, String> {
    let block = if entries.is_empty() { String::new() } else { render_block(entries, home) };
    match find_block(content)? {
        Some((start, end)) => {
            let mut block = block;
            // Keep the original "no trailing newline" state if the block was last.
            if end == content.len() && !content.ends_with('\n') && block.ends_with('\n') {
                block.pop();
            }
            Ok(format!("{}{}{}", &content[..start], block, &content[end..]))
        }
        None if block.is_empty() => Ok(content.to_string()),
        None => {
            let mut out = content.to_string();
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&block);
            Ok(out)
        }
    }
}

/// What hanko's block sets. `core.sshCommand` as git lists it.
pub const IDENTITY_KEYS: [&str; 3] = ["user.name", "user.email", "core.sshcommand"];

/// The settings of [`IDENTITY_KEYS`] outside every rule that stand below hanko's block. The last
/// one wins in git, so they replace what the block sets, in every folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overriding(Vec<&'static str>);

impl Overriding {
    /// Those that replace something `p` sets.
    pub fn hits(&self, p: &Profile) -> Vec<&'static str> {
        self.0.iter().copied().filter(|k| *k != "core.sshcommand" || p.ssh_key_path.is_some()).collect()
    }
}

/// Lines as git reads them, each with the offset where it ends. A value goes on in the next line
/// after a `\`, whatever that line begins with; a comment does not.
fn logical_lines(content: &str) -> Vec<(usize, &str)> {
    let bytes = content.as_bytes();
    let (mut lines, mut start) = (vec![], 0);
    while start < bytes.len() {
        let (mut at, mut quoted, mut comment) = (start, false, false);
        while at < bytes.len() {
            at += 1;
            match bytes[at - 1] {
                b'\n' => break,
                _ if comment => {}
                b'\\' => at += if bytes[at..].starts_with(b"\r\n") { 2 } else { 1 },
                b'"' => quoted = !quoted,
                b'#' | b';' => comment = !quoted,
                _ => {}
            }
        }
        at = at.min(bytes.len());
        lines.push((at, &content[start..at]));
        start = at;
    }
    lines
}

/// The invisible mark some editors put at the start of a file. git skips it.
const BOM: char = '\u{feff}';

/// One section of `~/.gitconfig`. Comments and empty lines before a header belong to the section
/// below them.
struct Section {
    name: String,
    sub: Option<String>,
    /// `(key in lower case, value)`
    settings: Vec<(String, String)>,
    managed: bool,
    /// Where the header starts, and where the last setting ends.
    start: usize,
    end: usize,
}

fn sections(content: &str) -> Vec<Section> {
    let (mut out, mut managed, mut start): (Vec<Section>, _, _) = (vec![], false, 0);
    for (end, line) in logical_lines(content) {
        let mut text = line.trim_start_matches(BOM).trim();
        if is_begin(text) || is_end(text) {
            managed = is_begin(text);
        } else if !text.is_empty() && !text.starts_with(['#', ';']) {
            if text.starts_with('[') {
                let (name, sub) = native::parse_header(text).unwrap_or_default();
                out.push(Section { name, sub, settings: vec![], managed, start, end });
                // git allows a setting behind the header: `[user] name = Max`.
                text = native::header_end(text).map_or("", |at| text[at + 1..].trim());
            }
            if let Some(section) = out.last_mut() {
                section.end = end;
                let key = text.split(['=', '#', ';']).next().unwrap_or_default().trim().to_ascii_lowercase();
                if !key.is_empty() {
                    let value = text.split_once('=').map(|(_, v)| v.replace("\\\r\n", "").replace("\\\n", "")).unwrap_or_default();
                    section.settings.push((key, native::unquote(&value)));
                }
            }
        }
        start = end;
    }
    out
}

/// What a section sets, always or under a condition.
struct Layer {
    condition: Option<String>,
    keys: Vec<String>,
}

/// More than one if an included file has rules itself: what they set is not looked up, so it
/// could be all hanko sets.
fn layers(s: &Section, home: &Path) -> Vec<Layer> {
    // hanko's own file for https, see `with_https`: it sets nothing the user's rules set.
    if s.managed && s.sub.as_deref() == Some(EVERY_REPO) {
        return vec![];
    }
    if !matches!((s.name.as_str(), &s.sub), ("include", None) | ("includeif", Some(_))) {
        let section = s.sub.as_ref().map_or(s.name.clone(), |sub| format!("{}.{sub}", s.name));
        return vec![Layer { condition: None, keys: s.settings.iter().map(|(k, _)| format!("{section}.{k}")).collect() }];
    }
    let files = s.settings.iter().filter(|(k, _)| k == "path").map(|(_, v)| native::resolve_include(v, home));
    let mut keys: Vec<String> = files.filter(|f| f.is_file()).filter_map(|f| native::read_file_keys(&f).ok()).flatten().collect();
    let nested: Vec<String> = keys.iter().filter_map(|k| Some(k.strip_prefix("includeif.")?.strip_suffix(".path")?.to_string())).collect();
    let all = || IDENTITY_KEYS.map(String::from).to_vec();
    if s.sub.is_some() {
        if !nested.is_empty() {
            keys.extend(all());
        }
        return vec![Layer { condition: s.sub.clone(), keys }];
    }
    let rules = nested.into_iter().map(|c| Layer { condition: Some(c), keys: all() });
    std::iter::once(Layer { condition: None, keys }).chain(rules).collect()
}

/// Whether a repo can match both conditions. Only `gitdir:` rules for folders apart from each other
/// surely cannot; of a pattern, the part before the first wildcard counts. Upper and lower case and
/// links are no difference: too careful is better than another identity.
fn may_meet(a: &str, b: &str, home: &Path) -> bool {
    let folders = |condition: &str| {
        let pattern = condition.strip_prefix("gitdir:").or_else(|| condition.strip_prefix("gitdir/i:")).filter(|p| p.starts_with(['/', '~']))?;
        let fixed = &pattern[..pattern.find(['*', '?', '[', '\\']).unwrap_or(pattern.len())];
        let fixed = &fixed[..=fixed.rfind('/')?];
        let written = paths::expand_tilde_with(fixed, home).ok()?;
        let real = paths::real_dir(fixed, home)?;
        Some([written, real].map(|p| format!("{}/", p.to_string_lossy().trim_end_matches('/').to_lowercase())))
    };
    let (Some(a), Some(b)) = (folders(a), folders(b)) else { return true };
    a.iter().any(|a| b.iter().any(|b| a.starts_with(b.as_str()) || b.starts_with(a.as_str())))
}

fn overriding(content: &str, home: &Path) -> Result<Option<Overriding>, String> {
    let Some((_, block_end)) = find_block(content)? else { return Ok(None) };
    let below: Vec<_> = sections(content).into_iter().filter(|s| s.start >= block_end && s.name != "includeif").collect();
    let keys: Vec<String> = below.iter().flat_map(|s| layers(s, home)).filter(|l| l.condition.is_none()).flat_map(|l| l.keys).collect();
    let found: Vec<_> = IDENTITY_KEYS.into_iter().filter(|k| keys.iter().any(|x| x == k)).collect();
    Ok((!found.is_empty()).then_some(Overriding(found)))
}

/// Git asks the helper `key` about one of `hosts` over https: it is for every server, or for that one.
/// As in git, the scheme can be missing, and `*` stands for one part of the name.
fn is_helper_for(key: &str, hosts: &[String]) -> bool {
    if !is_helper(key) {
        return false;
    }
    let Some(url) = key.strip_prefix("credential.").and_then(|k| k.strip_suffix(".helper")) else { return true };
    let rest = match url.split_once("://") {
        Some((scheme, rest)) if scheme.is_empty() || scheme.eq_ignore_ascii_case("https") => rest,
        Some(_) => return false,
        None => url,
    };
    let server = rest.split('/').next().unwrap_or_default();
    let server = server.rsplit('@').next().unwrap_or_default().trim_end_matches(":443").to_lowercase();
    let parts: Vec<&str> = server.split('.').collect();
    let fits = |host: &String| {
        let host: Vec<&str> = host.split('.').collect();
        host.len() == parts.len() && parts.iter().zip(host).all(|(p, h)| *p == "*" || *p == h)
    };
    server.is_empty() || hosts.iter().any(fits)
}

/// A `credential.helper` for all folders below the block, of those that count. Git would ask it instead of
/// the folder's sign-in, or hand it the folder's token to keep.
fn helper_below(content: &str, home: &Path, counts: impl Fn(&str) -> bool) -> Result<bool, String> {
    let Some((_, block_end)) = find_block(content)? else { return Ok(false) };
    let below: Vec<_> = sections(content).into_iter().filter(|s| s.start >= block_end && s.name != "includeif").collect();
    Ok(below.iter().flat_map(|s| layers(s, home)).any(|l| l.condition.is_none() && l.keys.iter().any(|k| counts(k))))
}

/// Where the block can move to get below what would override it, and the condition of the user's
/// own rule that keeps it from moving further: one that sets something the block sets as well, for
/// repos both can apply to. The block would win there. Whether something below the rule replaces it
/// today makes no difference: once that is moved, the rule has to work.
fn way_down(content: &str, home: &Path) -> Result<(Option<usize>, Option<String>), String> {
    let Some((_, block_end)) = find_block(content)? else { return Ok((None, None)) };
    let (below, above): (Vec<_>, Vec<_>) = sections(content).into_iter().partition(|s| s.start >= block_end);
    // Nothing to get below: spares reading the files of all rules.
    if overriding(content, home)?.is_none() && !helper_below(content, home, is_helper)? {
        return Ok((None, None));
    }
    let block: Vec<Layer> = above.iter().filter(|s| s.managed).flat_map(|s| layers(s, home)).collect();
    let mut to = None;
    for section in &below {
        let before = to;
        for layer in layers(section, home) {
            match layer.condition {
                None if layer.keys.iter().any(|k| IDENTITY_KEYS.contains(&k.as_str()) || is_helper(k)) => to = Some(section.end),
                Some(own) if block.iter().any(|b| b.keys.iter().any(|k| layer.keys.contains(k)) && may_meet(b.condition.as_deref().unwrap_or_default(), &own, home)) => {
                    // An included file with such a rule: the block stays above all of it.
                    return Ok((before, Some(own)));
                }
                _ => {}
            }
        }
    }
    Ok((to, None))
}

/// Moves the block down to `to`. All other bytes stay as they are, in their order.
fn move_block(content: &str, to: usize) -> Result<String, String> {
    let Some((start, end)) = find_block(content)?.filter(|(_, end)| *end < to) else { return Ok(content.to_string()) };
    let newline = |s: &str| if s.is_empty() || s.ends_with('\n') { "" } else { "\n" };
    let (block, passed) = (&content[start..end], &content[end..to]);
    Ok(format!("{}{passed}{}{block}{}{}", &content[..start], newline(passed), newline(block), &content[to..]))
}

/// Where a new `[user]` section goes: above the block and all rules for folders, together with
/// the comments in front of the first one. `None` if there is nothing it has to stay above.
fn above_rules(sections: &[Section], home: &Path) -> Option<usize> {
    let first = sections.iter().position(|s| s.managed || layers(s, home).iter().any(|l| l.condition.is_some()))?;
    Some(first.checked_sub(1).map_or(0, |i| sections[i].end))
}

/// Stands in for hanko's block while git edits the rest of the file. A section
/// header, so git never treats it as a comment belonging to the section above.
const BLOCK_PLACEHOLDER: &str = "[hanko-block-placeholder-7f3a9c]\n";

/// Replaces the managed block by [`BLOCK_PLACEHOLDER`]. Returns the masked
/// text and the block (`None` if there is none).
fn mask_block(content: &str) -> (String, Option<String>) {
    match find_block(content) {
        Ok(Some((start, end))) => {
            let mut block = content[start..end].to_string();
            // The placeholder is a whole line; remember a missing final newline.
            if !block.ends_with('\n') {
                block.push('\n');
            }
            (format!("{}{BLOCK_PLACEHOLDER}{}", &content[..start], &content[end..]), Some(block))
        }
        _ => (content.to_string(), None),
    }
}

/// Puts the block back where the placeholder is. Errors (and nothing gets
/// written) if git dropped or duplicated the placeholder.
fn unmask_block(edited: &str, block: Option<&str>) -> Result<String, String> {
    let Some(block) = block else { return Ok(edited.to_string()) };
    if edited.matches(BLOCK_PLACEHOLDER).count() != 1 {
        return Err("~/.gitconfig: the hanko block could not be kept while removing the rule. Nothing was changed.".into());
    }
    Ok(edited.replacen(BLOCK_PLACEHOLDER, block, 1))
}

/// Another section header, for the same reason: the comments below a rule are the user's.
const RULE_END: &str = "[hanko-rule-end-7f3a9c]\n";

/// Puts [`RULE_END`] below the last setting of the section whose header is on `line` (1-based).
fn mark_rule_end(content: &str, line: usize) -> String {
    let (mut at, mut end, mut continued) = (0, 0, false);
    for (n, l) in (1..).zip(content.split_inclusive('\n')) {
        let text = l.trim();
        if n > line && !continued && text.starts_with('[') {
            break;
        }
        at += l.len();
        if n == line || (n > line && (continued || !(text.is_empty() || text.starts_with(['#', ';'])))) {
            end = at;
            continued = text.ends_with('\\');
        }
    }
    let (rule, rest) = content.split_at(end);
    let newline = if rule.ends_with('\n') { "" } else { "\n" };
    format!("{rule}{newline}{RULE_END}{rest}")
}

/// A private scratch file (mode 0600) in the temp folder, deleted on drop.
struct ScratchFile(PathBuf);

impl ScratchFile {
    fn create(contents: &str) -> Result<Self, String> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        loop {
            let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("hanko-gitconfig-{}-{n}", std::process::id()));
            match fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path) {
                Ok(mut f) => {
                    let scratch = ScratchFile(path);
                    f.write_all(contents.as_bytes()).map_err(|e| format!("Could not write the working copy of ~/.gitconfig: {e}"))?;
                    return Ok(scratch);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("Could not create the working copy of ~/.gitconfig: {e}")),
            }
        }
    }
}

impl Drop for ScratchFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub struct GitConfigPaths {
    pub home: PathBuf,
    /// hanko's file for git over https, see `with_https`.
    pub https: PathBuf,
}

fn stamp() -> String {
    jiff::ZonedDateTime::now().strftime("%Y%m%d-%H%M%S").to_string()
}

/// Copies `file` to `<file>.bak-<timestamp>` (with `-n` on collision). For a
/// symlink the backup sits next to the link and holds the linked content.
pub fn backup_file(file: &Path) -> Result<PathBuf, String> {
    let s = stamp();
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut target = file.with_file_name(format!("{name}.bak-{s}"));
    let mut n = 1;
    while target.exists() {
        target = file.with_file_name(format!("{name}.bak-{s}-{n}"));
        n += 1;
    }
    fs::copy(file, &target).map_err(|e| format!("Could not create the backup {}: {e}", target.display()))?;
    Ok(target)
}

/// Time and number of a backup of `~/.gitconfig`, if [`backup_file`] can have made it.
fn backup_order(name: &str) -> Option<(&str, u32)> {
    let rest = name.strip_prefix(".gitconfig.bak-")?;
    let (stamp, n) = rest.split_at_checked(15)?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let n = if n.is_empty() { 0 } else { n.strip_prefix('-').filter(|n| digits(n))?.parse().ok()? };
    (stamp.split_once('-').is_some_and(|(day, time)| day.len() == 8 && digits(day) && digits(time))).then_some((stamp, n))
}

/// Sets (`Some`) or removes (`None`) keys with git's own config writer, so
/// everything else in the file (comments, other keys) stays as it is.
fn git_set(file: &Path, changes: &[(&str, Option<String>)]) -> Result<(), String> {
    let git = paths::resolve_bin("git")?;
    let f = file.to_string_lossy();
    for (key, value) in changes {
        let out = match value {
            Some(v) => proc::run(&git, &["config", "--file", &f, "--replace-all", key, v], None, proc::GIT_TIMEOUT)?,
            None => proc::run(&git, &["config", "--file", &f, "--unset-all", key], None, proc::GIT_TIMEOUT)?,
        };
        // Exit 5: key to unset did not exist.
        if !out.success() && !(value.is_none() && out.code == Some(5)) {
            return Err(format!("git config {key} in {}: {}", file.display(), out.combined()));
        }
    }
    Ok(())
}

/// What an identity file sets besides the name, the email and the SSH key as hanko writes them.
pub fn other_settings(file: &Path) -> Result<Vec<String>, String> {
    let values = native::read_file_values(file)?;
    let plain = |cmd: &str| native::ssh_key_from_command(cmd).is_some_and(|k| cmd == ssh_command(&k));
    let mut other: Vec<String> = values
        .iter()
        .filter(|(k, v)| if *k == "core.sshcommand" { !plain(v) } else { !IDENTITY_KEYS.contains(&k.as_str()) })
        .map(|(k, _)| k.replace("core.sshcommand", "core.sshCommand"))
        .collect();
    other.sort();
    Ok(other)
}

impl GitConfigPaths {
    pub fn gitconfig(&self) -> PathBuf {
        self.home.join(".gitconfig")
    }

    fn gitconfig_target(&self) -> PathBuf {
        fsutil::resolve_target(&self.gitconfig())
    }

    pub fn identity_file(&self, p: &Profile) -> Result<PathBuf, String> {
        paths::expand_tilde_with(&p.include_path(), &self.home)
    }

    /// `~/.gitconfig` contains hanko's marked block.
    pub fn has_block(&self) -> Result<bool, String> {
        Ok(find_block(&self.read_gitconfig()?.unwrap_or_default())?.is_some())
    }

    /// The file starts with hanko's header, i.e. hanko wrote all of it.
    pub fn is_managed_file(path: &Path) -> bool {
        fs::read_to_string(path).map(|s| s.starts_with(HEADER) || s.starts_with(LEGACY_HEADER)).unwrap_or(false)
    }

    pub fn read_gitconfig(&self) -> Result<Option<String>, String> {
        match fs::read_to_string(self.gitconfig_target()) {
            Ok(s) => Ok(Some(s)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => Err("~/.gitconfig is not saved as UTF-8, so hanko cannot read it\nOpen it in a text editor and save it as UTF-8. Names with letters such as ü may need to be typed again.".into()),
            Err(e) => Err(format!("Could not read ~/.gitconfig: {e}")),
        }
    }

    /// `(directory, path)` of every rule currently in the managed block.
    pub fn block_entries(&self) -> Result<Vec<(String, String)>, String> {
        let content = self.read_gitconfig()?.unwrap_or_default();
        find_block(&content)?;
        Ok(native::parse_rules(&content)
            .into_iter()
            .filter(|r| r.managed)
            .filter_map(|r| {
                let dir = r.condition.strip_prefix("gitdir:")?.to_string();
                Some(r.paths.into_iter().map(move |p| (dir.clone(), p)))
            })
            .flatten()
            .collect())
    }

    /// Every pair of nested rules in the wrong order (see [`Conflict`]), except a rule in
    /// hanko's block replacing the user's own rule for the very same folder. Own rules that
    /// set no identity don't count: nothing in them gets overridden. A folder counts as the same
    /// however a rule names it, see [`paths::Place`].
    fn conflicts_in(&self, content: &str) -> Vec<Conflict> {
        let placed = |r: native::RawRule| native::rule_dir(&r.condition, &self.home).map(|dir| (paths::Place::of(&dir, &self.home), dir, r));
        let rules: Vec<_> = native::parse_rules(content).into_iter().filter_map(placed).collect();
        let counts = |r: &native::RawRule| r.managed || r.paths.iter().any(|p| native::sets_identity(&native::resolve_include(p, &self.home)));
        let mut out = vec![];
        for (i, (inner, loser, l)) in rules.iter().enumerate() {
            for (outer, winner, w) in &rules[i + 1..] {
                if inner.is_within(outer) && !(inner.is_same(outer) && w.managed) && counts(l) && counts(w) {
                    let places = [inner.clone(), outer.clone()];
                    out.push(Conflict { loser: loser.clone(), winner: winner.clone(), loser_managed: l.managed, places });
                }
            }
        }
        out
    }

    pub fn conflicts(&self) -> Result<Vec<Conflict>, String> {
        Ok(self.conflicts_in(&self.read_gitconfig()?.unwrap_or_default()))
    }

    /// Conflicts in `new` that `known` does not have yet. Old ones are the user's (or an older
    /// version's) doing and must not block unrelated edits.
    fn new_conflicts(&self, new: &str, known: &[Conflict]) -> Vec<Conflict> {
        self.conflicts_in(new).into_iter().filter(|c| !known.iter().any(|k| k.covers(c))).collect()
    }

    /// Errors if writing `entries` would silently switch the identity in a nested folder.
    /// Writes nothing.
    pub fn check_block(&self, entries: &[(String, String)], known: &[Conflict]) -> Result<(), String> {
        let new = update_block(&self.read_gitconfig()?.unwrap_or_default(), entries, &self.home)?;
        self.new_conflicts(&new, known).first().map_or(Ok(()), |c| Err(c.message()))
    }

    /// Moves the block below what would override it, see [`Overriding`], but never past a rule of
    /// the user that would lose its effect. Then it stays above, the folders count as not active,
    /// and activating one says why, see [`Self::held_up`].
    fn block_below_settings(&self, content: &str) -> Result<String, String> {
        way_down(content, &self.home)?.0.map_or(Ok(content.to_string()), |to| move_block(content, to))
    }

    /// What to do about a [`helper_below`] for one of `hosts`. `None` if there is none.
    pub fn helper_advice(&self, p: &Profile, hosts: &[String]) -> Option<String> {
        let content = self.read_gitconfig().ok()??;
        let is_below = |c: &str| helper_below(c, &self.home, |k| is_helper_for(k, hosts)).unwrap_or(false);
        if !is_below(&content) {
            return None;
        }
        let (to, own) = way_down(&content, &self.home).ok()?;
        let moved = to.and_then(|to| move_block(&content, to).ok());
        Some(match own.filter(|_| moved.is_none_or(|c| is_below(&c))) {
            None => format!("To change that: hanko activate {}", p.name),
            Some(own) => format!(
                "Please move it above the line {BEGIN} yourself: hanko does not move its part down, because your own rule for {} is in between and would lose its effect.",
                proc::one_line(native::rule_dir(&own, &self.home).as_deref().unwrap_or(&own))
            ),
        })
    }

    fn with_https(&self, content: &str) -> Result<String, String> {
        with_https(content, &paths::contract_tilde_with(&self.https.to_string_lossy(), &self.home))
    }

    /// Why the folder `p` in the block has no (or not its full) effect, and what to do.
    /// Only `keys` count. `None` if all is well.
    pub fn held_up(&self, p: &Profile, keys: &[&str]) -> Result<Option<String>, String> {
        let content = self.read_gitconfig()?.unwrap_or_default();
        let hits: Vec<_> = overriding(&content, &self.home)?.map(|o| o.hits(p)).unwrap_or_default().into_iter().filter(|k| keys.contains(k)).collect();
        if hits.is_empty() {
            return Ok(None);
        }
        let what = hits.join(" and ").replace("core.sshcommand", "core.sshCommand");
        let own = way_down(&content, &self.home)?.1.unwrap_or_default();
        let dir = native::rule_dir(&own, &self.home);
        let rule = proc::one_line(dir.as_deref().unwrap_or(&own));
        // Not possible for every rule, and not for a folder hanko has already.
        let adoptable = own.starts_with("gitdir:") && sections(&content).iter().any(|s| {
            !s.managed && s.sub.as_deref() == Some(&own) && layers(s, &self.home).iter().any(|l| l.keys.iter().any(|k| k == "user.email"))
        });
        let adopt = match dir.filter(|_| adoptable).filter(|d| !p.directories().any(|x| paths::Place::of(x, &self.home).is_same(&paths::Place::of(d, &self.home)))) {
            Some(d) => format!("\nOr let hanko take over your rule first: hanko adopt {}", paths::shell_arg(&d)),
            None => String::new(),
        };
        Ok(Some(format!(
            "“{}” cannot be active: {what} below the hanko block in ~/.gitconfig applies instead\n\
             hanko does not move its block down, because your own rule for {rule} is in between and would lose its effect. \
             Please move {what}, or the [include] that sets it, above the hanko block by hand.{adopt}",
            p.name
        )))
    }

    /// Of [`IDENTITY_KEYS`], what the user's own rule `condition` sets and nothing below replaces.
    pub fn effect_of(&self, condition: &str) -> Result<Vec<&'static str>, String> {
        let sections = sections(&self.read_gitconfig()?.unwrap_or_default());
        let Some(at) = sections.iter().position(|s| !s.managed && s.name == "includeif" && s.sub.as_deref() == Some(condition)) else { return Ok(vec![]) };
        let has = |layers: &[Layer], key: &str| layers.iter().any(|l| l.keys.iter().any(|k| k == key));
        let own = layers(&sections[at], &self.home);
        let below: Vec<Layer> = sections[at + 1..].iter().flat_map(|s| layers(s, &self.home)).filter(|l| l.condition.is_none()).collect();
        Ok(IDENTITY_KEYS.into_iter().filter(|k| has(&own, k) && !has(&below, k)).collect())
    }

    /// All settings of the user's own rule `condition`.
    pub fn keys_of(&self, condition: &str) -> Result<Vec<String>, String> {
        let sections = sections(&self.read_gitconfig()?.unwrap_or_default());
        let rule = sections.iter().filter(|s| !s.managed && s.name == "includeif" && s.sub.as_deref() == Some(condition));
        Ok(rule.flat_map(|s| layers(s, &self.home)).flat_map(|l| l.keys).collect())
    }

    /// What wins over the rule `condition` in a repo both apply to: the user's own rules and settings
    /// that come later and set one of `keys`. As people read it.
    pub fn later_than(&self, condition: &str, keys: &[String]) -> Result<Vec<String>, String> {
        let sections = sections(&self.read_gitconfig()?.unwrap_or_default());
        let Some(at) = sections.iter().position(|s| s.name == "includeif" && s.sub.as_deref() == Some(condition)) else { return Ok(vec![]) };
        let later = sections[at + 1..].iter().filter(|s| !s.managed).flat_map(|s| layers(s, &self.home));
        Ok(later
            .filter_map(|l| {
                let key = l.keys.iter().find(|k| keys.contains(k))?;
                match l.condition {
                    None => Some(format!("the setting {key}")),
                    Some(c) if may_meet(&c, condition, &self.home) => Some(format!("your own rule for {}", proc::one_line(native::rule_dir(&c, &self.home).as_deref().unwrap_or(&c)))),
                    Some(_) => None,
                }
            })
            .collect())
    }

    /// What stands below the block and overrides it.
    pub fn overriding(&self) -> Result<Option<Overriding>, String> {
        overriding(&self.read_gitconfig()?.unwrap_or_default(), &self.home)
    }

    pub fn is_applied_in(entries: &[(String, String)], p: &Profile) -> bool {
        entries.iter().any(|(d, f)| *d == p.directory && *f == p.include_path())
    }

    /// Every `[include]` and `[includeIf]` git can come to, with the file it is in: from `~/.gitconfig`,
    /// from git's other file for the user, and from all they include.
    fn all_includes(&self) -> Vec<(PathBuf, Section)> {
        let env = |name| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        let mut files = vec![self.gitconfig(), self.home.join(".config/git/config")];
        files.extend(env("XDG_CONFIG_HOME").map(|d| d.join("git/config")));
        files.extend(env("GIT_CONFIG_GLOBAL"));
        let (mut seen, mut out, mut at) = (HashSet::new(), vec![], 0);
        while let Some(file) = files.get(at).cloned() {
            at += 1;
            if !file.is_file() || !fs::canonicalize(&file).is_ok_and(|f| seen.insert(f)) {
                continue;
            }
            let content = fs::read(&file).unwrap_or_default();
            for s in sections(&String::from_utf8_lossy(&content)) {
                if matches!((s.name.as_str(), &s.sub), ("include", None) | ("includeif", Some(_))) {
                    files.extend(self.included(&file, &s));
                    out.push((file.clone(), s));
                }
            }
        }
        out
    }

    /// The files a section of `file` includes. Relative paths count from the folder of `file`.
    fn included(&self, file: &Path, s: &Section) -> Vec<PathBuf> {
        let dir = file.parent().unwrap_or(&self.home);
        let resolve = |p: &str| if p.starts_with('~') { native::resolve_include(p, &self.home) } else { dir.join(p) };
        s.settings.iter().filter(|(k, _)| k == "path").map(|(_, p)| resolve(p)).collect()
    }

    fn dir_of(&self, s: &Section) -> Option<String> {
        native::rule_dir(s.sub.as_deref().unwrap_or_default(), &self.home)
    }

    fn is_same_place(&self, a: &str, b: &str) -> bool {
        paths::Place::of(a, &self.home).is_same(&paths::Place::of(b, &self.home))
    }

    /// Whether both name the same file, also through a link.
    pub fn is_same_file(&self, a: &Path, b: &Path) -> bool {
        self.is_same_place(&a.to_string_lossy(), &b.to_string_lossy())
    }

    /// Who uses the file `path`, besides hanko's own rules for `dirs`: a section, and the file it is in.
    fn user_of(&self, path: &Path, dirs: &[&str]) -> Option<(PathBuf, Section)> {
        let own = |s: &Section| s.managed && self.dir_of(s).is_some_and(|d| dirs.iter().any(|x| self.is_same_place(x, &d)));
        self.all_includes().into_iter().find(|(file, s)| !own(s) && self.included(file, s).iter().any(|f| self.is_same_file(f, path)))
    }

    /// A rule other than hanko's own for `dirs` uses the file `path`, even if it is missing.
    pub fn is_used_elsewhere(&self, path: &Path, dirs: &[&str]) -> bool {
        self.user_of(path, dirs).is_some()
    }

    /// Why hanko does not write the identity file `path` of `p`: it is the user's. Another rule may
    /// use it, also under another spelling or through a link. Then deleting it would break that.
    pub fn taken(&self, path: &Path, p: &Profile) -> String {
        let dirs: Vec<&str> = p.directories().map(String::as_str).collect();
        const OTHER_NAME: &str = "Please choose another short name (in the terminal: `--short NAME`).";
        let show = |f: &Path| proc::one_line(&paths::contract_tilde_with(&f.to_string_lossy(), &self.home));
        let shown = show(path);
        let Some((file, rule)) = self.user_of(path, &dirs) else {
            return format!("{shown} already exists and is not managed by hanko\nPlease rename or delete it, or choose another short name (in the terminal: `--short NAME`).");
        };
        let dir = self.dir_of(&rule);
        let of = dir.as_deref().map(|d| format!(" for {}", proc::one_line(d))).unwrap_or_default();
        if rule.managed {
            return format!("{shown} belongs to hanko's rule{of}\n{OTHER_NAME}");
        }
        // `hanko adopt` only knows the rules in `~/.gitconfig` itself.
        if file != self.gitconfig() {
            return format!("{shown} belongs to a rule you set up by hand{of} in {}\n{OTHER_NAME}", show(&file));
        }
        match dir {
            Some(dir) => format!(
                "{shown} belongs to the rule you set up by hand{of}\nTo let hanko manage that folder: hanko adopt {}\nFor another folder, choose another short name (in the terminal: `--short NAME`).",
                paths::shell_arg(&dir)
            ),
            None => format!("{shown} belongs to a rule you set up by hand\n{OTHER_NAME}"),
        }
    }

    /// Writes the profile's identity. App-owned files are rendered in full, unless the user has
    /// added something. Those and adopted native files only get `user.name`, `user.email` and
    /// `core.sshCommand` changed (with a backup, only if something differs).
    /// If the folder of `prev` had another file of hanko's, all that is in it comes along.
    /// Returns the backup, if one was made: of a native file, or of one that holds something else
    /// than hanko wrote for `prev`, the profile before the change.
    pub fn write_identity(&self, p: &Profile, prev: Option<&Profile>) -> Result<Option<PathBuf>, String> {
        let path = self.identity_file(p)?;
        let managed = Self::is_managed_file(&path);
        if p.config_file.is_none() && path.exists() && !managed {
            return Err(self.taken(&path, p));
        }
        let replaced = match prev {
            Some(prev) if p.config_file.is_none() => self.take_along(&self.identity_file(prev)?, &path, p)?,
            _ => None,
        };
        let managed = managed || Self::is_managed_file(&path);
        // One git cannot read is written anew.
        if managed && other_settings(&path).unwrap_or_default().is_empty() || p.config_file.is_none() && !managed {
            let new = render_profile_config(p);
            let old = fs::read_to_string(&path).ok();
            // The first line only has hanko's note with the short name.
            let same = |a: &str, b: &str| after_header(a) == after_header(b);
            let expected = old.as_ref().is_none_or(|o| same(o, &new) || prev.is_some_and(|prev| same(o, &render_profile_config(prev))));
            let backup = if expected { None } else { Some(backup_file(&path)?) };
            fsutil::write_atomic(&path, new.as_bytes())?;
            return Ok(backup.or(replaced));
        }
        let target = fsutil::resolve_target(&path);
        let current = if target.exists() { native::identity_of(&native::read_file_values(&target)?) } else { Default::default() };
        let mut changes: Vec<(&str, Option<String>)> = vec![];
        if current.name.as_deref() != Some(p.git_user_name.as_str()) {
            changes.push(("user.name", Some(p.git_user_name.clone())));
        }
        if current.email.as_deref() != Some(p.git_user_email.as_str()) {
            changes.push(("user.email", Some(p.git_user_email.clone())));
        }
        // The stored key is normalised (`~/…`); the file may spell the same key differently.
        let same_key = |cur: &str| paths::tidy_with(cur, &self.home) == *p.ssh_key_path.as_deref().unwrap_or_default();
        match (&p.ssh_key_path, &current.ssh_key) {
            (Some(_), Some(cur)) if same_key(cur) => {}
            // Another key: swap only the key, so options like `-p`, `-F` or `ProxyJump` stay.
            (Some(k), Some(cur)) if current.ssh_command.as_deref().is_some_and(|c| c.matches(cur.as_str()).count() == 1) => {
                let cmd = current.ssh_command.as_deref().unwrap_or_default().replacen(cur.as_str(), k, 1);
                changes.push(("core.sshCommand", Some(cmd)))
            }
            (Some(k), _) => {
                let cmd = with_ssh_key(current.ssh_command.as_deref().unwrap_or_default(), k).ok_or_else(|| {
                    format!(
                        "The SSH command in {} cannot be changed\nhanko cannot safely replace the key in it without losing your own options. Please edit core.sshCommand there yourself.",
                        path.display()
                    )
                })?;
                changes.push(("core.sshCommand", Some(cmd)))
            }
            // Drop only the key: a command that is nothing else goes, custom options stay.
            (None, Some(_)) => {
                let cmd = current.ssh_command.as_deref().unwrap_or_default();
                changes.push(("core.sshCommand", strip_ssh_key(cmd)))
            }
            _ => {}
        }
        if changes.is_empty() {
            return Ok(replaced);
        }
        let backup = if target.exists() { Some(backup_file(&target)?) } else { None };
        // git creates the file, but not the folder it is in.
        if let Some(dir) = target.parent() {
            fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
        }
        git_set(&target, &changes)?;
        Ok(backup)
    }

    /// Copies hanko's identity file `old` to `new`, the file of `p` after it was renamed.
    /// Returns the backup of what was there.
    fn take_along(&self, old: &Path, new: &Path, p: &Profile) -> Result<Option<PathBuf>, String> {
        if old == new || !Self::is_managed_file(old) || fsutil::is_one_file(old, new) {
            return Ok(None);
        }
        let text = fs::read_to_string(old).map_err(|e| format!("Could not read {}: {e}", old.display()))?;
        let header = render_profile_config(p).lines().next().unwrap_or_default().to_string();
        let backup = if new.exists() { Some(backup_file(new)?) } else { None };
        // It may be for the user only.
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(old).map_or(0o600, |m| m.permissions().mode() & 0o777);
        fsutil::write_with_mode(new, format!("{header}\n{}", after_header(&text)).as_bytes(), mode)?;
        Ok(backup)
    }

    /// Deletes `~/.gitconfig-<name>` if the app wrote it. Adopted native
    /// files are never deleted.
    pub fn remove_managed_file(&self, p: &Profile) -> Result<(), String> {
        // An adopted file is the user's, also if it starts like one of hanko's.
        if p.config_file.is_some() {
            return Ok(());
        }
        let path = self.identity_file(p)?;
        if Self::is_managed_file(&path) {
            fs::remove_file(&path).map_err(|e| format!("Could not delete {}: {e}", path.display()))?;
        }
        Ok(())
    }

    /// Rewrites the managed block with exactly these entries. Returns the
    /// backup path if `~/.gitconfig` was changed.
    pub fn write_block(&self, entries: &[(String, String)]) -> Result<Option<PathBuf>, String> {
        let current = self.read_gitconfig()?;
        let old = current.clone().unwrap_or_default();
        let new = self.block_below_settings(&self.with_https(&update_block(&old, entries, &self.home)?)?)?;
        if current.is_some() && new == old || current.is_none() && entries.is_empty() {
            return Ok(None);
        }
        let backup = if current.is_some() { Some(self.backup()?) } else { None };
        fsutil::write_atomic(&self.gitconfig_target(), new.as_bytes())?;
        Ok(backup)
    }

    /// Like `write_block`, but also hands a folder back to the user: its
    /// rule goes back into the user's part of `~/.gitconfig`, right above
    /// the block, or right below it if an enclosing folder in the block would
    /// override it. One backup, one write.
    pub fn release_rule(&self, entries: &[(String, String)], dir: &str, path: &str) -> Result<Option<PathBuf>, String> {
        let current = self.read_gitconfig()?;
        let old = current.clone().unwrap_or_default();
        let known = self.conflicts_in(&old);
        let mut new = release_in(&old, entries, dir, path, Place::Above, &self.home)?;
        if !self.new_conflicts(&new, &known).is_empty() {
            new = release_in(&old, entries, dir, path, Place::Below, &self.home)?;
            // Enclosing and nested folders are both in the block: no single place is right.
            if let Some(c) = self.new_conflicts(&new, &known).first() {
                return Err(format!(
                    "{dir} cannot be removed yet\nYour own rule for it would override {}. Please remove {} from hanko first. Nothing was changed.",
                    c.loser, c.loser
                ));
            }
        }
        let new = self.with_https(&new)?;
        let backup = if current.is_some() { Some(self.backup()?) } else { None };
        fsutil::write_atomic(&self.gitconfig_target(), new.as_bytes())?;
        Ok(backup)
    }

    /// Removes hanko's block, handing adopted rules back first. One backup,
    /// one write; `None` if nothing changed.
    pub fn release_all(&self, adopted: &[(String, String)]) -> Result<Option<PathBuf>, String> {
        let Some(old) = self.read_gitconfig()? else { return Ok(None) };
        let new = release_all_in(&old, &self.block_entries()?, adopted, &self.home)?;
        if new == old {
            return Ok(None);
        }
        let backup = self.backup()?;
        fsutil::write_atomic(&self.gitconfig_target(), new.as_bytes())?;
        Ok(Some(backup))
    }

    /// Backups of `~/.gitconfig` that hanko made, the oldest first.
    pub fn backups(&self) -> Vec<PathBuf> {
        let files = fs::read_dir(&self.home).into_iter().flatten().flatten().filter(|f| f.file_type().is_ok_and(|t| t.is_file()));
        let mut names: Vec<String> = files.filter_map(|f| f.file_name().into_string().ok()).filter(|n| backup_order(n).is_some()).collect();
        names.sort_by(|a, b| backup_order(a).cmp(&backup_order(b)));
        names.into_iter().map(|n| self.home.join(n)).collect()
    }

    /// Keeps one backup: `~/.gitconfig` as it was before the change that has just worked. A change can write
    /// the file more than once, so that is the first one not in `before`. Without a new one, all stay.
    pub fn keep_one_backup(&self, before: &[PathBuf]) {
        let now = self.backups();
        let Some(keep) = now.iter().find(|b| !before.contains(b)) else { return };
        // One that cannot be deleted goes the next time.
        now.iter().filter(|b| *b != keep).for_each(|b| drop(fs::remove_file(b)));
    }

    /// Like [`GitConfigPaths::keep_one_backup`], but for a change that hanko made by itself: the backup
    /// from before the user's last change stays.
    pub fn keep_older_backup(&self, before: &[PathBuf]) {
        if before.is_empty() {
            return self.keep_one_backup(before);
        }
        self.backups().iter().filter(|b| !before.contains(b)).for_each(|b| drop(fs::remove_file(b)));
    }

    /// Removes a native `[includeIf "<condition>"]` section outside the
    /// block (after adopting it), using `git config --remove-section`.
    /// The caller makes the backup.
    ///
    /// git counts comment lines that follow a section as part of it and
    /// removes them too, which would take `# >>> hanko >>>` with it when the
    /// block sits right below the section. So git works on a copy in which
    /// the block is a one-line placeholder section (git stops at a section
    /// header); the block goes back in unchanged and the result is written
    /// atomically. Comments of the user below the section stay the same way.
    pub fn remove_native_section(&self, condition: &str) -> Result<(), String> {
        let content = self.read_gitconfig()?.unwrap_or_default();
        let matches: Vec<_> = native::parse_rules(&content).into_iter().filter(|r| r.condition == condition).collect();
        if matches.len() != 1 || matches[0].managed {
            return Err(format!("There is not exactly one rule {condition:?} outside the hanko block"));
        }
        let target = self.gitconfig_target();
        let (masked, block) = mask_block(&content);
        let line = native::parse_rules(&masked).iter().find(|r| r.condition == condition).map_or(1, |r| r.line);
        let copy = ScratchFile::create(&mark_rule_end(&masked, line))?;
        let git = paths::resolve_bin("git")?;
        // `[includeif …]` works as well, but git removes only what is spelled the same.
        let header = content.lines().nth(matches[0].line - 1).unwrap_or_default().trim_start().trim_start_matches('[').trim_start();
        let keyword = header.get(.."includeIf".len()).filter(|k| k.eq_ignore_ascii_case("includeIf")).unwrap_or("includeIf");
        let section = format!("{keyword}.{condition}");
        let out = proc::run(
            &git,
            &["config", "--file", &copy.0.to_string_lossy(), "--remove-section", &section],
            None,
            proc::GIT_TIMEOUT,
        )?;
        if !out.success() {
            return Err(format!("Could not remove the rule from ~/.gitconfig: {}", out.combined()));
        }
        let edited = fs::read_to_string(&copy.0).map_err(|e| format!("Could not read the working copy of ~/.gitconfig: {e}"))?;
        let new = unmask_block(&edited.replacen(RULE_END, "", 1), block.as_deref())?;
        fsutil::write_atomic(&target, new.as_bytes())
    }

    /// Changes `[user]` in `~/.gitconfig` (the identity outside all rules).
    /// `backup` gets the backup as soon as it exists: if a later step fails, the caller puts the file back.
    pub fn set_global_identity(&self, name: &str, email: &str, backup: &mut Option<PathBuf>) -> Result<(), String> {
        let target = self.gitconfig_target();
        let content = self.read_gitconfig()?.unwrap_or_default();
        // Also finds a damaged block, before anything is written.
        let settled = self.block_below_settings(&content)? == content;
        let values = if target.exists() { native::read_file_values(&target)? } else { Default::default() };
        let current = native::identity_of(&values);
        let mut changes: Vec<(&str, Option<String>)> = vec![];
        if current.name.as_deref() != Some(name) {
            changes.push(("user.name", Some(name.to_string())));
        }
        if current.email.as_deref() != Some(email) {
            changes.push(("user.email", Some(email.to_string())));
        }
        if changes.is_empty() && settled {
            return Ok(());
        }
        *backup = if target.exists() { Some(self.backup()?) } else { None };
        // git puts what is new into the last `[user]`, or at the end of the file. Below a rule it
        // would override that, so then it gets a section of its own above them.
        let sections = sections(&content);
        let last_user = sections.iter().rfind(|s| s.name == "user" && s.sub.is_none());
        if let Some(at) = above_rules(&sections, &self.home).filter(|at| last_user.is_none_or(|s| s.start >= *at)) {
            let (new, old): (Vec<_>, Vec<_>) = changes.into_iter().partition(|(key, _)| !values.contains_key(*key));
            changes = old;
            if !new.is_empty() {
                let at = at.max(if content.starts_with(BOM) { BOM.len_utf8() } else { 0 });
                let set: String = new.iter().map(|(k, v)| format!("\t{} = {}\n", &k[5..], quote(v.as_deref().unwrap_or_default()))).collect();
                fsutil::write_atomic(&target, format!("{}[user]\n{set}{}", &content[..at], &content[at..]).as_bytes())?;
            }
        }
        git_set(&target, &changes)?;
        let content = self.read_gitconfig()?.unwrap_or_default();
        let new = self.block_below_settings(&content)?;
        if new != content {
            fsutil::write_atomic(&target, new.as_bytes())?;
        }
        Ok(())
    }

    /// `~/.gitconfig.bak-<timestamp>` in the home folder.
    pub fn backup(&self) -> Result<PathBuf, String> {
        backup_file(&self.gitconfig())
    }
}

/// `cmd` with `key` instead of its own key, all other options kept. `None` if it is not a plain
/// `ssh` call, or if quotes make it unclear where the old key ends.
fn with_ssh_key(cmd: &str, key: &str) -> Option<String> {
    let mut rest = cmd.split_whitespace();
    let ssh = rest.next().unwrap_or("ssh");
    let quoted_key = cmd.split_whitespace().zip(cmd.split_whitespace().skip(1)).any(|(a, b)| a == "-i" && b.starts_with(['"', '\'']) || a.starts_with("-i\"") || a.starts_with("-i'"));
    if !(ssh == "ssh" || ssh.ends_with("/ssh")) || ssh.contains(['"', '\'', '=']) || quoted_key {
        return None;
    }
    let kept = strip_ssh_key(cmd).unwrap_or_default();
    let options: String = kept.split_whitespace().skip(1).map(|o| format!(" {o}")).collect();
    Some(format!("{ssh} -i {key} -o IdentitiesOnly=yes{options}"))
}

/// `core.sshCommand` without its `-i <key>` and `-o IdentitiesOnly=yes`.
/// `None` when nothing but `ssh` is left, so the setting can be removed.
fn strip_ssh_key(cmd: &str) -> Option<String> {
    let mut kept = vec![];
    let mut it = cmd.split_whitespace().peekable();
    while let Some(tok) = it.next() {
        match tok {
            "-i" => {
                it.next();
            }
            "-o" if it.peek().is_some_and(|o| o.eq_ignore_ascii_case("IdentitiesOnly=yes")) => {
                it.next();
            }
            t if t.strip_prefix("-i").is_some_and(|r| !r.is_empty() && !r.starts_with('-')) => {}
            t if t.strip_prefix("-o").is_some_and(|o| o.eq_ignore_ascii_case("IdentitiesOnly=yes")) => {}
            t => kept.push(t),
        }
    }
    (kept.len() > 1 || kept.first().is_some_and(|t| *t != "ssh")).then(|| kept.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without any links.
    fn home() -> &'static Path {
        Path::new("/nowhere")
    }

    fn entry(d: &str, n: &str) -> (String, String) {
        (d.into(), format!("~/.gitconfig-{n}"))
    }

    #[test]
    fn appends_block_and_keeps_rest() {
        let orig = "[user]\n\tname = X\n";
        let out = update_block(orig, &[entry("~/code/u/", "u")], home()).unwrap();
        assert!(out.starts_with(orig));
        assert_eq!(
            &out[orig.len()..],
            "# >>> hanko >>>\n[includeIf \"gitdir:~/code/u/\"]\n    path = ~/.gitconfig-u\n# <<< hanko <<<\n"
        );
    }

    #[test]
    fn replaces_block_in_the_middle_byte_identical() {
        let before = "[user]\n\tname = X\n\n";
        let after = "\n[alias]\n\tco = checkout\n";
        let orig = format!("{before}{}{after}", render_block(&[entry("~/a/", "a")], home()));
        let out = update_block(&orig, &[entry("~/a/", "a"), entry("~/b/", "b")], home()).unwrap();
        assert!(out.starts_with(before));
        assert!(out.ends_with(after));
        assert!(out.contains("gitdir:~/b/"));
        // Removing all entries removes the block, restoring the original bytes.
        assert_eq!(update_block(&out, &[], home()).unwrap(), format!("{before}{after}"));
    }

    #[test]
    fn roundtrip_restores_original() {
        for orig in ["", "[user]\n\tname = X\n", "[user]\n\tname = X", "a\r\nb\r\n"] {
            let added = update_block(orig, &[entry("~/x/", "x")], home()).unwrap();
            let removed = update_block(&added, &[], home()).unwrap();
            let expected = if !orig.is_empty() && !orig.ends_with('\n') {
                format!("{orig}\n")
            } else {
                orig.to_string()
            };
            assert_eq!(removed, expected, "orig={orig:?}");
        }
    }

    #[test]
    fn nested_dirs_more_specific_last() {
        let b = render_block(&[entry("~/code/u/sub/", "sub"), entry("~/code/u/", "u")], home());
        assert!(b.find("~/code/u/\"").unwrap() < b.find("~/code/u/sub/").unwrap());
    }

    /// The real path of the inner folder can be the shorter one, and the other way round.
    #[test]
    fn nested_dirs_through_links_more_specific_last() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("d/acme")).unwrap();
        fs::create_dir_all(tmp.path().join("external-disk/code/client")).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("d"), tmp.path().join("clients")).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("external-disk/code"), tmp.path().join("code")).unwrap();
        // The last pair: only right after `cd` is the first one inside the other.
        for (inner, outer) in [("~/d/acme/", "~/clients/"), ("~/code/client/", "~/external-disk/code/"), ("~/external-disk/code/client/", "~/code/"), ("~/clients/", "~/")] {
            for entries in [[entry(inner, "i"), entry(outer, "o")], [entry(outer, "o"), entry(inner, "i")]] {
                let dirs: Vec<_> = in_order(&entries, tmp.path()).into_iter().map(|(d, _)| d).collect();
                assert_eq!(dirs, [outer, inner]);
            }
        }
    }

    #[test]
    fn rejects_broken_markers() {
        assert!(update_block(&format!("{BEGIN}\nfoo\n"), &[], home()).unwrap_err().contains(END));
        assert!(update_block(&format!("{END}\n"), &[], home()).unwrap_err().contains(BEGIN));
        let two = format!("{0}{0}", render_block(&[entry("~/a/", "a")], home()));
        assert!(update_block(&two, &[], home()).is_err());
    }

    #[test]
    fn renders_profile() {
        let p = Profile {
            id: "1".into(),
            name: "u".into(),
            directory: "~/code/u/".into(),
            git_user_name: "Max \"M\" Muster".into(),
            git_user_email: "t@example.org".into(),
            ssh_key_path: Some("~/.ssh/id_u".into()),
            forge: None,
            forge_host: None,
            config_file: None,
            linked: vec![],
        };
        let s = render_profile_config(&p);
        assert!(s.contains("\tname = \"Max \\\"M\\\" Muster\"\n"));
        assert!(s.contains("\temail = \"t@example.org\"\n"));
        assert!(s.contains("sshCommand = ssh -i ~/.ssh/id_u -o IdentitiesOnly=yes\n"));
    }

    fn profile(name: &str, dir: &str, config_file: Option<&str>) -> Profile {
        Profile {
            id: "1".into(),
            name: name.into(),
            directory: dir.into(),
            git_user_name: "U".into(),
            git_user_email: "u@example.org".into(),
            ssh_key_path: None,
            forge: None,
            forge_host: None,
            config_file: config_file.map(str::to_string),
            linked: vec![],
        }
    }

    fn git(home: &Path, args: &[&str]) -> String {
        let git = crate::paths::resolve_bin("git").unwrap();
        let out = std::process::Command::new(git)
            .env("HOME", home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn special_characters_in_a_folder_survive_a_rewrite() {
        let dir = r#"~/a "b" \c/"#;
        let block = render_block(&[entry(dir, "x")], home());
        let rules = native::parse_rules(&block);
        assert_eq!(rules.len(), 1, "{block}");
        assert_eq!(rules[0].condition, format!("gitdir:{dir}"));
        assert_eq!(render_block(&[(rules[0].condition["gitdir:".len()..].to_string(), rules[0].paths[0].clone())], home()), block);
    }

    #[test]
    fn write_block_with_backup_and_real_git() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().to_path_buf();
        let original = "[user]\n\tname = Global\n\temail = global@example.org\n[alias]\n\tst = status\n";
        fs::write(home.join(".gitconfig"), original).unwrap();
        let g = GitConfigPaths { https: home.join("data/https/folders"), home: home.clone() };
        let p = profile("u", "~/code/u/", None);
        g.write_identity(&p, None).unwrap();
        let entries = vec![(p.directory.clone(), p.include_path())];
        let backup = g.write_block(&entries).unwrap().expect("backup");
        assert_eq!(fs::read_to_string(&backup).unwrap(), original);
        assert!(fs::read_to_string(home.join(".gitconfig")).unwrap().starts_with(original));
        assert_eq!(g.block_entries().unwrap(), entries);
        assert!(GitConfigPaths::is_applied_in(&entries, &p));

        // Real git resolves the includeIf with `~/` against HOME.
        let repo = home.join("code/u/repo");
        let other = home.join("other/repo");
        for r in [&repo, &other] {
            fs::create_dir_all(r).unwrap();
            git(&home, &["init", "-q", &r.to_string_lossy()]);
        }
        assert_eq!(git(&home, &["-C", &repo.to_string_lossy(), "config", "user.email"]), "u@example.org");
        assert_eq!(git(&home, &["-C", &other.to_string_lossy(), "config", "user.email"]), "global@example.org");

        // Unchanged -> no rewrite, no extra backup.
        assert!(g.write_block(&entries).unwrap().is_none());

        // Removing restores the original bytes.
        g.remove_managed_file(&p).unwrap();
        assert!(!home.join(".gitconfig-u").exists());
        g.write_block(&[]).unwrap();
        assert_eq!(fs::read_to_string(home.join(".gitconfig")).unwrap(), original);
    }

    /// An adopted file keeps its own sshCommand: same key in another spelling is no change,
    /// a new key only replaces the key.
    #[test]
    fn adopted_ssh_command_keeps_its_options() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let file = home.join("work");
        let h = home.display();
        fs::write(&file, format!("[user]\n\tname = U\n\temail = u@example.org\n[core]\n\tsshCommand = ssh -i {h}/.ssh/id_work -o ProxyJump=bastion\n")).unwrap();
        let g = GitConfigPaths { https: home.join("data/https/folders"), home: home.to_path_buf() };
        let mut p = profile("work", "~/w/", Some("~/work"));
        p.ssh_key_path = Some("~/.ssh/id_work".into());
        assert_eq!(g.write_identity(&p, None).unwrap(), None, "same key, nothing written");
        p.ssh_key_path = Some("~/.ssh/id_new".into());
        g.write_identity(&p, None).unwrap().expect("backup");
        let cmd = native::identity_of(&native::read_file_values(&file).unwrap()).ssh_command.unwrap();
        assert_eq!(cmd, "ssh -i ~/.ssh/id_new -o ProxyJump=bastion");

        // Clearing the key keeps the other options.
        p.ssh_key_path = None;
        g.write_identity(&p, None).unwrap().expect("backup");
        let cmd = native::identity_of(&native::read_file_values(&file).unwrap()).ssh_command.unwrap();
        assert_eq!(cmd, "ssh -o ProxyJump=bastion");
    }

    #[test]
    fn strip_ssh_key_keeps_only_custom_options() {
        assert_eq!(strip_ssh_key("ssh -i ~/.ssh/k -o IdentitiesOnly=yes"), None);
        assert_eq!(strip_ssh_key("ssh -i~/.ssh/k"), None);
        assert_eq!(strip_ssh_key("ssh -i ~/.ssh/k -p 2222 -oIdentitiesOnly=yes").as_deref(), Some("ssh -p 2222"));
        assert_eq!(strip_ssh_key("ssh -F ~/.ssh/cfg -i ~/.ssh/k").as_deref(), Some("ssh -F ~/.ssh/cfg"));
    }

    #[test]
    fn with_ssh_key_keeps_the_users_options() {
        let with = |cmd: &str| with_ssh_key(cmd, "~/k");
        assert_eq!(with("").as_deref(), Some("ssh -i ~/k -o IdentitiesOnly=yes"));
        assert_eq!(with("ssh -p 22 -o StrictHostKeyChecking=yes").as_deref(), Some("ssh -i ~/k -o IdentitiesOnly=yes -p 22 -o StrictHostKeyChecking=yes"));
        assert_eq!(with("/usr/bin/ssh -i a -F a.cfg").as_deref(), Some("/usr/bin/ssh -i ~/k -o IdentitiesOnly=yes -F a.cfg"));
        for unclear in ["my-wrapper -x", "A=1 ssh -p 22", "ssh -i \"a b\" -p 22", "ssh -p 22 -i'a b'"] {
            assert_eq!(with(unclear), None, "{unclear}");
        }
    }

    #[test]
    fn refuses_to_overwrite_foreign_profile_file() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join(".gitconfig-u"), "[user]\n\tname = mine\n").unwrap();
        let g = GitConfigPaths { https: tmp.path().join("data/https/folders"), home: tmp.path().to_path_buf() };
        assert!(g.write_identity(&profile("u", "~/u/", None), None).is_err());
    }

    #[test]
    fn release_all_removes_block_and_keeps_adopted_rules() {
        let content = format!(
            "[user]\n    name = A\n{BEGIN}\n[includeIf \"gitdir:~/a/\"]\n    path = ~/.gitconfig-a\n[includeIf \"gitdir:~/k/\"]\n    path = ~/.config/git/k\n{END}\n[alias]\n    st = status\n"
        );
        let entries = [("~/a/".to_string(), "~/.gitconfig-a".to_string()), ("~/k/".to_string(), "~/.config/git/k".to_string())];
        let out = release_all_in(&content, &entries, &[("~/k/".into(), "~/.config/git/k".into())], home()).unwrap();
        assert_eq!(out, "[user]\n    name = A\n[includeIf \"gitdir:~/k/\"]\n    path = ~/.config/git/k\n[alias]\n    st = status\n");
        // Nothing adopted: only the block goes.
        let out = release_all_in(&content, &entries, &[], home()).unwrap();
        assert_eq!(out, "[user]\n    name = A\n[alias]\n    st = status\n");
    }

    #[test]
    fn release_puts_rule_back_above_the_block() {
        let content = format!(
            "[user]\n    name = A\n{BEGIN}\n[includeIf \"gitdir:~/a/\"]\n    path = ~/.gitconfig-a\n[includeIf \"gitdir:~/k/\"]\n    path = ~/.config/git/k\n{END}\n"
        );
        let out = release_in(&content, &[("~/a/".into(), "~/.gitconfig-a".into())], "~/k/", "~/.config/git/k", Place::Above, home()).unwrap();
        let native_at = out.find("[includeIf \"gitdir:~/k/\"]").unwrap();
        assert!(native_at < out.find(BEGIN).unwrap(), "{out}");
        assert_eq!(out.matches("gitdir:~/k/").count(), 1, "{out}");
        let rules = native::parse_rules(&out);
        assert!(rules.iter().any(|r| r.condition == "gitdir:~/k/" && !r.managed), "{out}");
        // Last folder in the block: the block disappears, the rule stays.
        let out = release_in(&content, &[], "~/k/", "~/.config/git/k", Place::Above, home()).unwrap();
        assert!(!out.contains(BEGIN), "{out}");
        assert!(out.ends_with("[includeIf \"gitdir:~/k/\"]\n    path = ~/.config/git/k\n"), "{out}");
    }

    #[test]
    fn adopt_native_rule_and_edit_native_file() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().to_path_buf();
        fs::create_dir_all(home.join(".config/git")).unwrap();
        let native_file = "# my work identity\n[user]\n\tname = U\n\temail = old@example.org\n\tsigningkey = ~/.ssh/k.pub\n[gpg]\n\tformat = ssh\n";
        fs::write(home.join(".config/git/w"), native_file).unwrap();
        let cfg = format!(
            "[user]\n\temail = global@example.org\n\n[includeIf \"gitdir:{h}/code/w/\"]\n\tpath = {h}/.config/git/w\n\n[alias]\n\tst = status\n",
            h = home.display()
        );
        fs::write(home.join(".gitconfig"), &cfg).unwrap();
        let g = GitConfigPaths { https: home.join("data/https/folders"), home: home.clone() };

        let condition = format!("gitdir:{}/code/w/", home.display());
        g.backup().unwrap();
        g.remove_native_section(&condition).unwrap();
        let after = fs::read_to_string(home.join(".gitconfig")).unwrap();
        assert!(!after.contains("includeIf"), "{after}");
        assert!(after.contains("[alias]") && after.contains("global@example.org"));

        let mut p = profile("w", "~/code/w/", Some("~/.config/git/w"));
        p.git_user_email = "old@example.org".into();
        // Nothing differs -> no write, no backup.
        assert!(g.write_identity(&p, None).unwrap().is_none());
        g.write_block(&[(p.directory.clone(), p.include_path())]).unwrap();

        p.git_user_email = "new@example.org".into();
        p.ssh_key_path = Some("~/.ssh/id_w".into());
        let backup = g.write_identity(&p, None).unwrap().expect("backup of native file");
        assert_eq!(fs::read_to_string(backup).unwrap(), native_file);
        let edited = fs::read_to_string(home.join(".config/git/w")).unwrap();
        assert!(edited.contains("# my work identity") && edited.contains("signingkey") && edited.contains("[gpg]"), "{edited}");
        assert!(edited.contains("new@example.org") && edited.contains("ssh -i ~/.ssh/id_w -o IdentitiesOnly=yes"));

        let repo = home.join("code/w/r");
        fs::create_dir_all(&repo).unwrap();
        git(&home, &["init", "-q", &repo.to_string_lossy()]);
        assert_eq!(git(&home, &["-C", &repo.to_string_lossy(), "config", "user.email"]), "new@example.org");

        // Deleting the profile never deletes the native file.
        g.remove_managed_file(&p).unwrap();
        assert!(home.join(".config/git/w").exists());

        // Global identity edit keeps the rest of the file.
        let set = || {
            let mut backup = None;
            g.set_global_identity("G", "g@example.org", &mut backup).map(|()| backup)
        };
        let b = set().unwrap();
        assert!(b.is_some());
        let s = fs::read_to_string(home.join(".gitconfig")).unwrap();
        assert!(s.contains("g@example.org") && s.contains("[alias]") && s.contains(BEGIN));
        assert!(set().unwrap().is_none());
    }

    /// git removes comments that follow a section together with it; the
    /// block's start marker directly below the adopted rule must survive.
    #[test]
    fn removing_a_rule_right_above_the_block_keeps_the_block() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().to_path_buf();
        let block = format!("{BEGIN}\n[includeIf \"gitdir:~/e/\"]\n    path = ~/.config/git/e\n{END}\n");
        let cfg = format!(
            "[user]\n\tname = U\n\n[includeIf \"gitdir:{h}/u/\"]\n\tpath = {h}/.config/git/u\n\n[includeIf \"gitdir:{h}/g/\"]\n\tpath = {h}/.config/git/g\n{block}",
            h = home.display()
        );
        fs::write(home.join(".gitconfig"), &cfg).unwrap();
        let g = GitConfigPaths { https: home.join("data/https/folders"), home: home.clone() };

        g.remove_native_section(&format!("gitdir:{}/g/", home.display())).unwrap();
        let after = fs::read_to_string(home.join(".gitconfig")).unwrap();
        assert!(!after.contains("/g/"), "{after}");
        assert!(after.contains("/u/") && after.ends_with(&block), "{after}");
        assert!(g.has_block().unwrap());
        assert!(!after.contains("placeholder"), "{after}");

        // No block at all: plain removal.
        fs::write(home.join(".gitconfig"), "[includeIf \"gitdir:~/x/\"]\n\tpath = ~/x\n# note\n").unwrap();
        g.remove_native_section("gitdir:~/x/").unwrap();
        assert_eq!(fs::read_to_string(home.join(".gitconfig")).unwrap(), "# note\n");

        // Comments below a rule belong to the next one, and those inside go with it.
        let rest = "\n# --- B, ask Tom ---\n[includeIf \"gitdir:~/b/\"]\n\tpath = ~/b\n";
        for rule in ["\tpath = ~/a\n", "\t# why\n\n\tpath = \\\n~/a ; c\n", " path = ~/a\n"] {
            let open = if rule.starts_with(' ') { "" } else { "\n" };
            fs::write(home.join(".gitconfig"), format!("# A\n[includeIf \"gitdir:~/a/\"]{open}{rule}{rest}")).unwrap();
            g.remove_native_section("gitdir:~/a/").unwrap();
            assert_eq!(fs::read_to_string(home.join(".gitconfig")).unwrap(), format!("# A\n{rest}"), "{rule:?}");
        }
    }

    #[test]
    fn unmask_refuses_a_lost_placeholder() {
        let (masked, block) = mask_block(&format!("[a]\n{BEGIN}\n{END}\n"));
        assert_eq!(masked, format!("[a]\n{BLOCK_PLACEHOLDER}"));
        assert!(unmask_block("[a]\n", block.as_deref()).is_err());
        assert_eq!(unmask_block(&masked, block.as_deref()).unwrap(), format!("[a]\n{BEGIN}\n{END}\n"));
    }

    #[test]
    fn legacy_block_is_recognised_and_renamed_on_write() {
        let old = "[user]\n\tname = G\n# >>> git-identity-manager >>>\n[includeIf \"gitdir:~/code/u/\"]\n    path = ~/.gitconfig-u\n# <<< git-identity-manager <<<\n[alias]\n\tst = status\n";
        // Same entries: nothing changes in meaning, but the markers get the new name in place.
        let entries = vec![("~/code/u/".to_string(), "~/.gitconfig-u".to_string())];
        let new = update_block(old, &entries, home()).unwrap();
        assert_eq!(
            new,
            "[user]\n\tname = G\n# >>> hanko >>>\n[includeIf \"gitdir:~/code/u/\"]\n    path = ~/.gitconfig-u\n# <<< hanko <<<\n[alias]\n\tst = status\n"
        );
        // A file with both an old and a new block is ambiguous and refused.
        assert!(update_block(&format!("{new}{old}"), &entries, home()).is_err());
    }

    #[test]
    fn legacy_header_still_counts_as_managed() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join(".gitconfig-u");
        fs::write(&f, "# Managed by git-identity-manager (profile \"u\"). Changes here are overwritten.\n[user]\n").unwrap();
        assert!(GitConfigPaths::is_managed_file(&f));
        fs::write(&f, "[user]\n\tname = mine\n").unwrap();
        assert!(!GitConfigPaths::is_managed_file(&f));
    }
}
