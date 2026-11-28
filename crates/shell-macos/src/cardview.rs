//! How a card (see `cards`) is drawn under its script's row: the headline,
//! a line of text, the figures, and the chart.

use std::rc::Rc;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::Bool;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBezierPath, NSBox, NSBoxType, NSColor, NSFont, NSFontWeightBold, NSFontWeightSemibold, NSImage, NSImageView, NSLineBreakMode, NSTextAlignment, NSTextField, NSView,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

use crate::cards::{self, Card, Chart};

/// The height of the row of a card with a chart.
const HEIGHT: f64 = 324.0;

/// How far a card with no line of text moves what is under it up.
fn lift(card: &Card) -> f64 {
    if card.text.is_empty() { 20.0 } else { 0.0 }
}

/// The height of a card's row: one without a chart is as tall as what it says.
pub fn height(card: &Card) -> f64 {
    if card.chart.is_some() {
        return HEIGHT;
    }
    let notes = card.stats.iter().any(|stat| !stat.note.is_empty());
    let figures = if card.stats.is_empty() { 0.0 } else if notes { 63.0 } else { 47.0 };
    8.0 + 76.0 - lift(card) + figures + 12.0
}

/// The table insets its cells by this much; see `Controller::cell`.
const CELL_INSET: f64 = 5.5;
/// Room at the chart's left for the value axis.
const GUTTER: f64 = 42.0;
/// From the card's edge to what is in it.
const PAD: f64 = 16.0;

fn label(text: &str, size: f64, color: &NSColor, mtm: MainThreadMarker) -> Retained<NSTextField> {
    let label = NSTextField::labelWithString(&NSString::from_str(text), mtm);
    label.setFont(Some(&NSFont::systemFontOfSize(size)));
    label.setTextColor(Some(color));
    label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    label
}

fn place(view: &NSView, parent: &NSView, x: f64, y: f64, w: f64, h: f64) {
    view.setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(w, h)));
    parent.addSubview(view);
}

fn line_color(style: &str) -> Retained<NSColor> {
    match style {
        "main" | "dotted" => NSColor::systemBlueColor(),
        _ => NSColor::secondaryLabelColor(),
    }
}

/// The card as a table cell `width` wide and `height(card)` tall.
pub fn build(card: &Card, width: f64, mtm: MainThreadMarker) -> Retained<NSView> {
    build_tall(card, width, height(card), CELL_INSET, mtm)
}

/// The card `width` wide and `tall` high: a chart takes whatever room is
/// left under the figures. `inset` is how far whatever holds it moves it
/// right: the launcher's table does, a window does not.
pub fn build_tall(card: &Card, width: f64, tall: f64, inset: f64, mtm: MainThreadMarker) -> Retained<NSView> {
    let cell = NSView::initWithFrame(NSView::alloc(mtm), NSRect::new(NSPoint::ZERO, NSSize::new(width, tall)));
    // The same edges and corners as the selected row's highlight above it.
    let frame = NSRect::new(NSPoint::new(9.0 - inset, 4.0), NSSize::new((width - 18.0).max(0.0), (tall - 8.0).max(0.0)));
    let backing = NSBox::initWithFrame(NSBox::alloc(mtm), frame);
    backing.setBoxType(NSBoxType::Custom);
    backing.setTitlePosition(objc2_app_kit::NSTitlePosition::NoTitle);
    backing.setCornerRadius(18.0);
    backing.setBorderWidth(1.0);
    backing.setBorderColor(&NSColor::labelColor().colorWithAlphaComponent(0.14));
    backing.setFillColor(&NSColor::labelColor().colorWithAlphaComponent(0.07));
    cell.addSubview(&backing);

    let (x0, w) = (frame.origin.x + PAD, (frame.size.width - 2.0 * PAD).max(0.0));
    let top = frame.origin.y + frame.size.height;
    let lift = lift(card);
    let (primary, secondary, tertiary) = (NSColor::labelColor(), NSColor::secondaryLabelColor(), NSColor::tertiaryLabelColor());

    // ---- the headline, a few words beside it, and how old it is
    let updated_view = if card.updated.is_empty() {
        None
    } else {
        let updated = label(&format!("updated {}", card.updated), 10.0, &tertiary, mtm);
        updated.setAlignment(NSTextAlignment::Right);
        updated.sizeToFit();
        let uw = updated.frame().size.width.min(w * 0.45);
        Some((updated, uw))
    };
    let updated_w = updated_view.as_ref().map_or(0.0, |(_, uw)| *uw);

    let title = label(&card.title, 26.0, &primary, mtm);
    title.setFont(Some(&NSFont::monospacedDigitSystemFontOfSize_weight(26.0, unsafe { NSFontWeightBold })));
    title.sizeToFit();
    let max_title = if updated_w > 0.0 {
        (w - updated_w - 8.0).max(60.0).min(w * 0.65)
    } else {
        w * 0.65
    };
    let title_w = title.frame().size.width.min(max_title);
    place(&title, &cell, x0, top - 47.0, title_w, 32.0);
    let note_w = (w - title_w - 8.0).max(0.0);
    if !card.note.is_empty() && note_w >= 24.0 {
        place(&label(&card.note, 12.0, &secondary, mtm), &cell, x0 + title_w + 8.0, top - 42.0, note_w, 16.0);
    }
    if let Some((updated, uw)) = updated_view {
        place(&updated, &cell, x0 + w - uw, top - 24.0, uw, 13.0);
    }
    place(&label(&card.text, 12.0, &primary, mtm), &cell, x0, top - 68.0, w, 16.0);

    // ---- up to three figures, side by side
    let mut under = top - 76.0 + lift;
    if !card.stats.is_empty() {
        let column = w / card.stats.len().max(1) as f64;
        for (i, stat) in card.stats.iter().enumerate() {
            let x = x0 + i as f64 * column;
            let cw = (column - 10.0).max(0.0);
            place(&label(&stat.label, 11.0, &secondary, mtm), &cell, x, top - 94.0 + lift, cw, 14.0);
            let tone = match stat.tone.as_str() {
                "up" => NSColor::systemGreenColor(),
                "down" => NSColor::systemRedColor(),
                _ => primary.clone(),
            };
            let value = label(&stat.value, 15.0, &tone, mtm);
            value.setFont(Some(&NSFont::monospacedDigitSystemFontOfSize_weight(15.0, unsafe { NSFontWeightSemibold })));
            place(&value, &cell, x, top - 115.0 + lift, cw, 20.0);
            place(&label(&stat.note, 11.0, &secondary, mtm), &cell, x, top - 131.0 + lift, cw, 14.0);
        }
        under = top - 139.0 + lift;
    }

    // ---- the chart: a key, the value axis, the plot, and the labels under it
    let Some(chart) = card.chart.as_ref() else { return cell };
    let bottom = frame.origin.y + 12.0;
    let mut x = x0;
    let mut key = |name: &str, style: &str| {
        let entry = label(name, 10.0, &NSColor::secondaryLabelColor(), mtm);
        entry.sizeToFit();
        let entry_w = entry.frame().size.width;
        if x + 20.0 + entry_w <= x0 + w {
            let swatch = NSImageView::imageViewWithImage(&swatch_image(style.to_string()), mtm);
            place(&swatch, &cell, x + 2.0, under - 13.0, 16.0, 11.0);
            place(&entry, &cell, x + 20.0, under - 14.0, entry_w, 13.0);
            x += 20.0 + entry_w + 14.0;
        }
    };
    for series in &chart.series {
        key(&series.name, &series.style);
    }
    if chart.band.is_some() {
        key("Usual range", "band");
    }

    let plot = NSRect::new(NSPoint::new(x0 + GUTTER, bottom + 16.0), NSSize::new((w - GUTTER).max(0.0), under - 22.0 - (bottom + 16.0)));
    if plot.size.height < 30.0 || plot.size.width < 20.0 {
        return cell;
    }
    let (tick_values, step, edge) = cards::ticks(chart.top());
    for value in tick_values {
        let y = plot.origin.y + 1.0 + (value / edge).clamp(0.0, 1.0) * (plot.size.height - 2.0);
        let tick = label(&cards::axis_label(&chart.prefix, value, step), 10.0, &tertiary, mtm);
        tick.setAlignment(NSTextAlignment::Right);
        place(&tick, &cell, x0, y - 6.0, GUTTER - 6.0, 13.0);
    }
    let count = chart.labels.len();
    let stride = if count > 2 {
        (((count - 1) as f64 * 44.0) / plot.size.width.max(1.0)).ceil().max(1.0) as usize
    } else {
        1
    };
    for (i, text) in chart.labels.iter().enumerate() {
        let is_first = i == 0;
        let is_last = count > 1 && i == count - 1;
        let at = if count > 1 { i as f64 / (count - 1) as f64 } else { 0.5 };
        if !is_first && !is_last {
            if i % stride != 0 {
                continue;
            }
            // Keep intermediate labels clear of the first and last labels.
            let pos = at * plot.size.width;
            if pos < 42.0 || plot.size.width - pos < 42.0 {
                continue;
            }
        }
        let tick = label(text, 10.0, &tertiary, mtm);
        // The first and last stay inside the plot; the rest are centred on their point.
        let (x, align) = match i {
            0 if count > 1 => (plot.origin.x, NSTextAlignment::Left),
            i if count > 1 && i == count - 1 => (plot.origin.x + plot.size.width - 40.0, NSTextAlignment::Right),
            _ => (plot.origin.x + at * plot.size.width - 20.0, NSTextAlignment::Center),
        };
        tick.setAlignment(align);
        place(&tick, &cell, x, bottom, 40.0, 13.0);
    }
    let image = NSImageView::imageViewWithImage(&plot_image(Rc::new(chart.clone()), plot.size), mtm);
    place(&image, &cell, plot.origin.x, plot.origin.y, plot.size.width, plot.size.height);
    cell
}

fn dash(style: &str) -> Option<[f64; 2]> {
    match style {
        "dashed" => Some([4.0, 3.0]),
        "dotted" => Some([1.5, 3.5]),
        _ => None,
    }
}

/// A series' mark in the key: a short line drawn as the series is, or a
/// block of the shaded range.
fn swatch_image(style: String) -> Retained<NSImage> {
    let draw = RcBlock::new(move |rect: NSRect| -> Bool {
        let (w, h) = (rect.size.width, rect.size.height);
        if style == "band" {
            NSColor::labelColor().colorWithAlphaComponent(0.22).setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(NSRect::new(NSPoint::new(2.0, 1.0), NSSize::new(w - 4.0, h - 2.0)), 2.0, 2.0).fill();
            return Bool::YES;
        }
        let line = NSBezierPath::bezierPath();
        line.moveToPoint(NSPoint::new(0.0, h / 2.0));
        line.lineToPoint(NSPoint::new(w, h / 2.0));
        line.setLineWidth(if style == "main" { 2.0 } else { 1.5 });
        if let Some(dash) = dash(&style) {
            unsafe { line.setLineDash_count_phase(dash.as_ptr(), 2, 0.0) };
        }
        line_color(&style).setStroke();
        line.stroke();
        Bool::YES
    });
    NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(16.0, 11.0), false, &draw)
}

/// The plot itself: gridlines, the shaded range, and each series. Drawn
/// when shown, so its colours follow the appearance.
fn plot_image(chart: Rc<Chart>, size: NSSize) -> Retained<NSImage> {
    let draw = RcBlock::new(move |rect: NSRect| -> Bool {
        let (w, h) = (rect.size.width, rect.size.height);
        let n = chart.len().max(2);
        let (tick_values, _, edge) = cards::ticks(chart.top());
        let x = |i: usize| i as f64 / (n - 1) as f64 * w;
        let y = |v: f64| 1.0 + (v / edge).clamp(0.0, 1.0) * (h - 2.0);

        NSColor::labelColor().colorWithAlphaComponent(0.10).setStroke();
        for value in std::iter::once(0.0).chain(tick_values) {
            let line = NSBezierPath::bezierPath();
            let at = y(value).floor() + 0.5;
            line.moveToPoint(NSPoint::new(0.0, at));
            line.lineToPoint(NSPoint::new(w, at));
            line.setLineWidth(1.0);
            line.stroke();
        }

        if let Some(band) = chart.band.as_ref() {
            let m = band.low.len().min(band.high.len()).min(n);
            if m >= 2 {
                let area = NSBezierPath::bezierPath();
                area.moveToPoint(NSPoint::new(x(0), y(band.low[0])));
                (1..m).for_each(|i| area.lineToPoint(NSPoint::new(x(i), y(band.low[i]))));
                (0..m).rev().for_each(|i| area.lineToPoint(NSPoint::new(x(i), y(band.high[i]))));
                area.closePath();
                NSColor::labelColor().colorWithAlphaComponent(0.09).setFill();
                area.fill();
            }
        }

        // The main line last, so it lies over the others.
        let mut order: Vec<_> = chart.series.iter().collect();
        order.sort_by_key(|s| s.style == "main");
        for series in order {
            let points: Vec<NSPoint> =
                series.values.iter().take(n).enumerate().filter_map(|(i, v)| v.filter(|v| v.is_finite()).map(|v| NSPoint::new(x(i), y(v)))).collect();
            let Some((first, rest)) = points.split_first() else { continue };
            let path = NSBezierPath::bezierPath();
            path.moveToPoint(*first);
            rest.iter().for_each(|p| path.lineToPoint(*p));
            let main = series.style == "main";
            path.setLineWidth(if main { 2.0 } else { 1.2 });
            path.setLineJoinStyle(objc2_app_kit::NSLineJoinStyle::Round);
            if let Some(dash) = dash(&series.style) {
                unsafe { path.setLineDash_count_phase(dash.as_ptr(), 2, 0.0) };
            }
            let color = line_color(&series.style);
            color.setStroke();
            path.stroke();
            if main {
                let end = points[points.len() - 1];
                let dot = NSBezierPath::bezierPath();
                dot.appendBezierPathWithOvalInRect(NSRect::new(NSPoint::new((end.x - 3.5).min(w - 7.0), (end.y - 3.5).clamp(0.0, h - 7.0)), NSSize::new(7.0, 7.0)));
                color.setFill();
                dot.fill();
            }
        }
        Bool::YES
    });
    NSImage::imageWithSize_flipped_drawingHandler(size, false, &draw)
}
