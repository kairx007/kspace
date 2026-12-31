//! Reclaimable items by category, one category at a time.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::time::SystemTime;

use kspace_core::{Category, EntryId, EntryKind, Evidence, Level, Reclaimable, Scan, ScanState};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Text};

use crate::list::List;
use crate::pace::Pace;
use crate::page::{self, Name, Page};
use crate::selection::Selection;
use crate::status::{self, Subject};
use crate::text::{self, keep_end, keep_start, printable};

const CATEGORY_KEYS: [&str; 5] = ["↑↓ move", "→ open", "Tab folders", "s summary", "q quit"];

/// Narrower windows leave out how old an item is.
const AGE_MIN_WIDTH: u16 = 40;
/// Narrower windows leave out the level too.
const LEVEL_MIN_WIDTH: u16 = 28;

/// Taking in this many items takes about a millisecond at most.
const QUICK_TO_SORT: u64 = 2_000;

/// Only shows what was found. The cursor selects nothing by itself.
pub(crate) struct ReclaimableView {
    subject: Subject,
    totals: BTreeMap<Category, Total>,
    /// Biggest first.
    categories: List<Category>,
    opened: Option<Opened>,
    order: Order,
    sorting: Pace,
}

#[derive(Default)]
struct Total {
    size: u64,
    count: u64,
}

/// The category whose items are listed.
struct Opened {
    category: Category,
    list: List<EntryId>,
    items: BTreeMap<EntryId, Item>,
}

/// What the scan knows about an item beyond its entry.
struct Item {
    level: Level,
    evidence: Option<Evidence>,
    modified: Option<SystemTime>,
}

#[derive(Clone, Copy)]
enum Order {
    /// Biggest first.
    Size,
    /// Oldest first, and unknown ages last.
    Age,
}

impl ReclaimableView {
    pub(crate) fn new(scan: &Scan, subject: Subject) -> Self {
        let mut view = Self {
            subject,
            totals: BTreeMap::new(),
            categories: List::new(Vec::new(), None),
            opened: None,
            order: Order::Size,
            sorting: Pace::new(),
        };
        view.reload(scan);
        view
    }

    /// Takes in new results. Call this after every update while the view is
    /// shown, with whether it changed anything. Many items are sorted now and
    /// then while the scan runs, like the entries of a big folder.
    pub(crate) fn refresh(&mut self, scan: &Scan, changed: bool) {
        let ended = scan.state() != ScanState::Running;
        let count: u64 = self.totals.values().map(|total| total.count).sum();
        let quick = count <= QUICK_TO_SORT;
        if self.sorting.is_due(changed, ended || quick) {
            self.reload(scan);
        }
    }

    pub(crate) fn reload(&mut self, scan: &Scan) {
        self.totals.clear();
        for item in scan.reclaimable() {
            let total = self.totals.entry(item.category).or_default();
            total.size += item.entry.size;
            total.count += 1;
        }
        let mut categories: Vec<_> = self.totals.keys().copied().collect();
        categories.sort_by_key(|category| Reverse(self.totals[category].size));
        self.categories.set(categories);

        // Its last item can turn out to be protected, or part of another item.
        self.opened
            .take_if(|opened| !self.totals.contains_key(&opened.category));
        if let Some(opened) = &mut self.opened {
            opened.reload(scan, self.order);
        }
        // Counts from the end of the sort, and covers sorts nobody asked for.
        self.sorting.done();
    }

    pub(crate) fn move_down(&mut self) {
        match &mut self.opened {
            Some(opened) => opened.list.move_down(),
            None => self.categories.move_down(),
        }
    }

    pub(crate) fn move_up(&mut self) {
        match &mut self.opened {
            Some(opened) => opened.list.move_up(),
            None => self.categories.move_up(),
        }
    }

    /// Opens the category at the cursor. Items don't open.
    pub(crate) fn open(&mut self, scan: &Scan) {
        if self.opened.is_none()
            && let Some(category) = self.categories.cursor()
        {
            self.opened = Some(Opened {
                category,
                list: List::new(Vec::new(), None),
                items: BTreeMap::new(),
            });
            self.reload(scan);
        }
    }

    /// Whether the categories are listed, and not the items of one.
    pub(crate) fn lists_categories(&self) -> bool {
        self.opened.is_none()
    }

    /// The item at the cursor. A category is none.
    pub(crate) fn item(&self) -> Option<EntryId> {
        self.opened.as_ref()?.list.cursor()
    }

    /// Goes back to the categories, with the cursor on the one just left.
    pub(crate) fn go_back(&mut self) {
        self.opened = None;
    }

    /// Switches the items between biggest first and oldest first. Categories
    /// have no age, so they stay as they are.
    pub(crate) fn change_order(&mut self, scan: &Scan) {
        if self.opened.is_some() {
            self.order = match self.order {
                Order::Size => Order::Age,
                Order::Age => Order::Size,
            };
            self.reload(scan);
        }
    }

    pub(crate) fn draw(
        &mut self,
        scan: &Scan,
        selection: &Selection,
        now: SystemTime,
        frame: &mut Frame,
    ) {
        // More may be found wherever the scan hasn't been.
        let scanned = scan.tree().root();
        if let Some(opened) = &mut self.opened {
            let (order, sort) = match self.order {
                Order::Size => ("biggest first", "o sort: size"),
                Order::Age => ("oldest first", "o sort: age"),
            };
            let page = Page {
                subject: self.subject,
                title: format!("{}, {order}", opened.category.name()),
                cut_title: keep_start,
                total: self.totals[&opened.category].size,
                scanned,
                // The first are left out first, so those for deleting are last.
                keys: &[
                    "↑↓ move",
                    "← back",
                    "s summary",
                    "Tab folders",
                    "Space select",
                    "d delete",
                    sort,
                    "q quit",
                ],
                selection,
            };
            page.draw(scan, frame, |frame, area| {
                opened.draw_list(scan, selection, now, frame, area);
            });
            return;
        }
        let total = self.totals.values().map(|total| total.size).sum();
        let page = Page {
            subject: self.subject,
            title: match self.subject {
                Subject::Scan => format!("Reclaimable in {}", printable(scanned.name)),
                Subject::CacheCheck => "Developer caches on this Mac".into(),
            },
            cut_title: keep_start,
            total,
            scanned,
            keys: &CATEGORY_KEYS,
            selection,
        };
        page.draw(scan, frame, |frame, area| {
            if self.categories.is_empty() {
                let lines =
                    text::wrap(&status::nothing_reclaimable(scan, self.subject), area.width);
                let lines: Vec<_> = lines.into_iter().map(Line::from).collect();
                frame.render_widget(Text::from(lines), area);
            }
            self.categories.draw(frame, area, |category, width| {
                category_row(
                    category,
                    &self.totals[&category],
                    total,
                    scan,
                    self.subject,
                    width,
                )
            });
        });
    }
}

impl Opened {
    fn reload(&mut self, scan: &Scan, order: Order) {
        let mut items: Vec<Reclaimable> = scan
            .reclaimable()
            .filter(|item| item.category == self.category)
            .collect();
        items.sort_unstable_by_key(|item| {
            let by_age = match order {
                Order::Size => None,
                Order::Age => Some((item.modified.is_none(), item.modified)),
            };
            (by_age, Reverse(item.entry.size), item.entry.id)
        });
        self.list
            .set(items.iter().map(|item| item.entry.id).collect());
        self.items = items
            .into_iter()
            .map(|item| {
                let known = Item {
                    level: item.level,
                    evidence: item.evidence.cloned(),
                    modified: item.modified,
                };
                (item.entry.id, known)
            })
            .collect();
    }

    /// Draws the items and, if there is room, more about the one at the cursor.
    fn draw_list(
        &mut self,
        scan: &Scan,
        selection: &Selection,
        now: SystemTime,
        frame: &mut Frame,
        area: Rect,
    ) {
        let mut area = area;
        if let Some(id) = self.list.cursor() {
            let evidence = match &self.items[&id].evidence {
                Some(evidence) => printable(evidence.to_string().as_ref()),
                None => "none".into(),
            };
            let details = [
                keep_end(&path(scan, id), area.width),
                keep_start(&format!("Evidence: {evidence}"), area.width),
            ];
            let details = details.into_iter().map(Line::from).collect();
            area = page::draw_below(details, frame, area);
        }
        self.list.draw(frame, area, |id, width| {
            let mark = selection.mark(&scan.tree().entry(id), scan.state());
            item_row(id, mark, &self.items[&id], now, scan, width)
        });
    }
}

/// The path inside the scanned folder.
fn path(scan: &Scan, id: EntryId) -> String {
    let path = scan.tree().path(id);
    let root = scan.tree().root().name;
    let inside = match path.strip_prefix(root) {
        // Paths from the top of the disk are clearer in full, and the scanned
        // folder can be an item itself.
        Ok(inside) if root != "/" && !inside.as_os_str().is_empty() => inside,
        _ => &path,
    };
    printable(inside.as_os_str())
}

fn category_row(
    category: Category,
    total: &Total,
    all: u64,
    scan: &Scan,
    subject: Subject,
    width: u16,
) -> Line<'static> {
    // More of the category may be wherever the scan hasn't been.
    let mark = status::mark_whole(scan, subject);
    let name = Name {
        text: &printable(category.name().as_ref()),
        cut: keep_start,
        is_folder: false,
        note: &text::count(total.count, "item", "items"),
        min_width: None,
    };
    name.after(page::size_and_bar(mark, total.size, all, width), width)
}

fn item_row(
    id: EntryId,
    mark: char,
    item: &Item,
    now: SystemTime,
    scan: &Scan,
    width: u16,
) -> Line<'static> {
    let entry = scan.tree().entry(id);
    let mut start = page::mark_and_size(mark, entry.size, width);
    if width >= LEVEL_MIN_WIDTH {
        start += &format!("{:<7} ", status::level(item.level));
    }
    if width >= AGE_MIN_WIDTH {
        let age = item.modified.map(|time| text::age(time, now));
        start += &format!("{:>10}  ", age.as_deref().unwrap_or("unknown"));
    }
    let name = Name {
        text: &path(scan, id),
        cut: keep_end,
        is_folder: entry.kind == EntryKind::Folder,
        note: &status::note(&entry, scan.state()),
        // The path tells items apart, so it matters more than the note.
        min_width: None,
    };
    name.after(start, width)
}
