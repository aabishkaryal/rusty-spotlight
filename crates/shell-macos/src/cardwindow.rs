//! A card kept open: a small window that floats over other apps and shows a
//! script's card (see `cards`), refreshed while visible (every 5 s for local
//! card programs, 30 s for web URLs). Clicking a card in the launcher opens it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSFloatingWindowLevel, NSPanel, NSWindowDelegate, NSWindowOcclusionState, NSWindowStyleMask,
};
use objc2_foundation::{NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSTimer};

use crate::cards::{self, Card};
use crate::cardview;

/// How old a local card program's card in an open window may get.
const EVERY_PROGRAM: Duration = Duration::from_secs(5);
/// How old a web card in an open window may get (avoids hammering remote APIs).
const EVERY_WEB: Duration = Duration::from_secs(30);
/// Consecutive fetch failures before the window title notes staleness.
const STALE_AFTER: u32 = 3;
const WIDTH: f64 = 640.0;
const MIN_WIDTH: f64 = 240.0;
const MIN_CHART_HEIGHT: f64 = 200.0;

struct DelegateIvars {
    id: u64,
}

define_class!(
    /// Receives resize and close callbacks for one floating card window without
    /// retaining the panel (avoiding any retain cycle).
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RSCardWindowDelegate"]
    #[ivars = DelegateIvars]
    struct WindowDelegate;

    unsafe impl NSObjectProtocol for WindowDelegate {}

    unsafe impl NSWindowDelegate for WindowDelegate {
        #[unsafe(method(windowDidEndLiveResize:))]
        fn window_did_end_live_resize(&self, _notification: &NSNotification) {
            if let Some(mtm) = MainThreadMarker::new() {
                draw_by_id(self.ivars().id, mtm);
            }
        }

        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _notification: &NSNotification) {
            let id = self.ivars().id;
            OPEN.with_borrow_mut(|open| open.retain(|w| w.id != id));
            stop_timers_if_empty();
        }
    }
);

impl WindowDelegate {
    fn new(id: u64, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DelegateIvars { id });
        unsafe { msg_send![super(this), init] }
    }
}

struct Open {
    id: u64,
    /// Base title (the script alias).
    title: String,
    /// What the script's `-- card:` line names.
    named: String,
    panel: Retained<NSPanel>,
    /// Owned here because `NSWindow.delegate` is weak.
    _delegate: Retained<WindowDelegate>,
    shown: Option<Rc<Card>>,
    /// The size the card was last drawn at; `None` before it is drawn.
    drawn: Option<NSSize>,
    stale: bool,
}

thread_local! {
    static NEXT_ID: Cell<u64> = const { Cell::new(1) };
    static OPEN: RefCell<Vec<Open>> = const { RefCell::new(Vec::new()) };
    /// Coarse 5 s refresh timer (default run-loop mode, with tolerance).
    static REFRESH_TIMER: RefCell<Option<Retained<NSTimer>>> = const { RefCell::new(None) };
    /// Fast 0.15 s poll timer active only while a card fetch is in flight.
    static POLL_TIMER: RefCell<Option<Retained<NSTimer>>> = const { RefCell::new(None) };
}

fn fresh_for(named: &str) -> Duration {
    if cards::is_web(named) { EVERY_WEB } else { EVERY_PROGRAM }
}

/// Open a window on the card `named` (a script's `-- card:` line), titled
/// `title`, or bring the one already open forward.
pub fn open(title: &str, named: &str, mtm: MainThreadMarker) {
    let already = OPEN.with_borrow(|open| open.iter().find(|o| o.named == named && o.panel.isVisible()).map(|o| o.panel.clone()));
    if let Some(panel) = already {
        panel.orderFrontRegardless();
        return;
    }
    let id = NEXT_ID.get();
    NEXT_ID.set(id + 1);
    let delegate = WindowDelegate::new(id, mtm);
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
    panel.setContentMinSize(NSSize::new(MIN_WIDTH, 60.0));
    panel.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    panel.center();
    let window = Open {
        id,
        title: title.to_string(),
        named: named.to_string(),
        panel: panel.clone(),
        _delegate: delegate,
        shown: None,
        drawn: None,
        stale: false,
    };
    OPEN.with_borrow_mut(|open| open.push(window));
    draw_by_id(id, mtm);
    panel.orderFrontRegardless();
    if cards::want_within(named, fresh_for(named)) {
        ensure_poll_timer();
    }
    ensure_refresh_timer();
}

/// Close every floating card window (used when the Scripts plugin is switched off).
pub fn close_all() {
    let panels: Vec<Retained<NSPanel>> = OPEN.with_borrow_mut(|open| open.drain(..).map(|w| w.panel).collect());
    stop_timers_if_empty();
    // Close after releasing OPEN so `windowWillClose:` can never re-enter a borrow.
    for panel in panels {
        panel.close();
    }
}

/// Close any floating card window showing `named`.
pub fn close(named: &str) {
    let mut to_close = Vec::new();
    OPEN.with_borrow_mut(|open| {
        let mut i = 0;
        while i < open.len() {
            if open[i].named == named {
                to_close.push(open.remove(i).panel);
            } else {
                i += 1;
            }
        }
    });
    stop_timers_if_empty();
    for panel in to_close {
        panel.close();
    }
}

fn ensure_refresh_timer() {
    if REFRESH_TIMER.with_borrow(|t| t.is_some()) {
        return;
    }
    let block = RcBlock::new(move |_: std::ptr::NonNull<NSTimer>| refresh_tick());
    let timer = unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(5.0, true, &block) };
    timer.setTolerance(1.0);
    REFRESH_TIMER.set(Some(timer));
}

fn ensure_poll_timer() {
    if POLL_TIMER.with_borrow(|t| t.is_some()) {
        return;
    }
    let block = RcBlock::new(move |_: std::ptr::NonNull<NSTimer>| poll_tick());
    let timer = unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(0.15, true, &block) };
    POLL_TIMER.set(Some(timer));
}

fn stop_poll_timer() {
    if let Some(timer) = POLL_TIMER.take() {
        timer.invalidate();
    }
}

fn stop_timers_if_empty() {
    if OPEN.with_borrow(|open| open.is_empty()) {
        if let Some(timer) = REFRESH_TIMER.take() {
            timer.invalidate();
        }
        stop_poll_timer();
    }
}

/// Redraw window `id` at its current size if its card, staleness, or size
/// changed. All AppKit calls happen outside any borrow of `OPEN`.
fn draw_by_id(id: u64, mtm: MainThreadMarker) {
    let snapshot = OPEN.with_borrow(|open| {
        open.iter()
            .find(|w| w.id == id)
            .map(|w| (w.title.clone(), w.named.clone(), w.panel.clone(), w.shown.clone(), w.drawn, w.stale))
    });
    let Some((base_title, named, panel, prev_shown, prev_drawn, prev_stale)) = snapshot else { return };

    let card = cards::get(&named);
    let stale = cards::failures(&named) >= STALE_AFTER;
    let content = panel.contentRectForFrameRect(panel.frame()).size;
    let same = match (&card, &prev_shown) {
        (Some(new), Some(old)) => Rc::ptr_eq(new, old),
        (None, None) => true,
        _ => false,
    };
    if same && prev_drawn == Some(content) && prev_stale == stale {
        return;
    }
    if prev_stale != stale {
        let title = if stale { format!("{base_title} · offline") } else { base_title };
        panel.setTitle(&NSString::from_str(&title));
    }

    let waiting = Card { title: "…".to_string(), ..Card::default() };
    let shown = card.as_deref().unwrap_or(&waiting);
    let has_chart = shown.chart.is_some();
    let had_chart = prev_drawn.is_some() && prev_shown.as_ref().is_some_and(|old| old.chart.is_some());
    let tall = if has_chart && had_chart { content.height.max(MIN_CHART_HEIGHT) } else { cardview::height(shown) };
    let size = NSSize::new(content.width.max(MIN_WIDTH), tall);

    // Update resize constraints to match whether a chart is present so
    // non-chart cards don't fight vertical drags and chart cards stay tall enough.
    if has_chart {
        panel.setContentMinSize(NSSize::new(MIN_WIDTH, MIN_CHART_HEIGHT));
        panel.setContentMaxSize(NSSize::new(10_000.0, 10_000.0));
    } else {
        panel.setContentMinSize(NSSize::new(MIN_WIDTH, tall));
        panel.setContentMaxSize(NSSize::new(10_000.0, tall));
    }

    let view = cardview::build_tall(shown, size.width, size.height, 0.0, mtm);
    if size != content {
        let old = panel.frame();
        let new = panel.frameRectForContentRect(NSRect::new(NSPoint::ZERO, size));
        let origin = NSPoint::new(old.origin.x, old.origin.y + old.size.height - new.size.height);
        panel.setFrame_display(NSRect::new(origin, new.size), true);
    }
    panel.setContentView(Some(&view));

    OPEN.with_borrow_mut(|open| {
        if let Some(w) = open.iter_mut().find(|w| w.id == id) {
            w.shown = card;
            w.drawn = Some(size);
            w.stale = stale;
        }
    });
}

fn refresh_tick() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    // Prune any windows closed without notifying, then snapshot outside borrows.
    let windows: Vec<(u64, String, Retained<NSPanel>)> = OPEN.with_borrow_mut(|open| {
        open.retain(|w| w.panel.isVisible());
        open.iter().map(|w| (w.id, w.named.clone(), w.panel.clone())).collect()
    });
    if windows.is_empty() {
        stop_timers_if_empty();
        return;
    }
    let mut any_out = false;
    for (_, named, panel) in &windows {
        // Skip work while covered, on another Space, or with the display asleep.
        if !panel.occlusionState().contains(NSWindowOcclusionState::Visible) {
            continue;
        }
        if cards::want_within(named, fresh_for(named)) {
            any_out = true;
        }
    }
    let (_, waiting) = cards::poll();
    for (id, _, _) in &windows {
        draw_by_id(*id, mtm);
    }
    if any_out || waiting {
        ensure_poll_timer();
    } else {
        stop_poll_timer();
    }
}

fn poll_tick() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let (_, waiting) = cards::poll();
    let ids: Vec<u64> = OPEN.with_borrow(|open| open.iter().map(|w| w.id).collect());
    for id in ids {
        draw_by_id(id, mtm);
    }
    if !waiting {
        stop_poll_timer();
    }
}
