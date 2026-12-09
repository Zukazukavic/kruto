//! The settings menu over the game: toggled with F10, driven by a pad's
//! d-pad or left stick, A and B and the shoulders, or by the keyboard's
//! arrows, Enter, Escape, Tab and the page keys (`crate::modules::gameinput`
//! gives the buttons held at each of its polls). While it is open, and
//! until everything is let go after it closes, the title is given no pad
//! or keyboard input. Drawn by `larp_gpu::overlay`.

use std::time::{Duration, Instant};

mod bookmarks;
use bookmarks::{act_on_bookmarks, bookmarks_panel, load_book};

use crate::hle::cheats;
use larp_game::cheats::{Action, ClockPick};
use larp_game::settings::{Page, Target, When};
use larp_gpu::overlay::{self, Band, Panel, Row, Span, Tone};

use super::{Pick, QUEUED, State, file, save, state};

/// The menu's actions, as bits of what is held.
pub const UP: u32 = 1;
pub const DOWN: u32 = 2;
pub const LEFT: u32 = 4;
pub const RIGHT: u32 = 8;
pub const CONFIRM: u32 = 0x10;
pub const BACK: u32 = 0x20;
pub const PREV_PAGE: u32 = 0x40;
pub const NEXT_PAGE: u32 = 0x80;
pub const TOGGLE: u32 = 0x100;
/// Not the menu's: F7 switches the `first_person` option, menu open or not.
pub const FIRST_PERSON: u32 = 0x200;

const DIRECTIONS: u32 = UP | DOWN | LEFT | RIGHT;
/// A direction held repeats after this, then this often.
const REPEAT_AFTER: Duration = Duration::from_millis(350);
const REPEAT_EVERY: Duration = Duration::from_millis(90);

const COLUMNS: u16 = 76;
/// Options shown at once; the list scrolls past them.
const VISIBLE: usize = 14;
const LABEL_AT: u16 = 2;
const VALUE_AT: u16 = 34;
const WHEN_AT: u16 = 60;
/// Rows of the selected option's description.
const ABOUT_ROWS: usize = 2;
/// Rows of when its change takes effect.
const EFFECT_ROWS: usize = 2;

struct ClockDraft { generation: u64, phase: ClockPhase }

#[derive(Clone, Copy)]
enum ClockPhase {
    Waiting,
    Editing { minute: u16, sampled: (i32, i32, i32) },
}

#[derive(Default)]
pub(super) struct Menu {
    open: bool,
    page: usize,
    /// Per page: the option the cursor is on and the first one shown.
    cursor: [usize; PAGE_COUNT],
    top: [usize; PAGE_COUNT],
    /// While a value is being chosen: its index in the option's picks
    /// (0 the default).
    edit: Option<usize>,
    clock: Option<ClockDraft>,
    bookmark_row: Option<usize>,
    delete_id: Option<u64>,
    /// What was held at the last poll.
    held: u32,
    /// The direction repeating and when it repeats next.
    repeat: Option<(u32, Instant)>,
    /// Closed, and the title gets nothing until all is let go.
    swallow: bool,
    /// A line for the next panel (a refused change).
    note: Option<String>,
}

/// The settings pages, then the Cheats page (`crate::hle::cheats`, not settings: each row
/// runs once when picked).
const PAGES: [Page; 2] = [Page::Picture, Page::Untested];
const PAGE_COUNT: usize = PAGES.len() + 1;
const TAB_CHEATS: usize = PAGES.len();

/// The pages shown: the Cheats page only while the host's switch is on (crate::hle::cheats::on).
fn page_count() -> usize {
    PAGE_COUNT - usize::from(!crate::hle::cheats::on())
}

/// The options of page `page`, by index into the state's (none on the Cheats page).
fn on_page(s: &State, page: usize) -> Vec<usize> {
    let Some(&target) = PAGES.get(page) else { return Vec::new() };
    (0..s.opts.len()).filter(|&i| {
        let def = s.opts[i].def;
        def.page == target && (!matches!(def.target, Target::HudPlacement | Target::HudScale) || larp_core::NATIVE_OUTPUT.get().is_some())
    }).collect()
}

/// Where `pick` stands in an option's picks: the default first.
fn index(pick: Pick) -> usize {
    pick.map_or(0, |i| i + 1)
}

fn pick(index: usize) -> Pick {
    index.checked_sub(1)
}

/// Whether the menu is shown (mouse and keyboard lets the mouse go while it is).
pub fn is_open() -> bool {
    state().as_ref().is_some_and(|s| s.menu.open)
}

/// The menu's share of a poll of the input: `held`, the actions held now,
/// and whether anything at all is pressed. True if the title is to get no
/// input from this poll.
pub fn input(held: u32, anything: bool) -> bool {
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return false;
    };
    let pressed = held & !s.menu.held;
    s.menu.held = held;
    if pressed & FIRST_PERSON != 0
        && let Some(o) = s.opts.iter().position(|o| o.def.target == Target::FirstPerson)
    {
        // Its choices are off, on.
        change(s, o, Some(usize::from(!crate::hle::firstperson::on())));
        if s.menu.open {
            show(s);
        }
    }
    if pressed & TOGGLE != 0 {
        if s.menu.open {
            close(s);
        } else {
            s.menu.open = true;
            s.menu.swallow = false;
            show(s);
            drop(guard);
            nativ64::gameinput::host_menu_opened();
        }
        return true;
    }
    if !s.menu.open {
        if s.menu.swallow && anything {
            return true;
        }
        s.menu.swallow = false;
        return false;
    }
    let now = Instant::now();
    let mut act = pressed;
    match s.menu.repeat {
        _ if pressed & DIRECTIONS != 0 => {
            let d = pressed & DIRECTIONS;
            s.menu.repeat = Some((d & d.wrapping_neg(), now + REPEAT_AFTER));
        }
        Some((d, _)) if held & d == 0 => s.menu.repeat = None,
        Some((d, at)) if now >= at => {
            act |= d;
            s.menu.repeat = Some((d, now + REPEAT_EVERY));
        }
        _ => {}
    }
    if act != 0 {
        act_on(s, act);
        if s.menu.open {
            show(s);
        }
    }
    true
}

fn close(s: &mut State) {
    s.menu.bookmark_row = None;
    s.menu.delete_id = None;
    s.menu.open = false;
    s.menu.clock = None;
    s.menu.edit = None;
    s.menu.repeat = None;
    s.menu.note = None;
    s.menu.swallow = true;
    overlay::hide();
}

fn act_on(s: &mut State, act: u32) {
    let page = s.menu.page;
    if page == TAB_CHEATS {
        act_on_cheats(s, act);
        return;
    }
    let list = on_page(s, page);
    let at = s.menu.cursor[page].min(list.len().saturating_sub(1));
    let Some(&o) = list.get(at) else { return };
    s.menu.note = None;
    if let Some(e) = s.menu.edit {
        let n = s.opts[o].def.choices.len() + 1;
        if act & (UP | LEFT) != 0 {
            s.menu.edit = Some((e + n - 1) % n);
        } else if act & (DOWN | RIGHT) != 0 {
            s.menu.edit = Some((e + 1) % n);
        } else if act & CONFIRM != 0 {
            s.menu.edit = None;
            change(s, o, pick(e));
        } else if act & BACK != 0 {
            s.menu.edit = None;
        }
        return;
    }
    if act & UP != 0 {
        s.menu.cursor[page] = (at + list.len() - 1) % list.len();
    } else if act & DOWN != 0 {
        s.menu.cursor[page] = (at + 1) % list.len();
    } else if act & (LEFT | PREV_PAGE) != 0 {
        s.menu.page = (page + page_count() - 1) % page_count();
    } else if act & (RIGHT | NEXT_PAGE) != 0 {
        s.menu.page = (page + 1) % page_count();
    } else if act & CONFIRM != 0 {
        match s.opts[o].def.env.filter(|_| s.opts[o].env.is_some()) {
            Some(var) => {
                s.menu.note = Some(larp_core::i18n::format("menu.note.fixed_by_env", &[&var]));
            }
            None => s.menu.edit = Some(index(s.opts[o].wanted)),
        }
    } else if act & BACK != 0 {
        close(s);
        return;
    }
    keep_cursor_in_view(s);
}

/// The cursor's row stays in view.
fn keep_cursor_in_view(s: &mut State) {
    let page = s.menu.page;
    let at = s.menu.cursor[page];
    let top = &mut s.menu.top[page];
    if at < *top {
        *top = at;
    } else if at >= *top + VISIBLE {
        *top = at + 1 - VISIBLE;
    }
}

/// Cursor positions are rows, never catalog IDs.
fn visible_cheats() -> Vec<usize> {
    larp_game::cheats::ITEMS.iter().enumerate()
        .filter_map(|(id, item)| (item.action != Action::SavePosition || cheats::available(id).is_ok()).then_some(id)).collect()
}

fn act_on_cheats(s: &mut State, act: u32) {
    if let Some(row) = s.menu.bookmark_row { return act_on_bookmarks(s, row, act); }
    let list = visible_cheats();
    let n = list.len();
    let at = s.menu.cursor[TAB_CHEATS].min(n - 1);
    let id = list[at];
    s.menu.note = None;
    if let Some(draft) = &mut s.menu.clock {
        if act & BACK != 0 {
            s.menu.clock = None;
        } else if let ClockPhase::Editing { minute, sampled } = draft.phase {
            let step = if act & LEFT != 0 { -60 } else if act & RIGHT != 0 { 60 }
                else if act & UP != 0 { 1 } else if act & DOWN != 0 { -1 } else { 0 };
            if step != 0 {
                draft.phase = ClockPhase::Editing {
                    minute: (i32::from(minute) + step).rem_euclid(1440) as u16, sampled,
                };
            } else if act & CONFIRM != 0 {
                let pick = ClockPick::preview(minute, sampled).expect("validated clock draft");
                match cheats::request_time(id, draft.generation, pick) {
                    Ok(()) => {
                        s.menu.clock = None;
                        s.menu.note = Some(format!("Queued {:02}:{:02}.", minute / 60, minute % 60));
                    }
                    Err(why) => s.menu.note = Some(why.text().into()),
                }
            }
        }
        return; // Left/Right browse tabs only outside the editor.
    }
    if act & UP != 0 {
        s.menu.cursor[TAB_CHEATS] = (at + n - 1) % n;
    } else if act & DOWN != 0 {
        s.menu.cursor[TAB_CHEATS] = (at + 1) % n;
    } else if act & (LEFT | PREV_PAGE) != 0 {
        s.menu.page = (TAB_CHEATS + page_count() - 1) % page_count();
    } else if act & (RIGHT | NEXT_PAGE) != 0 {
        s.menu.page = (TAB_CHEATS + 1) % page_count();
    } else if act & CONFIRM != 0 {
        if larp_game::cheats::ITEMS[id].action == Action::SavePosition {
            load_book(s);
            s.menu.bookmark_row = Some(0);
        } else if larp_game::cheats::ITEMS[id].action == Action::ClockPicker && cheats::available(id).is_ok() {
            match cheats::sample_clock() {
                Ok(generation) => s.menu.clock = Some(ClockDraft { generation, phase: ClockPhase::Waiting }),
                Err(why) => s.menu.note = Some(why.text().into()),
            }
        } else {
            s.menu.note = Some(cheat_picked(id));
        }
    } else if act & BACK != 0 {
        close(s);
        return;
    }
    keep_cursor_in_view(s);
}

/// Item `at` of the Cheats page picked: queued for the title thread. The
/// line the menu shows for it.
fn cheat_picked(at: usize) -> String {
    let item = &larp_game::cheats::ITEMS[at];
    match crate::hle::cheats::request(at) {
        Ok(()) => {
            println!("settings       menu: cheat {} picked", item.key);
            format!("{}: runs at the title's next update.", item.label)
        }
        Err(why) => why.text().to_owned(),
    }
}

/// The value column of a Cheats row: what Enter does, or why it cannot.
fn cheat_state(at: usize) -> (&'static str, Tone) {
    if larp_game::cheats::ITEMS[at].action == Action::SavePosition { return ("open", Tone::Now); }
    match crate::hle::cheats::available(at) {
        Ok(()) if matches!(larp_game::cheats::ITEMS[at].action, Action::ReadCash) => ("read once", Tone::Now),
        Ok(()) if larp_game::cheats::ITEMS[at].action == Action::ClockPicker => ("choose time", Tone::Now),
        Ok(()) => ("run once", Tone::Now),
        Err(_) => ("not available", Tone::Fixed),
    }
}

/// The menu's title and its tabs, `page` picked.
fn title_row(page: usize) -> Row {
    let mut title = vec![span(1, larp_core::i18n::text("menu.title"), Tone::Heading)];
    let page_names = [
        larp_core::i18n::text("menu.page.picture"),
        larp_core::i18n::text("menu.page.untested"),
        larp_core::i18n::lookup("menu.page.cheats").unwrap_or("Cheats"),
    ];
    let page_names = &page_names[..page_count()];
    let tabs_width: u16 = page_names
        .iter()
        .map(|name| larp_core::i18n::display_width(name) as u16 + 4)
        .sum();
    let mut column = (COLUMNS - 2).saturating_sub(tabs_width);
    for (i, name) in page_names.iter().enumerate() {
        let tone = if i == page { Tone::Value } else { Tone::Dim };
        let text = if i == page {
            format!("[{name}]")
        } else {
            format!(" {name} ")
        };
        let width = larp_core::i18n::display_width(&text) as u16 + 2;
        title.push(span(column, text, tone));
        column += width;
    }
    row(Band::Title, title)
}

/// The Cheats page's panel.
fn cheats_panel(s: &State) -> Panel {
    if let Some(at) = s.menu.bookmark_row { return bookmarks_panel(s, at); }
    let items = larp_game::cheats::ITEMS;
    let list = visible_cheats();
    let at = s.menu.cursor[TAB_CHEATS].min(list.len() - 1);
    let id = list[at];
    let top = s.menu.top[TAB_CHEATS];
    let mut rows = vec![
        title_row(TAB_CHEATS),
        row(
            Band::Plain,
            vec![
                span(1, "Select a row with Enter.", Tone::Dim),
                span(WHEN_AT + 6, format!("{}/{}", at + 1, list.len()), Tone::Dim),
            ],
        ),
        rule(),
    ];
    for slot in 0..VISIBLE {
        let Some(&row_id) = list.get(top + slot) else {
            rows.push(row(Band::Plain, Vec::new()));
            continue;
        };
        let selected = top + slot == at;
        let item = &items[row_id];
        let (value, tone) = cheat_state(row_id);
        rows.push(row(
            if selected { Band::Selected } else { Band::Plain },
            vec![
                span(LABEL_AT, item.label, if selected { Tone::Heading } else { Tone::Text }),
                span(VALUE_AT, value, tone),
            ],
        ));
    }
    rows.push(rule());
    let mut about = wrap(items[id].about, (COLUMNS - 2) as usize);
    about.resize(ABOUT_ROWS, String::new());
    for line in about.into_iter().take(ABOUT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, Tone::Text)]));
    }
    let detail = match (cheats::available(id), s.menu.clock.as_ref().map(|d| d.phase), items[id].action) {
        (Err(why), _, _) => why.text().to_owned(),
        (_, Some(ClockPhase::Waiting), _) => "Waiting for the title clock...".into(),
        (_, Some(ClockPhase::Editing { minute, sampled: (h, m, s), .. }), _) => {
            let pick = ClockPick::preview(minute, (h, m, s)).expect("validated clock draft");
            let day = if pick.next_day { "next day" } else { "same day" };
            format!("Draft {:02}:{:02} ({day}), from {h:02}:{m:02}:{s:02}.", minute / 60, minute % 60)
        }
        (_, None, Action::ClockPicker) => "Enter to choose a time. Earlier times advance the date.".into(),
        _ => "Runs once per press, at the title's next update. Single player only.".into(),
    };
    let mut effect = wrap(&detail, (COLUMNS - 2) as usize);
    effect.resize(EFFECT_ROWS, String::new());
    for line in effect.into_iter().take(EFFECT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, Tone::Now)]));
    }
    rows.push(row(Band::Plain, vec![span(1, s.menu.note.clone().unwrap_or_default(), Tone::Later)]));
    rows.push(rule());
    let hints = if s.menu.clock.is_some() {
        "Left/Right hour  Up/Down minute  Enter set  Esc cancel"
    } else {
        "Up/Down move  Left/Right tab  Enter select  Esc close  F10 hide"
    };
    rows.push(row(Band::Plain, vec![span(1, hints, Tone::Dim)]));
    Panel { columns: COLUMNS, rows }
}

/// The file's value of option `o` becomes `to`: written to the file at
/// once, and given to the title at once or at the next start.
fn change(s: &mut State, o: usize, to: Pick) {
    let opt = &mut s.opts[o];
    if opt.wanted == to {
        return;
    }
    let (was, def) = (opt.text(opt.wanted), opt.def);
    opt.wanted = to;
    let text = to.map_or("default", |i| def.choices[i].text);
    s.file.set(def.key, text, def.page);
    let saved = match save(&s.path, &s.file.text()) {
        Ok(()) => format!("written to {}", s.path.display()),
        Err(e) => format!("not written to {} ({e})", s.path.display()),
    };
    let opt = &mut s.opts[o];
    let when = match opt.when(s.live) {
        w @ (When::Now | When::Reset) if !def.target.in_block() => {
            opt.running = to;
            super::ours(def.target, to.map(|i| def.choices[i].value));
            if w == When::Now { "at once, by the layer" } else { "at the title's frame reset, which the layer asks for" }
                .to_owned()
        }
        w @ (When::Now | When::Reset) => {
            opt.queued = Some(to);
            QUEUED.store(true, std::sync::atomic::Ordering::Release);
            if w == When::Now { "at once" } else { "at once, by the title's frame reset" }.to_owned()
        }
        When::Start(why) => format!("at the next start ({why})"),
    };
    println!(
        "settings       menu: {} {} -> {}, {when}; {saved}",
        def.key,
        was,
        opt.text(to)
    );
}

/// Words / characters of `text` in lines of at most `width` display columns.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    let mut col = 0usize;
    let mut is_first_word = true;
    for word in text.split_whitespace() {
        let word_w = larp_core::i18n::display_width(word);
        let need_space = usize::from(!is_first_word && col > 0);
        if col > 0 && col + need_space + word_w <= width {
            let line = lines.last_mut().expect("one line at least");
            if need_space > 0 {
                line.push(' ');
                col += 1;
            }
            line.push_str(word);
            col += word_w;
        } else if word_w <= width {
            if col > 0 {
                lines.push(String::new());
            }
            let line = lines.last_mut().expect("one line at least");
            line.push_str(word);
            col = word_w;
        } else {
            // Long CJK run or unspaced token: break on char boundaries by display width.
            if col > 0 && need_space > 0 {
                let first_cw = word.chars().next().map_or(1, larp_core::i18n::char_width);
                if col + 1 + first_cw <= width {
                    lines.last_mut().expect("one line at least").push(' ');
                    col += 1;
                } else {
                    lines.push(String::new());
                    col = 0;
                }
            }
            for ch in word.chars() {
                let cw = larp_core::i18n::char_width(ch);
                if col > 0 && col + cw > width {
                    lines.push(String::new());
                    col = 0;
                }
                lines.last_mut().expect("one line at least").push(ch);
                col += cw;
            }
        }
        is_first_word = false;
    }
    lines
}

fn span(column: u16, text: impl Into<String>, tone: Tone) -> Span {
    Span {
        column,
        text: text.into(),
        tone,
    }
}

fn row(band: Band, spans: Vec<Span>) -> Row {
    Row { band, spans }
}

fn rule() -> Row {
    row(Band::Rule, Vec::new())
}

fn when_text(when: When) -> (&'static str, Tone) {
    match when {
        When::Now => (larp_core::i18n::text("menu.when.now"), Tone::Now),
        When::Reset => (larp_core::i18n::text("menu.when.reset"), Tone::Now),
        When::Start(_) => (larp_core::i18n::text("menu.when.start"), Tone::Later),
    }
}

fn setting_label(def: &larp_game::settings::Setting) -> &str {
    let key = format!("setting.{}.label", def.key);
    larp_core::i18n::lookup(&key).unwrap_or(def.label)
}

fn setting_about(def: &larp_game::settings::Setting) -> &str {
    if def.target == super::Target::DarnerMouse { return super::MOUSE_HELP; }
    let key = format!("setting.{}.about", def.key);
    larp_core::i18n::lookup(&key).unwrap_or(def.about)
}

/// The menu's panel as lines of text (its spans in order, joined by two spaces), if it is open:
/// what it shows, for the log and the tests.
pub fn menu_text() -> Option<Vec<String>> {
    let guard = state();
    let s = guard.as_ref().filter(|s| s.menu.open)?;
    Some(
        panel(s)
            .rows
            .iter()
            .map(|r| r.spans.iter().map(|sp| sp.text.as_str()).collect::<Vec<_>>().join("  "))
            .collect(),
    )
}

/// The reader supplied the one sample requested when the editor opened.
pub(crate) fn clock_sampled(generation: u64, now: (i32, i32, i32)) {
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    let Some(draft) = s.menu.clock.as_mut().filter(|d| d.generation == generation && matches!(d.phase, ClockPhase::Waiting)) else { return };
    if ClockPick::preview(0, now).is_some() {
        draft.phase = ClockPhase::Editing { minute: (now.0 * 60 + now.1) as u16, sampled: now };
    } else {
        s.menu.clock = None;
        s.menu.note = Some("The title clock isn't ready.".into());
    }
    show(s);
}

pub(crate) fn world_invalidated(old: u64, dropped: bool) {
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    if s.menu.clock.as_ref().is_some_and(|d| d.generation == old) {
        s.menu.clock = None;
    } else if !dropped || s.menu.clock.is_some() || !s.menu.open || s.menu.page != TAB_CHEATS {
        return;
    }
    s.menu.note = Some("Previous pick discarded: the player or session may have changed.".into());
    show(s);
}

pub(crate) fn script_done(generation: u64, result: cheats::script::Outcome) {
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    if !cheats::generation_current(generation) { return; }
    match result {
        cheats::script::Outcome::Position(p) => bookmarks::position_sampled(s, p),
        cheats::script::Outcome::Note(note) if s.menu.open && s.menu.page == TAB_CHEATS => {
            s.menu.note = Some(note); show(s);
        }
        _ => {}
    }
}

pub(crate) fn clock_moved() {
    let mut guard = state();
    if let Some(s) = guard.as_mut().filter(|s| s.menu.open && s.menu.page == TAB_CHEATS) {
        s.menu.note = Some("Clock not set: the day would differ from the preview.".into());
        show(s);
    }
}

/// The panel for the menu as it stands, shown from the next present.
fn show(s: &State) {
    overlay::show(panel(s));
}

/// The panel for the menu as it stands.
fn panel(s: &State) -> Panel {
    let page = s.menu.page;
    if page == TAB_CHEATS {
        return cheats_panel(s);
    }
    let list = on_page(s, page);
    let at = s.menu.cursor[page].min(list.len().saturating_sub(1));
    let top = s.menu.top[page];
    let mut rows = vec![title_row(page)];
    let about_page = match PAGES[page] {
        Page::Picture => larp_core::i18n::text("menu.page_about.picture"),
        Page::Untested => larp_core::i18n::text("menu.page_about.untested"),
    };
    rows.push(row(
        Band::Plain,
        vec![
            span(1, about_page, Tone::Dim),
            span(WHEN_AT + 6, format!("{}/{}", at + 1, list.len()), Tone::Dim),
        ],
    ));
    rows.push(rule());
    for slot in 0..VISIBLE {
        let Some(&o) = list.get(top + slot) else {
            rows.push(row(Band::Plain, Vec::new()));
            continue;
        };
        let opt = &s.opts[o];
        let selected = top + slot == at;
        let label_tone = if selected { Tone::Heading } else { Tone::Text };
        let mut spans = vec![span(LABEL_AT, setting_label(opt.def), label_tone)];
        match (&opt.env, s.menu.edit.filter(|_| selected)) {
            (Some((text, _)), _) => {
                spans.push(span(VALUE_AT, text.clone(), Tone::Fixed));
                spans.push(span(WHEN_AT, larp_core::i18n::text("menu.when.env"), Tone::Fixed));
            }
            (None, Some(e)) => {
                spans.push(span(
                    VALUE_AT,
                    format!("< {} >", opt.display_text(pick(e))),
                    Tone::Value,
                ));
                let (w, t) = when_text(opt.when(s.live));
                spans.push(span(WHEN_AT, w, t));
            }
            (None, None) => {
                spans.push(span(VALUE_AT, opt.display_text(opt.wanted), Tone::Value));
                let (w, t) = when_text(opt.when(s.live));
                spans.push(span(WHEN_AT, w, t));
            }
        }
        rows.push(row(
            if selected {
                Band::Selected
            } else {
                Band::Plain
            },
            spans,
        ));
    }
    rows.push(rule());
    let selected = list.get(at).map(|&o| &s.opts[o]);
    let mut about = selected.map_or_else(Vec::new, |o| wrap(setting_about(o.def), (COLUMNS - 2) as usize));
    about.resize(ABOUT_ROWS, String::new());
    for line in about.into_iter().take(ABOUT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, Tone::Text)]));
    }
    let (effect, effect_tone, state_line) = match selected {
        Some(o) => match (&o.env, o.def.env) {
            (Some((text, _)), Some(var)) => (
                larp_core::i18n::format("menu.effect.env", &[&var, text]),
                Tone::Fixed,
                String::new(),
            ),
            _ => {
                let when = o.when(s.live);
                let tone = if matches!(when, When::Now | When::Reset) {
                    Tone::Now
                } else {
                    Tone::Later
                };
                let running = if o.wanted != o.running && !matches!(when, When::Now | When::Reset) {
                    larp_core::i18n::format("menu.status.this_run", &[&o.display_text(o.running)])
                } else {
                    super::ours_status(o.def.target)
                };
                (file::when_localized(when), tone, running)
            }
        },
        None => (String::new(), Tone::Dim, String::new()),
    };
    let mut effect = wrap(&effect, (COLUMNS - 2) as usize);
    effect.resize(EFFECT_ROWS, String::new());
    for line in effect.into_iter().take(EFFECT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, effect_tone)]));
    }
    let line = s.menu.note.clone().unwrap_or(state_line);
    rows.push(row(Band::Plain, vec![span(1, line, Tone::Later)]));
    if s.manager.is_none() && selected.is_some_and(|o| o.def.target.in_block()) {
        let last = rows.len() - 1;
        rows[last] = row(
            Band::Plain,
            vec![span(
                1,
                larp_core::i18n::text("menu.status.no_hooks"),
                Tone::Fixed,
            )],
        );
    }
    rows.push(rule());
    let hints = if s.menu.edit.is_some() {
        larp_core::i18n::text("menu.hints.edit")
    } else {
        larp_core::i18n::text("menu.hints.browse")
    };
    rows.push(row(Band::Plain, vec![span(1, hints, Tone::Dim)]));
    Panel {
        columns: COLUMNS,
        rows,
    }
}
