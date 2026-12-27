//! The small summary under the menu bar icon, and the icon itself.
use super::theme::{Style, fill, rect, theme};
use crate::{explain::*, model::*};
use block2::RcBlock;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained, runtime::Bool};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::{cell::RefCell, time::{Duration, Instant}};

pub const WIDTH: f64 = 288.0;
pub const HEIGHT: f64 = 262.0;
/// Room at the bottom for the buttons.
pub const BUTTONS_H: f64 = 46.0;
const PAD: f64 = 16.0;
/// Older numbers are not shown as if they were current.
const STALE: Duration = Duration::from_secs(8);

pub struct Brief {
    at: Instant,
    title: String,
    cpu: CpuTotal,
    memory: Memory,
    battery: Option<Battery>,
    most_cpu: Option<(String, String)>,
    most_memory: Option<(String, String)>,
}

define_class!(
    // SAFETY: NSView may be subclassed freely; no Drop impl.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = RefCell<Option<Brief>>]
    pub struct Summary;

    impl Summary {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool { true }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) { self.draw(); }
    }
);

fn top(groups: &[Group], m: Metric) -> Option<(&Group, f64)> {
    groups.iter().filter_map(|g| Some((g, g.value(m)?))).max_by(|a, b| a.1.total_cmp(&b.1))
}

impl Summary {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RefCell::new(None));
        // SAFETY: initWithFrame: is NSView's designated initialiser.
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: rect(0.0, 0.0, WIDTH, HEIGHT)] };
        this.setAccessibilityElement(true);
        // SAFETY: the role constant is always present.
        this.setAccessibilityRole(Some(unsafe { NSAccessibilityImageRole }));
        this.setAccessibilityLabel(Some(ns_string!("Reading...")));
        this
    }

    pub fn update(&self, s: &Snapshot) {
        let brief = Brief {
            at: s.at,
            title: headline(s).title,
            cpu: s.cpu, memory: s.memory, battery: s.battery,
            most_cpu: top(&s.groups, Metric::Cpu).map(|(g, v)| (g.name.clone(), fmt_cpu(v))),
            most_memory: top(&s.groups, Metric::Memory).map(|(g, v)| (g.name.clone(), fmt_bytes(v as u64))),
        };
        let mut words = format!("{} CPU {:.0}%. Memory {} of {}.", brief.title, s.cpu.busy(), fmt_bytes(s.memory.used), fmt_bytes(s.memory.total));
        if let Some(b) = &s.battery { words += &format!(" Battery {}%. {}.", b.percent, fmt_power(b)); }
        self.setAccessibilityLabel(Some(&NSString::from_str(&words)));
        *self.ivars().borrow_mut() = Some(brief);
        self.setNeedsDisplay(true);
    }

    /// Call when it opens. The next reading arrives within about a second.
    pub fn drop_stale(&self) {
        let stale = self.ivars().borrow().as_ref().is_some_and(|b| b.at.elapsed() > STALE);
        if stale { *self.ivars().borrow_mut() = None; }
        self.setNeedsDisplay(true);
    }

    fn draw(&self) {
        let (t, w) = (theme(), WIDTH - 2.0 * PAD);
        let brief = self.ivars().borrow();
        let Some(b) = brief.as_ref() else { return t.label.draw("Reading...", PAD, 14.0, w, 17.0) };
        t.label.draw(&b.title, PAD, 14.0, w, 17.0);

        let busy = b.cpu.busy();
        meter(42.0, "CPU", &format!("{busy:.0}%"), busy / 100.0, &t.cpu);
        let total = fmt_bytes(b.memory.total).replace(".0 ", " ");
        let tight = b.memory.pressure != Pressure::Normal;
        meter(74.0, "Memory", &format!("{} of {total}", fmt_bytes(b.memory.used)),
            b.memory.used as f64 / b.memory.total.max(1) as f64, if tight { &t.signal } else { &t.memory });
        if let Some(b) = &b.battery {
            let low = b.state == ChargeState::OnBattery && b.percent <= 20;
            meter(106.0, "Battery", &format!("{}%", b.percent), f64::from(b.percent) / 100.0, if low { &t.signal } else { &t.power });
            let line = fmt_power(b);
            let style = if line.starts_with("Charging") { &t.note_charging } else { &t.note_ink };
            style.draw(&line, PAD, 134.0, w, 14.0);
            let second = if b.state == ChargeState::OnBattery { Some(fmt_target(b)) } else { fmt_input(b) };
            t.note.draw(&second.unwrap_or_default(), PAD, 149.0, w, 14.0);
        }

        fill(&t.hairline, PAD, 171.0, w, 0.5);
        for (y, label, most) in [(178.0, "Most memory", &b.most_memory), (195.0, "Most CPU", &b.most_cpu)] {
            let Some((name, value)) = most else { continue };
            t.note.draw(label, PAD, y, 80.0, 14.0);
            t.note_ink.draw(name, PAD + 80.0, y, w - 80.0 - 58.0, 14.0);
            t.note_right.draw(value, WIDTH - PAD - 56.0, y, 56.0, 14.0);
        }
    }
}

fn meter(y: f64, name: &str, value: &str, share: f64, color: &NSColor) {
    let (t, w) = (theme(), WIDTH - 2.0 * PAD);
    let right: &Style = &t.row_value[0];
    t.unit.draw(name, PAD, y, 80.0, 17.0);
    right.draw(value, PAD + 80.0, y, w - 80.0, 17.0);
    fill(&t.grid, PAD, y + 19.0, w, 4.0);
    fill(color, PAD, y + 19.0, (w * share.clamp(0.0, 1.0)).max(2.0), 4.0);
}

/// A yellow badge with the pen trace. Yellow on its own would vanish on a light menu bar.
pub fn icon() -> Retained<NSImage> {
    let draw = RcBlock::new(|r: NSRect| -> Bool {
        let badge = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(rect(0.5, 0.5, r.size.width - 1.0, r.size.height - 1.0), 4.5, 4.5);
        NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 0.79, 0.12, 1.0).set();
        badge.fill();
        NSColor::colorWithSRGBRed_green_blue_alpha(0.13, 0.12, 0.08, 1.0).set();
        let p = |x: f64, y: f64| NSPoint::new(x, y);
        let line = NSBezierPath::bezierPath();
        line.setLineWidth(1.7);
        line.setLineCapStyle(NSLineCapStyle::Round);
        line.moveToPoint(p(3.2, 5.0));
        line.curveToPoint_controlPoint1_controlPoint2(p(8.6, 11.4), p(6.4, 4.6), p(6.0, 11.4));
        line.curveToPoint_controlPoint1_controlPoint2(p(13.6, 8.0), p(11.0, 11.4), p(10.8, 8.0));
        line.stroke();
        NSBezierPath::bezierPathWithOvalInRect(rect(12.6, 6.2, 3.6, 3.6)).fill();
        Bool::YES
    });
    let image = NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(19.0, 16.0), false, &draw);
    image.setAccessibilityDescription(Some(ns_string!("Penline")));
    image
}
