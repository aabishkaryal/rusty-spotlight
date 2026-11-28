//! Cards: a summary a script's row shows under itself. The script names
//! where it comes from in a `-- card:` comment: a web address
//! (`https://…/summary.json`) or a card program (`disk.sh`, a file in
//! `~/.config/rusty-spotlight/cards` that prints the same JSON). The launcher
//! fetches the one or runs the other when the script leads the list and
//! draws what it says: a headline, a line of text, up to three figures and
//! one line chart. The script itself is not run for this.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Deserialize;

unsafe extern "C" {
    fn killpg(pgrp: i32, sig: i32) -> i32;
}

const SIGKILL: i32 = 9;

/// A card is fetched again once it is this old.
const FRESH: Duration = Duration::from_secs(60);
const MAX_BYTES: usize = 256 * 1024;
/// How long a card program may take.
const PROGRAM_TIME: Duration = Duration::from_secs(10);
/// How long a web card fetch may take.
const FETCH_TIME: Duration = Duration::from_secs(7);
const MAX_STATS: usize = 3;
const MAX_SERIES: usize = 6;
const MAX_POINTS: usize = 2000;
const MAX_TEXT: usize = 160;
const MIN_TOP: f64 = 1e-9;
const MAX_TOP: f64 = 1e15;
const MAX_TICKS: usize = 8;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Deserialize, Debug, Clone, Default, PartialEq)]
#[serde(default)]
pub struct Card {
    /// When the figures were made, as the source words it: `18:03 IST`.
    pub updated: String,
    /// The headline figure.
    pub title: String,
    /// A few words beside the headline.
    pub note: String,
    /// One line under it.
    pub text: String,
    pub stats: Vec<Stat>,
    pub chart: Option<Chart>,
}

#[derive(Deserialize, Debug, Clone, Default, PartialEq)]
#[serde(default)]
pub struct Stat {
    pub label: String,
    pub value: String,
    /// `up` (green), `down` (red), or nothing.
    pub tone: String,
    pub note: String,
}

#[derive(Deserialize, Debug, Clone, Default, PartialEq)]
#[serde(default)]
pub struct Chart {
    /// Goes before each figure on the value axis: `₹`.
    pub prefix: String,
    /// How many points span the chart; a shorter series stops early.
    pub points: usize,
    /// Evenly spaced along the bottom.
    pub labels: Vec<String>,
    /// A shaded range behind the lines.
    pub band: Option<Band>,
    pub series: Vec<Series>,
}

#[derive(Deserialize, Debug, Clone, Default, PartialEq)]
#[serde(default)]
pub struct Band {
    pub low: Vec<f64>,
    pub high: Vec<f64>,
}

#[derive(Deserialize, Debug, Clone, Default, PartialEq)]
#[serde(default)]
pub struct Series {
    pub name: String,
    /// `main`, `faint`, `dashed` or `dotted`.
    pub style: String,
    /// A missing value is skipped: the line joins the points on either side.
    pub values: Vec<Option<f64>>,
}

impl Chart {
    /// How many points wide the chart is.
    pub fn len(&self) -> usize {
        let longest = self.series.iter().map(|s| s.values.len()).max().unwrap_or(0);
        self.points.max(longest)
    }

    /// The largest value drawn.
    pub fn top(&self) -> f64 {
        let lines = self.series.iter().flat_map(|s| s.values.iter().flatten().copied());
        let band = self.band.iter().flat_map(|b| b.high.iter().copied());
        lines.chain(band).filter(|v| v.is_finite()).fold(0.0, f64::max)
    }
}

/// Round gridlines for a chart whose largest value is `top`: the step
/// between them, and the value at the chart's upper edge. Clamped to a finite
/// range so neither overflow nor subnormals can produce an infinite loop.
pub fn scale(top: f64) -> (f64, f64) {
    let top = if top.is_finite() && top > 0.0 { top.clamp(MIN_TOP, MAX_TOP) } else { 1.0 };
    let edge = top * 1.08;
    let rough = edge / 5.0;
    let power = 10f64.powf(rough.log10().floor());
    let step = [1.0, 2.0, 2.5, 5.0, 10.0]
        .iter()
        .map(|m| m * power)
        .find(|s| *s >= rough && s.is_finite() && *s > 0.0)
        .unwrap_or(10.0 * power);
    let step = if step.is_finite() && step > 0.0 { step } else { edge / 5.0 };
    (step, edge)
}

/// Bounded, positive tick values for `top`, alongside `(step, edge)`.
/// Both axis labels and plot gridlines iterate this sequence so no floating-point
/// edge case can spin forever.
pub fn ticks(top: f64) -> (Vec<f64>, f64, f64) {
    let (step, edge) = scale(top);
    let values: Vec<f64> = (1..=MAX_TICKS)
        .map(|i| step * i as f64)
        .take_while(|v| v.is_finite() && *v <= edge)
        .collect();
    (values, step, edge)
}

/// How many decimal places distinguish consecutive ticks separated by `step`.
fn decimals(step: f64) -> usize {
    if !step.is_finite() || step <= 0.0 || step >= 1.0 {
        return 0;
    }
    let d = (-step.log10()).ceil().max(1.0) as usize;
    let scaled = step * 10f64.powi(d as i32);
    let extra = usize::from((scaled - scaled.round()).abs() > 1e-6);
    (d + extra).min(6)
}

/// A value on the axis: `₹150k`, `₹2.5k`, `₹800`, `0.25`.
/// Precision is chosen from `step` so fractional ranges keep distinct labels.
pub fn axis_label(prefix: &str, value: f64, step: f64) -> String {
    let (scaled, unit, scaled_step) = if value >= 1_000_000.0 {
        (value / 1_000_000.0, "M", step / 1_000_000.0)
    } else if value >= 1000.0 {
        (value / 1000.0, "k", step / 1000.0)
    } else {
        (value, "", step)
    };
    let places = decimals(scaled_step).max(usize::from((scaled - scaled.round()).abs() > 1e-6 && scaled_step >= 1.0));
    let mut text = format!("{scaled:.places$}");
    if text.contains('.') {
        text = text.trim_end_matches('0').trim_end_matches('.').to_string();
    }
    format!("{prefix}{text}{unit}")
}

fn clip(text: &mut String) {
    if text.chars().count() > MAX_TEXT {
        *text = text.chars().take(MAX_TEXT - 1).chain(['…']).collect();
    }
    *text = text.replace(['\n', '\r'], " ");
}

/// What a card's address returned, as a card, cut down to what is drawn.
/// Nothing when it is not a card or says nothing.
pub fn parse(bytes: &[u8]) -> Option<Card> {
    if bytes.len() > MAX_BYTES {
        return None;
    }
    let mut card: Card = serde_json::from_slice(bytes).ok()?;
    for text in [&mut card.updated, &mut card.title, &mut card.note, &mut card.text] {
        clip(text);
    }
    card.stats.truncate(MAX_STATS);
    for stat in &mut card.stats {
        for text in [&mut stat.label, &mut stat.value, &mut stat.note] {
            clip(text);
        }
    }
    if let Some(chart) = &mut card.chart {
        chart.points = chart.points.min(MAX_POINTS);
        chart.labels.truncate(13);
        chart.labels.iter_mut().for_each(clip);
        clip(&mut chart.prefix);
        chart.series.truncate(MAX_SERIES);
        for series in &mut chart.series {
            clip(&mut series.name);
            series.values.truncate(MAX_POINTS);
        }
        if let Some(band) = &mut chart.band {
            band.low.truncate(MAX_POINTS);
            band.high.truncate(MAX_POINTS);
        }
        if chart.len() < 2 || chart.series.is_empty() {
            card.chart = None;
        }
    }
    (!card.title.is_empty() || card.chart.is_some() || !card.stats.is_empty()).then_some(card)
}

/// Whether an address may be fetched: a plain web address and nothing else.
pub fn allowed(url: &str) -> bool {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"));
    rest.is_some_and(|rest| !rest.is_empty() && !rest.starts_with('/')) && url.len() <= 500 && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Where a card comes from.
#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    /// A web address that returns the card.
    Web(String),
    /// A card program, by its file name in the cards folder, that prints it.
    Program(String),
}

/// What a `-- card:` line names: a web address, or a card program by its
/// file name. A program is only ever one in the cards folder, so a path is
/// not a source.
pub fn source(value: &str) -> Option<Source> {
    if value.contains("://") {
        return allowed(value).then(|| Source::Web(value.to_string()));
    }
    program_name(value).then(|| Source::Program(value.to_string()))
}

/// Whether `value` names a web URL rather than a local card program.
pub fn is_web(value: &str) -> bool {
    matches!(source(value), Some(Source::Web(_)))
}

/// A card program's file name: letters, digits, `.`, `-` and `_`, not
/// starting with a dot, at most 64 long.
pub fn program_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && !name.starts_with('.') && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// Where card programs are kept.
pub fn folder() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join(".config/rusty-spotlight/cards"))
}

/// Whether a card program file exists in the cards folder (as a regular file).
pub fn program_exists(name: &str) -> bool {
    let Some(folder) = folder().filter(|_| program_name(name)) else { return false };
    std::fs::symlink_metadata(folder.join(name)).is_ok_and(|m| m.file_type().is_file())
}

/// A card program's text, if it is there as a regular file.
pub fn read_program(name: &str) -> Option<String> {
    if !program_name(name) {
        return None;
    }
    let path = folder()?.join(name);
    if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file()) {
        return None;
    }
    std::fs::read_to_string(&path).ok().map(|text| text.trim_end().to_string())
}

/// Keep a card program under `name`, as a file that can be run.
pub fn save_program(name: &str, text: &str) -> Result<PathBuf, String> {
    let path = save_program_in(&folder().ok_or("no home folder")?, name, text)?;
    invalidate(name);
    Ok(path)
}

/// Atomically write a card program without following an existing symlink.
fn save_program_in(folder: &Path, name: &str, text: &str) -> Result<PathBuf, String> {
    if !program_name(name) {
        return Err("a card program's name is letters, digits, . - and _".to_string());
    }
    std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    let path = folder.join(name);
    if let Ok(meta) = std::fs::symlink_metadata(&path) {
        if meta.file_type().is_symlink() {
            return Err(format!("{name} is a symlink and will not be overwritten"));
        }
        if !meta.file_type().is_file() {
            return Err(format!("{name} is not a regular file"));
        }
    }
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = folder.join(format!(".tmp-{name}-{}-{seq}", std::process::id()));
    let write_res = (|| -> Result<(), String> {
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp).map_err(|e| e.to_string())?;
        file.write_all(format!("{}\n", text.trim_end()).as_bytes()).map_err(|e| e.to_string())?;
        file.set_permissions(std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err.to_string());
    }
    Ok(path)
}

/// Move a file to the macOS Trash, falling back to `remove_file` if Trash fails.
pub fn move_to_trash(path: &Path) {
    if !path.exists() && std::fs::symlink_metadata(path).is_err() {
        return;
    }
    let url = objc2_foundation::NSURL::fileURLWithPath(&objc2_foundation::NSString::from_str(&path.to_string_lossy()));
    let fm = objc2_foundation::NSFileManager::defaultManager();
    if fm.trashItemAtURL_resultingItemURL_error(&url, None).is_err() {
        let _ = std::fs::remove_file(path);
    }
}

pub fn delete_program(name: &str) {
    if let Some(folder) = folder().filter(|_| program_name(name)) {
        move_to_trash(&folder.join(name));
        invalidate(name);
    }
}

/// Check a card program's syntax when it uses a recognised POSIX shell shebang
/// (`/bin/sh`, `/bin/bash`, `/bin/zsh`), without sourcing user rc files.
/// Returns `Ok(None)` when syntax passed, `Ok(Some(note))` for other
/// interpreters (unchecked), or `Err(message)` on a syntax error / missing `#!`.
pub fn check_program(text: &str) -> Result<Option<String>, String> {
    let first = text.lines().next().unwrap_or("").trim();
    let Some(shebang) = first.strip_prefix("#!") else {
        return Err("card program must start with a #! line".to_string());
    };
    let shebang = shebang.trim();
    let mut parts = shebang.split_whitespace();
    let prog = parts.next().unwrap_or("");
    let shell: Option<(&str, &[&str])> = match prog {
        "/bin/sh" => Some(("/bin/sh", &["-n"])),
        "/bin/bash" => Some(("/bin/bash", &["-n"])),
        "/bin/zsh" => Some(("/bin/zsh", &["-f", "-n"])),
        "/usr/bin/env" => match parts.next() {
            Some("sh") => Some(("/bin/sh", &["-n"])),
            Some("bash") => Some(("/bin/bash", &["-n"])),
            Some("zsh") => Some(("/bin/zsh", &["-f", "-n"])),
            _ => None,
        },
        _ => None,
    };
    let Some((bin, args)) = shell else {
        return Ok(Some("syntax not checked (non-shell interpreter)".to_string()));
    };
    let mut child = Command::new(bin)
        .args(args)
        .env_remove("BASH_ENV")
        .env_remove("ENV")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|e| e.to_string())?;
    let pid = child.id() as i32;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    let mut stderr = child.stderr.take().ok_or("no error pipe")?;
    let (send, receive) = channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = (&mut stderr).take(16 * 1024).read_to_end(&mut bytes);
        let _ = send.send(bytes);
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() < Duration::from_secs(3) => std::thread::sleep(Duration::from_millis(15)),
            _ => {
                if pid > 1 {
                    unsafe { killpg(pid, SIGKILL) };
                }
                let _ = child.wait();
                break None;
            }
        }
    };
    let Some(status) = status else {
        return Err("syntax check took too long".to_string());
    };
    if status.success() {
        return Ok(None);
    }
    let bytes = receive.recv_timeout(Duration::from_millis(500)).unwrap_or_default();
    let msg = String::from_utf8_lossy(&bytes);
    let line = msg.lines().find(|l| !l.trim().is_empty()).unwrap_or("shell syntax error").trim();
    Err(line.to_string())
}

/// Advisory risks worth noting before saving a card program, which runs
/// automatically whenever its script leads the launcher list.
pub fn program_risks(text: &str) -> Vec<&'static str> {
    let body: String = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();
    let mut found = Vec::new();
    let has_word = |needle: &str| {
        body.match_indices(needle).any(|(i, _)| {
            let before = body[..i].chars().next_back();
            let after = body[i + needle.len()..].chars().next();
            let b_ok = before.is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_' && c != '/');
            let a_ok = after.is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
            b_ok && a_ok
        })
    };
    if has_word("sudo") {
        found.push("card program uses sudo");
    }
    if has_word("rm") {
        found.push("card program removes files");
    }
    if body.contains("curl ") && (body.contains(" -x ") || body.contains(" -d ") || body.contains("--data") || body.contains(" -f ") || body.contains("--upload-file")) {
        found.push("card program sends data with curl");
    }
    found
}

#[derive(Default)]
struct Entry {
    card: Option<Rc<Card>>,
    asked: Option<Instant>,
    failures: u32,
    waiting: Option<(Receiver<(Option<Card>, Instant)>, Arc<AtomicBool>)>,
}

thread_local! {
    static CARDS: RefCell<HashMap<String, Entry>> = RefCell::new(HashMap::new());
    /// Goes up whenever a card changes: see `generation`.
    static GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// A number that goes up whenever any card changes, for whoever shows cards
/// to tell that it should look again, whichever of them took the change in.
pub fn generation() -> u64 {
    GENERATION.get()
}

/// The card last had from what a `-- card:` line names, if any.
pub fn get(named: &str) -> Option<Rc<Card>> {
    CARDS.with_borrow(|cards| cards.get(named).and_then(|e| e.card.clone()))
}

/// How many consecutive fetches failed for `named`.
pub fn failures(named: &str) -> u32 {
    CARDS.with_borrow(|cards| cards.get(named).map_or(0, |e| e.failures))
}

/// Drop `named` from the cache and cancel any in-flight fetch for it.
pub fn invalidate(named: &str) {
    CARDS.with_borrow_mut(|cards| {
        if let Some(entry) = cards.remove(named) {
            if let Some((_, cancel)) = entry.waiting {
                cancel.store(true, Ordering::Relaxed);
            }
            if entry.card.is_some() {
                GENERATION.set(GENERATION.get() + 1);
            }
        }
    });
}

/// Cancel every in-flight card fetch/program and release all cached cards.
pub fn clear() {
    CARDS.with_borrow_mut(|cards| {
        let had = !cards.is_empty();
        for (_, entry) in cards.drain() {
            if let Some((_, cancel)) = entry.waiting {
                cancel.store(true, Ordering::Relaxed);
            }
        }
        if had {
            GENERATION.set(GENERATION.get() + 1);
        }
    });
}

/// Ask for the card a `-- card:` line names: fetched, or its program run,
/// in the background unless that was done within the last minute. True
/// while one is out, so the caller polls.
pub fn want(named: &str) -> bool {
    want_within(named, FRESH)
}

/// `want`, for a card that may be no older than `fresh`.
pub fn want_within(named: &str, fresh: Duration) -> bool {
    let Some(source) = source(named) else { return false };
    CARDS.with_borrow_mut(|cards| {
        let entry = cards.entry(named.to_string()).or_default();
        if entry.waiting.is_none() && entry.asked.is_none_or(|at| at.elapsed() > fresh) {
            let (send, receive) = channel();
            let cancel = Arc::new(AtomicBool::new(false));
            let worker_cancel = cancel.clone();
            std::thread::spawn(move || {
                let card = match &source {
                    Source::Web(url) => fetch(url, &worker_cancel),
                    Source::Program(name) => folder().and_then(|folder| run(&folder.join(name), PROGRAM_TIME, &worker_cancel)),
                };
                let _ = send.send((card, Instant::now()));
            });
            entry.waiting = Some((receive, cancel));
        }
        entry.waiting.is_some()
    })
}

/// Run `command` in its own process group, reading at most `MAX_BYTES` from
/// stdout while supervising exit, EOF, deadline, and cancellation together.
fn capture(mut command: Command, limit: Duration, cancel: &AtomicBool) -> Option<Vec<u8>> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    let pid = child.id() as i32;
    let mut out = child.stdout.take()?;
    let eof = Arc::new(AtomicBool::new(false));
    let reader_eof = eof.clone();
    let (send, receive) = channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = (&mut out).take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes);
        reader_eof.store(true, Ordering::Release);
        let _ = send.send(bytes);
    });
    let started = Instant::now();
    let mut exited: Option<(bool, Instant)> = None;
    let ok = loop {
        if cancel.load(Ordering::Relaxed) || started.elapsed() >= limit {
            if pid > 1 {
                unsafe { killpg(pid, SIGKILL) };
            }
            if exited.is_none() {
                let _ = child.wait();
            }
            break false;
        }
        if let Some((success, at)) = exited {
            if eof.load(Ordering::Acquire) {
                break success;
            }
            // A descendant still holds stdout after the direct child exited:
            // kill the process group so the reader unblocks and exits.
            if at.elapsed() >= Duration::from_millis(120) {
                if pid > 1 {
                    unsafe { killpg(pid, SIGKILL) };
                }
                break false;
            }
        } else {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if eof.load(Ordering::Acquire) {
                        break status.success();
                    }
                    exited = Some((status.success(), Instant::now()));
                }
                Ok(None) => {}
                Err(_) => {
                    if pid > 1 {
                        unsafe { killpg(pid, SIGKILL) };
                    }
                    let _ = child.wait();
                    break false;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let bytes = receive.recv_timeout(Duration::from_millis(500)).ok()?;
    (ok && bytes.len() <= MAX_BYTES).then_some(bytes)
}

fn fetch(url: &str, cancel: &AtomicBool) -> Option<Card> {
    let limit = MAX_BYTES.to_string();
    let mut command = Command::new("/usr/bin/curl");
    // `-q` must be first so `~/.curlrc` cannot alter curl's behaviour; `-g` disables URL globbing.
    command.args(["-q", "-sS", "--fail", "-g", "-m", "6", "--max-filesize", &limit, "--proto", "=http,https", "--max-redirs", "0", "--", url]);
    let bytes = capture(command, FETCH_TIME, cancel)?;
    parse(&bytes)
}

/// What a card program prints, as a card. It is run by itself, with no
/// arguments and nothing to read, in its own folder, and stopped when it
/// takes longer than `limit` or prints more than a card could be.
fn run(program: &Path, limit: Duration, cancel: &AtomicBool) -> Option<Card> {
    // Reject symlinks and non-regular files.
    if !std::fs::symlink_metadata(program).is_ok_and(|m| m.file_type().is_file()) {
        return None;
    }
    // Launched at login, the launcher has a bare PATH: tools from Homebrew
    // are found as they would be in a terminal.
    let path = format!("/opt/homebrew/bin:/usr/local/bin:{}", std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin:/usr/sbin:/sbin".to_string()));
    let mut command = Command::new(program);
    command.current_dir(program.parent()?).env("PATH", path);
    let bytes = capture(command, limit, cancel)?;
    parse(&bytes)
}

/// Take in what has arrived. Returns whether any card changed, and whether
/// a fetch is still out.
pub fn poll() -> (bool, bool) {
    CARDS.with_borrow_mut(|cards| {
        let (mut changed, mut waiting) = (false, false);
        for entry in cards.values_mut() {
            let Some((receiver, _)) = entry.waiting.as_ref() else { continue };
            match receiver.try_recv() {
                Ok((card, finished_at)) => {
                    entry.waiting = None;
                    entry.asked = Some(finished_at);
                    // A fetch that failed keeps the card already shown.
                    if let Some(card) = card {
                        entry.failures = 0;
                        // Keep the existing Rc when unchanged so ptr_eq skips redundant redraws.
                        if entry.card.as_deref() != Some(&card) {
                            changed = true;
                            entry.card = Some(Rc::new(card));
                        }
                    } else {
                        entry.failures = entry.failures.saturating_add(1);
                    }
                }
                Err(TryRecvError::Empty) => waiting = true,
                Err(TryRecvError::Disconnected) => {
                    entry.waiting = None;
                    entry.asked = Some(Instant::now());
                    entry.failures = entry.failures.saturating_add(1);
                }
            }
        }
        if changed {
            GENERATION.set(GENERATION.get() + 1);
        }
        (changed, waiting)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_is_read_and_cut_to_size() {
        let json = r#"{"title":"₹1,41,954","note":"28 payments","stats":[{"label":"a","value":"▲ 1","tone":"up"},{},{},{}],
            "chart":{"prefix":"₹","points":5,"series":[{"name":"Today","style":"main","values":[0,1,null,3]}],"band":{"low":[0,0],"high":[9,2]}},
            "more":"ignored"}"#;
        let card = parse(json.as_bytes()).unwrap();
        assert_eq!(card.title, "₹1,41,954");
        assert_eq!(card.stats.len(), 3);
        assert_eq!(card.stats[0].tone, "up");
        let chart = card.chart.unwrap();
        assert_eq!(chart.len(), 5);
        assert_eq!(chart.top(), 9.0);
        assert_eq!(chart.series[0].values[2], None);
    }

    #[test]
    fn what_is_not_a_card_is_nothing() {
        assert_eq!(parse(b"<html>"), None);
        assert_eq!(parse(b"{}"), None);
        assert_eq!(parse(b"[1,2]"), None);
        // A chart with nothing to draw is dropped; the headline stays.
        let card = parse(br#"{"title":"x","chart":{"series":[]}}"#).unwrap();
        assert_eq!(card.chart, None);
        let long = format!(r#"{{"title":"{}"}}"#, "a".repeat(500));
        assert_eq!(parse(long.as_bytes()).unwrap().title.chars().count(), MAX_TEXT);
    }

    #[test]
    fn only_web_addresses_are_fetched() {
        assert!(allowed("http://10.0.0.1:8090/summary.json"));
        assert!(allowed("https://example.com/a?b=1"));
        assert!(!allowed("file:///etc/passwd"));
        assert!(!allowed("-o /tmp/x http://a"));
        assert!(!allowed("http://a b"));
        assert!(!allowed("https://"));
        assert!(!want("ftp://example.com/x"));
    }

    #[test]
    fn a_card_line_names_an_address_or_a_program_in_the_cards_folder() {
        assert_eq!(source("https://example.com/a.json"), Some(Source::Web("https://example.com/a.json".into())));
        assert_eq!(source("disk.sh"), Some(Source::Program("disk.sh".into())));
        assert!(is_web("https://example.com/a.json"));
        assert!(!is_web("disk.sh"));
        // Never a path, a hidden file, or a command line.
        for not in ["/bin/rm", "~/x.sh", "../x.sh", "cards/x.sh", ".hidden", "x.sh --flag", "file:///etc/passwd", ""] {
            assert_eq!(source(not), None, "{not}");
        }
    }

    #[test]
    fn a_card_program_is_run_and_what_it_prints_is_the_card() {
        let folder = std::env::temp_dir().join(format!("rusty-spotlight-cards-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let cancel = AtomicBool::new(false);
        let good = save_program_in(&folder, "good.sh", "#!/bin/sh\necho '{\"title\":\"42\",\"note\":\"things\"}'").unwrap();
        assert_eq!(run(&good, Duration::from_secs(5), &cancel).unwrap().title, "42");
        // One that fails, prints something else, or takes too long shows nothing.
        let failed = save_program_in(&folder, "failed.sh", "#!/bin/sh\necho '{\"title\":\"42\"}'\nexit 1").unwrap();
        assert_eq!(run(&failed, Duration::from_secs(5), &cancel), None);
        let words = save_program_in(&folder, "words.sh", "#!/bin/sh\necho hello").unwrap();
        assert_eq!(run(&words, Duration::from_secs(5), &cancel), None);
        // A slow child that spawns a grandchild holding stdout must be killed as a group promptly.
        let slow = save_program_in(&folder, "slow.sh", "#!/bin/sh\nsleep 10 &\nwait").unwrap();
        let started = Instant::now();
        assert_eq!(run(&slow, Duration::from_millis(300), &cancel), None);
        assert!(started.elapsed() < Duration::from_secs(2));
        // A child that exits while a grandchild still holds stdout is also terminated promptly.
        let orphan = save_program_in(&folder, "orphan.sh", "#!/bin/sh\nsleep 10 &\necho '{\"title\":\"42\"}'").unwrap();
        let started = Instant::now();
        assert_eq!(run(&orphan, Duration::from_secs(5), &cancel), None);
        assert!(started.elapsed() < Duration::from_secs(2));
        // Symlinks are rejected on both write and execution.
        let target = folder.join("target.sh");
        std::fs::write(&target, "#!/bin/sh\necho '{\"title\":\"99\"}'\n").unwrap();
        let link = folder.join("link.sh");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(save_program_in(&folder, "link.sh", "#!/bin/sh\necho '{}'").is_err());
        assert_eq!(run(&link, Duration::from_secs(5), &cancel), None);
        assert!(save_program_in(&folder, "../out.sh", "x").is_err());
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn the_axis_has_round_steps_and_never_hangs() {
        let (step, edge) = scale(201_000.0);
        assert_eq!(step, 50_000.0);
        assert!(edge > 201_000.0);
        assert_eq!(scale(180.0).0, 50.0);
        assert_eq!(scale(0.0).0, 0.25);
        assert_eq!(axis_label("₹", 150_000.0, 50_000.0), "₹150k");
        assert_eq!(axis_label("₹", 2500.0, 500.0), "₹2.5k");
        assert_eq!(axis_label("", 800.0, 200.0), "800");
        assert_eq!(axis_label("$", 1_200_000.0, 200_000.0), "$1.2M");
        // Fractional steps stay distinct instead of collapsing to 0 or rounding unevenly.
        assert_eq!(axis_label("", 0.25, 0.25), "0.25");
        assert_eq!(axis_label("", 0.50, 0.25), "0.5");
        assert_eq!(axis_label("", 0.75, 0.25), "0.75");
        assert_eq!(axis_label("", 0.02, 0.02), "0.02");
        // Extreme values terminate with bounded, finite ticks.
        for extreme in [f64::MAX, 1e308, f64::MIN_POSITIVE, 5e-324, 0.0, -10.0, f64::NAN, f64::INFINITY] {
            let (values, step, edge) = ticks(extreme);
            assert!(step.is_finite() && step > 0.0 && edge.is_finite(), "{extreme}");
            assert!(!values.is_empty() && values.len() <= MAX_TICKS, "{extreme}: {values:?}");
        }
    }

    #[test]
    fn card_program_syntax_and_risk_checks() {
        assert_eq!(check_program("#!/bin/sh\necho '{}'"), Ok(None));
        assert_eq!(check_program("#!/bin/zsh\necho '{}'"), Ok(None));
        assert!(check_program("#!/bin/sh\necho 'unterminated").is_err());
        assert!(check_program("echo 'no shebang'").is_err());
        assert!(matches!(check_program("#!/usr/bin/env python3\nprint('{}')"), Ok(Some(_))));
        assert!(program_risks("#!/bin/sh\n# sudo rm -rf /\necho '{}'").is_empty());
        assert_eq!(program_risks("#!/bin/sh\nsudo rm -rf /tmp/x"), ["card program uses sudo", "card program removes files"]);
        assert_eq!(program_risks("#!/bin/sh\ncurl -s -X POST -d 'a=1' https://x"), ["card program sends data with curl"]);
    }

    #[test]
    fn poll_preserves_rc_identity_and_clear_cancels() {
        clear();
        let card = Card { title: "10".into(), ..Card::default() };
        let (tx1, rx1) = channel();
        tx1.send((Some(card.clone()), Instant::now())).unwrap();
        CARDS.with_borrow_mut(|cards| {
            cards.insert("a.sh".into(), Entry { waiting: Some((rx1, Arc::new(AtomicBool::new(false)))), ..Entry::default() });
        });
        assert_eq!(poll(), (true, false));
        let first = get("a.sh").unwrap();
        let (tx2, rx2) = channel();
        tx2.send((Some(card), Instant::now())).unwrap();
        CARDS.with_borrow_mut(|cards| {
            cards.get_mut("a.sh").unwrap().waiting = Some((rx2, Arc::new(AtomicBool::new(false))));
        });
        assert_eq!(poll(), (false, false));
        let second = get("a.sh").unwrap();
        assert!(Rc::ptr_eq(&first, &second));
        let cancel = Arc::new(AtomicBool::new(false));
        let (_tx3, rx3) = channel();
        CARDS.with_borrow_mut(|cards| {
            cards.get_mut("a.sh").unwrap().waiting = Some((rx3, cancel.clone()));
        });
        clear();
        assert!(cancel.load(Ordering::Relaxed));
        assert!(get("a.sh").is_none());
    }
}
