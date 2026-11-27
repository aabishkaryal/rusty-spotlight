//! Cards: a summary a script's row shows under itself. The script names an
//! address in a `-- card: https://…/summary.json` comment; the launcher
//! fetches it when the script leads the list and draws what it says: a
//! headline, a line of text, up to three figures and one line chart. The
//! script itself is not run for this.

use std::cell::RefCell;
use std::collections::HashMap;
use std::process::Command;
use std::rc::Rc;
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use serde::Deserialize;

/// A card is fetched again once it is this old.
const FRESH: Duration = Duration::from_secs(60);
const MAX_BYTES: usize = 256 * 1024;
const MAX_STATS: usize = 3;
const MAX_SERIES: usize = 6;
const MAX_POINTS: usize = 2000;
const MAX_TEXT: usize = 160;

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
/// between them, and the value at the chart's upper edge.
pub fn scale(top: f64) -> (f64, f64) {
    let top = if top.is_finite() && top > 0.0 { top } else { 1.0 };
    let edge = top * 1.08;
    let rough = edge / 5.0;
    let power = 10f64.powf(rough.log10().floor());
    let step = [1.0, 2.0, 2.5, 5.0, 10.0].iter().map(|m| m * power).find(|s| *s >= rough).unwrap_or(10.0 * power);
    (step, edge)
}

/// A value on the axis: `₹150k`, `₹2.5k`, `₹800`.
pub fn axis_label(prefix: &str, value: f64) -> String {
    let short = |v: f64, unit: &str| {
        let text = format!("{v:.1}");
        format!("{prefix}{}{unit}", text.strip_suffix(".0").unwrap_or(&text))
    };
    if value >= 1_000_000.0 {
        short(value / 1_000_000.0, "M")
    } else if value >= 1000.0 {
        short(value / 1000.0, "k")
    } else {
        short(value, "")
    }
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

#[derive(Default)]
struct Entry {
    card: Option<Rc<Card>>,
    asked: Option<Instant>,
    waiting: Option<Receiver<Option<Card>>>,
}

thread_local! {
    static CARDS: RefCell<HashMap<String, Entry>> = RefCell::new(HashMap::new());
}

/// The card last fetched from `url`, if any.
pub fn get(url: &str) -> Option<Rc<Card>> {
    CARDS.with_borrow(|cards| cards.get(url).and_then(|e| e.card.clone()))
}

/// Ask for `url`'s card: fetched in the background unless it was fetched
/// within the last minute. True while a fetch is out, so the caller polls.
pub fn want(url: &str) -> bool {
    if !allowed(url) {
        return false;
    }
    CARDS.with_borrow_mut(|cards| {
        let entry = cards.entry(url.to_string()).or_default();
        if entry.waiting.is_none() && entry.asked.is_none_or(|at| at.elapsed() > FRESH) {
            let (send, receive) = channel();
            let address = url.to_string();
            std::thread::spawn(move || {
                let _ = send.send(fetch(&address));
            });
            entry.asked = Some(Instant::now());
            entry.waiting = Some(receive);
        }
        entry.waiting.is_some()
    })
}

fn fetch(url: &str) -> Option<Card> {
    let limit = MAX_BYTES.to_string();
    let output = Command::new("/usr/bin/curl")
        .args(["-sS", "--fail", "-m", "6", "--max-filesize", &limit, "--proto", "=http,https", "--max-redirs", "0", "--", url])
        .output()
        .ok()?;
    output.status.success().then(|| parse(&output.stdout)).flatten()
}

/// Take in what has arrived. Returns whether any card changed, and whether
/// a fetch is still out.
pub fn poll() -> (bool, bool) {
    CARDS.with_borrow_mut(|cards| {
        let (mut changed, mut waiting) = (false, false);
        for entry in cards.values_mut() {
            let Some(receiver) = entry.waiting.as_ref() else { continue };
            match receiver.try_recv() {
                Ok(card) => {
                    entry.waiting = None;
                    // A fetch that failed keeps the card already shown.
                    if let Some(card) = card {
                        changed |= entry.card.as_deref() != Some(&card);
                        entry.card = Some(Rc::new(card));
                    }
                }
                Err(TryRecvError::Empty) => waiting = true,
                Err(TryRecvError::Disconnected) => entry.waiting = None,
            }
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
        assert!(allowed("http://100.82.71.26:8090/summary.json"));
        assert!(allowed("https://example.com/a?b=1"));
        assert!(!allowed("file:///etc/passwd"));
        assert!(!allowed("-o /tmp/x http://a"));
        assert!(!allowed("http://a b"));
        assert!(!allowed("https://"));
        assert!(!want("ftp://example.com/x"));
    }

    #[test]
    fn the_axis_has_round_steps() {
        let (step, edge) = scale(201_000.0);
        assert_eq!(step, 50_000.0);
        assert!(edge > 201_000.0);
        assert_eq!(scale(180.0).0, 50.0);
        assert_eq!(scale(0.0).0, 0.25);
        assert_eq!(axis_label("₹", 150_000.0), "₹150k");
        assert_eq!(axis_label("₹", 2500.0), "₹2.5k");
        assert_eq!(axis_label("", 800.0), "800");
        assert_eq!(axis_label("$", 1_200_000.0), "$1.2M");
    }
}
