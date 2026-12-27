//! Claude and Codex limits in the full window: five hours and week, side by side.
use super::theme::{fill, rect, theme};
use crate::usage::{Limit, Side, Usage};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::RefCell;

pub const HEIGHT: f64 = 40.0;
/// From here on the number itself turns red.
pub const HIGH: f64 = 80.0;
const GAP: f64 = 32.0;

define_class!(
    // SAFETY: NSView may be subclassed freely; no Drop impl.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = RefCell<Usage>]
    pub struct AiUsage;

    impl AiUsage {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool { true }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) { self.draw(); }
    }
);

pub fn color(name: &str) -> &'static NSColor {
    if name == "Claude" { &theme().claude } else { &theme().codex }
}

/// "Claude, 5 hours 26% used, resets 10:40pm, week 16% used, resets Dec 29 at 6am."
pub fn words(usage: &Usage) -> String {
    let one = |name: &str, l: &Option<Limit>| l.as_ref().map(|l| {
        format!(", {name} {:.0}% used{}", l.used, l.resets.as_ref().map(|r| format!(", resets {r}")).unwrap_or_default())
    }).unwrap_or_default();
    usage.shown().map(|(name, side)| match side {
        Side::Known(l) => format!(" {name}{}{}.", one("5 hours", &l.five_hours), one("week", &l.week)),
        Side::Failed => format!(" {name} usage not available."),
        _ => format!(" {name} usage is being checked."),
    }).collect()
}

impl AiUsage {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RefCell::default());
        // SAFETY: initWithFrame: is NSView's designated initialiser.
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: rect(0.0, 0.0, 100.0, HEIGHT)] };
        this.setAccessibilityElement(true);
        // SAFETY: the role constant is always present.
        this.setAccessibilityRole(Some(unsafe { NSAccessibilityImageRole }));
        this.setHidden(true);
        this
    }

    pub fn update(&self, usage: &Usage) {
        self.setAccessibilityLabel(Some(&NSString::from_str(words(usage).trim())));
        self.setHidden(usage.shown().next().is_none());
        *self.ivars().borrow_mut() = usage.clone();
        self.setNeedsDisplay(true);
    }

    fn draw(&self) {
        let t = theme();
        let usage = self.ivars().borrow();
        let half = ((self.bounds().size.width - GAP) / 2.0).floor();
        for (i, (name, side)) in usage.shown().enumerate() {
            let x = i as f64 * (half + GAP);
            t.label.draw(name, x, 0.0, 60.0, 17.0);
            let limits = match side {
                Side::Known(l) => l,
                Side::Failed => { t.note.draw("Not available right now", x + 64.0, 2.0, half - 64.0, 14.0); continue }
                _ => { t.note.draw("Checking…", x + 64.0, 2.0, half - 64.0, 14.0); continue }
            };
            let rows = [("5 hours", &limits.five_hours), ("Week", &limits.week)];
            for (row, (label, limit)) in rows.into_iter().filter_map(|(n, l)| Some((n, l.as_ref()?))).enumerate() {
                let y = 2.0 + 20.0 * row as f64;
                t.note.draw(label, x + 64.0, y, 48.0, 14.0);
                let (from, resets_w) = (x + 114.0, 138.0);
                let bar = (x + half - resets_w - 40.0 - from).max(20.0);
                fill(&t.grid, from, y + 5.0, bar, 5.0);
                let share = (limit.used / 100.0).clamp(0.0, 1.0);
                if share > 0.0 { fill(color(name), from, y + 5.0, (bar * share).max(2.0), 5.0); }
                let style = if limit.used >= HIGH { &t.note_signal } else { &t.note_ink };
                style.draw(&format!("{:.0}%", limit.used), from + bar + 8.0, y, 34.0, 14.0);
                if let Some(r) = &limit.resets { t.note_right.draw(&format!("resets {r}"), x + half - resets_w, y, resets_w, 14.0); }
            }
        }
    }
}
