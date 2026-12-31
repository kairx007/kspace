//! Moving through a scanned tree, one folder at a time.

use std::cmp::Reverse;

use kspace_core::{Entry, EntryId, EntryKind, Scan, ScanState, Tree, Unreadable};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Text};

use crate::list::List;
use crate::pace::Pace;
use crate::page::{self, Name, Page};
use crate::selection::Selection;
use crate::status::{self, Subject};
use crate::text::{self, keep_end, keep_start, printable};

const KEYS: [&str; 8] = [
    "↑↓ move",
    "→ open",
    "← up",
    "Space select",
    "d delete",
    "Tab reclaimable",
    "s summary",
    "q quit",
];

/// A note about an entry is left out if it leaves less than this for the name.
const NAME_MIN_WIDTH: u16 = 10;

/// Sorting this many entries takes about a millisecond at most.
const QUICK_TO_SORT: usize = 10_000;

pub(crate) struct Browser {
    subject: Subject,
    folder: EntryId,
    /// What is directly inside `folder`, biggest first.
    list: List<EntryId>,
    /// Whether `list` can still change.
    finished: bool,
    sorting: Pace,
}

impl Browser {
    pub(crate) fn new(tree: &Tree, subject: Subject) -> Self {
        Self {
            subject,
            folder: EntryId::ROOT,
            list: List::new(sorted(tree, EntryId::ROOT), None),
            finished: tree.root().finished,
            sorting: Pace::new(),
        }
    }

    /// Takes in new results. Call this after every update, with whether it
    /// changed anything: a big folder is sorted now and then while its scan
    /// runs, so the last results may be sorted in later.
    ///
    /// A change deep inside counts too, because it changes the size of a row.
    pub(crate) fn refresh(&mut self, scan: &Scan, changed: bool) {
        if self.finished {
            return;
        }
        let tree = scan.tree();
        let ended = tree.entry(self.folder).finished || scan.state() != ScanState::Running;
        let quick = self.list.len() <= QUICK_TO_SORT;
        if self.sorting.is_due(changed, ended || quick) {
            self.reload(tree);
        }
    }

    pub(crate) fn move_down(&mut self) {
        self.list.move_down();
    }

    pub(crate) fn move_up(&mut self) {
        self.list.move_up();
    }

    /// The entry at the cursor, which is never the scanned folder itself.
    pub(crate) fn entry(&self) -> Option<EntryId> {
        self.list.cursor()
    }

    /// Opens the entry at the cursor if it is a folder.
    pub(crate) fn open(&mut self, tree: &Tree) {
        if let Some(id) = self.list.cursor()
            && tree.entry(id).kind == EntryKind::Folder
        {
            self.go_to(tree, id, None);
        }
    }

    /// Goes back up with the cursor on the folder just left.
    pub(crate) fn go_up(&mut self, tree: &Tree) {
        if let Some(parent) = tree.parent(self.folder) {
            self.go_to(tree, parent, Some(self.folder));
        }
    }

    pub(crate) fn draw(&mut self, scan: &Scan, selection: &Selection, frame: &mut Frame) {
        let folder = scan.tree().entry(self.folder);
        let title = if self.lists_locations() {
            "Folders checked for developer caches".into()
        } else {
            printable(scan.tree().path(self.folder).as_os_str())
        };
        let page = Page {
            subject: self.subject,
            title,
            cut_title: keep_end,
            total: folder.size,
            scanned: folder,
            keys: &KEYS,
            selection,
        };
        page.draw(scan, frame, |frame, area| {
            self.draw_list(scan, selection, frame, area)
        });
    }

    fn draw_list(&mut self, scan: &Scan, selection: &Selection, frame: &mut Frame, area: Rect) {
        let tree = scan.tree();
        let folder = tree.entry(self.folder);
        let mut area = area;
        // A folder can also be blocked after some of its entries were read.
        let blocked = folder.unreadable == Some(Unreadable::PrivacyProtection);
        if self.list.is_empty() || blocked {
            let message = status::nothing_to_list(&folder, scan.state(), self.subject);
            let lines = message.iter().flat_map(|line| text::wrap(line, area.width));
            let lines: Vec<_> = lines.map(Line::from).collect();
            if self.list.is_empty() {
                frame.render_widget(Text::from(lines), area);
                return;
            }
            // The entries matter more when there isn't room for both.
            area = page::draw_below(lines, frame, area);
        }
        // The end of a full path says more than its start.
        let cut = if self.lists_locations() {
            keep_end
        } else {
            keep_start
        };
        self.list.draw(frame, area, |id, width| {
            let entry = tree.entry(id);
            let mark = selection.mark(&entry, scan.state());
            row(&entry, mark, folder.size, scan.state(), cut, width)
        });
    }

    /// Whether this is the top of a Cache Check. It isn't a real folder, and
    /// lists places far apart by their full paths.
    fn lists_locations(&self) -> bool {
        self.subject == Subject::CacheCheck && self.folder == EntryId::ROOT
    }

    fn go_to(&mut self, tree: &Tree, folder: EntryId, cursor: Option<EntryId>) {
        self.folder = folder;
        self.list = List::new(Vec::new(), cursor);
        self.reload(tree);
    }

    fn reload(&mut self, tree: &Tree) {
        self.list.set(sorted(tree, self.folder));
        self.finished = tree.entry(self.folder).finished;
        // Counts from the end of the sort, and covers sorts nobody asked for.
        self.sorting.done();
    }
}

/// What is directly inside a folder, biggest first.
fn sorted(tree: &Tree, folder: EntryId) -> Vec<EntryId> {
    // Looking entries up while sorting would be much slower.
    let mut entries: Vec<Entry> = tree.children(folder).collect();
    entries.sort_unstable_by_key(|entry| (Reverse(entry.size), entry.name, entry.id));
    entries.iter().map(|entry| entry.id).collect()
}

/// One entry as a line, with its first column free.
fn row(
    entry: &Entry,
    mark: char,
    total: u64,
    state: ScanState,
    cut: fn(&str, u16) -> String,
    width: u16,
) -> Line<'static> {
    let start = page::size_and_bar(mark, entry.size, total, width);
    let name = Name {
        text: &printable(entry.name),
        cut,
        is_folder: entry.kind == EntryKind::Folder,
        note: &status::note(entry, state),
        min_width: Some(NAME_MIN_WIDTH),
    };
    name.after(start, width)
}
