//! Window, menus, and the flow from a snapshot to the screen.
use super::{ai::{self, AiUsage}, heat::{self, Heat}, capture::{Capture, Step}, look::{Look, Pane, Place}, list::{List, PAD, Selection}, panel::{self, SummaryPanel}, recorder::{self, Recorder}, summary::{self, Summary}, theme::{MARGIN, fill, rect, theme}};
use crate::{engine::Engine, explain::*, model::*, safety::quit_check, update, usage::{self, Usage}};
use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::{Retained, autoreleasepool},
    runtime::{AnyObject, ProtocolObject, Sel},
    sel,
};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::{
    cell::{Cell, OnceCell, RefCell},
    path::{Path, PathBuf},
    ptr::NonNull,
    time::{Duration, Instant},
};

const HEADLINE_TOP: f64 = 8.0;
/// One title line and one detail line. The words are written to fit the smallest window.
const HEADLINE_H: f64 = 50.0;
const TOOLBAR_H: f64 = 24.0;
/// The glass bar at the bottom, and its distance from the window edges.
const BAR_H: f64 = 54.0;
const BAR_GAP: f64 = 10.0;
const GAP: f64 = 12.0;
const TITLE_BAR: f64 = 32.0;
/// The AI tools are asked at most this often, and only while Penline is on screen.
const USAGE_EVERY: Duration = Duration::from_secs(300);
const USAGE_OLD: Duration = Duration::from_secs(1800);
/// Side of the small round-arrow button.
const REFRESH: f64 = 20.0;
const HIDE_AI_KEY: &str = "hideAIUsage";
const TITLE_LINE: f64 = 26.0;
/// NSTextField draws its text this far inside its frame.
const FIELD_INSET: f64 = 2.0;

const METRICS: [(Metric, &str, &str); 3] =
    [(Metric::Cpu, "CPU", "cpu"), (Metric::Memory, "Memory", "memory"), (Metric::Energy, "Energy", "energy")];
const TARGETS: [u8; 4] = [5, 10, 15, 20];
const SORT_KEY: &str = "sortMetric";
const TARGET_KEY: &str = "batteryTarget";
/// How long a normal quit may take before the strip says the app is still open.
const QUIT_PATIENCE: Duration = Duration::from_secs(6);

thread_local! {
    // NSApplication does not retain its delegate. This does, for the life of the process.
    static APP: OnceCell<Retained<App>> = const { OnceCell::new() };
}

fn app() -> Option<Retained<App>> { APP.with(|a| a.get().cloned()) }

pub fn sort_by(m: Metric) {
    if let Some(a) = app() { a.set_metric(m); }
}

pub fn selection_changed() {
    if let Some(a) = app() { a.show_selection(); }
}

pub fn close_summary() {
    if let Some(a) = app() { a.close_summary(); }
}

/// The summary lost the keyboard, or there was a click in another app.
pub fn clicked_away() {
    if let Some(a) = app() { a.clicked_away(); }
}

pub fn run() {
    let mtm = MainThreadMarker::new().expect("the UI runs on the main thread");
    let ns_app = NSApplication::sharedApplication(mtm);
    let capture = Capture::from_env();
    ns_app.setActivationPolicy(if capture.is_some() { NSApplicationActivationPolicy::Accessory } else { NSApplicationActivationPolicy::Regular });
    let delegate = App::new(capture, mtm);
    ns_app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    APP.with(|a| drop(a.set(delegate)));
    ns_app.run();
}

// ---- Content view: places the sections, draws the headline mark and the strip's rule ----

/// A label that skips AppKit work when its text stays the same.
struct Label { field: Retained<NSTextField>, text: RefCell<String> }

impl Label {
    fn new(font: &NSFont, color: &NSColor, lines: isize, mtm: MainThreadMarker) -> Self {
        let field = if lines == 1 { NSTextField::labelWithString(ns_string!(""), mtm) }
            else { NSTextField::wrappingLabelWithString(ns_string!(""), mtm) };
        field.setSelectable(false);
        field.setFont(Some(font));
        field.setTextColor(Some(color));
        field.setMaximumNumberOfLines(lines);
        if lines == 1 { field.setLineBreakMode(NSLineBreakMode::ByTruncatingTail); }
        else if let Some(cell) = field.cell() { cell.setTruncatesLastVisibleLine(true); }
        Self { field, text: RefCell::default() }
    }

    /// True when the text changed.
    fn set(&self, text: &str) -> bool {
        if *self.text.borrow() == text { return false; }
        *self.text.borrow_mut() = text.to_string();
        let s = NSString::from_str(text);
        self.field.setStringValue(&s);
        // Long text may be cut off; the tooltip always has all of it.
        self.field.setToolTip((!text.is_empty()).then_some(&*s));
        true
    }
}

struct Parts {
    title: Label,
    detail: Label,
    recorder: Retained<Recorder>,
    ai: Retained<AiUsage>,
    ai_refresh: Retained<NSButton>,
    segments: Retained<NSSegmentedControl>,
    search: Retained<NSSearchField>,
    heat: Retained<Heat>,
    list: Retained<List>,
    name: Label,
    about: Label,
    bar: Pane,
    quit: Retained<NSButton>,
    tone: Cell<Tone>,
}

define_class!(
    // SAFETY: NSView may be subclassed freely; no Drop impl.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = OnceCell<Parts>]
    struct Content;

    impl Content {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool { true }

        #[unsafe(method(resizeSubviewsWithOldSize:))]
        fn resize_subviews(&self, _old: NSSize) { self.place(); }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) { self.draw(); }
    }
);

impl Content {
    fn new(parts: Parts, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(OnceCell::new());
        // SAFETY: initWithFrame: is NSView's designated initialiser.
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: rect(0.0, 0.0, 900.0, 740.0)] };
        // In reading order, which is also the Tab order.
        let views: [&NSView; 13] = [
            &parts.title.field, &parts.detail.field, &parts.recorder, &parts.ai, &parts.ai_refresh, &parts.segments, &parts.heat, &parts.search,
            parts.list.scroll(), &parts.bar.view, &parts.name.field, &parts.about.field, &parts.quit,
        ];
        for v in views { this.addSubview(v); }
        for b in parts.list.titles() { this.addSubview_positioned_relativeTo(b, NSWindowOrderingMode::Below, Some(parts.list.scroll())); }
        let _ = this.ivars().set(parts);
        this.place();
        this
    }

    fn draw(&self) {
        let (t, size) = (theme(), self.bounds().size);
        if let Some(p) = self.ivars().get() {
            fill(&t.hairline, MARGIN, p.list.scroll().frame().origin.y - 0.5, size.width - 2.0 * MARGIN, 0.5);
        }
        // The mark hangs in the margin, so the headline keeps its left edge.
        let color = match self.ivars().get().map(|p| p.tone.get()) {
            Some(Tone::Alert) => &t.signal,
            Some(Tone::Notice) => &t.power,
            _ => return,
        };
        fill(color, 7.0, HEADLINE_TOP + 9.0, 8.0, 8.0);
    }

    fn place(&self) {
        let Some(p) = self.ivars().get() else { return };
        let NSSize { width, height } = self.bounds().size;
        let w = width - 2.0 * MARGIN;
        self.place_headline();

        let recorder_y = HEADLINE_TOP + HEADLINE_H + GAP;
        let ai_h = if p.ai.isHidden() { 0.0 } else { ai::HEIGHT + GAP };
        let shared = height - recorder_y - ai_h - BAR_H - BAR_GAP - TOOLBAR_H - 2.0 * GAP;
        let recorder_h = (shared * 0.47).floor().clamp(recorder::MIN_HEIGHT, 340.0);
        p.recorder.setFrame(rect(MARGIN, recorder_y, w, recorder_h));

        let ai_y = recorder_y + recorder_h + GAP;
        p.ai.setFrame(rect(MARGIN, ai_y, w - REFRESH - GAP, ai::HEIGHT));
        p.ai_refresh.setFrame(rect(MARGIN + w - REFRESH, ai_y + ((ai::HEIGHT - REFRESH) / 2.0).floor(), REFRESH, REFRESH));
        p.ai_refresh.setHidden(p.ai.isHidden());

        let toolbar_y = recorder_y + recorder_h + GAP + ai_h;
        let segments = p.segments.frame().size;
        p.segments.setFrame(rect(MARGIN, toolbar_y + ((TOOLBAR_H - segments.height) / 2.0).floor(), segments.width, segments.height));
        p.heat.setFrame(rect(MARGIN + w - 220.0 - 2.0 * GAP - heat::WIDTH, toolbar_y, heat::WIDTH, heat::HEIGHT));
        p.search.setFrame(rect(MARGIN + w - 220.0, toolbar_y, 220.0, TOOLBAR_H));

        // Wider than the margins by the cells' own padding, so the text lines up with everything else.
        let (list_y, bar_y) = (toolbar_y + TOOLBAR_H + GAP / 2.0, height - BAR_H - BAR_GAP);
        // The list runs to the window edge, so its rows pass under the glass.
        p.list.place(rect(MARGIN - PAD, list_y, w + 2.0 * PAD, height - list_y));
        p.bar.view.setFrame(rect(BAR_GAP, bar_y, width - 2.0 * BAR_GAP, BAR_H));

        let button = p.quit.frame().size;
        p.quit.setFrame(rect(MARGIN + w - button.width, bar_y + ((BAR_H - button.height) / 2.0).floor(), button.width, button.height));
        let text_w = w - button.width - 2.0 * GAP - 4.0;
        p.name.field.setFrame(rect(MARGIN + 4.0 - FIELD_INSET, bar_y + 5.0, text_w, 17.0));
        p.about.field.setFrame(rect(MARGIN + 4.0 - FIELD_INSET, bar_y + 21.0, text_w, 30.0));
        self.setNeedsDisplay(true);
    }

    fn place_headline(&self) {
        let Some(p) = self.ivars().get() else { return };
        let w = self.bounds().size.width - 2.0 * MARGIN + 2.0 * FIELD_INSET;
        let x = MARGIN - FIELD_INSET;
        p.title.field.setFrame(rect(x, HEADLINE_TOP, w, TITLE_LINE));
        let detail_y = HEADLINE_TOP + TITLE_LINE + 4.0;
        p.detail.field.setFrame(rect(x, detail_y, w, HEADLINE_TOP + HEADLINE_H - detail_y));
    }

    fn show_headline(&self, h: &Headline) {
        let Some(p) = self.ivars().get() else { return };
        p.title.set(&h.title);
        p.detail.set(&h.detail);
        if p.tone.replace(h.tone) != h.tone { self.setNeedsDisplay(true); }
    }
}

// ---- App delegate ----

/// An app that was asked to quit and has not gone yet.
struct Pending { process: Retained<NSRunningApplication>, name: String, since: Instant }

/// What became of a quit request, shown in the strip.
struct Notice { key: String, name: String, text: String }

struct AppIvars {
    metric: Cell<Metric>,
    target: Cell<u8>,
    window: OnceCell<Retained<NSWindow>>,
    content: OnceCell<Retained<Content>>,
    engine: OnceCell<Engine>,
    sort_menu: OnceCell<Retained<NSMenu>>,
    target_menu: OnceCell<Retained<NSMenu>>,
    pending: RefCell<Option<Pending>>,
    notice: RefCell<Option<Notice>>,
    ready: Cell<bool>,
    usage: RefCell<Usage>,
    usage_asked: Cell<Option<Instant>>,
    usage_busy: Cell<bool>,
    ai_item: OnceCell<Retained<NSMenuItem>>,
    /// The one in the summary.
    refresh: OnceCell<Retained<NSButton>>,
    /// Behind the window and behind the summary.
    panes: RefCell<Vec<Pane>>,
    looks: OnceCell<Retained<NSSegmentedControl>>,
    updater: OnceCell<Retained<NSButton>>,
    status: OnceCell<Retained<NSStatusItem>>,
    panel: OnceCell<Retained<SummaryPanel>>,
    /// Sees clicks in other apps, only while the summary is open.
    clicks: RefCell<Option<Retained<AnyObject>>>,
    summary: OnceCell<Retained<Summary>>,
    capture: Option<Capture>,
}

define_class!(
    // SAFETY: NSObject may be subclassed freely; no Drop impl.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = AppIvars]
    struct App;

    unsafe impl NSObjectProtocol for App {}

    unsafe impl NSApplicationDelegate for App {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn launched(&self, _note: &NSNotification) { self.build(); }

        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn quits_with_window(&self, _app: &NSApplication) -> bool { false } // The menu bar icon stays.

        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn reopened(&self, _app: &NSApplication, _visible: bool) -> bool { self.open_window(); false }

        #[unsafe(method(applicationSupportsSecureRestorableState:))]
        fn secure_state(&self, _app: &NSApplication) -> bool { true }

        #[unsafe(method(applicationDidHide:))]
        fn hidden(&self, _note: &NSNotification) { self.update_visibility(); }

        #[unsafe(method(applicationDidUnhide:))]
        fn unhidden(&self, _note: &NSNotification) { self.update_visibility(); }
    }

    unsafe impl NSWindowDelegate for App {
        #[unsafe(method(windowWillClose:))]
        fn closing(&self, _note: &NSNotification) {
            // Without a window there is only the menu bar icon, so the Dock icon goes too.
            NSApplication::sharedApplication(self.mtm()).setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        }

        #[unsafe(method(windowDidChangeOcclusionState:))]
        fn occlusion(&self, _note: &NSNotification) { self.update_visibility(); }

        #[unsafe(method(windowDidMiniaturize:))]
        fn minimised(&self, _note: &NSNotification) { self.update_visibility(); }

        #[unsafe(method(windowDidDeminiaturize:))]
        fn restored(&self, _note: &NSNotification) { self.update_visibility(); }
    }

    impl App {
        #[unsafe(method(sortFromSegment:))]
        fn sort_from_segment(&self, sender: &NSSegmentedControl) {
            if let Some((m, ..)) = METRICS.get(sender.selectedSegment() as usize) { self.set_metric(*m); }
        }

        #[unsafe(method(sortFromMenu:))]
        fn sort_from_menu(&self, sender: &NSMenuItem) {
            if let Some((m, ..)) = METRICS.get(sender.tag() as usize) { self.set_metric(*m); }
        }

        #[unsafe(method(targetFromMenu:))]
        fn target_from_menu(&self, sender: &NSMenuItem) { self.set_target(sender.tag() as u8); }

        #[unsafe(method(findInList:))]
        fn find_in_list(&self, _sender: Option<&AnyObject>) {
            if let (Some(w), Some(p)) = (self.ivars().window.get(), self.parts()) { w.makeFirstResponder(Some(&p.search)); }
        }

        #[unsafe(method(searchChanged:))]
        fn search_changed(&self, sender: &NSSearchField) {
            if let Some(p) = self.parts() { p.list.set_query(&sender.stringValue().to_string()); }
        }

        #[unsafe(method(quitSelected:))]
        fn quit_selected(&self, _sender: Option<&AnyObject>) { self.ask_to_quit(); }

        #[unsafe(method(refreshAI:))]
        fn refresh_clicked(&self, _sender: Option<&AnyObject>) { self.follow_usage(true); }

        #[unsafe(method(toggleAI:))]
        fn ai_clicked(&self, _sender: Option<&AnyObject>) { self.toggle_ai(); }

        #[unsafe(method(checkForUpdate:))]
        fn check_clicked(&self, _sender: Option<&AnyObject>) { self.check_for_update(); }

        #[unsafe(method(lookFromSegment:))]
        fn look_from_segment(&self, sender: &NSSegmentedControl) {
            let Some((look, name)) = usize::try_from(sender.selectedSegment()).ok().and_then(|i| Look::ALL.get(i)) else { return };
            // SAFETY: a string is a valid defaults value.
            unsafe { NSUserDefaults::standardUserDefaults().setObject_forKey(Some(&NSString::from_str(name)), ns_string!("look")) };
            self.wear(*look);
        }

        #[unsafe(method(toggleSummary:))]
        fn toggle_summary(&self, _sender: Option<&AnyObject>) { self.show_summary(); }

        #[unsafe(method(openDetails:))]
        fn open_details(&self, _sender: Option<&AnyObject>) {
            self.close_summary();
            self.open_window();
        }
    }
);

fn own_pid() -> i32 { std::process::id() as i32 }

/// The group the Quit button would act on and its pid, or the reason there is none.
fn quit_target(s: &Selection) -> Result<(&Group, i32), String> {
    match s {
        Selection::None => Err(String::new()),
        Selection::Group(g) => quit_check(g, own_pid()).map(|pid| (g, pid)).map_err(str::to_string),
        Selection::Proc { proc, group } => {
            let pid = quit_check(group, own_pid()).map_err(str::to_string)?;
            if pid == proc.pid { Ok((group, pid)) }
            else { Err(format!("To quit it, select {} instead.", group.name)) }
        }
    }
}

fn runs_from_apple(p: &Proc) -> bool {
    let Some(path) = p.path.as_deref() else { return true };
    ["/System", "/usr/libexec", "/usr/sbin", "/usr/bin", "/sbin", "/bin", "/Library/Apple"].iter().any(|r| path.starts_with(r))
}

fn location(path: Option<&Path>) -> String {
    match path {
        Some(p) => format!("No description for this one. It runs from {}.", p.display()),
        None => "No description for this one.".into(),
    }
}

fn describe(s: &Selection) -> (String, String) {
    match s {
        Selection::None => (String::new(), String::new()),
        Selection::Group(g) => {
            let path = g.bundle_path.as_deref().or_else(|| g.procs.first()?.path.as_deref());
            (g.name.clone(), describe_group(g).map_or_else(|| location(path), str::to_string))
        }
        Selection::Proc { proc, group } => {
            let known = if runs_from_apple(proc) { describe_process(&proc.name) } else { None };
            let text = known.map_or_else(|| location(proc.path.as_deref()), str::to_string);
            (format!("{} (pid {}), part of {}", proc.name, proc.pid, group.name), text)
        }
    }
}

impl App {
    fn new(capture: Option<Capture>, mtm: MainThreadMarker) -> Retained<Self> {
        let defaults = NSUserDefaults::standardUserDefaults();
        let saved = defaults.stringForKey(&NSString::from_str(SORT_KEY)).map(|s| s.to_string());
        let saved = capture.as_ref().and_then(|c| c.sort.clone()).or(saved);
        let metric = METRICS.iter().find(|(_, _, id)| saved.as_deref() == Some(*id)).map_or(Metric::Cpu, |(m, ..)| *m);
        let saved = defaults.integerForKey(&NSString::from_str(TARGET_KEY));
        let target = TARGETS.into_iter().find(|t| isize::from(*t) == saved).unwrap_or(TARGETS[0]);
        let this = Self::alloc(mtm).set_ivars(AppIvars {
            metric: Cell::new(metric),
            target: Cell::new(target),
            window: OnceCell::new(),
            content: OnceCell::new(),
            engine: OnceCell::new(),
            sort_menu: OnceCell::new(),
            target_menu: OnceCell::new(),
            pending: RefCell::new(None),
            notice: RefCell::new(None),
            ready: Cell::new(false),
            usage: RefCell::default(),
            usage_asked: Cell::new(None),
            usage_busy: Cell::new(false),
            ai_item: OnceCell::new(),
            refresh: OnceCell::new(),
            panes: RefCell::default(),
            looks: OnceCell::new(),
            updater: OnceCell::new(),
            status: OnceCell::new(),
            panel: OnceCell::new(),
            clicks: RefCell::new(None),
            summary: OnceCell::new(),
            capture,
        });
        // SAFETY: init is NSObject's initialiser.
        unsafe { msg_send![super(this), init] }
    }

    fn parts(&self) -> Option<&Parts> { self.ivars().content.get()?.ivars().get() }

    fn build(&self) {
        let mtm = self.mtm();
        let ns_app = NSApplication::sharedApplication(mtm);
        self.build_menus(&ns_app, mtm);

        let content = Content::new(self.build_parts(mtm), mtm);
        // SAFETY: released by us, not on close, as set just below.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm), rect(0.0, 0.0, 900.0, 740.0 + TITLE_BAR),
                NSWindowStyleMask::Titled | NSWindowStyleMask::FullSizeContentView | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable | NSWindowStyleMask::Resizable,
                NSBackingStoreType::Buffered, false)
        };
        // SAFETY: the Retained in our ivars owns the window.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(ns_string!("Penline"));
        window.setTitlebarAppearsTransparent(true);
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
        window.setTabbingMode(NSWindowTabbingMode::Disallowed);
        window.setContentMinSize(NSSize::new(760.0, 580.0 + TITLE_BAR));
        let pane = Pane::new(Place::Window, self.ivars().capture.is_some(), mtm);
        let glass = pane.view.clone();
        self.ivars().panes.borrow_mut().push(pane);
        glass.setFrame(rect(0.0, 0.0, 900.0, 740.0 + TITLE_BAR));
        content.setFrame(rect(0.0, 0.0, 900.0, 740.0));
        content.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
        glass.addSubview(&content);
        window.setContentView(Some(&glass));
        self.build_looks(&window, mtm);
        window.setDelegate(Some(ProtocolObject::from_ref(self)));
        window.center();
        if let Some(c) = &self.ivars().capture {
            if let Some(size) = c.size { window.setContentSize(NSSize::new(size.width, size.height + TITLE_BAR)); }
        } else {
            window.setFrameUsingName(ns_string!("main"));
            window.setFrameAutosaveName(ns_string!("main"));
        }

        let _ = self.ivars().content.set(content);
        let _ = self.ivars().window.set(window.clone());
        self.mark_choices();
        self.show_selection();
        if let Some(p) = self.parts() { window.makeFirstResponder(Some(p.list.outline())); }
        if let Some(c) = &self.ivars().capture {
            if let (Some(p), Some(text)) = (self.parts(), &c.search) {
                p.search.setStringValue(&NSString::from_str(text));
                p.list.set_query(text);
            }
            // Never put on screen: the user may be working.
            if c.summary { self.build_summary(mtm); }
        } else {
            self.build_summary(mtm);
            window.makeKeyAndOrderFront(None);
            // Finder activates a bundled app by itself. Only the bare binary needs help.
            if NSBundle::mainBundle().bundleIdentifier().is_none() {
                #[allow(deprecated)] // The replacement does not bring an unbundled binary to the front.
                ns_app.activateIgnoringOtherApps(true);
            }
        }

        self.wear(self.saved_look());

        let _ = self.ivars().engine.set(Engine::start(self.ivars().target.get(), |snapshot| {
            DispatchQueue::main().exec_async(move || {
                // Nothing else empties the pool while no events arrive.
                autoreleasepool(|_| if let Some(a) = app() { a.show(snapshot); });
            });
        }));
    }

    fn build_looks(&self, window: &NSWindow, mtm: MainThreadMarker) {
        let labels = NSArray::from_retained_slice(&Look::ALL.map(|(_, name)| NSString::from_str(name)));
        // SAFETY: the action exists on this class, and the delegate lives as long as the process.
        let looks = unsafe {
            NSSegmentedControl::segmentedControlWithLabels_trackingMode_target_action(
                &labels, NSSegmentSwitchTracking::SelectOne, Some(self), Some(sel!(lookFromSegment:)), mtm)
        };
        looks.setControlSize(NSControlSize::Small);
        looks.setFont(Some(&theme().small));
        looks.setAccessibilityLabel(Some(ns_string!("Look")));
        looks.sizeToFit();
        let size = looks.frame().size;
        let holder = NSView::new(mtm);
        // SAFETY: as above.
        let updater = unsafe { NSButton::buttonWithTitle_target_action(ns_string!("Checking…"), Some(self), Some(sel!(checkForUpdate:)), mtm) };
        updater.setControlSize(NSControlSize::Small);
        updater.setFont(Some(&theme().small));
        updater.setToolTip(Some(ns_string!("Look for a newer Penline on GitHub")));
        // Sized for its longest title, so nothing moves while it works.
        updater.sizeToFit();
        let button = updater.frame().size;
        updater.setTitle(ns_string!("Update"));
        updater.setFrameOrigin(NSPoint::new(0.0, ((TITLE_BAR - button.height) / 2.0).floor()));
        let x = button.width + GAP;
        holder.setFrame(rect(0.0, 0.0, x + size.width + MARGIN, TITLE_BAR));
        looks.setFrameOrigin(NSPoint::new(x, ((TITLE_BAR - size.height) / 2.0).floor()));
        holder.addSubview(&updater);
        holder.addSubview(&looks);
        let _ = self.ivars().updater.set(updater);
        let accessory = NSTitlebarAccessoryViewController::new(mtm);
        accessory.setView(&holder);
        accessory.setLayoutAttribute(NSLayoutAttribute::Trailing);
        window.addTitlebarAccessoryViewController(&accessory);
        let _ = self.ivars().looks.set(looks);
    }

    // ---- Update ----

    fn updating(&self, title: Option<&str>) {
        let Some(b) = self.ivars().updater.get() else { return };
        b.setTitle(&NSString::from_str(title.unwrap_or("Update")));
        b.setEnabled(title.is_none());
    }

    fn check_for_update(&self) {
        if self.ivars().updater.get().is_none_or(|b| !b.isEnabled()) { return; }
        self.open_window(); // The menu works without a window, the answer needs one.
        self.updating(Some("Checking…"));
        std::thread::spawn(|| {
            let found = update::latest();
            DispatchQueue::main().exec_async(move || if let Some(a) = app() { a.show_update(found); });
        });
    }

    fn show_update(&self, found: Result<update::Release, &'static str>) {
        self.updating(None);
        let bundle = NSBundle::mainBundle();
        let mine = bundle.objectForInfoDictionaryKey(ns_string!("CFBundleShortVersionString"))
            .and_then(|v| v.downcast::<NSString>().ok()).map_or_else(|| env!("CARGO_PKG_VERSION").to_string(), |v| v.to_string());
        let release = match found {
            Ok(r) => r,
            Err(why) => return self.update_failed(why),
        };
        if update::parse_version(&release.version) <= update::parse_version(&mine) {
            return self.ask("Penline is up to date", &format!("You have version {mine}."), &["OK"], |_| {});
        }
        let title = format!("Update to Penline {}?", release.version);
        self.ask(&title, &format!("You have version {mine}. Penline downloads the new one from GitHub and opens again by itself."),
            &["Update", "Not Now"], move |a| a.install_update(release.clone()));
    }

    fn install_update(&self, release: update::Release) {
        self.updating(Some("Updating…"));
        let path = PathBuf::from(NSBundle::mainBundle().bundlePath().to_string());
        std::thread::spawn(move || {
            let done = update::install(&release, &path);
            DispatchQueue::main().exec_async(move || {
                let Some(a) = app() else { return };
                match done {
                    Ok(()) => {
                        update::reopen_after_quit(&path);
                        NSApplication::sharedApplication(a.mtm()).terminate(None);
                    }
                    Err(why) => { a.updating(None); a.update_failed(why); }
                }
            });
        });
    }

    fn update_failed(&self, why: &str) {
        let (button, page) = if why == update::BLOCKED { ("Open Settings", update::PERMISSION_PAGE) } else { ("Open Download Page", update::PAGE) };
        self.ask("Penline was not updated", why, &[button, "Cancel"], move |_| {
            if let Some(url) = NSURL::URLWithString(&NSString::from_str(page)) { NSWorkspace::sharedWorkspace().openURL(&url); }
        });
    }

    /// A question on the window. `yes` runs if the first button is chosen.
    fn ask(&self, title: &str, text: &str, buttons: &[&str], yes: impl Fn(&App) + 'static) {
        let Some(window) = self.ivars().window.get() else { return };
        let alert = NSAlert::new(self.mtm());
        alert.setMessageText(&NSString::from_str(title));
        alert.setInformativeText(&NSString::from_str(text));
        for (i, b) in buttons.iter().enumerate() {
            let button = alert.addButtonWithTitle(&NSString::from_str(b));
            if i == 1 { button.setKeyEquivalent(ns_string!("\u{1b}")); }
        }
        let answer = RcBlock::new(move |response: NSModalResponse| {
            if response != NSAlertFirstButtonReturn { return; }
            if let Some(a) = app() { yes(&a); }
        });
        alert.beginSheetModalForWindow_completionHandler(window, Some(&answer));
    }

    fn saved_look(&self) -> Look {
        let asked = std::env::var("MAC_MONITOR_LOOK").ok();
        let saved = NSUserDefaults::standardUserDefaults().stringForKey(ns_string!("look")).map(|s| s.to_string());
        asked.or(saved).and_then(|n| Look::from_name(&n)).unwrap_or(Look::Glass)
    }

    fn wear(&self, look: Look) {
        // The whole app follows: window, summary and questions.
        NSApplication::sharedApplication(self.mtm()).setAppearance(look.appearance().as_deref());
        for pane in self.ivars().panes.borrow().iter() { pane.wear(look); }
        if let Some(p) = self.ivars().panel.get() { p.setAppearance(look.appearance().as_deref()); }
        if let Some(p) = self.parts() { p.bar.wear(look); }
        if let Some(c) = self.ivars().looks.get() { c.setSelectedSegment(look as isize); }
    }

    fn build_parts(&self, mtm: MainThreadMarker) -> Parts {
        let t = theme();
        let labels = NSArray::from_retained_slice(&METRICS.map(|(_, name, _)| NSString::from_str(name)));
        // SAFETY: the actions exist on this class with matching sender types. Controls do not
        // retain their target; the delegate lives as long as the process.
        let (segments, quit) = unsafe {
            (NSSegmentedControl::segmentedControlWithLabels_trackingMode_target_action(
                &labels, NSSegmentSwitchTracking::SelectOne, Some(self), Some(sel!(sortFromSegment:)), mtm),
             NSButton::buttonWithTitle_target_action(ns_string!("Quit…"), Some(self), Some(sel!(quitSelected:)), mtm))
        };
        segments.setAccessibilityLabel(Some(ns_string!("Sort by")));
        segments.sizeToFit();
        quit.sizeToFit();
        quit.setEnabled(false);

        let bar = Pane::new(Place::Bar, self.ivars().capture.is_some(), mtm);

        let search = NSSearchField::new(mtm);
        search.setPlaceholderString(Some(ns_string!("Name or pid")));
        search.setSendsSearchStringImmediately(true);
        // SAFETY: as above.
        unsafe {
            search.setTarget(Some(self));
            search.setAction(Some(sel!(searchChanged:)));
        }

        let parts = Parts {
            title: Label::new(&t.title, &t.ink, 1, mtm),
            detail: Label::new(&t.body, &t.quiet, 2, mtm),
            recorder: Recorder::new(mtm), ai: AiUsage::new(mtm),
            heat: Heat::new(mtm),
            ai_refresh: self.refresh_button(mtm),
            segments,
            search,
            list: List::new(self.ivars().metric.get(), mtm),
            name: Label::new(&t.body_strong, &t.ink, 1, mtm),
            about: Label::new(&t.small, &t.quiet, 2, mtm),
            bar,
            quit,
            tone: Cell::new(Tone::Calm),
        };
        parts.title.set("Reading...");
        parts
    }

    // ---- Snapshots ----

    fn show(&self, s: Snapshot) {
        let (Some(content), Some(p)) = (self.ivars().content.get(), self.parts()) else { return };
        self.ivars().ready.set(true);
        self.follow_usage(false);
        if let (true, Some(v)) = (self.summary_open() || self.ivars().capture.is_some(), self.ivars().summary.get()) { v.update(&s); }
        if self.ivars().capture.is_none() && !self.window_visible() { return; }
        content.show_headline(&headline(&s));
        p.recorder.update(&s);
        p.heat.update(&s);
        self.follow_pending();
        // Ends by refreshing the strip.
        p.list.update(s.groups);
        if let (Some(c), Some(window)) = (&self.ivars().capture, self.ivars().window.get()) {
            match c.step() {
                Step::Wait => {}
                Step::Arrange => if c.open_first { p.list.open_first(); },
                Step::Shoot => match self.ivars().summary.get() {
                    Some(v) => c.shoot_and_exit(v),
                    None => if let Some(v) = window.contentView() { c.shoot_and_exit(&v) },
                },
            }
        }
    }

    fn update_visibility(&self) {
        if self.ivars().capture.is_some() { return; } // Its window is never on screen.
        let Some(engine) = self.ivars().engine.get() else { return };
        engine.set_visible(self.window_visible() || self.summary_open());
        self.follow_usage(false);
    }

    // ---- Claude and Codex ----

    /// Asks the tools again when it is time and someone is looking, or `now` because of a click.
    fn follow_usage(&self, now: bool) {
        let iv = self.ivars();
        if iv.usage_busy.get() || !(iv.capture.is_some() || self.window_visible() || self.summary_open()) { return; }
        let age = iv.usage_asked.get().map(|t| t.elapsed());
        if !now && age.is_some_and(|a| a < USAGE_EVERY) { return; }
        if NSUserDefaults::standardUserDefaults().boolForKey(&NSString::from_str(HIDE_AI_KEY)) { return; }
        iv.usage_asked.set(Some(Instant::now()));
        let next = iv.usage.borrow().checking(age.is_none_or(|a| a > USAGE_OLD));
        let nothing = next.shown().next().is_none();
        self.set_usage(next);
        if nothing { return; }
        self.usage_working(true);
        std::thread::spawn(|| {
            let (claude, codex) = usage::read();
            DispatchQueue::main().exec_async(move || {
                let Some(a) = app() else { return };
                a.usage_working(false);
                // Switched off while waiting.
                if a.ivars().usage_asked.get().is_none() { return; }
                let next = a.ivars().usage.borrow().answered(claude, codex);
                a.set_usage(next);
            });
        });
    }

    /// The refresh buttons are grey while the tools are being asked.
    fn usage_working(&self, working: bool) {
        self.ivars().usage_busy.set(working);
        for b in [self.parts().map(|p| &p.ai_refresh), self.ivars().refresh.get()].into_iter().flatten() { b.setEnabled(!working); }
    }

    fn refresh_button(&self, mtm: MainThreadMarker) -> Retained<NSButton> {
        let words = ns_string!("Refresh Claude and Codex usage");
        let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(ns_string!("arrow.clockwise"), Some(words)).unwrap_or_default();
        // SAFETY: the action exists on this class, and the delegate lives as long as the process.
        let b = unsafe { NSButton::buttonWithImage_target_action(&image, Some(self), Some(sel!(refreshAI:)), mtm) };
        b.setBordered(false);
        b.setContentTintColor(Some(&theme().quiet));
        b.setToolTip(Some(words));
        b.setAccessibilityLabel(Some(words));
        b
    }

    fn set_usage(&self, usage: Usage) {
        let iv = self.ivars();
        if let Some(p) = self.parts() { p.ai.update(&usage); }
        if let Some(c) = iv.content.get() { c.place(); }
        if let Some(s) = iv.summary.get() {
            s.update_usage(&usage);
            let size = NSSize::new(summary::WIDTH, summary::height(&usage));
            if let Some(p) = iv.panel.get() {
                // Grows down from the menu bar.
                let old = p.frame();
                p.setFrame_display(rect(old.origin.x, old.origin.y + old.size.height - size.height, size.width, size.height), true);
            }
            s.setFrame(rect(0.0, summary::BUTTONS_H, size.width, size.height - summary::BUTTONS_H));
            if let Some(b) = iv.refresh.get() { b.setHidden(usage.shown().next().is_none()); }
        }
        *iv.usage.borrow_mut() = usage;
    }

    fn toggle_ai(&self) {
        let (defaults, key) = (NSUserDefaults::standardUserDefaults(), NSString::from_str(HIDE_AI_KEY));
        let hide = !defaults.boolForKey(&key);
        defaults.setBool_forKey(hide, &key);
        if let Some(i) = self.ivars().ai_item.get() { i.setState(if hide { NSControlStateValueOff } else { NSControlStateValueOn }); }
        self.ivars().usage_asked.set(None);
        if hide { self.set_usage(Usage::default()) } else { self.follow_usage(false) }
    }

    fn window_visible(&self) -> bool {
        let Some(window) = self.ivars().window.get() else { return false };
        let hidden = NSApplication::sharedApplication(self.mtm()).isHidden();
        !hidden && window.isVisible() && !window.isMiniaturized() && window.occlusionState().contains(NSWindowOcclusionState::Visible)
    }

    // ---- Menu bar ----

    fn summary_open(&self) -> bool { self.ivars().panel.get().is_some_and(|p| p.isVisible()) }

    fn build_summary(&self, mtm: MainThreadMarker) {
        use summary::{BUTTONS_H, WIDTH};
        let height = summary::height(&self.ivars().usage.borrow());
        // Left-most of the icons by default: the number is the distance from the right. A Command-drag wins later.
        let (defaults, key) = (NSUserDefaults::standardUserDefaults(), ns_string!("NSStatusItem Preferred Position Penline"));
        if self.ivars().capture.is_none() && defaults.objectForKey(key).is_none() { defaults.setInteger_forKey(5000, key); }
        let status = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        status.setAutosaveName(Some(ns_string!("Penline")));
        if let Some(b) = status.button(mtm) {
            b.setImage(Some(&summary::icon()));
            b.setToolTip(Some(ns_string!("Penline")));
            // SAFETY: the action exists on this class, and the delegate lives as long as the process.
            unsafe {
                b.setTarget(Some(self));
                b.setAction(Some(sel!(toggleSummary:)));
            }
        }

        let pane = Pane::new(Place::Summary, self.ivars().capture.is_some(), mtm);
        let view = pane.view.clone();
        self.ivars().panes.borrow_mut().push(pane);
        view.setFrame(rect(0.0, 0.0, WIDTH, height));
        let body = Summary::new(mtm);
        body.setFrame(rect(0.0, BUTTONS_H, WIDTH, height - BUTTONS_H));
        // SAFETY: as above.
        let (details, quit) = unsafe {
            (NSButton::buttonWithTitle_target_action(ns_string!("Details"), Some(self), Some(sel!(openDetails:)), mtm),
             NSButton::buttonWithTitle_target_action(ns_string!("Quit Penline"), None, Some(sel!(terminate:)), mtm))
        };
        details.setKeyEquivalent(ns_string!("\r"));
        details.setBezelColor(Some(&theme().power));
        details.setFrame(rect(WIDTH - 16.0 - 96.0, 12.0, 96.0, 26.0));
        quit.setBordered(false);
        quit.setContentTintColor(Some(&theme().quiet));
        quit.setFont(Some(&theme().small));
        quit.sizeToFit();
        quit.setFrameOrigin(NSPoint::new(16.0, 12.0 + ((26.0 - quit.frame().size.height) / 2.0).floor()));
        let refresh = self.refresh_button(mtm);
        refresh.setFrame(rect(WIDTH - 16.0 - 96.0 - GAP - REFRESH, 12.0 + (26.0 - REFRESH) / 2.0, REFRESH, REFRESH));
        refresh.setHidden(self.ivars().usage.borrow().shown().next().is_none());
        refresh.setEnabled(!self.ivars().usage_busy.get());
        for v in [&*body as &NSView, &quit, &refresh, &details] { view.addSubview(v); }
        let _ = self.ivars().refresh.set(refresh);

        let _ = self.ivars().status.set(status);
        let _ = self.ivars().summary.set(body);
        let _ = self.ivars().panel.set(SummaryPanel::new(&view, mtm));
    }

    /// Where the icon is on the screen, and the screen it is on.
    fn icon_place(&self) -> Option<(NSRect, NSRect)> {
        let button = self.ivars().status.get()?.button(self.mtm())?;
        let window = button.window()?;
        let icon = window.convertRectToScreen(button.convertRect_toView(button.bounds(), None));
        Some((icon, window.screen().or_else(|| NSScreen::mainScreen(self.mtm()))?.frame()))
    }

    fn show_summary(&self) {
        let iv = self.ivars();
        if self.summary_open() { return self.close_summary(); }
        let (Some(panel), Some(body), Some((icon, screen))) = (iv.panel.get(), iv.summary.get(), self.icon_place()) else { return };
        body.drop_stale();
        panel.setFrame_display(panel::place(icon, screen, panel.frame().size), true);
        // Penline does not become the active app, so the desktop and the big window stay as they are.
        panel.orderFrontRegardless();
        panel.makeKeyWindow();
        // Otherwise Quit has the focus, and the space bar would press it.
        panel.makeFirstResponder(None);
        let away = RcBlock::new(|_: NonNull<NSEvent>| clicked_away());
        *iv.clicks.borrow_mut() = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(
            NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown | NSEventMask::OtherMouseDown, &away);
        self.update_visibility();
    }

    fn close_summary(&self) {
        // Taken out first: hiding the panel comes back here through `clicked_away`.
        let clicks = self.ivars().clicks.borrow_mut().take();
        // SAFETY: this is the monitor made in `show_summary`, removed once.
        if let Some(m) = clicks { unsafe { NSEvent::removeMonitor(&m) } }
        if !self.summary_open() { return; }
        if let Some(p) = self.ivars().panel.get() { p.orderOut(None); }
        self.update_visibility();
    }

    fn clicked_away(&self) {
        let pressed = NSEvent::pressedMouseButtons() != 0;
        if self.icon_place().is_some_and(|(icon, _)| panel::is_icon_press(icon, NSEvent::mouseLocation(), pressed)) { return; }
        self.close_summary();
    }

    fn open_window(&self) {
        let Some(window) = self.ivars().window.get() else { return };
        let ns_app = NSApplication::sharedApplication(self.mtm());
        ns_app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        if window.isMiniaturized() { window.deminiaturize(None); }
        window.makeKeyAndOrderFront(None);
        ns_app.activate();
        self.update_visibility();
    }

    // ---- Choices ----

    fn set_metric(&self, m: Metric) {
        self.ivars().metric.set(m);
        if let Some((_, _, id)) = METRICS.iter().find(|(k, ..)| *k == m) {
            // SAFETY: a string is a valid defaults value.
            unsafe { NSUserDefaults::standardUserDefaults().setObject_forKey(Some(&NSString::from_str(id)), &NSString::from_str(SORT_KEY)) };
        }
        self.mark_choices();
        if let Some(p) = self.parts() { p.list.set_metric(m); }
    }

    fn set_target(&self, percent: u8) {
        self.ivars().target.set(percent);
        NSUserDefaults::standardUserDefaults().setInteger_forKey(isize::from(percent), &NSString::from_str(TARGET_KEY));
        self.mark_choices();
        if let Some(e) = self.ivars().engine.get() { e.set_target(percent); }
    }

    fn mark_choices(&self) {
        let iv = self.ivars();
        let index = METRICS.iter().position(|(m, ..)| *m == iv.metric.get()).unwrap_or(0) as isize;
        if let Some(p) = self.parts() { p.segments.setSelectedSegment(index); }
        for (menu, on) in [(&iv.sort_menu, index), (&iv.target_menu, isize::from(iv.target.get()))] {
            let Some(menu) = menu.get() else { continue };
            for item in menu.itemArray().iter() {
                // Other items in the View menu keep tag -1.
                if item.tag() >= 0 {
                    item.setState(if item.tag() == on { NSControlStateValueOn } else { NSControlStateValueOff });
                }
            }
        }
    }

    // ---- Bottom strip and quitting ----

    fn show_selection(&self) {
        let Some(p) = self.parts() else { return };
        let selection = p.list.selection();
        let key = match &selection {
            Selection::None => None,
            Selection::Group(g) | Selection::Proc { group: g, .. } => Some(g.key.as_str()),
        };
        // The outcome of a quit stays until another app is selected.
        let notice = {
            let mut notice = self.ivars().notice.borrow_mut();
            if notice.as_ref().is_some_and(|n| key.is_some_and(|k| k != n.key)) { *notice = None; }
            notice.as_ref().map(|n| (n.name.clone(), n.text.clone()))
        };
        let target = quit_target(&selection);
        p.quit.setEnabled(target.is_ok());
        let reason = target.err().unwrap_or_default();
        p.quit.setToolTip((!reason.is_empty()).then(|| NSString::from_str(&reason)).as_deref());

        let (name, mut text): (String, String) = match (notice, &selection) {
            (Some(n), _) => n,
            (None, Selection::None) if !self.ivars().ready.get() => ("Reading...".into(), String::new()),
            (None, Selection::None) if p.list.is_empty() => ("Nothing matches".into(), "Try another name or pid.".into()),
            (None, Selection::None) => ("Nothing selected".into(), "Select an app or process to see what it is.".into()),
            (None, s) => describe(s),
        };
        if !reason.is_empty() {
            text.push(' ');
            text += &reason;
        }
        p.name.set(&name);
        p.about.set(&text);
    }

    fn ask_to_quit(&self) {
        let (Some(p), Some(window)) = (self.parts(), self.ivars().window.get()) else { return };
        let selection = p.list.selection();
        let Ok((group, pid)) = quit_target(&selection) else { return };
        let (key, name) = (group.key.clone(), group.name.clone());

        let alert = NSAlert::new(self.mtm());
        alert.setMessageText(&NSString::from_str(&format!("Quit {name}?")));
        alert.setInformativeText(ns_string!("It will be asked to close normally and can ask you to save."));
        // No key confirms the quit by accident. AppKit gives a button titled Cancel the Escape key.
        alert.addButtonWithTitle(ns_string!("Quit")).setKeyEquivalent(ns_string!(""));
        alert.addButtonWithTitle(ns_string!("Cancel"));
        let answer = RcBlock::new(move |response: NSModalResponse| {
            if response != NSAlertFirstButtonReturn { return; }
            if let Some(a) = app() { a.quit(&key, &name, pid); }
        });
        alert.beginSheetModalForWindow_completionHandler(window, Some(&answer));
    }

    /// Checks everything again, because the sheet may have been open for a long time.
    fn quit(&self, key: &str, name: &str, pid: i32) {
        let Some(p) = self.parts() else { return };
        let allowed = p.list.group(key).filter(|g| quit_check(g, own_pid()) == Ok(pid));
        let process = NSRunningApplication::runningApplicationWithProcessIdentifier(pid);
        let (Some(group), Some(process)) = (allowed, process) else {
            return self.set_notice(key, name, "It has already closed or restarted, so nothing was done.");
        };
        let same_path = process.bundleURL().and_then(|u| u.path())
            .is_some_and(|path| group.bundle_path.as_deref() == Some(Path::new(&path.to_string())));
        let id = process.bundleIdentifier().map(|s| s.to_string());
        if !same_path && (id.is_none() || id != group.bundle_id) {
            return self.set_notice(key, name, "Another app now uses this process number, so nothing was done.");
        }
        if process.terminate() {
            *self.ivars().pending.borrow_mut() = Some(Pending { process, name: name.into(), since: Instant::now() });
            self.set_notice(key, name, "Asked to quit. It may want you to save first.");
        } else {
            self.set_notice(key, name, "macOS could not pass on the request to quit. The app is still open.");
        }
    }

    fn set_notice(&self, key: &str, name: &str, text: &str) {
        *self.ivars().notice.borrow_mut() = Some(Notice { key: key.into(), name: name.into(), text: text.into() });
        self.show_selection();
    }

    /// Runs with each snapshot, so no timer is needed.
    fn follow_pending(&self) {
        let mut pending = self.ivars().pending.borrow_mut();
        let Some(p) = pending.as_ref() else { return };
        let gone = p.process.isTerminated();
        let text = if gone { "It has quit." }
            else if p.since.elapsed() >= QUIT_PATIENCE { "It is still open. It may be waiting for your answer, for example about saving." }
            else { return };
        // Only if the strip still speaks of this app. The list update that follows shows it.
        if let Some(n) = self.ivars().notice.borrow_mut().as_mut().filter(|n| n.name == p.name) { n.text = text.into(); }
        if gone { *pending = None; }
    }

    // ---- Menus ----

    fn build_menus(&self, ns_app: &NSApplication, mtm: MainThreadMarker) {
        let bar = NSMenu::new(mtm);
        let submenu = |parent: &NSMenu, title: &str| {
            let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
            let holder = add(parent, title, None, "");
            holder.setSubmenu(Some(&menu));
            menu
        };
        let separator = |menu: &NSMenu| {
            let s = NSMenuItem::separatorItem(mtm);
            s.setTag(-1);
            menu.addItem(&s);
        };

        let main = submenu(&bar, "Penline");
        add(&main, "About Penline", Some(sel!(orderFrontStandardAboutPanel:)), "");
        add(&main, "Check for Update…", Some(sel!(checkForUpdate:)), "");
        separator(&main);
        add(&main, "Hide Penline", Some(sel!(hide:)), "h");
        add(&main, "Hide Others", Some(sel!(hideOtherApplications:)), "h")
            .setKeyEquivalentModifierMask(NSEventModifierFlags::Command | NSEventModifierFlags::Option);
        add(&main, "Show All", Some(sel!(unhideAllApplications:)), "");
        separator(&main);
        add(&main, "Quit Penline", Some(sel!(terminate:)), "q");

        let edit = submenu(&bar, "Edit");
        add(&edit, "Cut", Some(sel!(cut:)), "x");
        add(&edit, "Copy", Some(sel!(copy:)), "c");
        add(&edit, "Paste", Some(sel!(paste:)), "v");
        add(&edit, "Select All", Some(sel!(selectAll:)), "a");

        let view = submenu(&bar, "View");
        for (i, (_, name, _)) in METRICS.iter().enumerate() {
            let item = add(&view, &format!("Sort by {name}"), Some(sel!(sortFromMenu:)), &(i + 1).to_string());
            item.setTag(i as isize);
            // SAFETY: the action takes an NSMenuItem, and the delegate outlives the menu.
            unsafe { item.setTarget(Some(self)) };
        }
        separator(&view);
        let ai = add(&view, "Show AI Usage", Some(sel!(toggleAI:)), "");
        ai.setTag(-1);
        // SAFETY: as above.
        unsafe { ai.setTarget(Some(self)) };
        let hidden = NSUserDefaults::standardUserDefaults().boolForKey(&NSString::from_str(HIDE_AI_KEY));
        ai.setState(if hidden { NSControlStateValueOff } else { NSControlStateValueOn });
        let _ = self.ivars().ai_item.set(ai);
        let again = add(&view, "Refresh AI Usage", Some(sel!(refreshAI:)), "r");
        again.setTag(-1);
        // SAFETY: as above.
        unsafe { again.setTarget(Some(self)) };
        let find = add(&view, "Find", Some(sel!(findInList:)), "f");
        // SAFETY: as above.
        unsafe { find.setTarget(Some(self)) };
        separator(&view);
        let targets = submenu(&view, "Battery Target");
        for percent in TARGETS {
            let item = add(&targets, &format!("{percent}%"), Some(sel!(targetFromMenu:)), "");
            item.setTag(isize::from(percent));
            // SAFETY: as above.
            unsafe { item.setTarget(Some(self)) };
        }

        let window = submenu(&bar, "Window");
        add(&window, "Close", Some(sel!(performClose:)), "w");
        add(&window, "Minimize", Some(sel!(performMiniaturize:)), "m");
        add(&window, "Zoom", Some(sel!(performZoom:)), "");

        ns_app.setMainMenu(Some(&bar));
        ns_app.setWindowsMenu(Some(&window));
        let _ = self.ivars().sort_menu.set(view);
        let _ = self.ivars().target_menu.set(targets);
    }
}

/// Adds an item with tag -1 and no target, so it goes to whatever has the focus.
fn add(menu: &NSMenu, title: &str, action: Option<Sel>, key: &str) -> Retained<NSMenuItem> {
    // SAFETY: the actions used here are standard ones, or ours with a matching sender type.
    let item = unsafe { menu.addItemWithTitle_action_keyEquivalent(&NSString::from_str(title), action, &NSString::from_str(key)) };
    item.setTag(-1);
    item
}
