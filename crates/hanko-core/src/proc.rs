//! Running external tools with a timeout and optional stdin.
//!
//! Secrets are only ever passed through stdin, never as arguments, and the
//! command line is never logged.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// Most a tool may print per stream. A server decides how much ssh and curl pass on.
const MAX_OUTPUT: usize = 4 << 20;
/// How long to wait for the rest of the output once the tool itself has ended. A helper it
/// started (ssh's ProxyCommand) may keep the pipe open for as long as it likes.
const GRACE: Duration = Duration::from_secs(2);
/// For git on local files. That takes milliseconds, but macOS sometimes stalls a program for
/// about ten seconds before it starts.
pub const GIT_TIMEOUT: Duration = Duration::from_secs(30);

pub struct Output {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

impl Output {
    pub fn success(&self) -> bool {
        self.code == Some(0) && !self.timed_out
    }
    /// stdout + stderr, ANSI-stripped and trimmed. Says so if the tool was stopped without a word.
    pub fn combined(&self) -> String {
        let mut s = strip_ansi(&self.stdout);
        let err = strip_ansi(&self.stderr);
        if !s.trim().is_empty() && !err.trim().is_empty() {
            s.push('\n');
        }
        s.push_str(&err);
        if self.timed_out && s.trim().is_empty() {
            return "timed out".into();
        }
        s.trim().to_string()
    }
}

pub fn run(bin: &Path, args: &[&str], stdin: Option<&[u8]>, timeout: Duration) -> Result<Output, String> {
    run_env(bin, args, stdin, timeout, &[])
}

/// Extra environment for one call: `Some` sets a variable, `None` removes it.
pub type Env = Vec<(&'static str, Option<std::ffi::OsString>)>;

/// Runs in `/`, so paths in `args` must be absolute: glab also reads `.git/glab-cli/config.yml` of
/// the repo it is started in, and an unpacked archive could name a server for the token there.
pub fn run_env(
    bin: &Path,
    args: &[&str],
    stdin: Option<&[u8]>,
    timeout: Duration,
    env: &[(&'static str, Option<std::ffi::OsString>)],
) -> Result<Output, String> {
    let name = bin.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .current_dir("/")
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Plain, non-interactive output.
        .env("NO_COLOR", "1")
        .env("GLAB_NO_PROMPT", "1")
        .env("GLAB_CHECK_UPDATE", "false")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_SPINNER_DISABLED", "1")
        .env("TERM", "dumb")
        // GUI apps get a minimal PATH; give child tools (git -> ssh) a sane one.
        .env("PATH", "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin");
    // Token env vars would override the stored credentials and make the
    // status misleading; the app only works with keychain-stored logins.
    for var in crate::glab::VARIABLES.iter().chain(&crate::gh::VARIABLES) {
        cmd.env_remove(var);
    }
    for (k, v) in env {
        match v {
            Some(v) => cmd.env(k, v),
            None => cmd.env_remove(k),
        };
    }
    let mut child = cmd.spawn().map_err(|e| format!("Could not start {name}: {e}"))?;

    if let Some(data) = stdin {
        let mut pipe = child.stdin.take().expect("stdin is piped");
        // Write and close stdin so the tool sees EOF.
        if let Err(e) = pipe.write_all(data) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{name}: could not write to stdin: {e}"));
        }
    }

    let out_reader = Reader::start(child.stdout.take().expect("stdout is piped"));
    let err_reader = Reader::start(child.stderr.take().expect("stderr is piped"));
    let too_much = || out_reader.too_much() || err_reader.too_much();

    let start = Instant::now();
    let mut timed_out = false;
    // Most calls are git and done within milliseconds.
    let mut pause = Duration::from_millis(1);
    let status = loop {
        match child.try_wait().map_err(|e| format!("{name}: {e}"))? {
            Some(status) => break Some(status),
            None if too_much() => {
                let _ = child.kill();
                break child.wait().ok();
            }
            None if start.elapsed() >= timeout => {
                timed_out = true;
                break stop(&mut child);
            }
            None => {
                std::thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_millis(25));
            }
        }
    };

    let deadline = Instant::now() + GRACE;
    let (stdout, stderr) = (out_reader.finish(deadline), err_reader.finish(deadline));
    match (stdout, stderr) {
        // Apple's stand-in for git, with the exit code of "not set".
        (Some(_), Some(stderr)) if name == "git" && ["xcrun: error", "xcode-select: "].iter().any(|s| stderr.starts_with(s)) => {
            Err(format!("Git does not work on this Mac: the Command Line Tools are missing\nInstall them with `xcode-select --install`. A macOS update can remove them.{}{}", crate::forge::DETAILS, stderr.trim()))
        }
        (Some(stdout), Some(stderr)) => Ok(Output { code: status.and_then(|s| s.code()), stdout, stderr, timed_out }),
        _ => Err(format!("{name}: stopped after more than {} MB of output", MAX_OUTPUT >> 20)),
    }
}

/// Asks the tool to end, so it can still say what it knows, and ends it if it does not listen.
/// It has an exit code only in the first case.
fn stop(child: &mut std::process::Child) -> Option<std::process::ExitStatus> {
    let asked = Command::new("/bin/kill").args(["-TERM", &child.id().to_string()]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    let start = Instant::now();
    while asked.is_ok() && start.elapsed() < Duration::from_secs(1) {
        if let Ok(Some(status)) = child.try_wait() {
            return Some(status);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = child.kill();
    child.wait().ok()
}

/// Calls `f` for every item, up to eight at the same time, and returns the results in order. For
/// calls of a tool per file or repo: there can be hundreds.
pub fn for_each<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let (f, size) = (&f, items.len().div_ceil(8).max(1));
    std::thread::scope(|s| {
        let jobs: Vec<_> = items.chunks(size).map(|part| s.spawn(move || part.iter().map(f).collect::<Vec<_>>())).collect();
        jobs.into_iter().flat_map(|j| j.join().expect("no panic in a tool call")).collect()
    })
}

/// Collects one output stream in the background, up to [`MAX_OUTPUT`].
struct Reader {
    data: Arc<Mutex<Vec<u8>>>,
    too_much: Arc<AtomicBool>,
    done: mpsc::Receiver<()>,
}

impl Reader {
    fn start(mut pipe: impl Read + Send + 'static) -> Self {
        let (data, too_much) = (Arc::new(Mutex::new(vec![])), Arc::new(AtomicBool::new(false)));
        let (tx, done) = mpsc::channel();
        let (d, t) = (data.clone(), too_much.clone());
        std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            loop {
                let n = match pipe.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                };
                let mut d: std::sync::MutexGuard<Vec<u8>> = d.lock().unwrap_or_else(|e| e.into_inner());
                if d.len() + n > MAX_OUTPUT {
                    // Leaving closes the pipe, so the tool cannot go on writing.
                    t.store(true, Ordering::Relaxed);
                    break;
                }
                d.extend_from_slice(&chunk[..n]);
            }
            // May have held a token.
            crate::forge::wipe_bytes(&mut chunk);
            let _ = tx.send(());
        });
        Reader { data, too_much, done }
    }

    fn too_much(&self) -> bool {
        self.too_much.load(Ordering::Relaxed)
    }

    /// What has arrived by the end of the stream or by `deadline`; `None` if it was too much.
    fn finish(self, deadline: Instant) -> Option<String> {
        let _ = self.done.recv_timeout(deadline.saturating_duration_since(Instant::now()));
        if self.too_much() {
            return None;
        }
        let bytes = std::mem::take(&mut *self.data.lock().unwrap_or_else(|e| e.into_inner()));
        // One bad byte (a server's banner in Latin-1) must not cost the rest.
        Some(String::from_utf8(bytes).unwrap_or_else(|e| {
            let mut bytes = e.into_bytes();
            let text = String::from_utf8_lossy(&bytes).into_owned();
            crate::forge::wipe_bytes(&mut bytes);
            text
        }))
    }
}

/// [`strip_ansi`] on one line: no line break that could pass for a line of hanko's own.
pub fn one_line(s: &str) -> String {
    strip_ansi(s).replace(['\n', '\t'], " ")
}

/// Foreign text quoted in a sentence of hanko's own: one line without padding, at most `max`
/// characters, so it can neither flood the output nor wrap into something like a line of its own.
pub fn short(s: &str, max: usize) -> String {
    let line = one_line(s).split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}

/// Text from a server or another tool, safe to print in a terminal: no colour codes and no
/// other control characters (a raw ESC could set the clipboard or the window title). Newlines and tabs
/// stay. Invisible characters become visible, as `<U+200B>`: an address could look like another one.
pub fn strip_ansi(s: &str) -> String {
    // First what is not shown at all: otherwise it could split a word that is one on the screen.
    let mut shown = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.next_if_eq(&'[').is_some() {
            // Up to its last character. Anything else in between is not part of it.
            while let Some(c) = chars.next_if(|c| matches!(c, ' '..='~')) {
                if c >= '@' {
                    break;
                }
            }
        } else if !c.is_control() || matches!(c, '\n' | '\t') {
            shown.push(c);
        }
    }
    let s = shown.as_str();
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    // Whether the current word is an email or an address with a user: strict there.
    let (mut words, mut strict) = (s.split(char::is_whitespace), false);
    let mut next_word = || words.next().is_some_and(|w| w.contains('@'));
    strict |= next_word();
    while let Some(c) = chars.next() {
        if c.is_whitespace() {
            strict = next_word();
        }
        if is_invisible(c) && !joins_emoji(out.chars().next_back(), c, chars.peek()) && (strict || !belongs_to_script(out.chars().next_back(), c, chars.peek())) {
            out.push_str(&format!("<U+{:04X}>", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// Characters without a shape of their own, other than control characters: joiners, soft hyphens, marks
/// for the direction of the text, fillers and variants. Unicode calls them `Default_Ignorable_Code_Point`.
/// And its two line breaks, the notes between lines, and the empty Braille pattern.
pub fn is_invisible(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}'..='\u{1160}' | '\u{17b4}'..='\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{2800}'
        | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}'
        | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}' | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
}

/// `c` belongs to an emoji such as 👩‍💻 or ❤️, so it can stay as it is.
fn joins_emoji(before: Option<char>, c: char, after: Option<&char>) -> bool {
    let is_emoji = |c: char| matches!(c, '\u{2190}'..='\u{2bff}' | '\u{1f000}'..='\u{1faff}');
    match c {
        '\u{fe0f}' => before.is_some_and(is_emoji),
        '\u{200d}' => before.is_some_and(|b| is_emoji(b) || b == '\u{fe0f}') && after.is_some_and(|a| is_emoji(*a)),
        _ => false,
    }
}

/// `c` is part of how a script or symbol is written, as in the Persian می‌خواهم, the Sinhala ශ්‍රී, 葛󠄀 or 1️⃣.
fn belongs_to_script(before: Option<char>, c: char, after: Option<&char>) -> bool {
    // Arabic to Mongolian (with the scripts of India and Southeast Asia), and the older forms of Arabic.
    let joins = |c: char| c.is_alphabetic() && matches!(c, '\u{620}'..='\u{18aa}' | '\u{fb50}'..='\u{fdff}' | '\u{fe70}'..='\u{fefc}');
    // The sign that takes the vowel away (virama) is no letter.
    let virama = |c: char| matches!(c, '\u{94d}' | '\u{9cd}' | '\u{a4d}' | '\u{acd}' | '\u{b4d}' | '\u{bcd}' | '\u{c4d}' | '\u{ccd}' | '\u{d4d}' | '\u{dca}' | '\u{1039}' | '\u{17d2}');
    let han = |c: char| matches!(c, '\u{3400}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{3ffff}');
    let Some(b) = before else { return false };
    match c {
        '\u{200c}' | '\u{200d}' => (joins(b) || virama(b)) && after.is_some_and(|a| joins(*a)),
        '\u{180b}'..='\u{180f}' => matches!(b, '\u{1820}'..='\u{18aa}'),
        '\u{fe0f}' if matches!(b, '0'..='9' | '#' | '*') => after == Some(&'\u{20e3}'),
        '\u{fe0e}' | '\u{fe0f}' => matches!(b, '©' | '®' | '‼' | '⁉' | '™' | 'ℹ' | '〰' | '〽' | '㊗' | '㊙' | '\u{2190}'..='\u{2bff}' | '\u{1f000}'..='\u{1faff}'),
        '\u{e0100}'..='\u{e01ef}' => han(b),
        // The flags of England, Scotland and Wales.
        '\u{e0020}'..='\u{e007f}' => matches!(b, '🏴' | '\u{e0020}'..='\u{e007e}'),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str, timeout: Duration) -> Result<Output, String> {
        run(Path::new("/bin/sh"), &["-c", script], None, timeout)
    }

    /// Without the Command Line Tools, `/usr/bin/git` fails with the exit code of "not set".
    #[test]
    fn a_git_that_does_not_work_is_no_missing_setting() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let git = tmp.path().join("git");
        let says = |text: &str| {
            std::fs::write(&git, format!("#!/bin/sh\necho '{text}' >&2\nexit 1\n")).unwrap();
            std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
            run(&git, &[], None, Duration::from_secs(10)).map(|o| o.code)
        };
        assert!(says("xcrun: error: invalid active developer path (/Library/Developer/CommandLineTools)").unwrap_err().contains("xcode-select --install"));
        assert_eq!(says("something else"), Ok(Some(1)));
    }

    #[test]
    fn for_each_keeps_the_order() {
        for n in [0, 1, 7, 8, 9, 100] {
            let items: Vec<usize> = (0..n).collect();
            assert_eq!(for_each(&items, |i| i * 2), items.iter().map(|i| i * 2).collect::<Vec<_>>());
        }
    }

    #[test]
    fn runs_outside_the_current_repo() {
        assert_eq!(sh("pwd; echo e >&2; exit 3", GRACE).map(|o| (o.stdout, o.stderr, o.code)), Ok(("/\n".into(), "e\n".into(), Some(3))));
    }

    /// A tool that is asked to end can still say what it knows. One that does not listen is ended.
    #[test]
    fn asks_a_slow_tool_to_end_first() {
        let short = Duration::from_millis(300);
        let out = sh("trap 'echo known; exit 1' TERM; sleep 20 >/dev/null 2>&1 & wait", short).unwrap();
        assert_eq!((out.stdout.as_str(), out.code, out.timed_out, out.success()), ("known\n", Some(1), true, false));
        let out = sh("trap '' TERM; exec sleep 20", short).unwrap();
        assert_eq!((out.code, out.timed_out), (None, true));
    }

    #[test]
    fn keeps_output_that_is_not_utf8() {
        let out = sh(r"printf 'f\374r alle\n'; printf 'gr\374n\nHost key verification failed.\n' >&2", GRACE).unwrap();
        assert_eq!((out.stdout.as_str(), out.stderr.as_str()), ("f\u{fffd}r alle\n", "gr\u{fffd}n\nHost key verification failed.\n"));
    }

    #[test]
    fn stops_a_tool_that_prints_without_end() {
        let start = Instant::now();
        for script in ["yes", "yes >&2"] {
            assert!(sh(script, Duration::from_secs(60)).err().unwrap().contains("more than 4 MB"));
        }
        assert!(start.elapsed() < Duration::from_secs(30));
        let size = MAX_OUTPUT;
        assert_eq!(sh(&format!("head -c {size} /dev/zero | tr '\\0' x"), Duration::from_secs(60)).unwrap().stdout.len(), size);
    }

    /// A helper that outlives the tool holds the pipes open: neither a timeout nor a normal end waits for it.
    #[test]
    fn does_not_wait_for_a_helper_with_the_pipe_open() {
        std::thread::scope(|s| {
            for (script, timed_out) in [("echo a; sleep 30 & sleep 30", true), ("echo a; sleep 30 & exit 0", false)] {
                s.spawn(move || {
                    let start = Instant::now();
                    let out = sh(script, Duration::from_secs(1)).unwrap();
                    assert_eq!((out.stdout.as_str(), out.timed_out), ("a\n", timed_out));
                    assert_eq!(out.combined(), "a");
                    assert!(start.elapsed() < Duration::from_secs(15), "{script}");
                });
            }
        });
    }

    #[test]
    fn a_silent_timeout_has_a_reason() {
        assert_eq!(sh("sleep 30", Duration::from_millis(50)).unwrap().combined(), "timed out");
    }

    #[test]
    fn quotes_foreign_text_briefly() {
        assert_eq!(short(" a\n\n  ● b\t\u{1b}[31mc ", 200), "a ● b c");
        assert_eq!((short("äöü", 3), short("äöüß", 3)), ("äöü".into(), "äöü…".into()));
    }

    #[test]
    fn strips_every_terminal_escape() {
        assert_eq!(strip_ansi("\u{1b}[31mrot\u{1b}[0m\r\n\tok ✓"), "rot\n\tok ✓");
        // Shown as `me@work.example`, but not that.
        assert_eq!(strip_ansi("me@\u{202e}elpmaxe.krow\u{202c}"), "me@<U+202E>elpmaxe.krow<U+202C>");
        for c in "\u{200b}\u{200c}\u{200d}\u{200e}\u{200f}\u{2060}\u{2066}\u{feff}\u{ad}\u{61c}\u{fe0f}\u{3164}\u{2800}\u{fff9}\u{fffb}".chars() {
            assert_eq!(strip_ansi(&format!("me@wo{c}rk")), format!("me@wo<U+{:04X}>rk", c as u32));
        }
        // In an emoji they are no secret.
        for name in ["Ann 👩\u{200d}💻", "🏳\u{fe0f}\u{200d}🌈", "❤\u{fe0f}", "👩🏽\u{200d}💻"] {
            assert_eq!(strip_ansi(name), name);
        }
        assert_eq!(strip_ansi("👩\u{200d}@x"), "👩<U+200D>@x");
        // Many scripts need them in names, but an email stays strict.
        for name in ["علی می\u{200c}خواهم", "ශ\u{dca}\u{200d}රී", "क\u{94d}\u{200d}ष", "葛\u{e0100}", "1\u{fe0f}\u{20e3}", "©\u{fe0f}", "🏴\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}"] {
            assert_eq!(strip_ansi(&format!("{name} <a@x>")), format!("{name} <a@x>"));
        }
        assert_eq!(strip_ansi("علی a@می\u{200c}خ.x"), "علی a@می<U+200C>خ.x");
        // Also if something that is not shown splits the word.
        for hidden in ["\u{1b}[ m", "\r", "\u{b}", "\u{85}", "\u{1b}[0 q"] {
            assert_eq!(strip_ansi(&format!("{hidden}a@{hidden}می\u{200c}خ.x")), "a@می<U+200C>خ.x", "{hidden:?}");
        }
        assert_eq!(strip_ansi("\u{1b}[1é\u{1b}[31"), "é");
        assert_eq!(strip_ansi("1\u{fe0f}2 wo\u{200c}rk"), "1<U+FE0F>2 wo<U+200C>rk");
        // OSC 52 (clipboard), C1 introducer, bell, backspace: nothing the terminal would act on.
        let s = strip_ansi("a\u{1b}]52;c;eA==\u{7}b\u{9b}2Jc\u{8}");
        assert!(!s.chars().any(char::is_control), "{s:?}");
    }
}
