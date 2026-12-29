//! The three looks: Glass, White and Black. One choice changes the whole app.
use super::theme::{rect, theme};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::Cell;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Look { Glass, White, Black }

impl Look {
    pub const ALL: [(Look, &'static str); 3] = [(Look::Glass, "Glass"), (Look::White, "White"), (Look::Black, "Black")];

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().find(|(_, n)| n.eq_ignore_ascii_case(name)).map(|(l, _)| *l)
    }

    pub fn appearance(self) -> Option<Retained<NSAppearance>> {
        // SAFETY: the appearance constants are always present.
        NSAppearance::appearanceNamed(unsafe { if self == Look::Black { NSAppearanceNameDarkAqua } else { NSAppearanceNameAqua } })
    }
}

/// What a pane is behind: the whole window, the summary, or the bar that floats over the list.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Place { Window, Summary, Bar }

const BAR_RADIUS: f64 = 18.0;
/// How far the white inner glow reaches in from the edges.
const GLOW: i32 = 26;

pub struct Coat { look: Cell<Look>, place: Place, flat: bool }

define_class!(
    // SAFETY: NSView may be subclassed freely; no Drop impl.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Coat]
    /// Tint, glow and bright edges over the blur; or plain white or black.
    pub struct Sheen;

    impl Sheen {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool { true }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) { self.draw(); }
    }
);

fn white(alpha: f64) -> Retained<NSColor> { NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 1.0, 1.0, alpha) }

fn rounded(size: NSSize, inset: f64, radius: f64) -> Retained<NSBezierPath> {
    let r = (radius - inset).max(0.0);
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
        rect(inset, inset, (size.width - 2.0 * inset).max(0.0), (size.height - 2.0 * inset).max(0.0)), r, r)
}

/// A one-point line of light that fades along its length.
fn edge(r: NSRect, alphas: [f64; 3], angle: f64) {
    let colors = NSArray::from_retained_slice(&alphas.map(white));
    if let Some(g) = NSGradient::initWithColors(NSGradient::alloc(), &colors) { g.drawInRect_angle(r, angle); }
}

impl Sheen {
    fn draw(&self) {
        let iv = self.ivars();
        let size = self.bounds().size;
        let bar = iv.place == Place::Bar;
        let radius = if bar { BAR_RADIUS } else { 0.0 };
        let body = rounded(size, 0.0, radius);
        match iv.look.get() {
            Look::White | Look::Black => {
                let t = theme();
                let ground = if bar { &t.panel } else { &t.ground };
                ground.set();
                body.fill();
                if bar {
                    t.hairline.set();
                    rounded(size, 0.5, radius).stroke();
                }
            }
            Look::Glass => {
                if iv.flat {
                    // A self-drawn picture has no blur, so something has to be behind the tint.
                    NSColor::colorWithSRGBRed_green_blue_alpha(0.87, 0.90, 0.92, 1.0).set();
                    body.fill();
                }
                white(if bar { 0.45 } else { 0.22 }).set();
                body.fill();
                let depth = if bar { GLOW / 2 } else { GLOW };
                for i in 0..depth {
                    let left = 1.0 - f64::from(i) / f64::from(depth);
                    white(0.6 * left * left).set();
                    rounded(size, f64::from(i) + 0.5, radius.max(16.0)).stroke();
                }
                white(0.3).set();
                rounded(size, 0.5, radius.max(16.0)).stroke();
                edge(rect(radius, 0.0, size.width - 2.0 * radius, 1.0), [0.0, 0.8, 0.0], 0.0);
                edge(rect(0.0, radius, 1.0, size.height - 2.0 * radius), [0.8, 0.0, 0.3], 90.0);
            }
        }
    }
}

pub struct Pane { pub view: Retained<NSView>, blur: Retained<NSVisualEffectView>, sheen: Retained<Sheen> }

impl Pane {
    /// `flat`: for self-drawn pictures, where the window server adds no blur.
    pub fn new(place: Place, flat: bool, mtm: MainThreadMarker) -> Self {
        let all = NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable;
        let start = rect(0.0, 0.0, 100.0, 100.0);
        let view = NSView::new(mtm);
        view.setFrame(start);

        let blur = NSVisualEffectView::new(mtm);
        blur.setMaterial(NSVisualEffectMaterial::Popover);
        blur.setBlendingMode(if place == Place::Bar { NSVisualEffectBlendingMode::WithinWindow } else { NSVisualEffectBlendingMode::BehindWindow });
        // Active also when another app is in front: watching the Mac from the side is the point.
        blur.setState(NSVisualEffectState::Active);
        if place == Place::Bar { blur.setMaskImage(Some(&bar_mask())); }

        let sheen = Sheen::alloc(mtm).set_ivars(Coat { look: Cell::new(Look::Glass), place, flat });
        // SAFETY: initWithFrame: is NSView's designated initialiser.
        let sheen: Retained<Sheen> = unsafe { msg_send![super(sheen), initWithFrame: start] };
        for v in [&*blur as &NSView, &sheen] {
            v.setFrame(start);
            v.setAutoresizingMask(all);
            view.addSubview(v);
        }
        Self { view, blur, sheen }
    }

    pub fn wear(&self, look: Look) {
        // Said outright: the summary would otherwise follow the Mac's light or dark mode, not the app.
        self.view.setAppearance(look.appearance().as_deref());
        self.blur.setHidden(look != Look::Glass);
        self.sheen.ivars().look.set(look);
        self.sheen.setNeedsDisplay(true);
    }
}

fn bar_mask() -> Retained<NSImage> {
    let side = 2.0 * BAR_RADIUS + 1.0;
    let draw = block2::RcBlock::new(move |r: NSRect| -> objc2::runtime::Bool {
        NSColor::blackColor().set();
        rounded(r.size, 0.0, BAR_RADIUS).fill();
        objc2::runtime::Bool::YES
    });
    let image = NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(side, side), false, &draw);
    image.setCapInsets(NSEdgeInsets { top: BAR_RADIUS, left: BAR_RADIUS, bottom: BAR_RADIUS, right: BAR_RADIUS });
    image.setResizingMode(NSImageResizingMode::Stretch);
    image
}
