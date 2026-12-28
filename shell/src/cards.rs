//! Contacts by id: the phone's own and those of the accounts, the address
//! books they are in, and the changes that wait to be sent.
//!
//! Two files. data.json has the phone's own contacts, the address books and
//! the queue; cards.json has the contacts the servers have, as the servers
//! have them, and up to where they are true. A waiting change is laid over
//! its contact in memory only. What touches both files writes cards.json
//! first (`save_all`, `drafts`): when the phone stops in between,
//! `settle_cards` finds the contact in both, never in none.

use crate::caldav::{bare_etag, RemoteCal, SyncOut};
use crate::drafts::Changed;
use crate::store::{number_key, same_number, AddressBook, BookContact, CardChange, Contact, Person, PhoneNumber, Sent, Store};
use crate::vcard::{self, Edit, Shown, Wanted};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

/// cards.json
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct OnDisk<'a> {
    /// As in data.json, for when that one is lost
    last_contact: i64,
    books: Vec<BookState>,
    contacts: Vec<Cow<'a, BookContact>>,
}

/// Up to where the contacts of a book are true
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct BookState {
    id: String,
    ctag: String,
    sync_token: String,
}

impl BookContact {
    fn shown(&self) -> Shown {
        Shown { name: self.name.clone(), numbers: self.numbers.clone() }
    }

    fn show(&mut self, s: Shown) {
        (self.name, self.numbers) = (s.name, s.numbers);
    }

    /// Shows what the person wants, and keeps the server's version aside
    fn lay_over(&mut self, c: &CardChange) {
        if self.server.is_none() {
            self.server = Some(self.shown());
        }
        self.deleted = c.is_delete();
        if !self.deleted {
            self.show(c.after.shown());
        }
    }

    /// Nothing waits any more: the server's version is the one to show
    fn lift(&mut self) {
        if let Some(s) = self.server.take() {
            self.show(s);
        }
        self.deleted = false;
    }
}

impl CardChange {
    pub fn is_delete(&self) -> bool {
        self.op == "delete"
    }

    /// What would go out now
    fn version(&self) -> Sent {
        if self.is_delete() { Sent::Delete } else { Sent::Put(self.after.shown()) }
    }

    /// `after` as a change to `server`, the version the server has now: for
    /// `vcard::patch`. None: neither what the change was made on nor
    /// anything sent from here, so somebody else changed it. For a delete
    /// only whether it is None counts.
    ///
    /// Some servers write the numbers they get in their own way: that is
    /// still what was sent, and a number the person did not change since
    /// stays as it is there. Not so for what the change was made on, that
    /// was read from the server: written in another way, somebody did it.
    ///
    /// Once the server said that it has what was sent (`answered`), only
    /// that counts, and a number may have got its country there too
    pub fn edit_for(&self, server: &Shown) -> Option<Edit> {
        if *server == self.before && !self.answered {
            return Some(self.after.clone());
        }
        let find = |same: &dyn Fn(&Shown) -> bool| self.sent.iter().enumerate().rev().find_map(|(k, s)| match s {
            Sent::Put(p) if same(p) => Some((k, p)),
            _ => None,
        });
        let (k, sent) = find(&|p| p == server).or_else(|| find(&|p| alike(p, server))).or_else(|| find(&|p| self.answered && agree(p, server, same_number)))?;
        let mut e = self.edit_on(server, self.places.get(k));
        for n in &mut e.numbers {
            if let Some(i) = n.from.filter(|&i| sent.numbers.get(i).is_some_and(|s| s.number == n.number)) {
                n.number = server.numbers[i].number.clone();
            }
        }
        Some(e)
    }

    /// `after` with the places of its numbers in `on`
    fn edit_on(&self, on: &Shown, places: Option<&Vec<Option<usize>>>) -> Edit {
        let same = |n: &Wanted| on.numbers.iter().position(|o| same_number(&o.number, &n.number));
        let from = |i: usize, n: &Wanted| match places {
            Some(p) => p.get(i).copied().flatten(),
            None => same(n),
        };
        let numbers = self.after.numbers.iter().enumerate().map(|(i, n)| Wanted { from: from(i, n), ..n.clone() }).collect();
        Edit { name: self.after.name.clone(), numbers }
    }

    /// A later edit, made on what `after` shows, joins this one
    fn join(&mut self, want: Edit) {
        let through = |old: &dyn Fn(usize) -> Option<usize>| -> Vec<Option<usize>> { want.numbers.iter().map(|n| n.from.and_then(old)).collect() };
        for p in &mut self.places {
            *p = through(&|i| p.get(i).copied().flatten());
        }
        let from = through(&|i| self.after.numbers.get(i)?.from);
        self.title = want.name.clone();
        self.after = Edit { name: want.name, numbers: want.numbers.into_iter().zip(from).map(|(n, from)| Wanted { from, ..n }).collect() };
    }

    /// The server has `now`, one of what was sent or read there
    fn rebase(&mut self, now: &Shown) {
        self.after = self.edit_for(now).unwrap_or_else(|| self.edit_on(now, None));
        self.before = now.clone();
        self.sent.clear();
        self.places.clear();
        self.told = false;
        self.answered = false;
    }

    fn turn_to_delete(&mut self) {
        self.op = "delete".into();
        self.unseen |= self.is_new;
        self.is_new = false;
        self.after = Edit::default();
        self.places.iter_mut().for_each(Vec::clear);
    }
}

/// What the person typed, as `vcard::patch` takes it: no spaces around, no
/// empty number, none twice. `had`: how many numbers the contact has now.
/// None without a name or a number
fn clean(want: Edit, had: usize) -> Option<Edit> {
    let mut numbers: Vec<Wanted> = Vec::new();
    for w in want.numbers {
        let n = PhoneNumber::new(w.number.trim(), &w.label);
        if n.number.is_empty() || numbers.iter().any(|x| same_number(&x.number, &n.number)) {
            continue;
        }
        let from = w.from.filter(|f| *f < had && !numbers.iter().any(|x| x.from == Some(*f)));
        numbers.push(Wanted { number: n.number, label: n.label, from });
    }
    let name = want.name.trim().to_string();
    (!name.is_empty() && !numbers.is_empty()).then_some(Edit { name, numbers })
}

/// The same but for the way the numbers are written: what stands between
/// the digits. Stricter than `same_number`, for which a number with and
/// without its country is one: here that is somebody's change
pub(crate) fn alike(a: &Shown, b: &Shown) -> bool {
    let plain = |n: &str| n.replace(|c: char| c.is_whitespace() || "-./()".contains(c), "");
    agree(a, b, |x, y| plain(x) == plain(y))
}

/// The same name, and number by number `same`
fn agree(a: &Shown, b: &Shown, same: impl Fn(&str, &str) -> bool) -> bool {
    a.name == b.name && a.numbers.len() == b.numbers.len() && a.numbers.iter().zip(&b.numbers).all(|(x, y)| x.label == y.label && same(&x.number, &y.number))
}

fn book_number(id: &str) -> i64 {
    id.rsplit_once("/b").and_then(|(_, n)| n.parse().ok()).unwrap_or(0)
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_secs() as i64)
}

/// The files
impl Store {
    pub(crate) fn cards_file(&self) -> Option<PathBuf> {
        self.path.as_ref().map(|p| p.with_file_name("cards.json"))
    }

    pub(crate) fn cards_text(&self) -> Option<Vec<u8>> {
        let books = self.data.books.iter().map(|b| BookState { id: b.id.clone(), ctag: b.ctag.clone(), sync_token: b.sync_token.clone() }).collect();
        let contacts = self.cards.contacts.iter().map(|c| match &c.server {
            Some(s) => Cow::Owned(BookContact { name: s.name.clone(), numbers: s.numbers.clone(), ..c.clone() }),
            None => Cow::Borrowed(c),
        });
        serde_json::to_vec(&OnDisk { last_contact: self.data.last_contact, books, contacts: contacts.collect() }).ok()
    }

    /// Writes cards.json. False when it could not be written: then do not
    /// `save` either, or a contact on its way from one file to the other is
    /// in none. What is in memory stays, and the next save tries again
    #[must_use]
    pub fn save_cards(&self) -> bool {
        self.draft(Changed::Cards).write()
    }

    /// After a step that touches both files: cards.json, then data.json.
    /// False when one could not be written
    pub fn save_all(&self) -> bool {
        self.draft(Changed::Both).write()
    }

    pub(crate) fn load_cards(&mut self) {
        let text = self.cards_file().and_then(|p| fs::read(p).ok());
        self.settle_cards(text.as_deref());
    }

    /// Puts the contacts of cards.json (None: lost) next to data.json, and
    /// in order what a stop between the two files left
    pub(crate) fn settle_cards(&mut self, text: Option<&[u8]>) {
        let file: OnDisk = text.and_then(|t| serde_json::from_slice(t).ok()).unwrap_or_default();
        self.cards.contacts = file.contacts.into_iter().map(Cow::into_owned).collect();
        let (d, cards) = (&mut self.data, &mut self.cards.contacts);

        let ids = d.contacts.iter().map(|c| c.id).chain(cards.iter().map(|c| c.id)).chain(d.card_changes.iter().map(|c| c.contact));
        d.last_contact = ids.chain([d.last_contact, file.last_contact]).max().unwrap_or(0);
        let ids = d.books.iter().map(|b| &b.id).chain(file.books.iter().map(|b| &b.id)).chain(cards.iter().map(|c| &c.book));
        d.last_book = ids.map(|id| book_number(id)).chain([d.last_book]).max().unwrap_or(0);
        d.last_card_change = d.card_changes.iter().map(|c| c.seq).chain([d.last_card_change]).max().unwrap_or(0);

        for b in &mut d.books {
            let state = file.books.iter().find(|s| s.id == b.id);
            (b.ctag, b.sync_token) = state.map(|s| (s.ctag.clone(), s.sync_token.clone())).unwrap_or_default();
        }
        let on: HashSet<String> = d.accounts.iter().filter(|a| a.contacts).map(|a| a.id.clone()).collect();
        self.drop_books(|b| !on.contains(&b.account));

        // a new contact in both files: the server has it, and the phone
        // stopped before data.json said so
        let (d, cards) = (&mut self.data, &mut self.cards.contacts);
        let have: HashMap<i64, usize> = cards.iter().enumerate().map(|(i, c)| (c.id, i)).collect();
        d.contacts.retain(|c| c.going.is_empty() || !have.contains_key(&c.id));
        d.card_changes.retain_mut(|c| match have.get(&c.contact) {
            Some(&i) if c.is_new => {
                c.is_new = false;
                c.after.shown() != cards[i].shown()
            }
            _ => true,
        });

        let mut seen: HashSet<i64> = have.into_keys().collect();
        for c in &mut d.contacts {
            if c.id == 0 || !seen.insert(c.id) {
                d.last_contact += 1;
                c.id = d.last_contact;
                seen.insert(c.id);
            }
        }

        // every contact on its way has its change, and the other way round
        let going: HashSet<i64> = d.contacts.iter().filter(|c| !c.going.is_empty()).map(|c| c.id).collect();
        let mut one = HashSet::new();
        d.card_changes.retain(|c| (!c.is_new || going.contains(&c.contact)) && one.insert(c.contact));
        let new: HashSet<i64> = d.card_changes.iter().filter(|c| c.is_new).map(|c| c.contact).collect();
        d.contacts.iter_mut().filter(|c| !new.contains(&c.id)).for_each(|c| c.going.clear());

        // a change whose contact is not here waits: the contact comes back
        // with the next sync, or it was deleted
        for c in d.card_changes.iter_mut().filter(|c| !c.is_new) {
            let at = cards.iter().position(|k| k.id == c.contact).or_else(|| cards.iter().position(|k| k.book == c.book && k.href == c.href));
            if let Some(k) = at.map(|i| &mut cards[i]) {
                // the address too: the server may keep the card under another
                c.contact = k.id;
                c.href = k.href.clone();
                c.unseen = k.unseen;
                k.lay_over(c);
            }
        }

        // the version the phone has is in doubt, and nothing waits that would
        // ask for it: the next sync compares the whole book
        let doubt: HashSet<&str> = cards.iter().filter(|c| c.server.is_none() && c.etag.is_empty()).map(|c| c.book.as_str()).collect();
        for b in d.books.iter_mut().filter(|b| doubt.contains(b.id.as_str())) {
            (b.ctag, b.sync_token) = Default::default();
        }
    }
}

/// The order in which contacts that share a number answer for it
fn rank(p: &Person) -> (bool, bool, String, i64) {
    (!p.favorite, !p.book.is_empty(), p.name.to_lowercase(), p.id)
}

/// What the screens use
impl Store {
    /// Every contact to show, of both lists and in no order: those with a
    /// number, in the address books that are on. One that is only on this
    /// phone yet shows in any case
    pub fn people(&self) -> impl Iterator<Item = Person<'_>> {
        let book = |id: &str| self.data.books.iter().find(|b| b.id == id && b.shown);
        let own = self.data.contacts.iter().map(|c| Person { id: c.id, name: &c.name, numbers: &c.numbers, favorite: c.favorite, book: &c.going, writable: true });
        let theirs = self.cards.contacts.iter().filter(|c| !c.deleted).filter_map(move |c| {
            let writable = book(&c.book)?.writable;
            Some(Person { id: c.id, name: &c.name, numbers: &c.numbers, favorite: c.favorite, book: &c.book, writable })
        });
        own.chain(theirs).filter(|p| !p.numbers.is_empty())
    }

    pub fn person(&self, id: i64) -> Option<Person<'_>> {
        self.people().find(|p| p.id == id)
    }

    /// Whose number is it? When more than one has it: a favourite, else the
    /// phone's own, else the first by name
    pub fn who(&self, number: &str) -> Option<Person<'_>> {
        let key = number_key(number)?;
        let has = |p: &Person| p.numbers.iter().any(|n| number_key(&n.number).as_ref() == Some(&key));
        self.people().filter(has).min_by_key(rank)
    }

    /// `who` for many numbers at once: their names, by `number_key`
    pub fn names_of<'n>(&self, numbers: impl IntoIterator<Item = &'n str>) -> HashMap<(bool, String), &str> {
        let mut found: HashMap<_, _> = numbers.into_iter().filter_map(number_key).map(|k| (k, None)).collect();
        for p in self.people() {
            for n in p.numbers {
                if let Some(best) = number_key(&n.number).and_then(|k| found.get_mut(&k)) {
                    let rank = rank(&p);
                    if best.as_ref().is_none_or(|(r, _)| rank < *r) {
                        *best = Some((rank, p.name));
                    }
                }
            }
        }
        found.into_iter().filter_map(|(k, best)| Some((k, best?.1))).collect()
    }

    fn card_at(&self, id: i64) -> Option<usize> {
        self.cards.contacts.iter().position(|c| c.id == id)
    }

    fn change_at(&self, id: i64) -> Option<usize> {
        self.data.card_changes.iter().position(|c| c.contact == id)
    }

    fn can_write(&self, book: &str) -> bool {
        self.data.books.iter().any(|b| b.id == book && b.writable && b.shown)
    }

    fn add_change(&mut self, c: CardChange) {
        self.data.last_card_change += 1;
        self.data.card_changes.push(CardChange { seq: self.data.last_card_change, ..c });
    }

    fn sort_contacts(&mut self) {
        self.data.contacts.sort_by_cached_key(|c| c.name.to_lowercase());
    }

    /// Saves what the person typed, and gives the contact's id. `id` 0: a
    /// new contact, in `book` ("": on this phone). A contact of the phone
    /// with a `book` moves there; one that is in a book, or on its way to
    /// one, stays there whatever `book` says. The `from` of each number is
    /// its place in the numbers the contact has now (`person`).
    ///
    /// None, and nothing changed: no name or number, a contact that is not
    /// there any more, a book that is read only, hidden or gone. The caller
    /// saves data.json
    pub fn save_person(&mut self, id: i64, book: &str, want: Edit) -> Option<i64> {
        if let Some(i) = self.card_at(id) {
            return self.edit_card(i, want);
        }
        let at = self.data.contacts.iter().position(|c| id != 0 && c.id == id);
        if at.is_none() && id != 0 {
            return None;
        }
        let was = at.map(|i| &self.data.contacts[i]);
        let want = clean(want, was.map_or(0, |c| c.numbers.len()))?;
        let on_its_way = was.is_some_and(|c| !c.going.is_empty());
        let to = self.data.books.iter().find(|b| b.id == book && self.can_write(book)).map(|b| (b.id.clone(), b.href.clone()));
        if !on_its_way && !book.is_empty() && to.is_none() {
            return None;
        }
        let at = at.unwrap_or_else(|| {
            self.data.last_contact += 1;
            self.data.contacts.push(Contact { id: self.data.last_contact, ..Default::default() });
            self.data.contacts.len() - 1
        });
        let c = &mut self.data.contacts[at];
        let id = c.id;
        let shown = want.shown();
        (c.name, c.numbers) = (shown.name, shown.numbers);
        if on_its_way {
            if let Some(i) = self.change_at(id) {
                self.data.card_changes[i].join(want);
            }
        } else if let Some((book, href)) = to {
            c.going = book.clone();
            let uid = crate::ics::new_uid();
            let href = format!("{}/{uid}.vcf", href.trim_end_matches('/'));
            // the server has none of its numbers yet
            let after = Edit { numbers: want.numbers.into_iter().map(|n| Wanted { from: None, ..n }).collect(), ..want };
            self.add_change(CardChange { contact: id, book, href, uid, op: "put".into(), is_new: true, title: after.name.clone(), after, ..Default::default() });
        }
        self.sort_contacts();
        Some(id)
    }

    fn edit_card(&mut self, at: usize, want: Edit) -> Option<i64> {
        let c = &self.cards.contacts[at];
        if c.deleted || !self.can_write(&c.book) {
            return None;
        }
        let want = clean(want, c.numbers.len())?;
        let (id, now) = (c.id, c.shown());
        match self.change_at(id) {
            Some(i) => {
                let ch = &mut self.data.card_changes[i];
                ch.join(want);
                if ch.sent.is_empty() && ch.after.shown() == ch.before {
                    let book = self.data.card_changes.remove(i).book;
                    self.cards.contacts[at].lift();
                    if self.cards.contacts[at].etag.is_empty() {
                        // after a restart `settle_cards` does the same
                        self.compare_all(&book);
                    }
                    return Some(id);
                }
            }
            None if want.shown() == now => return Some(id),
            None => {
                let ch = CardChange { contact: id, book: c.book.clone(), href: c.href.clone(), uid: c.uid.clone(), op: "put".into(), unseen: c.unseen, before: now, title: want.name.clone(), after: want, ..Default::default() };
                self.add_change(ch);
            }
        }
        let i = self.change_at(id)?;
        self.cards.contacts[at].lay_over(&self.data.card_changes[i]);
        Some(id)
    }

    /// The person deletes a contact. One of a read-only or hidden book stays.
    /// The caller saves data.json
    pub fn remove_person(&mut self, id: i64) {
        let change = self.change_at(id);
        if let Some(at) = self.card_at(id) {
            let c = &self.cards.contacts[at];
            if c.deleted || !self.can_write(&c.book) {
                return;
            }
            match change {
                Some(i) => self.data.card_changes[i].turn_to_delete(),
                None => self.add_change(CardChange { contact: id, book: c.book.clone(), href: c.href.clone(), uid: c.uid.clone(), op: "delete".into(), unseen: c.unseen, before: c.shown(), title: c.name.clone(), ..Default::default() }),
            }
            if let Some(i) = self.change_at(id) {
                self.cards.contacts[at].lay_over(&self.data.card_changes[i]);
            }
        } else if self.data.contacts.iter().any(|c| c.id == id) {
            self.data.contacts.retain(|c| c.id != id);
            if let Some(i) = change {
                if self.data.card_changes[i].sent.is_empty() {
                    self.data.card_changes.remove(i);
                } else {
                    // the answer may have been lost: the server may have it
                    self.data.card_changes[i].turn_to_delete();
                }
            }
        }
    }

    /// Gives what it is now. The caller saves data.json, and cards.json
    /// before it for a contact the server has (`save_all`)
    pub fn toggle_favorite(&mut self, id: i64) -> bool {
        let own = self.data.contacts.iter_mut().filter(|c| c.id == id).map(|c| &mut c.favorite);
        let theirs = self.cards.contacts.iter_mut().filter(|c| c.id == id).map(|c| &mut c.favorite);
        own.chain(theirs).next().is_some_and(|f| {
            *f = !*f;
            *f
        })
    }

    /// Adds contacts from a file (vCard import). One whose numbers are all
    /// here already, in any contact, adds nothing; one that shares a number
    /// with a contact of the phone's own gives it the others, but for those
    /// another of the phone's own has, and the name already here stays. The
    /// accounts' contacts are not touched.
    /// Gives (added, already there). The caller saves data.json
    pub fn import_contacts(&mut self, list: Vec<Contact>) -> (usize, usize) {
        let (mut added, mut merged) = (0, 0);
        let mut all: HashSet<_> = self.people().flat_map(|p| p.numbers).filter_map(|n| number_key(&n.number)).collect();
        let mut own = HashMap::new();
        for (i, c) in self.data.contacts.iter().enumerate().filter(|(_, c)| c.going.is_empty()) {
            for k in c.numbers.iter().filter_map(|n| number_key(&n.number)) {
                own.entry(k).or_insert(i);
            }
        }
        for c in list {
            let mut keys = HashSet::new();
            let numbers: Vec<_> = c.numbers.into_iter().filter_map(|n| number_key(&n.number).map(|k| (k, n))).filter(|(k, _)| keys.insert(k.clone())).collect();
            let Some((_, first)) = numbers.first() else { continue };
            if keys.iter().all(|k| all.contains(k)) {
                merged += 1;
                continue;
            }
            let at = match numbers.iter().find_map(|(k, _)| own.get(k)) {
                Some(&i) => {
                    merged += 1;
                    i
                }
                None => {
                    added += 1;
                    self.data.last_contact += 1;
                    let name = if c.name.trim().is_empty() { &first.number } else { c.name.trim() };
                    self.data.contacts.push(Contact { id: self.data.last_contact, favorite: c.favorite, ..Contact::new(name, Vec::new()) });
                    self.data.contacts.len() - 1
                }
            };
            for (k, n) in numbers {
                if !own.contains_key(&k) {
                    self.data.contacts[at].numbers.push(n);
                    own.insert(k.clone(), at);
                }
                all.insert(k);
            }
        }
        self.sort_contacts();
        (added, merged)
    }

    /// "Erase all data": every contact, address book and waiting change. The
    /// numbers given so far are kept. The caller saves cards.json, then
    /// data.json
    pub fn erase_contacts(&mut self) {
        self.data.contacts.clear();
        self.data.books.clear();
        self.data.card_changes.clear();
        self.cards.contacts.clear();
        self.data.accounts.iter_mut().for_each(|a| a.card_sync = 0);
    }
}

/// What the sync uses
impl Store {
    /// The account's address books as the server lists them now. A known one
    /// (same href) keeps its id, `shown` and where its sync got to; a new one
    /// that is read only starts hidden. One no longer listed goes with its
    /// contacts, or is held when changes wait for it: `missing_since` is set
    /// if it was not, and `give_up_book` ends it. An empty list changes
    /// nothing, nor one for an account with Contacts off. The caller saves
    /// cards.json, then data.json
    pub fn set_books(&mut self, account: &str, list: &[RemoteCal]) {
        if list.is_empty() || !self.data.accounts.iter().any(|a| a.id == account && a.contacts) {
            return;
        }
        let d = &mut self.data;
        let waiting: HashSet<String> = d.card_changes.iter().map(|c| c.book.clone()).collect();
        let listed = |b: &AddressBook| b.account != account || list.iter().any(|r| r.href == b.href);
        for b in d.books.iter_mut().filter(|b| !listed(b) && b.missing_since == 0) {
            b.missing_since = now();
        }
        self.drop_books(|b| !listed(b) && !waiting.contains(&b.id));
        let d = &mut self.data;
        for r in list {
            let at = d.books.iter().position(|b| b.account == account && b.href == r.href).unwrap_or_else(|| {
                d.last_book += 1;
                d.books.push(AddressBook { id: format!("{account}/b{}", d.last_book), account: account.into(), href: r.href.clone(), shown: r.writable, ..Default::default() });
                d.books.len() - 1
            });
            // the server's ctag and token of now are not ours: nothing was
            // synced up to them
            let b = &mut d.books[at];
            (b.name, b.writable, b.missing_since) = (r.name.clone(), r.writable, 0);
        }
    }

    /// Contacts is switched off for the account: its address books, contacts
    /// and waiting changes leave the phone, never the server. Those the
    /// server did not have yet are the phone's own again: gives their names.
    /// The caller saves cards.json, then data.json
    pub fn contacts_off(&mut self, account: &str) -> Vec<String> {
        for a in self.data.accounts.iter_mut().filter(|a| a.id == account) {
            a.contacts = false;
            a.card_sync = 0;
            a.card_error.clear();
            a.card_turn += 1;
        }
        self.drop_books(|b| b.account == account)
    }

    /// Drops these books, and all that belongs to a book that is not there.
    /// Gives the names of the contacts that are the phone's own again
    pub(crate) fn drop_books(&mut self, gone: impl Fn(&AddressBook) -> bool) -> Vec<String> {
        let d = &mut self.data;
        d.books.retain(|b| !gone(b));
        let have: HashSet<&str> = d.books.iter().map(|b| b.id.as_str()).collect();
        d.card_changes.retain(|c| have.contains(c.book.as_str()));
        self.cards.contacts.retain(|c| have.contains(c.book.as_str()));
        let mut back = Vec::new();
        for c in d.contacts.iter_mut().filter(|c| !c.going.is_empty() && !have.contains(c.going.as_str())) {
            c.going.clear();
            back.push(c.name.clone());
        }
        back
    }

    /// A missing book is gone for good. What the person changed in it and
    /// the server never got stays, as the phone's own contacts, with the ids
    /// they had; the rest goes. Gives the changes that were waiting. The
    /// caller saves cards.json, then data.json
    pub fn give_up_book(&mut self, book: &str) -> Vec<CardChange> {
        let (gone, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.data.card_changes).into_iter().partition(|c| c.book == book);
        self.data.card_changes = rest;
        for c in gone.iter().filter(|c| !c.is_new && !c.is_delete()) {
            // not in the list when cards.json was lost
            let favorite = self.card_at(c.contact).is_some_and(|i| self.cards.contacts[i].favorite);
            let s = c.after.shown();
            self.data.contacts.push(Contact { id: c.contact, name: s.name, numbers: s.numbers, favorite, going: String::new() });
        }
        self.drop_books(|b| b.id == book);
        self.sort_contacts();
        gone
    }

    /// A part of a sync's answer (`caldav::sync_book`: each group, and what
    /// it gives in the end) into the contacts of `book`. The text of each
    /// card is read and dropped. Known contacts keep their id and favourite.
    ///
    /// With a change waiting, the phone goes on showing what the person
    /// wants, and a contact gone from the server stays until the change is
    /// settled. A new contact that turns up here (the answer to it was lost)
    /// is the server's from now on: `is_new` ends, the change stays. One
    /// that was sent and turns up under an address of the server's own moves
    /// there. Until then (`unseen`) `removed` counts for it only when `out` is
    /// `whole`: its card can be among those that were not read. The groups
    /// are never `whole`, so the end has to come here too.
    ///
    /// The tokens are not touched (`set_book_state`). The caller saves
    /// cards.json, then data.json
    pub fn take_cards(&mut self, book: &str, out: &SyncOut) {
        // removed while it was syncing
        if !self.data.books.iter().any(|b| b.id == book) {
            return;
        }
        let named: HashSet<&str> = out.index.iter().map(|(h, _)| h).chain(out.fetched.iter().map(|(h, ..)| h)).map(String::as_str).collect();
        let mut at = HashMap::new();
        for (i, c) in self.cards.contacts.iter_mut().enumerate().filter(|(_, c)| c.book == book) {
            c.unseen &= !named.contains(c.href.as_str());
            at.insert(c.href.clone(), i);
        }
        for (href, etag) in &out.index {
            self.take_card(book, &mut at, href, etag, None);
        }
        for (href, etag, raw) in &out.fetched {
            self.take_card(book, &mut at, href, etag, vcard::read(raw));
        }
        // last: one that moved in this answer is not at the address that went
        let gone: HashSet<&str> = out.removed.iter().map(String::as_str).filter(|h| !named.contains(h)).collect();
        if !gone.is_empty() {
            let puts: HashSet<i64> = self.data.card_changes.iter().filter(|c| !c.is_delete()).map(|c| c.contact).collect();
            self.cards.contacts.retain_mut(|c| {
                if c.book != book || !gone.contains(c.href.as_str()) || (c.unseen && !out.whole()) {
                    return true;
                }
                // `card_refused` looks at this: it must not stay for ever
                c.etag.clear();
                puts.contains(&c.id)
            });
        }
    }

    /// `card`: None when it is there but could not be read
    fn take_card(&mut self, book: &str, at: &mut HashMap<String, usize>, href: &str, etag: &str, card: Option<(String, Shown)>) {
        let uid = card.as_ref().map(|(u, _)| u.as_str()).unwrap_or_default();
        // sent from here, and kept by the server under this address. Only
        // then: two cards of a book can have one UID
        let ours = |c: &BookContact| c.unseen && c.book == book && !uid.is_empty() && c.uid == uid;
        let known = at.get(href).copied().or_else(|| self.cards.contacts.iter().position(ours));
        let i = match known {
            Some(i) => i,
            None => {
                let moved = |c: &CardChange| !uid.is_empty() && c.uid == uid && (c.unseen || (c.is_new && !c.sent.is_empty())) && self.card_at(c.contact).is_none();
                let change = self.data.card_changes.iter().position(|c| c.book == book && (c.href == href || moved(c)));
                let mut new = BookContact { book: book.into(), href: href.into(), ..Default::default() };
                match change.map(|i| &mut self.data.card_changes[i]) {
                    // the phone has more of it than this
                    Some(c) if c.is_new && card.is_none() => return,
                    Some(c) => {
                        c.is_new = false;
                        c.href = href.into();
                        new.id = c.contact;
                        new.uid = c.uid.clone();
                        new.show(c.before.clone());
                        new.favorite = self.data.contacts.iter().any(|k| k.id == new.id && k.favorite);
                        self.data.contacts.retain(|k| k.id != new.id);
                    }
                    None => {
                        self.data.last_contact += 1;
                        new.id = self.data.last_contact;
                    }
                }
                self.cards.contacts.push(new);
                at.insert(href.into(), self.cards.contacts.len() - 1);
                self.cards.contacts.len() - 1
            }
        };
        let c = &mut self.cards.contacts[i];
        if c.unseen {
            c.unseen = false;
            c.href = href.into();
            at.insert(href.into(), i);
        }
        c.etag = etag.into();
        c.unread = card.is_none();
        if let Some((uid, shown)) = card {
            c.uid = uid;
            c.server = None;
            c.show(shown);
        }
        if let Some(ch) = self.data.card_changes.iter_mut().find(|ch| ch.contact == c.id) {
            ch.href = c.href.clone();
            ch.unseen = false;
            c.lay_over(ch);
        }
    }

    /// Up to where the contacts of `book` are true: `out` is what
    /// `caldav::sync_book` gives in the end, complete or not, after
    /// `take_cards` had it. `from`: the ctag and the token that sync started
    /// from. When the book has others by now, `compare_all` came in between:
    /// nothing is stored, and the next sync compares everything.
    ///
    /// A `whole` one ends every `unseen` of the book: a card of ours under
    /// another address was found by now. That is true only of cards sent
    /// before the sync began. So the caller sends the changes of a book and
    /// downloads it one after the other, never at the same time: no
    /// `card_sent`, `card_done` or `card_gone` for the book from the moment
    /// `from` is read until this is called. What the person does meanwhile
    /// is no trouble. The caller saves cards.json, then data.json
    pub fn set_book_state(&mut self, book: &str, from: (&str, &str), out: &SyncOut) {
        let Some(b) = self.data.books.iter_mut().find(|b| b.id == book) else { return };
        if (b.ctag.as_str(), b.sync_token.as_str()) != from {
            return;
        }
        (b.ctag, b.sync_token) = (out.ctag.clone(), out.sync_token.clone());
        if out.whole() {
            self.data.card_changes.iter_mut().filter(|c| c.book == book).for_each(|c| c.unseen = false);
            self.cards.contacts.iter_mut().filter(|c| c.book == book).for_each(|c| c.unseen = false);
        }
    }

    /// The next sync of the book compares everything
    pub fn compare_all(&mut self, book: &str) {
        for b in self.data.books.iter_mut().filter(|b| b.id == book) {
            (b.ctag, b.sync_token) = Default::default();
        }
    }

    /// The change `seq` is about to be sent as it is now. The caller saves
    /// data.json before the request: the answer can be lost
    pub fn card_sent(&mut self, seq: i64) {
        let Some(c) = self.data.card_changes.iter_mut().find(|c| c.seq == seq) else { return };
        let out = c.version();
        // `places` from an older file can be short
        c.places.resize(c.sent.len(), Vec::new());
        if let Some(i) = c.sent.iter().position(|s| *s == out) {
            c.sent.remove(i);
            c.places.remove(i);
        }
        c.sent.push(out);
        c.places.push((0..c.after.numbers.len()).map(Some).collect());
    }

    /// The server said that it has what `card_sent` noted last, and gave no
    /// etag: nobody has seen it there yet. The versions sent before that one
    /// are over. The caller saves data.json before it looks
    pub fn card_answered(&mut self, seq: i64) {
        let Some(c) = self.data.card_changes.iter_mut().find(|c| c.seq == seq) else { return };
        c.answered = true;
        c.sent.drain(..c.sent.len().saturating_sub(1));
        c.places.drain(..c.places.len().saturating_sub(1));
    }

    /// The card of the change `seq` is there with `etag`, and reads as `now`,
    /// not as what the change was made on. With the etag the phone has it is
    /// the same card all the same: Nextcloud gives a 4.0 card in a list as
    /// its own 3.0, where some odd texts come out differently. Then the
    /// change is made on `now`, and what the person did not touch is as it
    /// is there. False, and nothing changed: it is another card, or the etag
    /// does not prove that it is not: a weak one does not promise the same
    /// text, and an `unread` one is of a card the phone never saw.
    ///
    /// `server` stays as the list gave it: a refused change shows that
    /// again, and the step is in one file, so a stop cannot leave half of
    /// it. The caller saves data.json
    pub fn card_reads(&mut self, seq: i64, etag: &str, now: &Shown) -> bool {
        let Some(ch) = self.data.card_changes.iter_mut().find(|c| c.seq == seq && !c.answered) else { return false };
        let Some(c) = self.cards.contacts.iter_mut().find(|c| c.id == ch.contact) else { return false };
        let had = c.server.clone().unwrap_or_else(|| c.shown());
        let weak = c.etag.is_empty() || c.etag.starts_with("W/") || etag.starts_with("W/");
        if weak || c.unread || bare_etag(&c.etag) != bare_etag(etag) || had.numbers.len() != now.numbers.len() {
            return false;
        }
        let Some(mut e) = ch.edit_for(&had) else { return false };
        if !ch.is_delete() {
            if e.name == had.name {
                e.name = now.name.clone();
            }
            for n in &mut e.numbers {
                if let Some((h, k)) = n.from.and_then(|i| Some((had.numbers.get(i)?, now.numbers.get(i)?))) {
                    if n.number == h.number {
                        n.number = k.number.clone();
                    }
                    if n.label == h.label {
                        n.label = k.label.clone();
                    }
                }
            }
            ch.after = e;
        }
        ch.before = now.clone();
        c.lay_over(ch);
        true
    }

    /// The server has `got` now: what was sent, or what was read there and
    /// is as wanted. `etag`: empty when the server did not say. When the
    /// person changed the contact meanwhile, the change stays, as one made
    /// on `got`. For a delete that went through, `got` is empty. The caller
    /// saves cards.json, then data.json
    pub fn card_done(&mut self, seq: i64, etag: &str, got: &Shown) {
        let Some(i) = self.data.card_changes.iter().position(|c| c.seq == seq) else { return };
        let ch = &mut self.data.card_changes[i];
        if ch.is_delete() && (ch.sent.last() == Some(&Sent::Delete) || *got == Shown::default()) {
            let id = self.data.card_changes.remove(i).contact;
            self.cards.contacts.retain(|c| c.id != id);
            return;
        }
        // the first answer to it, also when it was deleted here meanwhile
        let first = ch.is_new || (ch.is_delete() && ch.before == Shown::default());
        ch.is_new = false;
        // an answer at our address does not name the one the server keeps
        ch.unseen |= first;
        ch.rebase(got);
        let done = !ch.is_delete() && ch.after.shown() == *got;
        let ch = ch.clone();
        if done {
            self.data.card_changes.remove(i);
        }
        let at = self.card_at(ch.contact).unwrap_or_else(|| {
            let favorite = self.data.contacts.iter().any(|c| c.id == ch.contact && c.favorite);
            self.data.contacts.retain(|c| c.id != ch.contact);
            self.cards.contacts.push(BookContact { id: ch.contact, book: ch.book.clone(), href: ch.href.clone(), uid: ch.uid.clone(), favorite, ..Default::default() });
            self.cards.contacts.len() - 1
        });
        let c = &mut self.cards.contacts[at];
        c.etag = etag.into();
        c.unread = false;
        c.unseen |= ch.unseen;
        c.server = None;
        c.deleted = false;
        c.show(got.clone());
        if !done {
            c.lay_over(&ch);
        }
    }

    /// Nothing is at the address of the contact of the change `seq` any more:
    /// it was deleted there, and leaves the phone with its change. False: it
    /// stays, and there is nothing to tell. Either the server never had it
    /// (as `card_refused`), or it took it and no sync has named the address
    /// yet: it can be under another one, and the change waits for the next
    /// complete download, which compares the whole book. The caller saves
    /// cards.json, then data.json
    pub fn card_gone(&mut self, seq: i64) -> bool {
        let Some(i) = self.data.card_changes.iter().position(|c| c.seq == seq) else { return true };
        if self.data.card_changes[i].is_new {
            self.card_refused(seq);
            return false;
        }
        let id = self.data.card_changes[i].contact;
        // the change says it too, for when the contact is not in the list
        let unseen = self.card_at(id).map_or(self.data.card_changes[i].unseen, |at| self.cards.contacts[at].unseen);
        if unseen {
            // while a card of the book is in trouble (503 each time) no
            // download completes, and this is asked again at every sync: one
            // request, and better than a deleted contact that comes back
            let book = self.data.card_changes[i].book.clone();
            self.compare_all(&book);
            return false;
        }
        self.data.card_changes.remove(i);
        self.cards.contacts.retain(|c| c.id != id);
        true
    }

    /// The change `seq` is given up. A new contact is the phone's own; any
    /// other shows the server's version again, and a deleted one is back.
    /// When the caller has read a newer version there, or found one in the
    /// place of a new contact, `take_cards` with it comes first: an earlier
    /// answer may have been lost, and a new contact that is on the server
    /// all the same would come back as a second one.
    ///
    /// Only what `card_sent` noted last is given up, so that is called before
    /// a refusal that needs no request too. False: the person changed or
    /// deleted the contact meanwhile, and that waits to be sent. The caller
    /// saves cards.json, then data.json
    pub fn card_refused(&mut self, seq: i64) -> bool {
        let Some(i) = self.data.card_changes.iter().position(|c| c.seq == seq) else { return true };
        let ch = &self.data.card_changes[i];
        // one the server said it has is not sent again, edited or not
        let over = ch.is_new && ch.answered;
        if !over && ch.sent.last().is_some_and(|s| *s != ch.version()) {
            return false;
        }
        let ch = self.data.card_changes.remove(i);
        if ch.is_new {
            self.data.contacts.iter_mut().filter(|c| c.id == ch.contact).for_each(|c| c.going.clear());
            return true;
        }
        let known = match self.card_at(ch.contact) {
            Some(i) => {
                self.cards.contacts[i].lift();
                !self.cards.contacts[i].etag.is_empty()
            }
            None => false,
        };
        if !known {
            // not sure what the server has: compare everything next time
            self.compare_all(&ch.book);
        }
        true
    }
}

#[cfg(test)]
pub(crate) mod tests;
