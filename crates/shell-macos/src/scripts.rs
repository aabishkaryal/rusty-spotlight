//! Scripts: AppleScripts kept under an alias, and written with the help of an
//! assistant tool that is already installed (the ones Ask uses).
//!
//! `script quit every app except Finder` offers two things, always: Generate,
//! which has the assistant write the script, and Review, which has it read
//! the script back and say what it does and what could go wrong. Whatever is
//! typed after a script exists changes that script, or replaces it if it
//! asks for something else. A script is only ever run after it was saved
//! under an alias by the user; nothing an assistant prints is run as it
//! arrives. Saved scripts are files in `~/.config/rusty-spotlight/scripts`,
//! one per alias, and typing the alias runs the file with `osascript`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

pub const KEYWORD: &str = "script";
const EXTENSION: &str = "applescript";

/// What follows the keyword.
#[derive(Debug, PartialEq)]
pub enum Typed<'a> {
    /// What the script should do, or how the current one should change. May be empty.
    Message(&'a str),
    /// `script save <alias>`: the alias to keep the current script under. May be empty.
    Save(&'a str),
}

/// `script …`, if the query is addressed to this plugin.
pub fn keyword(query: &str) -> Option<Typed<'_>> {
    let text = query.trim();
    let (word, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    if !word.eq_ignore_ascii_case(KEYWORD) {
        return None;
    }
    let rest = rest.trim();
    let (first, after) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    Some(if first.eq_ignore_ascii_case("save") { Typed::Save(after.trim()) } else { Typed::Message(rest) })
}

// ---------------------------------------------------------------- saved scripts

#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    pub alias: String,
    pub path: PathBuf,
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
            Some(Saved { alias, path })
        })
        .collect();
    saved.sort_by(|a, b| a.alias.cmp(&b.alias));
    saved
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

pub fn delete(saved: &Saved) {
    let _ = std::fs::remove_file(&saved.path);
}

// ---------------------------------------------------------------- what the assistant is asked

const RULES: &str = "Reply with the AppleScript source only: no explanation before or after it, no Markdown, \
no code fences. It must compile with osacompile on macOS. Prefer scripting the apps directly over pressing keys \
through System Events. Do not use `do shell script` unless the task cannot be done without it, and never ask \
for administrator privileges. Do not run tools or modify anything yourself; only write the script.";

/// A new script for `message`.
pub fn prompt_new(message: &str) -> String {
    format!("Write an AppleScript that does what is asked below. {RULES}\n\nAsked: {message}")
}

/// The current script changed as `message` asks: mended where it is, or
/// written again when the message asks for something else. `review` is what
/// a review said about it, if one was made.
pub fn prompt_change(code: &str, review: Option<&str>, message: &str) -> String {
    let review = review.map(|r| format!("\n\nA review of it said:\n{r}")).unwrap_or_default();
    format!(
        "Below is an AppleScript and a request. If the request asks for a fix or a change, change this script \
and keep everything else in it as it is. If the request describes a different task, write a new script for it. \
{RULES}\n\nThe script:\n{code}{review}\n\nRequest: {message}"
    )
}

/// What a script does and what could go wrong with it.
pub fn prompt_review(code: &str) -> String {
    format!(
        "Review the AppleScript below for someone about to save it and run it on their Mac. As plain text with \
no Markdown, in at most twelve short lines, say: what it does, step by step; which apps it controls; anything \
that deletes, overwrites, closes without saving, sends, or runs shell commands; and any mistake that would stop \
it working. End with one line: SAFE TO RUN, or CHANGE FIRST and what to change. Do not run tools or modify \
anything; only review.\n\nThe script:\n{code}"
    )
}

/// The script inside what an assistant printed: the first fenced block if it
/// used fences anyway, otherwise everything.
pub fn extract(output: &str) -> String {
    let text = output.trim();
    let Some(open) = text.find("```") else { return text.to_string() };
    let after = &text[open + 3..];
    // The rest of the opening line is the language name.
    let body = after.split_once('\n').map(|(_, body)| body).unwrap_or("");
    let body = body.split_once("```").map(|(body, _)| body).unwrap_or(body);
    body.trim().to_string()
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

/// Run a saved script. Returns at once; how it ended goes to the log.
pub fn run(saved: &Saved, log: fn(&str)) {
    let child = Command::new("/usr/bin/osascript")
        .arg(&saved.path)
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
        assert_eq!(keyword("script"), Some(Typed::Message("")));
        assert_eq!(keyword("Script  quit all apps "), Some(Typed::Message("quit all apps")));
        assert_eq!(keyword("script save quitall"), Some(Typed::Save("quitall")));
        assert_eq!(keyword("script save"), Some(Typed::Save("")));
        assert_eq!(keyword("script saved windows"), Some(Typed::Message("saved windows")));
        assert_eq!(keyword("scripts"), None);
        assert_eq!(keyword("script editor").is_some(), true);
        assert_eq!(keyword("terminal"), None);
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
        assert_eq!(read(&saved[1]).as_deref(), Some("return 1"));
        delete(&saved[0]);
        assert_eq!(list_in(&folder).len(), 1);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn the_script_is_taken_out_of_fences() {
        assert_eq!(extract("  return 1\n"), "return 1");
        assert_eq!(extract("Here you go:\n```applescript\nreturn 1\nreturn 2\n```\nEnjoy"), "return 1\nreturn 2");
        assert_eq!(extract("```\nreturn 1\n```"), "return 1");
        assert_eq!(extract("```applescript\nreturn 1"), "return 1");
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
    fn a_change_carries_the_script_the_review_and_the_request() {
        let prompt = prompt_change("return 1", Some("returns 1"), "return 2 instead");
        assert!(prompt.contains("The script:\nreturn 1"));
        assert!(prompt.contains("A review of it said:\nreturns 1"));
        assert!(prompt.ends_with("Request: return 2 instead"));
        assert!(!prompt_change("return 1", None, "x").contains("review of it"));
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
}
