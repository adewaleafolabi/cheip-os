use super::*;
use crate::store::{Account, Data};
use serde_json::{from_str, to_string};

mod random;

const HOME: &str = "https://dav.example.org/ada/home/";
const WORK: &str = "https://dav.example.org/ada/work/";

fn remote(href: &str, name: &str, writable: bool) -> RemoteCal {
    RemoteCal { href: href.into(), name: name.into(), ctag: "server".into(), sync_token: "server".into(), writable, ..Default::default() }
}

/// An account with one address book, "a1/b1"
fn with_book() -> Store {
    let mut s = Store::memory(Data::default());
    s.add_account(Account { user: "ada".into(), contacts: true, ..Default::default() });
    s.set_books("a1", &[remote(HOME, "Home", true)]);
    assert_eq!(s.data.books[0].id, "a1/b1");
    s
}

fn num(n: &str) -> PhoneNumber {
    PhoneNumber::new(n, "mobile")
}

fn shown(name: &str, numbers: &[&str]) -> Shown {
    Shown { name: name.into(), numbers: numbers.iter().map(|n| num(n)).collect() }
}

/// The numbers with the place each has now
fn edit(name: &str, numbers: &[(&str, Option<usize>)]) -> Edit {
    Edit { name: name.into(), numbers: numbers.iter().map(|(n, from)| Wanted { number: n.to_string(), label: "mobile".into(), from: *from }).collect() }
}

fn new(name: &str, number: &str) -> Edit {
    edit(name, &[(number, None)])
}

fn card(n: &str, name: &str, numbers: &[&str]) -> (String, String, String) {
    (format!("{HOME}{n}.vcf"), format!("e-{name}"), vcard::write_card(&format!("uid-{n}"), &shown(name, numbers)))
}

fn fetched(cards: Vec<(String, String, String)>) -> SyncOut {
    SyncOut { fetched: cards, ..Default::default() }
}

fn removed(hrefs: &[&str]) -> SyncOut {
    SyncOut { removed: hrefs.iter().map(|h| h.to_string()).collect(), ..Default::default() }
}

fn tokens(s: &Store, book: &str) -> (String, String) {
    let b = s.data.books.iter().find(|b| b.id == book).unwrap();
    (b.ctag.clone(), b.sync_token.clone())
}

/// A sync of the book ends: complete, with these tokens
fn synced(s: &mut Store, book: &str) {
    let (c, t) = tokens(s, book);
    s.set_book_state(book, (&c, &t), &SyncOut { ctag: "g".into(), sync_token: "t".into(), complete: true, ..Default::default() });
}

/// The phone stops and starts again, with these two files
fn restart(data: &str, cards: Option<Vec<u8>>) -> Store {
    let mut s = Store::memory(Data::default());
    s.data = from_str(data).unwrap();
    s.settle_cards(cards.as_deref());
    s
}

fn data(s: &Store) -> String {
    to_string(&s.data).unwrap()
}

fn again(s: &Store) -> Store {
    restart(&data(s), s.cards_text())
}

fn names(s: &Store) -> Vec<&str> {
    let mut v: Vec<&str> = s.people().map(|p| p.name).collect();
    v.sort();
    v
}

fn id(s: &Store, name: &str) -> i64 {
    let v: Vec<i64> = s.people().filter(|p| p.name == name).map(|p| p.id).collect();
    assert_eq!(v.len(), 1, "{name} once in {:?}", names(s));
    v[0]
}

fn seq(s: &Store) -> i64 {
    assert_eq!(s.data.card_changes.len(), 1);
    s.data.card_changes[0].seq
}

fn froms(e: &Edit) -> Vec<Option<usize>> {
    e.numbers.iter().map(|n| n.from).collect()
}

#[test]
fn old_contacts_get_ids() {
    let s = restart(r#"{"contacts":[{"name":"Ada","number":"1"},{"name":"Bea","number":"2","favorite":true}]}"#, None);
    let (a, b) = (id(&s, "Ada"), id(&s, "Bea"));
    assert!(a > 0 && b > 0 && a != b);
    let mut s = again(&s);
    assert_eq!((id(&s, "Ada"), id(&s, "Bea")), (a, b));
    assert!(s.person(b).unwrap().favorite);
    // not given again, also over a restart
    s.remove_person(a);
    s.remove_person(b);
    assert!(again(&s).save_person(0, "", new("Cleo", "3")).unwrap() > a.max(b));
}

#[test]
fn an_older_version_keeps_what_is_not_sent() {
    #[derive(Deserialize)]
    struct OldContact {
        name: String,
        number: String,
    }
    #[derive(Deserialize)]
    struct OldData {
        contacts: Vec<OldContact>,
    }
    let mut s = with_book();
    s.take_cards("a1/b1", &fetched(vec![card("x", "Theirs", &["9"])]));
    s.save_person(0, "a1/b1", new("New", "1"));
    s.save_person(0, "", new("Own", "2"));
    let old: OldData = from_str(&data(&s)).unwrap();
    assert_eq!(old.contacts.iter().map(|c| (c.name.as_str(), c.number.as_str())).collect::<Vec<_>>(), [("New", "1"), ("Own", "2")]);
}

#[test]
fn a_shared_number_stays_with_both() {
    let mut s = with_book();
    s.take_cards("a1/b1", &fetched(vec![card("x", "Theirs", &["1", "2"])]));
    let own = s.save_person(0, "", new("Own", "1")).unwrap();
    s.save_person(own, "", edit("Own", &[("1", Some(0)), ("2", None)]));
    assert_eq!(s.person(own).unwrap().numbers.len(), 2);
    assert_eq!(s.person(id(&s, "Theirs")).unwrap().numbers.len(), 2);
    assert!(s.data.card_changes.is_empty());
}

#[test]
fn names_of_many_numbers_are_those_of_who() {
    let mut s = with_book();
    s.take_cards("a1/b1", &fetched(vec![card("x", "Bea", &["+39 333 1234567", "1"]), card("y", "ada", &["333 1234567", "2"]), card("z", "Cleo", &["2"])]));
    s.save_person(0, "", new("Zoe", "1"));
    s.save_person(0, "", new("Bank", "INFO"));
    let asked = ["333-1234567", "0039 333 1234567", "1", "2", "info", "7", "", "-"];
    let same = |s: &Store| {
        let names = s.names_of(asked);
        for n in asked {
            assert_eq!(number_key(n).and_then(|k| names.get(&k).map(|n| n.to_string())), s.contact_name(n), "{n}");
        }
        names.len()
    };
    assert_eq!(same(&s), 4);
    s.toggle_favorite(id(&s, "Bea"));
    s.toggle_favorite(id(&s, "Cleo"));
    assert_eq!(same(&s), 4);
}

#[test]
fn who_answers_for_a_shared_number() {
    let mut s = with_book();
    s.take_cards("a1/b1", &fetched(vec![card("x", "Bea", &["+39 333 1234567"]), card("y", "ada", &["333 1234567"])]));
    assert_eq!(s.contact_name("3331234567").as_deref(), Some("ada"), "by name");
    s.save_person(0, "", new("Zoe", "333-1234567"));
    assert_eq!(s.contact_name("3331234567").as_deref(), Some("Zoe"), "the phone's own");
    let bea = id(&s, "Bea");
    assert!(s.toggle_favorite(bea));
    assert_eq!(s.who("3331234567").map(|p| p.id), Some(bea), "a favourite");
    assert!(!s.toggle_favorite(bea));
    assert!(s.who("").is_none() && s.who("7").is_none());
}

#[test]
fn what_cannot_be_saved() {
    let mut s = with_book();
    s.set_books("a1", &[remote(HOME, "Home", true), remote(WORK, "Company", false)]);
    s.data.books[1].shown = true;
    s.take_cards("a1/b2", &fetched(vec![card("x", "Boss", &["1"])]));
    let own = s.save_person(0, "", new("Own", "5")).unwrap();
    let before = (data(&s), s.cards.clone());
    let boss = id(&s, "Boss");
    assert!(!s.person(boss).unwrap().writable);
    assert_eq!(s.save_person(boss, "", new("Chief", "1")), None);
    s.remove_person(boss);
    assert_eq!(s.save_person(0, "a1/b2", new("New", "2")), None);
    assert_eq!(s.save_person(own, "a1/b2", new("Own", "5")), None);
    assert_eq!(s.save_person(0, "a9/b9", new("New", "2")), None);
    assert_eq!(s.save_person(99, "", new("Gone", "2")), None);
    s.remove_person(99);
    assert_eq!(s.save_person(0, "a1/b1", new("  ", "2")), None);
    assert_eq!(s.save_person(0, "a1/b1", new("New", "  ")), None);
    assert_eq!((data(&s), s.cards.clone()), before);
    // spaces and repeats would be refused by `vcard::patch`
    let n = s.save_person(0, "a1/b1", edit(" New ", &[(" 7 ", None), ("", None), ("333 1234567", None), ("+39 3331234567", None)])).unwrap();
    assert_eq!(s.data.card_changes[0].after, edit("New", &[("7", None), ("333 1234567", None)]));
    assert_eq!(s.person(n).unwrap().name, "New");
}

#[test]
fn edits_join() {
    let mut s = with_book();
    s.take_cards("a1/b1", &fetched(vec![card("x", "Ada", &["1", "2"])]));
    let ada = id(&s, "Ada");
    // the second number is changed, then the first deleted
    assert_eq!(s.save_person(ada, "", edit("Ada", &[("1", Some(0)), ("22", Some(1))])), Some(ada));
    let q = seq(&s);
    s.save_person(ada, "", edit("Ada L.", &[("22", Some(1)), ("3", None)]));
    let c = &s.data.card_changes[0];
    assert_eq!((c.seq, c.op.as_str(), c.is_new, c.title.as_str()), (q, "put", false, "Ada L."));
    assert_eq!(c.before, shown("Ada", &["1", "2"]));
    assert_eq!(c.after, edit("Ada L.", &[("22", Some(1)), ("3", None)]));
    assert_eq!(names(&s), ["Ada L."]);
    // only data.json has it, and it is there after a restart
    let mut s = again(&s);
    assert_eq!(s.person(ada).map(|p| p.numbers.to_vec()), Some(shown("", &["22", "3"]).numbers));
    // and back as it was: nothing to send
    s.save_person(ada, "", edit("Ada", &[("1", None), ("2", Some(0))]));
    assert!(s.data.card_changes.is_empty());
    assert_eq!(s.cards.contacts[0].server, None);
    // but not when a version is out: the server may have it
    s.save_person(ada, "", edit("Ada B.", &[("1", Some(0)), ("2", Some(1))]));
    let q = seq(&s);
    s.card_sent(q);
    s.save_person(ada, "", edit("Ada", &[("1", Some(0)), ("2", Some(1))]));
    assert_eq!((seq(&s), names(&s)), (q, vec!["Ada"]));
    // the same again is no change
    let mut s = with_book();
    s.take_cards("a1/b1", &fetched(vec![card("x", "Ada", &["1"])]));
    let ada = id(&s, "Ada");
    s.save_person(ada, "", edit("Ada ", &[("1", Some(0))]));
    assert!(s.data.card_changes.is_empty());
}

#[test]
fn a_change_fits_each_version_that_was_sent() {
    let mut s = with_book();
    s.take_cards("a1/b1", &fetched(vec![card("x", "Ada", &["1", "2"])]));
    let ada = id(&s, "Ada");
    s.save_person(ada, "", edit("Ada", &[("2", Some(1))]));
    let q = seq(&s);
    s.card_sent(q);
    s.save_person(ada, "", edit("Ada", &[("2", Some(0)), ("3", None)]));
    s.card_sent(q);
    s.save_person(ada, "", edit("Ada", &[("33", Some(1)), ("2", Some(0))]));
    let s = again(&s);
    let c = &s.data.card_changes[0];
    let on = |numbers: &[&str]| c.edit_for(&shown("Ada", numbers)).map(|e| froms(&e));
    assert_eq!(on(&["1", "2"]), Some(vec![None, Some(1)]));
    assert_eq!(on(&["2"]), Some(vec![None, Some(0)]));
    assert_eq!(on(&["2", "3"]), Some(vec![Some(1), Some(0)]));
    assert_eq!(on(&["2", "4"]), None, "somebody else");
    // sent twice, it is there once
    let mut s = again(&s);
    s.card_sent(q);
    s.card_sent(q);
    assert_eq!((s.data.card_changes[0].sent.len(), s.data.card_changes[0].places.len()), (3, 3));
}

#[test]
fn a_new_one_deleted() {
    let mut s = with_book();
    let a = s.save_person(0, "a1/b1", new("Ada", "1")).unwrap();
    s.remove_person(a);
    assert!(s.data.card_changes.is_empty() && s.people().next().is_none());
    // sent: the server may have it
    let b = s.save_person(0, "a1/b1", new("Bea", "1")).unwrap();
    let q = seq(&s);
    s.card_sent(q);
    s.remove_person(b);
    let mut s = again(&s);
    let c = &s.data.card_changes[0];
    assert_eq!((c.op.as_str(), c.is_new, c.seq), ("delete", false, q));
    assert!(c.edit_for(&shown("Bea", &["1"])).is_some(), "it is ours to delete");
    assert!(c.edit_for(&shown("Bea", &["2"])).is_none());
    assert!(s.people().next().is_none());
    // it turns up with a sync: still deleted
    let c = c.clone();
    s.take_cards("a1/b1", &fetched(vec![(c.href.clone(), "e".into(), vcard::write_card(&c.uid, &shown("Bea", &["1"])))]));
    assert!(s.people().next().is_none() && again(&s).people().next().is_none());
    // refused: it is back, and the account's
    s.card_sent(q);
    s.card_refused(q);
    assert_eq!((id(&s, "Bea"), s.data.contacts.len(), s.data.card_changes.len()), (b, 0, 0));
}

#[test]
fn a_put_that_lands_after_the_delete() {
    let mut s = with_book();
    let a = s.save_person(0, "a1/b1", new("Ada", "1")).unwrap();
    let q = seq(&s);
    s.card_sent(q);
    s.remove_person(a);
    s.card_done(q, "e1", &shown("Ada", &["1"]));
    let mut s = again(&s);
    assert_eq!((s.people().count(), s.data.card_changes[0].before.name.as_str()), (0, "Ada"));
    s.card_sent(q);
    s.card_done(q, "", &Shown::default());
    assert!(s.data.card_changes.is_empty() && s.cards.contacts.is_empty());
}

#[test]
fn a_contact_of_the_account_deleted() {
    let mut s = with_book();
    s.take_cards("a1/b1", &fetched(vec![card("x", "Ada", &["1"]), card("y", "Bea", &["2"])]));
    let (a, b) = (id(&s, "Ada"), id(&s, "Bea"));
    s.save_person(a, "", edit("Ada L.", &[("1", Some(0))]));
    s.remove_person(a);
    s.remove_person(b);
    s.remove_person(b);
    assert_eq!(s.data.card_changes.iter().map(|c| (c.op.as_str(), c.before.name.as_str())).collect::<Vec<_>>(), [("delete", "Ada"), ("delete", "Bea")]);
    let mut s = again(&s);
    assert!(names(&s).is_empty() && s.person(a).is_none() && s.who("1").is_none());
    assert_eq!(s.save_person(a, "", new("Ada", "1")), None);
    let (qa, qb) = (s.data.card_changes[0].seq, s.data.card_changes[1].seq);
    s.card_refused(qa);
    assert_eq!(names(&s), ["Ada"], "as the server has it");
    s.card_gone(qb);
    assert_eq!((names(&s), s.cards.contacts.len(), s.data.card_changes.len()), (vec!["Ada"], 1, 0));
}

#[test]
fn moved_to_an_account_and_refused() {
    let mut s = with_book();
    let a = s.save_person(0, "", new("Ada", "1")).unwrap();
    s.toggle_favorite(a);
    assert_eq!(s.save_person(a, "a1/b1", edit("Ada", &[("1", Some(0))])), Some(a));
    let mut s = again(&s);
    assert_eq!(id(&s, "Ada"), a);
    assert_eq!((s.person(a).unwrap().book, s.data.contacts[0].going.as_str()), ("a1/b1", "a1/b1"));
    let c = &s.data.card_changes[0];
    assert!(c.is_new && c.href == format!("{HOME}{}.vcf", c.uid) && c.uid.len() > 8);
    assert_eq!((&c.before, froms(&c.after)), (&Shown::default(), vec![None]));
    // edited on its way: where it goes is settled
    let mut t = again(&s);
    assert_eq!(t.save_person(a, "", edit("Ada L.", &[("1", Some(0))])), Some(a));
    assert_eq!((t.data.card_changes.len(), t.data.card_changes[0].after.name.as_str(), t.person(a).unwrap().book), (1, "Ada L.", "a1/b1"));

    let q = seq(&s);
    s.card_refused(q);
    let s = again(&s);
    assert_eq!(s.person(a), Some(Person { id: a, name: "Ada", numbers: &[num("1")], favorite: true, book: "", writable: true }));
    assert!(s.data.card_changes.is_empty());
}

#[test]
fn moved_to_an_account_and_done() {
    let mut s = with_book();
    let a = s.save_person(0, "", new("Ada", "1")).unwrap();
    s.toggle_favorite(a);
    s.save_person(a, "a1/b1", new("Ada", "1"));
    let q = seq(&s);
    s.card_sent(q);
    let old = data(&s);
    s.card_done(q, "e1", &shown("Ada", &["1"]));
    let check = |s: &Store| {
        assert_eq!((id(s, "Ada"), s.data.contacts.len(), s.data.card_changes.len()), (a, 0, 0));
        let c = &s.cards.contacts[0];
        assert_eq!((c.etag.as_str(), c.favorite, c.uid.is_empty()), ("e1", true, false));
    };
    check(&s);
    check(&again(&s));
    // the phone stopped between the two files
    check(&restart(&old, s.cards_text()));
}

#[test]
fn stopped_between_the_files_after_one_more_edit() {
    let mut s = with_book();
    let a = s.save_person(0, "a1/b1", new("Ada", "1")).unwrap();
    let q = seq(&s);
    s.card_sent(q);
    s.save_person(a, "", edit("Ada L.", &[("1", Some(0))]));
    let old = data(&s);
    s.card_done(q, "e1", &shown("Ada", &["1"]));
    let s = restart(&old, s.cards_text());
    assert_eq!((id(&s, "Ada L."), s.data.contacts.len()), (a, 0));
    let c = &s.data.card_changes[0];
    assert!(!c.is_new);
    assert_eq!(c.edit_for(&shown("Ada", &["1"])), Some(edit("Ada L.", &[("1", Some(0))])));
}

#[test]
fn done_while_edited() {
    let mut s = with_book();
    s.take_cards("a1/b1", &fetched(vec![card("x", "Ada", &["1", "2"])]));
    let ada = id(&s, "Ada");
    s.save_person(ada, "", edit("Ada", &[("2", Some(1))]));
    let q = seq(&s);
    s.card_sent(q);
    s.save_person(ada, "", edit("Ada", &[("2", Some(0)), ("3", None)]));
    s.card_done(q, "e2", &shown("Ada", &["2"]));
    let c = &s.data.card_changes[0];
    assert_eq!((c.seq, &c.before, c.sent.len(), c.places.len()), (q, &shown("Ada", &["2"]), 0, 0));
    // its place is the one in what was sent now
    assert_eq!(c.after, edit("Ada", &[("2", Some(0)), ("3", None)]));
    assert_eq!(s.cards.contacts[0].etag, "e2");
    s.card_done(q, "e3", &shown("Ada", &["2", "3"]));
    assert!(s.data.card_changes.is_empty());
    let s = again(&s);
    assert_eq!((s.person(ada).unwrap().numbers.len(), s.cards.contacts[0].etag.as_str()), (2, "e3"));
    // an answer for a change no longer there
    let mut t = again(&s);
    t.card_done(q, "e9", &shown("Bob", &["2"]));
    t.card_refused(q);
    t.card_gone(q);
    assert_eq!((data(&t), &t.cards), (data(&s), &s.cards));
}

#[test]
fn take_cards_keeps_ids_favourites_and_waiting_edits() {
    let mut s = with_book();
    s.take_cards("a1/b1", &fetched(vec![card("a", "Ada", &["1"]), card("b", "Bea", &["2"]), card("c", "Cleo", &["3"])]));
    let (a, b, c) = (id(&s, "Ada"), id(&s, "Bea"), id(&s, "Cleo"));
    s.toggle_favorite(a);
    s.save_person(b, "", edit("Bea here", &[("2", Some(0))]));
    s.remove_person(c);
    let out = SyncOut { index: vec![(format!("{HOME}big.vcf"), "e-big".into())], ..fetched(vec![card("a", "Ada L.", &["11"]), card("b", "Bea there", &["22"]), card("c", "Cleo there", &["3"])]) };
    s.take_cards("a1/b1", &out);
    for s in [&s, &again(&s)] {
        assert_eq!(names(s), ["Ada L.", "Bea here"]);
        assert_eq!((id(s, "Ada L."), s.person(a).unwrap().favorite, id(s, "Bea here")), (a, true, b));
        assert_eq!(s.cards.contacts.iter().map(|c| c.etag.as_str()).collect::<Vec<_>>(), ["e-Ada L.", "e-Bea there", "e-Cleo there", "e-big"]);
        assert_eq!(s.data.card_changes[0].before.name, "Bea");
    }
    // a known one too big to read now keeps what is shown
    s.take_cards("a1/b1", &SyncOut { index: vec![(format!("{HOME}a.vcf"), "e9".into()), (format!("{HOME}b.vcf"), "e8".into())], ..Default::default() });
    assert_eq!(names(&s), ["Ada L.", "Bea here"]);
    // gone from the server: one with an edit waiting stays till that is settled
    let gone = |v: &[&str]| SyncOut { removed: v.iter().map(|n| format!("{HOME}{n}.vcf")).collect(), ..Default::default() };
    s.take_cards("a1/b1", &gone(&["a", "b", "c", "never"]));
    assert_eq!(names(&s), ["Bea here"]);
    synced(&mut s, "a1/b1");
    let q = s.data.card_changes[0].seq;
    s.card_refused(q);
    assert_eq!(names(&s), ["Bea there"]);
    assert_eq!((s.data.books[0].ctag.as_str(), s.data.books[0].sync_token.as_str()), ("", ""), "the next sync has to look");
    // refused with nothing in doubt: the tokens stay
    let mut s = with_book();
    s.take_cards("a1/b1", &fetched(vec![card("a", "Ada", &["1"])]));
    synced(&mut s, "a1/b1");
    let a = id(&s, "Ada");
    s.save_person(a, "", new("Bob", "1"));
    let q = seq(&s);
    s.card_refused(q);
    assert_eq!((names(&s), s.data.books[0].sync_token.as_str()), (vec!["Ada"], "t"));
    // a book that is gone takes nothing
    s.take_cards("a1/b7", &fetched(vec![card("z", "Zoe", &["1"])]));
    assert_eq!(names(&s), ["Ada"]);
}

#[test]
fn a_new_one_that_turns_up_in_a_sync_shows_once() {
    // the answer to the PUT was lost, and the server keeps cards under
    // addresses of its own
    for own_address in [false, true] {
        let mut s = with_book();
        let a = s.save_person(0, "a1/b1", new("Ada", "1")).unwrap();
        s.toggle_favorite(a);
        let q = seq(&s);
        s.card_sent(q);
        s.save_person(a, "", edit("Ada L.", &[("1", Some(0))]));
        let old = data(&s);
        let c = s.data.card_changes[0].clone();
        let href = if own_address { format!("{HOME}77.vcf") } else { c.href.clone() };
        s.take_cards("a1/b1", &fetched(vec![(href.clone(), "e".into(), vcard::write_card(&c.uid, &shown("Ada", &["1"])))]));
        for s in [&s, &again(&s), &restart(&old, s.cards_text())] {
            assert_eq!((id(s, "Ada L."), s.people().count(), s.data.contacts.len(), s.person(a).unwrap().favorite), (a, 1, 0, true));
            let c = &s.data.card_changes[0];
            assert!(!c.is_new);
            assert_eq!(c.edit_for(&shown("Ada", &["1"])).map(|e| froms(&e)), Some(vec![Some(0)]));
            assert_eq!((&c.href, &s.cards.contacts[0].href), (&href, &href), "asked for at the old address it would be gone");
        }
        // somebody else's changes win
        s.take_cards("a1/b1", &fetched(vec![(href, "e2".into(), vcard::write_card(&c.uid, &shown("Ada X.", &["5"])))]));
        s.card_sent(q);
        s.card_refused(q);
        assert_eq!((names(&s), id(&s, "Ada X.")), (vec!["Ada X."], a));
    }
}

#[test]
fn a_card_without_a_number_is_kept_but_not_shown() {
    let mut s = with_book();
    s.take_cards("a1/b1", &fetched(vec![card("a", "Mail only", &[]), (format!("{HOME}bad.vcf"), "e".into(), "no card".into())]));
    let s = again(&s);
    assert!(s.people().next().is_none());
    assert_eq!(s.cards.contacts.iter().map(|c| c.etag.as_str()).collect::<Vec<_>>(), ["e-Mail only", "e"]);
}

#[test]
fn books_follow_the_server() {
    let mut s = with_book();
    let (home, work) = (remote(HOME, "Home", true), remote(WORK, "Company", false));
    s.set_books("a1", &[home.clone(), work.clone()]);
    let b = &s.data.books[1];
    assert_eq!((b.id.as_str(), b.name.as_str(), b.shown, b.writable), ("a1/b2", "Company", false, false));
    assert_eq!((b.ctag.as_str(), b.sync_token.as_str()), ("", ""), "nothing is synced yet");
    s.data.books[1].shown = true;
    synced(&mut s, "a1/b2");
    s.take_cards("a1/b1", &fetched(vec![card("a", "Ada", &["1"])]));
    s.take_cards("a1/b2", &fetched(vec![(format!("{WORK}w.vcf"), "e".into(), vcard::write_card("w", &shown("Will", &["2"])))]));
    // a hidden book hides its contacts, but not what is only on this phone
    let (ada, n) = (id(&s, "Ada"), s.save_person(0, "a1/b1", new("New", "4")).unwrap());
    s.data.books[0].shown = false;
    assert_eq!((names(&s), s.who("1"), s.who("4").map(|p| p.id)), (vec!["New", "Will"], None, Some(n)));
    assert_eq!(s.save_person(ada, "", new("Bob", "1")), None);
    s.remove_person(ada);
    assert_eq!(s.data.card_changes.len(), 1);
    s.data.books[0].shown = true;
    s.remove_person(n);
    assert_eq!(names(&s), ["Ada", "Will"]);
    s.set_books("a1", &[]);
    assert_eq!(s.data.books.len(), 2, "an empty answer is no answer");
    // nothing waits for it: it goes. Known ones keep what the phone knows
    s.save_person(id(&s, "Ada"), "", edit("Ada L.", &[("1", Some(0))]));
    s.set_books("a1", &[RemoteCal { name: "Firm".into(), writable: true, ..work.clone() }]);
    let b = &s.data.books[1];
    assert_eq!((b.name.as_str(), b.writable, b.shown, b.sync_token.as_str(), b.missing_since), ("Firm", true, true, "t", 0));
    assert!(s.data.books[0].missing_since > 0, "a change waits for it");
    s.data.books[0].missing_since = 7;
    s.set_books("a1", &[work.clone()]);
    assert_eq!((again(&s).data.books[0].missing_since, names(&s)), (7, vec!["Ada L.", "Will"]));
    s.set_books("a1", &[home.clone()]);
    assert_eq!((s.data.books.len(), s.data.books[0].missing_since, names(&s)), (1, 0, vec!["Ada L."]));
    s.set_books("a1", &[home, work]);
    assert_eq!(again(&s).data.books[1].id, "a1/b3", "not the old id again");
    // Contacts is off, or the account is gone
    s.data.accounts[0].contacts = false;
    s.set_books("a1", &[remote("https://x/", "X", true)]);
    s.set_books("a7", &[remote("https://x/", "X", true)]);
    assert_eq!(s.data.books.len(), 2);
}

#[test]
fn a_missing_book_is_given_up() {
    let mut s = with_book();
    s.take_cards("a1/b1", &fetched(vec![card("a", "Ada", &["1"]), card("b", "Bea", &["2"]), card("c", "Cleo", &["3"])]));
    let (a, b) = (id(&s, "Ada"), id(&s, "Bea"));
    s.toggle_favorite(a);
    s.save_person(a, "", edit("Ada L.", &[("1", Some(0))]));
    s.remove_person(b);
    let n = s.save_person(0, "a1/b1", new("New", "4")).unwrap();
    let old = data(&s);
    let told = s.give_up_book("a1/b1");
    assert_eq!(told.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), ["Ada L.", "Bea", "New"]);
    let check = |s: &Store| {
        assert_eq!((names(s), id(s, "Ada L."), id(s, "New")), (vec!["Ada L.", "New"], a, n));
        assert!(s.people().all(|p| p.book.is_empty()) && s.data.card_changes.is_empty() && s.data.books.is_empty());
    };
    check(&s);
    assert!(s.person(a).unwrap().favorite);
    check(&again(&s));
    // stopped between the files: the edit is not lost
    let mut t = restart(&old, s.cards_text());
    t.give_up_book("a1/b1");
    check(&t);
}

/// Contacts of every kind: the phone's own, one moved, one new, one edited,
/// one deleted, one as the server has it
fn full() -> Store {
    let mut s = with_book();
    synced(&mut s, "a1/b1");
    s.take_cards("a1/b1", &fetched(vec![card("a", "Same", &["1"]), card("b", "Edited", &["2"]), card("c", "Deleted", &["3"])]));
    s.save_person(id(&s, "Edited"), "", edit("Edited here", &[("2", Some(0))]));
    s.remove_person(id(&s, "Deleted"));
    s.save_person(0, "", new("Own", "4"));
    s.save_person(0, "a1/b1", new("New", "5"));
    let m = s.save_person(0, "", new("Moved", "6")).unwrap();
    s.save_person(m, "a1/b1", new("Moved", "6"));
    assert_eq!(names(&s), ["Edited here", "Moved", "New", "Own", "Same"]);
    s
}

fn only_the_phones_own(s: &Store) {
    assert_eq!(names(s), ["Moved", "New", "Own"]);
    assert!(s.people().all(|p| p.book.is_empty()));
    assert!(s.data.books.is_empty() && s.data.card_changes.is_empty() && s.cards.contacts.is_empty());
}

#[test]
fn removing_the_account() {
    let mut s = full();
    let old = s.cards_text();
    let mut back = s.remove_account("a1").contacts;
    back.sort();
    assert_eq!(back, ["Moved", "New"]);
    only_the_phones_own(&s);
    only_the_phones_own(&again(&s));
    // cards.json was not written, and an older version dropped the account
    only_the_phones_own(&restart(&data(&s), old));
    let mut s = full();
    s.data.accounts.clear();
    only_the_phones_own(&again(&s));
}

#[test]
fn contacts_switched_off() {
    let mut s = full();
    let mut back = s.contacts_off("a1");
    back.sort();
    assert_eq!(back, ["Moved", "New"]);
    only_the_phones_own(&s);
    assert_eq!((s.data.accounts.len(), s.data.accounts[0].contacts), (1, false));
    let mut s = full();
    s.data.accounts[0].contacts = false;
    only_the_phones_own(&again(&s));
}

#[test]
fn erase_all() {
    let mut s = full();
    let (c, b, q) = (s.data.last_contact, s.data.last_book, s.data.last_card_change);
    s.data.wipe_calendar(true);
    s.erase_contacts();
    for s in [&s, &again(&s)] {
        assert!(s.people().next().is_none() && s.cards.contacts.is_empty());
        assert!(s.data.contacts.is_empty() && s.data.books.is_empty() && s.data.card_changes.is_empty());
        assert_eq!((s.data.last_contact, s.data.last_book, s.data.last_card_change), (c, b, q));
    }
    // uninstalling the Calendar is another matter
    let mut s = full();
    s.data.wipe_calendar(false);
    assert_eq!(s.people().count(), 5);
}

#[test]
fn import_leaves_account_contacts_alone() {
    let mut s = full();
    let before = (s.cards.clone(), s.data.card_changes.clone());
    let list = vec![
        // all here, in the account or in two contacts
        Contact::new("Again", vec![num("1")]),
        Contact::new("Both", vec![num("1"), num("4")]),
        // a new number: the account's contact, or one on its way, is not the
        // one to get it
        Contact::new("Shares", vec![num("1"), num("71")]),
        Contact::new("Shares too", vec![num("6"), num("72")]),
        Contact::new("Into own", vec![num("4"), num("73")]),
        Contact::new("", vec![num("74"), num("74")]),
        Contact::new("Nothing", vec![]),
        // 71 is another own contact's by now, 75 nobody's
        Contact::new("Into own too", vec![num("4"), num("71"), num("75")]),
    ];
    assert_eq!(s.import_contacts(list), (3, 4));
    assert_eq!((s.cards.clone(), s.data.card_changes.clone()), before);
    assert_eq!(names(&s), ["74", "Edited here", "Moved", "New", "Own", "Same", "Shares", "Shares too"]);
    assert_eq!(s.person(id(&s, "Own")).unwrap().numbers, [num("4"), num("73"), num("75")]);
    assert_eq!(s.person(id(&s, "Shares")).unwrap().numbers, [num("1"), num("71")]);
    let ids: HashSet<i64> = s.people().map(|p| p.id).collect();
    assert_eq!(ids.len(), 8);
}

#[test]
fn a_lost_cards_file() {
    let mut s = full();
    s.set_books("a1", &[remote(HOME, "Home", true), remote(WORK, "Work", true)]);
    s.data.books[1].shown = false;
    for lost in [None, Some(b"{\"contacts\":[{\"id\"".to_vec())] {
        let mut s = restart(&data(&s), lost);
        assert_eq!(names(&s), ["Moved", "New", "Own"]);
        assert_eq!(s.data.books.iter().map(|b| (b.id.as_str(), b.sync_token.as_str(), b.ctag.as_str(), b.shown)).collect::<Vec<_>>(), [("a1/b1", "", "", true), ("a1/b2", "", "", false)]);
        assert_eq!(s.data.card_changes.len(), 4);
        // another restart, then the cards are back
        s = again(&s);
        s.take_cards("a1/b1", &fetched(vec![card("a", "Same", &["1"]), card("b", "Edited", &["2"]), card("c", "Deleted", &["3"])]));
        assert_eq!(names(&s), ["Edited here", "Moved", "New", "Own", "Same"]);
        assert_eq!(id(&s, "Edited here"), s.data.card_changes[0].contact);
        assert_eq!(names(&again(&s)), names(&s));
    }
}

#[test]
fn ids_go_on_when_a_file_is_lost() {
    let mut s = full();
    let (c, b) = (s.data.last_contact, s.data.last_book);
    // data.json is lost, cards.json is there
    let mut t = restart("{}", s.cards_text());
    assert!(t.people().next().is_none() && t.cards.contacts.is_empty());
    assert!(t.save_person(0, "", new("Ada", "1")).unwrap() > c);
    t.add_account(Account { contacts: true, ..Default::default() });
    t.set_books("a1", &[remote(HOME, "Home", true)]);
    assert_eq!(t.data.books[0].id, format!("a1/b{}", b + 1));
    // the numbers in data.json are behind
    (s.data.last_contact, s.data.last_card_change) = (0, 0);
    let mut s = again(&s);
    let n = s.save_person(0, "a1/b1", new("Zoe", "9")).unwrap();
    assert!(n > c);
    let seqs: HashSet<i64> = s.data.card_changes.iter().map(|c| c.seq).collect();
    assert_eq!(seqs.len(), s.data.card_changes.len());
}

#[test]
fn the_two_files() {
    let dir = std::env::temp_dir().join(format!("cheip-cards-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let mut s = Store::open(dir.clone());
    let own = s.save_person(0, "", new("Own", "1")).unwrap();
    assert!(s.save_cards());
    s.save();
    assert!(!dir.join("cards.json").exists(), "nothing to keep there");
    s.add_account(Account { contacts: true, ..Default::default() });
    s.set_books("a1", &[remote(HOME, "Home", true)]);
    s.take_cards("a1/b1", &fetched(vec![card("a", "Ada", &["2"])]));
    synced(&mut s, "a1/b1");
    s.save();
    assert!(!dir.join("cards.json").exists(), "that is `save_cards`");
    assert!(s.save_cards());
    let ada = id(&s, "Ada");
    s.save_person(ada, "", edit("Ada L.", &[("2", Some(0))]));
    assert!(s.save_cards());
    s.save();
    let text = |n: &str| fs::read_to_string(dir.join(n)).unwrap();
    assert!(!text("data.json").contains("sync_token\": \"t\"") && !text("data.json").contains("\"ctag\": \"g\""));
    assert!(text("cards.json").contains("\"Ada\"") && !text("cards.json").contains("Ada L."), "as the server has it");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(dir.join("cards.json")).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let mut r = Store::open(dir.clone());
    assert_eq!((id(&r, "Own"), id(&r, "Ada L."), r.data.books[0].sync_token.as_str()), (own, ada, "t"));
    assert_eq!(r.cards, s.cards);
    // not written: data.json is left alone too, and the next save has it all
    fs::create_dir(dir.join("cards.json.tmp")).unwrap();
    let before = text("data.json");
    r.remove_person(own);
    assert!(!r.save_cards());
    r.save_all();
    assert_eq!(text("data.json"), before);
    fs::remove_dir(dir.join("cards.json.tmp")).unwrap();
    r.save_all();
    assert!(!text("data.json").contains("Own"));
    // erased: nothing of them stays in the file
    r.erase_contacts();
    assert!(r.save_cards());
    r.save();
    assert!(!text("cards.json").contains("Ada"));
    let _ = fs::remove_dir_all(dir);
}

/// The server keeps new cards under addresses of its own, and has said so
/// to nobody: Ada, new here, is at `theirs`
fn renamed() -> (Store, i64, String, SyncOut) {
    let mut s = with_book();
    let a = s.save_person(0, "a1/b1", new("Ada", "1")).unwrap();
    s.toggle_favorite(a);
    let q = seq(&s);
    s.card_sent(q);
    s.card_done(q, "e1", &shown("Ada", &["1"]));
    let uid = s.cards.contacts[0].uid.clone();
    let theirs = format!("{HOME}77.vcf");
    let out = fetched(vec![(theirs.clone(), "e7".into(), vcard::write_card(&uid, &shown("Ada", &["1"])))]);
    (again(&s), a, theirs, out)
}

#[test]
fn an_address_of_the_servers_own_after_the_answer() {
    let (mut s, a, theirs, out) = renamed();
    s.take_cards("a1/b1", &out);
    let c = &s.cards.contacts[0];
    assert_eq!((id(&s, "Ada"), s.cards.contacts.len(), c.favorite, &c.href, c.etag.as_str(), c.unseen), (a, 1, true, &theirs, "e7", false));

    // with an edit waiting, and with a delete
    for delete in [false, true] {
        let (mut s, a, theirs, out) = renamed();
        if delete {
            s.remove_person(a);
        } else {
            s.save_person(a, "", edit("Ada L.", &[("1", Some(0))]));
        }
        let q = seq(&s);
        s.card_sent(q);
        // not at our address: that does not say it was deleted
        (s.data.books[0].ctag, s.data.books[0].sync_token) = ("g".into(), "t".into());
        assert!(!s.card_gone(q));
        assert_eq!((s.data.books[0].ctag.as_str(), s.data.books[0].sync_token.as_str()), ("", ""), "the next sync has to look");
        s.take_cards("a1/b1", &out);
        for s in [&s, &again(&s)] {
            assert_eq!((names(s), s.cards.contacts.len()), (if delete { vec![] } else { vec!["Ada L."] }, 1));
            assert_eq!((&s.data.card_changes[0].href, s.data.card_changes[0].contact), (&theirs, a));
        }
        assert!(s.card_gone(q), "now it is");
        assert!(s.cards.contacts.is_empty() && s.data.card_changes.is_empty());
    }
}

#[test]
fn two_cards_with_one_uid_stay_two() {
    let two = |s: &Store| assert_eq!((names(s), s.cards.contacts.len()), (vec!["Ada", "Ada"], 2));
    // our address is in the same answer, in any order
    for ours_first in [true, false] {
        let (mut s, _, _, mut out) = renamed();
        let ours = (s.cards.contacts[0].href.clone(), "e1".to_string(), out.fetched[0].2.clone());
        out.fetched.insert(if ours_first { 0 } else { 1 }, ours);
        s.take_cards("a1/b1", &out);
        two(&s);
    }
    // or was in one before
    let (mut s, _, _, out) = renamed();
    let ours = s.cards.contacts[0].href.clone();
    s.take_cards("a1/b1", &SyncOut { index: vec![(ours.clone(), "e1".into())], ..Default::default() });
    s.take_cards("a1/b1", &out);
    two(&s);
    // the server never had ours, and says so in the same answer
    let (mut s, a, _, out) = renamed();
    s.take_cards("a1/b1", &SyncOut { removed: vec![ours_of(&s)], ..out });
    assert_eq!((id(&s, "Ada"), s.cards.contacts.len()), (a, 1));
    // a contact that did not come from here is not taken over, nor one of
    // another book, nor one without a UID
    let mut s = with_book();
    let same = |n: &str, uid: &str| (format!("{HOME}{n}.vcf"), "e".to_string(), vcard::write_card(uid, &shown("Ada", &["1"])));
    s.take_cards("a1/b1", &fetched(vec![same("x", "u")]));
    s.take_cards("a1/b1", &fetched(vec![same("y", "u")]));
    two(&s);
    let (mut s, _, _, out) = renamed();
    s.set_books("a1", &[remote(HOME, "Home", true), remote(WORK, "Work", true)]);
    s.take_cards("a1/b2", &out);
    two(&s);
    let (mut s, _, _, _) = renamed();
    s.cards.contacts[0].uid.clear();
    s.take_cards("a1/b1", &fetched(vec![same("y", "")]));
    two(&s);
}

fn ours_of(s: &Store) -> String {
    s.cards.contacts[0].href.clone()
}

#[test]
fn refused_while_the_person_went_on() {
    let start = || {
        let mut s = with_book();
        s.take_cards("a1/b1", &fetched(vec![card("x", "Ada", &["1"])]));
        let a = id(&s, "Ada");
        s.save_person(a, "", edit("Ada L.", &[("1", Some(0))]));
        let q = seq(&s);
        s.card_sent(q);
        (s, a, q)
    };
    // deleted meanwhile: the delete still waits
    let (mut s, a, q) = start();
    s.remove_person(a);
    assert!(!s.card_refused(q));
    let mut s = again(&s);
    assert_eq!((seq(&s), s.data.card_changes[0].is_delete(), names(&s).len()), (q, true, 0));
    s.card_sent(q);
    assert!(s.card_refused(q));
    assert_eq!((names(&s), s.data.card_changes.len()), (vec!["Ada"], 0));
    // edited meanwhile
    let (mut s, a, q) = start();
    s.save_person(a, "", edit("Ada B.", &[("1", Some(0))]));
    assert!(!s.card_refused(q));
    assert_eq!((names(&s), seq(&s)), (vec!["Ada B."], q));
    // nothing meanwhile
    let (mut s, _, q) = start();
    assert!(s.card_refused(q));
    assert_eq!(names(&s), ["Ada"]);
    // a new one, edited
    let mut s = with_book();
    let n = s.save_person(0, "a1/b1", new("New", "1")).unwrap();
    let q = seq(&s);
    s.card_sent(q);
    s.save_person(n, "", new("Newer", "1"));
    assert!(!s.card_refused(q));
    assert_eq!((s.person(n).unwrap().book, s.data.card_changes[0].is_new), ("a1/b1", true));
}

#[test]
fn put_back_when_the_server_may_have_dropped_it() {
    let mut s = with_book();
    s.take_cards("a1/b1", &fetched(vec![card("x", "Ada", &["1"])]));
    synced(&mut s, "a1/b1");
    let a = id(&s, "Ada");
    s.save_person(a, "", edit("Ada L.", &[("1", Some(0))]));
    s.take_cards("a1/b1", &SyncOut { removed: vec![format!("{HOME}x.vcf")], ..Default::default() });
    let cards = s.cards_text();
    s.save_person(a, "", edit("Ada", &[("1", Some(0))]));
    assert!(s.data.card_changes.is_empty());
    // also when only data.json was saved after it
    for s in [&s, &restart(&data(&s), cards)] {
        assert_eq!((s.data.books[0].ctag.as_str(), s.data.books[0].sync_token.as_str()), ("", ""), "the next sync has to look");
    }
}

#[test]
fn told_is_about_one_version() {
    let mut s = with_book();
    s.take_cards("a1/b1", &fetched(vec![card("x", "Ada", &["1"])]));
    let a = id(&s, "Ada");
    s.save_person(a, "", edit("Ada L.", &[("1", Some(0))]));
    let q = seq(&s);
    s.data.card_changes[0].told = true;
    s.card_sent(q);
    s.save_person(a, "", edit("Ada B.", &[("1", Some(0))]));
    s.card_done(q, "e", &shown("Ada L.", &["1"]));
    assert!(!s.data.card_changes[0].told);
}

#[test]
fn a_lost_cards_file_and_an_address_of_the_servers_own() {
    // deleted here, and the server's card comes under another address
    let (mut s, a, theirs, out) = renamed();
    s.remove_person(a);
    let mut s = restart(&data(&s), None);
    s.take_cards("a1/b1", &out);
    assert_eq!((names(&s).len(), s.data.card_changes[0].href.as_str()), (0, theirs.as_str()));
    // but a card known by its address is not mixed up with another one that
    // has its UID, also when an edit of it is out
    let mut s = with_book();
    s.take_cards("a1/b1", &fetched(vec![card("x", "Ada", &["1"])]));
    s.save_person(id(&s, "Ada"), "", edit("Ada L.", &[("1", Some(0))]));
    let q = seq(&s);
    s.card_sent(q);
    let mut s = restart(&data(&s), None);
    let (_, etag, raw) = card("x", "Ada", &["1"]);
    s.take_cards("a1/b1", &fetched(vec![(format!("{HOME}y.vcf"), etag, raw)]));
    assert_eq!((names(&s), s.data.card_changes[0].href.clone()), (vec!["Ada"], format!("{HOME}x.vcf")));
}

#[test]
fn stopped_after_the_answer_that_named_the_address() {
    let (mut s, a, _, _) = renamed();
    s.save_person(a, "", edit("Ada L.", &[("1", Some(0))]));
    let before = data(&s);
    assert!(s.data.card_changes[0].unseen);
    let ours = ours_of(&s);
    s.take_cards("a1/b1", &SyncOut { index: vec![(ours, "e1".into())], ..Default::default() });
    let s = restart(&before, s.cards_text());
    assert!(!s.data.card_changes[0].unseen, "as cards.json, the newer of the two");
}

#[test]
fn a_new_one_deleted_whose_answer_was_lost() {
    // the server took it, or never had it
    for took in [true, false] {
        let mut s = with_book();
        synced(&mut s, "a1/b1");
        let a = s.save_person(0, "a1/b1", new("Ada", "1")).unwrap();
        let (q, uid) = (seq(&s), s.data.card_changes[0].uid.clone());
        s.card_sent(q);
        s.remove_person(a);
        s.card_sent(q);
        // nothing at our address, and no contact in the list to ask
        assert!(!s.card_gone(q));
        assert_eq!((s.data.card_changes.len(), s.data.books[0].sync_token.as_str()), (1, ""));
        let theirs = format!("{HOME}77.vcf");
        if took {
            s.take_cards("a1/b1", &fetched(vec![(theirs.clone(), "e7".into(), vcard::write_card(&uid, &shown("Ada", &["1"])))]));
            assert_eq!((names(&s).len(), &s.data.card_changes[0].href), (0, &theirs), "deleted, and it stays so");
        }
        // the whole book was looked at: now a 404 is an answer
        synced(&mut s, "a1/b1");
        assert!(s.card_gone(q));
        assert!(s.data.card_changes.is_empty() && s.cards.contacts.is_empty());
    }
}

/// An address book on a server that answers `caldav::sync_book`. Whole lists
/// only: it knows no sync tokens
#[derive(Default)]
struct Dav {
    /// href → etag, text
    cards: std::collections::BTreeMap<String, (String, String)>,
    /// 503 for this one
    bad: String,
}

impl crate::dav::Http for Dav {
    fn send(&self, method: &str, _url: &str, headers: &[(&str, &str)], body: &str) -> Result<crate::dav::Resp, String> {
        let path = |h: &str| h.trim_start_matches("https://dav.example.org").to_string();
        let entry = |h: &str, prop: String| format!("<d:response><d:href>{}</d:href><d:propstat><d:prop>{prop}</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>", path(h));
        let deep = headers.contains(&("Depth", "1"));
        let list: String = match method {
            "PROPFIND" if deep => self.cards.iter().map(|(h, (e, _))| entry(h, format!("<d:getetag>{e}</d:getetag>"))).collect(),
            "PROPFIND" => entry(HOME, format!("<s:getctag>c{}</s:getctag>", self.cards.len())),
            "REPORT" => {
                let asked = self.cards.iter().filter(|(h, _)| body.contains(&format!("{}<", path(h))));
                let one = |(h, (e, raw)): (&String, &(String, String))| match *h == self.bad {
                    true => format!("<d:response><d:href>{}</d:href><d:status>HTTP/1.1 503 Service Unavailable</d:status></d:response>", path(h)),
                    false => entry(h, format!("<d:getetag>{e}</d:getetag><c:address-data>{raw}</c:address-data>")),
                };
                asked.map(one).collect()
            }
            _ => return Err(method.into()),
        };
        let body = format!(r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:carddav" xmlns:s="http://calendarserver.org/ns/">{list}</d:multistatus>"#);
        Ok(crate::dav::Resp { status: 207, body, ..Default::default() })
    }
}

/// One download as the caller does it, stopped after `groups` groups
fn download(s: &mut Store, http: &Dav, groups: usize) -> bool {
    let (ctag, token) = tokens(s, "a1/b1");
    let known: Vec<_> = s.cards.contacts.iter().map(|c| crate::caldav::Known { href: c.href.clone(), etag: c.etag.clone(), has_raw: true }).collect();
    let day = chrono::NaiveDate::default();
    let ask = crate::caldav::SyncIn { cal: HOME, ctag: &ctag, sync_token: &token, known: &known, from: day, to: day, daily: false };
    let mut n = 0;
    let out = crate::caldav::sync_book(http, &ask, &mut |g| {
        s.take_cards("a1/b1", g);
        n += 1;
        n < groups
    })
    .unwrap();
    s.take_cards("a1/b1", &out);
    s.set_book_state("a1/b1", (&ctag, &token), &out);
    out.complete
}

/// 60 cards at the server; Ada, new here, is the last of them, at `theirs`
fn renamed_among_many() -> (Store, i64, String, Dav) {
    let (s, a, _, out) = renamed();
    let theirs = format!("{HOME}z.vcf");
    let mut http = Dav::default();
    for i in 0..59 {
        let (h, e, raw) = card(&format!("{i:02}"), &format!("N{i:02}"), &[&format!("70{i:02}")]);
        http.cards.insert(h, (e, raw));
    }
    http.cards.insert(theirs.clone(), ("e7".into(), out.fetched[0].2.clone()));
    (s, a, theirs, http)
}

#[test]
fn a_download_cut_short_is_no_proof() {
    // after the first of two groups, or complete but for one card
    for bad in [false, true] {
        let start = || {
            let (s, a, theirs, mut http) = renamed_among_many();
            if bad {
                http.bad = theirs.clone();
            }
            (s, a, theirs, http)
        };
        let cut = if bad { 9 } else { 1 };
        // the star
        let (mut s, a, theirs, mut http) = start();
        assert!(!download(&mut s, &http, cut));
        let mut s = again(&s);
        assert_eq!(id(&s, "Ada"), a);
        http.bad.clear();
        assert!(download(&mut s, &http, 9));
        let c = s.cards.contacts.iter().find(|c| c.id == a).unwrap();
        assert_eq!((id(&s, "Ada"), c.favorite, &c.href, c.unseen, names(&s).len()), (a, true, &theirs, false, 60));

        // an edit and a delete that wait, asked for before each download
        for delete in [false, true] {
            let (mut s, a, theirs, mut http) = start();
            if delete {
                s.remove_person(a);
            } else {
                s.save_person(a, "", edit("Ada L.", &[("1", Some(0))]));
            }
            let q = seq(&s);
            for _ in 0..2 {
                s.card_sent(q);
                assert!(!s.card_gone(q));
                assert!(!download(&mut s, &http, cut));
                s = again(&s);
            }
            http.bad.clear();
            assert!(download(&mut s, &http, 9));
            assert_eq!((&s.data.card_changes[0].href, s.data.card_changes[0].contact), (&theirs, a));
            assert_eq!(names(&s).iter().filter(|n| n.starts_with("Ada")).collect::<Vec<_>>(), if delete { vec![] } else { vec![&"Ada L."] });
        }
    }
}

#[test]
fn gone_when_the_download_is_complete() {
    let (mut s, _, theirs, mut http) = renamed_among_many();
    http.cards.remove(&theirs);
    assert!(!download(&mut s, &http, 1));
    assert_eq!(id(&s, "Ada"), s.cards.contacts[0].id);
    assert!(download(&mut s, &http, 9));
    assert_eq!(names(&s).len(), 59);

    // one without the flag goes at once, also when the rest is missing
    let (mut s, _, _, _) = renamed();
    let ours = ours_of(&s);
    s.cards.contacts[0].unseen = false;
    s.take_cards("a1/b1", &removed(&[&ours]));
    assert!(s.cards.contacts.is_empty());
}

#[test]
fn what_a_sync_leaves_behind() {
    let end = |ctag: &str, token: &str, complete| SyncOut { ctag: ctag.into(), sync_token: token.into(), complete, ..Default::default() };
    let flags = |s: &Store| (s.cards.contacts[0].unseen, s.data.card_changes[0].unseen);
    let start = |ctag: &str, token: &str| {
        let (mut s, a, _, _) = renamed();
        s.save_person(a, "", edit("Ada L.", &[("1", Some(0))]));
        (s.data.books[0].ctag, s.data.books[0].sync_token) = (ctag.into(), token.into());
        s
    };
    let is = |c: &str, t: &str| (c.to_string(), t.to_string());
    // not complete: the tokens are stored, the flags stay, whatever it was
    for (c, t) in [("", ""), ("c1", "t1")] {
        let mut s = start(c, t);
        s.set_book_state("a1/b1", (c, t), &end("", t, false));
        assert_eq!((tokens(&s, "a1/b1"), flags(&s)), (is("", t), (true, true)));
        // complete: a list of changes as good as a whole one
        s.set_book_state("a1/b1", ("", t), &end("c2", "t2", true));
        assert_eq!((tokens(&s, "a1/b1"), flags(&s)), (is("c2", "t2"), (false, false)));
    }
    // `compare_all` while it was under way, with a token and with a ctag only
    for (c, t) in [("c1", "t1"), ("c1", "")] {
        let mut s = start(c, t);
        s.compare_all("a1/b1");
        s.set_book_state("a1/b1", (c, t), &end("c2", "t2", true));
        assert_eq!((tokens(&s, "a1/b1"), flags(&s)), (is("", ""), (true, true)));
    }
}

#[test]
fn a_later_answer_names_no_address() {
    let (mut s, a, theirs, out) = renamed();
    s.save_person(a, "", edit("Ada L.", &[("1", Some(0))]));
    let q = seq(&s);
    s.card_sent(q);
    s.card_done(q, "e2", &shown("Ada L.", &["1"]));
    assert!(again(&s).cards.contacts[0].unseen);
    s.take_cards("a1/b1", &out);
    assert_eq!((id(&s, "Ada"), &s.cards.contacts[0].href, s.cards.contacts.len()), (a, &theirs, 1));
}

#[test]
fn changes_without_an_end_are_no_proof() {
    let (mut s, a, theirs, out) = renamed();
    s.save_person(a, "", edit("Ada L.", &[("1", Some(0))]));
    let ours = ours_of(&s);
    let (c, t) = tokens(&s, "a1/b1");
    let end = SyncOut { removed: vec![ours], sync_token: "t2".into(), complete: true, more: true, ..Default::default() };
    s.take_cards("a1/b1", &end);
    s.set_book_state("a1/b1", (&c, &t), &end);
    // it goes on from the new token, and the flags stay
    assert_eq!(tokens(&s, "a1/b1").1, "t2");
    assert!(s.cards.contacts[0].unseen && s.data.card_changes[0].unseen && !s.cards.contacts[0].etag.is_empty());
    s.take_cards("a1/b1", &out);
    assert_eq!((id(&s, "Ada L."), &s.cards.contacts[0].href, s.cards.contacts.len()), (a, &theirs, 1));
}

#[test]
fn a_number_written_in_another_way() {
    let mut s = with_book();
    let a = s.save_person(0, "a1/b1", edit("Ada", &[("5 6", None), ("7 8", None)])).unwrap();
    let q = seq(&s);
    s.card_sent(q);
    s.save_person(a, "", edit("Ada L.", &[("5 6", Some(0)), ("7-8", Some(1)), ("9", None)]));
    let c = &s.data.card_changes[0];
    // the first stays as the server writes it, the second the person changed
    assert_eq!(c.edit_for(&shown("Ada", &["56", "78"])), Some(edit("Ada L.", &[("56", Some(0)), ("7-8", Some(1)), ("9", None)])));
    // not another name, kind, number, or order
    for x in [shown("Ada K.", &["56", "78"]), shown("Ada", &["56"]), shown("Ada", &["78", "56"]), shown("Ada", &["56", "79"])] {
        assert_eq!(c.edit_for(&x), None);
    }
    // only what stands between the digits is writing
    let one = |n: &str| Shown { name: "Ada".into(), numbers: vec![PhoneNumber::new(n, "mobile")] };
    assert!(alike(&one("+39 (333) 12-34.56/7"), &one("+393331234567")));
    for (a, b) in [("+39 333 1234567", "333 1234567"), ("0039333123456", "+39333123456"), ("*21#", "#21#"), ("*21#", "21"), ("12,3", "123")] {
        assert!(!alike(&one(a), &one(b)), "{a} {b}");
    }
    let mut x = shown("Ada", &["56", "78"]);
    x.numbers[0].label = "work".into();
    assert_eq!(c.edit_for(&x), None);

    // what the change was made on is not ours: written in another way,
    // somebody did that
    let mut s = with_book();
    s.take_cards("a1/b1", &fetched(vec![card("x", "Ada", &["5 6"])]));
    s.remove_person(id(&s, "Ada"));
    assert_eq!(s.data.card_changes[0].edit_for(&shown("Ada", &["56"])), None);
}
