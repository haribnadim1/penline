//! Colours, type and text drawing. CPU is blue, memory green, power yellow; red-orange means attention.
use block2::RcBlock;
use objc2::{rc::Retained, runtime::AnyObject};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::ptr::NonNull;

/// Left and right margin shared by every section.
pub const MARGIN: f64 = 20.0;

pub struct Theme {
    pub selection: Retained<NSColor>,
    /// Behind everything in the White and Black looks. Black is pure, so OLED pixels stay off.
    pub ground: Retained<NSColor>,
    /// The bar over the list in the White and Black looks.
    pub panel: Retained<NSColor>,
    pub ink: Retained<NSColor>,
    pub quiet: Retained<NSColor>,
    pub hairline: Retained<NSColor>,
    pub grid: Retained<NSColor>,
    /// Temperatures, green to red: the dot and the number.
    pub heat: [(Retained<NSColor>, Style); 5],
    pub cpu: Retained<NSColor>,
    pub claude: Retained<NSColor>,
    pub codex: Retained<NSColor>,
    pub memory: Retained<NSColor>,
    pub power: Retained<NSColor>,
    /// Area under the power line.
    pub power_soft: Retained<NSColor>,
    /// Memory in use.
    pub fill: Retained<NSColor>,
    /// Compressed part of memory.
    pub fill_strong: Retained<NSColor>,
    pub signal: Retained<NSColor>,

    pub title: Retained<NSFont>,
    pub body: Retained<NSFont>,
    pub body_strong: Retained<NSFont>,
    pub small: Retained<NSFont>,

    pub label: Style,
    /// The charging line, or the time left on battery, purple: large in the window, small in the summary.
    pub charging: Style,
    pub note_charging: Style,
    pub note: Style,
    pub note_ink: Style,
    pub note_right: Style,
    pub note_signal: Style,
    /// The big numbers: CPU, memory, power.
    pub reading: [Style; 3],
    pub reading_signal: Style,
    pub unit: Style,
    pub unit_signal: Style,
    /// List text: [normal, on an emphasised selection].
    pub row_name: [Style; 2],
    pub row_aside: [Style; 2],
    pub row_value: [Style; 2],
    pub row_value_quiet: [Style; 2],
}

thread_local! {
    // Lives as long as the app, so views can borrow it freely.
    static THEME: &'static Theme = Box::leak(Box::new(Theme::new()));
}

pub fn theme() -> &'static Theme {
    THEME.with(|t| *t)
}

/// Text attributes, built once and reused for every draw.
pub struct Style(Retained<NSDictionary<NSAttributedStringKey, AnyObject>>);

impl Style {
    fn new(font: &NSFont, color: &NSColor, align: NSTextAlignment) -> Self {
        let para = NSMutableParagraphStyle::new();
        para.setAlignment(align);
        para.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        // SAFETY: these AppKit constants are always present.
        let keys = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName, NSParagraphStyleAttributeName] };
        let values: [&AnyObject; 3] = [font, color, &para];
        Self(NSDictionary::from_slices(&keys, &values))
    }

    pub fn draw(&self, text: &str, x: f64, y: f64, w: f64, h: f64) {
        if w <= 0.0 { return; }
        // SAFETY: the attribute values have the types their keys ask for.
        unsafe { NSString::from_str(text).drawInRect_withAttributes(rect(x, y, w, h), Some(&self.0)) }
    }

    pub fn size(&self, text: &str) -> NSSize {
        // SAFETY: as above.
        unsafe { NSString::from_str(text).sizeWithAttributes(Some(&self.0)) }
    }
}

pub fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

/// Solid rectangle. NSRectFill replaces pixels, so only use it with opaque colours.
pub fn fill(color: &NSColor, x: f64, y: f64, w: f64, h: f64) {
    if w <= 0.0 || h <= 0.0 { return; }
    color.set();
    NSRectFill(rect(x, y, w, h));
}

fn hex(rgb: u32) -> Retained<NSColor> {
    let part = |shift: u32| f64::from((rgb >> shift) & 0xff) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(part(16), part(8), part(0), 1.0)
}

/// Light, dark, then the same two for "Increase contrast".
fn dynamic(light: u32, dark: u32, light_hc: u32, dark_hc: u32) -> Retained<NSColor> {
    let colors = [hex(light), hex(dark), hex(light_hc), hex(dark_hc)];
    // SAFETY: these AppKit constants are always present.
    let names = unsafe {
        [NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
         NSAppearanceNameAccessibilityHighContrastAqua, NSAppearanceNameAccessibilityHighContrastDarkAqua]
    };
    let list = NSArray::from_slice(&names);
    let block = RcBlock::new(move |appearance: NonNull<NSAppearance>| -> NonNull<NSColor> {
        // SAFETY: AppKit passes a valid appearance for the duration of the call.
        let best = unsafe { appearance.as_ref() }.bestMatchFromAppearancesWithNames(&list);
        let i = best.and_then(|b| names.iter().position(|n| **n == *b)).unwrap_or(0);
        // The block owns the colour, and the dynamic colour owns the block.
        NonNull::from(&*colors[i])
    });
    // SAFETY: the block returns a valid colour that outlives the call.
    unsafe { NSColor::colorWithName_dynamicProvider(None, &block) }
}

/// Condensed digits that all have the same width, so the number does not shiver.
fn reading_font() -> Retained<NSFont> {
    const NUMBER_SPACING: i32 = 6; // kNumberSpacingType
    const MONOSPACED_NUMBERS: i32 = 0; // kMonospacedNumbersSelector
    // SAFETY: constants are always present, and the feature dictionary has the documented types.
    unsafe {
        let base = NSFont::systemFontOfSize_weight_width(26.0, NSFontWeightMedium, NSFontWidthCondensed);
        let (kind, choice) = (NSNumber::new_i32(NUMBER_SPACING), NSNumber::new_i32(MONOSPACED_NUMBERS));
        let feature: Retained<NSDictionary<NSString, NSNumber>> = NSDictionary::from_slices(
            &[NSFontFeatureTypeIdentifierKey, NSFontFeatureSelectorIdentifierKey], &[&*kind, &*choice]);
        let features = NSArray::from_slice(&[&*feature]);
        let value: &AnyObject = &features;
        let attrs: Retained<NSDictionary<NSString, AnyObject>> =
            NSDictionary::from_slices(&[NSFontFeatureSettingsAttribute], &[value]);
        let descriptor = base.fontDescriptor().fontDescriptorByAddingAttributes(&attrs);
        NSFont::fontWithDescriptor_size(&descriptor, 26.0).unwrap_or(base)
    }
}

impl Theme {
    fn new() -> Self {
        let ground = dynamic(0xFFFFFF, 0x000000, 0xFFFFFF, 0x000000);
        let panel = dynamic(0xF4F6F5, 0x101211, 0xFFFFFF, 0x000000);
        let selection = dynamic(0xD9DFDC, 0x303836, 0xC4CDC9, 0x46504D);
        let purple = dynamic(0x8226D9, 0xC98BFF, 0x54109A, 0xE2C2FF);
        let ink = dynamic(0x1B211F, 0xE6EBE8, 0x000000, 0xFFFFFF);
        let quiet = dynamic(0x55605B, 0x9BA6A1, 0x2C3431, 0xD2D9D6);
        let hairline = dynamic(0xCDD4D0, 0x343B38, 0x6F7974, 0x8E9994);
        let grid = dynamic(0xE1E6E3, 0x232927, 0xC4CBC7, 0x3E4643);
        let heat = [(0x157F52, 0x3DD598), (0x557F00, 0xA6DE4B), (0x946D00, 0xFFCB2E), (0xC25200, 0xFF8A3D), (0xC62020, 0xFF4D4D)]
            .map(|(on_light, on_dark)| dynamic(on_light, on_dark, on_light, on_dark));
        let claude = dynamic(0xF07018, 0xFF8A3D, 0xA84600, 0xFFB07A);
        let codex = dynamic(0xA100FF, 0xBC3BFF, 0x6A00A8, 0xDC97FF);
        let cpu = dynamic(0x0A7BD1, 0x4DB5FF, 0x00508F, 0x8ACFFF);
        let memory = dynamic(0x168F5C, 0x3DD598, 0x0A5E3B, 0x7BEFC0);
        let power = dynamic(0xE0A000, 0xFFCB2E, 0x8A6000, 0xFFDD70);
        let power_soft = dynamic(0xF6E2A6, 0x51431A, 0xE8CC7A, 0x6E5B22);
        let fill = dynamic(0xA5DDC3, 0x1D5A42, 0x86CDAA, 0x2B7B5B);
        let fill_strong = dynamic(0x35B07D, 0x2FA877, 0x168F5C, 0x4FD6A2);
        // Darker than the traces in light mode, so the numbers read well.
        let cpu_text = dynamic(0x0063AD, 0x6BC2FF, 0x003F73, 0xA6DAFF);
        let memory_text = dynamic(0x0C7048, 0x55DDA6, 0x05482D, 0x92F3CC);
        let power_text = dynamic(0x875F00, 0xFFD24D, 0x5C4000, 0xFFE28A);
        let signal = dynamic(0xB23A14, 0xF0764A, 0x8E2A0A, 0xFF9670);
        let on_selection = NSColor::alternateSelectedControlTextColor();

        // SAFETY: the weight constants are always present.
        let (regular, medium, semibold) = unsafe { (NSFontWeightRegular, NSFontWeightMedium, NSFontWeightSemibold) };
        let title = NSFont::systemFontOfSize_weight(21.0, semibold);
        let body = NSFont::monospacedDigitSystemFontOfSize_weight(13.0, regular);
        let body_strong = NSFont::monospacedDigitSystemFontOfSize_weight(13.0, medium);
        let small = NSFont::monospacedDigitSystemFontOfSize_weight(11.0, regular);
        let reading = reading_font();

        let (left, right) = (NSTextAlignment::Left, NSTextAlignment::Right);
        let pair = |font: &NSFont, color: &NSColor, align| {
            [Style::new(font, color, align), Style::new(font, &on_selection, align)]
        };
        Self {
            heat: heat.map(|c| { let s = Style::new(&body_strong, &c, left); (c, s) }),
            label: Style::new(&body_strong, &ink, left),
            charging: Style::new(&body_strong, &purple, left),
            note_charging: Style::new(&small, &purple, left),
            note: Style::new(&small, &quiet, left),
            note_ink: Style::new(&small, &ink, left),
            note_right: Style::new(&small, &quiet, right),
            note_signal: Style::new(&small, &signal, left),
            reading: [&cpu_text, &memory_text, &power_text].map(|c| Style::new(&reading, c, left)),
            reading_signal: Style::new(&reading, &signal, left),
            unit: Style::new(&body, &quiet, left),
            unit_signal: Style::new(&body, &signal, left),
            row_name: pair(&body, &ink, left),
            row_aside: pair(&small, &quiet, left),
            row_value: pair(&body_strong, &ink, right),
            row_value_quiet: pair(&body, &quiet, right),
            selection, ground, panel, ink, quiet, hairline, grid, claude, codex, cpu, memory, power, power_soft, fill, fill_strong, signal,
            title, body, body_strong, small,
        }
    }
}
