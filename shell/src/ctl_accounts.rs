//! Settings > Accounts: adding, syncing and removing an account, and what it
//! is used for (CalDAV, CardDAV). The rows of its pages are in `ctl_settings::build`.
//!
//! An account is added only after its server let us in, and only when its
//! password got into the vault. The password goes from the field to the
//! check and the vault, and is kept nowhere else.

use chrono::{DateTime, Local};
use slint::ComponentHandle;
use std::cell::RefCell;
use std::collections::BTreeMap;

use crate::caldav::Found;
use crate::controller::{self, Shared, State};
use crate::ctl_caldav::{self, tell, Checked, Part, PARTS};
use crate::i18n::{tr, trf};
use crate::store::{Account, Data, Event, Removed, Store};
use crate::{accounts, calsync, AppWindow, Settings, Shell};

/// The key of an account's "Sync now" row, before its id
pub const SYNC: &str = "act:accsync:";
/// ...of "Change password"
pub const PASS: &str = "act:accpass:";
/// ...and of "Remove account"
pub const REMOVE: &str = "act:accask:";
/// The question's "Turn off", before the part and the account's id
pub const OFF: &str = "act:accoff:";
/// The switch of a part, before the same
const PART: &str = "acc:part:";
/// ...and that of an address book, before its id
pub const BOOK: &str = "acc:book:";

/// A part of an account in the key of a row
fn key_of(what: &str, part: Part, id: &str) -> String {
    let part = match part {
        Part::Calendar => "calendar",
        Part::Contacts => "contacts",
    };
    format!("{what}{part}:{id}")
}

/// `key_of` without its start
fn read_key(rest: &str) -> Option<(Part, &str)> {
    match rest.split_once(':')? {
        ("calendar", id) => Some((Part::Calendar, id)),
        ("contacts", id) => Some((Part::Contacts, id)),
        _ => None,
    }
}

/// What was typed, cleaned. Without the password: it must not end up in a
/// message or in the store by way of this
#[derive(Debug, Clone, PartialEq)]
struct Form {
    user: String,
    server: String,
}

/// Why an account the server took is not kept
#[derive(Debug, PartialEq)]
enum Refused {
    /// Here already
    Known,
    /// Its password could not be put in the vault
    Password,
}

/// The one check that may run, and whether its answer is still wanted
#[derive(Default)]
struct Checks {
    last: u64,
    running: Option<u64>,
}

impl Checks {
    /// None: one is running
    fn start(&mut self) -> Option<u64> {
        if self.running.is_some() {
            return None;
        }
        self.last += 1;
        self.running = Some(self.last);
        self.running
    }
    /// Its answer is not wanted any more
    fn cancel(&mut self) {
        self.running = None;
    }
    /// The answer to `id` is here. False: it was cancelled
    fn finish(&mut self, id: u64) -> bool {
        let wanted = self.running == Some(id);
        if wanted {
            self.running = None;
        }
        wanted
    }
}

/// The one look for a part that is being switched on
#[derive(Default)]
struct Looks {
    last: u64,
    running: Option<(u64, (String, Part))>,
}

impl Looks {
    /// None: one is running
    fn start(&mut self, id: &str, part: Part) -> Option<u64> {
        if self.running.is_some() {
            return None;
        }
        self.last += 1;
        self.running = Some((self.last, (id.into(), part)));
        Some(self.last)
    }
    fn on(&self, id: &str, part: Part) -> bool {
        self.running.as_ref().is_some_and(|(_, w)| w.0 == id && w.1 == part)
    }
    /// Switched off again, or the account goes
    fn cancel(&mut self, id: &str) {
        self.running.take_if(|(_, w)| w.0 == id);
    }
    /// The answer to `n` is here: what it was for, None when it is not wanted
    /// any more
    fn finish(&mut self, n: u64) -> Option<(String, Part)> {
        self.running.take_if(|r| r.0 == n).map(|r| r.1)
    }
}

thread_local! {
    static CHECKS: RefCell<Checks> = RefCell::default();
    static LOOKS: RefCell<Looks> = RefCell::default();
    /// Why a part did not go on: told under its switch until the page is left
    static WHY: RefCell<BTreeMap<(String, Part), String>> = const { RefCell::new(BTreeMap::new()) };
}

/// A part's switch on the account's page
pub struct PartSwitch {
    pub key: String,
    pub name: String,
    pub on: bool,
    /// The wheel turns: it is being looked for
    pub looking: bool,
    /// Under the name
    pub note: String,
    /// ...in red
    pub fault: String,
}

/// The switches of an account. `gone`: the Calendar app is not there
fn switches(a: &Account, gone: bool) -> Vec<PartSwitch> {
    PARTS
        .into_iter()
        .map(|part| {
            let looking = LOOKS.with(|l| l.borrow().on(&a.id, part));
            let why = WHY.with(|w| w.borrow().get(&(a.id.clone(), part)).cloned()).unwrap_or_default();
            // nothing wrong with these: there is none, or it may not look
            let plain = why == ctl_caldav::none_found(part) || why == ctl_caldav::no_perm(&[part]);
            let (note, fault) = match part {
                _ if looking && part == Part::Calendar => (tr("Looking for calendars…"), String::new()),
                _ if looking => (tr("Looking for contacts…"), String::new()),
                Part::Calendar if gone && why.is_empty() => (tr("Calendar is not installed"), String::new()),
                _ if plain => (why, String::new()),
                _ => (String::new(), why),
            };
            PartSwitch { key: key_of(PART, part, &a.id), name: ctl_caldav::part_name(part), on: looking || ctl_caldav::is_on(a, part), looking, note, fault }
        })
        .collect()
}

pub fn shown_switches(a: &Account) -> Vec<PartSwitch> {
    switches(a, controller::removed("calendar"))
}

/// An account's address books on its page: (id, name, read only, shown), and
/// whether they have switches. One alone needs none, unless it is hidden
pub fn books(d: &Data, id: &str) -> (Vec<(String, String, bool, bool)>, bool) {
    // the server may have no name for it
    let name = |n: &str| if n.trim().is_empty() { tr("Contacts") } else { n.to_string() };
    let all: Vec<_> = d.books.iter().filter(|b| b.account == id).map(|b| (b.id.clone(), name(&b.name), !b.writable, b.shown)).collect();
    let choose = all.len() > 1 || all.iter().any(|b| !b.3);
    (all, choose)
}

/// The parts that may not use the network: said where they are switched
pub fn net_off() -> Option<String> {
    let off: Vec<Part> = PARTS.into_iter().filter(|p| !ctl_caldav::permitted(*p)).collect();
    (!off.is_empty()).then(|| ctl_caldav::no_perm(&off))
}

/// The server as typed, as the address to keep: https://, with no name,
/// password or key in it. The error says what to write, never what was typed
fn clean_server(typed: &str) -> Result<String, String> {
    let wrong = || tr("Write the server's address, like cloud.example.org");
    if typed.trim().is_empty() {
        return Err(wrong());
    }
    let mut u = url::Url::parse(&calsync::server_url(typed)).map_err(|_| wrong())?;
    let local = matches!(u.host_str(), Some("localhost" | "127.0.0.1"));
    match u.scheme() {
        "https" => {}
        "http" if local => {}
        "http" => return Err(tr("This server needs https://")),
        _ => return Err(wrong()),
    }
    u.set_query(None);
    u.set_fragment(None);
    Ok(u.to_string())
}

/// Is there an account for this server and user already? An email is the
/// same however it is written; a plain user name may not be, nor a path
fn is_known(have: &[Account], server: &str, user: &str) -> bool {
    let site = |s: &str| calsync::server_url(s).trim_end_matches('/').to_string();
    let same = |a: &str| if a.contains('@') { a.eq_ignore_ascii_case(user) } else { a == user };
    have.iter().any(|a| site(&a.server) == site(server) && same(&a.user))
}

/// What was typed, ready for the check, or what is wrong with it. An email
/// of a known provider needs no server
fn read_form(have: &[Account], user: &str, server: &str, pass: &str) -> Result<Form, String> {
    let user = user.trim();
    if user.is_empty() {
        return Err(tr("Write your email or username"));
    }
    let server = match accounts::preset(user) {
        Some((server, _)) => server.to_string(),
        None => clean_server(server)?,
    };
    if pass.is_empty() {
        return Err(tr("Write the password"));
    }
    if is_known(have, &server, user) {
        return Err(known());
    }
    Ok(Form { user: user.into(), server })
}

fn known() -> String {
    tr("This account is already here")
}

/// What an account is called: its provider, or its server
fn label(user: &str, server: &str) -> String {
    match accounts::preset(user) {
        Some((s, _)) if s.contains("icloud") => "iCloud".into(),
        Some((s, _)) if s.contains("fastmail") => "Fastmail".into(),
        _ => url::Url::parse(server).ok().and_then(|u| u.host_str().map(String::from)).unwrap_or_else(|| user.into()),
    }
}

/// Puts an account the server took into the store, with what was found on.
/// `set_pass` keeps its password under the id it is given; if it cannot,
/// nothing is kept. Gives the id, and the calendars whose old files must go
/// before the first sync. The caller saves (`save_all`)
fn keep(s: &mut Store, f: &Form, found: &Checked, set_pass: impl FnOnce(&str) -> bool) -> Result<(String, Vec<String>), Refused> {
    let there: Vec<(Part, &Found)> = PARTS.into_iter().filter_map(|p| Some((p, found.of(p).as_ref().ok()?))).collect();
    // the server's own name for the user tells it too, typed another way
    let place = |p: &str| p.trim_end_matches('/').to_string();
    let same = |a: &Account| !a.principal.is_empty() && there.iter().any(|(_, f)| place(&a.principal) == place(&f.principal));
    if is_known(&s.data.accounts, &f.server, &f.user) || s.data.accounts.iter().any(same) {
        return Err(Refused::Known);
    }
    let id = s.add_account(Account {
        kind: "caldav".into(),
        label: label(&f.user, &f.server),
        user: f.user.clone(),
        server: f.server.clone(),
        ..Default::default()
    });
    if !set_pass(&id) {
        // it has nothing yet: nothing to clean up after it
        let _ = s.remove_account(&id);
        return Err(Refused::Password);
    }
    let new = there.into_iter().flat_map(|(part, f)| turn_on(s, &id, part, f)).collect();
    Ok((id, new))
}

/// This part of the account is on from now, with what was found for it. Its
/// first sync brings the rest. Gives the calendars whose old files must go
/// before that. The caller saves (`save_all`)
fn turn_on(s: &mut Store, id: &str, part: Part, found: &Found) -> Vec<String> {
    let Some(a) = s.data.accounts.iter_mut().find(|a| a.id == id) else { return Vec::new() };
    if part == Part::Calendar || a.principal.is_empty() {
        a.principal = found.principal.clone();
    }
    match part {
        Part::Calendar => {
            (a.cal, a.home, a.last_sync) = (true, found.home.clone(), 0);
            a.error.clear();
            s.set_account_cals(id, &found.calendars)
        }
        Part::Contacts => {
            (a.contacts, a.card_home, a.card_sync) = (true, found.home.clone(), 0);
            a.card_error.clear();
            s.set_books(id, &found.calendars);
            Vec::new()
        }
    }
}

/// This part of the account is off from now: its data leaves the phone, and
/// nothing is sent to the server for it. The caller saves (`save_all`)
fn turn_off(s: &mut Store, id: &str, part: Part) -> Removed {
    // a missing password is said once, on one part: it is still missing
    if let Some(a) = s.data.accounts.iter_mut().find(|a| a.id == id) {
        let ask = ctl_caldav::no_pass();
        match part {
            Part::Calendar if a.contacts && a.error == ask => a.card_error = ask,
            Part::Contacts if a.cal && a.card_error == ask => a.error = ask,
            _ => {}
        }
    }
    match part {
        Part::Calendar => s.calendars_off(id),
        Part::Contacts => Removed { contacts: s.contacts_off(id), ..Default::default() },
    }
}

/// What a look for a part that was switched on came to
#[derive(Debug, PartialEq)]
enum Looked {
    /// The account is gone, or the switch is off again
    Late,
    /// On, with the calendars whose old files must go first
    On(Vec<String>),
    /// It stays off, and why
    Off(String),
}

/// `was`: what `Looks::finish` gave for it. The caller saves (`save_all`)
fn look_answered(s: &mut Store, was: Option<&(String, Part)>, r: Result<Found, String>) -> Looked {
    let Some((id, part)) = was.filter(|w| s.data.accounts.iter().any(|a| a.id == w.0)) else { return Looked::Late };
    match r {
        Ok(f) if f.calendars.is_empty() => Looked::Off(ctl_caldav::none_found(*part)),
        Ok(f) => Looked::On(turn_on(s, id, *part, &f)),
        Err(e) => Looked::Off(e),
    }
}

/// Nothing to add: why. Each reason once
fn found_nothing(c: &Checked) -> Option<String> {
    let why: Vec<&String> = PARTS.iter().filter_map(|p| c.of(*p).as_ref().err()).collect();
    match why[..] {
        [a, b] if *a == ctl_caldav::none_found(Part::Calendar) && *b == ctl_caldav::none_found(Part::Contacts) => Some(tr("No calendars or contacts found at this address")),
        [a, b] if a == b => Some(a.clone()),
        [a, b] => Some(format!("{a}\n{b}")),
        _ => None,
    }
}

/// A new password for an account that is here. None: it was removed
/// meanwhile. False: the vault did not take it, the old one stays. Its
/// calendars and what waits to be sent are not touched. The caller saves
fn renew(s: &mut Store, id: &str, set_pass: impl FnOnce(&str) -> bool) -> Option<bool> {
    let a = s.data.accounts.iter_mut().find(|a| a.id == id)?;
    let kept = set_pass(id);
    if kept {
        a.error.clear();
        a.card_error.clear();
    }
    Some(kept)
}

/// The parts to try a new password on, and the one whose error is told: what
/// the account is used for. One used for nothing is asked for both: either
/// may be all that its server has
fn asked_for(a: &Account) -> (Vec<Part>, Part) {
    match (a.cal, a.contacts) {
        (true, true) => (PARTS.to_vec(), Part::Calendar),
        (false, true) => (vec![Part::Contacts], Part::Contacts),
        (true, false) => (vec![Part::Calendar], Part::Calendar),
        (false, false) => (PARTS.to_vec(), Part::Calendar),
    }
}

/// What a check says of a new password: which of `on` did not take it, and
/// why. Err: no part did
fn took(c: Checked, on: &[Part], main: Part) -> Result<Vec<(Part, String)>, String> {
    let bad = on.iter().filter_map(|p| Some((*p, c.of(*p).clone().err()?))).collect();
    c.took(main).map(|_| bad)
}

/// ...on the account's page, until its next sync knows better
fn not_taken(s: &mut Store, id: &str, bad: &[(Part, String)]) {
    let Some(a) = s.data.accounts.iter_mut().find(|a| a.id == id) else { return };
    for (part, e) in bad {
        match part {
            Part::Calendar => a.error = e.clone(),
            Part::Contacts => a.card_error = e.clone(),
        }
    }
}

fn changed_text(bad: &[(Part, String)]) -> Vec<String> {
    if bad.is_empty() {
        return vec![tr("Password changed")];
    }
    bad.iter().map(|(part, e)| trf("Password changed. %1: %2", &[&ctl_caldav::part_name(*part), e])).collect()
}

/// `asked_for`, without a part that may not use the network: it did not
/// refuse the password. When none may, that is the answer
fn to_try(a: &Account, may: impl Fn(Part) -> bool) -> (Vec<Part>, Part) {
    let (parts, main) = asked_for(a);
    let free: Vec<Part> = parts.iter().copied().filter(|p| may(*p)).collect();
    match free[..] {
        [] => (parts, main),
        [first, ..] => (free, first),
    }
}

/// `status`, or why nothing syncs at all
pub fn shown_status(a: &Account, now: DateTime<Local>) -> (String, bool) {
    status_of(a, controller::removed("calendar"), now)
}

/// `gone`: the Calendar app is not there. The contacts sync without it
fn status_of(a: &Account, gone: bool, now: DateTime<Local>) -> (String, bool) {
    let cal = a.cal && !gone;
    if !cal && !a.contacts {
        return (if a.cal { tr("Calendar is not installed") } else { tr("Not used") }, false);
    }
    let used: Vec<(Part, &str, i64)> = [(cal, Part::Calendar, a.error.as_str(), a.last_sync), (a.contacts, Part::Contacts, a.card_error.as_str(), a.card_sync)].into_iter().filter(|u| u.0).map(|u| (u.1, u.2, u.3)).collect();
    let ask = ctl_caldav::no_pass();
    let bad: Vec<_> = used.iter().filter(|u| !u.1.is_empty()).collect();
    let error = match bad[..] {
        // it is on one part, and true for all
        _ if a.error == ask || a.card_error == ask => ask,
        [(_, one, _), (_, two, _)] if one == two => one.to_string(),
        [(_, one, _)] if used.len() == 1 => one.to_string(),
        _ => bad.iter().map(|(part, e, _)| format!("{}: {e}", ctl_caldav::part_name(*part))).collect::<Vec<_>>().join("\n"),
    };
    let last_sync = used.iter().map(|u| u.2).min().unwrap_or(0);
    status(&Account { error, last_sync, ..a.clone() }, now)
}

/// "Last sync: 10:42", "Last sync: Dec 3", what went wrong (true), or "Not
/// synced yet"
fn status(a: &Account, now: DateTime<Local>) -> (String, bool) {
    if !a.error.is_empty() {
        return (a.error.clone(), true);
    }
    let at = DateTime::from_timestamp(a.last_sync, 0).filter(|_| a.last_sync != 0).map(|t| t.with_timezone(&Local));
    let Some(at) = at else { return (tr("Not synced yet"), false) };
    let when = if at.date_naive() == now.date_naive() { at.format("%H:%M").to_string() } else { crate::calendar::short_label(at.date_naive()) };
    (trf("Last sync: %1", &[&when]), false)
}

/// Changes of the calendars that go with the account, and those that do not:
/// an event on its way into it from the phone, or from another account,
/// comes back
fn unsent(d: &Data, id: &str) -> (usize, usize) {
    let ours = |cal: &str| d.account_cals.iter().any(|c| c.id == cal && c.account == id);
    let returns = |p: &crate::store::Pending| (p.own && p.is_new) || d.pending.iter().filter_map(|h| h.moved.as_ref()).any(|m| m.cal == p.cal && m.href == p.href);
    let (back, lost): (Vec<_>, Vec<_>) = d.pending.iter().filter(|p| ours(&p.cal)).partition(|p| returns(p));
    (lost.len(), back.len())
}

/// The same for its contacts: one the server does not have yet comes back
fn unsent_cards(d: &Data, id: &str) -> (usize, usize) {
    let ours = |book: &str| d.books.iter().any(|b| b.id == book && b.account == id);
    let (back, lost): (Vec<_>, Vec<_>) = d.card_changes.iter().filter(|c| ours(&c.book)).partition(|c| c.is_new);
    (lost.len(), back.len())
}

/// One sentence for the changes that are lost. `both`: the account has
/// contacts too, so it says what was changed
fn lost_text(part: Part, both: bool, n: usize) -> Option<String> {
    let count = n.to_string();
    let count = &[count.as_str()];
    Some(match (n, part, both) {
        (0, ..) => return None,
        (1, Part::Contacts, _) => tr("1 change to a contact was not sent yet. It will be lost."),
        (_, Part::Contacts, _) => trf("%1 changes to contacts were not sent yet. They will be lost.", count),
        (1, _, true) => tr("1 change to an event was not sent yet. It will be lost."),
        (_, _, true) => trf("%1 changes to events were not sent yet. They will be lost.", count),
        (1, ..) => tr("1 change made on this phone was not sent yet. It will be lost."),
        _ => trf("%1 changes made on this phone were not sent yet. They will be lost.", count),
    })
}

/// What leaves the phone with these parts
pub fn leaves(cal: bool, contacts: bool) -> String {
    match (cal, contacts) {
        (true, true) => tr("Its events and contacts leave this phone"),
        (true, false) => tr("Its events leave this phone"),
        (false, true) => tr("Its contacts leave this phone"),
        (false, false) => String::new(),
    }
}

fn leaves_text(cal: bool, contacts: bool) -> String {
    match (cal, contacts) {
        (true, true) => tr("Its events and contacts leave this phone. Nothing is deleted on the server."),
        (true, false) => tr("Its events leave this phone. Nothing is deleted on the server."),
        (false, true) => tr("Its contacts leave this phone. Nothing is deleted on the server."),
        (false, false) => tr("Nothing is deleted on the server."),
    }
}

/// The question before an account goes: title and text
fn question(d: &Data, id: &str) -> Option<(String, String)> {
    let a = d.accounts.iter().find(|a| a.id == id)?;
    let text = format!("{}\n{}", a.user, leaves_text(a.cal, a.contacts));
    let lost = [lost_text(Part::Calendar, a.contacts, unsent(d, id).0), lost_text(Part::Contacts, true, unsent_cards(d, id).0)];
    let lost: Vec<String> = lost.into_iter().flatten().collect();
    let text = if lost.is_empty() { text } else { format!("{text}\n\n{}", lost.join("\n")) };
    Some((trf("Remove %1?", &[&a.label]), text))
}

/// The question before a part is switched off. None: nothing waits to be
/// sent, so there is nothing to ask
fn off_question(d: &Data, id: &str, part: Part) -> Option<(String, String)> {
    let a = d.accounts.iter().find(|a| a.id == id)?;
    let (title, leaves, (lost, back)) = match part {
        Part::Calendar => (tr("Turn off Calendar?"), leaves_text(true, false), unsent(d, id)),
        Part::Contacts => (tr("Turn off Contacts?"), leaves_text(false, true), unsent_cards(d, id)),
    };
    let kept = match (back, part) {
        (0, _) => None,
        (1, Part::Calendar) => Some(tr("1 new event was not sent yet. It is kept on this phone.")),
        (1, Part::Contacts) => Some(tr("1 new contact was not sent yet. It is kept on this phone.")),
        (n, Part::Calendar) => Some(trf("%1 new events were not sent yet. They are kept on this phone.", &[&n.to_string()])),
        (n, Part::Contacts) => Some(trf("%1 new contacts were not sent yet. They are kept on this phone.", &[&n.to_string()])),
    };
    let waits: Vec<String> = [lost_text(part, true, lost), kept].into_iter().flatten().collect();
    (!waits.is_empty()).then(|| (title, format!("{}\n{leaves}\n\n{}", a.user, waits.join("\n"))))
}

/// The words for the contacts that are the phone's own again
fn back_people(names: &[String]) -> Option<String> {
    let few = names.iter().take(3).map(|n| format!("“{n}”")).collect::<Vec<_>>().join(", ");
    match names.len() {
        0 => None,
        1 => Some(trf("“%1” was not on the server yet. It is kept on this phone.", &[&names[0]])),
        2 | 3 => Some(trf("%1 were not on the server yet. They are kept on this phone.", &[&few])),
        n => Some(trf("%1 were not on the server yet. They are kept on this phone.", &[&trf("%1 and %2 more", &[&few, &(n - 3).to_string()])])),
    }
}

/// The words for the events that came back from a removed account
fn back_text(d: &Data, back: &[Event]) -> Vec<String> {
    if back.len() > 3 {
        return vec![trf("%1 events were not on the server yet. They are back where they were.", &[&back.len().to_string()])];
    }
    let name = |cal: &str| d.account_cals.iter().find(|c| c.id == cal).map(|c| c.name.clone());
    back.iter()
        .map(|e| match name(&e.cal) {
            Some(cal) => trf("“%1” was not moved yet. It is back in %2.", &[&e.title, &cal]),
            None => trf("“%1” was not on the server yet. It is kept on this phone.", &[&e.title]),
        })
        .collect()
}

// ---- on the screen ----

/// Closes the sheet and the question. A look for a part goes on. A check
/// still running is not wanted any more: its answer adds nothing. Touches no
/// state, so it can be called from anywhere
fn close(ui: &AppWindow) {
    CHECKS.with(|c| c.borrow_mut().cancel());
    let g = ui.global::<Settings>();
    g.set_acc_open(false);
    g.set_acc_checking(false);
    g.set_acc_error("".into());
    g.set_acc_ask_id("".into());
    g.set_acc_change_id("".into());
}

/// Settings shows `page` now: a sheet that belongs to another one closes
pub fn page_shown(ui: &AppWindow, page: &str) {
    let g = ui.global::<Settings>();
    let open = page.strip_prefix("account:");
    WHY.with(|w| w.borrow_mut().retain(|(id, _), _| open == Some(id)));
    let of = |key: slint::SharedString| open == Some(key.strip_prefix(OFF).and_then(read_key).map_or(key.as_str(), |k| k.1));
    let (change, ask) = (g.get_acc_change_id(), g.get_acc_ask_id());
    let sheet = !g.get_acc_open() || if change.is_empty() { page == "accounts" } else { of(change) };
    if !sheet || !(ask.is_empty() || of(ask)) {
        close(ui);
    }
}

/// The "Add account" row
pub fn open_add(ui: &AppWindow) {
    close(ui);
    ui.global::<Settings>().set_acc_open(true);
}

/// The "Change password" row
pub fn open_change(ui: &AppWindow, st: &State, id: &str) {
    let Some(a) = st.store.data.accounts.iter().find(|a| a.id == id) else { return };
    close(ui);
    let g = ui.global::<Settings>();
    g.set_acc_user(a.user.as_str().into());
    g.set_acc_server(a.server.as_str().into());
    g.set_acc_change_id(id.into());
    g.set_acc_open(true);
}

/// The "Remove account" row
pub fn ask_remove(ui: &AppWindow, st: &State, id: &str) {
    let Some((title, text)) = question(&st.store.data, id) else { return };
    let g = ui.global::<Settings>();
    g.set_acc_ask_title(title.into());
    g.set_acc_ask_text(text.into());
    g.set_acc_ask_id(id.into());
}

/// The "Sync now" row. Call it with the state free
pub fn sync(ui: &AppWindow, st: &Shared, id: &str) {
    // says so by itself when it cannot (no permission, vault locked).
    // While another account syncs, this one is next
    ctl_caldav::sync_now(st, id);
    synced(ui);
}

/// A sync began, wrote something, or ended: the page shows it
pub fn synced(ui: &AppWindow) {
    if on_screen(ui) {
        crate::ctl_settings::refresh_accounts(ui);
    }
}

fn on_screen(ui: &AppWindow) -> bool {
    let sh = ui.global::<Shell>();
    sh.get_app_open() && sh.get_app_id() == "settings"
}

/// The sheet's Add: looks at what was typed, then asks the server
fn add(ui: &AppWindow, st: &Shared, user: &str, server: &str, pass: String) {
    let g = ui.global::<Settings>();
    if CHECKS.with(|c| c.borrow().running.is_some()) {
        return;
    }
    let form = match st.try_borrow() {
        Ok(s) => read_form(&s.store.data.accounts, user, server, &pass),
        Err(_) => return,
    };
    let form = match form {
        Ok(f) => f,
        Err(e) => return g.set_acc_error(e.into()),
    };
    let Some(n) = CHECKS.with(|c| c.borrow_mut().start()) else { return };
    g.set_acc_error("".into());
    g.set_acc_checking(true);
    let a = Account { user: form.user.clone(), server: form.server.clone(), ..Default::default() };
    ctl_caldav::check(a, pass.clone(), PARTS.to_vec(), move |r| answered(n, form, pass, r));
}

/// The server's answer, on the interface thread
fn answered(n: u64, form: Form, pass: String, r: Result<Checked, String>) {
    if !CHECKS.with(|c| c.borrow_mut().finish(n)) {
        return;
    }
    let (Some(ui), Some(st)) = (controller::ui_handle(), controller::shared()) else { return };
    // Settings was left meanwhile: as if cancelled
    if !on_screen(&ui) {
        return close(&ui);
    }
    let g = ui.global::<Settings>();
    g.set_acc_checking(false);
    let fail = |e: String| g.set_acc_error(e.into());
    let found = match r {
        Ok(c) => c,
        Err(e) => return fail(e),
    };
    if let Some(e) = found_nothing(&found) {
        return fail(e);
    }
    let Ok(mut s) = st.try_borrow_mut() else { return fail(tr("The account could not be added. Try again")) };
    let (id, new) = match keep(&mut s.store, &form, &found, |id| accounts::set_pass(id, Some(&pass))) {
        Ok(x) => x,
        Err(Refused::Known) => return fail(known()),
        Err(Refused::Password) => return fail(no_vault()),
    };
    s.store.save_all();
    show_added(&ui, &s, &id, &found);
    // a new contact can be saved there now
    crate::ctl_comm::push(&ui, &s);
    drop(s);
    first_sync(id, new);
}

/// The account's page, right after it was added: its switches say what was
/// found, and why the other part is off
pub fn show_added(ui: &AppWindow, st: &State, id: &str, found: &Checked) {
    close(ui);
    WHY.with(|w| w.borrow_mut().extend(PARTS.into_iter().filter_map(|p| Some(((id.to_string(), p), found.of(p).clone().err()?)))));
    crate::ctl_settings::push_page(ui, st, &format!("account:{id}"));
    tell(tr("Account added"));
}

/// The first sync of an account's new calendars, once the files left under
/// their ids are gone: they must not be taken for theirs, whoever asks. Goes
/// on if the page is left
fn first_sync(id: String, new: Vec<String>) {
    ctl_caldav::hold(&id);
    crate::bg(move || {
        crate::calcache::forget(&new);
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(st) = controller::shared() {
                ctl_caldav::release(&st, &id);
            }
        });
    });
}

/// The sheet's Save: asks the account's server about the new password
fn change(ui: &AppWindow, st: &Shared, id: &str, pass: String) {
    let g = ui.global::<Settings>();
    if CHECKS.with(|c| c.borrow().running.is_some()) {
        return;
    }
    let a = match st.try_borrow() {
        Ok(s) => s.store.data.accounts.iter().find(|a| a.id == id).cloned(),
        Err(_) => return,
    };
    let Some(a) = a else { return close(ui) };
    if pass.is_empty() {
        return g.set_acc_error(tr("Write the password").into());
    }
    let Some(n) = CHECKS.with(|c| c.borrow_mut().start()) else { return };
    g.set_acc_error("".into());
    g.set_acc_checking(true);
    let (parts, main) = to_try(&a, ctl_caldav::permitted);
    let id = a.id.clone();
    let on: Vec<Part> = parts.iter().copied().filter(|p| ctl_caldav::is_on(&a, *p)).collect();
    ctl_caldav::check(a, pass.clone(), parts, move |r| change_answered(n, id, pass, r.and_then(|c| took(c, &on, main))));
}

/// The server's answer, on the interface thread. Until the vault has the
/// new password the old one stays. `r`: the parts that did not take it
fn change_answered(n: u64, id: String, pass: String, r: Result<Vec<(Part, String)>, String>) {
    if !CHECKS.with(|c| c.borrow_mut().finish(n)) {
        return;
    }
    let (Some(ui), Some(st)) = (controller::ui_handle(), controller::shared()) else { return };
    if !on_screen(&ui) {
        return close(&ui);
    }
    let g = ui.global::<Settings>();
    g.set_acc_checking(false);
    let fail = |e: String| g.set_acc_error(e.into());
    let bad = match r {
        Ok(bad) => bad,
        Err(e) => return fail(e),
    };
    let not_saved = || tr("The password could not be saved. The old one is still in use");
    let Ok(mut s) = st.try_borrow_mut() else { return fail(not_saved()) };
    let kept = renew(&mut s.store, &id, |id| accounts::set_pass(id, Some(&pass)));
    if kept == Some(true) {
        not_taken(&mut s.store, &id, &bad);
        s.store.save();
    }
    drop(s);
    match kept {
        None => close(&ui),
        Some(false) => fail(locked().unwrap_or_else(not_saved)),
        Some(true) => {
            close(&ui);
            changed_text(&bad).into_iter().for_each(tell);
            ctl_caldav::new_pass(&id);
            // one that runs still has the old password: once more after it
            ctl_caldav::sync_account(&st, &id, false);
            synced(&ui);
        }
    }
}

/// Why the vault did not take a new account's password
fn no_vault() -> String {
    locked().unwrap_or_else(|| tr("The password could not be saved, so the account was not added"))
}

/// What to do when the vault is locked. None: it is not
fn locked() -> Option<String> {
    #[cfg(feature = "native")]
    if !crate::vault::unlocked() {
        return Some(tr("Saved passwords are locked. Lock the phone, unlock it and try again"));
    }
    None
}

/// The question's Remove
fn remove(ui: &AppWindow, st: &Shared, id: &str) {
    close(ui);
    let Ok(mut s) = st.try_borrow_mut() else { return };
    if !s.store.data.accounts.iter().any(|a| a.id == id) {
        return;
    }
    let gone = s.store.remove_account(id);
    s.store.save_all();
    let forgotten = accounts::set_pass(id, None);
    LOOKS.with(|l| l.borrow_mut().cancel(id));
    let back = came_back(&s.store.data, &gone);
    controller::push_calendar(ui, &s);
    // its contacts leave the lists, and names the calls and messages
    crate::ctl_comm::push(ui, &s);
    crate::ctl_settings::account_gone(ui, &s, id);
    drop(s);
    crate::bg(move || crate::calcache::forget(&gone.cals));
    tell(tr("Account removed"));
    if !forgotten {
        tell(tr("Its password could not be erased from this phone"));
    }
    back.into_iter().for_each(tell);
    ctl_caldav::changed(st);
}

fn came_back(d: &Data, gone: &Removed) -> Vec<String> {
    let mut v = back_text(d, &gone.back);
    v.extend(back_people(&gone.contacts));
    v
}

/// A switch on an account's page. False: it is not one of these. Call it
/// with the state free
pub fn toggled(ui: &AppWindow, st: &Shared, key: &str, on: bool) -> bool {
    if let Some(book) = key.strip_prefix(BOOK) {
        show_book(ui, st, book, on);
        return true;
    }
    let Some((part, id)) = key.strip_prefix(PART).and_then(read_key) else { return false };
    if LOOKS.with(|l| l.borrow().on(id, part)) {
        LOOKS.with(|l| l.borrow_mut().cancel(id));
        crate::ctl_settings::refresh(ui);
    } else if on {
        look(ui, st, id, part);
    } else {
        let ask = st.try_borrow().ok().and_then(|s| off_question(&s.store.data, id, part));
        let Some((title, text)) = ask else {
            switch_off(ui, st, id, part);
            return true;
        };
        let g = ui.global::<Settings>();
        g.set_acc_ask_title(title.into());
        g.set_acc_ask_text(text.into());
        // the dialog's button is "Turn off": this account stays
        g.set_acc_change_id(id.into());
        g.set_acc_ask_id(key_of(OFF, part, id).into());
    }
    true
}

/// The question's "Turn off", with what is after `OFF` in its key
pub fn off_confirmed(ui: &AppWindow, st: &Shared, rest: &str) {
    close(ui);
    if let Some((part, id)) = read_key(rest) {
        switch_off(ui, st, id, part);
    }
}

fn switch_off(ui: &AppWindow, st: &Shared, id: &str, part: Part) {
    let Ok(mut s) = st.try_borrow_mut() else { return };
    let gone = turn_off(&mut s.store, id, part);
    s.store.save_all();
    WHY.with(|w| w.borrow_mut().remove(&(id.to_string(), part)));
    let back = came_back(&s.store.data, &gone);
    match part {
        Part::Calendar => controller::push_calendar(ui, &s),
        // names are in the calls and the messages too
        Part::Contacts => crate::ctl_comm::push(ui, &s),
    }
    crate::ctl_settings::reshow(ui, &s);
    drop(s);
    back.into_iter().for_each(tell);
    if part == Part::Calendar {
        crate::bg(move || crate::calcache::forget(&gone.cals));
        // an event that went back to another account may wait there
        ctl_caldav::changed(st);
    }
}

/// A part is switched on: is there something for it on the server? The
/// switch is on for good only when there is
fn look(ui: &AppWindow, st: &Shared, id: &str, part: Part) {
    let a = st.try_borrow().ok().and_then(|s| s.store.data.accounts.iter().find(|a| a.id == id).cloned());
    let Some(a) = a else { return };
    let pass = if ctl_caldav::permitted(part) {
        accounts::pass(id).ok_or_else(|| locked().unwrap_or_else(ctl_caldav::no_pass))
    } else {
        Err(ctl_caldav::no_perm(&[part]))
    };
    let pass = match pass {
        Ok(p) => p,
        Err(e) => return stays_off(ui, &a, part, e),
    };
    if let Some(n) = look_begins(ui, id, part) {
        ctl_caldav::check(a, pass, vec![part], move |r| looked(n, r.and_then(|c| c.took(part))));
    }
}

/// None: another look is running, which is said
pub fn look_begins(ui: &AppWindow, id: &str, part: Part) -> Option<u64> {
    let n = LOOKS.with(|l| l.borrow_mut().start(id, part));
    match n {
        Some(_) => {
            WHY.with(|w| w.borrow_mut().remove(&(id.to_string(), part)));
            crate::ctl_settings::refresh(ui);
        }
        None => tell(tr("Another switch is still being turned on. Try again in a moment")),
    }
    n
}

/// The server's answer, on the interface thread
pub fn looked(n: u64, r: Result<Found, String>) {
    let (Some(ui), Some(st)) = (controller::ui_handle(), controller::shared()) else { return };
    let Ok(mut s) = st.try_borrow_mut() else {
        return slint::Timer::single_shot(std::time::Duration::from_millis(500), move || looked(n, r));
    };
    let was = LOOKS.with(|l| l.borrow_mut().finish(n));
    let Some((id, part)) = was.clone() else { return };
    let done = look_answered(&mut s.store, was.as_ref(), r);
    let a = s.store.data.accounts.iter().find(|a| a.id == id).cloned();
    match (done, a) {
        (Looked::On(new), _) => {
            s.store.save_all();
            match part {
                Part::Calendar => controller::push_calendar(&ui, &s),
                Part::Contacts => crate::ctl_comm::push(&ui, &s),
            }
            drop(s);
            match part {
                Part::Calendar => first_sync(id, new),
                Part::Contacts => ctl_caldav::sync_books(&st, &id, true),
            }
            synced(&ui);
        }
        (Looked::Off(e), Some(a)) => {
            drop(s);
            stays_off(&ui, &a, part, e);
        }
        _ => {}
    }
}

/// Says why, under the switch or, when the page was left, in a message
fn stays_off(ui: &AppWindow, a: &Account, part: Part, why: String) {
    if on_screen(ui) && crate::ctl_settings::account_open(&a.id) {
        WHY.with(|w| w.borrow_mut().insert((a.id.clone(), part), why));
        crate::ctl_settings::refresh(ui);
    } else {
        tell(format!("{} ({}): {why}", ctl_caldav::called(a), ctl_caldav::part_name(part)));
    }
}

/// The switch of an address book: hidden, its contacts are not shown and not
/// asked for. What waits for it still goes up
fn show_book(ui: &AppWindow, st: &Shared, book: &str, on: bool) {
    let Ok(mut s) = st.try_borrow_mut() else { return };
    let Some(b) = s.store.data.books.iter_mut().find(|b| b.id == book) else { return };
    b.shown = on;
    let account = b.account.clone();
    s.store.save();
    crate::ctl_comm::push(ui, &s);
    crate::ctl_settings::reshow(ui, &s);
    drop(s);
    // what it missed meanwhile
    if on {
        ctl_caldav::sync_books(st, &account, false);
    }
}

pub fn wire(ui: &AppWindow, st: &Shared) {
    let g = ui.global::<Settings>();
    g.on_acc_hint(|user| {
        // `preset`'s own words, written here for the translations
        if accounts::preset(&user).is_some() { tr("Use an app password").into() } else { "".into() }
    });
    let (w, s) = (ui.as_weak(), st.clone());
    g.on_add_account(move |user, server, pass| {
        if let Some(ui) = w.upgrade() {
            add(&ui, &s, &user, &server, pass.to_string());
        }
    });
    let (w, s) = (ui.as_weak(), st.clone());
    g.on_change_password(move |id, pass| {
        if let Some(ui) = w.upgrade() {
            change(&ui, &s, &id, pass.to_string());
        }
    });
    let (w, s) = (ui.as_weak(), st.clone());
    g.on_remove_account(move |id| {
        if let Some(ui) = w.upgrade() {
            remove(&ui, &s, &id);
        }
    });
    let w = ui.as_weak();
    g.on_acc_close(move || {
        if let Some(ui) = w.upgrade() {
            close(&ui);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caldav::RemoteCal;
    use crate::store::Data;

    fn account(server: &str, user: &str) -> Account {
        Account { kind: "caldav".into(), server: server.into(), user: user.into(), cal: true, ..Default::default() }
    }
    fn found(names: &[&str]) -> Found {
        let calendars = names.iter().map(|n| RemoteCal { href: format!("https://dav.example.org/ada/{n}/"), name: n.to_string(), writable: true, ..Default::default() }).collect();
        Found { principal: "https://dav.example.org/p/ada/".into(), home: "https://dav.example.org/ada/".into(), calendars }
    }
    fn form(server: &str) -> Form {
        Form { user: "ada".into(), server: server.into() }
    }

    /// `super::keep` for a server with only calendars
    fn keep(s: &mut Store, f: &Form, found: &Found, set_pass: impl FnOnce(&str) -> bool) -> Result<(String, Vec<String>), Refused> {
        super::keep(s, f, &checked(Ok(found.clone()), Err(ctl_caldav::none_found(Part::Contacts))), set_pass)
    }
    fn checked(calendars: Result<Found, String>, books: Result<Found, String>) -> Checked {
        Checked { calendars, books }
    }
    fn no(part: Part) -> Result<Found, String> {
        Err(ctl_caldav::none_found(part))
    }
    /// Address books are found at a home of their own
    fn found_books(names: &[&str]) -> Found {
        Found { home: "https://dav.example.org/cards/ada/".into(), ..found(names) }
    }
    /// Both parts are on, each with a "Home" (a1/c1, a1/b1)
    fn with_both() -> Store {
        let mut s = Store::memory(Data::default());
        super::keep(&mut s, &form("https://dav.example.org/"), &checked(Ok(found(&["Home"])), Ok(found_books(&["Home"]))), |_| true).unwrap();
        s
    }
    fn ada(name: &str) -> crate::vcard::Edit {
        crate::vcard::Edit { name: name.into(), numbers: vec![crate::vcard::Wanted { number: "+39333".into(), label: "mobile".into(), from: None }] }
    }

    #[test]
    fn one_part_is_enough() {
        let state = |s: &Store| {
            let a = &s.data.accounts[0];
            (a.cal, a.contacts, a.home.clone(), a.card_home.clone(), s.data.account_cals.len(), s.data.books.len())
        };
        let (cals, cards) = ("https://dav.example.org/ada/".to_string(), "https://dav.example.org/cards/ada/".to_string());
        let add = |c: &Checked| {
            assert_eq!(found_nothing(c), None);
            let mut s = Store::memory(Data::default());
            super::keep(&mut s, &form("https://dav.example.org/"), c, |_| true).unwrap();
            s
        };
        let there = || Ok(found(&["Home"]));
        assert_eq!(state(&add(&checked(there(), Ok(found_books(&["A", "B"]))))), (true, true, cals.clone(), cards.clone(), 1, 2));
        for why in [no(Part::Contacts), Err("The server did not answer".into()), Err("Wrong username or password".into())] {
            assert_eq!(state(&add(&checked(there(), why))), (true, false, cals.clone(), String::new(), 1, 0));
        }
        let mut s = add(&checked(no(Part::Calendar), Ok(found_books(&["A"]))));
        assert_eq!(state(&s), (false, true, String::new(), cards, 0, 1));
        // the same one again, known by its principal
        let other = Form { user: "ada@example.org".into(), server: "https://example.org/".into() };
        assert_eq!(super::keep(&mut s, &other, &checked(no(Part::Calendar), Ok(found_books(&["A"]))), |_| true), Err(Refused::Known));
    }

    #[test]
    fn neither_is_an_error() {
        let none = "No calendars or contacts found at this address";
        assert_eq!(found_nothing(&checked(no(Part::Calendar), no(Part::Contacts))).as_deref(), Some(none));
        let down = || Err("The server did not answer".to_string());
        assert_eq!(found_nothing(&checked(down(), down())).as_deref(), Some("The server did not answer"));
        assert_eq!(found_nothing(&checked(no(Part::Calendar), down())).as_deref(), Some("No calendars found at this address\nThe server did not answer"));
    }

    #[test]
    fn an_account_of_before_has_contacts_off() {
        let old = r#"{"accounts":[{"id":"a1","kind":"caldav","label":"Fastmail","user":"ada","server":"https://dav.example.org/","principal":"p","home":"h","cal":true,"last_sync":7,"error":""}],"account_cals":[{"id":"a1/c1","account":"a1","href":"https://dav.example.org/ada/Home/","name":"Home","writable":true,"shown":true,"sync_token":"t"}]}"#;
        let mut v = serde_json::to_value(Data::default()).unwrap();
        v.as_object_mut().unwrap().extend(serde_json::from_str::<serde_json::Map<_, _>>(old).unwrap());
        let s = Store::memory(serde_json::from_value(v).unwrap());
        let a = &s.data.accounts[0];
        let on: Vec<_> = switches(a, false).iter().map(|p| (p.key.clone(), p.on)).collect();
        assert_eq!(on, [("acc:part:calendar:a1".to_string(), true), ("acc:part:contacts:a1".to_string(), false)]);
        assert_eq!((a.last_sync, s.data.account_cals[0].sync_token.as_str()), (7, "t"), "the calendars are not touched");
        assert!(books(&s.data, "a1").0.is_empty());
        // on or off, the app itself may be missing
        for cal in [true, false] {
            assert_eq!(switches(&Account { cal, ..a.clone() }, true)[0].note, "Calendar is not installed");
        }
    }

    #[test]
    fn switching_contacts_on_looks_for_books() {
        let mut s = Store::memory(Data::default());
        keep(&mut s, &form("https://dav.example.org/"), &found(&["Home"]), |_| true).unwrap();
        s.data.accounts[0].last_sync = 7;
        let before = s.data.accounts[0].clone();
        let mut l = Looks::default();
        let go = |s: &mut Store, l: &mut Looks, n: u64, r| {
            let was = l.finish(n);
            look_answered(s, was.as_ref(), r)
        };

        let n = l.start("a1", Part::Contacts).unwrap();
        assert_eq!((l.start("a1", Part::Contacts), l.start("a2", Part::Calendar)), (None, None), "one at a time");
        assert!(l.on("a1", Part::Contacts) && !l.on("a1", Part::Calendar));
        assert_eq!(go(&mut s, &mut l, n, Err("No network".into())), Looked::Off("No network".into()));
        let n = l.start("a1", Part::Contacts).unwrap();
        assert_eq!(go(&mut s, &mut l, n, Ok(found_books(&[]))), Looked::Off("No contacts found at this address".into()));
        // switched off again while it looked, then on: only the last counts
        let late = l.start("a1", Part::Contacts).unwrap();
        l.cancel("a1");
        let n = l.start("a1", Part::Contacts).unwrap();
        assert_eq!(go(&mut s, &mut l, late, Ok(found_books(&["Home"]))), Looked::Late);
        assert_eq!(s.data.accounts[0], before, "off until something was found");
        assert!(s.data.books.is_empty());

        s.data.accounts[0].card_error = "No network".into();
        assert_eq!(go(&mut s, &mut l, n, Ok(found_books(&["Home", "Work"]))), Looked::On(vec![]));
        let a = &s.data.accounts[0];
        assert_eq!((a.contacts, a.card_home.as_str(), a.card_error.as_str(), a.card_sync), (true, "https://dav.example.org/cards/ada/", "", 0));
        assert_eq!((a.cal, a.last_sync, &a.home, &a.principal), (true, 7, &before.home, &before.principal), "the calendars stay as they are");
        assert_eq!(s.data.books.len(), 2);

        // the account went meanwhile
        let n = l.start("a1", Part::Contacts).unwrap();
        let _ = s.remove_account("a1");
        assert_eq!(go(&mut s, &mut l, n, Ok(found_books(&["Home"]))), Looked::Late);
        assert!(s.data.books.is_empty());
    }

    #[test]
    fn calendar_comes_back_on_with_new_files() {
        let mut s = with_both();
        assert_eq!(turn_off(&mut s, "a1", Part::Calendar).cals, ["a1/c1"]);
        assert_eq!(turn_on(&mut s, "a1", Part::Calendar, &found(&["Home"])), ["a1/c2"], "an id is not given twice");
        assert!(s.data.accounts[0].cal && s.data.accounts[0].contacts);
    }

    #[test]
    fn switching_off_asks_when_something_waits() {
        let mut s = with_both();
        assert_eq!((off_question(&s.data, "a1", Part::Calendar), off_question(&s.data, "a1", Part::Contacts)), (None, None));
        // the contacts' question does not count the calendars' changes
        s.queue(pending("a1/c1", "1"));
        assert_eq!(off_question(&s.data, "a1", Part::Contacts), None);
        assert_eq!(off_question(&s.data, "a1", Part::Calendar), Some(("Turn off Calendar?".into(), "ada\nIts events leave this phone. Nothing is deleted on the server.\n\n1 change to an event was not sent yet. It will be lost.".into())));

        s.save_person(0, "a1/b1", ada("Ada")).unwrap();
        s.data.card_changes.push(crate::store::CardChange { seq: 90, contact: 90, book: "a1/b1".into(), op: "delete".into(), ..Default::default() });
        let (title, text) = off_question(&s.data, "a1", Part::Contacts).unwrap();
        assert_eq!(title, "Turn off Contacts?");
        assert_eq!(text, "ada\nIts contacts leave this phone. Nothing is deleted on the server.\n\n1 change to a contact was not sent yet. It will be lost.\n1 new contact was not sent yet. It is kept on this phone.");

        // off: nothing is left to send, and the calendars' change still waits
        let gone = turn_off(&mut s, "a1", Part::Contacts);
        assert_eq!(gone.contacts, ["Ada"]);
        assert!(s.data.card_changes.is_empty() && s.data.books.is_empty() && !s.data.accounts[0].contacts);
        assert_eq!((s.data.contacts.len(), s.data.contacts[0].going.as_str(), s.data.pending.len()), (1, "", 1));
        turn_off(&mut s, "a1", Part::Calendar);
        assert!(s.data.pending.is_empty());
        assert_eq!(status_of(&s.data.accounts[0], false, Local::now()), ("Not used".into(), false));
        assert_eq!(s.data.accounts.len(), 1, "the account stays");
    }

    #[test]
    fn the_question_counts_both() {
        let mut s = with_both();
        let plain = "ada\nIts events and contacts leave this phone. Nothing is deleted on the server.";
        assert_eq!(question(&s.data, "a1").unwrap().1, plain);
        // a new contact comes back: not lost
        s.save_person(0, "a1/b1", ada("Ada")).unwrap();
        assert_eq!(question(&s.data, "a1").unwrap().1, plain);
        s.queue(pending("a1/c1", "1"));
        for n in 90..92 {
            s.data.card_changes.push(crate::store::CardChange { seq: n, contact: n, book: "a1/b1".into(), op: "put".into(), ..Default::default() });
        }
        assert_eq!(question(&s.data, "a1").unwrap().1, format!("{plain}\n\n1 change to an event was not sent yet. It will be lost.\n2 changes to contacts were not sent yet. They will be lost."));
        s.contacts_off("a1");
        s.data.accounts[0].cal = false;
        assert!(question(&s.data, "a1").unwrap().1.starts_with("ada\nNothing is deleted on the server."));
    }

    #[test]
    fn contacts_that_came_back_are_named() {
        let names = |n: &[&str]| back_people(&n.iter().map(|n| n.to_string()).collect::<Vec<_>>());
        assert_eq!(names(&[]), None);
        assert_eq!(names(&["Ada"]).as_deref(), Some("“Ada” was not on the server yet. It is kept on this phone."));
        assert_eq!(names(&["Ada", "Bob"]).as_deref(), Some("“Ada”, “Bob” were not on the server yet. They are kept on this phone."));
        assert_eq!(names(&["Ada", "Bob", "Cy", "Di", "Ed"]).as_deref(), Some("“Ada”, “Bob”, “Cy” and 2 more were not on the server yet. They are kept on this phone."));
    }

    #[test]
    fn both_errors_show() {
        let now = Local::now();
        let a = Account { contacts: true, error: "No network".into(), card_error: "The server did not answer".into(), last_sync: now.timestamp(), card_sync: now.timestamp(), ..account("https://dav.example.org/", "ada") };
        let shown = |a: &Account| status_of(a, false, now);
        assert_eq!(shown(&a), ("Calendar: No network\nContacts: The server did not answer".into(), true));
        assert_eq!(shown(&Account { card_error: "No network".into(), ..a.clone() }), ("No network".into(), true));
        assert_eq!(shown(&Account { error: String::new(), ..a.clone() }), ("Contacts: The server did not answer".into(), true));
        // a part that is off has nothing to say
        assert_eq!(shown(&Account { contacts: false, ..a.clone() }), ("No network".into(), true));
        assert_eq!(shown(&Account { cal: false, ..a.clone() }), ("The server did not answer".into(), true));
        // the last sync is that of the part that is behind
        let good = Account { error: String::new(), card_error: String::new(), ..a.clone() };
        let old = now - chrono::Duration::days(3);
        let line = format!("Last sync: {}", crate::calendar::short_label(old.date_naive()));
        assert_eq!(shown(&Account { card_sync: old.timestamp(), ..good.clone() }), (line.clone(), false));
        assert_eq!(shown(&Account { last_sync: old.timestamp(), ..good.clone() }), (line, false));
        assert_eq!(shown(&Account { card_sync: 0, ..good.clone() }), ("Not synced yet".into(), false));
        assert_eq!(shown(&Account { card_sync: 0, contacts: false, ..good }), (format!("Last sync: {}", now.format("%H:%M")), false));
    }

    #[test]
    fn a_missing_password_shows_whatever_is_on() {
        let ask = ctl_caldav::no_pass();
        let now = Local::now();
        let mut s = with_both();
        s.data.accounts[0].error = ask.clone();
        for gone in [false, true] {
            assert_eq!(status_of(&s.data.accounts[0], gone, now), (ask.clone(), true));
        }
        turn_off(&mut s, "a1", Part::Calendar);
        assert_eq!(status_of(&s.data.accounts[0], false, now), (ask.clone(), true));
        s.data.accounts[0].cal = true;
        turn_off(&mut s, "a1", Part::Contacts);
        assert_eq!(status_of(&s.data.accounts[0], false, now), (ask, true));
        // another error goes with its part
        let mut s = with_both();
        s.data.accounts[0].error = "No network".into();
        turn_off(&mut s, "a1", Part::Calendar);
        assert_eq!(status_of(&s.data.accounts[0], false, now), ("Not synced yet".into(), false));
    }

    #[test]
    fn a_password_only_one_part_took() {
        let wrong = || Err("Wrong username or password".to_string());
        let bad = took(checked(Ok(found(&["Home"])), wrong()), &PARTS, Part::Calendar).unwrap();
        assert_eq!(bad, [(Part::Contacts, "Wrong username or password".into())]);
        assert_eq!(changed_text(&bad), ["Password changed. Contacts: Wrong username or password"]);
        assert_eq!(changed_text(&[]), ["Password changed"]);
        assert_eq!(took(checked(wrong(), wrong()), &PARTS, Part::Calendar), Err("Wrong username or password".into()));
        // only its part was asked: the other did not refuse
        assert_eq!(took(checked(Err(String::new()), Ok(found_books(&["Home"]))), &[Part::Contacts], Part::Contacts), Ok(vec![]));

        // used for nothing: one that takes it is enough, and nothing is told
        let unused = Account { cal: false, ..account("https://dav.example.org/", "ada") };
        assert_eq!(asked_for(&unused), (PARTS.to_vec(), Part::Calendar));
        assert_eq!(took(checked(no(Part::Calendar), Ok(found_books(&["Home"]))), &[], Part::Calendar), Ok(vec![]));

        let mut s = with_both();
        s.data.accounts[0].error = "No network".into();
        assert_eq!(renew(&mut s, "a1", |_| true), Some(true));
        not_taken(&mut s, "a1", &bad);
        assert_eq!(status_of(&s.data.accounts[0], false, Local::now()), ("Contacts: Wrong username or password".into(), true));

        // a part that may not use the network is not asked
        let a = &s.data.accounts[0];
        assert_eq!(to_try(a, |p| p == Part::Contacts), (vec![Part::Contacts], Part::Contacts));
        assert_eq!(to_try(a, |_| true), (PARTS.to_vec(), Part::Calendar));
        assert_eq!(to_try(a, |_| false), (PARTS.to_vec(), Part::Calendar));
    }

    #[test]
    fn address_books_have_switches_when_there_is_a_choice() {
        let mut s = with_both();
        assert_eq!(books(&s.data, "a1"), (vec![("a1/b1".into(), "Home".into(), false, true)], false));
        // the only one is read only, and so hidden at first
        s.data.books[0].shown = false;
        s.data.books[0].writable = false;
        s.data.books[0].name = " ".into();
        assert_eq!(books(&s.data, "a1"), (vec![("a1/b1".into(), "Contacts".into(), true, false)], true));
        s.data.books[0].shown = true;
        s.set_books("a1", &found_books(&["Home", "Work"]).calendars);
        assert!(books(&s.data, "a1").1);
        assert!(books(&s.data, "a2").0.is_empty());
    }

    #[test]
    fn a_servers_address_is_cleaned() {
        for (typed, clean) in [
            ("cloud.example.org", "https://cloud.example.org/"),
            ("  https://Cloud.Example.org/dav  ", "https://cloud.example.org/dav"),
            ("https://ada:secret@cloud.example.org/dav/", "https://cloud.example.org/dav/"),
            ("ada:secret@cloud.example.org", "https://cloud.example.org/"),
            ("ada@cloud.example.org:8443", "https://cloud.example.org:8443/"),
            ("https://cloud.example.org:443/", "https://cloud.example.org/"),
            ("https://cloud.example.org/dav/?token=secret#secret", "https://cloud.example.org/dav/"),
            ("HTTPS://cloud.example.org", "https://cloud.example.org/"),
            ("http://localhost:5232/", "http://localhost:5232/"),
            ("http://127.0.0.1:5232", "http://127.0.0.1:5232/"),
        ] {
            assert_eq!(clean_server(typed).as_deref(), Ok(clean), "{typed}");
        }
        for typed in ["http://cloud.example.org/", "http://ada:secret@cloud.example.org", "http://localhost.example.org"] {
            assert_eq!(clean_server(typed), Err("This server needs https://".into()), "{typed}");
        }
        // not an address: refused, and the words never repeat what was typed
        for typed in ["", "   ", "ftp://cloud.example.org", "https://", "my server", "https://ada:se/cret@cloud.example.org"] {
            assert_eq!(clean_server(typed), Err("Write the server's address, like cloud.example.org".into()), "{typed}");
        }
    }

    #[test]
    fn the_same_account_twice() {
        let have = [account("https://cloud.example.org/dav", "ada"), account("https://caldav.icloud.com/", "ada@icloud.com")];
        for (server, user) in [
            ("https://cloud.example.org/dav", "ada"),
            ("https://cloud.example.org/dav/", "ada"),
            ("https://CLOUD.example.org:443/dav/", "ada"),
            ("https://caldav.icloud.com", "Ada@iCloud.com"),
        ] {
            assert!(is_known(&have, server, user), "{server} {user}");
        }
        for (server, user) in [
            ("https://cloud.example.org/dav", "bob"),
            ("https://cloud.example.org/dav", "Ada"),
            ("https://cloud.example.org:8443/dav", "ada"),
            ("https://cloud.example.org/other", "ada"),
            // a path is another one in capitals
            ("https://cloud.example.org/DAV", "ada"),
            ("https://caldav.icloud.com/", "ada"),
        ] {
            assert!(!is_known(&have, server, user), "{server} {user}");
        }
    }

    #[test]
    fn what_was_typed_is_looked_at_first() {
        let have = [account("https://cloud.example.org/", "ada")];
        assert_eq!(read_form(&have, " bob ", "ada:x@cloud.example.org", "pw"), Ok(Form { user: "bob".into(), server: "https://cloud.example.org/".into() }));
        // a known provider: its server, whatever is in the hidden field
        assert_eq!(read_form(&have, "ada@icloud.com", "left.example.org", "pw").unwrap().server, "https://caldav.icloud.com/");
        let no = |u, s, p| read_form(&have, u, s, p).unwrap_err();
        assert_eq!(no(" ", "cloud.example.org", "pw"), "Write your email or username");
        assert_eq!(no("bob", "", "pw"), "Write the server's address, like cloud.example.org");
        assert_eq!(no("bob", "cloud.example.org", ""), "Write the password");
        assert_eq!(no("ada", "Cloud.Example.org", "pw"), "This account is already here");
    }

    #[test]
    fn an_account_is_kept_only_with_its_password() {
        let mut s = Store::memory(Data::default());
        let r = keep(&mut s, &form("https://dav.example.org/"), &found(&["Home"]), |_| false);
        assert_eq!(r, Err(Refused::Password));
        assert!(s.data.accounts.is_empty() && s.data.account_cals.is_empty());

        let mut under = String::new();
        let (id, new) = keep(&mut s, &form("https://dav.example.org/"), &found(&["Home", "Work"]), |id| {
            under = id.into();
            true
        })
        .unwrap();
        assert_eq!(under, id, "the password is under the account's own id");
        assert_eq!(new.len(), 2, "files that may be left under these ids");
        let a = &s.data.accounts[0];
        assert_eq!((a.id.as_str(), a.kind.as_str(), a.label.as_str(), a.user.as_str(), a.cal, a.contacts, a.last_sync), (id.as_str(), "caldav", "dav.example.org", "ada", true, false, 0));
        assert_eq!((a.server.as_str(), a.home.as_str()), ("https://dav.example.org/", "https://dav.example.org/ada/"));
        assert_eq!(s.data.account_cals.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["Home", "Work"]);

        // added in the meantime
        assert_eq!(keep(&mut s, &form("https://dav.example.org"), &found(&["Home"]), |_| true), Err(Refused::Known));
        assert_eq!(s.data.accounts.len(), 1);
        // the same one, typed another way: the server gives the same principal
        let other = Form { user: "ada@example.org".into(), server: "https://example.org/".into() };
        assert_eq!(keep(&mut s, &other, &found(&["Home"]), |_| true), Err(Refused::Known));
        assert_eq!(s.data.accounts.len(), 1);
        // a principal nobody gave says nothing
        s.data.accounts[0].principal.clear();
        assert!(keep(&mut s, &other, &Found { principal: String::new(), ..found(&["Home"]) }, |_| true).is_ok());
    }

    #[test]
    fn a_new_password_changes_nothing_else() {
        let mut s = Store::memory(Data::default());
        let (id, _) = keep(&mut s, &form("https://dav.example.org/"), &found(&["Home"]), |_| true).unwrap();
        let cal = s.data.account_cals[0].id.clone();
        s.data.account_cals[0].sync_token = "t1".into();
        s.queue(pending(&cal, "1"));
        s.data.accounts[0].error = "Wrong username or password".into();
        let before = serde_json::to_string(&s.data).unwrap();

        assert_eq!(renew(&mut s, &id, |_| false), Some(false));
        assert_eq!(serde_json::to_string(&s.data).unwrap(), before, "the vault said no: all as it was");

        let mut under = String::new();
        assert_eq!(renew(&mut s, &id, |id| { under = id.into(); true }), Some(true));
        assert_eq!(under, id);
        assert_eq!(s.data.accounts[0].error, "");
        s.data.accounts[0].error = "Wrong username or password".into();
        assert_eq!(serde_json::to_string(&s.data).unwrap(), before, "calendars and queue stay");

        assert_eq!(renew(&mut s, "a9", |_| panic!("no password for an account that is gone")), None);
    }

    #[test]
    fn names_of_accounts() {
        assert_eq!(label("ada@icloud.com", "https://caldav.icloud.com/"), "iCloud");
        assert_eq!(label("ada@fastmail.com", "https://caldav.fastmail.com/"), "Fastmail");
        assert_eq!(label("ada", "https://cloud.example.org:8443/dav/"), "cloud.example.org");
    }

    #[test]
    fn account_status_lines() {
        let a = account("https://dav.example.org/", "ada");
        let now = Local::now();
        assert_eq!(status(&a, now), ("Not synced yet".into(), false));
        let a = Account { last_sync: now.timestamp(), ..a };
        assert_eq!(status(&a, now), (format!("Last sync: {}", now.format("%H:%M")), false));
        let old = now - chrono::Duration::days(3);
        assert_eq!(status(&Account { last_sync: old.timestamp(), ..a.clone() }, now), (format!("Last sync: {}", crate::calendar::short_label(old.date_naive())), false));
        let bad = Account { error: "Wrong username or password".into(), ..a };
        assert_eq!(status(&bad, now), ("Wrong username or password".into(), true));
        // a new password is tried on what is on
        let used = |cal, contacts| asked_for(&Account { cal, contacts, ..bad.clone() });
        assert_eq!(used(true, false), (vec![Part::Calendar], Part::Calendar));
        assert_eq!(used(false, true), (vec![Part::Contacts], Part::Contacts));
        assert_eq!(used(true, true), (PARTS.to_vec(), Part::Calendar));
        // without the Calendar app the contacts still sync
        let gone = |a: &Account| status_of(a, true, now);
        assert_eq!(gone(&bad), ("Calendar is not installed".into(), false));
        let cards = Account { contacts: true, card_sync: now.timestamp(), ..bad.clone() };
        assert_eq!(gone(&cards), (format!("Last sync: {}", now.format("%H:%M")), false));
        assert_eq!(gone(&Account { card_error: "No network".into(), ..cards.clone() }), ("No network".into(), true));
        assert_eq!(status_of(&cards, false, now), ("Calendar: Wrong username or password".into(), true));
    }

    #[test]
    fn one_check_at_a_time_and_no_late_answers() {
        let mut c = Checks::default();
        let a = c.start().unwrap();
        assert_eq!(c.start(), None, "Add pressed twice");
        assert!(c.finish(a));
        assert!(!c.finish(a), "only once");
        let b = c.start().unwrap();
        c.cancel();
        assert!(!c.finish(b), "cancelled");
        let d = c.start().unwrap();
        assert!(!c.finish(b), "the answer of the cancelled one, while another runs");
        assert_eq!(c.start(), None);
        assert!(c.finish(d));
    }

    fn pending(cal: &str, n: &str) -> crate::store::Pending {
        crate::store::Pending { cal: cal.into(), href: format!("https://dav.example.org/ada/{n}.ics"), op: "put".into(), ..Default::default() }
    }

    #[test]
    fn the_question_names_what_is_lost() {
        let mut s = Store::memory(Data::default());
        let (a, _) = keep(&mut s, &form("https://dav.example.org/"), &found(&["Home"]), |_| true).unwrap();
        let (b, _) = keep(&mut s, &Form { user: "bob".into(), ..form("https://dav.example.org/") }, &Found { principal: "https://dav.example.org/p/bob/".into(), ..found(&["Home"]) }, |_| true).unwrap();
        let cal = |s: &Store, id: &str| s.data.account_cals.iter().find(|c| c.account == id).unwrap().id.clone();
        let (ca, cb) = (cal(&s, &a), cal(&s, &b));
        let plain = "ada\nIts events leave this phone. Nothing is deleted on the server.";
        assert_eq!(question(&s.data, &a), Some(("Remove dav.example.org?".into(), plain.into())));
        // the other account's changes are not at stake
        s.queue(pending(&cb, "1"));
        assert_eq!(question(&s.data, &a).unwrap().1, plain);
        // an event of the phone's own on its way there comes back: not lost
        s.queue(crate::store::Pending { own: true, is_new: true, ..pending(&ca, "2") });
        assert_eq!(question(&s.data, &a).unwrap().1, plain);
        s.queue(pending(&ca, "3"));
        assert_eq!(question(&s.data, &a).unwrap().1, format!("{plain}\n\n1 change made on this phone was not sent yet. It will be lost."));
        s.queue(crate::store::Pending { op: "delete".into(), ..pending(&ca, "4") });
        assert_eq!(question(&s.data, &a).unwrap().1, format!("{plain}\n\n2 changes made on this phone were not sent yet. They will be lost."));
        assert_eq!(question(&s.data, "a9"), None);
    }

    #[test]
    fn events_that_came_back_are_named() {
        let mut s = Store::memory(Data::default());
        let _ = keep(&mut s, &form("https://dav.example.org/"), &found(&["Home"]), |_| true).unwrap();
        let cal = s.data.account_cals[0].id.clone();
        let e = |title: &str, cal: &str| crate::store::Event { title: title.into(), cal: cal.into(), ..blank() };
        assert!(back_text(&s.data, &[]).is_empty());
        assert_eq!(back_text(&s.data, &[e("Tea", ""), e("Dentist", &cal)]), ["“Tea” was not on the server yet. It is kept on this phone.", "“Dentist” was not moved yet. It is back in Home."]);
        let many: Vec<_> = (0..4).map(|n| e(&n.to_string(), "")).collect();
        assert_eq!(back_text(&s.data, &many), ["4 events were not on the server yet. They are back where they were."]);
    }
    fn blank() -> crate::store::Event {
        let mut s = Store::memory(Data::default());
        s.add_event_full("2026-12-28", "09:00", "x", 0);
        s.data.events.remove(0)
    }
}
