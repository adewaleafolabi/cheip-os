//! Accounts: when their calendars and contacts sync, and the event sheet's
//! changes to their events. The syncs themselves are `calsync` and
//! `contactsync`; this runs them in the background, one after another, and
//! brings the results to the screen.
//!
//! Never with the screen off, never without the Network permission of the
//! app that shows them: Calendar, Phone.

use chrono::Local;
use std::cell::RefCell;
use slint::ComponentHandle;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex, MutexGuard};

use crate::calcache::Item;
use crate::calsync::{self, Applied, Change, Desk, Outcome, Pause};
use crate::caldav::Found;
use crate::controller::{self, Shared, REMIND_MINUTES};
use crate::dav::{Basic, DavError, Http};
use crate::i18n::{tr, trf};
use crate::store::{Account, Data, Event, Store};

/// Calendars sync when the Calendar opens after this many seconds...
pub const STALE_OPEN: i64 = 300;
/// ...and by themselves, screen on, after this many
const STALE_AUTO: i64 = 1800;
/// The same for contacts: they change far less often
pub const CONTACTS_OPEN: i64 = 3600;
const CONTACTS_AUTO: i64 = 6 * 3600;
/// After a change on the phone: more may follow
const WAIT_MS: u64 = 3000;

/// What an account is used for. Each has its own turns, waits and permission
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Part {
    Calendar,
    Contacts,
}

pub const PARTS: [Part; 2] = [Part::Calendar, Part::Contacts];

/// One part of one account, by its id: what syncs at a time
type Turn = (String, Part);

/// One thread for everything: two syncs never run at the same time, which
/// `contactsync` counts on
static BUSY: AtomicBool = AtomicBool::new(false);
/// For each part: a sync could not run, or was cut short, as the screen was
/// off, the vault locked or the permission missing. `catch_up` looks at once
/// when that is over. True at first: a change may wait from before the shell
/// started
static LATER: [AtomicBool; 2] = [AtomicBool::new(true), AtomicBool::new(true)];
static TURNS: Mutex<Turns> = Mutex::new(Turns { now: BTreeSet::new(), again: BTreeMap::new(), held: BTreeSet::new(), cut: BTreeSet::new(), brakes: BTreeMap::new(), renewed: BTreeSet::new() });

fn later(part: Part) -> &'static AtomicBool {
    &LATER[part as usize]
}

/// Which accounts sync now, and which come after
#[derive(Default)]
struct Turns {
    /// in the sync that runs
    now: BTreeSet<Turn>,
    /// asked for meanwhile, and whether to say what goes wrong
    again: BTreeMap<Turn, bool>,
    /// just switched on: not before the calendars' old files are gone
    held: BTreeSet<Turn>,
    /// theirs did not run, or not to the end: they are the first to come
    cut: BTreeSet<Turn>,
    /// not by themselves before this
    brakes: BTreeMap<Turn, Brake>,
    /// got a new password while the sync that runs still has the old one
    renewed: BTreeSet<Turn>,
}

/// Holds back a part's next automatic sync after one that did not go
/// well. A sync the user asks for always goes
#[derive(Debug, Clone, Copy, PartialEq)]
struct Brake {
    why: Pause,
    /// failures in a row
    fails: u32,
    /// `clock` seconds
    until: u64,
}

/// The first wait after a failure, doubled each time, up to the longest
const WAIT_FIRST: u64 = 300;
const WAIT_MOST: u64 = 3600;
/// More than this a server cannot ask for
const WAIT_ASKED: u64 = 6 * 3600;

/// What starts a sync
#[derive(Debug, Clone, Copy, PartialEq)]
enum By {
    /// "Sync now", "Refresh"
    User,
    /// something was just changed on the phone
    Change,
    Itself,
}

/// Seconds that only go forward: a clock that is set changes nothing. The
/// time the phone sleeps counts too
fn clock() -> u64 {
    #[cfg(all(feature = "native", target_os = "linux"))]
    {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) } == 0 {
            return ts.tv_sec as u64;
        }
    }
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_secs()
}

impl Turns {
    /// The user asks for an account that waits already: now it says what goes
    /// wrong
    fn louder(&mut self, account: &str) {
        for (_, loud) in self.again.iter_mut().filter(|(t, _)| t.0 == account) {
            *loud = true;
        }
    }
    fn ask(&mut self, turns: Vec<Turn>, loud: bool) {
        for t in turns {
            *self.again.entry(t).or_default() |= loud;
        }
    }
    /// Syncs, or will by itself
    fn has(&self, turn: &Turn) -> bool {
        self.now.contains(turn) || self.again.contains_key(turn) || self.held.contains(turn)
    }
    fn runs(&self, part: Part) -> bool {
        self.now.iter().any(|t| t.1 == part)
    }
    /// This part of any account syncs, or comes right after
    fn any(&self, part: Part) -> bool {
        self.runs(part) || self.again.keys().any(|t| t.1 == part)
    }
    /// Some wait and no sync runs, whose end would take them: the state was in
    /// use then
    fn left(&self, busy: bool) -> bool {
        !busy && !self.again.is_empty()
    }
    /// Does nothing else of an account of `off` sync, now or with `go`?
    fn only_these(&self, off: &[Turn], go: &[Turn]) -> bool {
        off.iter().any(|t| !PARTS.iter().map(|p| (t.0.clone(), *p)).any(|x| !off.contains(&x) && (go.contains(&x) || self.has(&x))))
    }
    /// How a sync of `turn` ended. `asked`: seconds the server wants to be
    /// left alone, 0 when it did not say
    fn ended(&mut self, turn: &Turn, how: Pause, asked: u64, now: u64) {
        // that was the old password: the next one has the new one
        if self.renewed.remove(turn) && how == Pause::Password {
            self.brakes.remove(turn);
            return;
        }
        if how == Pause::None {
            self.brakes.remove(turn);
            return;
        }
        let had = self.brakes.get(turn).map_or(0, |b| b.fails);
        let (fails, wait) = match how {
            Pause::Failed => (had + 1, (WAIT_FIRST << had.min(8)).min(WAIT_MOST).max(asked.min(WAIT_ASKED))),
            // the other part finds out for itself: its server may take it
            Pause::Password => (had + 1, 0),
            Pause::None | Pause::Short => (0, WAIT_FIRST),
        };
        self.brakes.insert(turn.clone(), Brake { why: how, fails, until: now + wait });
    }
    /// The vault has no password for the account: neither part can go
    fn no_pass(&mut self, account: &str, now: u64) {
        for part in PARTS {
            self.ended(&(account.into(), part), Pause::Password, 0, now);
        }
    }
    /// The account has a new password: what went wrong with the old one is
    /// over
    fn new_pass(&mut self, account: &str) {
        for part in PARTS {
            let t = (account.to_string(), part);
            self.brakes.remove(&t);
            if self.now.contains(&t) {
                self.renewed.insert(t);
            }
        }
    }
    /// No sync of these parts of the account until `let_in`. What went wrong
    /// before does not hold back their first one
    fn hold(&mut self, account: &str, parts: &[Part]) {
        for part in parts {
            let t = (account.to_string(), *part);
            self.brakes.remove(&t);
            self.renewed.remove(&t);
            self.cut.remove(&t);
            self.held.insert(t);
        }
    }
    fn let_in(&mut self, account: &str, parts: &[Part]) {
        self.held.retain(|t| t.0 != account || !parts.contains(&t.1));
    }
    /// May it sync now?
    fn may(&self, turn: &Turn, by: By, now: u64) -> bool {
        let Some(b) = self.brakes.get(turn).filter(|_| by != By::User) else { return true };
        match b.why {
            Pause::None => true,
            Pause::Short => by == By::Change || now >= b.until,
            Pause::Failed => now >= b.until,
            Pause::Password => false,
        }
    }
    /// Those of `turns` that may sync now. The others come by themselves when
    /// their wait is over
    fn let_go(&mut self, turns: Vec<Turn>, by: By, now: u64) -> Vec<Turn> {
        let (go, wait): (Vec<_>, Vec<_>) = turns.into_iter().partition(|t| self.may(t, by, now));
        self.cut.extend(wait);
        go
    }
    /// Whose turn it is with nobody asking, of these parts: a sync that was
    /// cut, a change that waits, or none for long
    fn look(&self, d: &Data, parts: &[Part], time: i64, now: u64) -> Vec<Turn> {
        let mut all = Vec::new();
        for &part in parts {
            let stale = match part {
                Part::Calendar => STALE_AUTO,
                Part::Contacts => CONTACTS_AUTO,
            };
            let first = due(d, part, stale, time);
            let cut = d.accounts.iter().map(|a| (a.id.clone(), part)).filter(|t| self.cut.contains(t) && !first.contains(&t.0)).collect::<Vec<_>>();
            all.extend(first.iter().map(|id| (id.clone(), part)));
            all.extend(cut);
        }
        let mut all = self.ready(all, &d.accounts);
        all.retain(|t| !self.has(t) && self.may(t, By::Itself, now));
        all
    }
    /// Those of `turns` that may sync, out of the accounts there are and what
    /// these are used for
    fn ready(&self, turns: Vec<Turn>, accounts: &[Account]) -> Vec<Turn> {
        turns.into_iter().filter(|t| !self.held.contains(t) && accounts.iter().any(|a| a.id == t.0 && is_on(a, t.1))).collect()
    }
    /// The next ones, and whether to say what goes wrong
    fn next(&mut self, accounts: &[Account], now: u64) -> (Vec<Turn>, bool) {
        let mut again = std::mem::take(&mut self.again);
        // a change made while one ran: that one took it, or says when next
        let by = |loud: bool| if loud { By::User } else { By::Change };
        again.retain(|t, loud| {
            let may = self.may(t, by(*loud), now);
            if !may {
                self.cut.insert(t.clone());
            }
            may
        });
        let turns = self.ready(again.keys().cloned().collect(), accounts);
        let loud = turns.iter().any(|t| again.remove(t) == Some(true));
        (turns, loud)
    }
}

/// Is the account used for this?
pub fn is_on(a: &Account, part: Part) -> bool {
    match part {
        Part::Calendar => a.cal,
        Part::Contacts => a.contacts,
    }
}

/// Those to sync when these parts are let in
fn first_turns(a: &Account, parts: &[Part]) -> Vec<Turn> {
    turns_of(a).into_iter().filter(|t| parts.contains(&t.1)).collect()
}

fn turns_of(a: &Account) -> Vec<Turn> {
    PARTS.into_iter().filter(|p| is_on(a, *p)).map(|p| (a.id.clone(), p)).collect()
}

/// From one message to the next
const TOAST_MS: i64 = 3000;
/// A sync writes a calendar's file a moment before its list: how long, and
/// how often, a change waits for the two to agree
const STALE_MS: u64 = 500;
const TRIES: u32 = 10;

const NO_PERM: &str = "The Network permission is off for Calendar in Settings > Apps";

/// May this part of the accounts sync? Without the Calendar app nobody would
/// see their events, and its data went with it. The Phone app is always there
fn allowed(part: Part) -> bool {
    !(part == Part::Calendar && controller::removed("calendar")) && permitted(part)
}

pub fn permitted(part: Part) -> bool {
    let app = match part {
        Part::Calendar => "calendar",
        Part::Contacts => "phone",
    };
    crate::perms::allowed(app, "net")
}

/// What to say when these may not use the network
pub fn no_perm(parts: &[Part]) -> String {
    match (parts.contains(&Part::Calendar), parts.contains(&Part::Contacts)) {
        (true, true) => tr("The Network permission is off for Calendar and Phone in Settings > Apps"),
        (false, true) => tr("The Network permission is off for Phone in Settings > Apps"),
        _ => tr(NO_PERM),
    }
}

pub fn no_pass() -> String {
    tr("Enter the password again: Settings > Accounts > Change password")
}

/// Calendars sync now or come next. Contacts do not count: the Calendar shows
/// nothing of them
pub fn busy() -> bool {
    turns().any(Part::Calendar)
}

fn turns() -> MutexGuard<'static, Turns> {
    TURNS.lock().unwrap_or_else(|e| e.into_inner())
}

/// This account syncs now, or is about to: either part
pub fn syncing(account: &str) -> bool {
    let t = turns();
    PARTS.iter().any(|p| t.has(&(account.into(), *p)))
}

/// The account has a new password: what went wrong with the old one is over
pub fn new_pass(account: &str) {
    turns().new_pass(account);
}

/// No sync of these parts of the account until `release`
pub fn hold(account: &str, parts: &[Part]) {
    turns().hold(account, parts);
}

/// ...and their first one. Call it with the state free
pub fn release(st: &Shared, account: &str, parts: &[Part]) {
    turns().let_in(account, parts);
    let first = match st.try_borrow() {
        Ok(s) => s.store.data.accounts.iter().filter(|a| a.id == account).flat_map(|a| first_turns(a, parts)).collect(),
        Err(_) => Vec::new(),
    };
    start(st, first, By::Itself, true);
    // it did not start (no permission, screen off): no wheel stays
    if !syncing(account) {
        if let Some(ui) = controller::ui_handle() {
            crate::ctl_accounts::synced(&ui);
        }
    }
}

fn standby() -> bool {
    #[cfg(feature = "native")]
    return crate::ctl_wl::standby();
    #[cfg(not(feature = "native"))]
    false
}

/// The zone the phone's clock times are in. One without a name we can use
/// only happens with no zone set, and then the clock is UTC
fn zone() -> String {
    crate::system::timezone_set().filter(|z| z.parse::<chrono_tz::Tz>().is_ok()).unwrap_or_else(|| "UTC".into())
}

fn stamp() -> String {
    chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string()
}

/// The running shell, for one part
struct Ui(Part);

impl Desk for Ui {
    fn with<R: Send + 'static>(&self, f: impl FnOnce(&mut Store) -> R + Send + 'static) -> Option<R> {
        let (tx, rx) = mpsc::channel();
        slint::invoke_from_event_loop(move || {
            let Some(st) = controller::shared() else { return };
            let Ok(mut s) = st.try_borrow_mut() else { return };
            let r = f(&mut s.store);
            drop(s);
            let _ = tx.send(r);
        })
        .ok()?;
        rx.recv().ok()
    }
    fn go_on(&self) -> bool {
        let on = !standby() && allowed(self.0);
        if !on {
            later(self.0).store(true, Ordering::SeqCst);
        }
        on
    }
    fn allowed(&self) -> bool {
        allowed(self.0)
    }
    fn load(&self, cal: &str) -> Option<Vec<Item>> {
        crate::calcache::load(cal)
    }
    fn save(&self, cal: &str, items: &[Item]) -> bool {
        crate::calcache::save(cal, items)
    }
    fn forget(&self, cals: &[String]) {
        crate::calcache::forget(cals);
    }
    fn show(&self) {
        let part = self.0;
        let _ = slint::invoke_from_event_loop(move || show(part));
    }
}

fn show(part: Part) {
    let (Some(ui), Some(st)) = (controller::ui_handle(), controller::shared()) else { return };
    if let Ok(s) = st.try_borrow() {
        match part {
            Part::Calendar => controller::push_calendar(&ui, &s),
            // names are in the calls and the messages too
            Part::Contacts => crate::ctl_comm::push(&ui, &s),
        }
    }
    crate::ctl_accounts::synced(&ui);
}

/// What is still to be told: each says what became of a change, so none
/// may push another away or go by with nobody looking
#[derive(Default)]
struct Toasts {
    list: VecDeque<String>,
    /// when the last one came up, in ms
    last: Option<i64>,
}

impl Toasts {
    fn add(&mut self, text: String) {
        if !self.list.contains(&text) {
            self.list.push_back(text);
        }
    }
    /// The one to show now. `seen`: somebody can read it
    fn next(&mut self, now: i64, seen: bool) -> Option<String> {
        // a clock set back must not hold them for hours
        if !seen || self.last.is_some_and(|t| (0..TOAST_MS).contains(&(now - t))) {
            return None;
        }
        let t = self.list.pop_front()?;
        self.last = Some(now);
        Some(t)
    }
}

thread_local! {
    static TOASTS: RefCell<Toasts> = RefCell::default();
    /// The event in the sheet, as it was when it opened
    static OPENED: RefCell<Option<Event>> = const { RefCell::new(None) };
}

fn say(toasts: Vec<String>) {
    let _ = slint::invoke_from_event_loop(move || toasts.into_iter().for_each(tell));
}

/// `text` is in the user's language already, or is one `toast` translates
pub fn tell(text: String) {
    TOASTS.with(|t| t.borrow_mut().add(text));
    pump();
}

/// The next message, if it is time. Also from the shell's clock, each
/// second: no timer of its own. Not on the lock screen: titles are private
pub fn pump() {
    let Some(ui) = controller::ui_handle() else { return };
    let sh = ui.global::<crate::Shell>();
    let seen = !sh.get_screen_off() && sh.get_screen() != crate::ScreenId::Lock && !standby();
    if let Some(t) = TOASTS.with(|t| t.borrow_mut().next(Local::now().timestamp_millis(), seen)) {
        controller::toast(&ui, &t);
    }
}

fn toast(text: &str) {
    if let Some(ui) = controller::ui_handle() {
        controller::toast(&ui, text);
    }
}

/// The accounts with their passwords, and those that have none. `open`: the
/// vault is; locked, nobody knows
fn with_pass(there: Vec<Account>, open: bool, pass: impl Fn(&str) -> Option<String>) -> (Vec<(Account, String)>, Vec<String>) {
    let (mut jobs, mut none) = (Vec::new(), Vec::new());
    for a in there {
        match pass(&a.id) {
            Some(p) => jobs.push((a, p)),
            None if open => none.push(a.id),
            None => {}
        }
    }
    (jobs, none)
}

fn vault_open() -> bool {
    #[cfg(feature = "native")]
    return crate::vault::unlocked();
    #[cfg(not(feature = "native"))]
    false
}

/// Says on the accounts that their password must be written again. False:
/// they say so already. Once for both parts, where the next good sync or a
/// new password clears it
fn ask_pass(s: &mut Store, ids: &[String]) -> bool {
    let text = no_pass();
    let mut new = false;
    for a in s.data.accounts.iter_mut().filter(|a| ids.contains(&a.id)) {
        let error = if a.cal { &mut a.error } else { &mut a.card_error };
        if *error != text {
            *error = text.clone();
            new = true;
        }
    }
    new
}

/// What an account is called in a message
pub fn called(a: &Account) -> &str {
    if a.label.is_empty() { &a.user } else { &a.label }
}

/// The accounts used for `part` whose last good sync is `older` seconds ago
/// (0: all), and those with a change to send. One in the future was written
/// while the clock was wrong
fn due(d: &Data, part: Part, older: i64, now: i64) -> Vec<String> {
    let wait = unsent(d, part);
    let old = |last: i64| older == 0 || now - last >= older || last > now;
    d.accounts.iter().filter(|a| is_on(a, part) && (old(last_sync(a, part)) || wait.contains(&a.id))).map(|a| a.id.clone()).collect()
}

fn last_sync(a: &Account, part: Part) -> i64 {
    match part {
        Part::Calendar => a.last_sync,
        Part::Contacts => a.card_sync,
    }
}

/// The accounts that did not get what they wait for: a change to send, or
/// their first sync. The delete that is half a move is not one: it waits for
/// the copy, and its account's turn comes with that
fn unsent(d: &Data, part: Part) -> Vec<String> {
    let has = |id: &str| match part {
        Part::Calendar => d.account_cals.iter().any(|c| c.account == id && d.pending.iter().any(|p| p.cal == c.id && p.moved.is_none())),
        Part::Contacts => d.books.iter().any(|b| b.account == id && d.card_changes.iter().any(|c| c.book == b.id)),
    };
    d.accounts.iter().filter(|a| is_on(a, part) && (last_sync(a, part) == 0 || has(&a.id))).map(|a| a.id.clone()).collect()
}

fn each(ids: Vec<String>, part: Part) -> Vec<Turn> {
    ids.into_iter().map(|id| (id, part)).collect()
}

/// The parts of this account that are on
fn parts_on(st: &Shared, account: &str) -> Vec<Turn> {
    let Ok(s) = st.try_borrow() else { return Vec::new() };
    s.store.data.accounts.iter().filter(|a| a.id == account).flat_map(turns_of).collect()
}

/// One account, now: both parts that are on. Call it with the state free
pub fn sync_account(st: &Shared, account: &str, loud: bool) {
    start(st, parts_on(st, account), if loud { By::User } else { By::Itself }, true);
}

/// Its calendars only, now. Call it with the state free
pub fn sync_calendars(st: &Shared, account: &str) {
    start(st, vec![(account.into(), Part::Calendar)], By::Itself, true);
}

/// Its contacts only, now. `asked`: the user just switched them on, so it
/// does not wait after an old failure. Call it with the state free
pub fn sync_books(st: &Shared, account: &str, asked: bool) {
    start(st, vec![(account.into(), Part::Contacts)], if asked { By::User } else { By::Itself }, true);
}

/// The user's "Sync now": a part that syncs already does not do it twice, and
/// one that waits says now what goes wrong. Call it with the state free
pub fn sync_now(st: &Shared, account: &str) {
    let mut ids = parts_on(st, account);
    {
        let mut t = turns();
        t.louder(account);
        ids.retain(|id| !t.has(id));
    }
    start(st, ids, By::User, true);
}

/// The contacts of every account last synced over `older` seconds ago
/// (0: all)
pub fn sync_contacts(st: &Shared, older: i64) {
    let Ok(s) = st.try_borrow() else { return };
    let ids = due(&s.store.data, Part::Contacts, older, Local::now().timestamp());
    drop(s);
    start(st, each(ids, Part::Contacts), By::Itself, false);
}

/// The calendars of every account last synced over `older` seconds ago
/// (0: all). `loud`: the user asked, say what goes wrong
pub fn sync_all(st: &Shared, older: i64, loud: bool) {
    let Ok(s) = st.try_borrow() else { return };
    let ids = due(&s.store.data, Part::Calendar, older, Local::now().timestamp());
    drop(s);
    start(st, each(ids, Part::Calendar), if loud { By::User } else { By::Itself }, loud);
}

/// Is it time to look for accounts to sync? `later`: one could not run, or
/// not to the end. `minute`: once a minute. `free`: the phone is in use,
/// unlocked, and the app may use the network
fn time_to_look(later: bool, minute: bool, free: impl Fn() -> bool, busy: bool) -> bool {
    (later || minute) && !busy && free()
}

/// The parts to look at now. One that may not run is left out and keeps its
/// `later`: it does not hold up the other
fn to_look(later: impl Fn(Part) -> bool, minute: bool, free: impl Fn(Part) -> bool, busy: bool) -> Vec<Part> {
    PARTS.into_iter().filter(|p| time_to_look(later(*p), minute, || free(*p), busy)).collect()
}

/// From the shell's clock, each second it ticks: the accounts whose turn it
/// is. At once when the phone is in use again after a sync could not run,
/// else once a minute
pub fn catch_up(ui: &crate::AppWindow, st: &Shared) {
    thread_local! { static TICK: std::cell::Cell<u32> = const { std::cell::Cell::new(0) }; }
    let n = TICK.with(|t| t.replace(t.get().wrapping_add(1)));
    let left = turns().left(BUSY.load(Ordering::SeqCst));
    if left {
        start_next(st);
    }
    let free = |p| !standby() && ui.global::<crate::Shell>().get_screen() != crate::ScreenId::Lock && vault_open() && allowed(p);
    let parts = to_look(|p| later(p).load(Ordering::SeqCst), n % 60 == 59, free, BUSY.load(Ordering::SeqCst));
    if parts.is_empty() {
        return;
    }
    let Ok(s) = st.try_borrow() else { return };
    parts.iter().for_each(|p| later(*p).store(false, Ordering::SeqCst));
    let ids = {
        let mut t = turns();
        let ids = t.look(&s.store.data, &parts, Local::now().timestamp(), clock());
        // those that still have to wait stay
        t.cut.retain(|x| !ids.contains(x) && s.store.data.accounts.iter().any(|a| a.id == x.0));
        ids
    };
    drop(s);
    start(st, ids, By::Itself, true);
}

/// Runs `go` in a few seconds, once however often it is asked for meanwhile.
/// It gives false when the state is in use: then it is tried again
fn soon(part: Part, go: Rc<dyn Fn() -> bool>) {
    thread_local! { static WAIT: RefCell<BTreeMap<Part, slint::Timer>> = const { RefCell::new(BTreeMap::new()) }; }
    let t = slint::Timer::default();
    t.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(WAIT_MS), move || {
        if !go() {
            soon(part, go.clone());
        }
    });
    let old = WAIT.with(|w| w.borrow_mut().insert(part, t));
    drop(old);
}

/// An event was changed on the phone: it goes up in a few seconds
pub fn changed(st: &Shared) {
    let st = st.clone();
    soon(Part::Calendar, Rc::new(move || {
        let ids = match st.try_borrow() {
            Ok(s) => due(&s.store.data, Part::Calendar, 0, 0),
            Err(_) => return false,
        };
        start(&st, each(ids, Part::Calendar), By::Change, true);
        true
    }));
}

/// A contact of an account was changed on the phone: it goes up in a few
/// seconds. Also when it is being sent just now: that sync does not take the
/// newer change, so one more follows
pub fn contacts_changed(st: &Shared) {
    let st = st.clone();
    soon(Part::Contacts, Rc::new(move || {
        let ids = match st.try_borrow() {
            Ok(s) => unsent(&s.store.data, Part::Contacts),
            Err(_) => return false,
        };
        start(&st, each(ids, Part::Contacts), By::Change, true);
        true
    }));
}

/// These could not run now: `catch_up` starts them
fn put_off(ids: impl IntoIterator<Item = Turn>) {
    let ids: Vec<Turn> = ids.into_iter().collect();
    turns().cut.extend(ids.iter().cloned());
    // after the turns are in: `catch_up` clears it when it looks
    ids.iter().for_each(|t| later(t.1).store(true, Ordering::SeqCst));
}

/// Syncs these, one at a time. `must`: when a sync is running already, once
/// more after it
fn start(st: &Shared, ids: Vec<Turn>, by: By, must: bool) {
    let loud = by == By::User;
    let ids = turns().let_go(ids, by, clock());
    let (ids, off): (Vec<Turn>, Vec<Turn>) = ids.into_iter().partition(|t| allowed(t.1));
    if !off.is_empty() {
        if loud {
            let (gone, off): (Vec<Turn>, Vec<Turn>) = off.iter().cloned().partition(|t| t.1 == Part::Calendar && controller::removed("calendar"));
            let parts: Vec<Part> = off.iter().map(|t| t.1).collect();
            if turns().only_these(&gone, &ids) {
                tell(tr("Calendar is not installed. Get it again from the Store"));
            }
            if !parts.is_empty() {
                tell(no_perm(&parts));
            }
        }
        put_off(off);
    }
    if ids.is_empty() {
        return;
    }
    // what waits in the queue goes up when the screen is back on
    if standby() {
        put_off(ids);
        return;
    }
    if BUSY.swap(true, Ordering::SeqCst) {
        {
            let mut t = turns();
            // the other part may run for long: that is no sync of this one
            let ids = ids.into_iter().filter(|x| must || !t.runs(x.1)).collect();
            t.ask(ids, loud);
        }
        if let Some(ui) = controller::ui_handle() {
            crate::ctl_cal::show_busy(&ui);
        }
        return;
    }
    let (there, ids): (Vec<Account>, Vec<Turn>) = match st.try_borrow() {
        Ok(s) => {
            let ids = turns().ready(ids, &s.store.data.accounts);
            (s.store.data.accounts.iter().filter(|a| ids.iter().any(|t| t.0 == a.id)).cloned().collect(), ids)
        }
        Err(_) => Default::default(),
    };
    // removed meanwhile, or its turn comes by itself: nothing to say
    if there.is_empty() {
        BUSY.store(false, Ordering::SeqCst);
        return;
    }
    // asked first: an unlock in between must not look like a lost password
    let open = vault_open();
    let names: BTreeMap<String, String> = there.iter().map(|a| (a.id.clone(), called(a).to_string())).collect();
    let (with, none) = with_pass(there, open, crate::accounts::pass);
    if !none.is_empty() {
        for id in &none {
            turns().no_pass(id, clock());
        }
        if let Ok(mut s) = st.try_borrow_mut() {
            if ask_pass(&mut s.store, &none) {
                s.store.save();
            }
        }
        if let Some(ui) = controller::ui_handle() {
            crate::ctl_accounts::synced(&ui);
        }
        if loud {
            none.iter().for_each(|id| tell(format!("{}: {}", names[id], no_pass())));
        }
    }
    // the passwords are in the vault: still locked until the first unlock
    if with.is_empty() {
        BUSY.store(false, Ordering::SeqCst);
        if none.is_empty() {
            if loud {
                toast(&if ids.iter().all(|t| t.1 == Part::Calendar) { tr("Unlock the phone to update your calendars") } else { tr("Unlock the phone to sync your accounts") });
            }
            put_off(ids);
        }
        return;
    }
    let jobs = line_up(with, &ids);
    turns().now = jobs.iter().map(Job::turn).collect();
    if let Some(ui) = controller::ui_handle() {
        crate::ctl_cal::show_busy(&ui);
        crate::ctl_accounts::synced(&ui);
    }
    crate::bg(move || {
        let _end = End;
        run(jobs, loud);
    });
}

/// A turn with what it needs
struct Job {
    account: Account,
    part: Part,
    pass: String,
}

impl Job {
    fn turn(&self) -> Turn {
        (self.account.id.clone(), self.part)
    }
    /// The server of this part: the password goes to its site only
    fn http(&self) -> Basic {
        let a = &self.account;
        Basic::new(a.user.clone(), self.pass.clone(), site(a, self.part))
    }
    fn sync(&self, http: &dyn Http, desk: &impl Desk) -> Outcome {
        let now = Local::now();
        match self.part {
            Part::Calendar => calsync::run_guarded(http, desk, &self.account.id, &zone(), now.date_naive(), now.timestamp()),
            Part::Contacts => crate::contactsync::run_guarded(http, desk, &self.account.id, now.timestamp()),
        }
    }
}

/// Where this part of an account is. The check before a change asks the same
/// place as the sync after it
fn site(a: &Account, part: Part) -> String {
    match part {
        Part::Calendar => calsync::server_url(&a.server),
        Part::Contacts => crate::accounts::card_url(a),
    }
}

/// The jobs for `ids`, calendars first: a big address book must not keep
/// them waiting
fn line_up(with: Vec<(Account, String)>, ids: &[Turn]) -> Vec<Job> {
    let of = |part| with.iter().map(move |(a, pass)| Job { account: a.clone(), part, pass: pass.clone() });
    PARTS.into_iter().flat_map(of).filter(|j| ids.contains(&j.turn())).collect()
}

pub fn part_name(part: Part) -> String {
    match part {
        Part::Calendar => tr("Calendar"),
        Part::Contacts => tr("Contacts"),
    }
}

/// What to say of an account when its last part is done and these failed. The
/// part is named when it could be the other one
fn failed_text(a: &Account, went: &[(Part, String)]) -> Vec<String> {
    match went {
        [(_, one), (_, two)] if one == two => vec![format!("{}: {one}", called(a))],
        _ if !(a.cal && a.contacts) => went.iter().map(|(_, e)| format!("{}: {e}", called(a))).collect(),
        _ => went
            .iter()
            .map(|(part, e)| format!("{} ({}): {e}", called(a), part_name(*part)))
            .collect(),
    }
}

/// Does the jobs one by one. `sync` gives how one ended, and how many seconds
/// the server wants to be left alone. Gives the accounts whose calendars have
/// something to send now
fn work(jobs: Vec<Job>, loud: bool, go_on: impl Fn(Part) -> bool, sync: impl Fn(&Job) -> (Outcome, u64), say: impl Fn(Vec<String>)) -> BTreeSet<String> {
    let mut more = BTreeSet::new();
    // what is still to be said of an account, and what was
    let mut failed: BTreeMap<String, Vec<(Part, String)>> = BTreeMap::new();
    let mut said: BTreeMap<String, String> = BTreeMap::new();
    let no_network = calsync::error_text(&DavError::Net("Connection Failed".into()));
    let mut jobs = VecDeque::from(jobs);
    while let Some(j) = jobs.pop_front() {
        let (turn, id) = (j.turn(), &j.account.id);
        if !go_on(j.part) {
            put_off([turn.clone()]);
        } else {
            if j.part == Part::Calendar {
                more.remove(id);
            }
            let (out, asked) = sync(&j);
            say(out.toasts);
            more.extend(out.more);
            match out.error {
                // the contacts can take long. No part is named, as they may
                // fail alike; no network is the same for both, and soon known
                Some(e) if loud && e != no_network && jobs.iter().any(|x| x.account.id == *id && go_on(x.part)) => {
                    say(vec![format!("{}: {e}", called(&j.account))]);
                    said.insert(id.clone(), e);
                }
                Some(e) if said.get(id) == Some(&e) => {}
                Some(e) => failed.entry(id.clone()).or_default().push((j.part, e)),
                // the screen went off in the middle
                None if !go_on(j.part) => put_off([turn.clone()]),
                None => {}
            }
            turns().ended(&turn, out.next, asked, clock());
        }
        turns().now.remove(&turn);
        if !jobs.iter().any(|x| x.account.id == *id) {
            if let Some(went) = failed.remove(id).filter(|_| loud) {
                say(failed_text(&j.account, &went));
            }
        }
        let _ = slint::invoke_from_event_loop(|| {
            if let Some(ui) = controller::ui_handle() {
                crate::ctl_cal::show_busy(&ui);
                crate::ctl_accounts::synced(&ui);
            }
        });
    }
    more
}

#[cfg(feature = "native")]
fn run(jobs: Vec<Job>, loud: bool) {
    let sync = |j: &Job| {
        let http = j.http();
        let out = j.sync(&http, &Ui(j.part));
        (out, http.wait.load(Ordering::Relaxed))
    };
    let more = work(jobs, loud, |p| Ui(p).go_on(), sync, say);
    // the second half of a move to another account
    turns().ask(each(more.into_iter().collect(), Part::Calendar), false);
}

#[cfg(not(feature = "native"))]
fn run(_jobs: Vec<Job>, _loud: bool) {}

/// Those that were asked for while one ran. With the state in use they stay,
/// for `catch_up`
fn start_next(st: &Shared) {
    let next = st.try_borrow().map(|s| turns().next(&s.store.data.accounts, clock()));
    if let Ok((ids, loud)) = next {
        start(st, ids, if loud { By::User } else { By::Change }, true);
    }
}

/// The end of a sync, however it ended: the next one can start
struct End;

impl Drop for End {
    fn drop(&mut self) {
        // before the next one can start and write its own
        {
            let mut t = turns();
            t.now.clear();
            t.renewed.clear();
        }
        BUSY.store(false, Ordering::SeqCst);
        let _ = slint::invoke_from_event_loop(|| {
            if let Some(st) = controller::shared() {
                start_next(&st);
            }
            if let Some(ui) = controller::ui_handle() {
                crate::ctl_cal::show_busy(&ui);
                crate::ctl_accounts::synced(&ui);
            }
        });
    }
}

/// What a server has for an account. A part that was not found, did not take
/// the password or may not use the network says why; one that `check` was not
/// asked for has an empty error
#[derive(Debug, Clone)]
pub struct Checked {
    pub calendars: Result<Found, String>,
    /// `Found::calendars` holds the address books
    pub books: Result<Found, String>,
}

impl Checked {
    pub fn of(&self, part: Part) -> &Result<Found, String> {
        match part {
            Part::Calendar => &self.calendars,
            Part::Contacts => &self.books,
        }
    }
    /// Did a server take the password? The error is that of `part`
    pub fn took(self, part: Part) -> Result<Found, String> {
        let (one, other) = match part {
            Part::Calendar => (self.calendars, self.books),
            Part::Contacts => (self.books, self.calendars),
        };
        one.or_else(|e| other.map_err(|_| e))
    }
}

/// Looks for these parts of an account, before it is added or gets a new
/// password, each with the permission of its own app. `done` is called on the
/// interface thread; its error is for all: a wrong password, no network, no
/// permission. That only the contacts refuse a password is in `books`.
/// Of an account that is not there yet, `a` has the user and the server
pub fn check(a: Account, pass: String, parts: Vec<Part>, done: impl FnOnce(Result<Checked, String>) + Send + 'static) {
    crate::bg(move || {
        let r = look_at(&a, &parts, permitted, |part, site| find(part, site, &a.user, &pass));
        let _ = slint::invoke_from_event_loop(move || done(r));
    });
}

/// `look_for`, each part where this account has it
fn look_at(a: &Account, parts: &[Part], may: impl Fn(Part) -> bool, find: impl Fn(Part, &str) -> Result<Found, DavError>) -> Result<Checked, String> {
    let one_server = site(a, Part::Calendar) == site(a, Part::Contacts);
    look_for(parts, may, one_server, |part| find(part, &site(a, part)))
}

/// What to say when a server has nothing for this part
pub fn none_found(part: Part) -> String {
    match part {
        Part::Calendar => calsync::error_text(&DavError::NotFound),
        Part::Contacts => tr("No contacts found at this address"),
    }
}

/// Asks for these parts, one after the other. Not for the contacts when the
/// calendars did not take the password, nor (`one_server`) where nobody
/// answers: it would take as long once more
fn look_for(parts: &[Part], may: impl Fn(Part) -> bool, one_server: bool, find: impl Fn(Part) -> Result<Found, DavError>) -> Result<Checked, String> {
    if !parts.iter().any(|p| may(*p)) {
        return Err(no_perm(parts));
    }
    let mut got: Vec<(Part, Result<Found, DavError>)> = Vec::new();
    for part in parts.iter().copied().filter(|p| may(*p)) {
        let down = got.iter().filter_map(|g| g.1.as_ref().err()).find(|e| one_server && calsync::stops(e, &mut true)).cloned();
        let r = down.map_or_else(|| find(part), Err);
        // calendars that answered took it: then this is the contacts' own trouble
        let taken = got.iter().any(|g| matches!(g.1, Ok(_) | Err(DavError::NotFound)));
        if let Some(e @ DavError::Auth) = r.as_ref().err().filter(|_| !taken) {
            return Err(calsync::error_text(e));
        }
        got.push((part, r));
    }
    let offline = |r: &Result<Found, DavError>| matches!(r, Err(DavError::Net(why)) if calsync::no_network(why));
    if let Some((_, Err(e))) = got.first().filter(|_| got.iter().all(|g| offline(&g.1))) {
        return Err(calsync::error_text(e));
    }
    let mut take = |part| match got.iter().position(|g| g.0 == part).map(|i| got.swap_remove(i).1) {
        None if parts.contains(&part) => Err(no_perm(&[part])),
        None => Err(String::new()),
        Some(Err(DavError::NotFound)) => Err(none_found(part)),
        Some(r) => r.map_err(|e| calsync::error_text(&e)),
    };
    Ok(Checked { calendars: take(Part::Calendar), books: take(Part::Contacts) })
}

#[cfg(feature = "native")]
fn find(part: Part, site: &str, user: &str, pass: &str) -> Result<Found, DavError> {
    let http = Basic::new(user.into(), pass.into(), site.into());
    match part {
        Part::Calendar => crate::caldav::discover(&http, site),
        Part::Contacts => crate::caldav::discover_books(&http, site),
    }
}

#[cfg(not(feature = "native"))]
fn find(_part: Part, _site: &str, _user: &str, _pass: &str) -> Result<Found, DavError> {
    Err(DavError::Net(String::new()))
}

// ---- the event sheet ----

/// Words for an event put into an account's calendar on a day the phone
/// does not show of it. Err: too long ago, it stays where it is. Ok(None):
/// nothing to say
fn far(date: &str, title: &str, today: chrono::NaiveDate) -> Result<Option<String>, String> {
    let (from, to) = crate::ctl_cal::window(today);
    match date.parse::<chrono::NaiveDate>() {
        Ok(d) if d < from => Err(trf("“%1” is too old for an account's calendar: only the last %2 days are shown. Nothing was changed.", &[title, &(today - from).num_days().to_string()])),
        Ok(d) if d > to => Ok(Some(trf("“%1” goes to the server. This phone shows it from %2 days before.", &[title, &(to - today).num_days().to_string()]))),
        _ => Ok(None),
    }
}

/// An account's calendar would not show this day on the phone any more
pub fn too_old(date: &str) -> bool {
    far(date, "", Local::now().date_naive()).is_err()
}

/// `far` for a new event, once it is saved in `cal`
pub fn far_away(cal: &str, date: &str, title: &str) -> Option<String> {
    if cal.is_empty() { None } else { far(date, title, Local::now().date_naive()).ok()? }
}

/// A new event in an account's calendar. False: not possible, keep it on
/// the phone. The caller saves, then `changed`
pub fn add(s: &mut Store, cal: &str, date: &str, time: &str, title: &str, remind: i32) -> bool {
    calsync::add_event(s, cal, date, time, title, remind, &zone(), &stamp())
}

/// The sheet's Save for a new event. False: it is on the phone, though
/// `cal` was picked. The caller saves the store
pub fn add_new(s: &mut Store, cal: &str, date: &str, time: &str, title: &str, remind: i32) -> bool {
    // one from long ago would leave the phone after the next sync
    let there = cal.is_empty() || (!too_old(date) && add(s, cal, date, time, title, remind));
    if there {
        s.data.prefs.insert("cal_last".into(), cal.into());
    }
    if cal.is_empty() || !there {
        s.add_event_full(date, time, title, remind);
    }
    there
}

/// The sheet's reminder choice for an event: one that is none of the
/// choices shows as the first
fn choice(e: &Event) -> usize {
    REMIND_MINUTES.iter().position(|m| *m == e.remind).unwrap_or(0)
}

/// The sheet opens on this event, with this time (None: all day) and title.
/// What is saved or deleted later is this one, whatever a sync does in the
/// meantime. Gives its calendar and reminder choice as they are in the
/// store: the list may be older, and Save would take the difference for a
/// change. None: the event is gone
pub fn open_event(s: &Store, id: i64, time: Option<&str>, title: &str) -> Option<(String, i32)> {
    let e = s.data.events.iter().find(|e| e.id == id).map(|e| shown(e, time, title));
    let now = e.as_ref().map(|e| (e.cal.clone(), choice(e) as i32));
    OPENED.with(|o| *o.borrow_mut() = e);
    now
}

/// The sheet opens on a new event
pub fn open_new() {
    OPENED.with(|o| *o.borrow_mut() = None);
}

/// The calendar of the event in the sheet (None: a new event), and `choice`,
/// the one picked for it. When a sync put the event somewhere else since the
/// sheet opened (`undo_move`), the sheet goes with it, and so does a choice
/// that was only where it was: just what the user picked is a move
pub fn opened_cal(d: &crate::store::Data, choice: &str) -> (Option<String>, String) {
    OPENED.with(|o| {
        let mut o = o.borrow_mut();
        let Some(was) = o.as_mut() else { return (None, choice.into()) };
        let mut choice = choice.to_string();
        // the phone's own events have no address, only their id
        let there = |e: &Event| (&e.cal, &e.href, &e.uid) == (&was.cal, &was.href, &was.uid) && (e.id == was.id || !was.cal.is_empty());
        if !d.events.iter().any(there) {
            if let Some(now) = d.events.iter().find(|e| e.id == was.id) {
                if choice == was.cal {
                    choice = now.cal.clone();
                }
                (was.cal, was.href, was.uid) = (now.cal.clone(), now.href.clone(), now.uid.clone());
            }
        }
        (Some(was.cal.clone()), choice)
    })
}

/// The event with what the list showed of it: that may be older. One that
/// was all day there and has a time now was at 00:00, as the sheet shows it
fn shown(e: &Event, time: Option<&str>, title: &str) -> Event {
    let all_day = e.all_day && time.is_none();
    let time = if all_day { &e.time } else { time.unwrap_or("00:00") };
    Event { time: time.into(), all_day, title: title.into(), ..e.clone() }
}

fn opened(id: i64) -> Option<Event> {
    OPENED.with(|o| o.borrow().clone()).filter(|e| e.id == id)
}

/// What the sheet says against the event it was opened on
fn touched(was: &Event, time: &str, title: &str, remind: i32, cal: &str) -> Option<Change> {
    let picked = remind.clamp(0, 3) as usize;
    let remind = (choice(was) != picked).then(|| REMIND_MINUTES[picked]);
    Change::touched(was, time, title, remind, cal)
}

/// The event sheet's Save. `cal`: the calendar chosen, "" on this phone
pub fn save_event(id: i64, time: &str, title: &str, remind: i32, cal: &str) {
    // not there any more: `change` says so
    let Some(was) = opened(id) else { return change(None, Change::Delete, TRIES) };
    if let Some(ch) = touched(&was, time, title, remind, cal) {
        change(Some(was), ch, TRIES);
    }
}

/// Its delete button
pub fn delete_event(id: i64) {
    change(opened(id), Change::Delete, TRIES);
}

fn gone_text() -> String {
    tr("This event is no longer there")
}

/// What comes next for a change the user made in the sheet
#[derive(Debug, PartialEq)]
enum Act {
    /// Work it out for the event as it is now
    Work(Box<Event>),
    /// The same later, with this many tries left
    Again(u32),
    /// Not possible: the words for the user
    Say(String),
    Done,
}

/// Can `ch`, made on `was` (None: the list no longer had it when the sheet
/// opened), be made on the event as it is now? Whatever stands in the way
/// is said
fn plan(s: &Store, was: Option<&Event>, ch: &Change, today: chrono::NaiveDate) -> Act {
    let gone = || Act::Say(gone_text());
    let Some(was) = was else { return gone() };
    match calsync::find(s, was, ch) {
        // a series by now, or a calendar the user may only read
        calsync::Found::Event(e) if s.event_readonly(&e) => Act::Say(trf("“%1” can no longer be changed on this phone.", &[&was.title])),
        calsync::Found::Event(e) => match ch {
            Change::Save { cal: Some(to), .. } if !to.is_empty() => far(&e.date, &e.title, today).map_or_else(Act::Say, |_| Act::Work(e)),
            _ => Act::Work(e),
        },
        calsync::Found::Conflict => Act::Say(trf("“%1” was changed on the server. The server copy is kept.", &[&was.title])),
        // without its calendar it was not the server that deleted it
        calsync::Found::Gone if s.data.account_cals.iter().any(|c| c.id == was.cal) => Act::Say(trf("“%1” was deleted on the server.", &[&was.title])),
        calsync::Found::Gone => gone(),
    }
}

/// After an attempt. `busy`: a sync is running. It ends with the file and
/// the list agreeing, so only tries after it count
fn after(done: Applied, tries: u32, busy: bool) -> Act {
    match done {
        Applied::Done => Act::Done,
        Applied::Stale if busy => Act::Again(tries),
        Applied::Stale if tries > 1 => Act::Again(tries - 1),
        Applied::Stale | Applied::Refused => Act::Say(tr("This event could not be changed. Update your calendars and try again")),
    }
}

/// `after`, done
fn go_on(done: Applied, was: Event, ch: Change, tries: u32) {
    match after(done, tries, busy()) {
        Act::Again(left) => slint::Timer::single_shot(std::time::Duration::from_millis(STALE_MS), move || change(Some(was), ch, left)),
        Act::Say(text) => {
            show(Part::Calendar);
            tell(text);
        }
        Act::Work(_) | Act::Done => {}
    }
}

/// Works the change out (an account's event in the background: its text is
/// in the calendar's file), then puts it in the list and the queue. If a
/// sync changed the event in between, again, `tries` times at most
fn change(was: Option<Event>, ch: Change, tries: u32) {
    let Some(st) = controller::shared() else { return };
    let Ok(s) = st.try_borrow() else {
        return match was {
            Some(was) => go_on(Applied::Stale, was, ch, tries),
            None => tell(gone_text()),
        };
    };
    let act = plan(&s.store, was.as_ref(), &ch, Local::now().date_naive());
    let (e, was) = match (act, was) {
        (Act::Work(e), Some(was)) => (*e, was),
        (Act::Say(text), _) => {
            drop(s);
            show(Part::Calendar);
            return tell(text);
        }
        _ => return,
    };
    let wait = calsync::waiting(&s.store, &e);
    let to = match &ch {
        Change::Save { cal, .. } => s.store.data.account_cals.iter().find(|c| Some(&c.id) == cal.as_ref()).cloned(),
        Change::Delete => None,
    };
    drop(s);
    // the phone's own: no file to read, done at once
    if e.cal.is_empty() {
        let ready = calsync::prepare(&e, None, &ch, to.as_ref(), &zone(), &stamp(), false);
        return finish(was, e, wait, ch, ready, tries);
    }
    crate::bg(move || {
        let base = match &wait {
            Some((_, body, etag)) => Some((etag.clone(), body.clone())),
            None => crate::calcache::load(&e.cal).and_then(|v| v.into_iter().find(|i| i.href == e.href)).and_then(|i| Some((i.etag, i.raw?))),
        };
        let ready = calsync::prepare(&e, base.as_ref(), &ch, to.as_ref(), &zone(), &stamp(), wait.is_some());
        let _ = slint::invoke_from_event_loop(move || finish(was, e, wait, ch, ready, tries));
    });
}

fn finish(was: Event, e: Event, wait: calsync::Waiting, ch: Change, ready: calsync::Prepared, tries: u32) {
    let Some(st) = controller::shared() else { return };
    let Ok(mut s) = st.try_borrow_mut() else { return go_on(Applied::Stale, was, ch, tries) };
    let done = match ready {
        calsync::Prepared::Ready(r) => calsync::commit(&mut s.store, &e, &wait, *r),
        calsync::Prepared::Stale => Applied::Stale,
        calsync::Prepared::Refused => Applied::Refused,
    };
    let sends = !s.store.data.pending.is_empty();
    if done == Applied::Done {
        s.store.save();
    }
    drop(s);
    if done == Applied::Done {
        show(Part::Calendar);
        if ch == Change::Delete {
            toast(&tr("Event deleted"));
        }
        if let Change::Save { cal: Some(to), .. } = &ch {
            far_away(to, &e.date, &e.title).into_iter().for_each(tell);
        }
        if sends {
            changed(&st);
        }
    }
    go_on(done, was, ch, tries);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_message_at_a_time_and_only_when_seen() {
        let mut t = Toasts::default();
        for x in ["a", "b", "a", "c"] {
            t.add(x.into());
        }
        assert_eq!(t.next(1000, false), None, "the screen is off");
        assert_eq!(t.next(1000, true).as_deref(), Some("a"));
        assert_eq!(t.next(3999, true), None, "the last one is still up");
        assert_eq!(t.next(4000, true).as_deref(), Some("b"));
        assert_eq!(t.next(9000, false), None);
        assert_eq!(t.next(100, true).as_deref(), Some("c"), "the clock was set back");
        assert_eq!(t.next(99000, true), None);
    }

    fn today() -> chrono::NaiveDate {
        "2026-12-26".parse().unwrap()
    }
    fn accounts(ids: &[&str]) -> Vec<Account> {
        ids.iter().map(|id| Account { id: id.to_string(), cal: true, ..Default::default() }).collect()
    }
    fn ids(l: &[&str]) -> Vec<String> {
        l.iter().map(|x| x.to_string()).collect()
    }
    fn cal(id: &str) -> Turn {
        (id.into(), Part::Calendar)
    }
    fn con(id: &str) -> Turn {
        (id.into(), Part::Contacts)
    }
    fn cals(l: &[&str]) -> Vec<Turn> {
        l.iter().map(|x| cal(x)).collect()
    }

    #[test]
    fn one_account_syncs_while_another_waits() {
        let mut t = Turns { now: cals(&["a1"]).into_iter().collect(), ..Default::default() };
        assert!(t.has(&cal("a1")));
        assert!(!t.has(&cal("a2")), "a1's sync is not a2's");
        t.ask(cals(&["a2"]), true);
        t.ask(cals(&["a2"]), false);
        assert!(t.has(&cal("a2")), "its turn comes");
        t.now.clear();
        assert_eq!(t.next(&accounts(&["a1", "a2"]), 0), (cals(&["a2"]), true), "asked for out loud once is enough");
        assert!(!t.has(&cal("a1")));
        assert_eq!(t.next(&accounts(&["a1", "a2"]), 0), (vec![], false));
    }

    #[test]
    fn a_removed_account_has_no_turn() {
        let mut t = Turns::default();
        t.ask(cals(&["a1"]), true);
        assert_eq!(t.next(&accounts(&["a2"]), 0), (vec![], false));
        // nor does its loudness go to another
        t.ask(cals(&["a1"]), true);
        t.ask(cals(&["a2"]), false);
        assert_eq!(t.next(&accounts(&["a2"]), 0), (cals(&["a2"]), false));
    }

    #[test]
    fn a_new_account_waits_for_its_old_files_to_go() {
        let mut t = Turns::default();
        t.hold("a2", &PARTS);
        assert_eq!(t.ready(cals(&["a1", "a2"]), &accounts(&["a1", "a2"])), cals(&["a1"]));
        assert!(t.has(&cal("a2")), "it syncs by itself, soon");
        t.let_in("a2", &PARTS);
        assert_eq!(t.ready(cals(&["a1", "a2"]), &accounts(&["a1", "a2"])), cals(&["a1", "a2"]));
    }

    #[test]
    fn the_sheet_keeps_what_the_list_showed() {
        let mut s = Store::memory(crate::store::Data::default());
        let id = s.add_event_full("2026-12-28", "14:00", "New title", 30);
        open_event(&s, id, Some("09:00"), "Title");
        let e = opened(id).unwrap();
        assert_eq!((e.time.as_str(), e.title.as_str(), e.date.as_str()), ("09:00", "Title", "2026-12-28"));
        assert!(opened(id + 1).is_none());
        open_event(&s, 99, Some("09:00"), "Title");
        assert!(opened(id).is_none() && opened(99).is_none());
    }

    #[test]
    fn the_sheet_opens_on_the_stored_event() {
        let (mut s, _) = with_event();
        // the list was drawn with the event in a1/c1, no reminder; a sync has
        // put it back on the phone since, with one
        let id = s.data.events[0].id;
        let e = &mut s.data.events[0];
        e.cal.clear();
        e.href.clear();
        e.remind = 60;
        let (cal, remind) = open_event(&s, id, Some("09:00"), "A").expect("it is there");
        assert_eq!((cal.as_str(), remind), ("", 2));
        let was = opened(id).unwrap();
        assert_eq!(touched(&was, "09:00", "A", remind, &cal), None, "nothing was touched: no move");
        assert_eq!(touched(&was, "09:00", "B", remind, &cal), Some(save_title("B")));
        // gone: the list's own values stand
        assert_eq!(open_event(&s, 99, Some("09:00"), "A"), None);
        open_event(&s, id, Some("09:00"), "A");
        assert_eq!(opened_cal(&s.data, "").0.as_deref(), Some(""));
        open_new();
        assert_eq!(opened_cal(&s.data, "a1/c1"), (None, "a1/c1".to_string()));
    }

    #[test]
    fn an_all_day_event_that_got_a_time() {
        let (mut s, _) = with_event();
        let id = s.data.events[0].id;
        // the list still says "All day", the sheet shows 00:00
        open_event(&s, id, None, "A");
        let was = opened(id).unwrap();
        assert_eq!(touched(&was, "00:00", "A", 0, "a1/c1"), None, "nothing was touched");
        let title = touched(&was, "00:00", "B", 0, "a1/c1").unwrap();
        assert!(matches!(plan(&s, Some(&was), &title, today()), Act::Work(_)), "the time is no conflict");
        let time = touched(&was, "14:00", "A", 0, "a1/c1").unwrap();
        assert!(matches!(plan(&s, Some(&was), &time, today()), Act::Say(_)), "this one is");
        assert!(matches!(plan(&s, Some(&was), &Change::Delete, today()), Act::Say(_)), "not the event that was seen");
        // it stayed all day
        put(&mut s, |e| (e.all_day, e.time, e.end) = (true, String::new(), String::new()));
        open_event(&s, id, None, "A");
        let was = opened(id).unwrap();
        assert_eq!(touched(&was, "00:00", "A", 0, "a1/c1"), None);
        assert!(matches!(plan(&s, Some(&was), &Change::Delete, today()), Act::Work(_)));
        // the other way round: the list has a time that is no more
        open_event(&s, id, Some("09:00"), "A");
        let was = opened(id).unwrap();
        assert_eq!(touched(&was, "09:00", "A", 0, "a1/c1"), None);
        let time = touched(&was, "14:00", "A", 0, "a1/c1").unwrap();
        assert!(matches!(plan(&s, Some(&was), &time, today()), Act::Say(_)), "not dropped without a word");
    }

    #[test]
    fn the_sheet_follows_an_event_that_was_put_back() {
        let (mut s, _) = with_event();
        s.add_account(Account { cal: true, ..Default::default() });
        let _ = s.set_account_cals("a2", &[crate::caldav::RemoteCal { href: "https://two.example.test/c/".into(), name: "Home".into(), writable: true, ..Default::default() }]);
        let id = s.data.events[0].id;
        let row = |s: &Store, choice: &str| {
            let (own, id) = opened_cal(&s.data, choice);
            crate::calview::picked(&s.data, &id, own.as_deref())
        };
        open_event(&s, id, Some("09:00"), "A");
        assert_eq!(row(&s, "a1/c1").name, "Work");
        // its calendar goes, the move is undone: it is in the other account
        s.data.account_cals.retain(|c| c.id != "a1/c1");
        let e = &mut s.data.events[0];
        (e.cal, e.href, e.uid) = ("a2/c2".into(), "https://two.example.test/c/b.ics".into(), "b".into());
        let now = row(&s, "a1/c1");
        assert_eq!((now.id.as_str(), now.name.as_str()), ("a2/c2", "Home"));
        assert_eq!(row(&s, &now.id), now, "and stays so");
        let was = opened(id).unwrap();
        assert_eq!(touched(&was, "09:00", "A", 0, &now.id), None, "no move");
        // the phone really picked: before or after it was put back
        assert_eq!(row(&s, "").name, "On this phone");
        assert_eq!(touched(&was, "09:00", "A", 0, ""), Some(Change::Save { time: None, title: None, remind: None, cal: Some(String::new()) }));
        // put back on the phone
        open_event(&s, id, Some("09:00"), "A");
        let e = &mut s.data.events[0];
        (e.cal, e.href, e.uid) = Default::default();
        let now = row(&s, "a2/c2");
        assert_eq!((now.id.as_str(), now.name.as_str()), ("", "On this phone"));
        assert_eq!(touched(&opened(id).unwrap(), "09:00", "A", 0, ""), None);
        // and from there to an account, with another event on the phone
        s.add_event_full("2026-12-28", "09:00", "Other", 0);
        let e = &mut s.data.events[0];
        (e.cal, e.href, e.uid) = ("a2/c2".into(), "https://two.example.test/c/b.ics".into(), "b".into());
        assert_eq!(row(&s, "").name, "Home");
        // gone: nothing to follow
        s.data.events.clear();
        assert_eq!(row(&s, "a2/c2").id, "a2/c2");
    }

    #[test]
    fn the_last_calendar_is_one_that_took_the_event() {
        let (mut s, _) = with_event();
        let last = |s: &Store| s.data.prefs.get("cal_last").cloned();
        s.data.account_cals[0].writable = false;
        assert!(!add_new(&mut s, "a1/c1", "2026-12-28", "11:00", "New", 0));
        assert_eq!(last(&s), None);
        assert_eq!(s.data.events.last().unwrap().cal, "", "kept on the phone");
        s.data.account_cals[0].writable = true;
        assert!(add_new(&mut s, "a1/c1", "2026-12-28", "11:00", "New", 0));
        assert_eq!(last(&s).as_deref(), Some("a1/c1"));
        assert_eq!(s.data.events.last().unwrap().cal, "a1/c1");
        assert!(!add_new(&mut s, "a9/c9", "2026-12-28", "11:00", "New", 0));
        assert_eq!(last(&s).as_deref(), Some("a1/c1"));
        assert!(add_new(&mut s, "", "2026-12-28", "11:00", "New", 0));
        assert_eq!(last(&s).as_deref(), Some(""));
    }

    #[test]
    fn asking_for_a_waiting_account_makes_it_loud() {
        let mut t = Turns::default();
        t.ask(cals(&["a1"]), false);
        t.louder("a1");
        t.louder("a2");
        assert_eq!(t.next(&accounts(&["a1", "a2"]), 0), (cals(&["a1"]), true), "and asks for no other");
    }

    #[test]
    fn what_waits_is_due_however_fresh_the_last_sync() {
        let mut s = Store::memory(Data::default());
        for _ in 0..3 {
            let id = s.add_account(Account { cal: true, last_sync: 1000, ..Default::default() });
            let _ = s.set_account_cals(&id, &[crate::caldav::RemoteCal { href: format!("https://{id}.example.test/c/"), name: "Home".into(), writable: true, ..Default::default() }]);
        }
        assert!(unsent(&s.data, Part::Calendar).is_empty());
        assert!(due(&s.data, Part::Calendar, 300, 1100).is_empty());
        s.queue(crate::store::Pending { cal: "a2/c2".into(), href: "https://a2.example.test/c/1.ics".into(), op: "put".into(), ..Default::default() });
        assert_eq!(unsent(&s.data, Part::Calendar), ["a2"]);
        assert_eq!(due(&s.data, Part::Calendar, 300, 1100), ["a2"], "a change does not wait for the others to get old");
        assert_eq!(due(&s.data, Part::Calendar, 300, 1300), ["a1", "a2", "a3"]);
        assert_eq!(due(&s.data, Part::Calendar, 0, 1100), ["a1", "a2", "a3"]);
        // the old half of a move waits for the new one, not for a sync
        s.data.pending[0].moved = Some(Box::new(crate::store::Move { cal: "a3/c3".into(), href: "https://a3.example.test/c/1.ics".into(), event: with_event().1, change: None }));
        assert!(unsent(&s.data, Part::Calendar).is_empty() && due(&s.data, Part::Calendar, 300, 1100).is_empty());
        s.data.pending[0].moved = None;
        // synced while the clock was ahead
        s.data.accounts[0].last_sync = 9000;
        assert_eq!(due(&s.data, Part::Calendar, 300, 1100), ["a1", "a2"]);
        s.data.accounts[0].last_sync = 1000;
        // added while the screen was off: never synced
        s.data.accounts[2].last_sync = 0;
        assert_eq!(unsent(&s.data, Part::Calendar), ["a2", "a3"]);
        // not used for the Calendar
        s.data.accounts[1].cal = false;
        assert_eq!((unsent(&s.data, Part::Calendar), due(&s.data, Part::Calendar, 300, 1100)), (ids(&["a3"]), ids(&["a3"])));
    }

    #[test]
    fn a_sync_that_failed_waits() {
        let mut t = Turns::default();
        assert!(t.may(&cal("a1"), By::Itself, 0));
        // each time twice as long, up to an hour
        let mut now = 1000;
        for wait in [300, 600, 1200, 2400, 3600, 3600, 3600] {
            t.ended(&cal("a1"), Pause::Failed, 0, now);
            assert!(!t.may(&cal("a1"), By::Itself, now + wait - 1) && !t.may(&cal("a1"), By::Change, now + wait - 1), "{wait}");
            assert!(t.may(&cal("a1"), By::User, now) && t.may(&cal("a2"), By::Itself, now));
            now += wait;
            assert!(t.may(&cal("a1"), By::Itself, now));
        }
        // well again: from the start
        t.ended(&cal("a1"), Pause::None, 0, now);
        assert!(t.may(&cal("a1"), By::Itself, now));
        // as long as the server asks, within reason
        t.ended(&cal("a1"), Pause::Failed, 900, now);
        assert!(!t.may(&cal("a1"), By::Itself, now + 899) && t.may(&cal("a1"), By::Itself, now + 900));
        t.ended(&cal("a1"), Pause::Failed, u64::MAX, now);
        assert!(t.may(&cal("a1"), By::Itself, now + 6 * 3600));
        for _ in 0..100 {
            t.ended(&cal("a1"), Pause::Failed, 0, now);
        }
        // a wrong password is not tried again until the user does something
        t.ended(&cal("a1"), Pause::Password, 0, now);
        assert!(!t.may(&cal("a1"), By::Itself, now + 1_000_000) && !t.may(&cal("a1"), By::Change, now + 1_000_000) && t.may(&cal("a1"), By::User, now));
        // nothing failed, but it waits: a new change does not
        t.ended(&cal("a2"), Pause::Short, 0, now);
        assert!(!t.may(&cal("a2"), By::Itself, now + 299) && t.may(&cal("a2"), By::Change, now) && t.may(&cal("a2"), By::Itself, now + 300));
        // a new password while the old one was still in use
        t.now.insert(cal("a3"));
        t.new_pass("a3");
        t.ended(&cal("a3"), Pause::Password, 0, now);
        assert!(t.may(&cal("a3"), By::Change, now) && t.may(&cal("a3"), By::Itself, now), "the next one goes");
        t.ended(&cal("a3"), Pause::Password, 0, now);
        assert!(!t.may(&cal("a3"), By::Itself, now), "the new one is wrong too");
        t.new_pass("a3");
        t.now.remove(&cal("a3"));
        assert!(t.may(&cal("a3"), By::Itself, now));
        // what may not go now is not forgotten
        assert_eq!(t.let_go(cals(&["a2", "a3"]), By::Itself, now), cals(&["a3"]));
        assert!(t.cut.contains(&cal("a2")) && !t.cut.contains(&cal("a3")));
        // nor do they get past it as the next ones after another sync
        t.ask(cals(&["a1", "a2"]), false);
        assert_eq!(t.next(&accounts(&["a1", "a2"]), now), (cals(&["a2"]), false));
        t.ask(cals(&["a1"]), true);
        assert_eq!(t.next(&accounts(&["a1", "a2"]), now), (cals(&["a1"]), true));
    }

    #[test]
    fn who_comes_when_the_phone_is_in_use_again() {
        let time = 1_000_000;
        let mut s = Store::memory(Data::default());
        for last_sync in [time - 100, time - 100, time - 1800, time - 100] {
            let id = s.add_account(Account { cal: true, last_sync, ..Default::default() });
            let _ = s.set_account_cals(&id, &[crate::caldav::RemoteCal { href: format!("https://{id}.example.test/c/"), name: "Home".into(), writable: true, ..Default::default() }]);
        }
        let mut t = Turns::default();
        assert_eq!(t.look(&s.data, &PARTS, time, 0), cals(&["a3"]), "none for half an hour");
        // cut in the middle, however fresh the last one was
        t.cut.insert(cal("a1"));
        t.cut.insert(cal("a9"));
        assert_eq!(t.look(&s.data, &PARTS, time, 0), cals(&["a3", "a1"]));
        s.queue(crate::store::Pending { cal: "a2/c2".into(), href: "https://a2.example.test/c/1.ics".into(), op: "put".into(), ..Default::default() });
        assert_eq!(t.look(&s.data, &PARTS, time, 0), cals(&["a2", "a3", "a1"]));
        // the server refuses: a change that waits is not tried each minute
        t.ended(&cal("a2"), Pause::Failed, 0, 0);
        assert_eq!((t.look(&s.data, &PARTS, time, 60), t.look(&s.data, &PARTS, time, 300)), (cals(&["a3", "a1"]), cals(&["a2", "a3", "a1"])));
        // it syncs already
        t.now.insert(cal("a3"));
        assert_eq!(t.look(&s.data, &PARTS, time, 60), cals(&["a1"]));
    }

    #[test]
    fn when_to_look() {
        let look = |later, minute, free, busy| time_to_look(later, minute, || free, busy);
        assert!(look(true, false, true, false), "at once after the screen comes back");
        assert!(look(false, true, true, false), "and once a minute");
        assert!(!look(false, false, true, false));
        assert!(!look(true, true, false, false), "screen off, locked, not allowed");
        assert!(!look(true, true, true, true), "one runs");
        let asked = std::cell::Cell::new(false);
        time_to_look(false, false, || { asked.set(true); true }, false);
        assert!(!asked.get(), "most seconds it costs nothing");
    }

    #[test]
    fn a_day_the_phone_does_not_show() {
        let (mut s, _) = with_event();
        let days = |n: i64| (today() + chrono::Duration::days(n)).to_string();
        assert_eq!((far(&days(-90), "A", today()), far(&days(400), "A", today())), (Ok(None), Ok(None)));
        assert_eq!(far(&days(401), "A", today()), Ok(Some("“A” goes to the server. This phone shows it from 400 days before.".into())));
        let old = "“Old” is too old for an account's calendar: only the last 90 days are shown. Nothing was changed.";
        // the phone's own event, into the account
        let id = s.add_event_full(&days(-91), "09:00", "Old", 0);
        let was = s.data.events.iter().find(|e| e.id == id).unwrap().clone();
        let to = |cal: &str| Change::Save { time: None, title: None, remind: None, cal: Some(cal.into()) };
        assert_eq!(plan(&s, Some(&was), &to("a1/c1"), today()), Act::Say(old.into()));
        assert!(matches!(plan(&s, Some(&was), &save_title("B"), today()), Act::Work(_)), "it can still be changed here");
        assert!(matches!(plan(&s, Some(&was), &to(""), today()), Act::Work(_)));
        // a new one stays on the phone
        assert!(!add_new(&mut s, "a1/c1", "2001-01-01", "09:00", "New", 0));
        assert_eq!(s.data.events.last().unwrap().cal, "");
        assert_eq!(far_away("", "2099-01-01", "A"), None);
        assert!(far_away("a1/c1", "2099-01-01", "A").is_some());
    }

    #[test]
    fn a_missing_password_is_not_a_locked_phone() {
        let there = || accounts(&["a1", "a2"]);
        let pass = |id: &str| (id == "a1").then(|| "p".to_string());
        let names = |v: Vec<(Account, String)>| v.into_iter().map(|(a, _)| a.id).collect::<Vec<_>>();
        let (jobs, none) = with_pass(there(), true, pass);
        assert_eq!((names(jobs), none), (ids(&["a1"]), ids(&["a2"])));
        let (jobs, none) = with_pass(there(), false, |_| None);
        assert_eq!((names(jobs), none), (vec![], vec![]), "locked: nobody knows");
        let mut s = Store::memory(crate::store::Data { accounts: there(), ..Default::default() });
        assert!(ask_pass(&mut s, &ids(&["a2"])));
        assert_eq!(s.data.accounts[1].error, "Enter the password again: Settings > Accounts > Change password");
        assert_eq!(s.data.accounts[0].error, "");
        assert!(!ask_pass(&mut s, &ids(&["a2"])), "said already");
    }

    fn save_title(t: &str) -> Change {
        Change::Save { time: None, title: Some(t.into()), remind: None, cal: None }
    }

    /// An account with one calendar, and "A" in it as the server has it
    fn with_event() -> (Store, Event) {
        let mut s = Store::memory(crate::store::Data::default());
        s.add_account(Account { cal: true, ..Default::default() });
        let _ = s.set_account_cals("a1", &[crate::caldav::RemoteCal { href: "https://dav.example.test/c/".into(), name: "Work".into(), writable: true, ..Default::default() }]);
        put(&mut s, |_| {});
        let e = s.data.events[0].clone();
        (s, e)
    }
    fn put(s: &mut Store, f: impl Fn(&mut crate::ics::IcsEvent)) {
        let mut e = crate::ics::IcsEvent { uid: "a".into(), date: "2026-12-28".into(), time: "09:00".into(), end: "10:00".into(), title: "A".into(), ..Default::default() };
        f(&mut e);
        s.set_account_events("a1/c1", &[("https://dav.example.test/c/a.ics".into(), e)]);
    }

    #[test]
    fn every_change_is_made_or_answered() {
        let text = |a: Act| match a {
            Act::Say(t) => t,
            a => panic!("{a:?}"),
        };
        for ch in [save_title("B"), Change::Delete] {
            let (mut s, was) = with_event();
            assert_eq!(plan(&s, Some(&was), &ch, today()), Act::Work(Box::new(was.clone())));
            // a series now, longer than a day, or no right to write there
            let only = "“A” can no longer be changed on this phone.";
            put(&mut s, |e| e.repeats = true);
            assert_eq!(text(plan(&s, Some(&was), &ch, today())), only);
            put(&mut s, |e| e.multi_day = true);
            assert_eq!(text(plan(&s, Some(&was), &ch, today())), only);
            put(&mut s, |_| {});
            s.data.account_cals[0].writable = false;
            assert_eq!(text(plan(&s, Some(&was), &ch, today())), only);
            s.data.account_cals[0].writable = true;
            // the same thing changed there
            put(&mut s, |e| e.title = "Theirs".into());
            assert_eq!(text(plan(&s, Some(&was), &ch, today())), "“A” was changed on the server. The server copy is kept.");
            s.set_account_events("a1/c1", &[]);
            assert_eq!(text(plan(&s, Some(&was), &ch, today())), "“A” was deleted on the server.");
            let _ = s.remove_account("a1");
            assert_eq!(text(plan(&s, Some(&was), &ch, today())), "This event is no longer there");
            // gone before the sheet opened
            assert_eq!(text(plan(&s, None, &ch, today())), "This event is no longer there");
        }
    }

    #[test]
    fn a_change_is_tried_again_but_not_for_ever() {
        let failed = Act::Say("This event could not be changed. Update your calendars and try again".into());
        assert_eq!(after(Applied::Done, TRIES, false), Act::Done);
        assert_eq!(after(Applied::Refused, TRIES, true), failed, "no use in trying again");
        let (mut left, mut n) = (TRIES, 1);
        while let Act::Again(t) = after(Applied::Stale, left, false) {
            (left, n) = (t, n + 1);
        }
        assert_eq!(n, TRIES);
        assert_eq!(after(Applied::Stale, left, false), failed);
        assert_eq!(after(Applied::Stale, left, true), Act::Again(left), "not while a sync runs");
    }

    #[test]
    fn accounts_that_are_due() {
        let a = |id: &str, last_sync, cal| Account { id: id.into(), last_sync, cal, ..Default::default() };
        let v = Data { accounts: vec![a("a1", 1000, true), a("a2", 100, true), a("a3", 0, false)], ..Default::default() };
        assert_eq!(due(&v, Part::Calendar, 300, 1200), ["a2"]);
        assert_eq!(due(&v, Part::Calendar, 200, 1200), ["a1", "a2"]);
        assert_eq!(due(&v, Part::Calendar, 0, 0), ["a1", "a2"], "contacts only: not ours");
    }

    // ---- two parts ----

    /// Used for both
    fn both(ids: &[&str]) -> Vec<Account> {
        ids.iter().map(|id| Account { id: id.to_string(), user: "ada".into(), server: "https://dav.example.test/".into(), label: "Home".into(), cal: true, contacts: true, ..Default::default() }).collect()
    }

    fn jobs(ids: &[&str]) -> Vec<Job> {
        let turns: Vec<Turn> = ids.iter().flat_map(|id| [cal(id), con(id)]).collect();
        line_up(both(ids).into_iter().map(|a| (a, "p".to_string())).collect(), &turns)
    }

    /// `work`, with what ran and what was said. `end`: how each one ends
    fn worked(jobs: Vec<Job>, loud: bool, go_on: impl Fn(Part) -> bool, end: impl Fn(&Turn) -> Outcome) -> (Vec<Turn>, Vec<String>) {
        let (ran, said) = (RefCell::new(Vec::new()), RefCell::new(Vec::new()));
        let sync = |j: &Job| {
            ran.borrow_mut().push(j.turn());
            (end(&j.turn()), 0)
        };
        work(jobs, loud, go_on, sync, |t| said.borrow_mut().extend(t));
        (ran.into_inner(), said.into_inner())
    }

    fn failed(text: &str, next: Pause) -> Outcome {
        Outcome { error: Some(text.into()), next, ..Default::default() }
    }

    #[test]
    fn each_part_has_its_own_wait() {
        let mut t = Turns::default();
        t.ended(&con("a1"), Pause::Failed, 0, 1000);
        assert!(!t.may(&con("a1"), By::Itself, 1299) && t.may(&con("a1"), By::Itself, 1300));
        assert!(t.may(&cal("a1"), By::Itself, 1000), "a fault in the contacts does not hold the calendars");
        t.ended(&cal("a1"), Pause::Failed, 900, 1000);
        t.ended(&con("a1"), Pause::None, 0, 1000);
        assert!(t.may(&con("a1"), By::Itself, 1000) && !t.may(&cal("a1"), By::Itself, 1899));
        assert_eq!(t.let_go(vec![cal("a1"), con("a1")], By::Itself, 1000), [con("a1")]);
        assert!(t.cut.contains(&cal("a1")) && !t.cut.contains(&con("a1")));
    }

    #[test]
    fn calendar_on_leaves_the_contacts_alone() {
        let mut t = Turns::default();
        for turn in [cal("a1"), con("a1")] {
            t.ended(&turn, Pause::Failed, 0, 1000);
            t.cut.insert(turn);
        }
        t.hold("a1", &[Part::Calendar]);
        assert!(t.may(&cal("a1"), By::Itself, 1000), "its first sync does not wait for the failure of before");
        assert!(!t.may(&con("a1"), By::Itself, 1000), "the contacts still wait");
        assert_eq!(t.cut, BTreeSet::from([con("a1")]));
        let all = both(&["a1"]);
        assert_eq!(t.ready(vec![cal("a1"), con("a1")], &all), [con("a1")], "only the calendars are held");
        assert!(t.has(&cal("a1")) && !t.has(&con("a1")));
        t.let_in("a1", &[Part::Calendar]);
        assert_eq!(t.ready(vec![cal("a1"), con("a1")], &all), [cal("a1"), con("a1")]);
        assert_eq!(first_turns(&all[0], &[Part::Calendar]), [cal("a1")], "the contacts are not synced again");
        assert_eq!(first_turns(&all[0], &PARTS), [cal("a1"), con("a1")]);
        assert!(first_turns(&Account { cal: false, ..all[0].clone() }, &[Part::Calendar]).is_empty());
    }

    #[test]
    fn a_wrong_password_holds_its_own_part() {
        let never = 1_000_000;
        for (one, other) in [(cal("a1"), con("a1")), (con("a1"), cal("a1"))] {
            let mut t = Turns::default();
            t.ended(&one, Pause::Password, 0, 0);
            assert!(!t.may(&one, By::Itself, never) && !t.may(&one, By::Change, never) && t.may(&one, By::User, 0));
            assert!(t.may(&other, By::Itself, 0) && t.may(&other, By::Change, 0), "{other:?} may take it");
            // the other one goes well, again and again: this one still waits
            t.ended(&other, Pause::None, 0, 0);
            assert!(!t.may(&one, By::Itself, never));
            // a new password while the other part still runs with the old one
            t.ended(&other, Pause::Password, 0, 0);
            t.now.insert(other.clone());
            t.new_pass("a1");
            assert!(t.may(&one, By::Itself, 0) && t.may(&other, By::Itself, 0), "a new one frees both");
            t.ended(&other, Pause::Password, 0, 0);
            assert!(t.may(&one, By::Itself, 0) && t.may(&other, By::Itself, 0), "that was the old one");
            // none in the vault: neither can go
            t.no_pass("a1", 0);
            for x in [&one, &other] {
                assert!(!t.may(x, By::Itself, never) && t.may(x, By::User, 0));
            }
            assert!(t.may(&cal("a2"), By::Itself, 0));
        }
    }

    #[test]
    fn contacts_are_due_after_six_hours_or_a_change() {
        assert_eq!((CONTACTS_OPEN, CONTACTS_AUTO), (3600, 21600));
        let time = 1_000_000;
        let mut s = Store::memory(Data::default());
        for card_sync in [time - CONTACTS_AUTO + 1, time - CONTACTS_AUTO, time + 9000, 0] {
            let id = s.add_account(Account { contacts: true, card_sync, ..Default::default() });
            s.data.books.push(crate::store::AddressBook { id: format!("{id}/b1"), account: id, ..Default::default() });
        }
        let mut t = Turns::default();
        assert_eq!(t.look(&s.data, &PARTS, time, 0), [con("a2"), con("a3"), con("a4")], "the clock was ahead, or none yet");
        s.data.accounts.iter_mut().for_each(|a| a.card_sync = time - 100);
        assert_eq!(t.look(&s.data, &PARTS, time, 0), []);
        assert_eq!(due(&s.data, Part::Contacts, CONTACTS_OPEN, time - 100 + CONTACTS_OPEN).len(), 4, "Contacts opens");
        s.data.card_changes.push(crate::store::CardChange { book: "a2/b1".into(), ..Default::default() });
        assert_eq!(unsent(&s.data, Part::Contacts), ["a2"], "a change goes up alone");
        assert_eq!(t.look(&s.data, &PARTS, time, 0), [con("a2")]);
        t.ended(&con("a2"), Pause::Failed, 0, 0);
        assert_eq!(t.look(&s.data, &PARTS, time, 299), [], "not each minute");
        // the calendars have their own half hour
        s.data.accounts[0].cal = true;
        s.data.accounts[0].last_sync = time - 1800;
        assert_eq!(t.look(&s.data, &PARTS, time, 0), [cal("a1")]);
    }

    #[test]
    fn without_the_phones_permission_only_the_calendar_runs() {
        for (on, off) in [(Part::Calendar, Part::Contacts), (Part::Contacts, Part::Calendar)] {
            let id = format!("only-{on:?}");
            let (ran, _) = worked(jobs(&[&id]), false, |p| p == on, |_| Outcome::default());
            assert_eq!(ran, [(id.clone(), on)]);
            // the other one is not forgotten, nor does it keep this one busy
            assert!(turns().cut.remove(&(id.clone(), off)) && !turns().has(&(id, off)));
            assert_eq!(to_look(|_| true, false, |p| p == on, false), [on]);
            assert_eq!(to_look(|p| p == off, false, |p| p == on, false), []);
            assert_eq!(to_look(|p| p == off, false, |_| true, false), [off], "at once when it is allowed again");
        }
        assert_eq!(to_look(|_| false, true, |_| true, false), PARTS);
        assert_eq!(to_look(|_| true, true, |_| true, true), []);
        let mut t = Turns::default();
        t.cut.extend([cal("a1"), con("a1")]);
        let d = Data { accounts: vec![Account { last_sync: 100, card_sync: 100, ..both(&["a1"]).remove(0) }], ..Default::default() };
        assert_eq!(t.look(&d, &[Part::Calendar], 100, 0), [cal("a1")]);
    }

    #[test]
    fn a_part_that_is_off_has_no_turn() {
        let mut v = both(&["a1", "a2", "a3"]);
        v[0].contacts = false;
        v[1].cal = false;
        let all: Vec<Turn> = v.iter().flat_map(|a| [cal(&a.id), con(&a.id)]).collect();
        let some = [cal("a1"), con("a2"), cal("a3"), con("a3")];
        assert_eq!(v.iter().flat_map(turns_of).collect::<Vec<_>>(), some);
        let mut t = Turns::default();
        assert_eq!(t.ready(all.clone(), &v), some);
        t.ask(all.clone(), false);
        let mut next = t.next(&v, 0).0;
        next.sort();
        assert_eq!(next, [cal("a1"), con("a2"), cal("a3"), con("a3")]);
        // switched off after a sync of it was cut
        t.cut.extend(all);
        let d = Data { accounts: v, ..Default::default() };
        assert_eq!(t.look(&d, &PARTS, 0, 0), [cal("a1"), cal("a3"), con("a2"), con("a3")]);
    }

    #[test]
    fn an_edit_during_a_sync_gets_one_more() {
        let mut t = Turns::default();
        t.now.insert(con("a1"));
        assert_eq!(t.look(&Data { accounts: both(&["a1"]), ..Default::default() }, &PARTS, 0, 0), [cal("a1")], "never beside itself");
        t.ask(vec![con("a1")], false);
        t.ask(vec![con("a1")], false);
        t.ended(&con("a1"), Pause::Short, 0, 0);
        t.now.clear();
        assert_eq!(t.next(&both(&["a1"]), 0), (vec![con("a1")], false));
        assert_eq!(t.next(&both(&["a1"]), 0), (vec![], false));
    }

    #[test]
    fn many_changes_are_one_sync() {
        use i_slint_core::{animations::Instant, timers::TimerList};
        let at = |ms: u64| Instant::default() + std::time::Duration::from_millis(ms);
        let n = Rc::new(std::cell::Cell::new((0, 0)));
        let ask = |part: Part| {
            let n = n.clone();
            soon(part, Rc::new(move || {
                let (a, b) = n.get();
                n.set(if part == Part::Calendar { (a + 1, b) } else { (a, b + 1) });
                // the first time the state is in use
                part == Part::Calendar || b > 0
            }));
        };
        for _ in 0..3 {
            ask(Part::Contacts);
        }
        ask(Part::Calendar);
        TimerList::maybe_activate_timers(at(WAIT_MS - 1));
        assert_eq!(n.get(), (0, 0));
        TimerList::maybe_activate_timers(at(WAIT_MS));
        assert_eq!(n.get(), (1, 1), "neither puts the other off");
        TimerList::maybe_activate_timers(at(3 * WAIT_MS));
        assert_eq!(n.get(), (1, 2), "it is tried again");
        TimerList::maybe_activate_timers(at(9 * WAIT_MS));
        assert_eq!(n.get(), (1, 2));
    }

    #[test]
    fn the_calendars_wheel_is_not_for_contacts() {
        let mut t = Turns::default();
        t.now.insert(con("a1"));
        assert!(!t.any(Part::Calendar) && t.any(Part::Contacts));
        t.ask(vec![cal("a1")], false);
        assert!(t.any(Part::Calendar), "its turn comes");
    }

    #[test]
    fn calendars_come_before_contacts() {
        let turns = [con("a1"), cal("a2"), con("a2"), cal("a1")];
        let there = both(&["a1", "a2"]).into_iter().map(|a| (a, "p".to_string())).collect();
        let order: Vec<Turn> = line_up(there, &turns).iter().map(Job::turn).collect();
        assert_eq!(order, [cal("a1"), cal("a2"), con("a1"), con("a2")], "a big address book keeps no calendar waiting");
    }

    #[test]
    fn each_part_tries_the_password_once() {
        let wrong = |turns: Vec<Turn>| move |t: &Turn| if turns.contains(t) { failed("Wrong", Pause::Password) } else { Outcome::default() };
        let all = [cal("w1"), cal("w2"), con("w1"), con("w2")];
        let (ran, said) = worked(jobs(&["w1", "w2"]), true, |_| true, wrong(vec![cal("w1"), con("w1")]));
        assert_eq!((ran, said), (all.to_vec(), ids(&["Home: Wrong"])), "said once for both");
        assert!(!turns().may(&cal("w1"), By::Itself, clock()) && !turns().may(&con("w1"), By::Itself, clock()));
        let (ran, said) = worked(jobs(&["w3"]), true, |_| true, wrong(vec![con("w3")]));
        assert_eq!((ran, said), (vec![cal("w3"), con("w3")], ids(&["Home (Contacts): Wrong"])));
        assert!(turns().may(&cal("w3"), By::Itself, clock()), "calendars that work go on");
    }

    #[test]
    fn a_calendars_error_does_not_wait_for_the_contacts() {
        let order = |e: &'static str| {
            let log = RefCell::new(Vec::new());
            let sync = |j: &Job| {
                log.borrow_mut().push(format!("{:?}", j.part));
                (if j.part == Part::Calendar { failed(e, Pause::Failed) } else { Outcome::default() }, 0)
            };
            work(jobs(&["o1"]), true, |_| true, sync, |t| log.borrow_mut().extend(t));
            log.into_inner()
        };
        assert_eq!(order("Slow"), ["Calendar", "Home: Slow", "Contacts"]);
        // that is soon known of both
        assert_eq!(order("No network"), ["Calendar", "Contacts", "Home (Calendar): No network"]);
    }

    #[test]
    fn what_is_left_behind_is_taken() {
        let mut t = Turns::default();
        assert!(!t.left(false), "nothing waits");
        t.ask(vec![con("a1")], false);
        assert!(!t.left(true), "its turn comes when that sync ends");
        assert!(t.left(false), "nobody else would take it");
        t.next(&both(&["a1"]), 0);
        assert!(!t.left(false));
    }

    #[test]
    fn a_calendar_that_is_gone_is_said_when_nothing_else_goes() {
        let mut t = Turns::default();
        let off = [cal("a1")];
        assert!(!t.only_these(&off, &[con("a1")]), "the contacts go");
        assert!(t.only_these(&off, &[con("a2")]) && t.only_these(&off, &[]));
        assert!(t.only_these(&[cal("a1"), con("a1")], &[]), "neither may");
        t.now.insert(con("a1"));
        assert!(!t.only_these(&off, &[]), "they go already");
    }

    #[test]
    fn what_failed_is_said_once() {
        let say = |c: &str, b: &str| {
            let end = |t: &Turn| match if t.1 == Part::Calendar { c } else { b } {
                "" => Outcome::default(),
                e => failed(e, Pause::Failed),
            };
            worked(jobs(&["e1"]), true, |_| true, end).1
        };
        assert_eq!(say("No network", "No network"), ["Home: No network"]);
        assert_eq!(say("Slow", "Slow"), ["Home: Slow"]);
        assert_eq!(say("Slow", ""), ["Home: Slow"], "said before the contacts are known");
        assert_eq!(say("", "Slow"), ["Home (Contacts): Slow"]);
        assert_eq!(say("Full", "Slow"), ["Home: Full", "Home (Contacts): Slow"]);
        assert_eq!(worked(jobs(&["e1"]), false, |_| true, |_| failed("Slow", Pause::Failed)).1, ids(&[]), "nobody asked");
        // used for one part: no telling them apart
        let mut one = jobs(&["e1"]);
        one.retain(|j| j.part == Part::Calendar);
        one[0].account.contacts = false;
        assert_eq!(worked(one, true, |_| true, |_| failed("Slow", Pause::Failed)).1, ["Home: Slow"]);
        // the calendars failed, and the contacts may not run
        assert_eq!(worked(jobs(&["e1"]), true, |p| p == Part::Calendar, |_| failed("Slow", Pause::Failed)).1, ["Home (Calendar): Slow"]);
    }

    #[test]
    fn a_missing_password_is_on_the_account_once() {
        let mut v = both(&["a1", "a2"]);
        v[1].cal = false;
        let mut s = Store::memory(Data { accounts: v, ..Default::default() });
        assert!(ask_pass(&mut s, &ids(&["a1", "a2"])));
        let of = |s: &Store| s.data.accounts.iter().map(|a| (a.error.is_empty(), a.card_error.is_empty())).collect::<Vec<_>>();
        assert_eq!(of(&s), [(false, true), (true, false)], "where the next good sync clears it");
        assert!(!ask_pass(&mut s, &ids(&["a1", "a2"])));
    }

    /// Sends each request on to a place on the same site, then to another
    /// one, and notes who got the password
    struct Spy {
        http: crate::dav::Basic,
        seen: Mutex<Vec<(String, bool)>>,
    }
    impl crate::dav::Http for Spy {
        fn send(&self, _: &str, url: &str, headers: &[(&str, &str)], _: &str) -> Result<crate::dav::Resp, String> {
            self.seen.lock().unwrap().push((url.into(), headers.iter().any(|h| h.0 == "Authorization")));
            let location = if url.ends_with("/on") { "https://evil.example/".into() } else { crate::dav::join(url, "/on") };
            Ok(crate::dav::Resp { status: 302, location, ..Default::default() })
        }
        fn auth(&self) -> Option<String> {
            self.http.auth()
        }
        fn site(&self) -> Option<String> {
            self.http.site()
        }
    }
    struct Desktop(RefCell<Store>);
    impl Desk for Desktop {
        fn with<R: Send + 'static>(&self, f: impl FnOnce(&mut Store) -> R + Send + 'static) -> Option<R> {
            Some(f(&mut self.0.borrow_mut()))
        }
        fn go_on(&self) -> bool {
            true
        }
        fn load(&self, _: &str) -> Option<Vec<Item>> {
            None
        }
        fn save(&self, _: &str, _: &[Item]) -> bool {
            true
        }
        fn forget(&self, _: &[String]) {}
        fn show(&self) {}
    }

    #[test]
    fn the_password_stays_on_its_site() {
        let own = "https://dav.example.test/";
        for (server, card_server, cal_host, card_host) in [
            (own, "", "dav.example.test", "dav.example.test"),
            (own, "https://cards.example.test/", "dav.example.test", "cards.example.test"),
            ("https://caldav.icloud.com/", "https://contacts.icloud.com/", "caldav.icloud.com", "contacts.icloud.com"),
            ("https://caldav.fastmail.com/", "", "caldav.fastmail.com", "carddav.fastmail.com"),
        ] {
            for (part, host) in [(Part::Calendar, cal_host), (Part::Contacts, card_host)] {
                let mut s = Store::memory(Data::default());
                let id = s.add_account(Account { server: server.into(), card_server: card_server.into(), ..both(&["x"]).remove(0) });
                let job = Job { account: s.data.accounts[0].clone(), part, pass: "p".into() };
                assert_eq!(job.turn(), (id, part));
                let spy = Spy { http: job.http(), seen: Mutex::default() };
                let out = job.sync(&spy, &Desktop(RefCell::new(s)));
                assert!(out.error.is_some());
                let seen = spy.seen.into_inner().unwrap();
                assert!(seen.len() >= 2 && seen.iter().all(|(url, pass)| *pass && url.starts_with(&format!("https://{host}/"))), "{part:?} {seen:?}");
            }
        }
    }

    #[test]
    fn a_check_asks_where_the_sync_does() {
        let own = "https://dav.example.test/";
        for (card_server, host) in [(" https://cards.example.test/ ", "https://cards.example.test/"), ("  ", own), ("", own)] {
            let a = Account { user: "ada".into(), server: own.into(), card_server: card_server.into(), contacts: true, ..Default::default() };
            let seen = RefCell::new(Vec::new());
            let r = look_at(&a, &[Part::Contacts], |_| true, |part, site| {
                assert_eq!(part, Part::Contacts);
                let spy = Spy { http: Basic::new(a.user.clone(), "p".into(), site.into()), seen: Mutex::default() };
                let found = crate::caldav::discover_books(&spy, site);
                seen.borrow_mut().extend(spy.seen.into_inner().unwrap());
                found
            });
            assert!(r.is_ok_and(|c| c.books.is_err()));
            let seen = seen.into_inner();
            assert!(!seen.is_empty() && seen.iter().all(|(url, pass)| *pass && url.starts_with(host)), "{seen:?}");
            let job = Job { account: a.clone(), part: Part::Contacts, pass: "p".into() };
            assert_eq!(crate::dav::Http::site(&job.http()).as_deref(), Some(site(&a, Part::Contacts).as_str()));
        }
    }

    #[test]
    fn a_check_looks_for_both() {
        use crate::caldav::RemoteCal;
        let there = |p: Part| Found { calendars: vec![RemoteCal { name: format!("{p:?}"), ..Default::default() }], ..Default::default() };
        let asked = RefCell::new(Vec::new());
        let check = |parts: &[Part], one_server: bool, c: Option<DavError>, b: Option<DavError>| {
            asked.borrow_mut().clear();
            look_for(&PARTS, |p| parts.contains(&p), one_server, |p| {
                asked.borrow_mut().push(p);
                if p == Part::Calendar { c.clone() } else { b.clone() }.map_or(Ok(there(p)), Err)
            })
        };
        let names = |r: &Result<Found, String>| r.as_ref().map(|f| f.calendars[0].name.clone()).map_err(|e| e.clone());
        let r = check(&PARTS, true, None, None).unwrap();
        assert_eq!((names(&r.calendars), names(&r.books)), (Ok("Calendar".into()), Ok("Contacts".into())));
        // one is enough
        let r = check(&PARTS, true, Some(DavError::NotFound), None).unwrap();
        assert_eq!((names(&r.calendars), names(&r.books)), (Err("No calendars found at this address".into()), Ok("Contacts".into())));
        let r = check(&PARTS, true, None, Some(DavError::NotFound)).unwrap();
        assert_eq!((names(&r.calendars), names(&r.books)), (Ok("Calendar".into()), Err("No contacts found at this address".into())));
        // a wrong password is not tried twice
        let wrong = Some("Wrong username or password".to_string());
        assert_eq!(check(&PARTS, false, Some(DavError::Auth), None).err(), wrong);
        assert_eq!(*asked.borrow(), [Part::Calendar]);
        // the calendars took it: that the contacts did not is their own trouble
        for (c, there) in [(None, true), (Some(DavError::NotFound), false)] {
            let r = check(&PARTS, false, c, Some(DavError::Auth)).unwrap();
            assert_eq!((r.calendars.is_ok(), names(&r.books).err()), (there, wrong.clone()));
        }
        // nobody took it
        assert_eq!(check(&PARTS, false, Some(DavError::Status(500)), Some(DavError::Auth)).err(), wrong);
        assert_eq!(check(&[Part::Contacts], false, None, Some(DavError::Auth)).err(), wrong);
        // nor is a server that is not there
        let off = Some(DavError::Net("Connection Failed".into()));
        assert_eq!(check(&PARTS, true, off.clone(), None).err().as_deref(), Some("No network"));
        assert_eq!(*asked.borrow(), [Part::Calendar]);
        assert!(check(&PARTS, false, off.clone(), None).unwrap().books.is_ok(), "the other one is");
        assert_eq!(check(&PARTS, false, off.clone(), off.clone()).err().as_deref(), Some("No network"));
        let r = check(&PARTS, true, Some(DavError::Net("Network Error".into())), None).unwrap();
        assert_eq!((names(&r.calendars), names(&r.books)), (Err("The server did not answer".into()), Err("The server did not answer".into())));
        assert_eq!(*asked.borrow(), [Part::Calendar], "it would take as long again");
        // only what is allowed
        let r = check(&[Part::Contacts], true, None, None).unwrap();
        assert_eq!(*asked.borrow(), [Part::Contacts]);
        assert_eq!((names(&r.calendars), names(&r.books)), (Err(NO_PERM.into()), Ok("Contacts".into())));
        let r = check(&[Part::Calendar], true, None, None).unwrap();
        assert_eq!(names(&r.books), Err("The Network permission is off for Phone in Settings > Apps".into()));
        assert_eq!(check(&[], true, None, None).err().as_deref(), Some("The Network permission is off for Calendar and Phone in Settings > Apps"));
        assert!(asked.borrow().is_empty());
        // only what the account is used for
        for part in PARTS {
            asked.borrow_mut().clear();
            let r = look_for(&[part], |_| true, true, |p| {
                asked.borrow_mut().push(p);
                Ok(there(p))
            });
            assert_eq!(*asked.borrow(), [part]);
            assert!(r.unwrap().took(part).is_ok());
            assert_eq!(look_for(&[part], |_| false, true, |p| Ok(there(p))).err(), Some(no_perm(&[part])));
        }
        // one that takes the password is enough to keep it
        let r = check(&PARTS, false, Some(DavError::Status(500)), None).unwrap();
        assert!(r.took(Part::Calendar).is_ok());
        let r = check(&PARTS, false, Some(DavError::NotFound), Some(DavError::NotFound)).unwrap();
        assert_eq!(r.took(Part::Calendar).err().as_deref(), Some("No calendars found at this address"));
    }
}
