use std::collections::HashMap;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align2, Color32, Event, FontId, Key, Modifiers, Pos2, Rect, Sense, Vec2, text::CCursor,
    text::CCursorRange, text_edit::TextEditState,
};
use almanac::Impact;
use almanac_common::entry::{EntryId, StoredEntry};
use almanac_common::schema::{LabelRequest, TimeShown};

use crate::book::{Applied, Book, Change, CheckFor, Row, Time};
use crate::model::{self, Entry, Field, Filter, edit_text, parse_input, valid_key};
use crate::node::{Joining, Node};
use crate::settings::{self, Appearance, LOOKS, Settings};
use fastframe_ui::{
    AlertDialog, AlertDialogAction, Button, ButtonGroup, Combobox, Input, Label, Picker,
    SettingItem, Size, StatusBar, TextRole, Toggle, UiExt, button_styles,
};

const FONT_SIZE: f32 = 14.0;
const MAX_SUGGESTIONS: usize = 8;
/// how long typing has to pause before an edit is checked, which replays what follows it
const CHECK_DELAY: Duration = Duration::from_millis(250);
/// chars of the time in the gutter: "2026-12-11 14:03"
const TIME_COLS: usize = 16;
/// chars of the day in the gutter, when the time isn't shown: "~2026-12-11"
const DAY_COLS: usize = 11;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Slot {
    /// when it happened, in the gutter
    Time,
    Kind,
    Field(usize),
    /// Past the last field, where a new field gets added.
    End,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Cursor {
    row: usize,
    slot: Slot,
}

/// An entry being added, or changed, that isn't saved yet: there may be any number of them.
/// A new one shows after the others, or after the one it's inserted after. Neither is checked
/// as a whole until it's saved with Ctrl+Enter, so fields can be filled in any order.
struct Draft {
    /// what tells it apart, as rows come and go
    key: u64,
    /// the entry it changes, or none if it's a new one
    of: Option<EntryId>,
    entry: Entry,
    /// when it happened, if not as it's added, or right after `after`
    time: Option<Time>,
    /// the entry it shows after, if it's inserted rather than added at the end; it happened
    /// right after it, in the same second, unless it's given a time
    after: Option<EntryId>,
    errors: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowRef {
    /// one of `rows`, with its changes if it has any
    Entry(usize),
    /// the new entry of this key
    Draft(u64),
}

/// What a row shows, which stays the same as rows come and go.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Entry(EntryId),
    Draft(u64),
}

#[derive(Clone, PartialEq, Eq)]
enum Target {
    Time,
    Kind,
    Key,
    /// the value of a field, or of a new one with `key` when `field` is none
    Value {
        field: Option<usize>,
        key: String,
    },
}

#[derive(Clone)]
struct Suggestion {
    /// what it puts in the editor
    text: String,
    /// what it means, if the text doesn't say
    label: Option<String>,
    hint: &'static str,
}

struct Edit {
    target: Target,
    text: String,
    /// What it said before the edit.
    original: String,
    /// Text the suggestions were computed for.
    computed_for: Option<String>,
    /// what the state module suggests for the value, asked once and filtered as it's typed
    forms: Option<Vec<Suggestion>>,
    suggestions: Vec<Suggestion>,
    selected: Option<usize>,
    /// Only values from `suggestions` are accepted.
    constrained: bool,
    /// why the change would be rejected, and what it would break, as of the last check
    errors: Vec<String>,
    warnings: Vec<String>,
    /// when to check the change next, once typing pauses
    check_at: Option<Instant>,
    /// the check being made in the background, by its number
    checking: Option<u64>,
    focus_pending: bool,
}

/// A change that breaks other entries, waiting for the user to say whether to make it anyway.
struct Confirm {
    change: Change,
    /// the draft it saves, if it does
    from: Option<u64>,
    consequences: Vec<String>,
}

/// A saved entry opened on its own, with every version of it.
struct Focus {
    id: EntryId,
    /// Oldest first, as the ledger keeps them.
    versions: Vec<StoredEntry>,
    error: Option<String>,
}

#[derive(Default)]
struct Search {
    open: bool,
    query: String,
    focus_pending: bool,
    has_focus: bool,
    /// Rows that match, recomputed when `dirty`.
    matches: Vec<usize>,
    current: Option<usize>,
    dirty: bool,
}

#[derive(Default)]
struct FilterBox {
    query: String,
    parsed: Filter,
    /// The entry last changed here, shown even if the filter would hide it, so it doesn't
    /// vanish as it's saved.
    kept: Option<EntryId>,
    /// The row selected when the filter hid it, selected again once the filter shows it.
    hidden: Option<Place>,
    focus_pending: bool,
    has_focus: bool,
}

#[derive(Default)]
struct Status {
    text: String,
    error: bool,
}

/// The inputs of the screens besides the entries.
#[derive(Default)]
struct Forms {
    peers_open: bool,
    settings_open: bool,
    peer: String,
}

struct Palette {
    kind: Color32,
    punct: Color32,
    key: Color32,
    unknown_key: Color32,
    string: Color32,
    number: Color32,
    gutter: Color32,
    cursor_bg: Color32,
    selected_bg: Color32,
    draft_bg: Color32,
    edited_bg: Color32,
    match_bg: Color32,
    current_match_bg: Color32,
    error: Color32,
    warning: Color32,
}

impl Palette {
    /// The colours of the theme in `t`: its hues for the parts of entries and behind the rows,
    /// deepened on light backgrounds so text stays readable.
    fn new(t: &fastframe_ui::Tokens) -> Self {
        let h = t.hues;
        let ink = |c: Color32| {
            if t.dark {
                c
            } else {
                c.lerp_to_gamma(t.foreground, 0.35)
            }
        };
        let tint = |c: Color32, amount: f32| t.background.lerp_to_gamma(c, amount);
        Self {
            kind: ink(h.blue),
            punct: t.muted_foreground,
            key: ink(h.magenta),
            unknown_key: ink(h.magenta).lerp_to_gamma(t.muted_foreground, 0.5),
            string: ink(h.green),
            number: ink(h.yellow),
            gutter: t.muted_foreground,
            cursor_bg: tint(h.blue, 0.35),
            selected_bg: tint(h.blue, 0.12),
            draft_bg: tint(h.green, 0.12),
            edited_bg: tint(h.yellow, 0.14),
            match_bg: tint(h.yellow, 0.3),
            current_match_bg: tint(h.yellow, 0.6),
            error: ink(h.red),
            warning: ink(h.yellow),
        }
    }
}

pub struct App {
    /// the peer this app is, which tests go without
    node: Option<Node>,
    /// the ledger whose entries are shown
    book: Option<Book>,
    rows: Vec<Row>,
    /// Which of `rows` are shown, in order: those the filter lets through.
    shown: Vec<usize>,
    filter: FilterBox,
    drafts: Vec<Draft>,
    /// the key the next draft gets
    next_key: u64,
    /// the checks of edits made so far
    edit_checks: u64,
    /// What each row shows: the entries shown, each followed by the new ones inserted after
    /// it, then the other new ones.
    display: Vec<RowRef>,
    cursor: Cursor,
    /// Other end of a row selection made with Shift+Up/Down.
    anchor: Option<usize>,
    edit: Option<Edit>,
    confirm: Option<Confirm>,
    /// The saved entry shown on its own, with its history.
    focus: Option<Focus>,
    search: Search,
    status: Status,
    forms: Forms,
    settings: Settings,
    /// What the schema calls the values of entries' references, by the entries' ids and lines:
    /// as of the state now, so they're asked again when it changes.
    names: HashMap<Named, Vec<Option<String>>>,
    /// Entries shown without their names yet, by their lines, asked about all at once.
    unnamed: Vec<(Named, Entry)>,
    scroll_to: Option<usize>,
    view_offset: f32,
    view_height: f32,
    char_w: f32,
    row_h: f32,
    /// how the desktop renders text, which tests go without
    rendering: Option<fastframe_text::TextRendering>,
    /// whether the look, theme and appearance in the settings are given to egui yet
    styled: bool,
}

/// Removes the key presses for `wanted` from this frame's input, so that
/// focused widgets don't also act on them.
fn take_keys(ctx: &egui::Context, wanted: &[Key]) -> Vec<(Key, Modifiers)> {
    ctx.input_mut(|i| {
        let mut out = Vec::new();
        i.events.retain(|e| match e {
            Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } if wanted.contains(key) => {
                out.push((*key, *modifiers));
                false
            }
            _ => true,
        });
        out
    })
}

fn put_back(ctx: &egui::Context, key: Key, modifiers: Modifiers) {
    ctx.input_mut(|i| {
        i.events.push(Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        })
    });
}

fn editor_id() -> egui::Id {
    egui::Id::unique("entry-editor")
}

fn search_id() -> egui::Id {
    egui::Id::unique("search")
}

fn filter_id() -> egui::Id {
    egui::Id::unique("filter")
}

/// An entry whose references are named: its id (none for a new one) and its line.
type Named = (Option<EntryId>, String);

/// When an entry happened, as the gutter shows it: the minute, or only the day unless
/// `show_time`.
fn time_label(when: u64, until: Option<u64>, show_time: bool) -> String {
    let Some(time) = local(when) else {
        return String::new();
    };
    if !show_time {
        let day = time.format("%Y-%m-%d").to_string();
        // approximate only if it may have happened on a later day
        let later = until
            .and_then(|until| local(until.saturating_sub(1)))
            .is_some_and(|until| until.date_naive() != time.date_naive());
        return if later { format!("~{day}") } else { day };
    }
    let label = time.format("%Y-%m-%d %H:%M").to_string();
    match until {
        // sometime from `when`: say it as approximate
        Some(_) => format!("~{}", &label[..label.len() - 1]),
        None => label,
    }
}

const DAY: u64 = 24 * 60 * 60;

/// A version's publication or storage time, to the second.
fn local_secs(secs: u64) -> String {
    local(secs)
        .map(|at| at.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default()
}

fn local(secs: u64) -> Option<chrono::DateTime<chrono::Local>> {
    use chrono::TimeZone;
    chrono::Local.timestamp_opt(secs as i64, 0).single()
}

/// The start of the day `secs` is in, where entries go when the time of day isn't kept.
fn day_start(secs: u64) -> u64 {
    local(secs)
        .and_then(|at| at.date_naive().and_hms_opt(0, 0, 0))
        .and_then(|day| day.and_local_timezone(chrono::Local).earliest())
        .and_then(|day| u64::try_from(day.timestamp()).ok())
        .unwrap_or(secs)
}

/// When an entry happened, as it's edited: a day if it happened sometime that day, or the
/// minute, or the second.
fn time_text(time: Time) -> String {
    use chrono::Timelike;
    let Some(at) = local(time.when) else {
        return String::new();
    };
    let whole_day = at.num_seconds_from_midnight() == 0
        && time.until.and_then(local).is_some_and(|until| {
            until.num_seconds_from_midnight() == 0
                && until.date_naive() == at.date_naive().succ_opt().unwrap_or_default()
        });
    let format = if whole_day {
        "%Y-%m-%d"
    } else if at.second() == 0 {
        "%Y-%m-%d %H:%M"
    } else {
        "%Y-%m-%d %H:%M:%S"
    };
    at.format(format).to_string()
}

/// How a value that's a time shows, if it's one: as its local day, or to the minute (or the
/// second, if it has some).
fn shown_time(value: &rmpv::Value, shown: TimeShown) -> Option<String> {
    use chrono::Timelike;
    let at = local(value.as_u64()?)?;
    let format = match shown {
        TimeShown::Date => "%Y-%m-%d",
        TimeShown::DateTime if at.second() == 0 => "%Y-%m-%d %H:%M",
        TimeShown::DateTime => "%Y-%m-%d %H:%M:%S",
    };
    Some(at.format(format).to_string())
}

/// A time typed as a day (its start), a minute or a second, or as seconds since the unix epoch.
fn typed_time_value(text: &str) -> Result<rmpv::Value, String> {
    match text.trim().parse::<u64>() {
        Ok(secs) => Ok(secs.into()),
        Err(_) => parse_time(text).map(|t| t.when.into()),
    }
}

/// What typed text says about when an entry happened: at a minute or a second, or sometime on
/// a day.
fn parse_time(text: &str) -> Result<Time, String> {
    use chrono::{Local, NaiveDate, NaiveDateTime};
    let text = text.trim();
    let secs = |at: NaiveDateTime| {
        at.and_local_timezone(Local)
            .earliest()
            .and_then(|at| u64::try_from(at.timestamp()).ok())
    };
    let exact = ["%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M"]
        .iter()
        .find_map(|f| NaiveDateTime::parse_from_str(text, f).ok());
    let time = match exact {
        Some(at) => secs(at).map(|when| Time { when, until: None }),
        None => NaiveDate::parse_from_str(text, "%Y-%m-%d")
            .ok()
            .and_then(|day| {
                let when = secs(day.and_hms_opt(0, 0, 0)?)?;
                // the next midnight, which is a day later but on days the clocks change
                let until = secs(day.succ_opt()?.and_hms_opt(0, 0, 0)?).unwrap_or(when + DAY);
                Some(Time {
                    when,
                    until: Some(until),
                })
            }),
    };
    time.ok_or_else(|| "a time is like 2026-12-11 14:03, or a day like 2026-12-11".into())
}

impl App {
    pub fn new(node: Option<Node>, book: Option<Book>, settings: Settings) -> Self {
        let mut app = Self {
            node,
            book,
            rows: Vec::new(),
            shown: Vec::new(),
            filter: FilterBox::default(),
            drafts: Vec::new(),
            next_key: 0,
            edit_checks: 0,
            display: Vec::new(),
            cursor: Cursor {
                row: 0,
                slot: Slot::Kind,
            },
            anchor: None,
            edit: None,
            confirm: None,
            focus: None,
            search: Search::default(),
            status: Status {
                text: "Enter edits a value or the time · Ctrl+Enter adds an entry · Ctrl+F \
                       searches · Ctrl+L filters"
                    .into(),
                error: false,
            },
            forms: Forms::default(),
            settings,
            names: HashMap::new(),
            unnamed: Vec::new(),
            scroll_to: None,
            view_offset: 0.0,
            view_height: 0.0,
            char_w: 8.0,
            row_h: 18.0,
            rendering: None,
            styled: false,
        };
        app.reload();
        app.unselect();
        app.scroll_to = app.row_count().checked_sub(1);
        app
    }

    /// Renders text as the desktop does, as `rendering` says.
    pub fn with_rendering(mut self, rendering: fastframe_text::TextRendering) -> Self {
        self.rendering = Some(rendering);
        self
    }

    /// Gives egui the look, theme and appearance in the settings.
    fn apply_style(&mut self, ctx: &egui::Context) {
        self.settings.apply(ctx);
        // after the look's visuals, which it adjusts
        if let Some(rendering) = &self.rendering {
            ctx.all_styles_mut(|style| rendering.apply_to_visuals(&mut style.visuals));
        }
        self.styled = true;
    }

    /// Reads the entries again, keeping the cursor on the same one.
    fn reload(&mut self) {
        let at = self.cursor_place();
        let Some(book) = &mut self.book else { return };
        book.refresh();
        match book.rows() {
            Ok(rows) => self.rows = rows,
            Err(err) => self.set_status(format!("couldn't read the entries: {err:#}"), true),
        }
        // the changes to an entry deleted elsewhere have nothing to change
        let (rows, before) = (&self.rows, self.drafts.len());
        self.drafts
            .retain(|d| d.of.is_none_or(|id| rows.iter().any(|r| r.id == id)));
        if self.drafts.len() < before {
            self.set_status(
                "an entry being changed was deleted elsewhere, and its changes with it",
                true,
            );
        }
        self.rows_changed(at);
    }

    /// Puts a change made here in the rows, without reading them all again unless it ran other
    /// entries again too.
    fn take_change(&mut self, change: &Change, applied: Applied) {
        if !applied.alone {
            return self.reload();
        }
        let at = self.cursor_place();
        let gone = match change {
            Change::Edit(id, _) | Change::Retime(id, _) | Change::Delete(id) => Some(*id),
            Change::Add(..) | Change::Insert(..) => None,
        };
        self.rows.retain(|r| Some(r.id) != gone);
        if let Some(row) = applied.row {
            let i = self.rows.partition_point(|r| r.id < row.id);
            self.rows.insert(i, row);
        }
        self.rows_changed(at);
    }

    fn rows_changed(&mut self, at: Option<Place>) {
        self.names.clear();
        self.show_matching(at);
        self.refresh_focus();
    }

    /// Shows the entries the filter lets through, keeping the cursor where it was.
    fn show_matching(&mut self, at: Option<Place>) {
        let unselected = at.is_none();
        let (filter, kept) = (&self.filter.parsed, self.filter.kept);
        self.shown = (self.rows.iter().enumerate())
            .filter(|(_, r)| Some(r.id) == kept || filter.matches(&r.entry))
            .map(|(i, _)| i)
            .collect();
        self.arrange();
        self.search.dirty = true;
        match at {
            Some(Place::Draft(key)) => {
                if let Some(row) = self.draft_row(key) {
                    self.cursor.row = row;
                }
            }
            Some(Place::Entry(id)) => match self.display_row(id) {
                Some(row) => self.cursor.row = row,
                None => {
                    let deleted = !self.rows.iter().any(|r| r.id == id);
                    if self.edit.take().is_some() && deleted {
                        self.set_status("the entry was deleted elsewhere", true);
                    }
                }
            },
            None => {}
        }
        self.cursor.row = if unselected {
            self.row_count()
        } else {
            self.cursor.row.min(self.row_count().saturating_sub(1))
        };
    }

    /// Whether a row is selected: with none, the cursor is past the last one.
    fn has_cursor(&self) -> bool {
        self.cursor.row < self.row_count()
    }

    /// Selects no row, so that a new entry goes at the end and happens as it's added.
    fn unselect(&mut self) {
        self.keep_edit();
        self.anchor = None;
        self.cursor = Cursor {
            row: self.row_count(),
            slot: Slot::Kind,
        };
    }

    fn set_filter(&mut self) {
        let at = self.cursor_place().or(self.filter.hidden);
        self.filter.parsed = Filter::parse(&self.filter.query);
        self.filter.kept = None;
        self.anchor = None;
        self.show_matching(at);
        self.filter.hidden = at.filter(|_| self.cursor_place() != at);
        // an edit is of the row under the cursor, which is another one now
        if self.cursor_place() != at {
            self.edit = None;
        }
        self.scroll_to = Some(self.cursor.row);
    }

    fn cursor_place(&self) -> Option<Place> {
        match self.row_ref(self.cursor.row) {
            RowRef::Entry(i) => self.rows.get(i).map(|r| Place::Entry(r.id)),
            RowRef::Draft(key) => Some(Place::Draft(key)),
        }
    }

    // ---- rows ----

    fn row_count(&self) -> usize {
        self.display.len()
    }

    fn row_ref(&self, row: usize) -> RowRef {
        (self.display.get(row).copied()).unwrap_or(RowRef::Entry(self.rows.len()))
    }

    /// Lays out the rows again, after the entries shown or the new ones changed.
    fn arrange(&mut self) {
        let new = || self.drafts.iter().filter(|d| d.of.is_none());
        let mut display = Vec::with_capacity(self.shown.len() + self.drafts.len());
        for &i in &self.shown {
            display.push(RowRef::Entry(i));
            let id = Some(self.rows[i].id);
            display.extend(
                new()
                    .filter(|d| d.after == id)
                    .map(|d| RowRef::Draft(d.key)),
            );
        }
        // at the end: those inserted after an entry that isn't shown, too
        for d in new() {
            if !display.contains(&RowRef::Draft(d.key)) {
                display.push(RowRef::Draft(d.key));
            }
        }
        self.display = display;
    }

    fn draft(&self, key: u64) -> Option<&Draft> {
        self.drafts.iter().find(|d| d.key == key)
    }

    fn draft_mut(&mut self, key: u64) -> Option<&mut Draft> {
        self.drafts.iter_mut().find(|d| d.key == key)
    }

    /// The draft a row shows: the new entry it is, or the changes to its entry.
    fn row_draft(&self, row: usize) -> Option<u64> {
        match self.row_ref(row) {
            RowRef::Draft(key) => Some(key),
            RowRef::Entry(i) => {
                let id = self.rows.get(i)?.id;
                self.drafts.iter().find(|d| d.of == Some(id)).map(|d| d.key)
            }
        }
    }

    /// Where a draft shows.
    fn draft_row(&self, key: u64) -> Option<usize> {
        match self.draft(key)?.of {
            Some(id) => self.display_row(id),
            None => self.display.iter().position(|r| *r == RowRef::Draft(key)),
        }
    }

    /// Where an entry shows, if it does.
    fn display_row(&self, id: EntryId) -> Option<usize> {
        (self.display.iter()).position(|r| matches!(r, RowRef::Entry(i) if self.rows[*i].id == id))
    }

    /// When a row's entry happened, which a new one may not say yet.
    fn row_time(&self, row: usize) -> Option<Time> {
        match self.row_ref(row) {
            RowRef::Draft(key) => {
                let d = self.draft(key)?;
                d.time.or_else(|| self.entry_time(d.after?))
            }
            RowRef::Entry(i) => self.rows.get(i).map(|r| Time {
                when: r.when,
                until: r.until,
            }),
        }
    }

    fn entry_time(&self, id: EntryId) -> Option<Time> {
        let r = self.rows.iter().find(|r| r.id == id)?;
        Some(Time {
            when: r.when,
            until: r.until,
        })
    }

    /// Saving a draft: the changes to its entry, or adding it at its time, or right after the
    /// entry it's inserted after.
    fn draft_change(&self, key: u64) -> Option<Change> {
        let d = self.draft(key)?;
        Some(match (d.of, d.time, d.after) {
            (Some(id), ..) => Change::Edit(id, d.entry.clone()),
            (None, None, Some(after)) => {
                let until = self.entry_time(after).and_then(|t| t.until);
                Change::Insert(d.entry.clone(), after, until)
            }
            (None, time, _) => Change::Add(d.entry.clone(), self.kept_time(time)),
        })
    }

    /// When a new entry happens, given when it was said to: without times of day, at the start
    /// of its day (today's if it wasn't said), so that entries of a day go in the order
    /// they're added.
    fn kept_time(&self, time: Option<Time>) -> Option<Time> {
        if self.settings.show_time {
            return time;
        }
        let when = time.map_or_else(almanac::now_secs, |t| t.when);
        Some(Time {
            when: day_start(when),
            until: None,
        })
    }

    /// What a row's entry says, with its changes if it has any.
    fn row_entry(&self, row: usize) -> Option<&Entry> {
        match self.row_ref(row) {
            RowRef::Draft(key) => self.draft(key).map(|d| &d.entry),
            RowRef::Entry(i) => {
                let r = self.rows.get(i)?;
                let changed = self.drafts.iter().find(|d| d.of == Some(r.id));
                Some(changed.map_or(&r.entry, |d| &d.entry))
            }
        }
    }

    fn set_status(&mut self, text: impl Into<String>, error: bool) {
        self.status = Status {
            text: text.into(),
            error,
        };
    }

    fn move_to(&mut self, row: usize, slot: Slot) {
        let n = self.row_count();
        let row = row.min(n.saturating_sub(1));
        let slot = match (slot, self.row_entry(row)) {
            (Slot::Field(i), Some(e)) if i >= e.fields.len() => {
                if e.fields.is_empty() {
                    Slot::End
                } else {
                    Slot::Field(e.fields.len() - 1)
                }
            }
            (s, _) => s,
        };
        self.cursor = Cursor { row, slot };
        self.scroll_to = Some(row);
    }

    fn slots(&self, row: usize) -> Vec<Slot> {
        let n = self.row_entry(row).map_or(0, |e| e.fields.len());
        let mut s = vec![Slot::Time, Slot::Kind];
        s.extend((0..n).map(Slot::Field));
        s.push(Slot::End);
        s
    }

    fn step_slot(&mut self, delta: isize) {
        let slots = self.slots(self.cursor.row);
        let i = slots
            .iter()
            .position(|s| *s == self.cursor.slot)
            .unwrap_or(0);
        let j = (i as isize + delta).clamp(0, slots.len() as isize - 1) as usize;
        self.move_to(self.cursor.row, slots[j]);
    }

    fn selected_rows(&self) -> std::ops::RangeInclusive<usize> {
        let a = self.anchor.unwrap_or(self.cursor.row);
        a.min(self.cursor.row)..=a.max(self.cursor.row)
    }

    fn lint_draft(&mut self, key: u64) {
        if let (Some(book), Some(change)) = (&self.book, self.draft_change(key)) {
            book.check_later(CheckFor::Draft(key), change);
        }
    }

    /// Takes what the checks made in the background found.
    fn take_checks(&mut self, ctx: &egui::Context) {
        let Some(book) = &self.book else { return };
        if book.checking() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        for (of, result) in book.checked() {
            let (errors, warnings) = match result {
                Ok(impact) => (
                    Vec::new(),
                    describe(&self.rows, &impact, self.settings.show_time),
                ),
                Err(why) => (vec![why], Vec::new()),
            };
            match of {
                CheckFor::Edit(n) => {
                    if let Some(edit) = self.edit.as_mut().filter(|e| e.checking == Some(n)) {
                        edit.checking = None;
                        edit.errors = errors;
                        edit.warnings = warnings;
                    }
                }
                CheckFor::Draft(key) => {
                    let Some(d) = self.draft_mut(key) else {
                        continue;
                    };
                    d.errors = errors.into_iter().chain(warnings).collect();
                    if self.row_draft(self.cursor.row) == Some(key) && self.edit.is_none() {
                        self.say_draft(self.cursor.row);
                    }
                }
            }
        }
    }

    // ---- changes, all checked by the ledger's state module ----

    /// Makes a change if it breaks nothing, or asks first if it does; `from` is the draft it
    /// saves, if it does. Returns whether it was made or is waiting for the user.
    fn propose(&mut self, change: Change, from: Option<u64>) -> bool {
        let Some(book) = &self.book else { return false };
        match book.check(&change) {
            Err(why) => {
                self.set_status(format!("rejected: {why}"), true);
                false
            }
            Ok(impact) if impact.is_empty() => {
                self.apply(change, from);
                true
            }
            Ok(impact) => {
                let consequences = describe(&self.rows, &impact, self.settings.show_time);
                self.confirm = Some(Confirm {
                    change,
                    from,
                    consequences,
                });
                true
            }
        }
    }

    fn apply(&mut self, change: Change, from: Option<u64>) {
        let Some(book) = &self.book else { return };
        match book.apply(&change) {
            Ok(applied) => {
                let id = applied.id;
                if let Some(node) = &self.node {
                    node.changed_here(book.ledger.id);
                }
                self.edit = None;
                self.filter.kept = Some(id);
                let (row, slot) = (self.cursor.row, self.cursor.slot);
                let what = match &change {
                    Change::Add(..) | Change::Insert(..) => "added the entry".into(),
                    Change::Edit(..) => "saved".into(),
                    Change::Retime(old, t) => {
                        // its changes, and what's inserted after it, go with it
                        for d in &mut self.drafts {
                            if d.of == Some(*old) {
                                d.of = Some(id);
                            }
                            if d.after == Some(*old) {
                                d.after = Some(id);
                            }
                        }
                        format!("moved the entry to {}", time_text(*t))
                    }
                    Change::Delete(_) => "deleted the entry".into(),
                };
                // what's saved now, and the changes to what's gone
                self.drafts.retain(|d| {
                    Some(d.key) != from
                        && !matches!(&change, Change::Delete(gone) if d.of == Some(*gone))
                });
                self.take_change(&change, applied);
                let row = self.display_row(id).unwrap_or(row);
                self.move_to(row, slot);
                self.anchor = None;
                self.set_status(what, false);
            }
            Err(why) => self.set_status(format!("rejected: {why}"), true),
        }
    }

    /// Changes what a row's entry says, without saving it yet: a change to an entry that
    /// undoes its others leaves it as it's saved.
    fn set_row_entry(&mut self, row: usize, entry: Entry) {
        let key = match (self.row_ref(row), self.row_draft(row)) {
            (_, Some(key)) => {
                let saved = match self.row_ref(row) {
                    RowRef::Entry(i) => self.rows.get(i).map(|r| &r.entry),
                    RowRef::Draft(_) => None,
                };
                if saved == Some(&entry) {
                    self.drafts.retain(|d| d.key != key);
                    self.set_status("no changes left to save", false);
                    return;
                }
                if let Some(d) = self.draft_mut(key) {
                    d.entry = entry;
                }
                key
            }
            (RowRef::Entry(i), None) => {
                let Some(r) = self.rows.get(i) else { return };
                if r.entry == entry {
                    return;
                }
                self.push_draft(Some(r.id), None, entry)
            }
            (RowRef::Draft(_), None) => return,
        };
        self.lint_draft(key);
    }

    fn push_draft(&mut self, of: Option<EntryId>, after: Option<EntryId>, entry: Entry) -> u64 {
        let key = self.next_key;
        self.next_key += 1;
        self.drafts.push(Draft {
            key,
            of,
            entry,
            time: None,
            after,
            errors: Vec::new(),
        });
        if of.is_none() {
            self.arrange();
        }
        key
    }

    fn remove_field(&mut self, row: usize, field: usize) {
        let Some(mut entry) = self.row_entry(row).cloned() else {
            return;
        };
        entry.fields.remove(field);
        self.set_row_entry(row, entry);
        self.move_to(row, Slot::Field(field));
    }

    fn delete_row(&mut self, row: usize) {
        match self.row_ref(row) {
            RowRef::Draft(key) => self.discard(key),
            RowRef::Entry(i) => {
                if let Some(r) = self.rows.get(i) {
                    self.propose(Change::Delete(r.id), None);
                }
            }
        }
    }

    // ---- focus ----

    fn saved_id(&self, row: usize) -> Option<EntryId> {
        match self.row_ref(row) {
            RowRef::Entry(i) => self.rows.get(i).map(|r| r.id),
            RowRef::Draft(_) => None,
        }
    }

    fn focus_row(&mut self, row: usize) {
        let Some(id) = self.saved_id(row) else {
            return;
        };
        self.keep_edit();
        self.focus = Some(Focus {
            id,
            versions: Vec::new(),
            error: None,
        });
        self.refresh_focus();
    }

    fn toggle_focus_row(&mut self, row: usize) {
        let Some(id) = self.saved_id(row) else {
            return;
        };
        if self.focus.as_ref().is_some_and(|f| f.id == id) {
            self.focus = None;
        } else {
            self.focus_row(row);
        }
    }

    /// Reads the focused entry's history again, after the entries changed.
    fn refresh_focus(&mut self) {
        let Some(id) = self.focus.as_ref().map(|f| f.id) else {
            return;
        };
        let Some(book) = &self.book else {
            self.focus = None;
            return;
        };
        let history = book.history(id);
        let Some(focus) = &mut self.focus else {
            return;
        };
        match history {
            Ok(versions) => {
                focus.versions = versions;
                focus.error = None;
            }
            Err(err) => {
                focus.versions.clear();
                focus.error = Some(format!("couldn't read its history: {err:#}"));
            }
        }
    }

    /// Drops a new entry, or the changes to an entry, without saving them.
    fn discard(&mut self, key: u64) {
        let row = self.draft_row(key);
        let Some(k) = self.drafts.iter().position(|d| d.key == key) else {
            return;
        };
        let d = self.drafts.remove(k);
        if row == Some(self.cursor.row) {
            self.edit = None;
        }
        self.arrange();
        if let Some(id) = d.of {
            self.set_status("discarded the changes", false);
            if let Some(row) = self.display_row(id) {
                self.move_to(row, self.cursor.slot);
            }
            return;
        }
        self.set_status("discarded the new entry", false);
        match d.after.and_then(|id| self.display_row(id)) {
            Some(row) => self.move_to(row, Slot::Kind),
            // it was at the end, with nothing selected
            None => self.unselect(),
        }
    }

    /// Starts a new entry, which happens as it's added.
    fn new_draft(&mut self) {
        self.start_draft(None);
    }

    /// Starts a new entry right after the one at `row`, in the same second unless it's given
    /// a time, or at the end if there's no entry there.
    fn insert_draft(&mut self, row: usize) {
        let prev = match self.row_ref(row) {
            RowRef::Entry(i) => self.rows.get(i).map(|r| r.id),
            RowRef::Draft(_) => None,
        };
        self.start_draft(prev);
    }

    fn start_draft(&mut self, after: Option<EntryId>) {
        if self.book.is_none() {
            return;
        }
        let entry = Entry {
            kind: String::new(),
            fields: Vec::new(),
        };
        self.keep_edit();
        let key = self.push_draft(None, after, entry);
        self.anchor = None;
        let row = self.draft_row(key).unwrap_or(0);
        self.move_to(row, Slot::Kind);
        self.start_edit(Target::Kind, Some(String::new()));
    }

    fn commit_draft(&mut self, key: u64) {
        let Some(change) = self.draft_change(key) else {
            return;
        };
        self.propose(change, Some(key));
    }

    /// Pasted lines become entries, each checked as it's added.
    fn paste(&mut self, text: &str) {
        let Some(book) = &self.book else { return };
        let (mut added, mut rejected) = (0, Vec::new());
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let change = match model::parse_line(line) {
                Ok(e) => Change::Add(e, None),
                Err(e) => {
                    rejected.push(e);
                    continue;
                }
            };
            match book.check(&change) {
                Ok(impact) if impact.is_empty() => match book.apply(&change) {
                    Ok(_) => added += 1,
                    Err(why) => rejected.push(why),
                },
                Ok(_) => rejected.push("it would break other entries".into()),
                Err(why) => rejected.push(why),
            }
        }
        if added > 0 {
            if let Some(node) = &self.node {
                node.changed_here(book.ledger.id);
            }
            self.reload();
            let last = self.shown.last().map(|&i| self.rows[i].id);
            let row = last.and_then(|id| self.display_row(id)).unwrap_or(0);
            self.move_to(row, Slot::Kind);
        }
        match rejected.first() {
            None => self.set_status(format!("pasted {added} entries"), false),
            Some(first) => self.set_status(
                format!("pasted {added}, left out {}: {first}", rejected.len()),
                true,
            ),
        }
    }

    // ---- editing ----

    fn start_edit(&mut self, target: Target, initial: Option<String>) {
        let Some(entry) = self.row_entry(self.cursor.row) else {
            return;
        };
        let now = Time {
            when: almanac::now_secs(),
            until: None,
        };
        let time = self.row_time(self.cursor.row).unwrap_or(now);
        let original = match &target {
            Target::Time => time_text(time),
            Target::Kind => entry.kind.clone(),
            Target::Key => String::new(),
            Target::Value { field, .. } => field
                .and_then(|i| entry.fields.get(i))
                .filter(|f| !f.value.is_nil())
                .map_or_else(String::new, |f| {
                    let time = self.key_time(&entry.kind, &f.key);
                    time.and_then(|t| shown_time(&f.value, t))
                        .unwrap_or_else(|| edit_text(&f.value))
                }),
        };
        self.edit = Some(Edit {
            target,
            text: initial.unwrap_or_else(|| original.clone()),
            original,
            computed_for: None,
            forms: None,
            suggestions: Vec::new(),
            selected: None,
            constrained: false,
            errors: Vec::new(),
            warnings: Vec::new(),
            check_at: None,
            checking: None,
            focus_pending: true,
        });
        self.scroll_to = Some(self.cursor.row);
        self.refresh_edit();
    }

    fn start_edit_at_cursor(&mut self, initial: Option<String>) {
        let draft = matches!(self.row_ref(self.cursor.row), RowRef::Draft(_));
        let Some(entry) = self.row_entry(self.cursor.row) else {
            return;
        };
        let target = match self.cursor.slot {
            Slot::Time => Target::Time,
            Slot::Kind if draft => Target::Kind,
            Slot::Kind => {
                self.set_status("the kind of an entry can't be changed", true);
                return;
            }
            Slot::Field(i) => Target::Value {
                field: Some(i),
                key: entry.fields[i].key.clone(),
            },
            Slot::End => Target::Key,
        };
        self.start_edit(target, initial);
    }

    /// Leaves the edit, keeping what it says among the row's changes to save, as when the
    /// cursor goes elsewhere: only Esc drops it.
    fn keep_edit(&mut self) {
        let Some(edit) = &self.edit else { return };
        let row = self.cursor.row;
        match (&edit.target, self.row_ref(row)) {
            (Target::Value { field: None, .. }, _) if edit.text.trim().is_empty() => {}
            (Target::Value { .. }, _) | (Target::Kind, RowRef::Draft(_)) => {
                if let Some(entry) = self.edited_entry() {
                    self.edit = None;
                    self.set_row_entry(row, entry);
                }
            }
            // moving an entry is done right away, so it's only kept for new ones
            (Target::Time, RowRef::Draft(key)) => {
                if let Ok(Some(time)) = self.typed_time(&edit.text) {
                    if let Some(d) = self.draft_mut(key) {
                        d.time = Some(time);
                    }
                    self.lint_draft(key);
                }
            }
            _ => {}
        }
        self.edit = None;
    }

    /// How the values of `key` of entries of `kind` are shown and typed, if they're times.
    fn key_time(&self, kind: &str, key: &str) -> Option<TimeShown> {
        self.book.as_ref()?.schema.key(kind, key)?.time
    }

    /// What text typed for `key` of an entry of `kind` means: a time, if its values are, or
    /// else JSON or a string.
    fn typed_value(&self, kind: &str, key: &str, text: &str) -> Result<rmpv::Value, String> {
        match self.key_time(kind, key) {
            Some(_) => typed_time_value(text).map_err(|_| {
                format!("{key} is a time: type it like 2026-12-31 or 2026-12-31 14:30")
            }),
            None => Ok(parse_input(text)),
        }
    }

    /// The entry as it would be with the edit's text.
    fn edited_entry(&self) -> Option<Entry> {
        let edit = self.edit.as_ref()?;
        let mut entry = self.row_entry(self.cursor.row)?.clone();
        let value = match &edit.target {
            Target::Value { key, .. } => self
                .typed_value(&entry.kind, key, &edit.text)
                .unwrap_or_else(|_| parse_input(&edit.text)),
            _ => parse_input(&edit.text),
        };
        match &edit.target {
            Target::Kind => entry.kind = edit.text.clone(),
            Target::Time | Target::Key => {}
            Target::Value { field: Some(i), .. } => entry.fields[*i].value = value,
            Target::Value { field: None, key } => entry.fields.push(Field {
                key: key.clone(),
                value,
            }),
        }
        Some(entry)
    }

    /// Recomputes suggestions when the text changed, and checks the change once typing
    /// pauses.
    fn refresh_edit(&mut self) {
        let Some(edit) = &self.edit else { return };
        if edit.computed_for.as_ref() != Some(&edit.text) {
            self.suggest();
        }
        let edit = self.edit.as_ref().unwrap();
        if edit.check_at.is_some_and(|at| Instant::now() >= at) {
            self.check_edit();
        }
    }

    fn suggest(&mut self) {
        let edit = self.edit.as_ref().unwrap();
        let text = edit.text.clone();
        let target = edit.target.clone();
        let entry = self.row_entry(self.cursor.row).cloned().unwrap();
        let needle = text.to_lowercase();
        let matches = |s: &Suggestion| {
            s.text.to_lowercase().contains(&needle)
                || s.label
                    .as_ref()
                    .is_some_and(|l| l.to_lowercase().contains(&needle))
        };

        let mut suggestions: Vec<Suggestion> = Vec::new();
        let push = |suggestions: &mut Vec<Suggestion>, s: Suggestion| {
            if matches(&s) && !suggestions.iter().any(|o| o.text == s.text) {
                suggestions.push(s);
            }
        };
        let plain = |text: &str, hint| Suggestion {
            text: text.to_string(),
            label: None,
            hint,
        };
        let (mut constrained, mut asked) = (false, None);
        let schema = self
            .book
            .as_ref()
            .map(|b| b.schema.clone())
            .unwrap_or_default();

        match &target {
            Target::Time => {}
            Target::Kind => {
                constrained = !schema.kinds.is_empty();
                for k in &schema.kinds {
                    push(&mut suggestions, plain(&k.name, "kind"));
                }
                if !constrained {
                    for r in &self.rows {
                        push(&mut suggestions, plain(&r.entry.kind, "used"));
                    }
                }
            }
            Target::Key => {
                let spec = schema.kind(&entry.kind);
                constrained = spec.is_some_and(|s| !s.open);
                let present = |k: &str| entry.fields.iter().any(|f| f.key == k);
                // what's missing first, then what may repeat
                for k in spec.iter().flat_map(|s| &s.keys) {
                    if !present(&k.name) {
                        let hint = if k.required { "required" } else { "optional" };
                        push(&mut suggestions, plain(&k.name, hint));
                    }
                }
                for k in spec.iter().flat_map(|s| &s.keys) {
                    push(&mut suggestions, plain(&k.name, "again"));
                }
                if !constrained {
                    for r in self.rows.iter().filter(|r| r.entry.kind == entry.kind) {
                        for f in &r.entry.fields {
                            push(&mut suggestions, plain(&f.key, "used"));
                        }
                    }
                }
            }
            Target::Value { key, .. } => {
                match schema.key(&entry.kind, key).and_then(|k| k.choices.clone()) {
                    Some(choices) => {
                        constrained = true;
                        for c in &choices {
                            push(&mut suggestions, plain(&edit_text(c), "allowed"));
                        }
                    }
                    None => {
                        let forms = match (&edit.forms, &mut self.book) {
                            (Some(forms), _) => forms.clone(),
                            (None, Some(book)) => (book.suggest(&entry, key).into_iter())
                                .map(|s| Suggestion {
                                    text: edit_text(&s.value),
                                    label: s.label,
                                    hint: "forms",
                                })
                                .collect(),
                            (None, None) => Vec::new(),
                        };
                        for s in &forms {
                            push(&mut suggestions, s.clone());
                        }
                        asked = Some(forms);
                        for r in self.rows.iter().filter(|r| r.entry.kind == entry.kind) {
                            for f in r.entry.fields.iter().filter(|f| f.key == *key) {
                                push(&mut suggestions, plain(&edit_text(&f.value), "used"));
                            }
                            if suggestions.len() >= 200 {
                                break;
                            }
                        }
                    }
                }
            }
        }

        // what it said first, then the state module's in its order, then exact and prefix matches
        let original = &edit.original;
        let missing = !suggestions.iter().any(|s| s.text == *original);
        if matches!(target, Target::Value { .. }) && !original.is_empty() && !constrained && missing
        {
            push(&mut suggestions, plain(original, "current"));
        }
        suggestions.sort_by_key(|s| {
            let l = s.text.to_lowercase();
            (
                s.text != *original,
                s.hint != "forms",
                l != needle,
                !l.starts_with(&needle),
            )
        });

        let checks = matches!(target, Target::Value { .. } | Target::Time) && self.book.is_some();
        let edit = self.edit.as_mut().unwrap();
        edit.selected = (constrained && !suggestions.is_empty()).then_some(0);
        edit.suggestions = suggestions;
        edit.constrained = constrained;
        edit.computed_for = Some(text.clone());
        if asked.is_some() {
            edit.forms = asked;
        }
        edit.errors.clear();
        if let Target::Key = target
            && !text.is_empty()
            && !valid_key(&text)
        {
            edit.errors
                .push("keys can't have spaces, '=', '\"' or '/'".into());
        }
        if let Target::Time = target
            && let Err(why) = parse_time(&text)
        {
            edit.errors.push(why);
        }
        if checks {
            edit.check_at = Some(Instant::now() + CHECK_DELAY);
            edit.checking = None;
        }
    }

    /// The time typed, or none if it's the one the row has: it may be one the text can't say.
    fn typed_time(&self, text: &str) -> Result<Option<Time>, String> {
        let current = self.row_time(self.cursor.row);
        if current.is_some_and(|t| time_text(t) == text.trim()) {
            return Ok(None);
        }
        let time = parse_time(text)?;
        Ok(self.kept_time(Some(time)).filter(|t| Some(*t) != current))
    }

    /// Checks the change being typed, as committing it would.
    fn check_edit(&mut self) {
        let Some(edit) = &self.edit else { return };
        let change = match (self.row_ref(self.cursor.row), &edit.target) {
            (RowRef::Entry(i), Target::Time) => match self.typed_time(&edit.text) {
                Ok(Some(time)) => Change::Retime(self.rows[i].id, time),
                // nothing to check, or the error says why already
                _ => {
                    self.edit.as_mut().unwrap().check_at = None;
                    return;
                }
            },
            (RowRef::Entry(i), _) => {
                let Some(after) = self.edited_entry() else {
                    return;
                };
                Change::Edit(self.rows[i].id, after)
            }
            // new ones are checked as a whole, once they're done
            (RowRef::Draft(_), _) => {
                self.edit.as_mut().unwrap().check_at = None;
                return;
            }
        };
        self.edit_checks += 1;
        let n = self.edit_checks;
        self.book
            .as_ref()
            .unwrap()
            .check_later(CheckFor::Edit(n), change);
        let edit = self.edit.as_mut().unwrap();
        edit.check_at = None;
        edit.checking = Some(n);
    }

    fn commit_edit(&mut self) {
        let Some(edit) = &self.edit else { return };
        let text = match edit.selected {
            Some(i) => edit.suggestions[i].text.clone(),
            None => edit.text.clone(),
        };
        if edit.constrained && !edit.suggestions.iter().any(|s| s.text == text) {
            self.set_status(format!("'{text}' isn't one of the allowed values"), true);
            return;
        }
        let target = edit.target.clone();
        let row = self.cursor.row;
        match target {
            Target::Time => {
                let time = match self.typed_time(&text) {
                    Ok(time) => time,
                    Err(why) => {
                        self.set_status(why, true);
                        return;
                    }
                };
                match (self.row_ref(row), time) {
                    (_, None) => self.edit = None,
                    (RowRef::Draft(key), Some(time)) => {
                        if let Some(d) = self.draft_mut(key) {
                            d.time = Some(time);
                        }
                        self.edit = None;
                        self.lint_draft(key);
                        self.set_status(format!("it happened {}", time_text(time)), false);
                    }
                    // moving an entry makes another entry of it: that's done right away
                    (RowRef::Entry(i), Some(time)) => {
                        self.propose(Change::Retime(self.rows[i].id, time), None);
                    }
                }
            }
            Target::Kind => {
                let RowRef::Draft(key) = self.row_ref(row) else {
                    return;
                };
                let schema = self.book.as_ref().map(|b| b.schema.clone());
                let Some(d) = self.draft_mut(key) else { return };
                d.entry.kind = text;
                if d.entry.fields.is_empty() {
                    let required = schema
                        .as_ref()
                        .and_then(|s| s.kind(&d.entry.kind))
                        .map(|k| k.keys.iter().filter(|k| k.required));
                    d.entry.fields = required
                        .into_iter()
                        .flatten()
                        .map(|k| Field {
                            key: k.name.clone(),
                            value: rmpv::Value::Nil,
                        })
                        .collect();
                }
                self.edit = None;
                self.lint_draft(key);
                self.advance_in_draft(row, None);
            }
            Target::Key => {
                if !valid_key(&text) {
                    self.set_status("keys can't be empty or have spaces, '=', '\"' or '/'", true);
                    return;
                }
                self.start_edit(
                    Target::Value {
                        field: None,
                        key: text,
                    },
                    Some(String::new()),
                );
            }
            Target::Value { field, key } => {
                let Some(mut after) = self.row_entry(row).cloned() else {
                    return;
                };
                let value = match self.typed_value(&after.kind, &key, &text) {
                    Ok(value) => value,
                    Err(why) => {
                        self.set_status(why, true);
                        return;
                    }
                };
                let idx = match field {
                    Some(f) => {
                        after.fields[f].value = value;
                        f
                    }
                    None => {
                        after.fields.push(Field { key, value });
                        after.fields.len() - 1
                    }
                };
                self.edit = None;
                self.set_row_entry(row, after);
                match self.row_ref(row) {
                    RowRef::Draft(_) => self.advance_in_draft(row, Some(idx)),
                    RowRef::Entry(_) => {
                        self.move_to(row, Slot::Field(idx));
                        self.say_draft(row);
                    }
                }
            }
        }
    }

    /// What's to be done with a row's changes, or what's wrong with them.
    fn say_draft(&mut self, row: usize) {
        let Some(d) = self.row_draft(row).and_then(|key| self.draft(key)) else {
            return;
        };
        let errors = d.errors.join("; ");
        if errors.is_empty() {
            self.set_status(
                "Ctrl+Enter saves the entry · Esc discards its changes",
                false,
            );
        } else {
            self.set_status(errors, true);
        }
    }

    /// In a new entry, jumps to the next field without a value, so it reads like a form.
    fn advance_in_draft(&mut self, row: usize, after: Option<usize>) {
        let Some(d) = self.row_draft(row).and_then(|key| self.draft(key)) else {
            return;
        };
        let start = after.map_or(0, |i| i + 1);
        let next = d.entry.fields[start..]
            .iter()
            .position(|f| f.value.is_nil())
            .map(|i| i + start);
        match next {
            Some(i) => {
                self.move_to(row, Slot::Field(i));
                self.start_edit_at_cursor(None);
            }
            None => {
                let errors = d.errors.join("; ");
                self.move_to(row, after.map_or(Slot::End, Slot::Field));
                if errors.is_empty() {
                    self.set_status("Ctrl+Enter adds the entry · Esc discards it", false);
                } else {
                    self.set_status(errors, true);
                }
            }
        }
    }

    // ---- search ----

    fn refresh_search(&mut self) {
        if !self.search.dirty {
            return;
        }
        self.search.dirty = false;
        let q = self.search.query.to_ascii_lowercase();
        self.search.matches = if q.is_empty() {
            Vec::new()
        } else {
            (0..self.row_count())
                .filter(|&r| {
                    self.row_entry(r)
                        .is_some_and(|e| model::layout(e).text.to_ascii_lowercase().contains(&q))
                })
                .collect()
        };
        self.search.current = None;
    }

    fn jump_match(&mut self, forward: bool) {
        self.refresh_search();
        let m = &self.search.matches;
        if m.is_empty() {
            if !self.search.query.is_empty() {
                self.set_status(format!("no matches for '{}'", self.search.query), true);
            }
            return;
        }
        let row = self.cursor.row;
        let i = match (self.search.current, forward) {
            (Some(i), true) => (i + 1) % m.len(),
            (Some(i), false) => (i + m.len() - 1) % m.len(),
            (None, true) => m.iter().position(|&r| r >= row).unwrap_or(0),
            (None, false) => m.iter().rposition(|&r| r <= row).unwrap_or(m.len() - 1),
        };
        let (target, total) = (m[i], m.len());
        self.search.current = Some(i);
        self.anchor = None;
        self.move_to(target, Slot::Kind);
        self.set_status(format!("match {} of {total}", i + 1), false);
    }

    // ---- input ----

    fn handle_input(&mut self, ctx: &egui::Context) {
        // typing in another window (the peers, say) isn't ours
        let focused = ctx.memory(|m| m.focused());
        if focused.is_some_and(|id| ![editor_id(), search_id(), filter_id()].contains(&id)) {
            return;
        }
        if self.confirm.is_some() {
            self.handle_confirm_keys(ctx);
            return;
        }
        if self.focus.is_some() {
            self.handle_focus_keys(ctx);
            return;
        }
        for (key, mods) in take_keys(ctx, &[Key::F, Key::L, Key::F3]) {
            match key {
                Key::F if mods.command => {
                    self.search.open = true;
                    self.search.focus_pending = true;
                }
                Key::L if mods.command => self.filter.focus_pending = true,
                Key::F3 => self.jump_match(!mods.shift),
                // plain F or L is typing, put it back
                _ => put_back(ctx, key, mods),
            }
        }

        if self.filter.has_focus {
            self.handle_filter_keys(ctx);
        } else if self.edit.is_some() {
            self.handle_edit_keys(ctx);
        } else if self.search.has_focus {
            self.handle_search_keys(ctx);
        } else {
            self.handle_nav_keys(ctx);
        }
    }

    fn handle_confirm_keys(&mut self, ctx: &egui::Context) {
        for (key, _) in take_keys(ctx, &[Key::Enter, Key::Escape]) {
            self.confirm_change(key == Key::Enter);
        }
    }

    /// Esc or F4 leaves the focused entry.
    fn handle_focus_keys(&mut self, ctx: &egui::Context) {
        for _ in take_keys(ctx, &[Key::Escape, Key::F4]) {
            self.focus = None;
        }
    }

    fn confirm_change(&mut self, apply: bool) {
        let Some(confirm) = self.confirm.take() else {
            return;
        };
        if apply {
            self.apply(confirm.change, confirm.from);
        } else {
            self.set_status("left as it was", false);
            if let Some(edit) = &mut self.edit {
                edit.focus_pending = true;
            }
        }
    }

    fn handle_edit_keys(&mut self, ctx: &egui::Context) {
        let keys = take_keys(
            ctx,
            &[
                Key::Enter,
                Key::Escape,
                Key::Tab,
                Key::ArrowUp,
                Key::ArrowDown,
            ],
        );
        for (key, mods) in keys {
            let Some(edit) = &mut self.edit else { return };
            let n = edit.suggestions.len();
            match key {
                Key::Escape => {
                    self.edit = None;
                    self.set_status("", false);
                }
                Key::Enter => self.commit_edit(),
                Key::ArrowDown if n > 0 => {
                    edit.selected = Some(edit.selected.map_or(0, |i| (i + 1) % n));
                }
                Key::ArrowUp if n > 0 => {
                    edit.selected = Some(edit.selected.map_or(n - 1, |i| (i + n - 1) % n));
                }
                // Tab completes the text without committing.
                Key::Tab if !mods.shift => {
                    if let Some(s) = edit
                        .selected
                        .or((!edit.suggestions.is_empty()).then_some(0))
                        .map(|i| edit.suggestions[i].text.clone())
                    {
                        edit.text = s;
                        edit.focus_pending = true;
                    }
                }
                _ => {}
            }
        }
    }

    fn handle_search_keys(&mut self, ctx: &egui::Context) {
        for (key, mods) in take_keys(ctx, &[Key::Enter, Key::Escape]) {
            match key {
                Key::Enter => self.jump_match(!mods.shift),
                _ => {
                    self.search.open = false;
                    self.search.has_focus = false;
                    ctx.memory_mut(|m| m.surrender_focus(search_id()));
                }
            }
        }
    }

    /// Enter goes back to the entries, Esc too, clearing the filter.
    fn handle_filter_keys(&mut self, ctx: &egui::Context) {
        for (key, _) in take_keys(ctx, &[Key::Enter, Key::Escape]) {
            if key == Key::Escape && !self.filter.query.is_empty() {
                self.filter.query.clear();
                self.set_filter();
            }
            self.filter.has_focus = false;
            ctx.memory_mut(|m| m.surrender_focus(filter_id()));
        }
    }

    fn handle_nav_keys(&mut self, ctx: &egui::Context) {
        let page = ((self.view_height / self.row_h) as usize).max(1);
        let keys = take_keys(
            ctx,
            &[
                Key::ArrowUp,
                Key::ArrowDown,
                Key::ArrowLeft,
                Key::ArrowRight,
                Key::Tab,
                Key::Home,
                Key::End,
                Key::PageUp,
                Key::PageDown,
                Key::Enter,
                Key::F2,
                Key::F4,
                Key::Delete,
                Key::Backspace,
                Key::K,
                Key::Escape,
            ],
        );
        for (key, mods) in keys {
            let Cursor { row, slot } = self.cursor;
            let n = self.row_count();
            let vertical = |app: &mut Self, to: usize| {
                if mods.shift {
                    app.anchor.get_or_insert(row);
                } else {
                    app.anchor = None;
                }
                app.move_to(to, slot);
            };
            // with no row selected, only what selects one or starts an entry does anything
            let vertical_key = matches!(
                key,
                Key::ArrowUp | Key::ArrowDown | Key::PageUp | Key::PageDown
            ) || (matches!(key, Key::Home | Key::End | Key::Enter)
                && mods.command);
            if !self.has_cursor() && !vertical_key && key != Key::Escape {
                continue;
            }
            match key {
                Key::ArrowUp => vertical(self, row.saturating_sub(1)),
                Key::ArrowDown => vertical(self, row + 1),
                Key::PageUp => vertical(self, row.saturating_sub(page)),
                Key::PageDown => vertical(self, row + page),
                Key::Home if mods.command => vertical(self, 0),
                Key::End if mods.command => vertical(self, n.saturating_sub(1)),
                Key::Home => self.move_to(row, Slot::Kind),
                Key::End => self.move_to(row, Slot::End),
                Key::ArrowLeft => self.step_slot(-1),
                Key::ArrowRight => self.step_slot(1),
                Key::Tab => self.step_slot(if mods.shift { -1 } else { 1 }),
                Key::Enter if mods.command => match self.row_draft(row) {
                    Some(key) => self.commit_draft(key),
                    None => self.insert_draft(row),
                },
                Key::Enter | Key::F2 => self.start_edit_at_cursor(None),
                Key::F4 => self.toggle_focus_row(row),
                Key::K if mods.command && mods.shift => self.delete_row(row),
                Key::Delete if mods.shift => self.delete_row(row),
                Key::Delete | Key::Backspace => {
                    if let Slot::Field(i) = slot {
                        self.remove_field(row, i);
                    }
                }
                Key::Escape => {
                    if let Some(key) = self.row_draft(row) {
                        self.discard(key);
                    }
                    self.anchor = None;
                }
                // a plain K is typing, put it back for the text handling below
                Key::K => put_back(ctx, key, mods),
                _ => {}
            }
        }

        let events = ctx.input(|i| i.events.clone());
        for e in events {
            match e {
                // Typing on a value starts editing it with what was typed,
                // like a spreadsheet.
                Event::Text(t) if !t.trim().is_empty() && self.edit.is_none() => {
                    if self.cursor.slot != Slot::Kind
                        || matches!(self.row_ref(self.cursor.row), RowRef::Draft(_))
                    {
                        self.start_edit_at_cursor(Some(t));
                    }
                }
                Event::Copy => {
                    let text: Vec<String> = self
                        .selected_rows()
                        .filter_map(|r| self.row_entry(r))
                        .map(|e| model::layout(e).text)
                        .collect();
                    let n = text.len();
                    ctx.copy_text(text.join("\n"));
                    self.set_status(format!("copied {n} entries"), false);
                }
                Event::Paste(t) => self.paste(&t),
                _ => {}
            }
        }
    }

    // ---- drawing ----

    fn show_search_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Find:");
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.search.query)
                    .id(search_id())
                    .desired_width(300.0),
            );
            if self.search.focus_pending {
                resp.request_focus();
                self.search.focus_pending = false;
            }
            self.search.has_focus = resp.has_focus();
            if resp.changed() {
                self.search.dirty = true;
                self.search.current = None;
                if !self.search.query.is_empty() {
                    self.jump_match(true);
                }
            }
            self.refresh_search();
            let total = self.search.matches.len();
            match self.search.current {
                Some(i) => ui.label(format!("{} / {total}", i + 1)),
                None => ui.label(format!("{total} matches")),
            };
            ui.button_style(button_styles::Ghost, |ui| {
                if ui.add(Button::new("Prev").small()).clicked() {
                    self.jump_match(false);
                }
                if ui.add(Button::new("Next").small()).clicked() {
                    self.jump_match(true);
                }
                if ui.add(Button::new("Close").small()).clicked() {
                    self.search.open = false;
                }
            });
        });
    }

    /// What the schema calls the values of an entry's references, if it's said yet: until then,
    /// it's asked about with the other entries shown, once they're drawn.
    fn names(&mut self, id: Option<EntryId>, entry: &Entry) -> Vec<Option<String>> {
        let named = (id, model::layout(entry).text);
        if let Some(names) = self.names.get(&named) {
            return names.clone();
        }
        if !self.unnamed.iter().any(|(n, _)| *n == named) {
            self.unnamed.push((named, entry.clone()));
        }
        Vec::new()
    }

    /// Asks the schema what to call the references of the entries shown without names, all at
    /// once.
    fn name_unnamed(&mut self, ctx: &egui::Context) {
        let Some(book) = &mut self.book else { return };
        if self.unnamed.is_empty() {
            return;
        }
        let unnamed = std::mem::take(&mut self.unnamed);
        // which values are references, by the schema
        let refs: Vec<Vec<bool>> = (unnamed.iter())
            .map(|(_, e)| {
                (e.fields.iter())
                    .map(|f| {
                        !f.value.is_nil()
                            && book
                                .schema
                                .key(&e.kind, &f.key)
                                .is_some_and(|k| k.reference)
                    })
                    .collect()
            })
            .collect();
        let requests: Vec<LabelRequest> = (unnamed.iter().zip(&refs))
            .flat_map(|(((id, _), e), refs)| {
                (e.fields.iter().zip(refs))
                    .filter(|(_, is_ref)| **is_ref)
                    .map(|(f, _)| LabelRequest {
                        kind: e.kind.clone(),
                        entry: *id,
                        key: f.key.clone(),
                        path: Vec::new(),
                        value: f.value.clone(),
                    })
            })
            .collect();
        let mut labels = book.labels(&requests).into_iter();
        for ((named, _), refs) in unnamed.into_iter().zip(refs) {
            let names = (refs.into_iter())
                .map(|is_ref| {
                    if is_ref {
                        labels.next().flatten()
                    } else {
                        None
                    }
                })
                .collect();
            self.names.insert(named, names);
        }
        if !requests.is_empty() {
            ctx.request_repaint();
        }
    }

    fn token_colors(&self, entry: &Entry, layout: &model::Layout, p: &Palette) -> Vec<Color32> {
        let len = layout.text.chars().count();
        let mut colors = vec![p.punct; len];
        colors[layout.kind.0..layout.kind.1].fill(p.kind);
        let spec = self.book.as_ref().and_then(|b| b.schema.kind(&entry.kind));
        for (f, &(start, key_end, value_end, end)) in entry.fields.iter().zip(&layout.fields) {
            let known = spec.is_none_or(|s| s.keys.iter().any(|k| k.name == f.key));
            colors[start..key_end].fill(if known { p.key } else { p.unknown_key });
            let color = if f.value.is_str() { p.string } else { p.number };
            colors[key_end + 1..value_end].fill(color);
            // what it refers to
            colors[value_end..end].fill(p.gutter);
        }
        colors
    }

    fn slot_span(layout: &model::Layout, slot: Slot) -> (usize, usize) {
        match slot {
            // in the gutter, not the line
            Slot::Time => (0, 0),
            Slot::Kind => layout.kind,
            Slot::Field(i) => layout.fields.get(i).map_or((0, 0), |&(s, _, _, e)| (s, e)),
            Slot::End => {
                let n = layout.text.chars().count();
                (n + 1, n + 2)
            }
        }
    }

    /// The slot at a column of the line; a negative one is in the gutter.
    fn slot_at(layout: &model::Layout, col: f32) -> Slot {
        if col < -1.0 {
            return Slot::Time;
        }
        let col = col.max(0.0) as usize;
        if col < layout.kind.1 + 2 {
            return Slot::Kind;
        }
        for (i, &(_, _, _, end)) in layout.fields.iter().enumerate() {
            if col < end + 1 {
                return Slot::Field(i);
            }
        }
        Slot::End
    }

    fn paint_text(
        &self,
        painter: &egui::Painter,
        origin: Pos2,
        chars: &[char],
        colors: &[Color32],
    ) {
        let font = FontId::monospace(FONT_SIZE);
        let mut start = 0;
        while start < chars.len() {
            let mut end = start + 1;
            while end < chars.len() && colors[end] == colors[start] {
                end += 1;
            }
            let run: String = chars[start..end].iter().collect();
            let pos = origin + Vec2::new(start as f32 * self.char_w, 0.0);
            painter.text(pos, Align2::LEFT_TOP, run, font.clone(), colors[start]);
            start = end;
        }
    }

    fn show_row(&mut self, ui: &mut egui::Ui, row: usize, gutter: f32, p: &Palette) {
        let Some(entry) = self.row_entry(row).cloned() else {
            return;
        };
        let is_draft = matches!(self.row_ref(row), RowRef::Draft(_));
        let record = match self.row_ref(row) {
            RowRef::Entry(i) => self.rows.get(i).cloned(),
            RowRef::Draft(_) => None,
        };
        // what's wrong with it, if it's new or changed
        let draft_errors =
            (self.row_draft(row).and_then(|key| self.draft(key))).map(|d| d.errors.clone());
        let names = self.names(record.as_ref().map(|r| r.id), &entry);
        let shown: Vec<Option<String>> = (entry.fields.iter())
            .map(|f| shown_time(&f.value, self.key_time(&entry.kind, &f.key)?))
            .collect();
        let layout = model::layout_named(&entry, &shown, &names);
        let chars: Vec<char> = layout.text.chars().collect();
        let width = ui
            .available_width()
            .max(gutter + (chars.len() + 60) as f32 * self.char_w);
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, self.row_h), Sense::click());
        let painter = ui.painter_at(rect);
        let text_x = rect.left() + gutter;
        let origin = Pos2::new(text_x, rect.top() + 1.0);
        let col_rect = |a: usize, b: usize| {
            Rect::from_x_y_ranges(
                text_x + a as f32 * self.char_w..=text_x + b as f32 * self.char_w,
                rect.y_range(),
            )
        };

        // Backgrounds.
        if is_draft {
            painter.rect_filled(rect, 0.0, p.draft_bg);
        } else if draft_errors.is_some() {
            painter.rect_filled(rect, 0.0, p.edited_bg);
        } else if self.anchor.is_some() && self.selected_rows().contains(&row) {
            painter.rect_filled(rect, 0.0, p.selected_bg);
        }
        if !self.search.query.is_empty() && !is_draft {
            let q = self.search.query.to_ascii_lowercase();
            let hay = layout.text.to_ascii_lowercase();
            let current = self
                .search
                .current
                .is_some_and(|i| self.search.matches.get(i) == Some(&row));
            for (b, m) in hay.match_indices(&q) {
                let a = layout.text[..b].chars().count();
                let n = layout.text[b..b + m.len()].chars().count();
                let bg = if current {
                    p.current_match_bg
                } else {
                    p.match_bg
                };
                painter.rect_filled(col_rect(a, a + n), 2.0, bg);
            }
        }
        // where the time shows in the gutter, right-aligned
        let time_rect = Rect::from_x_y_ranges(
            text_x - (self.time_cols() + 2) as f32 * self.char_w..=text_x - 2.0 * self.char_w,
            rect.y_range(),
        );
        let on_cursor = self.cursor.row == row;
        if on_cursor && self.edit.is_none() {
            let span = match self.cursor.slot {
                Slot::Time => time_rect,
                slot => {
                    let (a, b) = Self::slot_span(&layout, slot);
                    col_rect(a, b)
                }
            };
            painter.rect_filled(span, 2.0, p.cursor_bg);
        }
        let editing = on_cursor && self.edit.is_some();
        let editing_time = editing && self.edit.as_ref().is_some_and(|e| e.target == Target::Time);

        // Gutter: when it happened, and whether the state module rejects it.
        let rejected = record.as_ref().and_then(|r| r.failure.clone());
        let time = match self.row_time(row) {
            Some(t) => time_label(t.when, t.until, self.settings.show_time),
            None => "new".into(),
        };
        let gutter_color = if rejected.is_some() {
            p.error
        } else if on_cursor {
            p.kind
        } else {
            p.gutter
        };
        if !editing_time {
            painter.text(
                Pos2::new(time_rect.right(), origin.y),
                Align2::RIGHT_TOP,
                time,
                FontId::monospace(FONT_SIZE),
                gutter_color,
            );
        }

        let mut colors = self.token_colors(&entry, &layout, p);
        if rejected.is_some() {
            colors.iter_mut().for_each(|c| *c = c.gamma_multiply(0.5));
        }
        if !editing || editing_time {
            self.paint_text(&painter, origin, &chars, &colors);
            let mut tail = chars.len() + 2;
            if on_cursor && self.cursor.slot == Slot::End {
                let hint = "+ field";
                painter.text(
                    origin + Vec2::new(tail as f32 * self.char_w, 0.0),
                    Align2::LEFT_TOP,
                    hint,
                    FontId::monospace(FONT_SIZE),
                    p.gutter,
                );
                tail += hint.len() + 1;
            }
            let note = match (&rejected, &draft_errors) {
                (Some(why), _) => Some(format!("! rejected: {why}")),
                (None, Some(errors)) if !entry.kind.is_empty() && !errors.is_empty() => {
                    Some(format!("! {}", errors.join("; ")))
                }
                _ => None,
            };
            if let Some(note) = note {
                painter.text(
                    origin + Vec2::new(tail as f32 * self.char_w, 0.0),
                    Align2::LEFT_TOP,
                    note,
                    FontId::proportional(FONT_SIZE - 1.0),
                    p.error,
                );
            }
        }
        if editing_time {
            let cols = self.edit.as_ref().unwrap().text.chars().count() + 1;
            let editor_rect = Rect::from_min_size(
                Pos2::new(rect.left() + 2.0, origin.y - 1.0),
                Vec2::new(
                    cols.max(self.time_cols()) as f32 * self.char_w + 4.0,
                    self.row_h,
                ),
            );
            // it may run over the line, when it's longer than the gutter
            painter.rect_filled(editor_rect, 2.0, ui.visuals().extreme_bg_color);
            self.show_edit_box(ui, &painter, editor_rect, p);
        } else if editing {
            self.show_editor(ui, &painter, origin, &layout, &chars, &colors, p);
        }

        // Mouse: click focuses a slot, double click edits it.
        if (resp.clicked() || resp.double_clicked())
            && self.confirm.is_none()
            && let Some(pos) = resp.interact_pointer_pos()
        {
            let col = (pos.x - text_x) / self.char_w;
            let slot = Self::slot_at(&layout, col);
            if self.edit.is_some() && (row, slot) != (self.cursor.row, self.cursor.slot) {
                self.keep_edit();
            }
            if ui.input(|i| i.modifiers.shift) {
                self.anchor.get_or_insert(self.cursor.row);
            } else {
                self.anchor = None;
            }
            self.cursor = Cursor { row, slot };
            if let Some(why) = &rejected {
                self.set_status(format!("rejected: {why}"), true);
            }
            if resp.double_clicked() && self.edit.is_none() {
                self.start_edit_at_cursor(None);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn show_editor(
        &mut self,
        ui: &mut egui::Ui,
        painter: &egui::Painter,
        origin: Pos2,
        layout: &model::Layout,
        chars: &[char],
        colors: &[Color32],
        p: &Palette,
    ) {
        let edit = self.edit.as_ref().unwrap();
        let n = chars.len();
        // The row is drawn as prefix, editor, suffix; what the prefix and
        // suffix are depends on which token is being edited.
        let (prefix_end, suffix_start, extra): (usize, usize, String) = match &edit.target {
            Target::Kind => (0, layout.kind.1, String::new()),
            // edited in the gutter, with the line as it is
            Target::Time => (n, n, String::new()),
            Target::Key => (n, n, " ".into()),
            Target::Value { field: None, key } => (n, n, format!(" {key}=")),
            Target::Value { field: Some(i), .. } => {
                let (_, key_end, value_end, _) = layout.fields[*i];
                (key_end + 1, value_end, String::new())
            }
        };
        self.paint_text(painter, origin, &chars[..prefix_end], &colors[..prefix_end]);
        let mut col = prefix_end;
        if !extra.is_empty() {
            let extra_chars: Vec<char> = extra.chars().collect();
            let extra_colors: Vec<Color32> = extra_chars
                .iter()
                .map(|c| {
                    if *c == '=' || *c == ' ' {
                        p.punct
                    } else {
                        p.key
                    }
                })
                .collect();
            let o = origin + Vec2::new(col as f32 * self.char_w, 0.0);
            self.paint_text(painter, o, &extra_chars, &extra_colors);
            col += extra_chars.len();
        }

        let text_cols = edit.text.chars().count() + 1;
        let editor_rect = Rect::from_min_size(
            origin + Vec2::new(col as f32 * self.char_w - 2.0, -1.0),
            Vec2::new(text_cols as f32 * self.char_w + 4.0, self.row_h),
        );
        let suffix_origin = Pos2::new(editor_rect.right() + 2.0, origin.y);
        self.paint_text(
            painter,
            suffix_origin,
            &chars[suffix_start..],
            &colors[suffix_start..],
        );
        self.show_edit_box(ui, painter, editor_rect, p);
    }

    /// The text box of the edit, with its suggestions and what checking it says.
    fn show_edit_box(
        &mut self,
        ui: &mut egui::Ui,
        painter: &egui::Painter,
        editor_rect: Rect,
        p: &Palette,
    ) {
        let confirming = self.confirm.is_some();
        let edit = self.edit.as_mut().unwrap();
        let (frame_color, text_color) = if !edit.errors.is_empty() {
            (p.error, p.error)
        } else if !edit.warnings.is_empty() {
            (p.warning, p.warning)
        } else {
            (p.kind, ui.visuals().strong_text_color())
        };
        let id = editor_id();
        let out = egui::TextEdit::singleline(&mut edit.text)
            .id(id)
            .font(FontId::monospace(FONT_SIZE))
            .text_color(text_color)
            .frame(egui::Frame::NONE)
            .margin(Vec2::new(2.0, 1.0))
            .desired_width(editor_rect.width() - 4.0)
            .show(&mut ui.new_child(egui::UiBuilder::new().max_rect(editor_rect)));
        painter.rect_stroke(
            editor_rect,
            2.0,
            egui::Stroke::new(1.0, frame_color),
            egui::StrokeKind::Outside,
        );
        let nothing_focused = ui.ctx().memory(|m| m.focused()).is_none();
        if edit.focus_pending && !confirming {
            out.response.request_focus();
            let mut state = TextEditState::load(ui.ctx(), id).unwrap_or_default();
            let end = edit.text.chars().count();
            state
                .cursor
                .set_char_range(Some(CCursorRange::one(CCursor::new(end))));
            state.store(ui.ctx(), id);
            edit.focus_pending = false;
        } else if nothing_focused && !confirming {
            out.response.request_focus();
        }

        self.refresh_edit();
        if let Some(at) = self.edit.as_ref().and_then(|e| e.check_at) {
            ui.ctx()
                .request_repaint_after(at.saturating_duration_since(Instant::now()));
        }
        self.show_suggestions(ui.ctx(), editor_rect, p);
    }

    fn show_suggestions(&mut self, ctx: &egui::Context, anchor: Rect, p: &Palette) {
        let Some(edit) = self.edit.as_ref() else {
            return;
        };
        let quiet = edit.errors.is_empty() && edit.warnings.is_empty() && edit.checking.is_none();
        if edit.suggestions.is_empty() && quiet {
            return;
        }
        let mut clicked = None;
        egui::Area::new(egui::Id::unique("suggestions"))
            .order(egui::Order::Foreground)
            .fixed_pos(anchor.left_bottom() + Vec2::new(0.0, 2.0))
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_width(220.0);
                    if edit.checking.is_some() {
                        ui.weak("checking what it'd break...");
                    }
                    for e in &edit.errors {
                        ui.colored_label(p.error, format!("! {e}"));
                    }
                    if !edit.warnings.is_empty() {
                        ui.colored_label(p.warning, "saving this breaks:");
                        for w in &edit.warnings {
                            ui.colored_label(p.warning, format!("  {w}"));
                        }
                    }
                    // A window of suggestions around the selected one.
                    let sel = edit.selected.unwrap_or(0);
                    let start = sel.saturating_sub(MAX_SUGGESTIONS - 1);
                    let end = (start + MAX_SUGGESTIONS).min(edit.suggestions.len());
                    for (i, s) in edit.suggestions[start..end].iter().enumerate() {
                        let i = start + i;
                        ui.horizontal(|ui| {
                            let label = egui::RichText::new(&s.text).monospace();
                            if ui
                                .selectable_label(edit.selected == Some(i), label)
                                .clicked()
                            {
                                clicked = Some(i);
                            }
                            if let Some(l) = &s.label {
                                ui.label(l);
                            }
                            ui.weak(s.hint);
                        });
                    }
                    if edit.suggestions.len() > end {
                        ui.weak(format!("... {} more", edit.suggestions.len() - end));
                    }
                    if edit.constrained {
                        ui.weak("only these are allowed");
                    }
                });
            });
        if let Some(i) = clicked {
            self.edit.as_mut().unwrap().selected = Some(i);
            self.commit_edit();
        }
    }

    fn show_confirm(&mut self, ctx: &egui::Context, p: &Palette) {
        let Some(confirm) = &self.confirm else { return };
        let what = match confirm.change {
            Change::Add(..) | Change::Insert(..) => "Adding this entry",
            Change::Edit(..) => "This change",
            Change::Retime(..) => "Moving this entry",
            Change::Delete(_) => "Deleting this entry",
        };
        // Enter and Esc answer it in handle_confirm_keys, before it sees them
        let answer = AlertDialog::new("confirm")
            .title(format!("{what} breaks other entries"))
            .description("They'd have no effect anymore, for every member:")
            .confirm()
            .destructive()
            .ok_text("Do it anyway (Enter)")
            .cancel_text("Cancel (Esc)")
            .width(640.0)
            .show_with_body(ctx, &mut true, |ui| {
                for line in &confirm.consequences {
                    ui.colored_label(p.warning, line);
                }
            });
        match answer.action {
            Some(AlertDialogAction::Ok) => self.confirm_change(true),
            Some(AlertDialogAction::Cancel) => self.confirm_change(false),
            None => {}
        }
    }

    /// A saved entry on its own: what it says, every version of it, and deleting it.
    fn show_focus(&mut self, ctx: &egui::Context, p: &Palette) {
        let Some(focus) = &self.focus else { return };
        let id = focus.id;
        let versions = focus.versions.clone();
        let error = focus.error.clone();
        let live = self.rows.iter().find(|r| r.id == id).cloned();
        let show_time = self.settings.show_time;
        let mut open = true;
        let mut close = false;
        let mut delete = false;
        egui::Window::new("Entry")
            .id(egui::Id::unique("focus-entry"))
            .open(&mut open)
            .default_width(720.0)
            .show(ctx, |ui| {
                match &live {
                    Some(row) => {
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(time_label(row.when, row.until, show_time));
                            ui.monospace(model::layout(&row.entry).text);
                        });
                        if let Some(why) = &row.failure {
                            ui.colored_label(p.error, format!("rejected: {why}"));
                        }
                    }
                    None => {
                        ui.weak("This entry was deleted, or isn't in this ledger anymore.");
                    }
                }
                ui.horizontal(|ui| {
                    ui.label("id:");
                    ui.monospace(id.to_string());
                    if ui.add(Button::new("Copy").small()).clicked() {
                        ctx.copy_text(id.to_string());
                    }
                });
                ui.label(format!(
                    "{} version{}",
                    versions.len(),
                    if versions.len() == 1 { "" } else { "s" }
                ));
                ui.separator();
                if let Some(err) = &error {
                    ui.colored_label(p.error, err);
                }
                if versions.is_empty() {
                    ui.weak("No history.");
                } else {
                    ui.label("History (newest first):");
                    egui::ScrollArea::vertical()
                        .max_height(360.0)
                        .show(ui, |ui| {
                            for (i, stored) in versions.iter().enumerate().rev() {
                                let entry = &stored.entry;
                                let current = i + 1 == versions.len();
                                let what = if entry.void {
                                    "deleted".to_string()
                                } else {
                                    let entry = Entry::from_values(&entry.kind, &entry.values);
                                    model::layout(&entry).text
                                };
                                ui.horizontal_wrapped(|ui| {
                                    ui.strong(format!(
                                        "v{i}{}",
                                        if current { " (current)" } else { "" }
                                    ));
                                    ui.monospace(what);
                                });
                                ui.weak(format!(
                                    "published {} · by {} · from {} · stored {}",
                                    local_secs(entry.version.secs()),
                                    entry.author,
                                    stored.from,
                                    local_secs(stored.stored_at),
                                ));
                                ui.add_space(4.0);
                            }
                        });
                }
                ui.separator();
                ui.horizontal(|ui| {
                    if live.is_some()
                        && ui
                            .add(Button::destructive("Delete entry").tooltip("Shift+Del"))
                            .clicked()
                    {
                        delete = true;
                    }
                    if ui.add(Button::ghost("Close").tooltip("Esc")).clicked() {
                        close = true;
                    }
                });
            });
        if delete {
            self.propose(Change::Delete(id), None);
        }
        if close || !open {
            self.focus = None;
        }
    }

    fn show_top_bar(&mut self, ui: &mut egui::Ui) {
        let mut pick = None;
        ui.horizontal(|ui| {
            let ledgers = self
                .node
                .as_ref()
                .map(|n| n.library.list())
                .unwrap_or_default();
            let current = self.book.as_ref().map(|b| b.ledger.id);
            let name = self.book.as_ref().map(|b| b.name()).unwrap_or_default();
            if ledgers.len() > 1 {
                let mut picked = current;
                let picker = ledgers
                    .iter()
                    .fold(Picker::new("ledger", &mut picked), |p, l| {
                        let shown = if Some(l.id) == current {
                            name.clone()
                        } else {
                            l.name()
                        };
                        p.item(Some(l.id), shown)
                    });
                ui.add(picker);
                if picked != current {
                    pick = ledgers.iter().find(|l| Some(l.id) == picked).cloned();
                }
            } else {
                ui.add(Label::new(name.as_str()).font(TextRole::Title2));
            }
            ui.separator();
            let resp = Input::new(&mut self.filter.query)
                .id(filter_id())
                .placeholder("Filter: text  key=value  key:text  kind/")
                .cleanable(true)
                .width(320.0)
                .show(ui)
                .response;
            if self.filter.focus_pending {
                resp.request_focus();
                self.filter.focus_pending = false;
            }
            self.filter.has_focus = resp.has_focus();
            if resp.changed() {
                self.set_filter();
            }
            if self.book.is_some() {
                ui.separator();
                self.show_draft_buttons(ui);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.button_style(button_styles::Ghost, |ui| {
                    let settings = Button::new("Settings").selected(self.forms.settings_open);
                    if ui.add(settings).clicked() {
                        self.forms.settings_open = !self.forms.settings_open;
                    }
                    if let Some(node) = &self.node {
                        let peers = format!("Peers ({} connected)", node.connected());
                        let peers = Button::new(peers).selected(self.forms.peers_open);
                        if ui.add(peers).clicked() {
                            self.forms.peers_open = !self.forms.peers_open;
                        }
                    }
                });
            });
        });
        if let Some(ledger) = pick {
            self.open_book(Book::open(ledger));
        }
    }

    /// Starts a new entry, and saves or discards the selected one if it's new or changed, as
    /// Ctrl+Enter and Esc do.
    fn show_draft_buttons(&mut self, ui: &mut egui::Ui) {
        let row = self.cursor.row;
        let selected = self.row_draft(row);
        let on_entry = matches!(self.row_ref(row), RowRef::Entry(i) if i < self.rows.len());
        let (label, hint) = if on_entry {
            (
                "+ Insert entry after this",
                "a new entry right after the selected one, in the same second",
            )
        } else {
            (
                "+ New entry",
                "a new entry at the end, happening as it's added",
            )
        };
        // Ctrl+Enter saves the selected entry instead, when it's new or changed
        let shortcut = if selected.is_none() {
            "Ctrl+Enter: "
        } else {
            ""
        };
        let insert = Button::new(label).tooltip(format!("{shortcut}{hint}"));
        if ui.add(insert).clicked() {
            self.insert_draft(row);
        }
        if on_entry {
            let focused = self
                .saved_id(row)
                .is_some_and(|id| self.focus.as_ref().is_some_and(|f| f.id == id));
            let label = if focused { "Close focus" } else { "Focus" };
            if ui
                .add(
                    Button::new(label)
                        .tooltip("F4: this entry on its own, its history, and deleting it"),
                )
                .clicked()
            {
                self.toggle_focus_row(row);
            }
            if ui
                .add(Button::ghost("Delete").tooltip("Shift+Del"))
                .clicked()
            {
                self.delete_row(row);
            }
        }
        let Some(key) = selected else { return };
        let new = self.draft(key).is_some_and(|d| d.of.is_none());
        let save = if new { "Add entry" } else { "Save entry" };
        if ui
            .add(Button::primary(save).tooltip("Ctrl+Enter"))
            .clicked()
        {
            // what's being typed goes in first
            if self.edit.is_some() {
                self.commit_edit();
            }
            if self.edit.is_none() {
                self.commit_draft(key);
            }
        }
        if ui.add(Button::ghost("Discard").tooltip("Esc")).clicked() {
            self.discard(key);
        }
    }

    fn open_book(&mut self, book: Book) {
        self.book = Some(book);
        self.drafts.clear();
        self.edit = None;
        self.focus = None;
        self.anchor = None;
        self.rows.clear();
        self.shown.clear();
        self.filter.kept = None;
        self.reload();
        self.unselect();
        self.scroll_to = self.row_count().checked_sub(1);
    }

    /// Chars of the gutter's time.
    fn time_cols(&self) -> usize {
        if self.settings.show_time {
            TIME_COLS
        } else {
            DAY_COLS
        }
    }

    fn show_settings(&mut self, ctx: &egui::Context) {
        let mut open = self.forms.settings_open;
        let settings = &mut self.settings;
        let (show_time, appearance) = (settings.show_time, settings.appearance);
        let (look, theme) = (settings.look.clone(), settings.theme.clone());
        egui::Window::new("Settings")
            .open(&mut open)
            .default_width(460.0)
            .show(ctx, |ui| {
                SettingItem::new("Times of day")
                    .description("Entries happen at a time of day, not only on a day")
                    .show(ui, |ui| {
                        ui.add(Toggle::without_label(&mut settings.show_time));
                    });
                SettingItem::new("Appearance")
                    .description("Light or dark, or as the desktop is")
                    .show(ui, |ui| {
                        let mut chosen = (Appearance::ALL.iter())
                            .position(|a| *a == settings.appearance)
                            .into_iter()
                            .collect();
                        ButtonGroup::new()
                            .buttons(Appearance::ALL.map(|a| Button::new(a.name())))
                            .selection(&mut chosen)
                            .size(Size::Small)
                            .show(ui);
                        if let Some(&i) = chosen.first() {
                            settings.appearance = Appearance::ALL[i];
                        }
                    });
                SettingItem::new("Look")
                    .description("How controls are shaped")
                    .show(ui, |ui| {
                        let mut chosen = Some(settings.look.clone());
                        ui.add(
                            Combobox::new("look", &mut chosen)
                                .items(LOOKS.map(|l| (l.to_owned(), l)))
                                .width(180.0),
                        );
                        if let Some(look) = chosen {
                            settings.look = look;
                        }
                    });
                SettingItem::new("Theme")
                    .description("The colours, the look's own unless another is picked")
                    .show(ui, |ui| {
                        ui.add(
                            Combobox::new("theme", &mut settings.theme)
                                .items(settings::themes().map(|t| (t.name.clone(), t.name)))
                                .placeholder("The look's own")
                                .cleanable(true)
                                .menu_max_height(400.0)
                                .width(180.0),
                        );
                    });
            });
        let changed = settings.show_time != show_time;
        let restyled =
            (settings.appearance, &settings.look, &settings.theme) != (appearance, &look, &theme);
        self.forms.settings_open = open;
        if restyled {
            self.apply_style(ctx);
        }
        if (changed || restyled)
            && let Err(err) = self.settings.save()
        {
            self.set_status(format!("couldn't save the settings: {err:#}"), true);
        }
    }

    fn show_peers(&mut self, ctx: &egui::Context) {
        let Some(node) = &self.node else { return };
        let mut open = self.forms.peers_open;
        let mut message = None;
        let forms = &mut self.forms;
        egui::Window::new("Peers").open(&mut open).show(ctx, |ui| {
            ui.label("This peer's id:");
            ui.horizontal(|ui| {
                ui.monospace(node.id().to_string());
                if ui.add(Button::new("Copy").small()).clicked() {
                    ctx.copy_text(node.id().to_string());
                }
            });
            ui.separator();
            ui.label("Join a ledger, with an invite its leader made:");
            ui.horizontal(|ui| {
                let typed = Input::new(&mut forms.peer)
                    .placeholder("invite")
                    .width(320.0)
                    .show(ui);
                if ui.add(Button::primary("Join")).clicked() || typed.submitted {
                    message = Some(match node.join(&forms.peer) {
                        Ok(()) => ("joining...".to_string(), false),
                        Err(err) => (format!("{err:#}"), true),
                    });
                }
            });
            if let Some(book) = &self.book {
                ui.separator();
                let config = book.ledger.config();
                ui.label(format!("Members of {}:", config.name));
                for m in &config.members {
                    let role = match m.role {
                        almanac::MemberRole::Member => String::new(),
                        role => format!(" ({})", role.as_str()),
                    };
                    let id = iroh::PublicKey::from_bytes(&m.key)
                        .map(|k| k.fmt_short().to_string())
                        .unwrap_or_default();
                    ui.label(format!("{id} {}{role}", m.name));
                }
                // this app never changes the config: its leaders do, in the almanac apps
                if config.role_of(node.id().as_bytes()) != Some(almanac::MemberRole::Member) {
                    ui.weak(
                        "This peer is a leader or an admin of the ledger, which this app doesn't \
                         act as: change the ledger in the almanac apps.",
                    );
                }
            }
            ui.separator();
            for line in node.log().iter().take(12) {
                ui.weak(line);
            }
        });
        self.forms.peers_open = open;
        if let Some((text, error)) = message {
            self.set_status(text, error);
        }
    }

    /// With no ledger yet: this peer joins one with an invite its leader made.
    fn show_welcome(&mut self, ui: &mut egui::Ui) {
        let Some(node) = &self.node else { return };
        let joins = node.joins();
        let joining = joins.iter().find(|(_, j)| !matches!(j, Joining::Failed(_)));
        if let Some((ledger, joining)) = joining {
            show_joining(ui, node, &joining.says(ledger));
            return;
        }
        let mut message = None;
        let forms = &mut self.forms;
        ui.heading("No ledger yet");
        ui.add_space(8.0);
        ui.label("This peer, by its id:");
        ui.horizontal(|ui| {
            ui.monospace(node.id().to_string());
            if ui.add(Button::new("Copy").small()).clicked() {
                ui.ctx().copy_text(node.id().to_string());
            }
        });
        ui.label(
            "joins a ledger with an invite its leader made (in a almanac app, or alm invite):",
        );
        ui.horizontal(|ui| {
            let typed = Input::new(&mut forms.peer)
                .placeholder("invite")
                .width(320.0)
                .show(ui);
            if ui.add(Button::primary("Join")).clicked() || typed.submitted {
                message = node.join(&forms.peer).err().map(|e| format!("{e:#}"));
            }
        });
        for (ledger, joining) in &joins {
            ui.colored_label(ui.visuals().error_fg_color, joining.says(ledger));
        }
        ui.add_space(16.0);
        for line in node.log().iter().take(12) {
            ui.weak(line);
        }
        if let Some(message) = message {
            self.set_status(message, true);
        }
    }

    fn show_status(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let count = match self.filter.parsed.is_empty() {
            true => format!("{} entries", self.rows.len()),
            false => format!("{} of {} entries", self.shown.len(), self.rows.len()),
        };
        StatusBar::new().label("Status").show(ui, |bar| {
            bar.left(|ui| {
                let mut text = egui::RichText::new(&self.status.text);
                if self.status.error {
                    text = text.color(p.error);
                }
                ui.label(text);
            });
            bar.right(|ui| {
                ui.label(count);
                ui.label("Keys").on_hover_text(KEYS);
            });
        });
    }
}

/// What the keys do, for the status bar to say.
const KEYS: &str = "Up/Down: rows\n\
                    Left/Right/Tab: fields and time\n\
                    Enter: edit\n\
                    Typing: replace\n\
                    F4: focus on the entry and its history\n\
                    Del: remove the field\n\
                    Shift+Del: delete the entry\n\
                    Ctrl+Enter: a new entry after this one, or save it\n\
                    Esc: discard its changes\n\
                    Ctrl+C/V: copy and paste rows\n\
                    Ctrl+F: find\n\
                    Ctrl+L: filter";

/// Says what a change would break, by the entries' lines.
fn describe(rows: &[Row], impact: &Impact, show_time: bool) -> Vec<String> {
    let line = |id: EntryId| {
        rows.iter().find(|r| r.id == id).map_or_else(
            || "this entry".to_string(),
            |r| {
                format!(
                    "{}  {}",
                    time_label(r.when, r.until, show_time),
                    model::layout(&r.entry).text
                )
            },
        )
    };
    let mut out: Vec<String> = impact
        .rejected
        .iter()
        .map(|(id, why)| format!("{}: {why}", line(*id)))
        .collect();
    out.extend(
        impact
            .halted
            .iter()
            .map(|(id, why)| format!("{}: {why}; it'd stop the state module there", line(*id))),
    );
    out
}

#[cfg(test)]
impl App {
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn status(&self) -> &str {
        &self.status.text
    }

    pub fn edit_errors(&self) -> Vec<String> {
        self.edit.as_ref().map_or(Vec::new(), |e| e.errors.clone())
    }

    pub fn suggestions(&self) -> Vec<(String, Option<String>)> {
        self.edit.as_ref().map_or(Vec::new(), |e| {
            e.suggestions
                .iter()
                .map(|s| (s.text.clone(), s.label.clone()))
                .collect()
        })
    }

    pub fn confirming(&self) -> Option<&[String]> {
        self.confirm.as_ref().map(|c| &c.consequences[..])
    }

    /// The entries shown, as their lines.
    pub fn shown(&self) -> Vec<String> {
        (self.shown.iter())
            .map(|&i| model::layout(&self.rows[i].entry).text)
            .collect()
    }

    /// What the references of the entry on a row are called, once the schema's been asked.
    pub fn row_names(&self, row: usize) -> Vec<Option<String>> {
        let id = match self.row_ref(row) {
            RowRef::Entry(i) => self.rows.get(i).map(|r| r.id),
            RowRef::Draft(_) => None,
        };
        let line = self.row_entry(row).map(|e| model::layout(e).text);
        line.and_then(|line| self.names.get(&(id, line)).cloned())
            .unwrap_or_default()
    }

    pub fn search_matches(&self) -> usize {
        self.search.matches.len()
    }

    /// Runs the check of the edit now, rather than once typing pauses, and waits for it.
    pub fn check_now(&mut self, ctx: &egui::Context) {
        if self.edit.as_ref().is_some_and(|e| e.check_at.is_some()) {
            self.check_edit();
        }
        while self.book.as_ref().is_some_and(|b| b.checking()) {
            std::thread::sleep(Duration::from_millis(10));
        }
        self.take_checks(ctx);
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if !self.styled {
            self.apply_style(&ctx);
        }
        let p = Palette::new(&fastframe_ui::tokens(&ctx));
        let font = FontId::monospace(FONT_SIZE);
        self.char_w = ctx.fonts_mut(|f| f.glyph_width(&font, 'x'));
        self.row_h = ctx.fonts_mut(|f| f.row_height(&font)) + 4.0;

        if let Some(node) = &self.node
            && node.take_changed()
        {
            let first = node.library.list().into_iter().next();
            match first {
                Some(ledger) if self.book.is_none() => self.open_book(Book::open(ledger)),
                _ => self.reload(),
            }
        }

        self.take_checks(&ctx);
        self.handle_input(&ctx);

        egui::Panel::top("top").show(ui, |ui| self.show_top_bar(ui));
        egui::Panel::bottom("status")
            .frame(egui::Frame::NONE)
            .show(ui, |ui| self.show_status(ui, &p));
        if self.search.open {
            egui::Panel::top("search").show(ui, |ui| self.show_search_bar(ui));
        } else {
            self.search.has_focus = false;
        }
        self.show_peers(&ctx);
        self.show_settings(&ctx);
        self.show_focus(&ctx, &p);
        self.show_confirm(&ctx, &p);

        egui::CentralPanel::default().show(ui, |ui| {
            if self.book.is_none() {
                self.show_welcome(ui);
                return;
            }
            if let (Some(node), Some(book)) = (&self.node, &self.book) {
                let joins = node.joins();
                let joining = joins.iter().find(|(id, _)| *id == book.ledger.id);
                if let Some((ledger, joining)) = joining
                    && !matches!(joining, Joining::Failed(_))
                {
                    show_joining(ui, node, &joining.says(ledger));
                    return;
                }
            }
            ui.spacing_mut().item_spacing.y = 0.0;
            let n = self.row_count();
            let gutter = (self.time_cols() + 3) as f32 * self.char_w;
            let mut area = egui::ScrollArea::both().auto_shrink(false);
            if let Some(row) = self.scroll_to.take() {
                let top = row as f32 * self.row_h;
                let bottom = top + self.row_h;
                if top < self.view_offset {
                    area = area.vertical_scroll_offset(top);
                } else if bottom > self.view_offset + self.view_height {
                    area = area.vertical_scroll_offset(bottom - self.view_height);
                }
            }
            let out = area.show_rows(ui, self.row_h, n, |ui, range| {
                for row in range {
                    self.show_row(ui, row, gutter, &p);
                }
            });
            self.view_offset = out.state.clamped_offset().y;
            self.view_height = out.inner_rect.height();
            self.name_unnamed(ui.ctx());
            // a click below the rows selects none of them
            let below_rows = ui.input(|i| {
                i.pointer.primary_clicked()
                    && i.pointer.interact_pos().is_some_and(|pos| {
                        out.inner_rect.contains(pos)
                            && pos.y - out.inner_rect.top() + self.view_offset
                                >= n as f32 * self.row_h
                    })
            });
            if below_rows && self.confirm.is_none() {
                self.unselect();
            }
            if n == 0 && self.rows.is_empty() {
                ui.horizontal(|ui| {
                    ui.weak("No entries yet.");
                    if ui
                        .add(Button::primary("Add one").tooltip("Ctrl+Enter"))
                        .clicked()
                    {
                        self.new_draft();
                    }
                });
            } else if n == 0 {
                ui.weak("No entries match the filter.");
            }
        });
    }
}

/// How joining a ledger goes, under a spinner, and what the node did lately.
fn show_joining(ui: &mut egui::Ui, node: &Node, says: &str) {
    ui.vertical_centered(|ui| {
        ui.add_space(ui.available_height() / 4.0);
        ui.add(egui::Spinner::new().size(32.0));
        ui.add_space(12.0);
        ui.label(says);
        ui.add_space(16.0);
        for line in node.log().iter().take(8) {
            ui.weak(line);
        }
    });
}
