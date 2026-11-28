//! A card kept open: a small window that floats over other apps and shows a
//! script's card (see `cards`), asked for again every few seconds while the
//! window is open. Clicking a card in the launcher opens it.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSBackingStoreType, NSFloatingWindowLevel, NSPanel, NSWindowStyleMask};
use objc2_foundation::{NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes, NSSize, NSString, NSTimer};

use crate::cards::{self, Card};
use crate::cardview;

/// How old the card in an open window may get.
const EVERY: Duration = Duration::from_secs(5);
const WIDTH: f64 = 640.0;

struct Open {
    /// What the script's `-- card:` line names.
    named: String,
    panel: Retained<NSPanel>,
    shown: Option<Rc<Card>>,
    /// The size the card was last drawn at; `None` before it is drawn.
    drawn: Option<NSSize>,
}

thread_local! {
    static OPEN: RefCell<Vec<Open>> = const { RefCell::new(Vec::new()) };
    static TIMER: RefCell<Option<Retained<NSTimer>>> = const { RefCell::new(None) };
}

/// Open a window on the card `named` (a script's `-- card:` line), titled
/// `title`, or bring the one already open forward.
pub fn open(title: &str, named: &str, mtm: MainThreadMarker) {
    let already = OPEN.with_borrow(|open| open.iter().find(|o| o.named == named && o.panel.isVisible()).map(|o| o.panel.clone()));
    if let Some(panel) = already {
        panel.orderFrontRegardless();
        return;
    }
    // It takes no part in which app is active: it only sits on top.
    let style = NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Resizable | NSWindowStyleMask::NonactivatingPanel | NSWindowStyleMask::UtilityWindow;
    let frame = NSRect::new(NSPoint::ZERO, NSSize::new(WIDTH, 120.0));
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(NSPanel::alloc(mtm), frame, style, NSBackingStoreType::Buffered, false);
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setTitle(&NSString::from_str(title));
    panel.setLevel(NSFloatingWindowLevel);
    panel.setFloatingPanel(true);
    panel.setHidesOnDeactivate(false);
    panel.setMovableByWindowBackground(true);
    panel.setContentMinSize(NSSize::new(420.0, 60.0));
    panel.center();
    let mut window = Open { named: named.to_string(), panel, shown: None, drawn: None };
    draw(&mut window, mtm);
    window.panel.orderFrontRegardless();
    OPEN.with_borrow_mut(|open| open.push(window));
    if TIMER.with_borrow(|t| t.is_none()) {
        let block = RcBlock::new(move |_: std::ptr::NonNull<NSTimer>| tick());
        let timer = unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(0.1, true, &block) };
        // In the common modes it also runs while the window is being resized.
        unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
        TIMER.set(Some(timer));
    }
}

/// Put the newest card in the window, at the window's size, unless that is
/// what is there already. The width is whatever the window was made; so is
/// the height of a card with a chart, which fills it. A card without one is
/// as tall as what it says, and the window with it, its top edge kept where
/// it is.
fn draw(window: &mut Open, mtm: MainThreadMarker) {
    let card = cards::get(&window.named);
    let content = window.panel.contentRectForFrameRect(window.panel.frame()).size;
    let same = match (&card, &window.shown) {
        (Some(new), Some(old)) => Rc::ptr_eq(new, old),
        (None, None) => true,
        _ => false,
    };
    if same && window.drawn == Some(content) {
        return;
    }
    let waiting = Card { title: "…".to_string(), ..Card::default() };
    let shown = card.as_deref().unwrap_or(&waiting);
    // A chart keeps the height the window was given, once it has had one.
    let had_chart = window.drawn.is_some() && window.shown.as_ref().is_some_and(|old| old.chart.is_some());
    let tall = if shown.chart.is_some() && had_chart { content.height.max(200.0) } else { cardview::height(shown) };
    let size = NSSize::new(content.width, tall);
    let view = cardview::build_tall(shown, size.width, size.height, 0.0, mtm);
    if size != content {
        let old = window.panel.frame();
        let new = window.panel.frameRectForContentRect(NSRect::new(NSPoint::ZERO, size));
        let origin = NSPoint::new(old.origin.x, old.origin.y + old.size.height - new.size.height);
        window.panel.setFrame_display(NSRect::new(origin, new.size), true);
    }
    window.panel.setContentView(Some(&view));
    window.shown = card;
    window.drawn = Some(size);
}

fn tick() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    OPEN.with_borrow_mut(|open| {
        open.retain(|window| window.panel.isVisible());
        for window in open.iter_mut() {
            cards::want_within(&window.named, EVERY);
        }
        cards::poll();
        for window in open.iter_mut() {
            draw(window, mtm);
        }
    });
    if OPEN.with_borrow(|open| open.is_empty()) {
        if let Some(timer) = TIMER.take() {
            timer.invalidate();
        }
    }
}
