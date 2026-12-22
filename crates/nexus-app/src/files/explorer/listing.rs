//! The entries of a folder on the screen: sorting, selection and keyboard
//! moves. Made for up to 100 000 rows: sorting works on numbers and
//! prepared keys, and the window asks for the visible rows only.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};

use nexus_core::files::{Entry, EntryKind};

use super::names;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Column {
    #[default]
    Name,
    Size,
    Modified,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sort {
    pub by: Column,
    pub descending: bool,
}

impl Sort {
    /// A click on a column's title: that column, or the other way round.
    pub fn clicked(self, by: Column) -> Sort {
        Sort {
            by,
            descending: self.by == by && !self.descending,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// As the device calls it.
    pub name: String,
    /// As the window shows it ([`names::show`]).
    pub shown: String,
    key: String,
    pub kind: EntryKind,
    pub size: u64,
    pub modified: Option<i64>,
    pub hidden: bool,
}

impl From<Entry> for Row {
    fn from(e: Entry) -> Self {
        Row {
            shown: names::show(&e.name),
            key: e.name.to_lowercase(),
            name: e.name,
            kind: e.kind,
            size: e.size,
            modified: e.modified,
            hidden: e.hidden,
        }
    }
}

impl Row {
    pub fn is_dir(&self) -> bool {
        self.kind == EntryKind::Dir
    }
}

/// Folders first, then by the column, then by name.
fn compare(a: &Row, b: &Row, sort: Sort) -> Ordering {
    let kind = b.is_dir().cmp(&a.is_dir());
    let name = || a.key.cmp(&b.key).then_with(|| a.name.cmp(&b.name));
    let column = match sort.by {
        Column::Name => name(),
        // Folders have no size.
        Column::Size if a.is_dir() && b.is_dir() => return kind.then_with(name),
        Column::Size => a.size.cmp(&b.size),
        Column::Modified => a.modified.cmp(&b.modified),
    };
    let column = if sort.descending {
        column.reverse()
    } else {
        column
    };
    kind.then(column).then_with(name)
}

/// How a click or a key changes the selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum How {
    /// Only this one.
    One,
    /// This one too, or not any more (Ctrl).
    Toggle,
    /// Everything from the last one to this one (Shift).
    Range,
}

/// A step with the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    By(isize),
    First,
    Last,
}

/// A folder's entries. A *position* is a place on the screen (0 is the
/// top), after sorting.
#[derive(Debug, Clone, Default)]
pub struct Listing {
    rows: Vec<Row>,
    /// Row numbers in the order of the screen.
    order: Vec<u32>,
    sort: Sort,
    /// Row numbers.
    selected: BTreeSet<u32>,
    /// Row numbers: where the keyboard is, and where a range starts.
    cursor: Option<u32>,
    anchor: Option<u32>,
}

impl Listing {
    pub fn new(rows: Vec<Row>, sort: Sort) -> Listing {
        let mut listing = Listing {
            order: (0..rows.len() as u32).collect(),
            rows,
            sort,
            ..Listing::default()
        };
        listing.arrange();
        listing
    }

    fn arrange(&mut self) {
        let (rows, sort) = (&self.rows, self.sort);
        self.order
            .sort_unstable_by(|a, b| compare(&rows[*a as usize], &rows[*b as usize], sort));
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn sort(&self) -> Sort {
        self.sort
    }

    pub fn set_sort(&mut self, sort: Sort) {
        if self.sort != sort {
            self.sort = sort;
            self.arrange();
        }
    }

    pub fn row(&self, position: usize) -> Option<&Row> {
        self.order.get(position).map(|n| &self.rows[*n as usize])
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn is_selected(&self, position: usize) -> bool {
        self.order
            .get(position)
            .is_some_and(|n| self.selected.contains(n))
    }

    pub fn is_cursor(&self, position: usize) -> bool {
        self.cursor.is_some() && self.order.get(position).copied() == self.cursor
    }

    /// The chosen entries, in the order of the screen.
    pub fn selected(&self) -> Vec<&Row> {
        // Few of many: look those up instead of walking everything.
        if self.selected.len() * 8 < self.rows.len() {
            let mut few: Vec<&Row> = self
                .selected
                .iter()
                .map(|n| &self.rows[*n as usize])
                .collect();
            few.sort_by(|a, b| compare(a, b, self.sort));
            return few;
        }
        self.order
            .iter()
            .filter(|n| self.selected.contains(n))
            .map(|n| &self.rows[*n as usize])
            .collect()
    }

    pub fn selected_count(&self) -> usize {
        self.selected.len()
    }

    /// The only chosen entry.
    pub fn only_selected(&self) -> Option<&Row> {
        match self.selected.len() {
            1 => self.selected.first().map(|n| &self.rows[*n as usize]),
            _ => None,
        }
    }

    pub fn clear_selection(&mut self) {
        self.selected.clear();
        self.anchor = None;
    }

    pub fn select_all(&mut self) {
        self.selected = (0..self.rows.len() as u32).collect();
    }

    fn position_of(&self, row: u32) -> Option<usize> {
        self.order.iter().position(|n| *n == row)
    }

    pub fn choose(&mut self, position: usize, how: How) {
        let Some(row) = self.order.get(position).copied() else {
            return;
        };
        match how {
            How::One => {
                self.selected = BTreeSet::from([row]);
                self.anchor = Some(row);
            }
            How::Toggle => {
                if !self.selected.remove(&row) {
                    self.selected.insert(row);
                }
                self.anchor = Some(row);
            }
            How::Range => {
                let from = self
                    .anchor
                    .and_then(|a| self.position_of(a))
                    .unwrap_or(position);
                let (a, b) = (from.min(position), from.max(position));
                self.selected = self.order[a..=b].iter().copied().collect();
                self.anchor = self.order.get(from).copied();
            }
        }
        self.cursor = Some(row);
    }

    /// Moves with the keyboard; where it ends, to scroll there.
    pub fn step(&mut self, step: Step, extend: bool) -> Option<usize> {
        let last = self.order.len().checked_sub(1)?;
        let now = self.cursor.and_then(|c| self.position_of(c));
        let to = match (step, now) {
            (Step::First, _) => 0,
            (Step::Last, _) => last,
            // The first key only shows where the keyboard is.
            (Step::By(n), None) if n > 0 => 0,
            (Step::By(_), None) => last,
            (Step::By(n), Some(at)) => at.saturating_add_signed(n).min(last),
        };
        self.choose(to, if extend { How::Range } else { How::One });
        Some(to)
    }

    /// The entry the keyboard is on.
    pub fn at_cursor(&self) -> Option<&Row> {
        self.cursor.map(|n| &self.rows[n as usize])
    }

    /// The same folder read again: what was chosen stays so, if it is
    /// still there.
    pub fn renew(&mut self, rows: Vec<Row>) {
        let name = |n: u32| self.rows[n as usize].name.clone();
        let chosen: Vec<String> = self.selected.iter().map(|n| name(*n)).collect();
        let (cursor, anchor) = (self.cursor.map(name), self.anchor.map(name));
        let mut new = Listing::new(rows, self.sort);
        if !chosen.is_empty() || cursor.is_some() {
            let numbers: HashMap<&str, u32> = new
                .rows
                .iter()
                .enumerate()
                .map(|(n, r)| (r.name.as_str(), n as u32))
                .collect();
            let find =
                |name: &Option<String>| name.as_deref().and_then(|n| numbers.get(n)).copied();
            let selected = chosen
                .iter()
                .filter_map(|n| numbers.get(n.as_str()).copied())
                .collect();
            let (cursor, anchor) = (find(&cursor), find(&anchor));
            new.selected = selected;
            new.cursor = cursor;
            new.anchor = anchor;
        }
        *self = new;
    }
}

// ------------------------------------------------------------ the actions

/// Why an action cannot be used now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    ReadOnly,
    Offline,
    /// The folder is not on the screen (yet).
    NotReady,
    /// Nothing is chosen.
    ChooseSomething,
    /// More than one is chosen.
    ChooseOne,
}

impl Why {
    pub fn key(self) -> &'static str {
        match self {
            Why::ReadOnly => "files.explore.why.read_only",
            Why::Offline => "files.explore.why.offline",
            Why::NotReady => "files.explore.why.not_ready",
            Why::ChooseSomething => "files.explore.why.choose_something",
            Why::ChooseOne => "files.explore.why.choose_one",
        }
    }
}

/// `None`: it can be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Actions {
    pub upload: Option<Why>,
    pub new_folder: Option<Why>,
    pub download: Option<Why>,
    pub rename: Option<Why>,
    pub move_to: Option<Why>,
    pub delete: Option<Why>,
}

/// What can be done in a folder. The device decides in the end: it refuses
/// every change to a read-only share.
pub fn actions(ready: bool, online: bool, read_only: bool, chosen: usize) -> Actions {
    let folder = if !online {
        Some(Why::Offline)
    } else if !ready {
        Some(Why::NotReady)
    } else {
        None
    };
    let write = folder.or(read_only.then_some(Why::ReadOnly));
    let some = (chosen == 0).then_some(Why::ChooseSomething);
    let one = some.or((chosen > 1).then_some(Why::ChooseOne));
    Actions {
        upload: write,
        new_folder: write,
        download: folder.or(some),
        rename: write.or(one),
        move_to: write.or(some),
        delete: write.or(some),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, kind: EntryKind, size: u64, modified: i64) -> Row {
        Row::from(Entry {
            name: name.into(),
            kind,
            size,
            modified: Some(modified),
            hidden: false,
        })
    }

    fn mockup() -> Vec<Row> {
        vec![
            row("video-final.mp4", EntryKind::File, 4_700, 30),
            row("Boceto.psd", EntryKind::File, 184, 40),
            row("texturas", EntryKind::Dir, 0, 50),
            row("notas.txt", EntryKind::File, 3, 60),
            row("música", EntryKind::Dir, 0, 10),
        ]
    }

    fn names(l: &Listing) -> Vec<&str> {
        (0..l.len())
            .map(|p| l.row(p).unwrap().name.as_str())
            .collect()
    }

    fn chosen(l: &Listing) -> Vec<&str> {
        l.selected().iter().map(|r| r.name.as_str()).collect()
    }

    #[test]
    fn folders_stay_first_in_every_order() {
        let mut l = Listing::new(mockup(), Sort::default());
        assert_eq!(
            names(&l),
            [
                "música",
                "texturas",
                "Boceto.psd",
                "notas.txt",
                "video-final.mp4"
            ]
        );
        l.set_sort(l.sort().clicked(Column::Name));
        assert_eq!(
            names(&l),
            [
                "texturas",
                "música",
                "video-final.mp4",
                "notas.txt",
                "Boceto.psd"
            ]
        );
        l.set_sort(l.sort().clicked(Column::Size));
        assert_eq!(
            names(&l),
            [
                "música",
                "texturas",
                "notas.txt",
                "Boceto.psd",
                "video-final.mp4"
            ]
        );
        l.set_sort(l.sort().clicked(Column::Size));
        assert_eq!(
            names(&l)[2..],
            ["video-final.mp4", "Boceto.psd", "notas.txt"]
        );
        assert_eq!(names(&l)[..2], ["música", "texturas"]);
        l.set_sort(l.sort().clicked(Column::Modified));
        assert_eq!(
            names(&l),
            [
                "música",
                "texturas",
                "video-final.mp4",
                "Boceto.psd",
                "notas.txt"
            ]
        );
        // The same column again turns it round, another starts upwards.
        assert!(l.sort().clicked(Column::Modified).descending);
        assert!(!l.sort().clicked(Column::Name).descending);
    }

    #[test]
    fn clicks_choose_one_some_or_a_range() {
        let mut l = Listing::new(mockup(), Sort::default());
        l.choose(2, How::One);
        assert_eq!(chosen(&l), ["Boceto.psd"]);
        assert_eq!(l.only_selected().unwrap().name, "Boceto.psd");
        l.choose(0, How::Toggle);
        assert_eq!(chosen(&l), ["música", "Boceto.psd"]);
        assert_eq!(l.only_selected(), None);
        l.choose(0, How::Toggle);
        assert_eq!(chosen(&l), ["Boceto.psd"]);
        l.choose(1, How::One);
        l.choose(3, How::Range);
        assert_eq!(chosen(&l), ["texturas", "Boceto.psd", "notas.txt"]);
        // A second range starts at the same place.
        l.choose(0, How::Range);
        assert_eq!(chosen(&l), ["música", "texturas"]);
        assert!(l.is_selected(0) && !l.is_selected(2) && l.is_cursor(0));
        l.choose(99, How::One);
        assert_eq!(l.selected_count(), 2);
        l.select_all();
        assert_eq!(l.selected_count(), 5);
        l.clear_selection();
        assert!(chosen(&l).is_empty());
    }

    #[test]
    fn the_keyboard_moves_and_extends() {
        let mut l = Listing::new(mockup(), Sort::default());
        assert_eq!(l.step(Step::By(1), false), Some(0));
        assert_eq!(l.step(Step::By(1), false), Some(1));
        assert_eq!(l.step(Step::By(1), true), Some(2));
        assert_eq!(chosen(&l), ["texturas", "Boceto.psd"]);
        assert_eq!(l.step(Step::By(100), false), Some(4));
        assert_eq!(l.step(Step::By(-100), false), Some(0));
        assert_eq!(l.step(Step::Last, true), Some(4));
        assert_eq!(l.selected_count(), 5);
        assert_eq!(l.step(Step::First, false), Some(0));
        assert_eq!(l.at_cursor().unwrap().name, "música");
        assert_eq!(Listing::default().step(Step::Last, false), None);
    }

    #[test]
    fn a_refresh_keeps_what_was_chosen() {
        let mut l = Listing::new(mockup(), Sort::default());
        l.choose(2, How::One);
        l.choose(4, How::Toggle);
        let mut rows = mockup();
        rows.retain(|r| r.name != "Boceto.psd");
        rows.insert(0, row("aaa.txt", EntryKind::File, 1, 1));
        l.renew(rows);
        assert_eq!(chosen(&l), ["video-final.mp4"]);
        assert_eq!(l.at_cursor().unwrap().name, "video-final.mp4");
        l.renew(Vec::new());
        assert_eq!((l.selected_count(), l.at_cursor()), (0, None));
    }

    #[test]
    fn a_hundred_thousand_entries_are_sorted_quickly() {
        let rows: Vec<Row> = (0..100_000u64)
            .map(|n| {
                row(
                    &format!("archivo {}", n * 7919 % 100_000),
                    EntryKind::File,
                    n,
                    0,
                )
            })
            .collect();
        let start = std::time::Instant::now();
        let mut l = Listing::new(rows, Sort::default());
        l.set_sort(Sort {
            by: Column::Size,
            descending: true,
        });
        l.choose(99_999, How::One);
        assert_eq!(l.selected().len(), 1);
        assert_eq!(l.row(0).unwrap().size, 99_999);
        // Far more than needed, also without optimisation.
        assert!(start.elapsed().as_secs() < 10);
    }

    #[test]
    fn what_can_be_done() {
        let all = actions(true, true, false, 1);
        assert_eq!(
            [
                all.upload,
                all.new_folder,
                all.download,
                all.rename,
                all.move_to,
                all.delete
            ],
            [None; 6]
        );
        // Read-only: only downloads, whatever is chosen.
        for chosen in [0, 1, 3] {
            let a = actions(true, true, true, chosen);
            for w in [a.upload, a.new_folder, a.rename, a.move_to, a.delete] {
                assert_eq!(w, Some(Why::ReadOnly));
            }
            assert_eq!(a.download.is_none(), chosen > 0);
        }
        let none = actions(true, true, false, 0);
        assert_eq!((none.upload, none.new_folder), (None, None));
        for w in [none.download, none.rename, none.move_to, none.delete] {
            assert_eq!(w, Some(Why::ChooseSomething));
        }
        let many = actions(true, true, false, 2);
        assert_eq!(many.rename, Some(Why::ChooseOne));
        assert_eq!(
            (many.download, many.move_to, many.delete),
            (None, None, None)
        );
        let off = actions(true, false, false, 1);
        assert_eq!(
            (off.download, off.upload),
            (Some(Why::Offline), Some(Why::Offline))
        );
        let loading = actions(false, true, false, 0);
        assert_eq!(
            (loading.download, loading.upload),
            (Some(Why::NotReady), Some(Why::NotReady))
        );
    }
}
