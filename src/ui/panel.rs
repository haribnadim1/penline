//! The little window that holds the summary, under the menu bar icon.
//!
//! It takes the keyboard without making Penline the active app. A popover cannot: it activates the app,
//! and macOS then jumps to the desktop that has the big window and closes the summary on the way.
use super::{app, theme::rect};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained, runtime::AnyObject};
use objc2_app_kit::*;
use objc2_foundation::*;

/// Distance from the menu bar, and the least distance from the sides of the screen.
const DROP: f64 = 5.0;
const SIDE: f64 = 8.0;

define_class!(
    // SAFETY: NSPanel may be subclassed; both overrides keep its behaviour; no Drop impl.
    #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    pub struct SummaryPanel;

    impl SummaryPanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool { true }

        #[unsafe(method(resignKeyWindow))]
        fn resign_key(&self) {
            // SAFETY: plain call to the inherited method.
            unsafe { msg_send![super(self), resignKeyWindow] }
            app::clicked_away();
        }

        /// The Escape key.
        #[unsafe(method(cancelOperation:))]
        fn cancel(&self, _sender: Option<&AnyObject>) { app::close_summary(); }
    }
);

impl SummaryPanel {
    pub fn new(content: &NSView, mtm: MainThreadMarker) -> Retained<Self> {
        let size = content.frame().size;
        // Non-activating has to be there from the start: setting it later does not reach the window server.
        let style = NSWindowStyleMask::Titled | NSWindowStyleMask::FullSizeContentView | NSWindowStyleMask::NonactivatingPanel;
        // SAFETY: NSWindow's designated initialiser. Released by its owner, not on close, as set just below.
        let this: Retained<Self> = unsafe {
            msg_send![Self::alloc(mtm), initWithContentRect: rect(0.0, 0.0, size.width, size.height),
                styleMask: style, backing: NSBackingStoreType::Buffered, defer: false]
        };
        // SAFETY: the Retained in the app's ivars owns the panel.
        unsafe { this.setReleasedWhenClosed(false) };
        this.setTitle(ns_string!("Penline summary"));
        this.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        this.setTitlebarAppearsTransparent(true);
        for b in [NSWindowButton::CloseButton, NSWindowButton::MiniaturizeButton, NSWindowButton::ZoomButton] {
            if let Some(b) = this.standardWindowButton(b) { b.setHidden(true); }
        }
        this.setMovable(false);
        this.setOpaque(false);
        this.setBackgroundColor(Some(&NSColor::clearColor()));
        this.setLevel(NSStatusWindowLevel);
        this.setAnimationBehavior(NSWindowAnimationBehavior::None);
        this.setExcludedFromWindowsMenu(true);
        // Penline is usually not the active app, and may be hidden.
        this.setHidesOnDeactivate(false);
        this.setCanHide(false);
        // Opens on the desktop in use, also over a full-screen app.
        this.setCollectionBehavior(NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary | NSWindowCollectionBehavior::IgnoresCycle);
        this.setContentView(Some(content));
        this
    }
}

/// Centred under the icon, but never past the sides of the screen. Origins are at the bottom left.
pub fn place(icon: NSRect, screen: NSRect, size: NSSize) -> NSRect {
    let middle = icon.origin.x + icon.size.width / 2.0;
    let left = screen.origin.x + SIDE;
    let right = screen.origin.x + screen.size.width - SIDE - size.width;
    let x = (middle - size.width / 2.0).min(right).max(left).round();
    rect(x, (icon.origin.y - DROP - size.height).round(), size.width, size.height)
}

/// A press on the icon is about to open or close the summary by itself. Closing it here as well
/// would make that same click open it again.
pub fn is_icon_press(icon: NSRect, mouse: NSPoint, pressed: bool) -> bool {
    let (x, y) = (mouse.x - icon.origin.x, mouse.y - icon.origin.y);
    // At the very top of the screen the pointer is on the edge itself.
    pressed && (0.0..=icon.size.width).contains(&x) && (0.0..=icon.size.height + 1.0).contains(&y)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: (f64, f64) = (1470.0, 956.0);
    fn screen() -> NSRect { rect(0.0, 0.0, SCREEN.0, SCREEN.1) }
    fn icon(x: f64) -> NSRect { rect(x, SCREEN.1 - 33.0, 35.0, 33.0) }

    #[test]
    fn opens_centred_below_the_icon() {
        let r = place(icon(1062.0), screen(), NSSize::new(288.0, 288.0));
        assert!((r.origin.x + 144.0 - 1079.5).abs() <= 0.5);
        assert_eq!(r.origin.y + r.size.height, SCREEN.1 - 33.0 - DROP);
    }

    #[test]
    fn stays_on_the_screen_that_has_the_icon() {
        let size = NSSize::new(288.0, 214.0);
        assert_eq!(place(icon(1430.0), screen(), size).origin.x, 1470.0 - 288.0 - SIDE);
        assert_eq!(place(icon(0.0), screen(), size).origin.x, SIDE);
        let second = rect(-1920.0, 0.0, 1920.0, 1080.0);
        let r = place(rect(-40.0, 1047.0, 35.0, 33.0), second, size);
        assert_eq!(r.origin.x, -288.0 - SIDE);
    }

    #[test]
    fn a_second_click_on_the_icon_is_left_to_the_icon() {
        let on = NSPoint::new(1080.0, 950.0);
        assert!(is_icon_press(icon(1062.0), on, true));
        assert!(is_icon_press(icon(1062.0), NSPoint::new(1080.0, SCREEN.1), true));
        // Only resting there, for example while switching apps with the keyboard.
        assert!(!is_icon_press(icon(1062.0), on, false));
        assert!(!is_icon_press(icon(1062.0), NSPoint::new(1000.0, 950.0), true));
        assert!(!is_icon_press(icon(1062.0), NSPoint::new(1080.0, 600.0), true));
    }
}
