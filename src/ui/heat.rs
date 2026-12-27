//! Chip and battery temperature, between the sort buttons and the search field.
use super::theme::{rect, theme};
use crate::{model::Snapshot, temps::{battery_level, chip_level}};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::Cell;

pub const WIDTH: f64 = 196.0;
pub const HEIGHT: f64 = 24.0;

define_class!(
    // SAFETY: NSView may be subclassed freely; no Drop impl.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Cell<[Option<i32>; 2]>]
    pub struct Heat;

    impl Heat {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool { true }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) { self.draw(); }
    }
);

impl Heat {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Cell::default());
        // SAFETY: initWithFrame: is NSView's designated initialiser.
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: rect(0.0, 0.0, WIDTH, HEIGHT)] };
        this.setAccessibilityElement(true);
        // SAFETY: the role constant is always present.
        this.setAccessibilityRole(Some(unsafe { NSAccessibilityStaticTextRole }));
        this.setToolTip(Some(ns_string!("The hottest spot on the chip, and the battery. Green is cool, red is hot.")));
        this
    }

    pub fn update(&self, s: &Snapshot) {
        let now = [s.chip_celsius, s.battery.and_then(|b| b.temperature_c)].map(|t| t.map(|t| t.round() as i32));
        if self.ivars().replace(now) == now { return; }
        let words: Vec<String> = ["CPU", "Battery"].iter().zip(now).filter_map(|(n, t)| Some(format!("{n} {} degrees", t?))).collect();
        self.setAccessibilityLabel(Some(&NSString::from_str(&words.join(", "))));
        self.setNeedsDisplay(true);
    }

    fn draw(&self) {
        let t = theme();
        let [chip, battery] = self.ivars().get();
        // From the right, so the last one always sits next to the search field.
        let mut x = WIDTH;
        for (name, name_w, value, level) in [("Battery", 48.0, battery, battery_level as fn(f64) -> usize), ("CPU", 30.0, chip, chip_level)] {
            let Some(value) = value else { continue };
            let level = level(f64::from(value));
            x -= name_w + 50.0;
            t.heat[level].0.set();
            NSBezierPath::bezierPathWithOvalInRect(rect(x, 8.5, 7.0, 7.0)).fill();
            t.unit.draw(name, x + 12.0, 3.5, name_w, 17.0);
            t.heat[level].1.draw(&format!("{value}°"), x + 12.0 + name_w, 3.5, 34.0, 17.0);
            x -= 8.0;
        }
    }
}
