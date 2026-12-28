//! What goes into data.json and cards.json, made on the interface thread and
//! written on another one: a write waits for the card, and a sync makes many.
//!
//! The text of a state is made in the same step as the state (`Store::draft`).
//! Each has a number, and a file never gets one older than what it holds: the
//! shell saves too, between a step of the sync and its write. A contact on
//! its way from data.json to cards.json must not be in none of them, so
//! while cards.json is behind (`Files::owes`) whoever writes data.json writes
//! it first.

use crate::store::Store;
use std::cell::Cell;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

/// The number of the state a file holds
type Held = Arc<Mutex<u64>>;

#[derive(Default)]
pub(crate) struct Files {
    cards: Held,
    data: Held,
    last: Cell<u64>,
    /// the last state that has to be in cards.json
    due: Cell<u64>,
}

impl Files {
    /// Waits for a write of cards.json that is under way
    pub(crate) fn owes(&self) -> bool {
        self.due.get() > *lock(&self.cards)
    }
}

fn lock(held: &Held) -> MutexGuard<'_, u64> {
    held.lock().unwrap_or_else(|e| e.into_inner())
}

/// Which files a step changed
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Changed {
    Nothing,
    Cards,
    Data,
    Both,
}

struct Text {
    /// None: nothing to write (in memory only, or a phone without books)
    file: Option<(PathBuf, Vec<u8>)>,
    number: u64,
    held: Held,
}

impl Text {
    fn write(self) -> bool {
        let mut held = lock(&self.held);
        if *held >= self.number {
            return true;
        }
        let ok = self.file.is_none_or(|(path, text)| crate::calcache::write(&path, &text));
        if ok {
            *held = self.number;
        }
        ok
    }
}

/// The files as they have to be after a step
#[must_use = "nothing is saved before `write`"]
pub struct Draft {
    /// None: the text could not be made
    texts: Option<Vec<Text>>,
}

impl Draft {
    /// cards.json, then data.json. False: one could not be written, and the
    /// ones after it were not touched
    #[must_use]
    pub fn write(self) -> bool {
        self.texts.is_some_and(|t| t.into_iter().all(|t| {
            #[cfg(test)]
            if !tests::goes_on() {
                return false;
            }
            t.write()
        }))
    }

    /// As `write`, but goes on after one that failed: notes and messages do
    /// not wait for contacts that cannot be saved. What it gives is true for
    /// the last one
    pub(crate) fn write_each(self) -> bool {
        self.texts.is_some_and(|t| t.into_iter().fold(true, |_, t| t.write()))
    }
}

impl Store {
    /// The files after a step that changed `what`, to write on any thread
    pub fn draft(&self, what: Changed) -> Draft {
        let f = &self.files;
        f.last.set(f.last.get() + 1);
        let number = f.last.get();
        if matches!(what, Changed::Cards | Changed::Both) {
            f.due.set(number);
        }
        let data = matches!(what, Changed::Data | Changed::Both);
        let mut texts = Vec::new();
        if what != Changed::Nothing && f.owes() {
            texts.push(self.cards_file_text().map(|file| Text { file, number, held: f.cards.clone() }));
        }
        if data {
            #[cfg(test)]
            self.saves.set(self.saves.get() + 1);
            texts.push(self.data_file_text().map(|file| Text { file, number, held: f.data.clone() }));
        }
        Draft { texts: texts.into_iter().collect() }
    }

    fn cards_file_text(&self) -> Option<Option<(PathBuf, Vec<u8>)>> {
        // a phone without address books has no such file
        let file = self.cards_file().filter(|p| !self.data.books.is_empty() || !self.cards.contacts.is_empty() || p.exists());
        file.map_or(Some(None), |p| Some(Some((p, self.cards_text()?))))
    }

    fn data_file_text(&self) -> Option<Option<(PathBuf, Vec<u8>)>> {
        self.path.clone().map_or(Some(None), |p| Some(Some((p, self.data_text()?))))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::caldav::{RemoteCal, SyncOut};
    use crate::store::{Account, Data};
    use crate::vcard::{self, Edit, Shown, Wanted};
    use std::fs;

    thread_local! {
        /// The phone stops after so many files. None: it does not
        pub(crate) static STOP: Cell<Option<usize>> = const { Cell::new(None) };
    }

    pub(super) fn goes_on() -> bool {
        STOP.with(|s| match s.get() {
            Some(0) => false,
            Some(n) => {
                s.set(Some(n - 1));
                true
            }
            None => true,
        })
    }

    const HOME: &str = "https://dav.example.org/ada/home/";

    /// A phone with files of its own, and an account with one address book
    fn phone(name: &str) -> (Store, PathBuf) {
        let dir = std::env::temp_dir().join(format!("cheip-drafts-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut s = Store::memory(Data::default());
        s.path = Some(dir.join("data.json"));
        s.add_account(Account { contacts: true, ..Default::default() });
        s.set_books("a1", &[RemoteCal { href: HOME.into(), writable: true, ..Default::default() }]);
        assert!(s.save_all());
        (s, dir)
    }

    fn ada() -> Edit {
        Edit { name: "Ada".into(), numbers: vec![Wanted { number: "1".into(), label: "mobile".into(), from: None }] }
    }

    fn arrives(s: &mut Store, name: &str) {
        let card = vcard::write_card(name, &Shown { name: name.into(), ..ada().shown() });
        s.take_cards("a1/b1", &SyncOut { fetched: vec![(format!("{HOME}{name}.vcf"), "e".into(), card)], ..Default::default() });
    }

    fn names(dir: &std::path::Path) -> Vec<String> {
        let s = Store::open(dir.into());
        let mut v: Vec<String> = s.people().map(|p| p.name.to_string()).collect();
        v.sort();
        v
    }

    #[test]
    fn an_older_state_is_never_written_over_a_newer_one() {
        let (mut s, dir) = phone("older");
        arrives(&mut s, "Ada");
        let old = s.draft(Changed::Both);
        arrives(&mut s, "Bea");
        s.data.prefs.insert("x".into(), "new".into());
        assert!(s.save_all());
        assert!(old.write(), "what it had to save is there");
        assert_eq!(names(&dir), ["Ada", "Bea"]);
        assert_eq!(Store::open(dir.clone()).data.prefs["x"], "new");
        // the shell saves data.json only: the sync's cards.json is still wanted
        arrives(&mut s, "Cleo");
        let first = s.draft(Changed::Cards);
        assert!(first.write());
        s.data.prefs.insert("x".into(), "newer".into());
        let old = s.draft(Changed::Data);
        s.data.prefs.insert("x".into(), "newest".into());
        assert!(s.save() && old.write());
        assert_eq!((names(&dir).len(), Store::open(dir.clone()).data.prefs["x"].as_str()), (3, "newest"));
        let _ = fs::remove_dir_all(dir);
    }

    /// The sync writes on its thread while the shell saves on the interface
    /// thread. When the write of a state ends, each file has that state or a
    /// newer one, whoever came first
    #[test]
    fn two_threads_never_put_an_older_state_back() {
        let (mut s, dir) = phone("threads");
        let held = |dir: &std::path::Path| {
            let read = |n: &str| serde_json::from_slice::<serde_json::Value>(&fs::read(dir.join(n)).unwrap()).unwrap();
            let state = read("data.json")["prefs"]["state"].as_str().map_or(0, |n| n.parse().unwrap());
            (read("cards.json")["contacts"].as_array().unwrap().len(), state)
        };
        let mut next = |n: usize| {
            arrives(&mut s, &format!("n{n}"));
            s.data.prefs.insert("state".into(), n.to_string());
            s.draft(Changed::Both)
        };
        for n in (1..100).step_by(2) {
            let (old, new) = (next(n), next(n + 1));
            let start = std::sync::Barrier::new(2);
            // both at once, then one of them later, a little more each time:
            // during and after the other's write
            let late = std::time::Duration::from_micros((n as u64).saturating_sub(40) * 40);
            let write = |draft: Draft, n: usize, waits: bool| {
                start.wait();
                if waits {
                    std::thread::sleep(late);
                }
                assert!(draft.write());
                let (cards, data) = held(&dir);
                assert!(cards >= n && data >= n, "wrote {n}, there is {cards} and {data}");
            };
            std::thread::scope(|t| {
                t.spawn(|| write(old, n, n % 4 == 1));
                write(new, n + 1, n % 4 == 3);
            });
            assert_eq!(held(&dir), (n + 1, n + 1));
        }
        let _ = fs::remove_dir_all(dir);
    }

    /// The server has a new contact now, and a message comes in before the
    /// sync wrote that down: with data.json alone the contact would be in no
    /// file when the phone stops there
    #[test]
    fn a_contact_on_its_way_is_always_in_a_file() {
        let (mut s, dir) = phone("way");
        s.save_person(0, "a1/b1", ada()).unwrap();
        assert!(s.save());
        let seq = s.data.card_changes[0].seq;
        s.card_sent(seq);
        assert!(s.save());
        s.card_done(seq, "e", &ada().shown());
        let late = s.draft(Changed::Both);
        assert!(s.save());
        assert_eq!(names(&dir), ["Ada"]);
        drop(late);
        assert_eq!(names(&dir), ["Ada"]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_cards_file_that_cannot_be_written() {
        let (mut s, dir) = phone("full");
        fs::create_dir_all(dir.join("cards.json.tmp")).unwrap();
        s.save_person(0, "a1/b1", ada()).unwrap();
        let seq = s.data.card_changes[0].seq;
        s.card_sent(seq);
        assert!(s.save());
        s.card_done(seq, "e", &ada().shown());
        assert!(!s.draft(Changed::Both).write());
        assert_eq!(names(&dir), ["Ada"], "data.json was not touched");
        assert!(!s.draft(Changed::Data).write(), "the sync does not go on without it");
        // the rest of the phone does
        s.data.prefs.insert("x".into(), "note".into());
        assert!(s.save());
        assert_eq!(Store::open(dir.clone()).data.prefs["x"], "note");
        fs::remove_dir(dir.join("cards.json.tmp")).unwrap();
        assert!(s.save(), "and cards.json comes with the next one");
        assert_eq!(names(&dir), ["Ada"]);
        let _ = fs::remove_dir_all(dir);
    }
}
