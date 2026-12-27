//! Random steps on the phone, on the server and between them, with answers
//! that get lost and a phone that stops at any moment. Each contact has a
//! tag as the first word of its name, and each number says which number it
//! once was, so nothing can be lost, doubled or mixed up unseen.

use super::*;
use std::collections::BTreeMap;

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

/// "+1 555 LLLL RR": number LLLL, changed RR times
fn line(number: &str) -> &str {
    &number[7..11]
}

struct Run {
    r: Rng,
    s: Store,
    /// href → etag, text
    server: BTreeMap<String, (String, String)>,
    /// What the phone has to show, by tag
    want: BTreeMap<String, (i64, Shown)>,
    /// the same before the step under way
    was: BTreeMap<String, (i64, Shown)>,
    /// nothing goes wrong any more
    calm: bool,
    /// the server keeps new cards under addresses of its own, now and then
    renames: bool,
    /// every address the server ever had a card at
    had: HashSet<String>,
    /// cards the server answers 503 for, and for how many more downloads
    bad: BTreeMap<String, usize>,
    /// the two files as last written
    data: String,
    cards: Option<Vec<u8>>,
    /// the highest id seen
    top: i64,
    count: usize,
}

impl Run {
    fn new(seed: u64) -> Run {
        let s = with_book();
        let mut r = Run { r: Rng(seed * 7919 + 1), data: data(&s), cards: s.cards_text(), s, server: BTreeMap::new(), want: BTreeMap::new(), was: BTreeMap::new(), calm: false, renames: seed % 3 == 0, had: HashSet::new(), bad: BTreeMap::new(), top: 0, count: 0 };
        for _ in 0..5 {
            r.r.below(9);
        }
        r
    }

    fn next(&mut self) -> usize {
        self.count += 1;
        self.count
    }

    fn number(&mut self) -> String {
        format!("+1 555 {:04} 00", self.next())
    }

    /// Numbers kept, changed, left out and added
    fn change(&mut self, had: &Shown) -> Edit {
        let mut e = Edit { name: format!("{} v{}", tag(&had.name), self.next()), numbers: Vec::new() };
        for (i, n) in had.numbers.iter().enumerate() {
            let number = match self.r.below(4) {
                0 => continue,
                1 => format!("{} {:02}", &n.number[..11], n.number[12..].parse::<usize>().unwrap() + 1),
                _ => n.number.clone(),
            };
            e.numbers.push(Wanted { number, label: n.label.clone(), from: Some(i) });
        }
        if e.numbers.is_empty() || self.r.one_in(3) {
            e.numbers.push(Wanted { number: self.number(), label: "work".into(), from: None });
        }
        e
    }

    fn save_data(&mut self) {
        self.data = data(&self.s);
    }

    /// The phone stops now and starts again
    fn restart(&mut self) {
        self.s = restart(&self.data, self.cards.clone());
    }

    fn book(&self) -> String {
        self.s.data.books[0].id.clone()
    }

    /// A step of the sync is saved, cards.json first; now and then the phone
    /// stops in between
    fn save_both(&mut self) {
        self.cards = self.s.cards_text();
        if self.calm || !self.r.one_in(5) {
            return self.save_data();
        }
        self.restart();
        // each contact is as before the step or as after it, and one that
        // is there before and after is there now
        let tags: HashSet<String> = self.was.keys().chain(self.want.keys()).cloned().collect();
        for t in tags {
            let (was, will) = (self.was.get(&t).cloned(), self.want.remove(&t));
            let now = self.s.people().find(|p| tag(p.name) == t).map(|p| (p.id, Shown { name: p.name.into(), numbers: p.numbers.to_vec() }));
            // or as the change that waits again wants it, when cards.json was
            // lost and the contact comes back in this step
            let waits = self.s.data.card_changes.iter().find(|c| tag(&c.title) == t && !c.is_delete()).map(|c| (c.contact, c.after.shown()));
            assert!(now == was || now == will || (was.is_none() && now == waits), "{t}: {was:?}, then {will:?}, is {now:?}");
            self.want.extend(now.map(|n| (t, n)));
        }
    }

    fn read(&self, href: &str) -> Option<Shown> {
        self.server.get(href).map(|(_, raw)| vcard::read(raw).unwrap().1)
    }

    fn put(&mut self, href: &str, raw: String) -> String {
        let etag = format!("e{}", self.next());
        self.had.insert(href.into());
        self.server.insert(href.into(), (etag.clone(), raw));
        etag
    }

    fn pick(&mut self) -> Option<(String, i64, Shown)> {
        let i = self.r.below(self.want.len());
        self.want.iter().nth(i).map(|(t, (id, s))| (t.clone(), *id, s.clone()))
    }

    fn on_the_phone(&mut self) {
        let what = self.r.below(6);
        if what < 2 {
            let book = if self.r.one_in(2) { self.book() } else { String::new() };
            let name = format!("P{} v0", self.next());
            let e = new(&name, &self.number());
            let id = self.s.save_person(0, &book, e.clone()).unwrap();
            assert!(id > self.top, "an id given twice");
            self.want.insert(tag(&name), (id, e.shown()));
        } else if let Some((t, id, had)) = self.pick() {
            match what {
                2 => {
                    self.s.remove_person(id);
                    self.want.remove(&t);
                }
                3 => {
                    self.s.toggle_favorite(id);
                    self.cards = self.s.cards_text();
                }
                _ => {
                    let e = self.change(&had);
                    let book = if self.r.one_in(2) { self.book() } else { String::new() };
                    assert_eq!(self.s.save_person(id, &book, e.clone()), Some(id));
                    self.want.insert(t, (id, e.shown()));
                }
            }
        }
        self.save_data();
    }

    fn on_the_server(&mut self) {
        let i = self.r.below(self.server.len());
        let href = self.server.keys().nth(i).cloned();
        match (self.r.below(3), href) {
            (0, Some(h)) => {
                self.server.remove(&h);
            }
            (1, Some(h)) => {
                let had = self.read(&h).unwrap();
                let e = self.change(&had);
                let raw = vcard::patch(&self.server[&h].1, &had, &e).unwrap();
                self.put(&h, raw);
            }
            _ => {
                let n = self.next();
                let shown = shown(&format!("S{n} v0"), &[&self.number(), &self.number()]);
                self.put(&format!("{HOME}s{n}.vcf"), vcard::write_card(&format!("s{n}"), &shown));
            }
        }
    }

    /// The server's copy of `href` is what the phone shows from here on
    fn follow(&mut self, id: i64, t: &str, href: &str) {
        match self.read(href) {
            Some(s) => self.want.insert(t.into(), (id, s)),
            None => self.want.remove(t),
        };
    }

    /// One change up, as the sync does it
    fn send(&mut self, seq: i64) {
        self.was = self.want.clone();
        let calm = self.calm;
        let c = self.s.data.card_changes.iter().find(|c| c.seq == seq).unwrap().clone();
        let t = tag(&c.title);
        self.s.card_sent(seq);
        self.save_data();
        let there = self.read(&c.href);
        if c.is_new && there.is_none() && self.server.values().any(|(_, raw)| vcard::read(raw).unwrap().0 == c.uid) {
            // it is there under another address: the server takes no second
            // one, and the next download says where
            return;
        }
        if !calm && self.r.one_in(5) && !(c.is_new && there.is_some()) {
            // a refusal: a new one is the phone's, else the server's counts,
            // as far as the phone knows it
            let went_on = self.r.one_in(3) && self.go_on(&t);
            assert_eq!(self.s.card_refused(seq), !went_on, "{t} {c:?} {:?}", self.want.get(&t));
            if !went_on && !c.is_new {
                self.follow_phone(c.contact, &t);
            }
            self.save_both();
            return;
        }
        let (etag, got) = match there {
            None if c.is_new => {
                let got = c.after.shown();
                let href = if self.renames && self.r.one_in(2) { format!("{HOME}own{}.vcf", self.next()) } else { c.href.clone() };
                (self.put(&href, vcard::write_card(&c.uid, &got)), got)
            }
            None => {
                let elsewhere = self.server.values().any(|(_, raw)| vcard::read(raw).unwrap().0 == c.uid);
                let gone = self.s.card_gone(seq);
                assert!(!gone || !elsewhere, "{t} is there under another address");
                if gone {
                    self.want.remove(&t);
                }
                self.save_both();
                return;
            }
            Some(now) if !c.is_delete() && now == c.after.shown() => (self.server[&c.href].0.clone(), now),
            Some(now) => match c.edit_for(&now) {
                None => {
                    let (etag, raw) = self.server[&c.href].clone();
                    self.s.take_cards(&c.book, &fetched(vec![(c.href.clone(), etag, raw)]));
                    self.s.card_refused(seq);
                    self.follow(c.contact, &t, &c.href);
                    self.save_both();
                    return;
                }
                Some(_) if c.is_delete() => {
                    self.server.remove(&c.href);
                    (String::new(), Shown::default())
                }
                Some(e) => {
                    for w in &e.numbers {
                        let was = now.numbers.iter().position(|n| line(&n.number) == line(&w.number));
                        assert_eq!(w.from, was, "{} is not what it was: {now:?} {c:?}", w.number);
                    }
                    let raw = vcard::patch(&self.server[&c.href].1, &now, &e).expect("a change that fits");
                    (self.put(&c.href, raw), e.shown())
                }
            },
        };
        if !calm && self.r.one_in(4) {
            // the answer is lost, and maybe the phone stops too
            if self.r.one_in(2) {
                self.restart();
            }
            return;
        }
        // cards.json was lost: this brings the contact back
        let back = !c.is_delete() && !self.want.contains_key(&t);
        if !calm && self.r.one_in(4) {
            self.go_on(&t);
        }
        self.s.card_done(seq, &etag, &got);
        if back {
            self.want.insert(t, (c.contact, got));
        }
        self.save_both();
    }

    /// The person changes the contact while the request is under way. False
    /// when it is not there to be changed
    fn go_on(&mut self, t: &str) -> bool {
        let Some((id, had)) = self.want.get(t).cloned() else { return false };
        if self.r.one_in(4) {
            self.s.remove_person(id);
            self.want.remove(t);
        } else {
            let e = self.change(&had);
            self.s.save_person(id, "", e.clone());
            self.want.insert(t.into(), (id, e.shown()));
        }
        self.save_data();
        self.was = self.want.clone();
        true
    }

    /// After a refusal the phone shows the server's version, as far as it
    /// knows it: whether that is the last one, the next sync says
    fn follow_phone(&mut self, id: i64, t: &str) {
        match self.s.person(id) {
            Some(p) => {
                assert_eq!(tag(p.name), t);
                self.want.insert(t.into(), (id, Shown { name: p.name.into(), numbers: p.numbers.to_vec() }));
            }
            // cards.json was lost before
            None => {
                self.want.remove(t);
            }
        }
    }

    fn up(&mut self) {
        let seqs: Vec<i64> = self.s.data.card_changes.iter().map(|c| c.seq).collect();
        for q in seqs {
            if self.s.data.card_changes.iter().any(|c| c.seq == q) {
                self.send(q);
            }
        }
    }

    /// A download as `sync_book` gives it: cards in groups, then the end
    /// with the tokens and all that is gone. It can be told to stop after any
    /// group, or fail without an end. With a token only what changed: no word
    /// of an address where the server never had anything
    fn down(&mut self) {
        let book = self.book();
        let (ctag, token) = tokens(&self.s, &book);
        let known: BTreeMap<String, String> = self.s.cards.contacts.iter().map(|c| (c.href.clone(), c.etag.clone())).collect();
        let mut new: Vec<_> = self.server.iter().filter(|(h, (e, _))| known.get(*h) != Some(e)).map(|(h, (e, raw))| (h.clone(), e.clone(), raw.clone())).collect();
        let gone: Vec<String> = known.keys().filter(|h| !self.server.contains_key(*h) && (token.is_empty() || self.had.contains(*h))).cloned().collect();
        // a card that is in trouble for some rounds
        if self.calm {
            self.bad.clear();
        } else if self.bad.is_empty() && !new.is_empty() && self.r.one_in(4) {
            let i = self.r.below(new.len());
            self.bad.insert(new[i].0.clone(), 1 + self.r.below(4));
        }
        let all = new.len();
        new.retain(|(h, ..)| !self.bad.contains_key(h));
        let mut complete = new.len() == all;
        self.bad.retain(|_, n| {
            *n -= 1;
            *n > 0
        });
        let mut groups: Vec<SyncOut> = new.chunks(2).map(|g| fetched(g.to_vec())).collect();
        // what is gone comes first, or only in the end
        if !gone.is_empty() && self.r.one_in(2) {
            match groups.first_mut() {
                Some(g) => g.removed = gone.clone(),
                None => groups.push(SyncOut { removed: gone.clone(), ..Default::default() }),
            }
        }
        for g in groups {
            self.take(&book, &g);
            if !self.calm && self.r.one_in(6) {
                if self.r.one_in(2) {
                    return;
                }
                complete = false;
                break;
            }
        }
        let sync_token = if complete { format!("t{}", self.count) } else { token.clone() };
        let end = SyncOut { removed: gone, sync_token, complete, ..Default::default() };
        self.take(&book, &end);
        self.was = self.want.clone();
        self.s.set_book_state(&book, (&ctag, &token), &end);
        self.save_both();
    }

    fn take(&mut self, book: &str, g: &SyncOut) {
        self.was = self.want.clone();
        let puts: HashSet<i64> = self.s.data.card_changes.iter().map(|c| c.contact).collect();
        // the server may have a new one of ours at another address
        let sure = |c: &&BookContact| g.complete || !c.unseen;
        let gone: Vec<i64> = self.s.cards.contacts.iter().filter(|c| g.removed.contains(&c.href) && !puts.contains(&c.id)).filter(sure).map(|c| c.id).collect();
        self.want.retain(|_, (id, _)| !gone.contains(id));
        self.s.take_cards(book, g);
        for (h, _, raw) in &g.fetched {
            let id = self.s.cards.contacts.iter().find(|c| c.href == *h).unwrap().id;
            let s = match self.s.data.card_changes.iter().find(|c| c.contact == id) {
                Some(c) if c.is_delete() => continue,
                Some(c) => c.after.shown(),
                None => vcard::read(raw).unwrap().1,
            };
            if let Some((was, _)) = self.want.insert(tag(&s.name), (id, s)) {
                assert_eq!(was, id, "another id for a contact that was here");
            }
        }
        self.save_both();
    }

    /// What the account's server has is not on the phone for now, or never
    /// again
    fn only_own(&mut self) {
        let own: HashSet<i64> = self.s.data.contacts.iter().map(|c| c.id).collect();
        self.want.retain(|_, (id, _)| own.contains(id));
    }

    fn trouble(&mut self) {
        match self.r.below(8) {
            0 => {
                self.cards = None;
                self.restart();
                self.only_own();
                // ids that only the lost file knew of are in use nowhere
                self.top = self.s.data.last_contact;
            }
            1 => {
                self.only_own();
                let account = self.s.data.accounts[0].id.clone();
                let _ = self.s.remove_account(&account);
                self.save_data();
                // with or without the other file
                if self.r.one_in(2) {
                    self.cards = self.s.cards_text();
                }
                self.restart();
                self.check("account removed");
                // another account, on another server
                self.server.clear();
                self.bad.clear();
                let id = self.s.add_account(Account { contacts: true, ..Default::default() });
                self.s.set_books(&id, &[remote(HOME, "Home", true)]);
                self.cards = self.s.cards_text();
                self.save_data();
            }
            _ => self.restart(),
        }
    }

    fn check(&mut self, step: &str) {
        let mut shows = BTreeMap::new();
        for p in self.s.people() {
            let s = Shown { name: p.name.into(), numbers: p.numbers.to_vec() };
            assert!(shows.insert(tag(p.name), (p.id, s)).is_none(), "{step}: {} is there twice", p.name);
        }
        assert_eq!(shows, self.want, "{step}");
        let changes = &self.s.data.card_changes;
        assert_eq!(changes.iter().map(|c| c.contact).collect::<HashSet<_>>().len(), changes.len(), "{step}: two changes for one contact");
        assert_eq!(changes.iter().map(|c| c.seq).collect::<HashSet<_>>().len(), changes.len());
        let all: Vec<i64> = self.s.data.contacts.iter().map(|c| c.id).chain(self.s.cards.contacts.iter().map(|c| c.id)).collect();
        assert_eq!(all.iter().collect::<HashSet<_>>().len(), all.len(), "{step}: an id used twice");
        self.top = all.into_iter().chain([self.top]).max().unwrap();
    }
}

#[test]
fn nothing_is_lost_or_doubled() {
    for seed in 0..150 {
        let mut r = Run::new(seed);
        for n in 0..60 {
            let what = match r.r.below(10) {
                0..=3 => (r.on_the_phone(), "phone").1,
                4 | 5 => (r.on_the_server(), "server").1,
                6 | 7 => (r.up(), "up").1,
                8 => (r.down(), "down").1,
                _ => (r.trouble(), "trouble").1,
            };
            r.check(&format!("seed {seed}, step {n}, {what}"));
        }
        // and in the end both sides have the same
        r.calm = true;
        // changes alone do not tell that a new card of ours, kept under an
        // address we never saw, was deleted since: a whole list does
        let book = r.book();
        r.s.compare_all(&book);
        for _ in 0..3 {
            r.up();
            r.down();
        }
        r.check(&format!("seed {seed}, the end"));
        assert!(r.s.data.card_changes.is_empty());
        let phone: BTreeMap<&str, (&str, Shown)> = r.s.cards.contacts.iter().map(|c| (c.href.as_str(), (c.etag.as_str(), c.shown()))).collect();
        let server: BTreeMap<&str, (&str, Shown)> = r.server.iter().map(|(h, (e, raw))| (h.as_str(), (e.as_str(), vcard::read(raw).unwrap().1))).collect();
        assert_eq!(phone, server, "seed {seed}");
    }
}
