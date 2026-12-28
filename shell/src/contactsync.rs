//! Two-way sync of an account's address books: the changes that wait on the
//! phone go up first, by age, then each book comes down.
//!
//! The rules are those of `calsync`: a change made on the phone is dropped
//! only when the server has it, or has something newer that was read;
//! nothing on the server is overwritten or deleted unless what the phone
//! shows of it is what the change was made on; a contact leaves the phone
//! only when the server says so. The card is read again just before each
//! change and only patched, so what the phone does not show stays as it is.
//!
//! Sending and downloading never overlap, `Store::set_book_state` counts on
//! that. So there must never be two of these running for one account at the
//! same time: the caller sees to it.
//!
//! A limit: a server that keeps a new contact under another address and
//! another UID, and gives no etag, leaves it once there and once on the phone.
//!
//! Runs in the background. The store lives on the interface thread, so
//! every look at it goes through `Desk::with`, never held during network
//! or disk work: a step gives the text of the files with it (`drafts`), and
//! it is written here before anything else is done. No interface code here.

use crate::caldav::{self, Known, RemoteCal, SyncIn, SyncOut};
use crate::calsync::{self, error_text, Allowed, Desk, End, Outcome, Pause, Upload, MISSING};
use crate::cards::alike;
use crate::dav::{join, DavError, Http};
use crate::drafts::{Changed, Draft};
use crate::i18n::{tr, trf};
use crate::store::{Account, CardChange, Store};
use crate::vcard::{self, Shown};
use chrono::NaiveDate;
use std::collections::{BTreeMap, BTreeSet, HashSet};

const VCARD: &str = "text/vcard; charset=utf-8";

/// A card as the server has it: (etag, text)
type Copy = (String, String);

/// A change about to be sent
struct Job {
    /// with this version in its `sent` already
    c: CardChange,
    /// the address book's URL
    book: String,
    /// it went out before, and nobody knows what became of it
    earlier: bool,
}

enum Start {
    /// a new contact that may be on the server already: search the book
    Look(String),
    /// it is not sent: only its own address is looked at
    Find(Box<Job>),
    Send(Box<Job>),
}

/// How one try went
enum Step {
    /// Settled, or nothing more to do about it now
    End,
    /// The card changed between two requests: once more from the start
    Again,
    /// The new contact is there: what is left of the change is an edit
    Edit,
    /// It is the card the phone has, read in another way: once more with the
    /// change made on what was read. That is no clash, one can still come
    Reread,
    /// It did not work this time, the change waits
    Keep(DavError),
}

/// Why a change is given up
#[derive(Clone, PartialEq)]
enum Why {
    /// somebody else changed the contact
    Changed,
    Refused,
}

struct Run<'a, D: Desk> {
    http: Allowed<'a, D>,
    desk: &'a D,
    account: &'a str,
    /// `Account::card_turn` when it began
    turn: u32,
    /// when it began (Unix seconds)
    at: i64,
    toasts: &'a mut Vec<String>,
    /// books with changes sent: to read in any case
    touched: BTreeSet<String>,
    /// books read before a new contact is sent again, and whether to the end
    looked: BTreeMap<String, bool>,
    /// a book with changes is missing: not a good sync, but not an error
    partial: bool,
    /// something was left out: again before long
    short: bool,
    /// the first thing that went wrong without stopping the account
    first: Option<String>,
    /// see `calsync::stops`
    broken: bool,
    /// a change was for a book that is not there: list them again
    lost: bool,
    /// something to draw again
    news: bool,
    /// the server did not take the password
    refused: bool,
}

/// The contacts of one account, once. `at`: when it began (Unix seconds).
/// Writes `Account::card_error` and `card_sync`. A panic is an error of this
/// account, and the others go on
pub fn run_guarded<D: Desk>(http: &dyn Http, desk: &D, account: &str, at: i64) -> Outcome {
    let id = account.to_string();
    let turn = desk.with(move |s| s.data.accounts.iter().find(|a| a.id == id && a.contacts).map(|a| a.card_turn)).flatten();
    let Some(turn) = turn else { return Outcome::default() };
    // only the messages are shared with the part that stopped, each of a step
    // that is done: the store changes in whole steps, on another thread
    let mut toasts = Vec::new();
    let run = std::panic::AssertUnwindSafe(|| run_account(http, desk, account, turn, at, &mut toasts));
    let out = std::panic::catch_unwind(run).unwrap_or_else(|_| {
        let (id, text) = (account.to_string(), tr("Something in this account could not be read"));
        let e = text.clone();
        let draft = desk.with(move |s| {
            same_turn(s, &id, turn)?.card_error = e;
            Some(s.draft(Changed::Data))
        });
        let Some(draft) = draft.flatten() else { return Outcome::default() };
        // nothing to do about it here: the next save has it too
        let _ = draft.write();
        desk.show();
        Outcome { error: Some(text), next: Pause::Failed, ..Default::default() }
    });
    Outcome { toasts, ..out }
}

/// The account, when Contacts has been on since the sync began. Off, or off
/// and on again: what that sync found is not for the account as it is now
fn same_turn<'a>(s: &'a mut Store, id: &str, turn: u32) -> Option<&'a mut Account> {
    s.data.accounts.iter_mut().find(|a| a.id == id && a.contacts && a.card_turn == turn)
}

/// `toasts` gets what the person has to know, `Outcome::toasts` stays empty
fn run_account<D: Desk>(http: &dyn Http, desk: &D, account: &str, turn: u32, at: i64, toasts: &mut Vec<String>) -> Outcome {
    let mut r = Run { http: Allowed(http, desk), desk, account, turn, at, toasts, touched: BTreeSet::new(), looked: BTreeMap::new(), partial: false, short: false, first: None, broken: false, lost: false, news: false, refused: false };
    let error = match r.all() {
        Ok(()) => r.first,
        Err(End::Stop(e)) => Some(e),
        Err(End::Quiet) => {
            if r.news {
                desk.show();
            }
            return Outcome::default();
        }
    };
    let (e, partial, id) = (error.clone(), r.partial, account.to_string());
    let done = desk.with(move |s| {
        let a = same_turn(s, &id, turn)?;
        match e {
            Some(e) => a.card_error = e,
            None if partial => {}
            None => {
                a.card_error.clear();
                a.card_sync = at;
            }
        }
        // one that was sent already, or whose book is missing. A newer
        // change has its own turn
        let d = &s.data;
        let waits = d.card_changes.iter().any(|c| d.books.iter().any(|b| b.id == c.book && b.account == id && (b.missing_since != 0 || c.told || !c.sent.is_empty())));
        Some((waits, s.draft(Changed::Data)))
    });
    // removed or switched off meanwhile: no error, and nothing to wait for
    let Some((waits, draft)) = done.flatten() else { return Outcome::default() };
    let _ = draft.write();
    if r.news {
        desk.show();
    }
    let next = match &error {
        Some(_) if r.refused => Pause::Password,
        Some(_) => Pause::Failed,
        None if waits || partial || r.short => Pause::Short,
        None => Pause::None,
    };
    Outcome { error, next, ..Default::default() }
}

/// Only what the phone keeps of a card, when that reads the same: the store
/// is on the interface thread, and photos are not to be gone through there
fn slim(raw: &str) -> String {
    let Some((uid, shown)) = vcard::read(raw) else { return String::new() };
    let small = vcard::write_card(&uid, &shown);
    if vcard::read(&small) == Some((uid, shown)) { small } else { raw.into() }
}

/// Errors that say the card can never be changed from here
fn hopeless(e: &DavError) -> bool {
    matches!(e, DavError::TooBig) || matches!(e, DavError::Net(w) if w == caldav::NOT_UTF8)
}

// ---- what an answer means for the store (`Run::settle` saves it) ----

fn change(s: &Store, seq: i64) -> Option<&CardChange> {
    s.data.card_changes.iter().find(|c| c.seq == seq)
}

fn book_name(s: &Store, id: &str) -> String {
    s.data.books.iter().find(|b| b.id == id).map(|b| b.name.clone()).unwrap_or_default()
}

fn take_copy(s: &mut Store, c: &CardChange, (etag, raw): Copy) {
    s.take_cards(&c.book, &SyncOut { fetched: vec![(c.href.clone(), etag, raw)], ..Default::default() });
}

/// `copy`: what was read there, for the phone to show from now on. Gives
/// what to say; nothing when the person changed the contact meanwhile, that
/// goes up by itself
fn give_up(s: &mut Store, seq: i64, why: Why, copy: Option<Copy>) -> Option<String> {
    // the account can be gone by now
    let c = change(s, seq)?.clone();
    if let Some(copy) = copy {
        take_copy(s, &c, copy);
    }
    if !s.card_refused(seq) {
        return None;
    }
    Some(match why {
        Why::Changed => trf("“%1” was changed on the server. The server copy is kept.", &[&c.title]),
        Why::Refused if c.is_new => trf("“%1” could not be saved to %2. It is kept on this phone.", &[&c.title, &book_name(s, &c.book)]),
        Why::Refused => trf("“%1” could not be changed on the server.", &[&c.title]),
    })
}

/// Nothing is at its address
fn gone(s: &mut Store, seq: i64) -> Option<String> {
    let c = change(s, seq)?.clone();
    (s.card_gone(seq) && !c.is_delete()).then(|| trf("“%1” was deleted on the server.", &[&c.title]))
}

/// The server does not take it, and does not say no either: it waits. Said
/// once
fn stuck(s: &mut Store, seq: i64) -> Option<String> {
    let c = s.data.card_changes.iter_mut().find(|c| c.seq == seq && !c.told)?;
    c.told = true;
    Some(if c.is_delete() { trf("The server does not delete “%1” yet. It is tried again.", &[&c.title]) } else { trf("The server does not take “%1” yet. It is kept on this phone and tried again.", &[&c.title]) })
}

/// What waits for books the server no longer lists. At first it is held
/// (`AddressBook::missing_since`): one list can be wrong. When a later one
/// says the same, what the person typed stays, as the phone's own
fn keep_waiting(s: &mut Store, account: &str, list: &[RemoteCal], at: i64) -> Vec<String> {
    let waiting: HashSet<String> = s.data.card_changes.iter().map(|c| c.book.clone()).collect();
    let mut over = Vec::new();
    for b in s.data.books.iter_mut().filter(|b| b.account == account && waiting.contains(&b.id) && !list.iter().any(|r| r.href == b.href)) {
        if b.missing_since != 0 && at - b.missing_since >= MISSING {
            over.push((b.id.clone(), b.name.clone()));
        } else if b.missing_since == 0 || at < b.missing_since {
            // never 0: that is "there"
            b.missing_since = at.max(1);
        }
    }
    let mut out = Vec::new();
    for (id, name) in over {
        out.extend(s.give_up_book(&id).iter().map(|c| {
            if c.is_delete() {
                trf("“%1” could not be removed from %2: that address book is no longer on the server.", &[&c.title, &name])
            } else if c.is_new {
                trf("“%1” could not be saved to %2. It is kept on this phone.", &[&c.title, &name])
            } else {
                trf("The address book of “%1” is no longer on the server. The contact is kept on this phone.", &[&c.title])
            }
        }));
    }
    out
}

/// What a download can change in data.json, but for the last id given: that
/// is in cards.json too
fn in_data(s: &Store) -> (usize, Vec<CardChange>) {
    (s.data.contacts.len(), s.data.card_changes.clone())
}

impl<D: Desk> Run<'_, D> {
    fn check(&self) -> Result<(), End> {
        if self.desk.go_on() { Ok(()) } else { Err(End::Quiet) }
    }

    fn with<R: Send + 'static>(&self, f: impl FnOnce(&mut Store) -> R + Send + 'static) -> Result<R, End> {
        let (id, turn) = (self.account.to_string(), self.turn);
        self.desk.with(move |s| same_turn(s, &id, turn).is_some().then(|| f(s))).flatten().ok_or(End::Quiet)
    }

    /// A step, and the files as it leaves them, written before this gives
    /// back. An error when they could not be: nothing more is sent then.
    /// What must be done in any case with what the step gives goes in `after`
    fn save<R: Send + 'static>(&mut self, f: impl FnOnce(&mut Store) -> (R, Changed) + Send + 'static, after: impl FnOnce(&mut Self, R)) -> Result<(), End> {
        let (r, draft) = self.with(move |s| {
            let (r, what) = f(s);
            (r, s.draft(what))
        })?;
        after(self, r);
        if draft.write() { Ok(()) } else { Err(full()) }
    }

    /// A step that changes contacts: saved, and what it says is told
    fn settle(&mut self, f: impl FnOnce(&mut Store) -> Vec<String> + Send + 'static) -> Result<Step, End> {
        self.save(
            |s| (f(s), Changed::Both),
            |r, told| {
                r.toasts.extend(told);
                r.news = true;
            },
        )?;
        Ok(Step::End)
    }

    /// Something failed: a reason to stop, or this one's own trouble, to
    /// remember for the account
    fn trouble(&mut self, e: DavError) -> Result<(), End> {
        if !self.desk.allowed() {
            return Err(End::Quiet);
        }
        self.refused |= e == DavError::Auth;
        // here it is a book or a card, not the address of the account
        let text = if e == DavError::NotFound { tr("The server did not answer") } else { error_text(&e) };
        if calsync::stops(&e, &mut self.broken) {
            return Err(End::Stop(text));
        }
        self.first.get_or_insert(text);
        Ok(())
    }

    fn all(&mut self) -> Result<(), End> {
        // first where to: Nextcloud takes changes for a book in its trash
        // too, and they would be gone with it
        self.check()?;
        if self.list_books()? {
            self.send_queue()?;
        }
        if self.lost {
            self.check()?;
            self.list_books()?;
        }
        let id = self.account.to_string();
        let books: Vec<(String, bool)> = self.with(move |s| s.data.books.iter().filter(|b| b.account == id && b.missing_since == 0).map(|b| (b.id.clone(), b.shown)).collect())?;
        for (book, shown) in books {
            if shown || self.touched.contains(&book) {
                self.check()?;
                self.download(&book)?;
                // the next one can take a while
                if std::mem::take(&mut self.news) {
                    self.desk.show();
                }
            }
        }
        Ok(())
    }

    /// The account's address books as the server has them now. False when it
    /// does not say: the known ones will do to read, but not to send
    fn list_books(&mut self) -> Result<bool, End> {
        let id = self.account.to_string();
        let found = self.with(move |s| {
            let a = s.data.accounts.iter().find(|a| a.id == id && a.contacts)?.clone();
            Some((a, s.data.books.iter().any(|b| b.account == id)))
        })?;
        let Some((a, any)) = found else { return Err(End::Quiet) };
        let list = if a.card_home.is_empty() {
            caldav::discover_books(&self.http, &crate::accounts::card_url(&a)).map(|f| (f.calendars, Some(f.home)))
        } else {
            caldav::list_books(&self.http, &a.card_home).map(|l| (l, None))
        };
        let (list, home) = match list {
            Ok(x) => x,
            // without any book this is what the person has to know
            Err(e) if !any && self.desk.allowed() => {
                self.refused |= e == DavError::Auth;
                self.first.get_or_insert(if e == DavError::NotFound { tr("No contacts found at this address") } else { error_text(&e) });
                return Ok(false);
            }
            Err(e) => return self.trouble(e).map(|_| false),
        };
        // a bad answer, or the last book was deleted: no telling which
        if list.is_empty() {
            if any {
                self.first.get_or_insert(tr("The server lists no address books for this account"));
            }
            return Ok(false);
        }
        let (id, at) = (self.account.to_string(), self.at);
        let step = move |s: &mut Store| {
            let was = (s.data.books.clone(), s.data.card_changes.len());
            let found = home.is_some();
            if let (Some(home), Some(a)) = (home, s.data.accounts.iter_mut().find(|a| a.id == id)) {
                a.card_home = home;
            }
            let told = keep_waiting(s, &id, &list, at);
            s.set_books(&id, &list);
            let new = was != (s.data.books.clone(), s.data.card_changes.len());
            let held = s.data.books.iter().any(|b| b.account == id && b.missing_since != 0);
            ((told, held, new), if new || found { Changed::Both } else { Changed::Nothing })
        };
        self.save(step, |r, (told, held, new)| {
            r.toasts.extend(told);
            r.partial |= held;
            r.news |= new;
        })?;
        Ok(true)
    }

    // -- up --

    fn send_queue(&mut self) -> Result<(), End> {
        let mut had: HashSet<i64> = HashSet::new();
        loop {
            let (id, not) = (self.account.to_string(), had.clone());
            let next = self.with(move |s| {
                let books: HashSet<&str> = s.data.books.iter().filter(|b| b.account == id && b.missing_since == 0).map(|b| b.id.as_str()).collect();
                let free = s.data.card_changes.iter().filter(|c| !not.contains(&c.seq) && books.contains(c.book.as_str()));
                free.min_by_key(|c| c.seq).map(|c| (c.seq, c.book.clone()))
            })?;
            let Some((seq, book)) = next else { return Ok(()) };
            had.insert(seq);
            self.touched.insert(book);
            self.send(seq)?;
        }
    }

    /// One change, with at most one more try when the card changes under it
    fn send(&mut self, seq: i64) -> Result<(), End> {
        let (mut second, mut reread) = (false, false);
        loop {
            self.check()?;
            let job = match self.start(seq)? {
                // settled or removed since
                None => return Ok(()),
                Some(Start::Look(book)) => {
                    let whole = self.download(&book)?;
                    self.looked.insert(book, whole);
                    continue;
                }
                Some(Start::Find(job)) => {
                    match self.find_new(&job, None)? {
                        Step::Edit => continue,
                        Step::Keep(e) => return self.trouble(e),
                        _ => return Ok(()),
                    }
                }
                Some(Start::Send(job)) => *job,
            };
            let step = if job.c.is_new { self.send_new(&job)? } else { self.send_known(&job, second, reread)? };
            match step {
                Step::End => return Ok(()),
                Step::Keep(e) => return self.trouble(e),
                Step::Edit => {}
                Step::Reread => reread = true,
                Step::Again if second => return self.settle(move |s| stuck(s, seq).into_iter().collect()).map(|_| ()),
                Step::Again => second = true,
            }
        }
    }

    /// The change as it is now, noted as sent before it is: the answer can
    /// be lost.
    ///
    /// A new contact that went out before can be on the server under an
    /// address of the server's own, where a second one would be put next to
    /// it: a download finds it. It is not sent again before one that got to
    /// the end did not, and never when the server said that it has it: each
    /// try could leave one more there
    fn start(&mut self, seq: i64) -> Result<Option<Start>, End> {
        let looked = self.looked.clone();
        let step = move |s: &mut Store| {
            let c = change(s, seq)?;
            let book = s.data.books.iter().find(|b| b.id == c.book)?.href.clone();
            let earlier = !c.sent.is_empty();
            let whole = looked.get(&c.book).copied();
            let doubt = c.is_new && earlier && whole != Some(true);
            if doubt && whole.is_none() {
                return Some(Start::Look(c.book.clone()));
            }
            // a whole search can miss one too: some lists leave it out
            if doubt || (c.is_new && c.answered) {
                return Some(Start::Find(Box::new(Job { c: c.clone(), book, earlier })));
            }
            s.card_sent(seq);
            Some(Start::Send(Box::new(Job { c: change(s, seq)?.clone(), book, earlier })))
        };
        let mut start = None;
        self.save(
            move |s| {
                let r = step(s);
                let what = if matches!(r, Some(Start::Send(_))) { Changed::Data } else { Changed::Nothing };
                (r, what)
            },
            |_, r| start = r,
        )?;
        Ok(start)
    }

    fn give_up(&mut self, job: &Job, why: Why, copy: Option<Copy>) -> Result<Step, End> {
        let seq = job.c.seq;
        let copy = copy.map(|(etag, raw)| (etag, slim(&raw)));
        self.settle(move |s| give_up(s, seq, why, copy).into_iter().collect())
    }

    /// A new contact the server does not want is the phone's own again: only
    /// when it is sure that the server does not have it, or it is there twice.
    /// `there`: something is at its address, but it cannot be read
    fn refuse_new(&mut self, job: &Job, there: bool) -> Result<Step, End> {
        if (job.earlier && self.looked.get(&job.c.book) != Some(&true)) || (there && job.c.answered) {
            let seq = job.c.seq;
            return self.settle(move |s| stuck(s, seq).into_iter().collect());
        }
        self.give_up(job, Why::Refused, None)
    }

    /// The server has `got` now
    fn done(&mut self, job: &Job, etag: String, got: Shown) -> Result<Step, End> {
        let seq = job.c.seq;
        self.settle(move |s| {
            s.card_done(seq, &etag, &got);
            Vec::new()
        })
    }

    /// A PUT of `got` went through. Without an etag in the answer the server
    /// may have changed the card as well: read it again
    fn put_done(&mut self, job: &Job, etag: String, got: Shown) -> Result<Step, End> {
        if !etag.is_empty() {
            return self.done(job, etag, got);
        }
        let c = job.c.clone();
        let seq = c.seq;
        // before the look: the phone can stop there
        self.save(move |s| (s.card_answered(seq), Changed::Data), |_, ()| {})?;
        let (now, raw) = match caldav::read_card(&self.http, &job.book, &c.href) {
            Ok(Some(copy)) => copy,
            // nobody has seen it there: it waits. A new contact would leave
            // the phone with the next download; an edit was sent and not
            // read, and a later one made on it would look like a clash
            _ => return Ok(Step::End),
        };
        let Some((_, shown)) = vcard::read(&raw) else { return self.done(job, etag, got) };
        let copy = (now.clone(), slim(&raw));
        self.settle(move |s| {
            // nothing new from the person: it is over, whatever the server
            // made of it. The number as it was before the change would
            // otherwise look like one that did not arrive, at every sync.
            // A later edit goes on from the numbers as they are there
            let over = change(s, c.seq).is_some_and(|x| (&x.op, &x.after) == (&c.op, &c.after));
            let got = if over {
                c.after.shown()
            } else if alike(&shown, &got) {
                shown.clone()
            } else {
                got
            };
            s.card_done(c.seq, &now, &got);
            if shown != got {
                take_copy(s, &c, copy);
            }
            Vec::new()
        })
    }

    fn send_new(&mut self, job: &Job) -> Result<Step, End> {
        let c = &job.c;
        let want = c.after.shown();
        let raw = vcard::write_card(&c.uid, &want);
        // what does not read back is not sent, as in `vcard::patch`
        if vcard::read(&raw).map(|x| x.1).as_ref() != Some(&want) {
            return self.refuse_new(job, false);
        }
        let up = calsync::put(&self.http, &join(&job.book, &c.href), VCARD, &raw, None);
        match &up {
            Upload::Done { etag } => return self.put_done(job, etag.clone(), want),
            Upload::Auth => return Ok(Step::Keep(DavError::Auth)),
            Upload::Full => return Ok(Step::Keep(DavError::Full)),
            Upload::Retry(e) => return Ok(Step::Keep(e.clone())),
            // "no such address book" can be a 404 or a 409
            Upload::Refused(s) if *s != 409 && !job.earlier => return self.refuse_new(job, false),
            Upload::Refused(_) | Upload::Gone | Upload::Conflict => {}
        }
        self.find_new(job, Some(up))
    }

    /// Is the new contact at our address? `up`: what the server said to it.
    /// None: it was not sent this time
    fn find_new(&mut self, job: &Job, up: Option<Upload>) -> Result<Step, End> {
        let c = &job.c;
        let (etag, raw) = match caldav::read_card(&self.http, &job.book, &c.href) {
            Ok(Some(copy)) => copy,
            Ok(None) if up == Some(Upload::Conflict) => return Ok(Step::Again),
            Ok(None) => return self.refuse_new(job, false),
            Err(DavError::NotFound) => {
                self.lost = true;
                return Ok(Step::End);
            }
            Err(e) if hopeless(&e) => return self.refuse_new(job, true),
            Err(e) => return Ok(Step::Keep(e)),
        };
        match vcard::read(&raw) {
            // when it is there as wanted, nothing is left to send
            Some((_, now)) if c.edit_for(&now).is_some() => self.done(job, etag, now).map(|_| Step::Edit),
            Some(_) => self.give_up(job, Why::Changed, Some((etag, raw))),
            None => self.refuse_new(job, true),
        }
    }

    /// Is it the card the phone has, only read in another way? Then the
    /// change is one of `now` from here on
    fn same_card(&mut self, seq: i64, etag: &str, now: &Shown) -> Result<bool, End> {
        let (etag, now) = (etag.to_string(), now.clone());
        let mut same = false;
        self.save(
            move |s| {
                let same = s.card_reads(seq, &etag, &now);
                (same, if same { Changed::Data } else { Changed::Nothing })
            },
            |_, r| same = r,
        )?;
        Ok(same)
    }

    /// An edit or a delete. `second`: the last try. `reread`: `Step::Reread`
    /// was given before, and is not given again
    fn send_known(&mut self, job: &Job, second: bool, reread: bool) -> Result<Step, End> {
        let c = &job.c;
        let seq = c.seq;
        let (etag, raw) = match caldav::read_card(&self.http, &job.book, &c.href) {
            Ok(Some(copy)) => copy,
            Ok(None) => return self.settle(move |s| gone(s, seq).into_iter().collect()),
            // the book itself is gone: the change waits, and the list of
            // books, next, says what is still there
            Err(DavError::NotFound) => {
                self.lost = true;
                return Ok(Step::End);
            }
            Err(e) if hopeless(&e) => return self.give_up(job, Why::Refused, None),
            Err(e) => return Ok(Step::Keep(e)),
        };
        let Some((_, now)) = vcard::read(&raw) else { return self.give_up(job, Why::Refused, None) };
        let Some(edit) = c.edit_for(&now) else {
            if !reread && self.same_card(seq, &etag, &now)? {
                return Ok(Step::Reread);
            }
            return self.give_up(job, Why::Changed, Some((etag, raw)));
        };
        let want = edit.shown();
        if !c.is_delete() && now == want {
            return self.done(job, etag, now);
        }
        let url = join(&job.book, &c.href);
        let up = if c.is_delete() {
            calsync::delete(&self.http, &url, &etag)
        } else {
            // letters that were lost on the way here would be lost there too
            let text = if raw.contains('\u{fffd}') { None } else { vcard::patch(&raw, &now, &edit) };
            let Some(text) = text else { return self.give_up(job, Why::Refused, Some((etag, raw))) };
            calsync::put(&self.http, &url, VCARD, &text, Some(&etag))
        };
        match up {
            Upload::Done { .. } if c.is_delete() => self.done(job, String::new(), Shown::default()),
            Upload::Done { etag } => self.put_done(job, etag, want),
            // Nextcloud says "not found" too when the person may not delete
            // it: twice, and it is there
            Upload::Gone if second => self.give_up(job, Why::Refused, Some((etag, raw))),
            Upload::Conflict | Upload::Gone => Ok(Step::Again),
            Upload::Refused(_) => self.give_up(job, Why::Refused, Some((etag, raw))),
            Upload::Auth => Ok(Step::Keep(DavError::Auth)),
            Upload::Full => Ok(Step::Keep(DavError::Full)),
            Upload::Retry(e) => Ok(Step::Keep(e)),
        }
    }

    // -- down --

    /// What changed in one book. Each group of cards is saved as it comes,
    /// so one that is cut short goes on from there. data.json is written with
    /// it only when something in there changed. True: the phone has seen all
    /// that the server has
    fn download(&mut self, id: &str) -> Result<bool, End> {
        let book = id.to_string();
        let found = self.with(move |s| {
            let b = s.data.books.iter().find(|b| b.id == book)?.clone();
            let mut known: Vec<Known> = s.cards.contacts.iter().filter(|c| c.book == book).map(|c| Known { href: c.href.clone(), etag: c.etag.clone(), has_raw: true }).collect();
            // one whose answer was lost comes back under our own href,
            // however the server writes it
            let have: HashSet<&str> = known.iter().map(|k| k.href.as_str()).collect();
            let more: Vec<Known> = s.data.card_changes.iter().filter(|c| c.book == book && !have.contains(c.href.as_str())).map(|c| Known { href: c.href.clone(), ..Default::default() }).collect();
            known.extend(more);
            Some((b, known, s.data.last_contact))
        })?;
        let Some((b, known, last)) = found else { return Ok(false) };

        let (desk, account, turn) = (self.desk, self.account, self.turn);
        let mut news = false;
        // why no more groups are taken
        let mut end = None;
        let mut group = |g: &SyncOut| {
            if !(g.fetched.is_empty() && g.index.is_empty() && g.removed.is_empty()) {
                news = true;
                let fetched = g.fetched.iter().map(|(h, e, raw)| (h.clone(), e.clone(), slim(raw))).collect();
                let (of, id, g) = (account.to_string(), id.to_string(), SyncOut { fetched, index: g.index.clone(), removed: g.removed.clone(), ..Default::default() });
                let saved = desk.with(move |s| {
                    same_turn(s, &of, turn)?;
                    let was = in_data(s);
                    s.take_cards(&id, &g);
                    Some(s.draft(if in_data(s) == was { Changed::Cards } else { Changed::Both }))
                });
                end = match saved.flatten().map(Draft::write) {
                    Some(true) => None,
                    Some(false) => Some(full()),
                    None => Some(End::Quiet),
                };
            }
            end.is_none() && desk.allowed()
        };
        let day = NaiveDate::default();
        let ask = SyncIn { cal: &b.href, ctag: &b.ctag, sync_token: &b.sync_token, known: &known, from: day, to: day, daily: false };
        let mut out = caldav::sync_book(&self.http, &ask, &mut group);
        if out.as_ref().is_err_and(|e| *e == DavError::TooBig) && !b.sync_token.is_empty() {
            // too many changes for one answer: the whole list instead
            out = caldav::sync_book(&self.http, &SyncIn { ctag: "", sync_token: "", ..ask }, &mut group);
        }
        self.news |= news;
        if let Some(end) = end {
            return Err(end);
        }
        let out = match out {
            Ok(o) => o,
            Err(e) => return self.trouble(e).map(|_| false),
        };
        let whole = out.whole();
        self.short |= !whole;
        self.news |= !out.removed.is_empty();
        let step = move |s: &mut Store| {
            let same = (&b.ctag, &b.sync_token) == (&out.ctag, &out.sync_token) && out.removed.is_empty();
            let flags = s.cards.contacts.iter().any(|c| c.book == b.id && c.unseen) || s.data.card_changes.iter().any(|c| c.book == b.id && c.unseen);
            let was = in_data(s);
            if !same || flags {
                s.take_cards(&b.id, &out);
                s.set_book_state(&b.id, (&b.ctag, &b.sync_token), &out);
            }
            let data = in_data(s) != was || s.data.last_contact != last;
            let what = match (!same || flags, data) {
                (true, true) => Changed::Both,
                (true, false) => Changed::Cards,
                (false, true) => Changed::Data,
                (false, false) => Changed::Nothing,
            };
            ((), what)
        };
        self.save(step, |_, ()| {})?;
        if self.desk.allowed() { Ok(whole) } else { Err(End::Quiet) }
    }
}

fn full() -> End {
    End::Stop(tr("The contacts could not be saved on the phone"))
}

#[cfg(test)]
mod tests;
