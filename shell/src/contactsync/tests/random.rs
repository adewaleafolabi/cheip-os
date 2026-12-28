//! Random steps on the phone and on the server, with whole syncs between
//! them in which anything can go wrong: answers get lost, the server
//! refuses, is busy or changes a card between two requests, the person goes
//! on typing, the screen goes off, the phone stops and starts from its
//! files. Each contact has a tag as the first word of its name, so nothing
//! can be lost or doubled unseen.

use super::*;
use std::path::PathBuf;

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
}

fn tag(name: &str) -> String {
    name.split(' ').next().unwrap().to_string()
}

struct World {
    r: RefCell<Rng>,
    server: Server<'static>,
    store: RefCell<Store>,
    dir: PathBuf,
    /// looks at the store until the phone stops; negative: it does not
    life: Cell<i32>,
    dead: Cell<bool>,
    screen: Cell<bool>,
    /// nothing goes wrong any more
    calm: Cell<bool>,
    count: Cell<usize>,
    now: Cell<i64>,
    /// made on the phone: there until somebody deletes them
    born: RefCell<BTreeSet<String>>,
    deleted: RefCell<BTreeSet<String>>,
    /// deleted ones that may be back: the server's own change won, or it
    /// refused, or the phone had not heard that it has them
    back: RefCell<BTreeSet<String>>,
    /// what the person typed last and nobody changed since
    typed: RefCell<BTreeMap<String, Shown>>,
    /// the last note somebody else put into a card
    notes: RefCell<BTreeMap<String, String>>,
    toasts: RefCell<Vec<String>>,
}

impl Desk for World {
    fn with<R: Send + 'static>(&self, f: impl FnOnce(&mut Store) -> R + Send + 'static) -> Option<R> {
        if self.dead.get() {
            return None;
        }
        self.life.set(self.life.get() - 1);
        // a step is saved after it, on the sync's own thread: the person or
        // a message can come first
        let between = || {
            if !self.calm.get() && self.r.borrow_mut().one_in(15) {
                match self.below(2) {
                    0 => self.on_the_phone(),
                    _ => drop(self.store.borrow().save()),
                }
            }
        };
        if self.life.get() != 0 {
            let made_on = |s: &Store| s.data.card_changes.iter().map(|c| (c.seq, c.before.clone())).collect::<BTreeMap<_, _>>();
            let had = made_on(&self.store.borrow());
            let r = f(&mut self.store.borrow_mut());
            // a change that is one of another version now: with half of that
            // in the files it would look like somebody else's
            let moved = made_on(&self.store.borrow()).iter().any(|(k, v)| had.get(k).is_some_and(|h| h != v));
            if moved && self.server.converts.get() && !self.calm.get() && self.below(2) == 0 {
                self.dead.set(true);
                STOP.with(|s| s.set(Some(self.below(3))));
            } else {
                between();
            }
            return Some(r);
        }
        // the phone stops: before this step, before its files are written,
        // between them or after them
        self.dead.set(true);
        let what = self.r.borrow_mut().below(4);
        if what == 0 {
            return None;
        }
        let waits = |s: &Store| s.data.card_changes.iter().map(|c| tag(&c.title)).collect::<BTreeSet<_>>();
        let had = waits(&self.store.borrow());
        let r = f(&mut self.store.borrow_mut());
        // what this step had to say is lost with it
        for t in had.difference(&waits(&self.store.borrow())) {
            self.typed.borrow_mut().remove(t);
        }
        between();
        STOP.with(|s| s.set(Some(what - 1)));
        Some(r)
    }
    fn go_on(&self) -> bool {
        if !self.calm.get() && self.r.borrow_mut().one_in(25) {
            self.screen.set(false);
        }
        self.screen.get() && !self.dead.get()
    }
    fn load(&self, _: &str) -> Option<Vec<Item>> {
        None
    }
    fn save(&self, _: &str, _: &[Item]) -> bool {
        false
    }
    fn forget(&self, _: &[String]) {}
    fn show(&self) {}
}

impl Http for World {
    fn send(&self, method: &str, url: &str, headers: &[(&str, &str)], body: &str) -> Result<Resp, String> {
        if self.calm.get() {
            return self.server.send(method, url, headers, body);
        }
        // nothing leaves a phone that stopped
        if self.dead.get() {
            return Err("Connection Failed".into());
        }
        let write = matches!(method, "PUT" | "DELETE");
        let what = self.r.borrow_mut().below(if write { 24 } else { 60 });
        match what {
            0 => return Err("Connection Failed".into()),
            1 | 2 => {
                let _ = self.server.send(method, url, headers, body);
                return Err("Network Error".into());
            }
            3 => return Ok(Resp { status: 503, ..Default::default() }),
            4 | 5 if write => {
                let path = url::Url::parse(url).unwrap().path().to_string();
                let there = self.server.items.borrow().get(&path).map(|x| x.1.clone());
                if let Some((_, s)) = vcard::read(&there.unwrap_or_default()) {
                    self.back.borrow_mut().insert(tag(&s.name));
                }
                return Ok(Resp { status: 403, ..Default::default() });
            }
            6 if write => return Ok(Resp { status: 412, ..Default::default() }),
            // this very card, between the look and the change
            7 | 10 | 11 if write => self.on_the_server(Some(url::Url::parse(url).unwrap().path())),
            7 => self.on_the_server(None),
            // says that it has a new one, and does not
            12 if headers.contains(&("If-None-Match", "*")) && !self.server.items.borrow().contains_key(url::Url::parse(url).unwrap().path()) => return Ok(Resp { status: 201, ..Default::default() }),
            _ => {}
        }
        let r = self.server.send(method, url, headers, body);
        if what == 8 {
            self.on_the_server(None);
        }
        if what == 9 && !self.dead.get() {
            self.on_the_phone();
        }
        r
    }
}

impl World {
    fn new(seed: u64) -> World {
        let shm = PathBuf::from("/dev/shm");
        let dir = if shm.is_dir() { shm } else { std::env::temp_dir() }.join(format!("cheip-contacts-{}-{seed}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = Store::memory(Data::default());
        s.path = Some(dir.join("data.json"));
        s.add_account(account());
        s.save();
        let server = Server::default();
        server.own.set(seed % 3 == 0);
        server.twins.set(seed % 6 == 0);
        server.shy.set(seed % 4 == 1);
        server.tidy.set(seed % 8 == 1);
        server.converts.set(seed % 5 < 2);
        let mut r = Rng(seed * 7919 + 1);
        (0..5).for_each(|_| {
            r.below(9);
        });
        World {
            r: RefCell::new(r),
            server,
            store: RefCell::new(s),
            dir,
            life: Cell::new(-1),
            dead: Cell::new(false),
            screen: Cell::new(true),
            calm: Cell::new(false),
            count: Cell::new(0),
            now: Cell::new(0),
            born: Default::default(),
            deleted: Default::default(),
            back: Default::default(),
            typed: Default::default(),
            notes: Default::default(),
            toasts: Default::default(),
        }
    }

    fn below(&self, n: usize) -> usize {
        self.r.borrow_mut().below(n)
    }

    fn next(&self) -> usize {
        self.count.set(self.count.get() + 1);
        self.count.get()
    }

    fn number(&self) -> String {
        format!("+1 555 {:05}", self.next())
    }

    /// Another version of `had`: name and numbers
    fn change(&self, had: &Shown) -> Edit {
        if self.below(5) == 0 {
            // only the writing of its numbers
            let other = |n: &str| if n.contains(' ') { n.replacen(' ', "", 1) } else { format!("{} {}", &n[..4], &n[4..]) };
            let numbers = had.numbers.iter().enumerate().map(|(i, n)| Wanted { number: other(&n.number), label: n.label.clone(), from: Some(i) }).collect();
            return Edit { name: had.name.clone(), numbers };
        }
        let mut e = Edit { name: format!("{} v{}", tag(&had.name), self.next()), numbers: Vec::new() };
        for (i, n) in had.numbers.iter().enumerate() {
            match self.below(4) {
                0 => {}
                1 => e.numbers.push(Wanted { number: self.number(), label: n.label.clone(), from: Some(i) }),
                _ => e.numbers.push(Wanted { number: n.number.clone(), label: n.label.clone(), from: Some(i) }),
            }
        }
        if e.numbers.is_empty() || self.below(3) == 0 {
            e.numbers.push(Wanted { number: self.number(), label: "work".into(), from: None });
        }
        e
    }

    /// What was told before is not about this
    fn type_in(&self, t: String, s: Shown) {
        self.toasts.borrow_mut().retain(|x| !x.contains(&format!("“{t} ")));
        self.typed.borrow_mut().insert(t, s);
    }

    fn on_the_phone(&self) {
        let what = self.below(6);
        let mut s = self.store.borrow_mut();
        let book = s.data.books.first().map(|b| b.id.clone()).filter(|_| self.below(3) > 0).unwrap_or_default();
        if what < 2 {
            let e = Edit { name: format!("P{} v0", self.next()), numbers: vec![Wanted { number: self.number(), label: "mobile".into(), from: None }] };
            s.save_person(0, &book, e.clone()).unwrap();
            self.born.borrow_mut().insert(tag(&e.name));
            self.type_in(tag(&e.name), e.shown());
        } else {
            let all: Vec<(i64, Shown)> = s.people().map(|p| (p.id, Shown { name: p.name.into(), numbers: p.numbers.to_vec() })).collect();
            let Some((id, had)) = all.get(self.below(all.len())) else { return };
            let t = tag(&had.name);
            if what == 2 {
                s.remove_person(*id);
                self.typed.borrow_mut().remove(&t);
                self.deleted.borrow_mut().insert(t);
            } else {
                let e = self.change(had);
                s.save_person(*id, &book, e.clone()).unwrap();
                self.type_in(t.clone(), e.shown());
                // typed back to what the server has: nothing waits, and when
                // it is deleted there nobody has to be told
                if s.cards.contacts.iter().any(|c| c.id == *id) && !s.data.card_changes.iter().any(|c| c.contact == *id) {
                    self.typed.borrow_mut().remove(&t);
                }
            }
        }
        s.save();
    }

    /// Another app writes a name that such a server gives differently in its
    /// lists
    fn odd(&self, raw: &str) -> String {
        let odd = |l: &str| self.server.converts.get() && l.starts_with("FN:") && !l.contains(r"\:");
        raw.split_inclusive("\r\n").map(|l| if odd(l) { l.replace("\r\n", "\\: x\r\n") } else { l.into() }).collect()
    }

    fn on_the_server(&self, at: Option<&str>) {
        let pick = self.below(self.server.items.borrow().len());
        let card = self.server.items.borrow().iter().enumerate().find(|(i, (p, _))| at.map_or(*i == pick, |a| a == *p)).map(|x| x.1).map(|(p, (_, raw))| (p.clone(), raw.clone()));
        let what = self.below(5);
        let Some((path, raw)) = card.filter(|_| what > 0) else {
            let n = self.next();
            let raw = text(&format!("s{n}"), &format!("S{n} v0"), &[&self.number(), &self.number()]);
            self.server.set(&path(&format!("s{n}")), &self.odd(&raw));
            return;
        };
        let had = vcard::read(&raw).unwrap().1;
        let t = tag(&had.name);
        match what {
            1 => {
                self.server.drop_card(&path);
                // the phone can still think that it was never there
                if self.store.borrow().data.card_changes.iter().any(|c| c.is_new && tag(&c.title) == t) {
                    self.back.borrow_mut().insert(t.clone());
                }
                self.typed.borrow_mut().remove(&t);
                self.notes.borrow_mut().remove(&t);
                self.deleted.borrow_mut().insert(t);
            }
            2 => {
                // what the phone does not show
                let note = format!("X-LAST:{}", self.next());
                let rest: String = raw.split_inclusive('\n').filter(|l| !l.starts_with("X-LAST")).collect();
                self.server.set(&path, &rest.replace("END:VCARD", &format!("{note}\r\nEND:VCARD")));
                // a card that reads differently in a list: with another
                // etag the phone cannot know that this is all
                if raw.contains(r"\:") {
                    self.back.borrow_mut().insert(t.clone());
                }
                self.notes.borrow_mut().insert(t, note);
            }
            _ => {
                let e = self.change(&had);
                self.server.set(&path, &self.odd(&vcard::patch(&raw, &had, &e).unwrap()));
                self.typed.borrow_mut().remove(&t);
                self.back.borrow_mut().insert(t);
            }
        }
    }

    fn sync(&self) -> Outcome {
        self.now.set(self.now.get() + 1000);
        self.screen.set(true);
        if !self.calm.get() && self.below(3) == 0 {
            self.life.set(1 + self.below(25) as i32);
        }
        let o = run_guarded(self, self, "a1", self.now.get());
        self.toasts.borrow_mut().extend(o.toasts.clone());
        assert_ne!(o.error.as_deref(), Some("Something in this account could not be read"), "a panic");
        self.life.set(-1);
        STOP.with(|s| s.set(None));
        if self.dead.replace(false) || (!self.calm.get() && self.below(8) == 0) {
            *self.store.borrow_mut() = Store::open(self.dir.clone());
        }
        o
    }

    fn check(&self, step: &str) {
        let s = self.store.borrow();
        let mut here = BTreeSet::new();
        for p in s.people() {
            assert!(here.insert(tag(p.name)), "{step}: {} is there twice", p.name);
        }
        for t in self.born.borrow().difference(&self.deleted.borrow()) {
            assert!(here.contains(t), "{step}: {t} is lost");
        }
    }

    /// Phone and server have the same, and everything that nobody deleted
    fn check_end(&self, step: &str) {
        self.check(step);
        let s = self.store.borrow();
        assert_eq!(s.data.card_changes, [], "{step}");
        let phone: BTreeMap<String, Copyless> = s.cards.contacts.iter().map(|c| (c.href[HOST.len()..].to_string(), (c.etag.clone(), Shown { name: c.name.clone(), numbers: c.numbers.clone() }))).collect();
        let items = self.server.items.borrow();
        let server: BTreeMap<String, Copyless> = items.iter().map(|(p, (e, raw))| (p.clone(), (e.clone(), vcard::read(raw).unwrap().1))).collect();
        let plain = |m: BTreeMap<String, Copyless>| -> BTreeMap<String, Copyless> { m.into_iter().map(|(p, (e, s))| (p, (e, Shown { name: plain(&s.name), ..s }))).collect() };
        assert_eq!(plain(phone), plain(server), "{step}");

        let people: BTreeMap<String, Shown> = s.people().map(|p| (tag(p.name), Shown { name: p.name.into(), numbers: p.numbers.to_vec() })).collect();
        let (deleted, back, toasts) = (self.deleted.borrow(), self.back.borrow(), self.toasts.borrow());
        for n in 1..=self.count.get() {
            let t = format!("S{n}");
            let made = self.server.log.borrow().contains(&path(&format!("s{n}")));
            assert!(!made || people.contains_key(&t) || deleted.contains(&t), "{step}: {t} is lost");
        }
        for t in deleted.difference(&back) {
            assert!(!people.contains_key(t), "{step}: {t} was deleted and is back");
        }
        // what the person typed is there, or they were told
        for (t, want) in self.typed.borrow().iter() {
            let told = toasts.iter().any(|x| x.contains(&format!("“{t} ")));
            assert!(people.get(t).is_some_and(|s| tidy(s) == tidy(want)) || told, "{step}: {t} should be {want:?}, is {:?}", people.get(t));
        }
        // that somebody else changed it is only said when somebody did
        for x in toasts.iter().filter(|x| x.contains("was changed on the server")) {
            assert!(back.iter().any(|t| x.contains(&format!("“{t} "))), "{step}: {x}");
        }
        // and no edit took away what the phone does not show
        for (_, raw) in items.values() {
            let t = tag(&vcard::read(raw).unwrap().1.name);
            assert!(self.notes.borrow().get(&t).is_none_or(|n| raw.contains(n.as_str())), "{step}: the note of {t}");
            assert!(!t.starts_with('S') || raw.contains("X-NOTE:keep me"));
            assert!(!raw.contains(r"\\:"), "{step}: a list's way of writing went up: {raw}");
        }
    }
}

/// As the card itself and the list both read
fn plain(name: &str) -> String {
    name.replace('\\', "")
}

type Copyless = (String, Shown);

/// Some servers write numbers in their own way
fn tidy(s: &Shown) -> Shown {
    let mut s = s.clone();
    s.name = plain(&s.name);
    s.numbers.iter_mut().for_each(|n| n.number.retain(|c| c != ' '));
    s
}

fn run(seeds: std::ops::Range<u64>) {
    for seed in seeds {
        let w = World::new(seed);
        for n in 0..40 {
            let what = match w.below(10) {
                0..=2 => (w.on_the_phone(), "phone").1,
                3 | 4 => (w.on_the_server(None), "server").1,
                _ => (drop(w.sync()), "sync").1,
            };
            w.check(&format!("seed {seed}, step {n}, {what}"));
        }
        w.calm.set(true);
        w.sync();
        // a list of changes does not tell that a new card of ours, kept
        // under an address the phone never saw, was deleted since: a whole
        // list does
        // (the first list of books can be lost with a stop: then it is not b1)
        let books: Vec<String> = w.store.borrow().data.books.iter().map(|b| b.id.clone()).collect();
        books.iter().for_each(|b| w.store.borrow_mut().compare_all(b));
        for _ in 0..4 {
            w.sync();
        }
        let o = w.sync();
        assert_eq!((o.toasts, o.error, o.next), (vec![], None, Pause::None), "seed {seed}");
        w.check_end(&format!("seed {seed}, the end"));
        let _ = std::fs::remove_dir_all(&w.dir);
    }
}

#[test]
fn phone_and_server_end_up_the_same() {
    run(0..100);
}

/// The same for long: `cargo test ... contactsync -- --ignored many_seeds`
#[test]
#[ignore]
fn many_seeds() {
    run(100..10_000);
}
