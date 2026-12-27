//! The process list: an NSOutlineView with cells that draw themselves.
//!
//! Rules that keep it correct:
//! - Item objects are stable per group key and per pid, and are owned here.
//! - No RefCell borrow is held across a call into AppKit, because the outline view calls
//!   straight back into the data source and sends selection notifications.
use super::{app, theme::{fill, rect, theme}};
use crate::{explain::*, model::*};
use block2::RcBlock;
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::{Retained, autoreleasepool},
    runtime::{AnyObject, ProtocolObject},
    sel,
};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::{
    cell::{Cell, OnceCell, RefCell},
    cmp::Ordering,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    ptr::NonNull,
    rc::Rc,
};

const ROW_H: f64 = 24.0;
pub const TITLES_H: f64 = 22.0;
/// Room below the last row for the glass bar that floats over the list.
pub const BOTTOM_INSET: f64 = 68.0;
const ICON: f64 = 18.0;
/// Space kept for the icon, also in rows without one.
const ICON_SLOT: f64 = ICON + 6.0;
/// Right padding of the numbers. The list is this much wider than the margins, so the text lines up.
pub const PAD: f64 = 8.0;
const NUMBER_W: f64 = 116.0;
/// While the pointer is over the list, rows are sorted again only after this many refreshes.
const HOLD_REFRESHES: u32 = 4;
/// More row changes than this are cheaper as one reload.
const MAX_OPS: usize = 40;

const COLUMNS: [(&str, Option<Metric>, &str); 4] = [
    ("App", None, "Apps with more than one process can be opened to show each one."),
    ("CPU", Some(Metric::Cpu), "100% = one core fully busy, so an app can go above 100%."),
    ("Memory", Some(Metric::Memory), "Physical memory footprint, as in Activity Monitor."),
    ("Energy", Some(Metric::Energy), "CPU energy, measured by macOS. Screen, GPU and radios not included."),
];

// ---- Items ----

enum Row {
    Group(Group),
    Proc { proc: Proc, owner: String },
}

impl Row {
    fn value(&self, m: Metric) -> Option<f64> {
        match self { Row::Group(g) => g.value(m), Row::Proc { proc, .. } => proc.value(m) }
    }
    fn name(&self) -> &str {
        match self { Row::Group(g) => &g.name, Row::Proc { proc, .. } => &proc.name }
    }
    fn pid(&self) -> i32 {
        match self { Row::Group(g) => g.main_pid.unwrap_or(0), Row::Proc { proc, .. } => proc.pid }
    }
    /// True when no member can be read directly.
    fn system_only(&self) -> bool {
        match self {
            Row::Group(g) => g.procs.iter().all(|p| p.source == Source::SystemTool),
            Row::Proc { proc, .. } => proc.source == Source::SystemTool,
        }
    }
}

struct ItemIvars {
    row: RefCell<Row>,
    /// None until the outline view first asks.
    children: RefCell<Option<Vec<Retained<Item>>>>,
    /// What the user chose, so it survives filtering.
    expanded: Cell<bool>,
    /// Whether the row was last shown with a disclosure triangle.
    expandable: Cell<bool>,
}

define_class!(
    // SAFETY: NSObject may be subclassed freely; no Drop impl.
    #[unsafe(super(NSObject))]
    #[ivars = ItemIvars]
    struct Item;
);

impl Item {
    fn new(row: Row) -> Retained<Self> {
        let expandable = matches!(&row, Row::Group(g) if g.procs.len() > 1);
        let this = Self::alloc().set_ivars(ItemIvars {
            row: RefCell::new(row),
            children: RefCell::new(None),
            expanded: Cell::new(false),
            expandable: Cell::new(expandable),
        });
        // SAFETY: init is NSObject's initialiser.
        unsafe { msg_send![super(this), init] }
    }

    fn is_expandable(&self) -> bool {
        matches!(&*self.ivars().row.borrow(), Row::Group(g) if g.procs.len() > 1)
    }

    /// The group's processes as items, reusing `old` ones by pid. Empty for a single process.
    fn make_children(&self, old: &[Retained<Item>]) -> Vec<Retained<Item>> {
        let row = self.ivars().row.borrow();
        let Row::Group(g) = &*row else { return Vec::new() };
        if g.procs.len() < 2 { return Vec::new(); }
        g.procs.iter().map(|p| {
            let row = Row::Proc { proc: p.clone(), owner: g.key.clone() };
            match old.iter().find(|i| i.ivars().row.borrow().pid() == p.pid) {
                Some(i) => { *i.ivars().row.borrow_mut() = row; i.clone() }
                None => Item::new(row),
            }
        }).collect()
    }

    fn matches(&self, query: &str) -> bool {
        let row = self.ivars().row.borrow();
        let Row::Group(g) = &*row else { return false };
        query.is_empty() || g.name.to_lowercase().contains(query)
            || g.procs.iter().any(|p| p.name.to_lowercase().contains(query) || p.pid.to_string().contains(query))
    }
}

fn as_item(object: &AnyObject) -> Option<&Item> { object.downcast_ref::<Item>() }

/// Rounded to what is shown, so rows do not trade places over differences nobody can see.
fn rank(value: Option<f64>, m: Metric) -> i64 {
    let Some(v) = value.filter(|v| v.is_finite()) else { return -1 };
    match m {
        Metric::Cpu => (v * 10.0).round() as i64,
        Metric::Memory => (v / 1_048_576.0).round() as i64,
        // "0 mW", then "<1 mW", then whole milliwatts.
        Metric::Energy if v <= 0.0 => 0,
        Metric::Energy if v < 1.0 => 1,
        Metric::Energy => v.round() as i64 + 1,
    }
}

fn sort(items: &mut Vec<Retained<Item>>, m: Metric) {
    let mut ranked: Vec<(i64, Retained<Item>)> =
        items.drain(..).map(|i| { let r = rank(i.ivars().row.borrow().value(m), m); (r, i) }).collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| {
        let (x, y) = (a.1.ivars().row.borrow(), b.1.ivars().row.borrow());
        let keys = || match (&*x, &*y) { (Row::Group(p), Row::Group(q)) => p.key.cmp(&q.key), _ => Ordering::Equal };
        x.name().cmp(y.name()).then(x.pid().cmp(&y.pid())).then_with(keys)
    }));
    items.extend(ranked.into_iter().map(|(_, i)| i));
}

fn ids(items: &[Retained<Item>]) -> Vec<usize> { items.iter().map(|i| Retained::as_ptr(i) as usize).collect() }

/// `want` in the order of `old`, with newcomers at the end.
fn keep_order(old: &[Retained<Item>], want: Vec<Retained<Item>>) -> Vec<Retained<Item>> {
    let wanted: HashSet<usize> = ids(&want).into_iter().collect();
    let known: HashSet<usize> = ids(old).into_iter().collect();
    let id = |i: &Retained<Item>| Retained::as_ptr(i) as usize;
    let mut out: Vec<_> = old.iter().filter(|i| wanted.contains(&id(i))).cloned().collect();
    out.extend(want.into_iter().filter(|i| !known.contains(&id(i))));
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op { Remove(usize), Insert(usize), Move(usize, usize) }

/// Steps from `old` to `new`, each applied to the result of the one before.
/// None when it would take more than `limit`.
fn plan(old: &[usize], new: &[usize], limit: usize) -> Option<Vec<Op>> {
    let place: HashMap<usize, usize> = new.iter().enumerate().map(|(i, id)| (*id, i)).collect();
    let mut now = old.to_vec();
    let mut ops = Vec::new();
    for i in (0..now.len()).rev() {
        if !place.contains_key(&now[i]) { now.remove(i); ops.push(Op::Remove(i)); }
    }
    for (i, want) in new.iter().enumerate() {
        while now.get(i) != Some(want) {
            if ops.len() >= limit { return None; }
            match now[i..].iter().position(|id| id == want) {
                None => { now.insert(i, *want); ops.push(Op::Insert(i)); }
                Some(ahead) => {
                    // Move whichever row has further to go: one big drop is one step, not many.
                    let target = place[&now[i]].min(now.len() - 1);
                    let (from, to) = if target > i + ahead { (i, target) } else { (i + ahead, i) };
                    let id = now.remove(from);
                    now.insert(to, id);
                    ops.push(Op::Move(from, to));
                }
            }
        }
    }
    (ops.len() <= limit).then_some(ops)
}

// ---- Cells ----

/// What every cell needs to know besides its own row.
struct Shared {
    metric: Cell<Metric>,
    largest: Cell<f64>,
    /// One small bitmap per bundle.
    icons: RefCell<HashMap<PathBuf, Retained<NSImage>>>,
}

impl Shared {
    fn icon(&self, bundle: &Path) -> Retained<NSImage> {
        if let Some(i) = self.icons.borrow().get(bundle) { return i.clone(); }
        let icon = autoreleasepool(|_| small_icon(bundle));
        self.icons.borrow_mut().insert(bundle.to_path_buf(), icon.clone());
        icon
    }
}

/// Draws the icon once into an 18 pt @2x bitmap, so the large originals can be freed.
fn small_icon(bundle: &Path) -> Retained<NSImage> {
    let full = NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(&bundle.to_string_lossy()));
    let px = ICON as isize * 2;
    // SAFETY: null planes ask AppKit to allocate, and the format is a standard RGBA one.
    let bitmap = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(), std::ptr::null_mut(), px, px, 8, 4, true, false, NSDeviceRGBColorSpace, 0, 0)
    };
    let Some(bitmap) = bitmap else { return full };
    let Some(context) = NSGraphicsContext::graphicsContextWithBitmapImageRep(&bitmap) else { return full };
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&context));
    context.setImageInterpolation(NSImageInterpolation::High);
    full.drawInRect(rect(0.0, 0.0, px as f64, px as f64));
    NSGraphicsContext::restoreGraphicsState_class();
    let size = NSSize::new(ICON, ICON);
    bitmap.setSize(size);
    let small = NSImage::initWithSize(NSImage::alloc(), size);
    small.addRepresentation(&bitmap);
    small
}

#[derive(Clone, Default, PartialEq)]
struct Shown {
    text: String,
    aside: String,
    tip: &'static str,
    /// Bar length relative to the largest row, in half points. None in unranked columns.
    bar: Option<u32>,
    strong: bool,
}

struct CellIvars {
    shared: Rc<Shared>,
    item: RefCell<Option<Retained<Item>>>,
    column: Cell<usize>,
    shown: RefCell<Shown>,
}

define_class!(
    // SAFETY: NSTableCellView is meant to be subclassed; no Drop impl.
    #[unsafe(super(NSTableCellView, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = CellIvars]
    struct RowCell;

    impl RowCell {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) { self.draw(); }

        #[unsafe(method(setBackgroundStyle:))]
        fn set_background_style(&self, style: NSBackgroundStyle) {
            // SAFETY: plain call to the overridden method.
            unsafe { msg_send![super(self), setBackgroundStyle: style] }
            self.setNeedsDisplay(true);
        }
    }
);

impl RowCell {
    fn new(shared: Rc<Shared>, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(CellIvars {
            shared, item: RefCell::new(None), column: Cell::new(0), shown: RefCell::default(),
        });
        // SAFETY: initWithFrame: is the designated initialiser.
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: rect(0.0, 0.0, 100.0, ROW_H)] };
        this.setAccessibilityElement(true);
        // SAFETY: the role constant is always present.
        this.setAccessibilityRole(Some(unsafe { NSAccessibilityStaticTextRole }));
        this
    }

    fn show(&self, item: &Item, column: usize) {
        use objc2::Message;
        *self.ivars().item.borrow_mut() = Some(item.retain());
        self.ivars().column.set(column);
        self.setNeedsDisplay(true); // The icon may differ even when the text does not.
        self.sync();
    }

    /// Takes over new values. Redraws only when something visible changed.
    fn sync(&self) {
        let iv = self.ivars();
        let next = {
            let item = iv.item.borrow();
            let Some(item) = item.as_ref() else { return };
            let row = item.ivars().row.borrow();
            describe(&row, COLUMNS[iv.column.get()].1, &iv.shared)
        };
        let (tip_changed, text_changed) = {
            let shown = iv.shown.borrow();
            if *shown == next { return; }
            (shown.tip != next.tip, shown.text != next.text || shown.aside != next.aside)
        };
        if tip_changed {
            let tip = (!next.tip.is_empty()).then(|| NSString::from_str(next.tip));
            self.setToolTip(tip.as_deref());
        }
        if text_changed {
            let words = match (iv.column.get(), next.aside.is_empty()) {
                (0, true) => next.text.clone(),
                (0, false) => format!("{}, {}", next.text, next.aside),
                (c, _) => format!("{} {}", COLUMNS[c].0, if next.text == NO_VALUE { "not available" } else { next.text.as_str() }),
            };
            self.setAccessibilityLabel(Some(&NSString::from_str(&words)));
        }
        *iv.shown.borrow_mut() = next;
        self.setNeedsDisplay(true);
    }

    fn draw(&self) {
        let t = theme();
        let iv = self.ivars();
        let NSSize { width: w, height: h } = self.bounds().size;
        let selected = usize::from(self.backgroundStyle() == NSBackgroundStyle::Emphasized);
        let shown = iv.shown.borrow();
        let base = ((h - 17.0) / 2.0).floor();

        if iv.column.get() == 0 {
            let bundle = iv.item.borrow().as_ref().and_then(|i| match &*i.ivars().row.borrow() {
                Row::Group(g) => g.bundle_path.clone(),
                Row::Proc { .. } => None,
            });
            if let Some(b) = bundle { iv.shared.icon(&b).drawInRect(rect(0.0, ((h - ICON) / 2.0).floor(), ICON, ICON)); }
            let style = &t.row_name[selected];
            let aside_w = if shown.aside.is_empty() { 0.0 } else { t.row_aside[0].size(&shown.aside).width.ceil() + 1.0 };
            let room = w - ICON_SLOT - PAD - if aside_w > 0.0 { aside_w + 8.0 } else { 0.0 };
            let name_w = (style.size(&shown.text).width.ceil() + 1.0).min(room);
            style.draw(&shown.text, ICON_SLOT, base + 1.0, name_w, 17.0);
            t.row_aside[selected].draw(&shown.aside, ICON_SLOT + name_w + 8.0, base + 2.0, aside_w, 14.0);
            return;
        }
        let style = if shown.strong { &t.row_value[selected] } else { &t.row_value_quiet[selected] };
        style.draw(&shown.text, 0.0, base + 1.0, w - PAD, 17.0);
        if let Some(half_points) = shown.bar {
            let length = f64::from(half_points) / 2.0;
            let color = match COLUMNS[iv.column.get()].1 { Some(Metric::Memory) => &t.memory, Some(Metric::Energy) => &t.power, _ => &t.cpu };
            fill(color, w - PAD - length, 1.0, length, 2.0);
        }
    }
}

const NO_VALUE: &str = "–";

fn describe(row: &Row, metric: Option<Metric>, shared: &Shared) -> Shown {
    let Some(m) = metric else {
        return Shown {
            text: row.name().to_string(),
            aside: match row {
                Row::Group(g) if g.procs.len() > 1 => format!("{} processes", g.procs.len()),
                Row::Group(_) => String::new(),
                Row::Proc { proc, .. } => format!("pid {}", proc.pid),
            },
            ..Shown::default()
        };
    };
    let ranked = m == shared.metric.get();
    let system = row.system_only();
    let Some(v) = row.value(m) else {
        let unreadable = m == Metric::Energy && system;
        return Shown {
            text: String::from(if unreadable { "not readable" } else { NO_VALUE }),
            tip: if unreadable { "macOS does not let this app read the energy use of processes that belong to other users." } else { "No reading yet." },
            ..Shown::default()
        };
    };
    let partial = m == Metric::Energy && matches!(row, Row::Group(g) if g.energy_partial);
    let share = if shared.largest.get() > 0.0 { (v / shared.largest.get()).clamp(0.0, 1.0) } else { 0.0 };
    Shown {
        text: match m {
            Metric::Cpu => fmt_cpu(v),
            Metric::Memory => fmt_bytes(v as u64),
            Metric::Energy if partial => format!("{}+", fmt_mw(v)),
            Metric::Energy => fmt_mw(v),
        },
        aside: String::new(),
        tip: match m {
            Metric::Energy if partial => "At least this much. The energy of some of these processes could not be read.",
            Metric::Cpu if system && row.name() == "kernel_task" => "Read with a macOS tool, about once a minute.",
            Metric::Cpu if system => "Read with a macOS tool, about every 10 seconds.",
            Metric::Memory if system => "Read with a macOS tool, about once a minute.",
            _ => "",
        },
        bar: ranked.then(|| (share * (NUMBER_W - PAD * 2.0) * 2.0).round() as u32),
        strong: ranked,
    }
}

define_class!(
    // SAFETY: NSTableRowView may be subclassed; no Drop impl.
    /// Selected rows keep a quiet grey. White text on a light accent colour, such as yellow, is hard to read.
    #[unsafe(super(NSTableRowView))]
    #[thread_kind = MainThreadOnly]
    struct QuietRow;

    impl QuietRow {
        #[unsafe(method(isEmphasized))]
        fn is_emphasized(&self) -> bool { false }

        #[unsafe(method(drawSelectionInRect:))]
        fn draw_selection(&self, _dirty: NSRect) {
            let b = self.bounds().size;
            fill(&theme().selection, 0.0, 0.0, b.width, b.height);
        }
    }
);

// ---- Controller ----

pub struct ListIvars {
    outline: Retained<NSOutlineView>,
    scroll: Retained<NSScrollView>,
    shared: Rc<Shared>,
    /// Every current group by key, shown or not.
    items: RefCell<HashMap<String, Retained<Item>>>,
    roots: RefCell<Vec<Retained<Item>>>,
    query: RefCell<String>,
    held: Cell<u32>,
    updating: Cell<bool>,
    columns: OnceCell<Vec<Retained<NSTableColumn>>>,
    titles: OnceCell<Vec<Retained<NSButton>>>,
}

pub enum Selection {
    None,
    Group(Group),
    Proc { proc: Proc, group: Group },
}

define_class!(
    // SAFETY: NSObject may be subclassed freely; no Drop impl.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ListIvars]
    pub struct List;

    unsafe impl NSObjectProtocol for List {}

    unsafe impl NSOutlineViewDataSource for List {
        #[unsafe(method(outlineView:numberOfChildrenOfItem:))]
        fn number_of_children(&self, _outline: &NSOutlineView, item: Option<&AnyObject>) -> NSInteger {
            match item {
                None => self.ivars().roots.borrow().len() as NSInteger,
                Some(i) => as_item(i).map_or(0, |i| {
                    self.build_children(i);
                    i.ivars().children.borrow().as_ref().map_or(0, Vec::len) as NSInteger
                }),
            }
        }

        #[unsafe(method_id(outlineView:child:ofItem:))]
        fn child(&self, _outline: &NSOutlineView, index: NSInteger, item: Option<&AnyObject>) -> Retained<AnyObject> {
            let index = index as usize;
            let found = match item.map(as_item) {
                None => self.ivars().roots.borrow().get(index).cloned(),
                Some(Some(i)) => i.ivars().children.borrow().as_ref().and_then(|c| c.get(index).cloned()),
                Some(None) => None,
            };
            // Only reachable if AppKit asks for more rows than it was told about.
            let found: Retained<Item> = found.expect("row index within the reported count");
            Retained::into_super(Retained::into_super(found))
        }

        #[unsafe(method(outlineView:isItemExpandable:))]
        fn expandable(&self, _outline: &NSOutlineView, item: &AnyObject) -> bool {
            as_item(item).is_some_and(Item::is_expandable)
        }
    }

    impl List {
        #[unsafe(method(titleClicked:))]
        fn title_clicked(&self, sender: &NSButton) {
            if let Some(m) = COLUMNS.get(sender.tag() as usize).and_then(|c| c.1) { app::sort_by(m); }
        }
    }

    unsafe impl NSControlTextEditingDelegate for List {}

    unsafe impl NSOutlineViewDelegate for List {
        #[unsafe(method_id(outlineView:viewForTableColumn:item:))]
        fn view(&self, outline: &NSOutlineView, column: Option<&NSTableColumn>, item: &AnyObject) -> Option<Retained<NSView>> {
            self.cell_view(outline, column, item)
        }

        #[unsafe(method_id(outlineView:rowViewForItem:))]
        fn row_view(&self, _outline: &NSOutlineView, _item: &AnyObject) -> Option<Retained<NSTableRowView>> {
            // SAFETY: init is NSView's initialiser.
            let row: Retained<QuietRow> = unsafe { msg_send![QuietRow::alloc(self.mtm()), init] };
            Some(Retained::into_super(row))
        }

        #[unsafe(method(outlineView:shouldExpandItem:))]
        fn should_expand(&self, _outline: &NSOutlineView, item: &AnyObject) -> bool {
            if let Some(i) = as_item(item) { i.ivars().expanded.set(true); }
            true
        }

        #[unsafe(method(outlineView:shouldCollapseItem:))]
        fn should_collapse(&self, _outline: &NSOutlineView, item: &AnyObject) -> bool {
            if let Some(i) = as_item(item) { i.ivars().expanded.set(false); }
            true
        }

        #[unsafe(method(outlineViewSelectionDidChange:))]
        fn selection_changed(&self, _note: &NSNotification) {
            if !self.ivars().updating.get() { app::selection_changed(); }
        }
    }
);

impl List {
    pub fn new(metric: Metric, mtm: MainThreadMarker) -> Retained<Self> {
        let outline = NSOutlineView::new(mtm);
        let scroll = NSScrollView::new(mtm);
        let this = Self::alloc(mtm).set_ivars(ListIvars {
            outline: outline.clone(),
            scroll: scroll.clone(),
            shared: Rc::new(Shared { metric: Cell::new(metric), largest: Cell::new(0.0), icons: RefCell::default() }),
            items: RefCell::default(),
            roots: RefCell::default(),
            query: RefCell::default(),
            held: Cell::new(0),
            updating: Cell::new(false),
            columns: OnceCell::new(),
            titles: OnceCell::new(),
        });
        // SAFETY: init is NSObject's initialiser.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };

        let columns: Vec<_> = COLUMNS.iter().map(|(name, metric, _)| {
            let c = NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), &NSString::from_str(name));
            c.setEditable(false);
            if metric.is_some() {
                c.setMinWidth(NUMBER_W);
                c.setMaxWidth(NUMBER_W);
                c.setWidth(NUMBER_W);
                c.setResizingMask(NSTableColumnResizingOptions::NoResizing);
            } else {
                c.setMinWidth(200.0);
                c.setWidth(400.0);
                c.setResizingMask(NSTableColumnResizingOptions::AutoresizingMask);
            }
            outline.addTableColumn(&c);
            c
        }).collect();
        // SAFETY: the column was just added to this outline view.
        unsafe { outline.setOutlineTableColumn(Some(&columns[0])) };
        let _ = this.ivars().columns.set(columns);

        // Own column titles. AppKit's header paints a white band in light mode, and customising it breaks drawing.
        let titles = COLUMNS.iter().enumerate().map(|(i, (name, metric, tip))| {
            // SAFETY: the action takes the button, and the app keeps the List until it exits.
            let b = unsafe { NSButton::buttonWithTitle_target_action(&NSString::from_str(name), Some(&this), Some(sel!(titleClicked:)), mtm) };
            b.setBordered(false);
            b.setTag(i as isize);
            b.setFont(Some(&NSFont::systemFontOfSize(NSFont::smallSystemFontSize())));
            b.setToolTip(Some(&NSString::from_str(tip)));
            // The arrow goes before the text, so the text stays above the numbers' right edge.
            b.setImagePosition(NSCellImagePosition::ImageLeading);
            b.setImageHugsTitle(true);
            b.setAlignment(if metric.is_some() { NSTextAlignment::Right } else { NSTextAlignment::Left });
            b
        }).collect();
        let _ = this.ivars().titles.set(titles);
        outline.setHeaderView(None);
        outline.setStyle(NSTableViewStyle::Plain);
        outline.setColumnAutoresizingStyle(NSTableViewColumnAutoresizingStyle::FirstColumnOnlyAutoresizingStyle);
        outline.setRowSizeStyle(NSTableViewRowSizeStyle::Custom);
        outline.setRowHeight(ROW_H);
        outline.setIntercellSpacing(NSSize::new(0.0, 0.0));
        outline.setIndentationPerLevel(14.0);
        outline.setAutoresizesOutlineColumn(false);
        outline.setAllowsColumnReordering(false);
        outline.setAllowsColumnResizing(false);
        outline.setAllowsMultipleSelection(false);
        outline.setAllowsTypeSelect(false);
        // The glass behind the window shows through.
        outline.setBackgroundColor(&NSColor::clearColor());
        outline.setAccessibilityLabel(Some(ns_string!("Apps and processes")));
        // SAFETY: AppKit keeps these unretained; the app keeps the List until it exits.
        unsafe {
            outline.setStronglyReferencesItems(true);
            outline.setDataSource(Some(ProtocolObject::from_ref(&*this)));
            outline.setDelegate(Some(ProtocolObject::from_ref(&*this)));
        }
        scroll.setDocumentView(Some(&outline));
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        scroll.setScrollerStyle(NSScrollerStyle::Overlay);
        scroll.setBorderType(NSBorderType::NoBorder);
        scroll.setDrawsBackground(false);
        scroll.setAutomaticallyAdjustsContentInsets(false);
        scroll.setContentInsets(NSEdgeInsets { top: 0.0, left: 0.0, bottom: BOTTOM_INSET, right: 0.0 });
        this.mark_sorted_column();
        this
    }

    pub fn scroll(&self) -> &NSScrollView { &self.ivars().scroll }

    pub fn outline(&self) -> &NSOutlineView { &self.ivars().outline }

    pub fn titles(&self) -> &[Retained<NSButton>] { self.ivars().titles.get().map_or(&[], Vec::as_slice) }

    /// `frame` holds the column titles and the rows below them.
    pub fn place(&self, frame: NSRect) {
        let (x, y, w, h) = (frame.origin.x, frame.origin.y, frame.size.width, frame.size.height);
        let numbers = COLUMNS.len() - 1;
        for (i, b) in self.titles().iter().enumerate() {
            let (left, width) = match i {
                0 => (x + PAD, 200.0),
                _ => (x + w - NUMBER_W * (numbers + 1 - i) as f64, NUMBER_W - PAD),
            };
            b.setFrame(rect(left, y, width, TITLES_H));
        }
        self.scroll().setFrame(rect(x, y + TITLES_H, w, (h - TITLES_H).max(0.0)));
        // The App column takes up the width that is left.
        self.ivars().outline.sizeToFit();
    }

    pub fn is_empty(&self) -> bool { self.ivars().roots.borrow().is_empty() }

    pub fn group(&self, key: &str) -> Option<Group> {
        match &*self.ivars().items.borrow().get(key)?.ivars().row.borrow() {
            Row::Group(g) => Some(g.clone()),
            Row::Proc { .. } => None,
        }
    }

    pub fn selection(&self) -> Selection {
        let Some(item) = self.selected_item() else { return Selection::None };
        match &*item.ivars().row.borrow() {
            Row::Group(g) => Selection::Group(g.clone()),
            Row::Proc { proc, owner } => match self.group(owner) {
                Some(group) => Selection::Proc { proc: proc.clone(), group },
                None => Selection::None,
            },
        }
    }

    pub fn set_metric(&self, m: Metric) {
        self.ivars().shared.metric.set(m);
        self.mark_sorted_column();
        self.refresh(true);
        self.ivars().outline.scrollRowToVisible(0);
    }

    pub fn set_query(&self, text: &str) {
        let query = text.trim().to_lowercase();
        if *self.ivars().query.borrow() == query { return; }
        *self.ivars().query.borrow_mut() = query;
        self.refresh(true);
    }

    pub fn update(&self, groups: Vec<Group>) {
        let gone = {
            let mut items = self.ivars().items.borrow_mut();
            let mut next = HashMap::with_capacity(groups.len());
            for g in groups {
                match items.remove_entry(&g.key) {
                    Some((key, item)) => { *item.ivars().row.borrow_mut() = Row::Group(g); next.insert(key, item); }
                    None => { next.insert(g.key.clone(), Item::new(Row::Group(g))); }
                }
            }
            std::mem::replace(&mut *items, next)
        };
        drop(gone);
        self.refresh(false);
    }

    /// For captures: expands and selects the first app with several processes, and shows the
    /// selection as in an active window.
    pub fn open_first(&self) {
        let outline = &self.ivars().outline;
        let first = self.ivars().roots.borrow().iter().find(|i| i.is_expandable()).cloned();
        let Some(item) = first else { return };
        // SAFETY: items are the type this data source hands out.
        let row = unsafe { outline.expandItem(Some(&item)); outline.rowForItem(Some(&item)) };
        if row < 0 { return; }
        outline.selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(row as usize), false);
        if let Some(view) = outline.rowViewAtRow_makeIfNecessary(row, true) { view.setEmphasized(true); }
    }

    fn mark_sorted_column(&self) {
        let arrow = NSImage::imageNamed(ns_string!("NSDescendingSortIndicator"));
        for (b, (_, m, _)) in self.titles().iter().zip(&COLUMNS) {
            let on = *m == Some(self.ivars().shared.metric.get());
            b.setImage(arrow.as_deref().filter(|_| on));
            b.setContentTintColor(Some(if on { &theme().ink } else { &theme().quiet }));
        }
    }

    fn column_index(&self, column: &NSTableColumn) -> Option<usize> {
        self.ivars().columns.get()?.iter().position(|c| std::ptr::eq(&**c, column))
    }

    fn cell_view(&self, outline: &NSOutlineView, column: Option<&NSTableColumn>, item: &AnyObject) -> Option<Retained<NSView>> {
        let (column, item) = (column?, as_item(item)?);
        let index = self.column_index(column)?;
        let id = ns_string!("cell");
        // SAFETY: no nib is involved, so the owner is not used.
        let reused = unsafe { outline.makeViewWithIdentifier_owner(id, None) }.and_then(|v| v.downcast::<RowCell>().ok());
        let cell = reused.unwrap_or_else(|| {
            let c = RowCell::new(self.ivars().shared.clone(), self.mtm());
            c.setIdentifier(Some(id));
            c
        });
        cell.show(item, index);
        Some(Retained::into_super(Retained::into_super(cell)))
    }

    fn selected_item(&self) -> Option<Retained<Item>> {
        let outline = &self.ivars().outline;
        let row = outline.selectedRow();
        if row < 0 { return None; }
        outline.itemAtRow(row)?.downcast::<Item>().ok()
    }

    fn pointer_inside(&self) -> bool {
        let scroll = &self.ivars().scroll;
        let Some(window) = scroll.window().filter(|w| w.isVisible()) else { return false };
        let p = scroll.convertPoint_fromView(window.mouseLocationOutsideOfEventStream(), None);
        let b = scroll.bounds();
        p.x >= b.origin.x && p.y >= b.origin.y && p.x < b.origin.x + b.size.width && p.y < b.origin.y + b.size.height
    }

    fn build_children(&self, item: &Item) {
        if item.ivars().children.borrow().is_some() { return; }
        let mut made = item.make_children(&[]);
        sort(&mut made, self.ivars().shared.metric.get());
        *item.ivars().children.borrow_mut() = Some(made);
    }

    /// Brings the outline view in line with the items. `by_user` sorts at once, wherever the pointer is.
    fn refresh(&self, by_user: bool) {
        let iv = self.ivars();
        let metric = iv.shared.metric.get();
        let hold = !by_user && iv.held.get() < HOLD_REFRESHES && self.pointer_inside();
        iv.held.set(if hold { iv.held.get() + 1 } else { 0 });

        let mut want: Vec<_> = {
            let query = iv.query.borrow();
            iv.items.borrow().values().filter(|i| i.matches(&query)).cloned().collect()
        };
        let largest = want.iter().filter_map(|i| i.ivars().row.borrow().value(metric)).fold(0.0, f64::max);
        iv.shared.largest.set(largest);
        sort(&mut want, metric);
        let old = iv.roots.borrow().clone();
        if hold { want = keep_order(&old, want); }

        iv.updating.set(true);
        NSAnimationContext::beginGrouping();
        NSAnimationContext::currentContext().setDuration(0.0);
        self.change_rows(None, &old, want.clone());
        let shown: HashSet<usize> = ids(&want).into_iter().collect();
        // Rows filtered out are forgotten by the outline view; they are built afresh when they return.
        for item in iv.items.borrow().values().filter(|i| !shown.contains(&(Retained::as_ptr(i) as usize))) {
            *item.ivars().children.borrow_mut() = None;
        }
        for item in &want { self.refresh_children(item, hold); }
        NSAnimationContext::endGrouping();
        iv.updating.set(false);

        self.sync_cells();
        app::selection_changed();
    }

    fn refresh_children(&self, item: &Retained<Item>, hold: bool) {
        let iv = self.ivars();
        let outline = &iv.outline;
        let old = item.ivars().children.borrow().clone();
        if let Some(old) = old {
            let mut want = item.make_children(&old);
            sort(&mut want, iv.shared.metric.get());
            if hold { want = keep_order(&old, want); }
            self.change_rows(Some(item), &old, want);
        }
        let expandable = item.is_expandable();
        // SAFETY (all below): items are the type this data source hands out.
        if item.ivars().expandable.replace(expandable) != expandable {
            unsafe { outline.reloadItem(Some(item)) };
        }
        if expandable && item.ivars().expanded.get() && !unsafe { outline.isItemExpanded(Some(item)) } {
            unsafe { outline.expandItem(Some(item)) };
        }
    }

    fn change_rows(&self, parent: Option<&Retained<Item>>, old: &[Retained<Item>], new: Vec<Retained<Item>>) {
        let iv = self.ivars();
        let outline = &iv.outline;
        let store = |rows: Vec<Retained<Item>>| match parent {
            None => drop(iv.roots.replace(rows)),
            Some(p) => drop(p.ivars().children.replace(Some(rows))),
        };
        let (before, after) = (ids(old), ids(&new));
        if before == after { return store(new); }

        let object: Option<&AnyObject> = match parent { Some(p) => Some(p), None => None };
        // SAFETY (all below): items are the type this data source hands out, and the steps are
        // valid for the row counts it reported before.
        let open = object.is_none() || unsafe { outline.isItemExpanded(object) };
        match plan(&before, &after, MAX_OPS).filter(|_| open) {
            Some(ops) => {
                outline.beginUpdates();
                store(new);
                for op in ops {
                    let none = NSTableViewAnimationOptions::EffectNone;
                    unsafe {
                        match op {
                            Op::Remove(i) => outline.removeItemsAtIndexes_inParent_withAnimation(&NSIndexSet::indexSetWithIndex(i), object, none),
                            Op::Insert(i) => outline.insertItemsAtIndexes_inParent_withAnimation(&NSIndexSet::indexSetWithIndex(i), object, none),
                            Op::Move(a, b) => outline.moveItemAtIndex_inParent_toIndex_inParent(a as NSInteger, object, b as NSInteger, object),
                        }
                    }
                }
                outline.endUpdates();
            }
            None => {
                let selected = self.selected_item();
                store(new);
                if object.is_none() { outline.reloadData(); }
                else { unsafe { outline.reloadItem_reloadChildren(object, true) }; }
                // A reload keeps the selected row number, not the selected item.
                let row = selected.map_or(-1, |s| unsafe { outline.rowForItem(Some(&s)) });
                if row >= 0 {
                    outline.selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(row as usize), false);
                } else {
                    // SAFETY: nil is a valid sender.
                    unsafe { outline.deselectAll(None) };
                }
            }
        }
    }

    fn sync_cells(&self) {
        let block = RcBlock::new(|row: NonNull<NSTableRowView>, _index: NSInteger| {
            // SAFETY: AppKit passes a live row view.
            let row = unsafe { row.as_ref() };
            for column in 0..COLUMNS.len().min(row.numberOfColumns() as usize) {
                if let Some(cell) = row.viewAtColumn(column as NSInteger).and_then(|v| v.downcast::<RowCell>().ok()) {
                    cell.sync();
                }
            }
        });
        self.ivars().outline.enumerateAvailableRowViewsUsingBlock(&block);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(old: &[usize], new: &[usize]) -> usize {
        let ops = plan(old, new, 1000).unwrap();
        let mut now = old.to_vec();
        for op in &ops {
            match *op {
                Op::Remove(i) => { now.remove(i); }
                // The outline view fetches inserted rows at the end, so an insert must land on its final index.
                Op::Insert(i) => { now.insert(i, new[i]); }
                Op::Move(a, b) => { let v = now.remove(a); now.insert(b, v); }
            }
        }
        assert_eq!(now, new);
        ops.len()
    }

    #[test]
    fn plans_reach_the_new_order() {
        assert_eq!(check(&[1, 2, 3], &[1, 2, 3]), 0);
        assert_eq!(check(&[1, 2, 3, 4, 5], &[2, 3, 4, 5, 1]), 1);
        assert_eq!(check(&[1, 2, 3, 4, 5], &[5, 1, 2, 3, 4]), 1);
        check(&[1, 2, 3, 4], &[4, 3, 2, 1]);
        check(&[1, 2, 3], &[7, 3, 8, 1, 9]);
        check(&[], &[1, 2]);
        check(&[1, 2], &[]);
        // Many pseudo-random orders.
        let mut seed = 7u64;
        for _ in 0..200 {
            let mut pick = || (0..12).filter_map(|i| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (seed >> 40 & 3 != 0).then_some((seed >> 33, i))
            }).collect::<Vec<_>>();
            let (mut a, mut b) = (pick(), pick());
            a.sort();
            b.sort();
            let list = |v: Vec<(u64, usize)>| v.into_iter().map(|(_, i)| i).collect::<Vec<_>>();
            check(&list(a), &list(b));
        }
    }

    #[test]
    fn gives_up_when_a_reload_is_cheaper() {
        assert_eq!(plan(&[], &[1, 2, 3], 2), None);
    }

    #[test]
    fn unknown_values_sort_last() {
        assert!(rank(None, Metric::Cpu) < rank(Some(0.0), Metric::Cpu));
        assert_eq!(rank(Some(0.04), Metric::Cpu), rank(Some(0.0), Metric::Cpu));
        let steps = [None, Some(0.0), Some(0.98), Some(1.0), Some(1.6)].map(|v| rank(v, Metric::Energy));
        assert!(steps.is_sorted_by(|a, b| a < b), "{steps:?}");
    }
}
