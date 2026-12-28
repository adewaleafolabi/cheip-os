//! Telefono e Messaggi: rubrica, registro, chiamate e SMS via ModemManager.

use crate::controller::{initial, model, push_apps, push_notifs, when, CallState, Shared, State};
use crate::modem;
use crate::store::{number_key, same_number, Contact, Data, Message, Person, PhoneNumber, Store};
use crate::i18n::{tr, trf};
use crate::vcard::{Edit, Wanted};
use crate::with;
use crate::*;
use chrono::{Local, Timelike};
use slint::{ComponentHandle, Model, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;

fn now_ts() -> i64 {
    Local::now().timestamp()
}

fn name_or_number(st: &State, number: &str) -> String {
    st.store.contact_name(number).unwrap_or_else(|| number.to_string())
}

fn number_rows(c: &Person) -> Vec<NumberRow> {
    c.numbers.iter().enumerate().map(|(i, n)| NumberRow { number: n.number.clone().into(), label: n.label.clone().into(), from: i as i32, typed: false }).collect()
}

/// The row of a contact, on its first number
pub fn contact_row(c: &Person) -> ContactRow {
    contact_row_on(c, 0)
}

/// The row of a contact on its `i`th number: what a tap calls or writes to
fn contact_row_on(c: &Person, i: usize) -> ContactRow {
    let n = c.numbers.get(i).or(c.numbers.first());
    ContactRow {
        id: c.id as i32,
        // for the sheet only (`lookup`)
        place: "".into(),
        editable: c.writable,
        name: c.name.into(),
        number: n.map(|n| n.number.clone()).unwrap_or_default().into(),
        label: n.map(|n| n.label.clone()).unwrap_or_default().into(),
        numbers: model(number_rows(c)),
        initial: initial(c.name),
        favorite: c.favorite,
        section: "".into(),
        first: false,
        last: false,
    }
}

fn digits(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_digit()).collect()
}

/// The country code goes in front, unless the number already has one
fn with_prefix(prefix: &str, number: &str) -> String {
    let n: String = number.chars().filter(|c| !c.is_whitespace()).collect();
    if n.is_empty() || n.starts_with('+') || n.starts_with("00") { n } else { format!("{prefix}{n}") }
}

/// The row of a saved contact on this number: the one with this id, or (0:
/// a call, a message) one that has the number. An empty row when it is not
/// there
fn lookup(s: &Store, id: i32, number: &str) -> ContactRow {
    let c = if id == 0 { s.who(number) } else { s.person(id.into()) };
    c.map(|c| {
        let i = c.numbers.iter().position(|n| same_number(&n.number, number)).unwrap_or(0);
        ContactRow { place: place(&s.data, c.book).into(), ..contact_row_on(&c, i) }
    })
    .unwrap_or_default()
}

/// Where a contact can be saved: this phone, then each address book that is
/// shown and can be written
fn books(d: &Data) -> Vec<BookChoice> {
    let on = |id: &str| d.accounts.iter().any(|a| a.id == id && a.contacts);
    let list = d.books.iter().filter(|b| b.shown && b.writable && on(&b.account)).map(|b| book(d, &b.id));
    std::iter::once(book(d, "")).chain(list).collect()
}

/// An address book's name for the person: the server may have none for it
pub fn book_name(name: &str) -> String {
    if name.trim().is_empty() { tr("Contacts") } else { name.into() }
}

/// An address book ("": this phone) as the person knows it
fn book(d: &Data, id: &str) -> BookChoice {
    let Some(b) = d.books.iter().find(|b| b.id == id) else { return BookChoice { name: tr("On this phone").into(), ..Default::default() } };
    BookChoice { id: id.into(), name: book_name(&b.name).into(), account: crate::calview::account_name(d, &b.account).into() }
}

/// The line in the sheet of a contact in this book. Empty without an
/// account that has contacts
fn place(d: &Data, id: &str) -> String {
    if !d.accounts.iter().any(|a| a.contacts) {
        return String::new();
    }
    let b = book(d, id);
    if b.id.is_empty() { b.name.into() } else { trf("Saved in %1", &[&format!("{}  \u{b7}  {}", b.name, b.account)]) }
}

/// The place a new contact starts in: the last one chosen, else the first
/// address book, else this phone
fn new_place(d: &Data) -> String {
    let all = books(d);
    let last = d.prefs.get(LAST_BOOK).filter(|id| all.iter().any(|b| b.id == id.as_str()));
    last.cloned().unwrap_or_else(|| all.get(1).map(|b| b.id.to_string()).unwrap_or_default())
}

/// The choice a new contact starts on (`Data::prefs`)
const LAST_BOOK: &str = "phone_book";

/// The contact in the form as it was when the form opened: what the person
/// changed is told from this, whatever a sync does meanwhile. Empty: a new
/// contact
#[derive(Clone, Debug, Default)]
struct Opened {
    name: String,
    had: Vec<PhoneNumber>,
    book: String,
    /// The address book chosen went away, and the form fell back to this
    /// phone: not what the person chose
    fell: bool,
}

thread_local! {
    static OPENED: RefCell<Opened> = RefCell::default();
}

impl Opened {
    fn of(c: &Person) -> Self {
        Opened { name: c.name.into(), had: c.numbers.to_vec(), book: c.book.into(), fell: false }
    }

    /// The choice in "Saved in" while the form is open: `picked`, or this
    /// phone when it is not one of `all` any more
    fn still(&mut self, picked: &str, all: &[BookChoice]) -> String {
        if all.iter().any(|b| b.id == picked) {
            return picked.into();
        }
        self.fell = true;
        String::new()
    }

    /// The person picked a place, this phone too
    fn chosen(&mut self) {
        self.fell = false;
    }

    fn at(&self, r: &NumberRow) -> Option<(usize, &PhoneNumber)> {
        let i = usize::try_from(r.from).ok()?;
        Some((i, self.had.get(i)?))
    }

    /// Is `number`, now in this row, one the person wrote? One changed and
    /// put back is as it was
    fn typed(&self, r: &NumberRow, number: &str) -> bool {
        match self.at(r) {
            Some((_, had)) => had.number != number,
            None => r.typed || r.number != number,
        }
    }

    /// Where each number the contact had is in `now`, the numbers it has
    /// now: a sync may have added some, or put them in another order
    fn places(&self, now: &[PhoneNumber]) -> Vec<Option<usize>> {
        let mut at = vec![None; self.had.len()];
        // the most alike first; the server may only write it another way
        let same: [fn(&PhoneNumber, &PhoneNumber) -> bool; 3] = [|a, b| a == b, |a, b| a.number == b.number, |a, b| same_number(&a.number, &b.number)];
        for same in same {
            for i in 0..at.len() {
                if at[i].is_none() {
                    at[i] = (0..now.len()).find(|j| !at.contains(&Some(*j)) && same(&self.had[i], &now[*j]));
                }
            }
        }
        at
    }

    /// The form as a change to the contact as it is now (`name`, `now`; both
    /// empty for a new one). Only what the person changed is changed: the
    /// rest is as a sync left it, and what it added stays
    fn change(&self, now_name: &str, now: &[PhoneNumber], name: &str, rows: &[NumberRow], prefix: &str) -> Edit {
        let places = self.places(now);
        let mut added: Vec<usize> = (0..now.len()).filter(|j| !places.contains(&Some(*j))).collect();
        let (mut numbers, mut gone) = (Vec::new(), Vec::new());
        for r in rows.iter().filter(|r| !r.number.trim().is_empty()) {
            let number = if r.typed { with_prefix(prefix, &r.number) } else { r.number.to_string() };
            let mut w = Wanted { number, label: r.label.to_string(), from: None };
            match self.at(r) {
                Some((i, had)) => {
                    let relabelled = had.label != w.label;
                    match places[i] {
                        Some(j) => {
                            w.from = Some(j);
                            if !r.typed {
                                w.number = now[j].number.clone();
                            }
                            if !relabelled {
                                w.label = now[j].label.clone();
                            }
                        }
                        // deleted or changed on the server, not here
                        None if !r.typed && !relabelled => {
                            gone.push(w);
                            continue;
                        }
                        None => {}
                    }
                }
                // the same number was added on the server too
                None => w.from = added.iter().position(|j| same_number(&now[*j].number, &w.number)).map(|k| added.remove(k)),
            }
            numbers.push(w);
        }
        numbers.extend(added.into_iter().map(|j| Wanted { number: now[j].number.clone(), label: now[j].label.clone(), from: Some(j) }));
        // none left: those in the form are what the person sees and saves
        if numbers.is_empty() {
            numbers = gone;
        }
        // in the order of the card, the new ones last: a card that is
        // changed cannot get another order (`vcard::patch`)
        numbers.sort_by_key(|w| w.from.unwrap_or(usize::MAX));
        let name = if name.trim() == self.name { now_name } else { name.trim() };
        Edit { name: name.into(), numbers }
    }
}

/// What became of the form
#[derive(Debug, PartialEq)]
enum Saved {
    /// The contact's id
    Yes(i64),
    /// On this phone: the address book chosen cannot be used any more
    Kept(i64),
    /// No name or no number
    Empty,
    /// The contact left the phone while the form was open
    Gone,
    /// Its address book is read only by now
    Locked,
}

/// Saves the contact form (`id` 0: a new contact). `book`: the choice in
/// "Saved in". But for `Yes` and `Kept` nothing changed. The caller saves
fn save_form(s: &mut Store, was: &Opened, id: i32, name: &str, rows: &[NumberRow], prefix: &str, book: &str) -> Saved {
    let id = i64::from(id);
    let (want, to) = if id == 0 {
        (was.change("", &[], name, rows, prefix), book)
    } else {
        let Some(c) = s.person(id) else { return Saved::Gone };
        if !c.writable {
            return Saved::Locked;
        }
        // one that was in a book when the form opened had no choice
        let to = if was.book.is_empty() && c.book.is_empty() { book } else { "" };
        (was.change(c.name, c.numbers, name, rows, prefix), to)
    };
    // without an account there was no choice to remember
    let choice = id == 0 && books(&s.data).len() > 1 && !(was.fell && to.is_empty());
    if let Some(id) = s.save_person(id, to, want.clone()) {
        if choice {
            s.data.prefs.insert(LAST_BOOK.into(), to.into());
        }
        return Saved::Yes(id);
    }
    let kept = if to.is_empty() { None } else { s.save_person(id, "", want) };
    kept.map_or(Saved::Empty, Saved::Kept)
}

/// Opens the form on a contact (0: a new one, with this number)
fn start_form(ui: &AppWindow, s: &Store, id: i32, number: &str) {
    let c = s.person(id.into());
    ui.global::<Phone>().set_sheet_open(false);
    if id != 0 && c.is_none() {
        return;
    }
    OPENED.with(|o| *o.borrow_mut() = c.as_ref().map(Opened::of).unwrap_or_default());
    let rows = match &c {
        Some(c) => number_rows(c),
        None => vec![first_row(number)],
    };
    show_form(ui, s, id, c.map_or("", |c| c.name), rows);
}

/// The row a new contact starts with: `number` as a call, a message or the
/// keypad gave it. It gets the country code like one written by hand: calls
/// come with it. Short numbers and codes work only as they are
fn first_row(number: &str) -> NumberRow {
    let typed = digits(number).len() >= 7 && !number.contains(['*', '#']);
    NumberRow { number: number.into(), label: "mobile".into(), from: -1, typed }
}

fn show_form(ui: &AppWindow, s: &Store, id: i32, name: &str, rows: Vec<NumberRow>) {
    let p = ui.global::<Phone>();
    if id == 0 {
        OPENED.with(|o| *o.borrow_mut() = Opened::default());
    }
    p.set_form_id(id);
    p.set_form_name(name.into());
    set_form(ui, rows);
    let start = if id == 0 { new_place(&s.data) } else { OPENED.with(|o| o.borrow().book.clone()) };
    p.set_form_book(BookChoice { id: start.into(), ..Default::default() });
    p.set_country_picking(false);
    p.set_book_choosing(false);
    p.set_adding(true);
    push_form(ui, s);
}

/// "Saved in" of the open form, and its choices: a sync or Settings may
/// have changed them
fn push_form(ui: &AppWindow, s: &Store) {
    let p = ui.global::<Phone>();
    if !p.get_adding() {
        return;
    }
    let all = books(&s.data);
    let mut picked = p.get_form_book().id;
    let own = OPENED.with(|o| {
        let mut o = o.borrow_mut();
        if let Some(c) = s.person(p.get_form_id().into()).filter(|c| c.book != o.book) {
            // back on the phone: the server refused it, or its account went
            o.book = c.book.into();
            picked = c.book.into();
        }
        o.book.clone()
    });
    let movable = own.is_empty() && all.len() > 1;
    if own.is_empty() {
        picked = OPENED.with(|o| o.borrow_mut().still(&picked, &all)).into();
    }
    p.set_form_place(!own.is_empty() || movable);
    p.set_form_movable(movable);
    if !movable {
        p.set_book_choosing(false);
    }
    let now = book(&s.data, &picked);
    // its account just went, and the contact with it: Save tells
    if own.is_empty() || !now.id.is_empty() {
        p.set_form_book(now);
    }
    if !p.get_form_books().iter().eq(all.iter().cloned()) {
        p.set_form_books(model(all));
    }
}

/// The open sheet shows its contact as it is now, or closes when that is gone
fn push_sheet(ui: &AppWindow, s: &Store) {
    let p = ui.global::<Phone>();
    let old = p.get_sheet();
    if !p.get_sheet_open() || old.id == 0 {
        return;
    }
    let now = lookup(s, old.id, &old.number);
    if now.id == 0 {
        p.set_sheet_open(false);
    } else if !same_row(&now, &old) {
        p.set_sheet_blocked(s.is_blocked(&now.number));
        p.set_sheet(now);
    }
}

/// Two models of numbers are never equal, only what is in them
fn same_row(a: &ContactRow, b: &ContactRow) -> bool {
    a.numbers.iter().eq(b.numbers.iter()) && ContactRow { numbers: b.numbers.clone(), ..a.clone() } == *b
}

/// The numbers being typed in the contact form
fn set_form(ui: &AppWindow, rows: Vec<NumberRow>) {
    ui.global::<Phone>().set_form_nums(model(rows));
}

/// Sets the group header and the rounded ends of each group
fn group<T>(rows: &mut [T], key: impl Fn(&T) -> String, mut set: impl FnMut(&mut T, String, bool, bool)) {
    let keys: Vec<String> = rows.iter().map(&key).collect();
    for (i, r) in rows.iter_mut().enumerate() {
        let first = i == 0 || keys[i - 1] != keys[i];
        let last = i + 1 == keys.len() || keys[i + 1] != keys[i];
        set(r, if first { keys[i].clone() } else { String::new() }, first, last);
    }
}

/// Favorites first, then A to Z with a letter header per group
pub fn contact_rows(st: &State) -> Vec<ContactRow> {
    let mut list: Vec<Person> = st.store.people().collect();
    list.sort_by_cached_key(|c| (!c.favorite, c.name.to_lowercase(), c.id));
    let mut rows: Vec<(bool, ContactRow)> = list.into_iter().map(|c| (c.favorite, contact_row(&c))).collect();
    group(
        &mut rows,
        |(fav, r)| if *fav { "Favorites".to_string() } else { initial(&r.name).to_string() },
        |(_, r), section, first, last| {
            r.section = section.into();
            r.first = first;
            r.last = last;
        },
    );
    rows.into_iter().map(|(_, r)| r).collect()
}

/// Brings the list on the screen to `rows` row by row: the ones that did not
/// change stay where the person sees them. Gives how many rows came and went,
/// nothing when there are too many: each one moves all the rows after it
fn renew(list: &VecModel<ContactRow>, rows: &[ContactRow]) -> Option<usize> {
    const MOST: usize = 200;
    let mut moved = 0;
    // the rows not in their place yet
    let mut left: HashSet<i32> = rows.iter().map(|r| r.id).collect();
    for (i, row) in rows.iter().enumerate() {
        loop {
            if moved > MOST {
                return None;
            }
            match list.row_data(i) {
                Some(old) if old.id == row.id => {
                    if !same_row(&old, row) {
                        list.set_row_data(i, row.clone());
                    }
                    break;
                }
                // gone, or it goes further down
                Some(old) if !left.contains(&old.id) || list.row_data(i + 1).is_some_and(|next| next.id == row.id) => {
                    list.remove(i);
                    moved += 1;
                }
                _ => {
                    list.insert(i, row.clone());
                    moved += 1;
                    break;
                }
            }
        }
        left.remove(&row.id);
    }
    while list.row_count() > rows.len() {
        if moved > MOST {
            return None;
        }
        list.remove(list.row_count() - 1);
        moved += 1;
    }
    Some(moved)
}

fn day_label(ts: i64, today: chrono::NaiveDate) -> String {
    let Some(t) = chrono::DateTime::from_timestamp(ts, 0).map(|d| d.with_timezone(&Local).date_naive()) else { return String::new() };
    match (today - t).num_days() {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        2..=6 => t.format("%A").to_string(),
        _ => t.format("%a, %b %-d").to_string(),
    }
}

fn call_detail(dir: &str, secs: i64) -> String {
    let len = if secs >= 60 { format!("{} min", secs / 60) } else if secs > 0 { format!("{secs} s") } else { String::new() };
    let what = match dir {
        "missed" => crate::i18n::tr("Missed"),
        "blocked" => crate::i18n::tr("Blocked"),
        "in" => crate::i18n::tr("Incoming"),
        _ => crate::i18n::tr("Outgoing"),
    };
    if len.is_empty() || dir == "missed" || dir == "blocked" { what } else { format!("{what} \u{b7} {len}") }
}

/// Letters to keypad digits (T9): "Anna" is 2662
fn t9(name: &str) -> String {
    name.to_lowercase()
        .chars()
        .map(|c| match c {
            'a'..='c' => '2',
            'd'..='f' => '3',
            'g'..='i' => '4',
            'j'..='l' => '5',
            'm'..='o' => '6',
            'p'..='s' => '7',
            't'..='v' => '8',
            'w'..='z' => '9',
            ' ' => ' ',
            _ => '1',
        })
        .collect()
}

/// Contacts for the digits on the keypad: in the number, or a word of the name in T9
pub fn dial_matches(st: &State, dial: &str) -> Vec<ContactRow> {
    let typed = digits(dial);
    if typed.is_empty() {
        return vec![];
    }
    // the row is on the number that matched (the first one for a name match)
    let mut v: Vec<ContactRow> = st
        .store
        .people()
        .filter_map(|c| match c.numbers.iter().position(|n| digits(&n.number).contains(&typed)) {
            Some(i) => Some(contact_row_on(&c, i)),
            None if t9(c.name).split(' ').any(|w| w.starts_with(&typed)) => Some(contact_row(&c)),
            None => None,
        })
        .collect();
    v.sort_by(|a, b| b.favorite.cmp(&a.favorite).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    v
}

thread_local! {
    /// What the Phone app shows is older than the data
    static OLD: Cell<bool> = const { Cell::new(true) };
}

/// The Phone app shows what changed. While it is not on the screen that
/// waits until it is (`Phone.opened`): there can be thousands of contacts,
/// and a sync comes often
pub fn push_phone(ui: &AppWindow, st: &State) {
    ui.global::<Phone>().set_modem_ok(st.modem_ok);
    let sh = ui.global::<Shell>();
    let seen = sh.get_app_open() && sh.get_app_id() == "phone" && !sh.get_screen_off();
    OLD.set(!seen);
    if seen {
        fill_phone(ui, st);
    }
}

/// The Phone app is on the screen
fn phone_opened(ui: &AppWindow, st: &Shared) {
    if !OLD.get() {
        return;
    }
    let Ok(s) = st.try_borrow() else {
        let (ui, st) = (ui.as_weak(), st.clone());
        slint::Timer::single_shot(std::time::Duration::ZERO, move || {
            if let Some(ui) = ui.upgrade() {
                phone_opened(&ui, &st);
            }
        });
        return;
    };
    push_phone(ui, &s);
}

fn fill_phone(ui: &AppWindow, st: &State) {
    let now = Local::now().naive_local();
    let p = ui.global::<Phone>();
    let rows = contact_rows(st);
    // the same list stays, and only what changed moves: during a sync this
    // comes often, the person may be far down the list or have a finger on a row
    let list = p.get_contacts();
    if list.as_any().downcast_ref::<VecModel<ContactRow>>().and_then(|l| renew(l, &rows)).is_none() {
        p.set_contacts(model(rows));
    }
    push_sheet(ui, &st.store);
    push_form(ui, &st.store);
    let names = st.store.names_of(st.store.data.calls.iter().map(|c| c.number.as_str()));
    let mut calls: Vec<(String, CallRow)> = st
        .store
        .data
        .calls
        .iter()
        .map(|c| {
            let known = number_key(&c.number).and_then(|k| names.get(&k).copied());
            let name = known.unwrap_or(&c.number);
            (
                day_label(c.ts, now.date()),
                CallRow {
                    initial: initial(name),
                    name: name.into(),
                    number: c.number.clone().into(),
                    // the day is the group header: the row shows the time
                    when: chrono::DateTime::from_timestamp(c.ts, 0)
                        .map(|d| d.with_timezone(&Local).format("%H:%M").to_string())
                        .unwrap_or_default()
                        .into(),
                    dir: c.dir.clone().into(),
                    day: "".into(),
                    detail: call_detail(&c.dir, c.secs).into(),
                    first: false,
                    last: false,
                    known: known.is_some(),
                },
            )
        })
        .collect();
    group(&mut calls, |(d, _)| d.clone(), |(_, r), day, first, last| {
        r.day = day.into();
        r.first = first;
        r.last = last;
    });
    p.set_recents(model(calls.into_iter().map(|(_, r)| r).collect()));
    let dial = p.get_dial();
    p.set_matches(model(dial_matches(st, &dial)));
}

pub fn push_threads(ui: &AppWindow, st: &State) {
    let m = ui.global::<Msg>();
    m.set_modem_ok(st.modem_ok);
    m.set_threads(model(thread_rows(st, &m.get_query(), Local::now().naive_local())));
    push_sel(ui, st);
}

/// The conversations that have `query` in the name, the number or a text.
/// What is looked up is looked up once for all of them: there can be
/// thousands of contacts and messages
fn thread_rows(st: &State, query: &str, now: chrono::NaiveDateTime) -> Vec<ThreadRow> {
    let q = query.trim().to_lowercase();
    let typed = digits(&q);
    let threads = st.store.threads();
    let names = st.store.names_of(threads.iter().map(|t| t.0.as_str()));
    let picked: HashSet<_> = st.msg_sel.iter().filter_map(|n| number_key(n)).collect();
    let said: HashSet<_> = st.store.data.messages.iter().filter(|x| !q.is_empty() && x.text.to_lowercase().contains(&q)).filter_map(|x| number_key(&x.number)).collect();
    threads
        .into_iter()
        .filter_map(|(number, last, unread)| {
            let key = number_key(&number);
            let is_in = |set: &HashSet<_>| key.as_ref().is_some_and(|k| set.contains(k));
            let name = key.as_ref().and_then(|k| names.get(k).copied()).unwrap_or(&number);
            let hit = q.is_empty() || name.to_lowercase().contains(&q) || (!typed.is_empty() && digits(&number).contains(&typed)) || is_in(&said);
            hit.then(|| ThreadRow {
                initial: initial(name),
                name: name.into(),
                number: number.as_str().into(),
                last: one_line(&if last.state == "failed" { format!("Not sent: {}", last.text) } else if last.outgoing { format!("You: {}", last.text) } else { last.text }).into(),
                when: when(last.ts, now).into(),
                unread: unread as i32,
                selected: is_in(&picked),
            })
        })
        .collect()
}

/// A text as one line for the list of conversations: operators send texts
/// with line breaks, and the second line came out under its row
fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// How many are ticked, and the name when it is one conversation
fn push_sel(ui: &AppWindow, st: &State) {
    let m = ui.global::<Msg>();
    m.set_sel_threads(st.msg_sel.len() as i32);
    m.set_sel_msgs(st.msg_pick.len() as i32);
    m.set_sel_name(match st.msg_sel.as_slice() {
        [one] => name_or_number(st, one).into(),
        _ => "".into(),
    });
}

fn conversation_sorted(st: &State) -> Vec<Message> {
    let mut msgs: Vec<Message> =
        st.store.data.messages.iter().filter(|x| crate::store::same_number(&x.number, &st.open_thread)).cloned().collect();
    msgs.sort_by_key(|x| x.ts);
    msgs
}

pub fn push_conversation(ui: &AppWindow, st: &State) {
    let now = Local::now().naive_local();
    let m = ui.global::<Msg>();
    m.set_open_number(st.open_thread.clone().into());
    m.set_open_name(name_or_number(st, &st.open_thread).into());
    m.set_open_known(st.store.contact_name(&st.open_thread).is_some());
    m.set_open_blocked(!st.open_thread.is_empty() && st.store.is_blocked(&st.open_thread));
    m.set_open_initial(initial(&name_or_number(st, &st.open_thread)));
    let msgs = conversation_sorted(st);
    let local = |ts: i64| chrono::DateTime::from_timestamp(ts, 0).map(|d| d.with_timezone(&Local).naive_local());
    let mut prev_day = String::new();
    let n = msgs.len();
    let rows: Vec<Bubble> = msgs
        .iter()
        .enumerate()
        .map(|(i, x)| {
            let day = day_label(x.ts, now.date());
            let sep = if day != prev_day { day.clone() } else { String::new() };
            prev_day = day;
            // consecutive bubbles from the same side within 5 minutes form a group
            let next_same = msgs.get(i + 1).is_some_and(|y| y.outgoing == x.outgoing && y.ts - x.ts < 300 && day_label(y.ts, now.date()) == prev_day);
            let time = local(x.ts).map(|t| format!("{:02}:{:02}", t.hour(), t.minute())).unwrap_or_default();
            let state = match (x.outgoing, x.state.as_str()) {
                (true, "sending") => "Sending\u{2026}",
                (true, "failed") => "Not sent. Tap to try again",
                (true, _) if i + 1 == n => "Sent",
                _ => "",
            };
            Bubble {
                text: x.text.clone().into(),
                when: time.into(),
                out: x.outgoing,
                day: sep.into(),
                state: state.into(),
                failed: x.state == "failed",
                tail: !next_same,
                idx: i as i32,
                selected: st.msg_pick.contains(x),
            }
        })
        .collect();
    m.set_messages(model(rows));
    push_sel(ui, st);
}

pub fn push(ui: &AppWindow, st: &State) {
    push_phone(ui, st);
    push_threads(ui, st);
    push_conversation(ui, st);
    ui.global::<Msg>().set_status(
        (if st.modem_ok || !st.live { "" } else { crate::system::dev_str("The modem on this phone is not active yet. Texts will arrive once it is.") }).into(),
    );
}

fn show_call(ui: &AppWindow, st: &mut State) {
    let ringing_now = st.call.as_ref().map(|c| c.incoming && c.answered_at.is_none()).unwrap_or(false);
    if ringing_now {
        crate::controller::start_ring(st);
    } else {
        crate::controller::stop_ring(st);
    }
    let p = ui.global::<Phone>();
    // call audio from the moment we dial or answer (the ringback tone of an
    // outgoing call comes from the network, through the same path)
    if st.live && st.call.is_some() && !ringing_now && !st.voice_on {
        st.voice_on = true;
        let speaker = p.get_call_speaker();
        std::thread::spawn(move || crate::voice::start(speaker));
    }
    match &st.call {
        Some(c) => {
            let name = name_or_number(st, &c.number);
            p.set_call_initial(initial(&name));
            p.set_call_name(name.into());
            p.set_call_number(c.number.clone().into());
            let ringing = c.incoming && c.answered_at.is_none();
            p.set_incoming(ringing);
            p.set_in_call(!ringing);
            match c.answered_at {
                Some(t) => {
                    let secs = (now_ts() - t).max(0);
                    p.set_call_time(format!("{:02}:{:02}", secs / 60, secs % 60).into());
                }
                None => p.set_call_time("".into()),
            }
            if !st.modem_ok && st.live {
                p.set_call_state("Modem not available".into());
            } else if c.answered_at.is_none() && !c.incoming {
                p.set_call_state("Calling…".into());
            }
        }
        None => {
            p.set_incoming(false);
            p.set_in_call(false);
        }
    }
}

/// Fine chiamata: registro, eventuale notifica di chiamata persa
fn end_call(ui: &AppWindow, st: &mut State) {
    let Some(c) = st.call.take() else { return };
    if st.voice_on {
        st.voice_on = false;
        std::thread::spawn(crate::voice::stop);
    }
    let p = ui.global::<Phone>();
    p.set_call_pad(false);
    p.set_call_tones("".into());
    if p.get_call_muted() && st.live {
        std::thread::spawn(|| modem::set_mic_mute(false));
    }
    if p.get_call_speaker() && st.live {
        std::thread::spawn(|| modem::set_speaker(false));
    }
    p.set_call_muted(false);
    p.set_call_speaker(false);
    p.set_call_held(false);
    if !c.number.is_empty() && (st.modem_ok || !st.live) {
        let (dir, secs) = match (c.incoming, c.answered_at) {
            (true, None) => ("missed", 0),
            (true, Some(t)) => ("in", now_ts() - t),
            (false, Some(t)) => ("out", now_ts() - t),
            (false, None) => ("out", 0),
        };
        st.store.log_call(&c.number, c.started_at, dir, secs);
        st.store.save();
        if dir == "missed" {
            st.missed += 1;
            let who = name_or_number(st, &c.number);
            crate::controller::post(ui, st, "phone", "Missed call", &who, crate::feedback::Sound::Notification);
        }
    }
    show_call(ui, st);
    push_phone(ui, st);
}

fn store_incoming(ui: &AppWindow, st: &mut State, list: Vec<modem::Sms>) {
    let mut fresh = 0;
    for sms in list {
        let ts = chrono::DateTime::parse_from_rfc3339(&sms.timestamp).map(|d| d.timestamp()).unwrap_or_else(|_| now_ts());
        let is_open = crate::store::same_number(&sms.number, &st.open_thread);
        let blocked = st.store.is_blocked(&sms.number);
        let added = st.store.add_message(Message { number: sms.number.clone(), text: sms.text.clone(), ts, outgoing: false, read: is_open, ..Default::default() });
        if added && !blocked {
            fresh += 1;
            let who = name_or_number(st, &sms.number);
            crate::controller::post(ui, st, "messages", &who, &sms.text, crate::feedback::Sound::Message);
        }
        // Salvato in locale: lo togliamo dalla SIM/modem che ha poco spazio
        modem::delete_sms(&sms.path);
        if added && blocked {
            st.store.save();
        }
    }
    if fresh > 0 {
        st.store.save();
        push_threads(ui, st);
        push_conversation(ui, st);
        push_notifs(ui, st);
        push_apps(ui, st);
    }
}

/// Demo: chiamata in arrivo finta
pub fn simulate_incoming(ui: &AppWindow, st: &mut State, number: &str) {
    if st.call.is_some() {
        return;
    }
    if st.store.is_blocked(number) {
        log_blocked(ui, st, number);
        return;
    }
    st.call = Some(CallState { number: number.into(), incoming: true, started_at: now_ts(), ..Default::default() });
    show_call(ui, st);
}

/// A call from a blocked number: never rings, only a line in Recents
fn log_blocked(ui: &AppWindow, st: &mut State, number: &str) {
    st.store.log_call(number, now_ts(), "blocked", 0);
    st.store.save();
    push_phone(ui, st);
}

/// Demo: SMS in arrivo finto
pub fn simulate_message(ui: &AppWindow, st: &mut State, number: &str, text: &str) {
    let is_open = crate::store::same_number(number, &st.open_thread);
    st.store.add_message(Message { number: number.into(), text: text.into(), ts: now_ts(), outgoing: false, read: is_open, ..Default::default() });
    if st.store.is_blocked(number) {
        return;
    }
    let who = name_or_number(st, number);
    push_threads(ui, st);
    push_conversation(ui, st);
    crate::controller::post(ui, st, "messages", &who, text, crate::feedback::Sound::Message);
}

/// Country calling codes for the new-contact picker
const COUNTRIES: &[(&str, &str, &str)] = &[
    ("IT", "Italy", "+39"), ("FR", "France", "+33"), ("DE", "Germany", "+49"), ("ES", "Spain", "+34"),
    ("PT", "Portugal", "+351"), ("GB", "United Kingdom", "+44"), ("IE", "Ireland", "+353"), ("CH", "Switzerland", "+41"),
    ("AT", "Austria", "+43"), ("BE", "Belgium", "+32"), ("NL", "Netherlands", "+31"), ("LU", "Luxembourg", "+352"),
    ("DK", "Denmark", "+45"), ("SE", "Sweden", "+46"), ("NO", "Norway", "+47"), ("FI", "Finland", "+358"),
    ("PL", "Poland", "+48"), ("CZ", "Czechia", "+420"), ("SK", "Slovakia", "+421"), ("HU", "Hungary", "+36"),
    ("RO", "Romania", "+40"), ("BG", "Bulgaria", "+359"), ("GR", "Greece", "+30"), ("HR", "Croatia", "+385"),
    ("SI", "Slovenia", "+386"), ("RS", "Serbia", "+381"), ("AL", "Albania", "+355"), ("MT", "Malta", "+356"),
    ("SM", "San Marino", "+378"), ("VA", "Vatican City", "+39"), ("MC", "Monaco", "+377"), ("UA", "Ukraine", "+380"),
    ("MD", "Moldova", "+373"), ("RU", "Russia", "+7"), ("TR", "Turkey", "+90"), ("TN", "Tunisia", "+216"),
    ("MA", "Morocco", "+212"), ("DZ", "Algeria", "+213"), ("LY", "Libya", "+218"), ("EG", "Egypt", "+20"),
    ("SN", "Senegal", "+221"), ("NG", "Nigeria", "+234"), ("GH", "Ghana", "+233"), ("ZA", "South Africa", "+27"),
    ("US", "United States", "+1"), ("CA", "Canada", "+1"), ("MX", "Mexico", "+52"), ("BR", "Brazil", "+55"),
    ("AR", "Argentina", "+54"), ("CO", "Colombia", "+57"), ("PE", "Peru", "+51"), ("CL", "Chile", "+56"),
    ("CN", "China", "+86"), ("IN", "India", "+91"), ("PK", "Pakistan", "+92"), ("BD", "Bangladesh", "+880"),
    ("LK", "Sri Lanka", "+94"), ("PH", "Philippines", "+63"), ("JP", "Japan", "+81"), ("KR", "South Korea", "+82"),
    ("AU", "Australia", "+61"), ("NZ", "New Zealand", "+64"), ("AE", "United Arab Emirates", "+971"), ("SA", "Saudi Arabia", "+966"),
    ("IL", "Israel", "+972"), ("LB", "Lebanon", "+961"), ("JO", "Jordan", "+962"), ("IR", "Iran", "+98"),
];

fn push_countries(ui: &AppWindow, q: &str) {
    let q = q.trim().to_lowercase();
    let v: Vec<crate::CountryRow> = COUNTRIES
        .iter()
        .filter(|(cc, n, d)| q.is_empty() || n.to_lowercase().contains(&q) || cc.to_lowercase() == q || d.contains(q.trim_start_matches('+')))
        .map(|(cc, n, d)| crate::CountryRow { cc: (*cc).into(), name: (*n).into(), dial: (*d).into() })
        .collect();
    ui.global::<Phone>().set_countries(crate::controller::model(v));
}

pub fn wire(ui: &AppWindow, st: &Shared) {
    let p = ui.global::<Phone>();
    push_countries(ui, "");
    {
        let w = ui.as_weak();
        p.on_country_search(move |q| {
            if let Some(ui) = w.upgrade() {
                push_countries(&ui, &q);
            }
        });
    }
    {
        let st = st.clone();
        p.on_lookup(move |id, number| {
            let Ok(s) = st.try_borrow() else { return ContactRow::default() };
            lookup(&s.store, id, &number)
        });
    }
    {
        let (w, st) = (ui.as_weak(), st.clone());
        p.on_opened(move || {
            if let Some(ui) = w.upgrade() {
                phone_opened(&ui, &st);
            }
        });
    }
    p.on_contacts_open(|| {
        // not while the page comes in
        slint::Timer::single_shot(std::time::Duration::from_millis(900), || {
            let Some(st) = crate::controller::shared() else { return };
            if st.try_borrow().is_ok_and(|s| s.live) {
                crate::ctl_caldav::sync_contacts(&st, crate::ctl_caldav::CONTACTS_OPEN);
            }
        });
    });
    // The form opens: the numbers of the contact being edited, or one row
    // (empty, or the number it was opened from)
    p.on_form_start(with!(ui, st, |ui, s, id, number| {
        start_form(&ui, &s.store, id, &number);
    }));
    p.on_form_book_chosen(|| OPENED.with(|o| o.borrow_mut().chosen()));
    p.on_form_add(with!(ui, st, |ui, _s| {
        let mut rows: Vec<NumberRow> = ui.global::<Phone>().get_form_nums().iter().collect();
        // a new row gets the next kind not used yet: home after mobile, then work
        let label = ["mobile", "home", "work", "other"].into_iter().find(|l| !rows.iter().any(|r| r.label == *l)).unwrap_or("other");
        rows.push(NumberRow { number: "".into(), label: label.into(), from: -1, typed: false });
        set_form(&ui, rows);
    }));
    p.on_form_set(with!(ui, st, |ui, _s, i, label, number| {
        let m = ui.global::<Phone>().get_form_nums();
        if let Some(r) = usize::try_from(i).ok().and_then(|i| m.row_data(i)) {
            let typed = OPENED.with(|o| o.borrow().typed(&r, &number));
            m.set_row_data(i as usize, NumberRow { number, label, typed, ..r });
        }
    }));
    p.on_form_remove(with!(ui, st, |ui, _s, i| {
        let mut rows: Vec<NumberRow> = ui.global::<Phone>().get_form_nums().iter().collect();
        if i >= 0 && (i as usize) < rows.len() && rows.len() > 1 {
            rows.remove(i as usize);
            set_form(&ui, rows);
        }
    }));
    let (w, shared) = (ui.as_weak(), st.clone());
    p.on_save_contact(move |id, name| {
        let Some(ui) = w.upgrade() else { return false };
        let Ok(mut s) = shared.try_borrow_mut() else { return false };
        let phone = ui.global::<Phone>();
        let rows: Vec<NumberRow> = phone.get_form_nums().iter().collect();
        let was = OPENED.with(|o| o.borrow().clone());
        let saved = save_form(&mut s.store, &was, id, &name, &rows, &phone.get_prefix(), &phone.get_form_book().id);
        let id = match saved {
            Saved::Yes(id) => id,
            Saved::Kept(id) => {
                crate::controller::toast(&ui, "This address book cannot be changed any more. The contact is kept on this phone");
                id
            }
            Saved::Empty => return false,
            Saved::Locked => {
                crate::controller::toast(&ui, "This address book cannot be changed any more");
                return false;
            }
            Saved::Gone => {
                // what was typed stays, as a new contact if they want it
                show_form(&ui, &s.store, 0, &name, rows.into_iter().map(|r| NumberRow { from: -1, ..r }).collect());
                crate::controller::toast(&ui, "This contact is no longer there. Save again to add it as a new one");
                return false;
            }
        };
        s.store.save();
        push_phone(&ui, &s);
        push_threads(&ui, &s);
        let up = s.live && s.store.data.card_changes.iter().any(|c| c.contact == id);
        drop(s);
        if up {
            crate::ctl_caldav::contacts_changed(&shared);
        }
        true
    });
    p.on_import_contacts(move || {
        let Some(ui) = crate::controller::ui_handle() else { return };
        crate::ctl_pick::ask(&ui, &crate::i18n::tr("Import contacts"), false, false, "Downloads", |files| {
            if let Some(path) = files.and_then(|f| f.into_iter().next()) {
                import_vcf(std::path::PathBuf::from(path));
            }
        });
    });
    p.on_export_contacts(with!(ui, st, |ui, s| {
        let list: Vec<Contact> = s.store.people().map(|c| Contact::new(c.name, c.numbers.to_vec())).collect();
        if list.is_empty() {
            crate::controller::toast(&ui, "No contacts to export");
            return;
        }
        crate::bg(move || {
            let msg = match save_vcf(&list) {
                Some(name) => crate::i18n::tr("Saved in Documents: %1").replace("%1", &name),
                None => crate::i18n::tr("Could not save the file"),
            };
            crate::controller::toast_any(&msg);
        });
    }));
    p.on_remove_contact(with!(ui, st, |ui, s, id| {
        s.store.remove_person(id.into());
        s.store.save();
        push_phone(&ui, &s);
        push_threads(&ui, &s);
        let up = s.live && s.store.data.card_changes.iter().any(|c| c.contact == i64::from(id));
        drop(s);
        if let Some(st) = crate::controller::shared().filter(|_| up) {
            crate::ctl_caldav::contacts_changed(&st);
        }
    }));
    p.on_toggle_favorite(with!(ui, st, |ui, s, id| {
        s.store.toggle_favorite(id.into());
        s.store.save_all();
        push_phone(&ui, &s);
    }));
    let st2 = st.clone();
    p.on_is_blocked(move |number| st2.try_borrow().map(|s| s.store.is_blocked(&number)).unwrap_or(false));
    p.on_set_blocked(with!(ui, st, |ui, s, number, on| {
        if on {
            s.store.block(&number);
        } else {
            s.store.unblock(&number);
        }
        s.store.save();
        push(&ui, &s);
        if on {
            crate::controller::toast(&ui, "Number blocked");
        } else {
            crate::controller::toast(&ui, "Number unblocked");
        }
    }));
    p.on_backspace(with!(ui, st, |ui, s| {
        let p = ui.global::<Phone>();
        let mut d = p.get_dial().to_string();
        d.pop();
        p.set_matches(model(dial_matches(&s, &d)));
        p.set_dial(d.into());
    }));
    p.on_dial_search(with!(ui, st, |ui, s, dial| {
        ui.global::<Phone>().set_matches(model(dial_matches(&s, &dial)));
    }));
    p.on_message(with!(ui, st, |ui, s, number| {
        s.open_thread = number.to_string();
        s.store.conversation(&number);
        push_threads(&ui, &s);
        push_conversation(&ui, &s);
        drop(s);
        let w = ui.window().size().to_logical(ui.window().scale_factor());
        ui.global::<Shell>().invoke_open_app("messages".into(), w.width / 2.0 - 28.0, w.height / 2.0, 56.0);
    }));
    p.on_set_mute(with!(ui, st, |ui, s, on| {
        ui.global::<Phone>().set_call_muted(on);
        if s.live {
            std::thread::spawn(move || modem::set_mic_mute(on));
        }
    }));
    p.on_set_speaker(with!(ui, st, |ui, s, on| {
        ui.global::<Phone>().set_call_speaker(on);
        if s.live {
            std::thread::spawn(move || modem::set_speaker(on));
        }
    }));
    p.on_set_hold(with!(ui, st, |ui, s, on| {
        let has_path = s.call.as_ref().is_some_and(|c| !c.path.is_empty());
        ui.global::<Phone>().set_call_held(on);
        if s.live && has_path {
            // the active call goes on hold; the same command brings it back
            std::thread::spawn(modem::hold_swap);
        }
    }));
    p.on_call(with!(ui, st, |ui, s, number| {
        if s.call.is_some() || number.trim().is_empty() {
            return;
        }
        s.call = Some(CallState { number: number.to_string(), started_at: now_ts(), ..Default::default() });
        if s.live && s.modem_ok {
            let path = modem::dial(&number).unwrap_or_default();
            if let Some(c) = s.call.as_mut() {
                c.path = path;
            }
        } else if !s.live {
            // Screenshot e test: chiamata simulata subito attiva
            if let Some(c) = s.call.as_mut() {
                c.answered_at = Some(now_ts() - 83);
            }
        }
        ui.global::<Phone>().set_dial("".into());
        show_call(&ui, &mut s);
    }));
    p.on_answer(with!(ui, st, |ui, s| {
        let live = s.live;
        if let Some(c) = s.call.as_mut() {
            if live {
                modem::accept(&c.path);
            }
            c.answered_at = Some(now_ts());
        }
        show_call(&ui, &mut s);
    }));
    p.on_tone(with!(ui, st, |_ui, s, t| {
        if let Some(c) = &s.call {
            if s.live && !c.path.is_empty() {
                let (path, t) = (c.path.clone(), t.to_string());
                std::thread::spawn(move || {
                    modem::dtmf(&path, &t);
                });
            }
        }
    }));
    p.on_hangup(with!(ui, st, |ui, s| {
        if let Some(c) = &s.call {
            if s.live && !c.path.is_empty() {
                modem::hangup(&c.path);
            }
        }
        end_call(&ui, &mut s);
    }));

    let m = ui.global::<Msg>();
    m.on_pick_search(with!(ui, st, |ui, s, q| {
        let q = q.trim().to_lowercase();
        let typed = digits(&q);
        // one row per number: a contact with a mobile and a work number can
        // be written to on either
        let mut v: Vec<ContactRow> = Vec::new();
        for c in s.store.people() {
            let by_name = q.is_empty() || c.name.to_lowercase().contains(&q);
            for (i, n) in c.numbers.iter().enumerate() {
                if by_name || (!typed.is_empty() && digits(&n.number).contains(&typed)) {
                    v.push(contact_row_on(&c, i));
                }
            }
        }
        v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        ui.global::<Msg>().set_picks(model(v));
    }));
    m.on_open_thread(with!(ui, st, |ui, s, number| {
        s.open_thread = number.to_string();
        s.msg_sel.clear();
        s.msg_pick.clear();
        s.store.conversation(&number);
        s.store.save();
        push_threads(&ui, &s);
        push_conversation(&ui, &s);
        push_apps(&ui, &s);
    }));
    m.on_close_thread(with!(ui, st, |ui, s| {
        s.open_thread.clear();
        s.msg_pick.clear();
        push_conversation(&ui, &s);
    }));
    m.on_send(with!(ui, st, |ui, s, number, text| {
        let (number, text) = (number.trim().to_string(), text.trim().to_string());
        if number.is_empty() || text.is_empty() {
            return;
        }
        if s.live && !s.modem_ok {
            ui.global::<Msg>().set_status(crate::i18n::tr("Modem not available, message not sent").into());
            return;
        }
        let ts = now_ts();
        // shown at once as "Sending", then sent or failed
        let state = if s.live { "sending".to_string() } else { String::new() };
        s.store.add_message(Message { number: number.clone(), text: text.clone(), ts, outgoing: true, read: true, state });
        s.store.save();
        if s.live {
            let weak = ui.as_weak();
            let (n2, t2) = (number.clone(), text.clone());
            std::thread::spawn(move || {
                let ok = modem::send_sms_retry(&n2, &t2, 6, std::time::Duration::from_secs(12));
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    let Some(st2) = crate::controller::shared() else { return };
                    let mut s = st2.borrow_mut();
                    if let Some(m) = s.store.data.messages.iter_mut().find(|m| m.outgoing && m.ts == ts && m.text == t2 && crate::store::same_number(&m.number, &n2)) {
                        m.state = if ok { String::new() } else { "failed".into() };
                    }
                    s.store.save();
                    if !ok {
                        ui.global::<Msg>().set_status(crate::i18n::tr("Sending failed").into());
                    }
                    push_threads(&ui, &s);
                    push_conversation(&ui, &s);
                });
            });
        }
        s.open_thread = number;
        push_threads(&ui, &s);
        push_conversation(&ui, &s);
    }));
    m.on_retry(with!(ui, st, |ui, s, idx| {
        // the failed bubble goes again: removed, then sent like a new one
        let msgs = conversation_sorted(&s);
        let Some(old) = msgs.get(idx.max(0) as usize).cloned() else { return };
        if old.state != "failed" {
            return;
        }
        s.store.data.messages.retain(|m| m != &old);
        drop(s);
        ui.global::<Msg>().invoke_send(old.number.into(), old.text.into());
    }));
    m.on_search(with!(ui, st, |ui, s, q| {
        ui.global::<Msg>().set_query(q);
        push_threads(&ui, &s);
    }));
    m.on_delete_thread(with!(ui, st, |ui, s, number| {
        s.store.remove_thread(&number);
        s.store.save();
        if crate::store::same_number(&s.open_thread, &number) {
            s.open_thread.clear();
        }
        s.msg_sel.retain(|n| !crate::store::same_number(n, &number));
        push_threads(&ui, &s);
        push_conversation(&ui, &s);
        push_apps(&ui, &s);
    }));
    // Multi-select, the same way as in Files
    m.on_select_thread(with!(ui, st, |ui, s, number| {
        if let Some(k) = s.msg_sel.iter().position(|n| crate::store::same_number(n, &number)) {
            s.msg_sel.remove(k);
        } else {
            s.msg_sel.push(number.to_string());
        }
        push_threads(&ui, &s);
    }));
    m.on_select_msg(with!(ui, st, |ui, s, idx| {
        let Some(x) = conversation_sorted(&s).get(idx.max(0) as usize).cloned() else { return };
        if let Some(k) = s.msg_pick.iter().position(|m| *m == x) {
            s.msg_pick.remove(k);
        } else {
            s.msg_pick.push(x);
        }
        push_conversation(&ui, &s);
    }));
    m.on_select_all(with!(ui, st, |ui, s| {
        if s.open_thread.is_empty() {
            // the conversations on screen (search results when searching)
            s.msg_sel = ui.global::<Msg>().get_threads().iter().map(|t: ThreadRow| t.number.to_string()).collect();
            push_threads(&ui, &s);
        } else {
            s.msg_pick = conversation_sorted(&s);
            push_conversation(&ui, &s);
        }
    }));
    m.on_clear_selection(with!(ui, st, |ui, s| {
        s.msg_sel.clear();
        s.msg_pick.clear();
        push_threads(&ui, &s);
        push_conversation(&ui, &s);
    }));
    m.on_mark_selected(with!(ui, st, |ui, s, read| {
        for n in std::mem::take(&mut s.msg_sel) {
            s.store.set_thread_read(&n, read);
        }
        s.store.save();
        push_threads(&ui, &s);
        push_apps(&ui, &s);
    }));
    m.on_delete_selected(with!(ui, st, |ui, s| {
        if s.open_thread.is_empty() {
            for n in std::mem::take(&mut s.msg_sel) {
                s.store.remove_thread(&n);
            }
        } else {
            let gone = std::mem::take(&mut s.msg_pick);
            s.store.remove_messages(&gone);
        }
        s.store.save();
        push_threads(&ui, &s);
        push_conversation(&ui, &s);
        push_apps(&ui, &s);
    }));
    m.on_copy_selected(with!(ui, st, |ui, s| {
        // in the order they were written, one per line
        let text = conversation_sorted(&s).into_iter().filter(|x| s.msg_pick.contains(x)).map(|x| x.text).collect::<Vec<_>>().join("\n");
        let n = s.msg_pick.len();
        s.msg_pick.clear();
        crate::controller::clip_copied(&text);
        push_conversation(&ui, &s);
        let msg = if n == 1 { crate::i18n::tr("Message copied") } else { crate::i18n::tr("Messages copied") };
        crate::controller::toast(&ui, &msg);
    }));
}

thread_local! {
    static SIM_SKIPPED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static SIM_PATH: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// SIM PIN screen: the code goes to ModemManager off the UI thread
pub fn wire_sim(ui: &AppWindow) {
    let g = ui.global::<crate::SimG>();
    fn answer(ok: bool) {
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = crate::controller::ui_handle() else { return };
            let g = ui.global::<crate::SimG>();
            g.set_busy(false);
            if ok {
                g.set_shown(false);
                crate::controller::toast(&ui, "SIM unlocked");
            } else {
                g.set_wrong(true);
                g.set_retries((g.get_retries() - 1).max(0));
            }
        });
    }
    g.on_submit(|pin| {
        let Some(ui) = crate::controller::ui_handle() else { return };
        ui.global::<crate::SimG>().set_busy(true);
        let sim = SIM_PATH.with(|p| p.borrow().clone());
        let pin = pin.to_string();
        std::thread::spawn(move || answer(modem::unlock_pin(&sim, &pin)));
    });
    g.on_submit_puk(|puk, pin| {
        let Some(ui) = crate::controller::ui_handle() else { return };
        ui.global::<crate::SimG>().set_busy(true);
        let sim = SIM_PATH.with(|p| p.borrow().clone());
        let (puk, pin) = (puk.to_string(), pin.to_string());
        std::thread::spawn(move || answer(modem::unlock_puk(&sim, &puk, &pin)));
    });
    g.on_skip(|| {
        SIM_SKIPPED.with(|k| k.set(true));
        if let Some(ui) = crate::controller::ui_handle() {
            ui.global::<crate::SimG>().set_shown(false);
        }
    });
}

// the last call rejected because its number is blocked
thread_local! {
    static REJECTED: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// Polling del modem: stato ogni 5 s, chiamate ogni secondo, SMS ogni 15 s
pub fn timers(ui: &AppWindow, st: &Shared) -> Vec<slint::Timer> {
    if !st.borrow().live {
        return vec![];
    }
    let status = slint::Timer::default();
    status.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_secs(5),
        with!(ui, st, |ui, s| {
            // Read on the background thread (mmcli is slow), never here
            let Some(ms) = crate::controller::hw_snapshot().and_then(|h| h.modem) else { return };
            let ok = ms.present;
            let p = ui.global::<Phone>();
            p.set_modem_label((if ok { ms.operator.clone() } else { "Modem not available".to_string() }).into());
            let set = ui.global::<Settings>();
            set.set_modem_operator(ms.operator.into());
            set.set_modem_signal(if ok { format!("{}%", ms.signal) } else { "--".into() }.into());
            set.set_modem_state(ms.state.into());
            // SIM PIN or PUK: its screen comes first, once per start unless
            // a code was wrong (then it stays until the SIM is open or skipped)
            let g = ui.global::<crate::SimG>();
            let locked = ms.lock == "sim-pin" || ms.lock == "sim-puk";
            if locked && !SIM_SKIPPED.with(|k| k.get()) {
                g.set_puk(ms.lock == "sim-puk");
                g.set_retries(ms.retries);
                SIM_PATH.with(|p| *p.borrow_mut() = ms.sim.clone());
                if !g.get_shown() {
                    g.set_shown(true);
                }
            } else if !locked && g.get_shown() && !g.get_busy() {
                g.set_shown(false);
            }
            if ok != s.modem_ok {
                s.modem_ok = ok;
                push(&ui, &s);
            }
        }),
    );
    let calls = slint::Timer::default();
    calls.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_secs(1),
        with!(ui, st, |ui, s| {
            if !s.modem_ok {
                return;
            }
            let list = modem::calls();
            let active = list.into_iter().find(|c| c.state != "terminated" && c.state != "unknown");
            match (s.call.is_some(), active) {
                (false, Some(c)) if c.incoming && c.state == "ringing-in" && s.store.is_blocked(&c.number) => {
                    // rejected once: the modem may still list it for a second
                    if REJECTED.with(|r| r.replace(c.path.clone())) != c.path {
                        let path = c.path.clone();
                        std::thread::spawn(move || modem::hangup(&path));
                        log_blocked(&ui, &mut s, &c.number);
                    }
                    return;
                }
                (false, Some(c)) if c.incoming && c.state == "ringing-in" => {
                    s.call = Some(CallState { path: c.path, number: c.number, incoming: true, answered_at: None, started_at: now_ts() });
                }
                (true, Some(c)) => {
                    if let Some(cs) = s.call.as_mut() {
                        if cs.path.is_empty() {
                            cs.path = c.path.clone();
                        }
                        if c.state == "active" && cs.answered_at.is_none() {
                            cs.answered_at = Some(now_ts());
                        }
                    }
                }
                (true, None) => {
                    end_call(&ui, &mut s);
                    return;
                }
                _ => return,
            }
            show_call(&ui, &mut s);
        }),
    );
    let sms = slint::Timer::default();
    sms.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_secs(15),
        with!(ui, st, |ui, s| {
            if s.modem_ok {
                let list = modem::received_sms();
                store_incoming(&ui, &mut s, list);
            }
        }),
    );
    vec![status, calls, sms]
}

/// Reads a .vcf (off the interface thread) and adds its contacts: Contacts >
/// Import, a .vcf opened in Files, a Mail attachment. A short line says how
/// many came in
pub fn import_vcf(path: std::path::PathBuf) {
    crate::bg(move || {
        let list = std::fs::read(&path).map(|b| crate::vcard::parse(&vcf_text(b))).unwrap_or_default();
        let _ = slint::invoke_from_event_loop(move || import_contacts(list));
    });
}

/// The same for a .vcf already in memory (a Mail attachment)
pub fn import_vcf_bytes(b: Vec<u8>) {
    crate::bg(move || {
        let list = crate::vcard::parse(&vcf_text(b));
        let _ = slint::invoke_from_event_loop(move || import_contacts(list));
    });
}

/// What a .vcf holds, to read before adding it: how many contacts, then
/// each name with its numbers
pub fn vcf_summary(list: &[Contact]) -> String {
    if list.is_empty() {
        return crate::i18n::tr("No contacts in this file");
    }
    let mut out = crate::i18n::tr("Contacts in this file: %1").replace("%1", &list.len().to_string());
    for c in list {
        out.push_str("\n\n");
        out.push_str(&c.name);
        for n in &c.numbers {
            let kind = match n.label.as_str() {
                "home" => crate::i18n::tr("Home"),
                "work" => crate::i18n::tr("Work"),
                "other" => crate::i18n::tr("Other"),
                _ => crate::i18n::tr("Mobile"),
            };
            out.push_str(&format!("\n{}  ·  {kind}", n.number));
        }
    }
    out
}

/// Adds contacts already read from a .vcf; on the interface thread
pub fn import_contacts(list: Vec<Contact>) {
    let (Some(ui), Some(shared)) = (crate::controller::ui_handle(), crate::controller::shared()) else { return };
    if list.is_empty() {
        crate::controller::toast(&ui, "No contacts in this file");
        return;
    }
    let Ok(mut s) = shared.try_borrow_mut() else { return };
    let (added, merged) = s.store.import_contacts(list);
    s.store.save();
    push_phone(&ui, &s);
    push_threads(&ui, &s);
    let msg = if merged == 0 {
        crate::i18n::tr("Contacts added: %1").replace("%1", &added.to_string())
    } else {
        crate::i18n::tr("Contacts added: %1, already there: %2").replace("%1", &added.to_string()).replace("%2", &merged.to_string())
    };
    crate::controller::toast(&ui, &msg);
}

/// A .vcf as text: UTF-8, or Latin-1 from old phones (each byte a letter)
pub fn vcf_text(b: Vec<u8>) -> String {
    match String::from_utf8(b) {
        Ok(s) => s,
        Err(e) => e.into_bytes().into_iter().map(|c| c as char).collect(),
    }
}

/// Writes every contact to Documents/Contacts.vcf ("Contacts (1).vcf" when
/// there is one already) and gives the file name
fn save_vcf(list: &[Contact]) -> Option<String> {
    let dir = crate::files::home().join("Documents");
    std::fs::create_dir_all(&dir).ok()?;
    let mut path = dir.join("Contacts.vcf");
    let mut n = 1;
    while path.exists() {
        path = dir.join(format!("Contacts ({n}).vcf"));
        n += 1;
    }
    std::fs::write(&path, crate::vcard::write(list)).ok()?;
    Some(path.file_name()?.to_string_lossy().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caldav::{RemoteCal, SyncOut};
    use crate::store::Account;

    fn rows(numbers: &[&str]) -> Vec<NumberRow> {
        numbers.iter().map(|n| NumberRow { number: (*n).into(), label: "mobile".into(), from: -1, typed: true }).collect()
    }

    /// The form opens on this contact (0: a new one)
    fn open(s: &Store, id: i32) -> (Opened, Vec<NumberRow>) {
        s.person(id.into()).map(|c| (Opened::of(&c), number_rows(&c))).unwrap_or_default()
    }

    /// The person writes in a row
    fn write(o: &Opened, r: &mut NumberRow, number: &str) {
        r.typed = o.typed(r, number);
        r.number = number.into();
    }

    fn add(s: &mut Store, name: &str, numbers: &[&str], book: &str) -> i32 {
        match save_form(s, &Opened::default(), 0, name, &rows(numbers), "+39", book) {
            Saved::Yes(id) => id as i32,
            other => panic!("{other:?}"),
        }
    }

    fn id(s: &Store, name: &str) -> i32 {
        s.people().find(|p| p.name == name).unwrap().id as i32
    }

    fn numbers(s: &Store, id: i32) -> Vec<&str> {
        s.person(id.into()).unwrap().numbers.iter().map(|n| n.number.as_str()).collect()
    }

    /// Ada and Zoe share a number; Zoe is starred, so the number is hers.
    /// Their ids
    fn shared() -> (Store, i32, i32) {
        let mut s = Store::memory(Data::default());
        let ada = add(&mut s, "Ada", &["+1 555 1", "+1 555 2"], "");
        let zoe = add(&mut s, "Zoe", &["+1 555 1"], "");
        s.toggle_favorite(zoe.into());
        (s, ada, zoe)
    }

    fn names(s: &Store) -> Vec<&str> {
        s.people().map(|p| p.name).collect()
    }

    /// An account more, with these address books: (name, can be written).
    /// Their ids
    fn account(s: &mut Store, label: &str, books: &[(&str, bool)]) -> Vec<String> {
        let a = s.add_account(Account { label: label.into(), user: "ada".into(), contacts: true, ..Default::default() });
        let list: Vec<RemoteCal> = books.iter().map(|(n, w)| RemoteCal { href: href(label, n), name: n.to_string(), writable: *w, ..Default::default() }).collect();
        s.set_books(&a, &list);
        s.data.books.iter().filter(|b| b.account == a).map(|b| b.id.clone()).collect()
    }

    fn href(label: &str, book: &str) -> String {
        format!("https://dav.example.org/{label}/{book}/")
    }

    /// A sync brings this card
    fn arrives(s: &mut Store, book: &str, name: &str, numbers: &[(&str, &str)]) {
        let shown = crate::vcard::Shown { name: name.into(), numbers: numbers.iter().map(|(n, l)| PhoneNumber::new(n, l)).collect() };
        let at = s.data.books.iter().find(|b| b.id == book).unwrap().href.clone() + "1.vcf";
        s.take_cards(book, &SyncOut { fetched: vec![(at, "e".into(), crate::vcard::write_card("uid-1", &shown))], ..Default::default() });
    }

    fn leaves(s: &mut Store, book: &str) {
        let at = s.data.books.iter().find(|b| b.id == book).unwrap().href.clone() + "1.vcf";
        s.take_cards(book, &SyncOut { removed: vec![at], ..Default::default() });
    }

    /// The rows say the same as looking up each number by itself
    #[test]
    fn conversations_know_their_contacts() {
        let mut s = Store::memory(Data::default());
        let b = account(&mut s, "Home", &[("Personal", true)]);
        // one number for two, one with and without its country, a foreign one
        arrives(&mut s, &b[0], "Zoe", &[("+39 333 1234567", "mobile")]);
        add(&mut s, "Ada", &["333 1234567"], "");
        arrives(&mut s, &b[0], "Bea", &[("02 555 0102", "home"), ("+44 20 7946 0958", "work")]);
        add(&mut s, "Bank", &["ALERTS"], "");
        let numbers = ["3331234567", "+39 333 1234567", "0039 02 5550102", "+442079460958", "+44 20 7946 0959", "Alerts", "Post", "", ""];
        s.data.messages = numbers.iter().enumerate().map(|(i, n)| Message { number: n.to_string(), text: format!("Text {i}"), ts: i as i64, ..Default::default() }).collect();
        s.data.messages[0].text = "Hello".into();
        s.data.messages[4].text = "The Parcel is here".into();
        let now = Local::now().naive_local();
        let mut st = State::new(s, now, false);
        st.msg_sel = vec!["333 1234567".into(), "post".into()];
        let rows = |st: &State, q: &str| thread_rows(st, q, now);
        let all = rows(&st, "");
        // two without a number are not one conversation
        assert_eq!(all.len(), 8);
        for r in &all {
            assert_eq!(r.name, name_or_number(&st, &r.number), "{}", r.number);
            assert_eq!(r.selected, st.msg_sel.iter().any(|n| same_number(n, &r.number)), "{}", r.number);
        }
        let found = |q: &str| rows(&st, q).iter().map(|r| r.name.to_string()).collect::<Vec<_>>();
        assert_eq!(all.iter().filter(|r| r.name == "Ada" && r.last == "Text 1" && r.unread == 2).count(), 1);
        assert_eq!((found(" ada"), found("parcel"), found("0958"), found("nobody")), (vec!["Ada".into()], vec!["+44 20 7946 0959".into()], vec!["Bea".into()], vec![]));
        assert_eq!(found("hello"), ["Ada"], "in an older text too");
    }

    #[test]
    fn only_typed_numbers_get_the_prefix() {
        let mut s = Store::memory(Data::default());
        let b = account(&mut s, "Fastmail", &[("Personal", true)]).remove(0);
        arrives(&mut s, &b, "Ada", &[("333 123 4567", "mobile"), ("02-555 (0102)", "work"), ("800 900", "home")]);
        let ada = id(&s, "Ada");
        let (o, mut r) = open(&s, ada);
        // only the name
        assert_eq!(save_form(&mut s, &o, ada, "Ada L.", &r, "+39", &b), Saved::Yes(ada.into()));
        assert_eq!(numbers(&s, ada), ["333 123 4567", "02-555 (0102)", "800 900"]);
        // one changed, one changed and put back, one with another kind
        let (o, _) = open(&s, ada);
        write(&o, &mut r[0], "333 123 4568");
        write(&o, &mut r[1], "02-555 (0102)9");
        write(&o, &mut r[1], "02-555 (0102)");
        r[2].label = "work".into();
        assert_eq!(save_form(&mut s, &o, ada, "Ada L.", &r, "+39", &b), Saved::Yes(ada.into()));
        assert_eq!(numbers(&s, ada), ["+393331234568", "02-555 (0102)", "800 900"]);
        assert_eq!(s.person(ada.into()).unwrap().numbers[2].label, "work");
        // a new contact from a short number, then changed by hand
        let mut r = vec![first_row("4330")];
        let o = Opened::default();
        assert_eq!(o.change("", &[], "Bank", &r, "+39").numbers[0].number, "4330");
        write(&o, &mut r[0], "43301");
        // still the same text when only the kind changes after it
        r[0].typed = o.typed(&r[0], "43301");
        assert_eq!(o.change("", &[], "Bank", &r, "+39").numbers[0].number, "+3943301");
    }

    #[test]
    fn the_form_knows_where_numbers_come_from() {
        let mut s = Store::memory(Data::default());
        let ada = add(&mut s, "Ada", &["+1", "+2", "+3"], "");
        let (o, mut r) = open(&s, ada);
        // the first goes, the third changes, one is new
        r.remove(0);
        write(&o, &mut r[1], "+33");
        r.push(NumberRow { number: "+4".into(), label: "home".into(), from: -1, typed: true });
        let c = s.person(ada.into()).unwrap();
        let e = o.change(c.name, c.numbers, "Ada", &r, "+39");
        let got: Vec<_> = e.numbers.iter().map(|n| (n.number.as_str(), n.from)).collect();
        assert_eq!(got, [("+2", Some(1)), ("+33", Some(2)), ("+4", None)]);
        // deleted and written again: a new one
        let (o, mut r) = open(&s, ada);
        r.remove(0);
        r.extend(rows(&["+1"]));
        assert_eq!(o.change("Ada", &o.had, "Ada", &r, "+39").numbers[2].from, None);
        // an emptied row is a deleted number
        write(&o, &mut r[0], " ");
        assert_eq!(o.change("Ada", &o.had, "Ada", &r, "+39").numbers.len(), 2);
    }

    #[test]
    fn a_sync_while_the_form_is_open() {
        let mut s = Store::memory(Data::default());
        let b = account(&mut s, "Fastmail", &[("Personal", true)]).remove(0);
        arrives(&mut s, &b, "Ada", &[("+1", "mobile"), ("+2", "home"), ("+3", "work")]);
        let ada = id(&s, "Ada");
        let (o, mut r) = open(&s, ada);
        // here the second changes; there the first goes, the third gets
        // another kind, one is added in front, and the name changes
        write(&o, &mut r[1], "+22");
        arrives(&mut s, &b, "Ada King", &[("+9", "mobile"), ("+3", "other"), ("+2", "home")]);
        assert_eq!(save_form(&mut s, &o, ada, "Ada", &r, "+39", &b), Saved::Yes(ada.into()));
        let change = &s.data.card_changes[0];
        let got: Vec<_> = change.after.numbers.iter().map(|n| (n.number.as_str(), n.label.as_str(), n.from)).collect();
        assert_eq!(got, [("+9", "mobile", Some(0)), ("+3", "other", Some(1)), ("+22", "home", Some(2))]);
        // the server's card can take it
        assert!(crate::vcard::patch(&crate::vcard::write_card("uid-1", &change.before), &change.before, &change.after).is_some());
        assert_eq!(change.after.name, "Ada King");
    }

    #[test]
    fn a_sync_adds_a_number_in_front() {
        let mut s = Store::memory(Data::default());
        let b = account(&mut s, "Fastmail", &[("Personal", true)]).remove(0);
        arrives(&mut s, &b, "Ada", &[("+1", "mobile")]);
        let ada = id(&s, "Ada");
        let (o, mut r) = open(&s, ada);
        arrives(&mut s, &b, "Ada", &[("+9", "work"), ("+1", "mobile")]);
        // Save with nothing changed: nothing to send
        assert_eq!(save_form(&mut s, &o, ada, "Ada", &r, "+39", &b), Saved::Yes(ada.into()));
        assert_eq!((numbers(&s, ada), s.data.card_changes.len()), (vec!["+9", "+1"], 0));
        // a new name, and a number added here too
        r.extend(rows(&["+5"]));
        assert_eq!(save_form(&mut s, &o, ada, "Ada L.", &r, "+39", &b), Saved::Yes(ada.into()));
        let c = &s.data.card_changes[0];
        assert_eq!(numbers(&s, ada), ["+9", "+1", "+5"]);
        assert!(crate::vcard::patch(&crate::vcard::write_card("uid-1", &c.before), &c.before, &c.after).is_some());
    }

    #[test]
    fn a_number_filled_in_for_a_new_contact() {
        let saved = |number: &str, prefix: &str| Opened::default().change("", &[], "Ada", &[first_row(number)], prefix).numbers[0].number.clone();
        assert_eq!(saved("612 345 678", "+34"), "+34612345678");
        assert_eq!(saved("333 123 4567", "+39"), "+393331234567");
        assert_eq!(saved("+34 612 345 678", "+39"), "+34612345678");
        // short ones and codes work only as they are
        for n in ["4330", "112", "*21#", "*#062#", "**21*3331234567#"] {
            assert_eq!(saved(n, "+39"), n);
        }
    }

    #[test]
    fn a_number_changed_on_both_sides_is_kept_from_both() {
        let was = Opened { name: "Ada".into(), had: vec![PhoneNumber::new("+1", "mobile"), PhoneNumber::new("+2", "home")], ..Default::default() };
        let mut r: Vec<NumberRow> = was.had.iter().enumerate().map(|(i, n)| NumberRow { number: n.number.clone().into(), label: n.label.clone().into(), from: i as i32, typed: false }).collect();
        write(&was, &mut r[0], "+11");
        let now = [PhoneNumber::new("+12", "mobile"), PhoneNumber::new("+2", "home")];
        let got = |e: Edit| e.numbers.into_iter().map(|n| (n.number, n.from)).collect::<Vec<_>>();
        let e = was.change("Ada", &now, "Ada L.", &r, "+39");
        // in the order the server's card can take
        let card = crate::vcard::Shown { name: "Ada".into(), numbers: now.to_vec() };
        assert!(crate::vcard::patch(&crate::vcard::write_card("uid-1", &card), &card, &e).is_some());
        assert_eq!(got(e), [("+12".into(), Some(0)), ("+2".into(), Some(1)), ("+11".into(), None)]);
        // the same one added on both sides is one
        r.extend(rows(&["+5"]));
        assert_eq!(got(was.change("Ada", &[was.had[0].clone(), was.had[1].clone(), PhoneNumber::new("+5", "work")], "Ada", &r, "+39"))[2], ("+5".into(), Some(2)));
        // the last one here was deleted there: the form still has it
        let one = [r[1].clone()];
        assert_eq!(got(was.change("Ada", &[was.had[0].clone()], "Ada", &one, "+39")), [("+2".into(), None)]);
    }

    #[test]
    fn where_a_new_contact_goes() {
        let mut s = Store::memory(Data::default());
        // no account: the phone, and that is no choice to remember
        assert_eq!((new_place(&s.data), books(&s.data).len()), (String::new(), 1));
        add(&mut s, "Ada", &["1"], "");
        assert!(!s.data.prefs.contains_key(LAST_BOOK));
        // the first account: its first book that can be written
        let one = account(&mut s, "Fastmail", &[("Company", false), ("Personal", true), ("Club", true)]);
        assert_eq!(new_place(&s.data), one[1]);
        // the last choice, this phone too
        add(&mut s, "Bob", &["2"], &one[2]);
        assert_eq!(new_place(&s.data), one[2]);
        add(&mut s, "Cleo", &["3"], "");
        assert_eq!(new_place(&s.data), "");
        // an edit is no choice for new ones
        let bob = id(&s, "Bob");
        let (o, r) = open(&s, bob);
        assert_eq!(save_form(&mut s, &o, bob, "Bob B.", &r, "+39", ""), Saved::Yes(bob.into()));
        assert_eq!((new_place(&s.data).as_str(), s.person(bob.into()).unwrap().book), ("", one[2].as_str()));
        // the book of the form goes while it is open: it falls back to this
        // phone, which nobody chose
        s.data.prefs.insert(LAST_BOOK.into(), one[2].clone());
        s.data.books[2].shown = false;
        let mut o = Opened::default();
        let to = o.still(&one[2], &books(&s.data));
        assert_eq!(to, "");
        assert!(matches!(save_form(&mut s, &o, 0, "Dan", &rows(&["4"]), "+39", &to), Saved::Yes(_)));
        s.data.books[2].shown = true;
        assert_eq!(new_place(&s.data), one[2]);
        // chosen by hand after that, this phone is a choice too
        let mut o = Opened::default();
        o.still("a7/b7", &books(&s.data));
        o.chosen();
        assert!(matches!(save_form(&mut s, &o, 0, "Fay", &rows(&["6"]), "+39", ""), Saved::Yes(_)));
        assert_eq!(new_place(&s.data), "");
        // another one chosen after that is a choice
        assert!(matches!(save_form(&mut s, &o, 0, "Eve", &rows(&["5"]), "+39", &one[1]), Saved::Yes(_)));
        assert_eq!(new_place(&s.data), one[1]);
        // the last choice is gone
        s.data.prefs.insert(LAST_BOOK.into(), "a7/b7".into());
        assert_eq!(new_place(&s.data), one[1]);
        s.data.books.iter_mut().for_each(|b| b.shown = false);
        assert_eq!((new_place(&s.data), books(&s.data).len()), (String::new(), 1));
        s.data.books.iter_mut().for_each(|b| b.shown = true);
        s.data.accounts[0].contacts = false;
        assert_eq!((new_place(&s.data), books(&s.data).len()), (String::new(), 1));
    }

    #[test]
    fn a_phone_contact_moves_on_save() {
        let mut s = Store::memory(Data::default());
        let ada = add(&mut s, "Ada", &["1"], "");
        let b = account(&mut s, "Fastmail", &[("Personal", true)]).remove(0);
        let (o, r) = open(&s, ada);
        // the book cannot be written any more: it stays, with what was typed
        s.data.books[0].writable = false;
        assert_eq!(save_form(&mut s, &o, ada, "Ada L.", &r, "+39", &b), Saved::Kept(ada.into()));
        assert_eq!((names(&s), s.person(ada.into()).unwrap().book, s.data.card_changes.len()), (vec!["Ada L."], "", 0));
        s.data.books[0].writable = true;
        let (o, r) = open(&s, ada);
        assert_eq!(save_form(&mut s, &o, ada, "Ada L.", &r, "+39", &b), Saved::Yes(ada.into()));
        assert_eq!((names(&s), s.person(ada.into()).unwrap().book, s.data.card_changes.len()), (vec!["Ada L."], b.as_str(), 1));
        // the form opens in the account, then the server refuses it: Save
        // does not send it there again
        let (o, r) = open(&s, ada);
        let seq = s.data.card_changes[0].seq;
        s.card_sent(seq);
        assert!(s.card_refused(seq));
        assert_eq!(save_form(&mut s, &o, ada, "Ada", &r, "+39", &b), Saved::Yes(ada.into()));
        assert_eq!((s.person(ada.into()).unwrap().book, s.data.card_changes.len()), ("", 0));
    }

    #[test]
    fn the_contact_goes_while_its_form_is_open() {
        let mut s = Store::memory(Data::default());
        let b = account(&mut s, "Fastmail", &[("Personal", true)]).remove(0);
        add(&mut s, "Zoe", &["+1"], "");
        arrives(&mut s, &b, "Ada", &[("+1", "mobile")]);
        let ada = id(&s, "Ada");
        let (o, r) = open(&s, ada);
        s.data.books[0].writable = false;
        assert_eq!(save_form(&mut s, &o, ada, "Ada L.", &r, "+39", &b), Saved::Locked);
        s.data.books[0].writable = true;
        leaves(&mut s, &b);
        assert_eq!(save_form(&mut s, &o, ada, "Ada L.", &r, "+39", &b), Saved::Gone);
        assert_eq!((names(&s), s.data.card_changes.len()), (vec!["Zoe"], 0));
    }

    #[test]
    fn the_sheet_says_where_it_is_saved() {
        let mut s = Store::memory(Data::default());
        let zoe = add(&mut s, "Zoe", &["+1"], "");
        assert_eq!(lookup(&s, zoe, "+1").place, "");
        let b = account(&mut s, "Fastmail", &[("", true), ("Company", false)]);
        s.data.books[1].shown = true;
        arrives(&mut s, &b[0], "Ada", &[("+2", "mobile")]);
        arrives(&mut s, &b[1], "Desk", &[("+3", "work")]);
        let row = |n: &str| lookup(&s, 0, n);
        assert_eq!((row("+1").place.as_str(), row("+1").editable), ("On this phone", true));
        assert_eq!((row("+2").place.as_str(), row("+2").editable), ("Saved in Contacts  \u{b7}  Fastmail", true));
        assert_eq!((row("+3").place.as_str(), row("+3").editable), ("Saved in Company  \u{b7}  Fastmail", false));
        assert!(same_row(&row("+2"), &row("+2")) && !same_row(&row("+2"), &row("+3")));
    }

    #[test]
    fn the_list_keeps_the_rows_that_did_not_change() {
        let row = |id: i32| ContactRow { id, name: format!("n{id}").into(), ..Default::default() };
        let all = |ids: &[i32]| ids.iter().map(|i| row(*i)).collect::<Vec<_>>();
        for (now, then) in [
            (&[1, 2, 3, 4][..], 0),
            // comes, at the top and at the end
            (&[9, 1, 2, 3, 4], 1),
            (&[1, 2, 3, 4, 9], 1),
            // goes
            (&[2, 3, 4], 1),
            (&[1, 2, 3], 1),
            // moves up and down, as with a star or a new name
            (&[4, 1, 2, 3], 2),
            (&[2, 3, 4, 1], 2),
            (&[3, 9, 1], 5),
            (&[], 4),
        ] {
            let list = VecModel::from(all(&[1, 2, 3, 4]));
            assert_eq!(renew(&list, &all(now)), Some(then), "{now:?}");
            assert!(list.iter().map(|r| r.id).eq(now.iter().copied()), "{now:?}");
        }
        // another number in a row that stays
        let list = VecModel::from(all(&[1, 2]));
        let new = [row(1), ContactRow { number: "+2".into(), ..row(2) }];
        assert_eq!(renew(&list, &new), Some(0));
        assert_eq!(list.row_data(1).unwrap().number, "+2");
        // too many
        let many: Vec<i32> = (1..2000).collect();
        assert_eq!(renew(&list, &all(&many)), None);
    }

    #[test]
    fn a_shared_number_opens_the_contact_that_was_tapped() {
        let (s, ada, zoe) = shared();
        assert_eq!(lookup(&s, ada, "+1 555 1").name, "Ada");
        assert_eq!((lookup(&s, ada, "+1 555 2").number.as_str(), lookup(&s, zoe, "+1 555 1").id), ("+15552", zoe));
        // only a number is known: a call
        assert_eq!(lookup(&s, 0, "+15551").id, zoe);
        assert_eq!((lookup(&s, 0, "7").id, lookup(&s, 99, "+1 555 1").id), (0, 0));
    }

    #[test]
    fn star_then_delete() {
        let (mut s, ada, zoe) = shared();
        let sheet = lookup(&s, zoe, "+1 555 1");
        s.toggle_favorite(sheet.id.into());
        // the number is Ada's now, the sheet still Zoe's
        assert_eq!((lookup(&s, 0, "+1 555 1").id, lookup(&s, sheet.id, &sheet.number).id), (ada, zoe));
        s.remove_person(sheet.id.into());
        assert_eq!(names(&s), ["Ada"]);
    }

    #[test]
    fn star_then_edit() {
        let (mut s, ada, zoe) = shared();
        let sheet = lookup(&s, zoe, "+1 555 1");
        s.toggle_favorite(sheet.id.into());
        let id = lookup(&s, sheet.id, &sheet.number).id;
        let (o, mut r) = open(&s, id);
        r.extend(rows(&["3"]));
        assert_eq!(save_form(&mut s, &o, id, "Zoe B.", &r, "+39", ""), Saved::Yes(zoe.into()));
        assert_eq!(names(&s), ["Ada", "Zoe B."]);
        assert_eq!((s.person(zoe.into()).unwrap().numbers[1].number.as_str(), s.person(ada.into()).unwrap().numbers.len()), ("+393", 2));
        let (o, r) = open(&s, zoe);
        assert_eq!(save_form(&mut s, &o, zoe, " ", &r, "+39", ""), Saved::Empty);
        assert_eq!(save_form(&mut s, &o, zoe, "Zoe", &rows(&[" "]), "+39", ""), Saved::Empty);
    }
}
