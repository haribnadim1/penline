//! Developer option for design reviews; does nothing unless MAC_MONITOR_SNAPSHOT is set.
//! The app draws its own window into a PNG and exits, so no Screen Recording permission is needed.
//! In this mode the window never comes on screen, and no settings are saved.
//!
//!   MAC_MONITOR_SNAPSHOT=/path/out.png   MAC_MONITOR_SNAPSHOT_AFTER=5 (readings)
//!   MAC_MONITOR_SORT=cpu|memory|energy   MAC_MONITOR_SEARCH=text
//!   MAC_MONITOR_SIZE=760x580 (content)   MAC_MONITOR_OPEN_FIRST=1 (expand and select)
//!   MAC_MONITOR_SUMMARY=1 (the menu bar summary instead of the window)
//!   MAC_MONITOR_LOOK=glass|white|black   (also works on its own)
use objc2_app_kit::*;
use objc2_foundation::*;
use std::{cell::Cell, env::var};

pub struct Capture {
    path: String,
    left: Cell<u32>,
    pub sort: Option<String>,
    pub search: Option<String>,
    pub size: Option<NSSize>,
    pub open_first: bool,
    /// Draw the menu bar summary instead of the window.
    pub summary: bool,
}

pub enum Step { Wait, Arrange, Shoot }

impl Capture {
    pub fn from_env() -> Option<Self> {
        let size = var("MAC_MONITOR_SIZE").ok().and_then(|s| {
            let (w, h) = s.split_once('x')?;
            Some(NSSize::new(w.parse().ok()?, h.parse().ok()?))
        });
        Some(Self {
            path: var("MAC_MONITOR_SNAPSHOT").ok().filter(|p| !p.is_empty())?,
            // At least two: one to arrange the list, one to draw it.
            left: Cell::new(var("MAC_MONITOR_SNAPSHOT_AFTER").ok().and_then(|n| n.parse().ok()).unwrap_or(5).max(2)),
            sort: var("MAC_MONITOR_SORT").ok(),
            search: var("MAC_MONITOR_SEARCH").ok(),
            size,
            summary: var("MAC_MONITOR_SUMMARY").is_ok_and(|v| v == "1"),
            open_first: var("MAC_MONITOR_OPEN_FIRST").is_ok_and(|v| v == "1"),
        })
    }

    /// Call once per reading.
    pub fn step(&self) -> Step {
        self.left.set(self.left.get().saturating_sub(1));
        match self.left.get() { 0 => Step::Shoot, 1 => Step::Arrange, _ => Step::Wait }
    }

    pub fn shoot_and_exit(&self, view: &NSView) -> ! {
        let done = self.shoot(view);
        if !done { eprintln!("Could not write {}", self.path); }
        std::process::exit(i32::from(!done));
    }

    fn shoot(&self, view: &NSView) -> bool {
        // SAFETY: the view is installed, and its superview outlives this call.
        let Some(frame) = (unsafe { view.superview() }) else { return false };
        frame.layoutSubtreeIfNeeded();
        let bounds = frame.bounds();
        let Some(bitmap) = frame.bitmapImageRepForCachingDisplayInRect(bounds) else { return false };
        frame.cacheDisplayInRect_toBitmapImageRep(bounds, &bitmap);
        // SAFETY: no properties, so no value can have the wrong type.
        let png = unsafe { bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) };
        png.is_some_and(|d| d.writeToFile_atomically(&NSString::from_str(&self.path), true))
    }
}
