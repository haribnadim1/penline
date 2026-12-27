//! The strip chart: CPU, memory and power on one shared five-minute time axis.
//! One view, drawn only when a snapshot arrives or the window changes.
use super::theme::{Style, fill, rect, theme};
use crate::{explain::*, model::*};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::{cell::RefCell, collections::VecDeque, sync::Arc, time::Instant};

const LABEL_W: f64 = 112.0;
const READING_W: f64 = 232.0;
const READING_GAP: f64 = 16.0;
const AXIS_H: f64 = 20.0;
/// CPU, memory, battery. Spare height is shared out equally.
const BANDS: [f64; 3] = [56.0, 66.0, 96.0];
pub const MIN_HEIGHT: f64 = BANDS[0] + BANDS[1] + BANDS[2] + AXIS_H;

/// The time one reading stands for, and the longest pause that still counts as continuous.
const SAMPLE_S: f64 = 2.0;
const GAP_S: f64 = 5.0;

const CPU_BUSY: f64 = 75.0;
const BATTERY_LOW: u8 = 20;

struct Latest {
    at: Instant,
    cpu: CpuTotal,
    memory: Memory,
    battery: Option<Battery>,
    history: Arc<VecDeque<HistPoint>>,
}

#[derive(Default)]
pub struct Ivars {
    latest: RefCell<Option<Latest>>,
}

define_class!(
    // SAFETY: NSView may be subclassed freely; no Drop impl.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    pub struct Recorder;

    impl Recorder {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool { true }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) { self.draw(); }
    }
);

/// One trace's area. Baselines sit on the hairlines, as on chart paper.
struct Plot { x0: f64, x1: f64, top: f64, base: f64 }

impl Plot {
    fn x(&self, now: Instant, at: Instant) -> f64 {
        let age = now.saturating_duration_since(at).as_secs_f64();
        snap(self.x1 - age / HISTORY_SECONDS as f64 * (self.x1 - self.x0)).max(self.x0)
    }
    fn height(&self, share: f64) -> f64 { snap(share.clamp(0.0, 1.0) * (self.base - self.top)) }
    fn sample_width(&self) -> f64 { (self.x1 - self.x0) * SAMPLE_S / HISTORY_SECONDS as f64 }

    /// Calls `f(point, left, right, joined)`. A reading after a pause covers only its own two
    /// seconds, so the pause stays blank.
    fn each<'a>(&self, now: Instant, history: &'a VecDeque<HistPoint>, mut f: impl FnMut(&'a HistPoint, f64, f64, bool)) {
        let mut before: Option<Instant> = None;
        for p in history {
            let right = self.x(now, p.at);
            let joined = before.filter(|b| p.at.saturating_duration_since(*b).as_secs_f64() <= GAP_S);
            let left = match joined {
                Some(b) => self.x(now, b),
                None => snap(right - self.sample_width()).max(self.x0),
            };
            before = Some(p.at);
            if right > self.x0 { f(p, left, right, joined.is_some()); }
        }
    }
}

/// Half points are whole pixels on this display, which keeps edges crisp.
fn snap(v: f64) -> f64 { (v * 2.0).round() / 2.0 }

fn watt_scale(max: f64) -> f64 {
    [5.0, 10.0, 15.0, 20.0, 30.0, 40.0, 60.0, 80.0, 100.0, 150.0].into_iter().find(|s| max <= *s).unwrap_or(200.0)
}

/// "6.4 GB" as ("6.4", " GB"), so the unit can be set smaller.
fn split_unit(text: &str) -> (&str, &str) {
    text.find(' ').map_or((text, ""), |i| text.split_at(i))
}

/// "8.0 GB" as "8 GB".
fn whole(text: String) -> String { text.replace(".0 ", " ") }

fn low(b: &Battery) -> bool { b.state == ChargeState::OnBattery && b.percent <= BATTERY_LOW }

fn pressure_word(p: Pressure) -> &'static str {
    match p { Pressure::Normal => "normal", Pressure::Warning => "high", Pressure::Critical => "critical" }
}

fn os_line(b: &Battery) -> Option<String> {
    let end = match b.state {
        ChargeState::OnBattery => "to empty",
        ChargeState::Charging => "to full",
        _ => return None,
    };
    Some(match b.os_minutes {
        Some(m) => format!("macOS' own estimate: {} {end}", fmt_minutes(m)),
        None => format!("macOS has no estimate {end} yet"),
    })
}

impl Recorder {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars::default());
        // SAFETY: initWithFrame: is NSView's designated initialiser.
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: rect(0.0, 0.0, 10.0, 10.0)] };
        this.setAccessibilityElement(true);
        // SAFETY: the role constant is always present.
        this.setAccessibilityRole(Some(unsafe { NSAccessibilityImageRole }));
        this.setAccessibilityLabel(Some(ns_string!("Last five minutes. Reading...")));
        this
    }

    pub fn update(&self, s: &Snapshot) {
        *self.ivars().latest.borrow_mut() = Some(Latest {
            at: s.at, cpu: s.cpu, memory: s.memory, battery: s.battery, history: s.history.clone(),
        });
        self.setAccessibilityLabel(Some(&NSString::from_str(&self.in_words())));
        self.setNeedsDisplay(true);
    }

    fn in_words(&self) -> String {
        let latest = self.ivars().latest.borrow();
        let Some(l) = latest.as_ref() else { return "Reading...".into() };
        let mut t = String::from("Last five minutes.");
        if l.cpu.cores > 0 { t += &format!(" CPU now {:.0}% busy.", l.cpu.busy()); }
        if l.memory.total > 0 {
            t += &format!(" Memory {} of {} in use, pressure {}.",
                fmt_bytes(l.memory.used), whole(fmt_bytes(l.memory.total)), pressure_word(l.memory.pressure));
        }
        match &l.battery {
            Some(b) => {
                t += &format!(" Battery {}%. {}.", b.percent, fmt_power(b));
                if let Some(i) = fmt_input(b) { t += &format!(" {i}."); }
                if b.state == ChargeState::OnBattery { t += &format!(" {}.", fmt_target(b)); }
                if let Some(o) = os_line(b) { t += &format!(" {o}."); }
            }
            None => t += " No battery.",
        }
        t
    }

    fn draw(&self) {
        let th = theme();
        let size = self.bounds().size;
        let (w, h) = (size.width, size.height);
        let (x0, x1) = (LABEL_W, snap(w - READING_W - READING_GAP));
        let extra = ((h - MIN_HEIGHT) / 3.0).max(0.0).floor();
        let axis_y = BANDS.iter().map(|b| b + extra).sum::<f64>();

        for minute in 0..=5i32 {
            let x = snap(x1 - f64::from(minute) / 5.0 * (x1 - x0));
            fill(&th.grid, x - 0.5, 0.0, 0.5, axis_y + 4.0);
            let text = match minute { 0 => "now".into(), 5 => "5 min ago".into(), m => m.to_string() };
            if minute == 5 { th.note.draw(&text, x, axis_y + 5.0, 70.0, 14.0); }
            else { th.note_right.draw(&text, x - 40.0, axis_y + 5.0, 40.0, 14.0); }
        }

        let latest = self.ivars().latest.borrow();
        let mut y = 0.0;
        for (i, name) in ["CPU", "Memory", "Battery"].into_iter().enumerate() {
            let band = BANDS[i] + extra;
            fill(&th.hairline, 0.0, y, w, 0.5);
            th.label.draw(name, 0.0, y + 8.0, 60.0, 17.0);
            let plot = Plot { x0, x1, top: snap(y + 10.0), base: snap(y + band) };
            let reading = Reading { x: x1 + READING_GAP, y: y + 5.0 };
            match latest.as_ref() {
                None => plot.message("Reading..."),
                Some(l) => match i {
                    0 => draw_cpu(l, &plot, reading),
                    1 => draw_memory(l, &plot, reading),
                    _ => draw_battery(l, &plot, reading),
                },
            }
            y += band;
        }
        fill(&th.hairline, 0.0, axis_y, w, 0.5);
    }
}

impl Plot {
    fn message(&self, text: &str) {
        theme().note.draw(text, self.x0 + 8.0, self.base - 20.0, self.x1 - self.x0 - 16.0, 14.0);
    }

    fn scale(&self, top: &str) {
        let t = theme();
        t.note_right.draw(top, self.x0 - 56.0, self.top - 2.0, 48.0, 14.0);
        t.note_right.draw("0", self.x0 - 56.0, self.base - 15.0, 48.0, 14.0);
    }

    fn sub_label(&self, text: &str, indent: f64) {
        theme().note.draw(text, indent, self.top + 15.0, LABEL_W - indent - 8.0, 14.0);
    }

    /// Short mark just outside the paper, at the height the pen is now.
    fn pen(&self, share: f64, color: &NSColor, alert: bool) {
        let t = theme();
        fill(if alert { &t.signal } else { color }, self.x1 + 2.0, self.base - self.height(share) - 1.0, 8.0, 2.0);
    }
}

/// The current number and its small lines, laid out from the top down.
struct Reading { x: f64, y: f64 }

impl Reading {
    /// `lane` picks the colour: CPU, memory, power.
    fn number(&mut self, number: &str, unit: &str, lane: usize, alert: bool) {
        let t = theme();
        let (big, small): (&Style, &Style) = if alert { (&t.reading_signal, &t.unit_signal) } else { (&t.reading[lane], &t.unit) };
        let width = big.size(number).width.ceil();
        big.draw(number, self.x, self.y, width + 2.0, 32.0);
        small.draw(unit, self.x + width + 1.0, self.y + 11.5, READING_W - width - 1.0, 17.0);
        self.y += 31.0;
    }

    /// Every line has a fixed height, so the ones below never move.
    fn line(&mut self, text: &str, alert: bool) {
        let t = theme();
        self.styled(text, if alert { &t.note_signal } else { &t.note });
    }

    fn styled(&mut self, text: &str, style: &Style) {
        style.draw(text, self.x, self.y, READING_W, 14.0);
        self.y += 14.0;
    }

    /// The line about watts: as large as the labels, unless it would not fit.
    fn power(&mut self, text: &str) {
        let t = theme();
        let (large, small) = if text.starts_with("Charging") { (&t.charging, &t.note_charging) } else { (&t.label, &t.note_ink) };
        let fits = large.size(text).width <= READING_W;
        if fits { large.draw(text, self.x, self.y, READING_W, 17.0); }
        else { small.draw(text, self.x, self.y + 1.0, READING_W, 14.0); }
        self.y += 17.0;
    }
}

fn draw_cpu(l: &Latest, plot: &Plot, mut reading: Reading) {
    let t = theme();
    plot.scale("100%");
    if l.cpu.cores == 0 { return plot.message("Reading..."); }
    plot.sub_label(&format!("{} cores", l.cpu.cores), 0.0);

    if l.history.len() < 2 { plot.message("Recording"); }
    let width = (snap(plot.sample_width()) - 1.0).max(1.0);
    plot.each(l.at, &l.history, |p, _, right, _| {
        let h = plot.height(p.cpu_busy / 100.0).max(0.5);
        let x = (right - width).max(plot.x0);
        fill(if p.cpu_busy >= CPU_BUSY { &t.signal } else { &t.cpu }, x, plot.base - h, right - x, h);
    });

    let busy = l.cpu.busy();
    plot.pen(busy / 100.0, &t.cpu, busy >= CPU_BUSY);
    reading.number(&format!("{busy:.0}"), "%", 0, busy >= CPU_BUSY);
    reading.line(&format!("user {:.0}%, system {:.0}%", l.cpu.user, l.cpu.system), false);
}

fn draw_memory(l: &Latest, plot: &Plot, mut reading: Reading) {
    let t = theme();
    let m = &l.memory;
    if m.total == 0 { return plot.message("macOS did not report memory."); }
    let total = m.total as f64;
    let total_text = whole(fmt_bytes(m.total));
    plot.scale(&total_text);
    fill(&t.fill_strong, 0.0, plot.top + 19.0, 7.0, 7.0);
    plot.sub_label("compressed", 12.0);

    if l.history.len() < 2 { plot.message("Recording"); }
    plot.each(l.at, &l.history, |p, left, right, _| {
        let used = plot.height(p.mem_used as f64 / total);
        let compressed = plot.height(p.mem_compressed as f64 / total).min(used);
        let (w, top) = (right - left, plot.base - used);
        fill(&t.fill, left, top + compressed, w, used - compressed);
        fill(&t.fill_strong, left, top, w, compressed);
        let tight = p.pressure != Pressure::Normal;
        fill(if tight { &t.signal } else { &t.memory }, left, top - 1.0, w, if tight { 2.0 } else { 1.0 });
    });

    let tight = m.pressure != Pressure::Normal;
    plot.pen(m.used as f64 / total, &t.memory, tight);
    let used = fmt_bytes(m.used);
    let (number, unit) = split_unit(&used);
    reading.number(number, &format!("{unit} of {total_text}"), 1, tight);
    reading.line(&format!("pressure {}", pressure_word(m.pressure)), tight);
    reading.line(&format!("swap used {}", if m.swap_used == 0 { "none".into() } else { fmt_bytes(m.swap_used) }), false);
}

fn draw_battery(l: &Latest, plot: &Plot, mut reading: Reading) {
    let t = theme();
    let Some(b) = &l.battery else { return plot.message("No battery reading from this Mac.") };
    let peak = l.history.iter().filter_map(|p| p.watts).fold(0.0, f64::max);
    if peak > 0.0 {
        let scale = watt_scale(peak);
        plot.scale(&format!("{scale:.0} W"));
        plot.sub_label("power draw", 0.0);
        let path = NSBezierPath::bezierPath();
        path.setLineWidth(1.5);
        path.setLineJoinStyle(NSLineJoinStyle::Miter);
        let mut pen_down = false;
        plot.each(l.at, &l.history, |p, left, right, joined| {
            let Some(w) = p.watts else { pen_down = false; return };
            let y = plot.base - plot.height(w / scale);
            if pen_down && joined { path.lineToPoint(NSPoint::new(left, y)); }
            else { path.moveToPoint(NSPoint::new(left, y)); }
            path.lineToPoint(NSPoint::new(right, y));
            fill(&t.power_soft, left, y, right - left, plot.base - y);
            pen_down = true;
        });
        t.power.set();
        path.stroke();
        if let Some(w) = l.history.back().and_then(|p| p.watts) { plot.pen(w / scale, &t.power, false); }
    } else {
        plot.message(if l.history.len() < 2 { "Recording" } else { "Power draw is not reported right now." });
    }

    reading.number(&b.percent.to_string(), "%", 2, low(b));
    reading.power(&fmt_power(b));
    // On battery the second line is the time to the target, plugged in it is the wall input.
    // Its place is kept when there is nothing to say, so the line below stays put.
    let on_battery = b.state == ChargeState::OnBattery;
    let input = fmt_input(b);
    let second = if on_battery { fmt_target(b) } else { input.clone().unwrap_or_default() };
    if on_battery && matches!(b.time_to_target, TimeToTarget::Estimate { .. }) { reading.styled(&second, &theme().note_charging) }
    else { reading.line(&second, false) }
    reading.line(&os_line(b).unwrap_or_default(), false);
    if let (true, Some(i)) = (on_battery, input) { reading.line(&i, false); }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_and_units() {
        assert_eq!(watt_scale(4.9), 5.0);
        assert_eq!(watt_scale(10.1), 15.0);
        assert_eq!(watt_scale(900.0), 200.0);
        assert_eq!(split_unit("6.4 GB"), ("6.4", " GB"));
        assert_eq!(whole("8.0 GB".into()), "8 GB");
        assert_eq!(whole("18.0 GB".into()), "18 GB");
    }

    #[test]
    fn a_pause_stays_blank() {
        let plot = Plot { x0: 0.0, x1: 300.0, top: 0.0, base: 50.0 };
        let start = Instant::now();
        let at = |s: u64| start + std::time::Duration::from_secs(s);
        let point = |s| HistPoint { at: at(s), cpu_busy: 1.0, mem_used: 0, mem_compressed: 0, pressure: Pressure::Normal, watts: None };
        let history: VecDeque<_> = [point(100), point(102), point(200)].into();
        let mut seen = Vec::new();
        plot.each(at(300), &history, |_, l, r, joined| seen.push((l, r, joined)));
        assert_eq!(seen, vec![(98.0, 100.0, false), (100.0, 102.0, true), (198.0, 200.0, false)]);
    }
}
