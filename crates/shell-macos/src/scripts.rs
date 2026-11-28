//! Scripts: AppleScripts kept under an alias, and written with the help of an
//! assistant tool that is already installed (the ones Ask uses).
//!
//! They are made in Settings › Plugins › Scripts, in a conversation: each
//! message goes to the assistant with the script as it stands, and it either
//! writes the script (new, mended, or written again) or answers in words, as
//! when asked to review it. Nothing an assistant prints is run as it
//! arrives: a script is compiled, never run, before it is saved.
//! Saved scripts are files in `~/.config/rusty-spotlight/scripts`, one per
//! alias, and typing the alias in the launcher runs the file with `osascript`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

pub const KEYWORD: &str = "script";
const EXTENSION: &str = "applescript";

/// `script …`: what follows the keyword, to list the saved scripts by.
pub fn keyword(query: &str) -> Option<&str> {
    let text = query.trim();
    let (word, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    word.eq_ignore_ascii_case(KEYWORD).then(|| rest.trim())
}

// ---------------------------------------------------------------- saved scripts

#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    pub alias: String,
    pub path: PathBuf,
    /// What it does, in a line: shown under the alias wherever it is listed.
    pub description: String,
    /// Its `-- icon:` line, when it has one: see `icon`.
    pub icon: Option<String>,
    /// Its `-- card:` line, when it has one: see `card`.
    pub card: Option<String>,
    /// Its `-- return: card` line: Return keeps its card open in a window
    /// rather than running it. See `keeps`.
    pub keep: bool,
}

pub fn folder() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join(".config/rusty-spotlight/scripts"))
}

/// The saved scripts, by alias.
pub fn list() -> Vec<Saved> {
    folder().map(|f| list_in(&f)).unwrap_or_default()
}

fn list_in(folder: &Path) -> Vec<Saved> {
    let Ok(entries) = std::fs::read_dir(folder) else { return Vec::new() };
    let mut saved: Vec<Saved> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == EXTENSION))
        .filter_map(|path| {
            let alias = alias(path.file_stem()?.to_str()?)?;
            let code = std::fs::read_to_string(&path).unwrap_or_default();
            Some(Saved { alias, path, description: description(&code), icon: icon(&code), card: card(&code), keep: keeps(&code) })
        })
        .collect();
    saved.sort_by(|a, b| a.alias.cmp(&b.alias));
    saved
}

/// What a script does, in a line: its opening comment (`-- Opens the
/// mail digest`), which is where the assistant is asked to say it. A
/// script without one is described by its first line that does something.
pub fn description(code: &str) -> String {
    let mut lines = code.lines().map(str::trim).filter(|l| !l.is_empty() && !is_tag(l));
    let first = lines.clone().next().unwrap_or("");
    if let Some(comment) = first.strip_prefix("--").or_else(|| first.strip_prefix('#')) {
        let comment = comment.trim_start_matches(['-', '#', '!']).trim();
        if !comment.is_empty() {
            return comment.to_string();
        }
    }
    let scaffolding = |l: &str| {
        let l = l.to_lowercase();
        l.starts_with("--") || l.starts_with('#') || l.starts_with("on run") || l.starts_with("use ") || l.starts_with("end")
    };
    lines.find(|l| !scaffolding(l)).unwrap_or(first).to_string()
}

/// The value of a `-- <key>: …` comment line, `key` being `icon`, `card` or
/// `return`.
fn tag_line<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let comment = line.trim().strip_prefix("--")?.trim();
    let n = key.len();
    let named = comment.get(..n).is_some_and(|k| k.eq_ignore_ascii_case(key)) && comment[n..].starts_with(':');
    let value = named.then(|| comment[n + 1..].trim())?;
    (!value.is_empty()).then_some(value)
}

/// Whether a comment line sets something rather than describing the script.
fn is_tag(line: &str) -> bool {
    ["icon", "card", "return"].iter().any(|key| tag_line(line, key).is_some())
}

fn tag(code: &str, key: &str) -> Option<String> {
    code.lines().map(str::trim).filter(|l| !l.is_empty()).take_while(|l| l.starts_with("--")).find_map(|l| tag_line(l, key)).map(str::to_string)
}

/// The icon a script asks for, in a comment among its opening ones:
/// `-- icon: Google Chrome` (that app's icon), `-- icon: creditcard` (an
/// SF Symbol), or `-- icon: ~/Pictures/digest.png` (a picture).
pub fn icon(code: &str) -> Option<String> {
    tag(code, "icon")
}

/// Where a script's card comes from, from `-- card: https://…` (an
/// address) or `-- card: disk.sh` (a card program) among its opening
/// comments: see `cards`.
pub fn card(code: &str) -> Option<String> {
    tag(code, "card")
}

/// What an `icon:` value names.
#[derive(Debug, PartialEq)]
pub enum Icon {
    /// An app, whose icon is used, or a picture file.
    File(PathBuf),
    /// An SF Symbol, if there is one by that name.
    Symbol(String),
}

pub fn icon_named(value: &str) -> Icon {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    if let Some(rest) = value.strip_prefix("~/") {
        return Icon::File(home.join(rest));
    }
    if value.starts_with('/') {
        return Icon::File(PathBuf::from(value));
    }
    let app = format!("{}.app", value.trim_end_matches(".app"));
    let folders = [PathBuf::from("/Applications"), PathBuf::from("/System/Applications"), PathBuf::from("/System/Applications/Utilities"), PathBuf::from("/Applications/Utilities"), home.join("Applications")];
    match folders.iter().map(|f| f.join(&app)).find(|p| p.exists()) {
        Some(path) => Icon::File(path),
        None => Icon::Symbol(value.to_string()),
    }
}

/// Whether `saved` is one the typed words ask for by what it does: every
/// word, three letters or more, is in its description.
pub fn described_by(saved: &Saved, typed: &str) -> bool {
    let description = saved.description.to_lowercase();
    let mut words = typed.split_whitespace().peekable();
    words.peek().is_some() && words.all(|word| word.chars().count() >= 3 && description.contains(&word.to_lowercase()))
}

/// An alias as it is stored: one lower-case word of letters, digits, `-` and
/// `_`, at most 32 long. It becomes a file name, so nothing else is allowed.
pub fn alias(typed: &str) -> Option<String> {
    let alias = typed.trim().to_lowercase();
    let ok = !alias.is_empty()
        && alias.len() <= 32
        && alias != KEYWORD
        && alias.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    ok.then_some(alias)
}

pub fn save(alias: &str, code: &str) -> Result<PathBuf, String> {
    save_in(&folder().ok_or("no home folder")?, alias, code)
}

fn save_in(folder: &Path, typed: &str, code: &str) -> Result<PathBuf, String> {
    let alias = alias(typed).ok_or("an alias is one word: letters, digits, - and _")?;
    std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    let path = folder.join(format!("{alias}.{EXTENSION}"));
    std::fs::write(&path, format!("{}\n", code.trim_end())).map_err(|e| e.to_string())?;
    Ok(path)
}

pub fn read(saved: &Saved) -> Option<String> {
    std::fs::read_to_string(&saved.path).ok().map(|text| text.trim_end().to_string())
}

/// Delete a saved script, and its card program when no other script shows it.
pub fn delete(saved: &Saved) {
    let _ = std::fs::remove_file(&saved.path);
    if let Some(name) = card_program(saved.card.as_deref()) {
        if !list().iter().any(|other| other.card == saved.card) {
            crate::cards::delete_program(&name);
        }
    }
}

/// Whether Return on the script keeps its card open in a window instead of
/// running it: `-- return: card` among its opening comments, on a script
/// that has a card. Running it is then one of its Command-K actions.
pub fn keeps(code: &str) -> bool {
    card(code).is_some() && tag(code, "return").is_some_and(|value| value.eq_ignore_ascii_case("card"))
}

/// The card program a `-- card:` line names, if it names one.
pub fn card_program(card: Option<&str>) -> Option<String> {
    match crate::cards::source(card?) {
        Some(crate::cards::Source::Program(name)) => Some(name),
        _ => None,
    }
}

// ---------------------------------------------------------------- what the assistant is asked

/// How many earlier messages go along with a new one.
const REMEMBERED: usize = 8;

/// What the assistant is sent for one message: how to answer, the script as
/// it stands, its card program (name and text) if it has one, the
/// conversation so far (`true` marks what the user said), and the message.
pub fn prompt(code: &str, program: Option<(&str, &str)>, earlier: &[(bool, String)], message: &str) -> String {
    let mut text = String::from(
        "You are helping someone make an AppleScript for their Mac, in a conversation inside Rusty Spotlight, a \
keyboard launcher. The script will be saved there under an alias: one lower-case word of letters, digits, - and _ \
(for example quitall). Typing the alias in the launcher and pressing Return runs the script with osascript; \
anything typed after the alias is passed to `on run argv` as one string, item 1 of argv, and there is no item \
when nothing was typed. So a script that needs a name or a value takes it from argv rather than asking in a \
dialog. The launcher lists the script by its alias with one line under it saying what it does, and that line is \
the script's first line: a comment such as `-- Opens the mail digest`, plain words, at most 60 characters, \
no alias in it. Every script you write starts with that comment; to change what the list shows, change it. \
A second comment line may set the icon shown beside it: `-- icon: Google Chrome` uses that app's icon, \
`-- icon: creditcard` an SF Symbol, `-- icon: ~/Pictures/x.png` a picture; add one naming the main app the \
script controls, and change it when asked for another icon. \
A script may also show a card under its row: a headline, a few figures and a line chart, drawn while the alias \
is typed, before Return. Add one only when they ask to see information in the launcher. The comment line \
`-- card: https://example.com/summary.json` names a web address that returns the card as JSON. \
`-- card: disk.sh` names a card program instead: a file you write that prints that JSON, for figures no \
address serves (a command's output, a file, an API that needs a key). The launcher runs the program by itself, \
with no arguments, whenever the row leads the list, at most once a minute, and stops it after 10 seconds; the \
script is not run for the card. Clicking the card keeps it open in a window of its own, brought up to date every \
five seconds; a further comment line `-- return: card` makes Return do that too, for a script that is mostly its \
card, and running the script is then one of its Command-K actions. So a card program only reads, never changes anything, is quick, and prints \
nothing but the JSON. It starts with a #! line; prefer /bin/sh or /bin/zsh with what every Mac has (curl, awk, \
sed, plutil, `osascript -l JavaScript`), and use python3 or jq only if they say they have it. Never write a \
password or key into it: read one from the keychain with `security find-generic-password -w -s NAME` and say \
how to store it. The JSON is one object, every part optional: \
{\"title\": headline figure, \"note\": a few words beside it, \"text\": one line under it, \"updated\": when, \
\"stats\": up to three of {\"label\", \"value\", \"note\", \"tone\": \"up\" or \"down\"}, \
\"chart\": {\"prefix\": put before axis figures, \"points\": how many points span it, \"labels\": along the \
bottom, \"band\": {\"low\": [numbers], \"high\": [numbers]}, \"series\": up to six of {\"name\", \"style\": \
\"main\", \"faint\", \"dashed\" or \"dotted\", \"values\": [numbers or null]}}}. Everything but the chart's \
numbers is a string already worded for reading (\"1,204\", \"82%\"). \
Script Editor, exporting an app, and the Dock are not involved; never suggest them. If asked what to \
call it, suggest an alias of that form. Answer their newest message in one of two ways.\n\
1. If it asks for a script, or for a fix or change to the current one, reply with the whole script inside one \
fenced block that starts with ```applescript, and at most two plain sentences before it saying what you did. \
A fix or change keeps everything else in the current script as it is; a different task gets a new script. \
When the script has a card program that is new or changed, add a second fenced block after the script that \
starts with ```card and the file name from the card line (```card disk.sh), holding the whole program. \
The script must compile with osacompile on macOS. Prefer scripting the apps directly over pressing keys through \
System Events. Do not use `do shell script` unless the task cannot be done without it, and never ask for \
administrator privileges.\n\
2. If it asks a question, or asks for a review, reply in plain text with no fenced block and no Markdown, in at \
most twelve short lines. A review says: what the script does, step by step; which apps it controls; anything \
that deletes, overwrites, closes without saving, sends, or runs shell commands; what its card program reads \
and whether it changes anything; any mistake that would stop it working; and ends with one line, SAFE TO RUN, or CHANGE FIRST and what to change.\n\
Do not run tools or modify anything yourself.\n",
    );
    if code.trim().is_empty() {
        text.push_str("\nThere is no script yet.\n");
    } else {
        text.push_str(&format!("\nThe current script:\n```applescript\n{}\n```\n", code.trim()));
    }
    if let Some((name, program)) = program {
        text.push_str(&format!("\nIts card program:\n```card {name}\n{}\n```\n", program.trim()));
    }
    let from = earlier.len().saturating_sub(REMEMBERED);
    if !earlier[from..].is_empty() {
        text.push_str("\nThe conversation so far:\n");
        for (user, said) in &earlier[from..] {
            text.push_str(&format!("{}: {}\n", if *user { "They" } else { "You" }, said.trim()));
        }
    }
    text.push_str(&format!("\nTheir newest message: {message}"));
    text
}

/// What an assistant printed, taken apart.
#[derive(Debug, Default, PartialEq)]
pub struct Reply {
    /// The script: its first fenced block that is not a card program.
    pub script: Option<String>,
    /// A card program, from a block opened with ```card and a file name.
    pub program: Option<(String, String)>,
    /// The words around them.
    pub said: String,
}

pub fn split(output: &str) -> Reply {
    let mut reply = Reply::default();
    let mut said: Vec<&str> = Vec::new();
    let mut rest = output.trim();
    while let Some(open) = rest.find("```") {
        said.push(rest[..open].trim());
        let after = &rest[open + 3..];
        // The rest of the opening line says what the block is.
        let (opening, body) = after.split_once('\n').unwrap_or((after, ""));
        let (code, later) = body.split_once("```").unwrap_or((body, ""));
        let code = code.trim();
        let mut words = opening.split_whitespace();
        if words.next() == Some("card") {
            let name = words.next().unwrap_or("");
            if reply.program.is_none() && !code.is_empty() && crate::cards::program_name(name) {
                reply.program = Some((name.to_string(), code.to_string()));
            }
        } else if reply.script.is_none() && !code.is_empty() {
            reply.script = Some(code.to_string());
        }
        rest = later;
    }
    said.push(rest.trim());
    reply.said = said.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n");
    reply
}

/// Things in a script worth saying before it is saved.
pub fn risks(code: &str) -> Vec<&'static str> {
    let text = code.to_lowercase();
    let mut found = Vec::new();
    if text.contains("administrator privileges") {
        found.push("asks for your password");
    }
    if text.contains("do shell script") {
        found.push("runs shell commands");
    }
    if text.contains("delete ") || text.contains("empty trash") || text.contains("empty the trash") {
        found.push("deletes things");
    }
    if text.contains("keystroke") || text.contains("key code") || text.contains("click ") {
        found.push("presses keys or clicks (needs Accessibility)");
    }
    if card_program(card(code).as_deref()).is_some() {
        found.push("has a card program, which runs whenever its row is shown");
    }
    found
}

// ---------------------------------------------------------------- checking and running

/// Compile `code` without running it, off the main thread. The receiver gets
/// `Ok` or the compiler's message.
pub fn check_in_background(code: &str) -> Receiver<Result<(), String>> {
    let (tx, rx) = channel();
    let code = code.to_string();
    std::thread::spawn(move || {
        let _ = tx.send(check(&code));
    });
    rx
}

fn check(code: &str) -> Result<(), String> {
    let folder = std::env::temp_dir().join("rusty-spotlight-scripts");
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let source = folder.join(format!("check-{}.applescript", std::process::id()));
    let compiled = source.with_extension("scpt");
    std::fs::write(&source, code).map_err(|e| e.to_string())?;
    let result = (|| {
        let mut child = Command::new("/usr/bin/osacompile")
            .arg("-o")
            .arg(&compiled)
            .arg(&source)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        // Compiling may wait on an app's dictionary; it is not waited for long.
        let started = Instant::now();
        loop {
            match child.try_wait().map_err(|e| e.to_string())? {
                Some(_) => break,
                None if started.elapsed() > Duration::from_secs(15) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("checking took too long".to_string());
                }
                None => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        let output = child.wait_with_output().map_err(|e| e.to_string())?;
        if output.status.success() {
            return Ok(());
        }
        Err(compiler_message(&String::from_utf8_lossy(&output.stderr)))
    })();
    let _ = std::fs::remove_file(&source);
    let _ = std::fs::remove_file(&compiled);
    result
}

/// `…/check.applescript:3: error: Expected … (-2741)` as `line 3: Expected …`.
fn compiler_message(stderr: &str) -> String {
    let line = stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("does not compile").trim();
    let Some((before, message)) = line.split_once(": error: ") else { return line.to_string() };
    let message = message.rsplit_once(" (-").map(|(m, _)| m).unwrap_or(message);
    match before.rsplit_once(':').and_then(|(_, n)| n.parse::<u32>().ok()) {
        Some(n) => format!("line {n}: {message}"),
        None => message.to_string(),
    }
}

/// What was typed after `alias`, if `query` is the alias, alone or followed
/// by words: the words go to the script as its argument.
pub fn invocation<'a>(alias: &str, query: &'a str) -> Option<&'a str> {
    let text = query.trim();
    let (word, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    (plain(word) == plain(alias)).then(|| rest.trim())
}

/// An alias, or what was typed for one, as it is compared: lower case, with
/// the hyphens and underscores left out, so `maildig` finds `mail-digest`.
fn plain(text: &str) -> String {
    text.to_lowercase().chars().filter(|c| !matches!(c, '-' | '_')).collect()
}

/// Whether `typed` is the start of `alias`, hyphens and underscores aside.
pub fn alias_starts(alias: &str, typed: &str) -> bool {
    let typed = plain(typed.trim());
    !typed.is_empty() && plain(alias).starts_with(&typed)
}

/// An alias from whatever was typed in the alias field: lower case, with
/// spaces as hyphens. `None` if that still is not an alias.
pub fn tidy_alias(typed: &str) -> Option<String> {
    alias(&typed.split_whitespace().collect::<Vec<_>>().join("-"))
}

/// Run a saved script, with `argument` as item 1 of its `argv` unless it is
/// empty. Returns at once; how it ended goes to the log.
pub fn run(saved: &Saved, argument: &str, log: fn(&str)) {
    let mut command = Command::new("/usr/bin/osascript");
    command.arg(&saved.path);
    if !argument.is_empty() {
        command.arg(argument);
    }
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn();
    let alias = saved.alias.clone();
    match child {
        Err(error) => log(&format!("script {alias}: could not start: {error}")),
        Ok(child) => {
            log(&format!("script {alias}: started"));
            std::thread::spawn(move || match child.wait_with_output() {
                Ok(output) if output.status.success() => log(&format!("script {alias}: finished")),
                Ok(output) => {
                    let error = String::from_utf8_lossy(&output.stderr);
                    log(&format!("script {alias}: failed: {}", error.lines().next().unwrap_or("").trim()));
                }
                Err(error) => log(&format!("script {alias}: {error}")),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_keyword_and_what_follows() {
        assert_eq!(keyword("script"), Some(""));
        assert_eq!(keyword("Script  quit "), Some("quit"));
        assert_eq!(keyword("scripts"), None);
        assert_eq!(keyword("terminal"), None);
    }

    #[test]
    fn a_script_is_described_by_its_opening_comment() {
        assert_eq!(description("-- Opens the mail digest\nopen location \"http://x\""), "Opens the mail digest");
        assert_eq!(description("\n#!/usr/bin/osascript\nreturn 1"), "/usr/bin/osascript");
        // With no comment, the first line that does something.
        assert_eq!(description("on run argv\n\topen location \"http://x/\"\nend run"), "open location \"http://x/\"");
        assert_eq!(description("--\nuse scripting additions\nreturn 1"), "return 1");
        assert_eq!(description(""), "");
        let saved = Saved { alias: "maildigest".into(), path: PathBuf::new(), description: "Opens the mail digest".into(), icon: None, card: None, keep: false };
        assert!(described_by(&saved, "digest"));
        assert!(described_by(&saved, "MAIL dig"));
        assert!(!described_by(&saved, "di"));
        assert!(!described_by(&saved, "digest chrome"));
        assert!(!described_by(&saved, ""));
    }

    #[test]
    fn words_after_an_alias_are_its_argument() {
        assert_eq!(invocation("quitapp", "quitapp"), Some(""));
        assert_eq!(invocation("quitapp", " QuitApp  Google Chrome "), Some("Google Chrome"));
        assert_eq!(invocation("quitapp", "quitapps"), None);
        assert_eq!(invocation("quitapp", "quit"), None);
        // Hyphens and underscores need not be typed.
        assert_eq!(invocation("mail-digest", "maildigest"), Some(""));
        assert_eq!(invocation("mail-digest", "Mail-Digest today"), Some("today"));
        assert!(alias_starts("mail-digest", "maildig"));
        assert!(alias_starts("mail-digest", "mail-d"));
        assert!(alias_starts("maildigest", "mail_dig"));
        assert!(!alias_starts("mail-digest", "digest"));
        assert!(!alias_starts("mail-digest", "-"));
        assert_eq!(tidy_alias(" Quit Apps "), Some("quit-apps".into()));
        assert_eq!(tidy_alias("a/b"), None);
    }

    #[test]
    fn an_alias_is_one_safe_word() {
        assert_eq!(alias(" QuitAll "), Some("quitall".into()));
        assert_eq!(alias("dark-mode_2"), Some("dark-mode_2".into()));
        for bad in ["", "quit all", "../x", "a/b", "script", "x.applescript", &"a".repeat(33)] {
            assert_eq!(alias(bad), None, "{bad}");
        }
    }

    #[test]
    fn saved_scripts_are_files_named_by_alias() {
        let folder = std::env::temp_dir().join(format!("rs-scripts-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        assert!(list_in(&folder).is_empty());
        let path = save_in(&folder, "QuitAll", "return 1\n\n").unwrap();
        save_in(&folder, "alpha", "return 2").unwrap();
        assert!(save_in(&folder, "../escape", "x").is_err());
        std::fs::write(folder.join("notes.txt"), "x").unwrap();
        let saved = list_in(&folder);
        assert_eq!(saved.iter().map(|s| s.alias.as_str()).collect::<Vec<_>>(), ["alpha", "quitall"]);
        assert_eq!(saved[1].path, path);
        assert_eq!(saved[1].description, "return 1");
        assert_eq!(read(&saved[1]).as_deref(), Some("return 1"));
        delete(&saved[0]);
        assert_eq!(list_in(&folder).len(), 1);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_reply_is_a_script_or_words() {
        let words = |said: &str| Reply { said: said.into(), ..Reply::default() };
        let script = |code: &str, said: &str| Reply { script: Some(code.into()), said: said.into(), ..Reply::default() };
        assert_eq!(split("  It lists the apps.\nSAFE TO RUN\n"), words("It lists the apps.\nSAFE TO RUN"));
        assert_eq!(split("Terminal now stays open.\n```applescript\nreturn 1\nreturn 2\n```\n"), script("return 1\nreturn 2", "Terminal now stays open."));
        assert_eq!(split("```\nreturn 1\n```"), script("return 1", ""));
        assert_eq!(split("```applescript\nreturn 1"), script("return 1", ""));
        assert_eq!(split("Sorry.\n```applescript\n```"), words("Sorry."));
        // A card program comes in a block of its own, named.
        let both = split("Added a card.\n```applescript\n-- card: disk.sh\nreturn 1\n```\n```card disk.sh\n#!/bin/sh\necho '{}'\n```\nDone.");
        assert_eq!(both.script.as_deref(), Some("-- card: disk.sh\nreturn 1"));
        assert_eq!(both.program, Some(("disk.sh".into(), "#!/bin/sh\necho '{}'".into())));
        assert_eq!(both.said, "Added a card.\nDone.");
        // One with a name that is not a file name in the cards folder is left out.
        assert_eq!(split("```card ../x.sh\nrm -rf /\n```").program, None);
        assert_eq!(split("```card ../x.sh\nrm -rf /\n```").script, None);
    }

    #[test]
    fn risks_are_named() {
        assert!(risks("tell application \"Safari\" to activate").is_empty());
        assert_eq!(risks("do shell script \"ls\""), ["runs shell commands"]);
        assert_eq!(
            risks("do shell script \"x\" with administrator privileges"),
            ["asks for your password", "runs shell commands"]
        );
        assert_eq!(risks("tell application \"Finder\" to empty trash"), ["deletes things"]);
        assert_eq!(risks("tell application \"System Events\" to keystroke \"q\""), ["presses keys or clicks (needs Accessibility)"]);
    }

    #[test]
    fn a_message_carries_the_script_and_the_conversation() {
        let earlier = [(true, "quit every app".to_string()), (false, "Done.".to_string())];
        let text = prompt("return 1", None, &earlier, "review it");
        assert!(text.contains("The current script:\n```applescript\nreturn 1\n```"));
        assert!(text.contains("They: quit every app\nYou: Done.\n"));
        assert!(text.ends_with("Their newest message: review it"));
        let first = prompt("", None, &[], "quit every app");
        assert!(first.contains("There is no script yet."));
        assert!(!first.contains("The conversation so far"));
        // Only the last few messages go along.
        let long: Vec<(bool, String)> = (0..20).map(|i| (true, format!("message {i}"))).collect();
        let text = prompt("", None, &long, "x");
        assert!(!text.contains("message 11\n") && text.contains("message 12\n"));
    }

    // Compiles two scripts that talk to no app; nothing is run.
    #[test]
    fn checking_compiles_without_running() {
        assert_eq!(check("set x to 1 + 1\nreturn x"), Ok(()));
        let error = check("set x to to 1").unwrap_err();
        assert!(error.starts_with("line 1: Expected expression"), "{error}");
    }

    #[test]
    fn compiler_messages_are_shortened() {
        assert_eq!(compiler_message("/tmp/c.applescript:3: error: Expected “end” but found end of script. (-2741)\n"), "line 3: Expected “end” but found end of script.");
        assert_eq!(compiler_message(""), "does not compile");
    }

    #[test]
    fn an_icon_line_sets_the_icon_and_is_not_the_description() {
        let code = "-- Opens the panel\n-- Icon: Google Chrome\non run argv\nend run";
        assert_eq!(icon(code).as_deref(), Some("Google Chrome"));
        assert_eq!(description(code), "Opens the panel");
        assert_eq!(description("-- icon: creditcard\n-- Pays\n"), "Pays");
        assert_eq!(icon("on run\n-- icon: x\nend run"), None);
        assert_eq!(icon("-- icon:\n"), None);
        let code = "-- Opens the panel\n-- icon: banknote\n-- card: http://10.0.0.1:8090/summary.json\non run\nend run";
        assert_eq!(card(code).as_deref(), Some("http://10.0.0.1:8090/summary.json"));
        assert_eq!(icon(code).as_deref(), Some("banknote"));
        assert_eq!(description("-- card: http://a/b\n-- Pays\n"), "Pays");
        assert_eq!(card("-- cardboard: x\n"), None);
        // Return keeps the card open only when asked to, and only with a card.
        assert!(!keeps(code));
        assert!(keeps("-- Shows it\n-- card: disk.sh\n-- return: card\nreturn 1"));
        assert!(!keeps("-- Shows it\n-- return: card\nreturn 1"));
        assert_eq!(description("-- return: card\n-- Pays\n"), "Pays");
    }

    #[test]
    fn an_icon_is_a_file_an_app_or_a_symbol() {
        assert_eq!(icon_named("/tmp/a.png"), Icon::File(PathBuf::from("/tmp/a.png")));
        assert!(matches!(icon_named("Finder Is Not Here"), Icon::Symbol(_)));
        assert!(matches!(icon_named("Calculator"), Icon::File(p) if p.ends_with("Calculator.app")));
        assert_eq!(icon_named("creditcard"), Icon::Symbol("creditcard".into()));
    }
}
