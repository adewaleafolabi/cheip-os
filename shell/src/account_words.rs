//! What an account's questions and messages say: how many changes wait, what
//! is lost with a part of it and what comes back. `ctl_accounts` shows them.

use crate::ctl_caldav::Part;
use crate::i18n::{tr, trf};
use crate::store::{Data, Event, Pending, Removed};

/// The changes of one part of an account that the server does not have yet,
/// by what becomes of them when that part goes
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct Waits {
    lost: usize,
    /// New ones that are the phone's own again
    kept: usize,
    /// ...that were sent, and nobody knows if they arrived
    kept_sent: usize,
    /// Events from another account, back in their calendar there
    moved: usize,
    moved_sent: usize,
}

/// What comes back though the server may have it: it was sent, and the
/// answer is missing. Read before the part goes
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Unanswered {
    events: Vec<i64>,
    people: Vec<String>,
}

pub fn unanswered(d: &Data, id: &str) -> Unanswered {
    let events = copies_back(d, id).filter(|c| c.sent).filter_map(|c| c.event).collect();
    let people = contacts_back(d, id).filter(|c| c.1).map(|c| c.0.to_string()).collect();
    Unanswered { events, people }
}

fn ours(d: &Data, id: &str, cal: &str) -> bool {
    d.account_cals.iter().any(|c| c.id == cal && c.account == id)
}

/// A change in the account's calendars whose event does not go with it
struct Back<'a> {
    change: &'a Pending,
    /// it goes to another account's calendar, not to the phone
    moved: bool,
    sent: bool,
    event: Option<i64>,
}

/// Those `Store::calendars_off` and `remove_account` give back
fn copies_back<'a>(d: &'a Data, id: &'a str) -> impl Iterator<Item = Back<'a>> {
    let tried = |p: &Pending| p.tried || !p.sent.is_empty();
    d.pending.iter().filter(move |p| p.moved.is_none() && ours(d, id, &p.cal)).filter_map(move |p| {
        // the deletes held back until this copy is on the server
        let held = || d.pending.iter().filter(|h| h.moved.as_ref().is_some_and(|m| m.cal == p.cal && m.href == p.href));
        let moved = held().any(|h| !ours(d, id, &h.cal));
        let event = d.events.iter().find(|e| e.cal == p.cal && e.href == p.href).map(|e| e.id);
        // sent to another calendar of the account first: it may be there
        let sent = tried(p) || held().any(|h| ours(d, id, &h.cal) && tried(h));
        (moved || (p.own && p.is_new)).then_some(Back { change: p, moved, sent, event })
    })
}

/// The contacts that are the phone's own again: the name, and whether it was
/// sent
fn contacts_back<'a>(d: &'a Data, id: &'a str) -> impl Iterator<Item = (&'a str, bool)> {
    let ours = move |book: &str| d.books.iter().any(|b| b.id == book && b.account == id);
    d.contacts.iter().filter(move |c| ours(&c.going)).map(|c| {
        let sent = d.card_changes.iter().any(|w| w.contact == c.id && w.book == c.going && !w.sent.is_empty());
        (c.name.as_str(), sent)
    })
}

/// Changes of the calendars that go with the account, and those that do not:
/// an event on its way into it from the phone, or from another account,
/// comes back
fn unsent(d: &Data, id: &str) -> Waits {
    let mut w = Waits::default();
    let back: Vec<Back> = copies_back(d, id).collect();
    for b in &back {
        match (b.moved, b.sent) {
            (true, false) => w.moved += 1,
            (true, true) => w.moved_sent += 1,
            // without its event nothing comes back
            _ if b.event.is_none() => {}
            (false, false) => w.kept += 1,
            (false, true) => w.kept_sent += 1,
        }
    }
    // a move inside the account is two changes: the copy stands for both
    let half = |p: &Pending| p.moved.as_ref().is_some_and(|m| ours(d, id, &m.cal));
    w.lost = d.pending.iter().filter(|p| ours(d, id, &p.cal) && !half(p) && !back.iter().any(|b| b.change.seq == p.seq)).count();
    w
}

/// The same for its contacts: one the server does not have yet comes back
fn unsent_cards(d: &Data, id: &str) -> Waits {
    let ours = |book: &str| d.books.iter().any(|b| b.id == book && b.account == id);
    let kept_sent = contacts_back(d, id).filter(|c| c.1).count();
    Waits {
        lost: d.card_changes.iter().filter(|c| ours(&c.book) && !c.is_new).count(),
        kept: contacts_back(d, id).count() - kept_sent,
        kept_sent,
        ..Default::default()
    }
}

/// A sentence for what is lost and for each way back, below a question.
/// `both`: as for `lost_text`
fn waits_text(part: Part, both: bool, w: Waits) -> Vec<String> {
    let text = |n: usize, one: fn() -> String, many: fn(&str) -> String| match n {
        0 => None,
        1 => Some(one()),
        n => Some(many(&n.to_string())),
    };
    let (kept, kept_sent) = match part {
        Part::Calendar => (
            text(w.kept, || tr("1 new event was not sent yet. It is kept on this phone."), |n| trf("%1 new events were not sent yet. They are kept on this phone.", &[n])),
            text(w.kept_sent, || tr("1 new event may be on the server too. It is kept on this phone."), |n| trf("%1 new events may be on the server too. They are kept on this phone.", &[n])),
        ),
        Part::Contacts => (
            text(w.kept, || tr("1 new contact was not sent yet. It is kept on this phone."), |n| trf("%1 new contacts were not sent yet. They are kept on this phone.", &[n])),
            text(w.kept_sent, || tr("1 new contact may be on the server too. It is kept on this phone."), |n| trf("%1 new contacts may be on the server too. They are kept on this phone.", &[n])),
        ),
    };
    let moved = text(w.moved, || tr("1 event was not moved yet. It goes back to where it was."), |n| trf("%1 events were not moved yet. They go back to where they were.", &[n]));
    let moved_sent = text(w.moved_sent, || tr("1 event may have been moved on the server too. It goes back to where it was."), |n| trf("%1 events may have been moved on the server too. They go back to where they were.", &[n]));
    [lost_text(part, both, w.lost), kept, kept_sent, moved, moved_sent].into_iter().flatten().collect()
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
pub fn question(d: &Data, id: &str) -> Option<(String, String)> {
    let a = d.accounts.iter().find(|a| a.id == id)?;
    let text = format!("{}\n{}", a.user, leaves_text(a.cal, a.contacts));
    let waits = [waits_text(Part::Calendar, a.contacts, unsent(d, id)), waits_text(Part::Contacts, true, unsent_cards(d, id))].concat();
    let text = if waits.is_empty() { text } else { format!("{text}\n\n{}", waits.join("\n")) };
    Some((trf("Remove %1?", &[&a.label]), text))
}

/// The question before a part is switched off. None: nothing waits to be
/// sent, so there is nothing to ask
pub fn off_question(d: &Data, id: &str, part: Part) -> Option<(String, String)> {
    let a = d.accounts.iter().find(|a| a.id == id)?;
    let (title, leaves, waits) = match part {
        Part::Calendar => (tr("Turn off Calendar?"), leaves_text(true, false), unsent(d, id)),
        Part::Contacts => (tr("Turn off Contacts?"), leaves_text(false, true), unsent_cards(d, id)),
    };
    let waits = waits_text(part, true, waits);
    (!waits.is_empty()).then(|| (title, format!("{}\n{leaves}\n\n{}", a.user, waits.join("\n"))))
}

/// The words for the contacts that are the phone's own again. `sent`: the
/// server may have them
fn back_people(names: &[String], sent: bool) -> Option<String> {
    let few = names.iter().take(3).map(|n| format!("“{n}”")).collect::<Vec<_>>().join(", ");
    let many = |who: &str| if sent { trf("%1 may be on the server too. They are kept on this phone.", &[who]) } else { trf("%1 were not on the server yet. They are kept on this phone.", &[who]) };
    match names.len() {
        0 => None,
        1 => Some(kept_text(&names[0], sent)),
        2 | 3 => Some(many(&few)),
        n => Some(many(&trf("%1 and %2 more", &[&few, &(n - 3).to_string()]))),
    }
}

/// One that is the phone's own again
fn kept_text(name: &str, sent: bool) -> String {
    if sent {
        trf("“%1” may be on the server too. It is kept on this phone.", &[name])
    } else {
        trf("“%1” was not on the server yet. It is kept on this phone.", &[name])
    }
}

/// The words for the events that came back. `sent`: the ids of those that
/// the server may have
fn back_text(d: &Data, back: &[Event], sent: &[i64]) -> Vec<String> {
    if back.len() > 3 {
        let n = back.len().to_string();
        return vec![if back.iter().any(|e| sent.contains(&e.id)) {
            trf("%1 events are back where they were. Some may be on the server too.", &[&n])
        } else {
            trf("%1 events were not on the server yet. They are back where they were.", &[&n])
        }];
    }
    let name = |cal: &str| d.account_cals.iter().find(|c| c.id == cal).map(|c| c.name.clone());
    back.iter()
        .map(|e| match (name(&e.cal), sent.contains(&e.id)) {
            (Some(cal), false) => trf("“%1” was not moved yet. It is back in %2.", &[&e.title, &cal]),
            (Some(cal), true) => trf("“%1” may have been moved on the server too. It is back in %2.", &[&e.title, &cal]),
            (None, sent) => kept_text(&e.title, sent),
        })
        .collect()
}

/// What to tell when a part is off or the account gone. `sent`: as it was
/// before
pub fn came_back(d: &Data, gone: &Removed, sent: &Unanswered) -> Vec<String> {
    let mut v = back_text(d, &gone.back, &sent.events);
    let (maybe, not): (Vec<String>, Vec<String>) = gone.contacts.iter().cloned().partition(|n| sent.people.contains(n));
    v.extend(back_people(&not, false));
    v.extend(back_people(&maybe, true));
    v
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::super::{status_of, turn_off, Form};
    use super::*;
    use crate::caldav::Found;
    use crate::calsync;
    use crate::store::Store;
    use chrono::Local;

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
        let kept = "1 new contact was not sent yet. It is kept on this phone.";
        assert_eq!(question(&s.data, "a1").unwrap().1, format!("{plain}\n\n{kept}"));
        s.queue(pending("a1/c1", "1"));
        for n in 90..92 {
            s.data.card_changes.push(crate::store::CardChange { seq: n, contact: n, book: "a1/b1".into(), op: "put".into(), ..Default::default() });
        }
        assert_eq!(question(&s.data, "a1").unwrap().1, format!("{plain}\n\n1 change to an event was not sent yet. It will be lost.\n2 changes to contacts were not sent yet. They will be lost.\n{kept}"));
        s.contacts_off("a1");
        s.data.accounts[0].cal = false;
        assert!(question(&s.data, "a1").unwrap().1.starts_with("ada\nNothing is deleted on the server."));
    }

    /// The event goes to `cal`, as with the sheet's Save
    fn move_to(s: &mut Store, id: i64, cal: &str) {
        let was = s.data.events.iter().find(|e| e.id == id).unwrap().clone();
        let ch = calsync::Change::touched(&was, &was.time, &was.title, None, cal).unwrap();
        let wait = calsync::waiting(s, &was);
        let raw = format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:{}\r\nDTSTART:20270310T090000\r\nDTEND:20270310T100000\r\nSUMMARY:{}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n", was.uid, was.title);
        let base = match &wait {
            Some((_, body, etag)) => Some((etag.clone(), body.clone())),
            None if was.cal.is_empty() => None,
            None => Some(("\"e\"".to_string(), raw)),
        };
        let to = s.data.account_cals.iter().find(|c| c.id == cal).cloned();
        let calsync::Prepared::Ready(r) = calsync::prepare(&was, base.as_ref(), &ch, to.as_ref(), "", "20270101T000000Z", wait.is_some()) else { panic!("not ready") };
        assert_eq!(calsync::commit(s, &was, &wait, *r), calsync::Applied::Done);
    }
    /// a1 with "Home" and "Work", a2 with "Bobs", and an event on the server
    /// in each of the first and the last
    fn two() -> (Store, [String; 3], [i64; 2]) {
        let mut s = Store::memory(Data::default());
        keep(&mut s, &form("https://dav.example.org/"), &found(&["Home", "Work"]), |_| true).unwrap();
        keep(&mut s, &Form { user: "bob".into(), ..form("https://dav.example.org/") }, &Found { principal: "https://dav.example.org/p/bob/".into(), ..found(&["Bobs"]) }, |_| true).unwrap();
        let cals: Vec<String> = s.data.account_cals.iter().map(|c| c.id.clone()).collect();
        let ids = [0, 2].map(|n| {
            let id = s.add_event_full("2027-03-10", "09:00", ["Tea", "", "Dentist"][n], 0);
            let e = s.data.events.iter_mut().find(|e| e.id == id).unwrap();
            (e.end, e.cal, e.href, e.uid) = ("10:00".into(), cals[n].clone(), format!("{}{n}.ics", s.data.account_cals[n].href), format!("uid-{n}"));
            id
        });
        (s, cals.try_into().unwrap(), ids)
    }
    fn copy(s: &Store) -> Store {
        Store::memory(serde_json::from_value(serde_json::to_value(&s.data).unwrap()).unwrap())
    }
    /// What the two questions say below the plain text, and what is told when
    /// the part is off, with the events that came back
    fn said(s: &Store) -> (Vec<String>, Vec<String>, Vec<(String, String)>) {
        let waits = |q: Option<(String, String)>| -> Vec<String> { q.and_then(|q| Some(q.1.split_once("\n\n")?.1.lines().map(String::from).collect())).unwrap_or_default() };
        let ask = waits(off_question(&s.data, "a1", Part::Calendar));
        // the same in both, but for the words of an account with no contacts
        let all = waits(question(&s.data, "a1"));
        assert_eq!(all.len(), ask.len(), "{all:?} {ask:?}");
        let mut off = copy(s);
        let before = unanswered(&off.data, "a1");
        let gone = turn_off(&mut off, "a1", Part::Calendar);
        let mut removed = copy(s);
        assert_eq!(removed.remove_account("a1").back, gone.back);
        let back = gone.back.iter().map(|e| (e.title.clone(), e.cal.clone())).collect();
        (ask, came_back(&off.data, &gone, &before), back)
    }

    #[test]
    fn a_move_inside_the_account_is_one_change_and_lost() {
        let (mut s, [_, work, _], [tea, _]) = two();
        move_to(&mut s, tea, &work);
        assert_eq!(s.data.pending.len(), 2, "both halves wait");
        assert_eq!(said(&s), (vec!["1 change to an event was not sent yet. It will be lost.".into()], vec![], vec![]));
        assert!(question(&s.data, "a1").unwrap().1.ends_with("\n\n1 change made on this phone was not sent yet. It will be lost."));
    }

    #[test]
    fn an_event_of_another_account_goes_back_there() {
        let (mut s, [home, work, bobs], [_, dentist]) = two();
        move_to(&mut s, dentist, &home);
        let there = (vec!["1 event was not moved yet. It goes back to where it was.".to_string()], vec!["“Dentist” was not moved yet. It is back in Bobs.".to_string()], vec![("Dentist".to_string(), bobs)]);
        assert_eq!(said(&s), there);
        // and moved on, inside the account
        let id = s.data.events.iter().find(|e| e.title == "Dentist").unwrap().id;
        move_to(&mut s, id, &work);
        assert_eq!(said(&s), there);
        // sent, and no answer came
        s.data.pending.iter_mut().filter(|p| p.moved.is_none()).for_each(|p| p.tried = true);
        let (ask, told, _) = said(&s);
        assert_eq!(ask, ["1 event may have been moved on the server too. It goes back to where it was."]);
        assert_eq!(told, ["“Dentist” may have been moved on the server too. It is back in Bobs."]);
    }

    #[test]
    fn an_event_of_the_phones_own_is_kept() {
        let (mut s, [home, ..], _) = two();
        let own = s.add_event_full("2027-03-11", "10:00", "Mine", 0);
        move_to(&mut s, own, &home);
        let back = vec![("Mine".to_string(), String::new())];
        assert_eq!(said(&s), (vec!["1 new event was not sent yet. It is kept on this phone.".into()], vec!["“Mine” was not on the server yet. It is kept on this phone.".into()], back.clone()));
        s.data.pending[0].tried = true;
        assert_eq!(said(&s), (vec!["1 new event may be on the server too. It is kept on this phone.".into()], vec!["“Mine” may be on the server too. It is kept on this phone.".into()], back));
        // deleted after that: its delete is lost, and nothing comes back
        let e = s.data.events.iter().find(|e| e.title == "Mine").unwrap().clone();
        s.data.events.retain(|x| x.id != e.id);
        s.queue(Pending { cal: e.cal, href: e.href, op: "delete".into(), ..Default::default() });
        assert_eq!(said(&s), (vec!["1 change to an event was not sent yet. It will be lost.".into()], vec![], vec![]));
        // more than three are not named
        let many: Vec<_> = (0..4).map(|n| Event { id: n, title: n.to_string(), ..blank() }).collect();
        assert_eq!(back_text(&s.data, &many, &[2]), ["4 events are back where they were. Some may be on the server too."]);
    }

    #[test]
    fn a_contact_that_was_sent_may_be_there() {
        let mut s = with_both();
        for name in ["Ada", "Bob", "Cy"] {
            s.save_person(0, "a1/b1", ada(name)).unwrap();
        }
        for c in &mut s.data.card_changes[1..] {
            c.sent.push(crate::store::Sent::Delete);
        }
        let ask = off_question(&s.data, "a1", Part::Contacts).unwrap().1;
        let lines = "1 new contact was not sent yet. It is kept on this phone.\n2 new contacts may be on the server too. They are kept on this phone.";
        assert!(ask.ends_with(&format!("\n\n{lines}")), "{ask}");
        assert!(question(&s.data, "a1").unwrap().1.ends_with(&format!("\n\n{lines}")));
        let before = unanswered(&s.data, "a1");
        let gone = turn_off(&mut s, "a1", Part::Contacts);
        assert_eq!(came_back(&s.data, &gone, &before), ["“Ada” was not on the server yet. It is kept on this phone.", "“Bob”, “Cy” may be on the server too. They are kept on this phone."]);
    }

    #[test]
    fn contacts_that_came_back_are_named() {
        let names = |n: &[&str]| back_people(&n.iter().map(|n| n.to_string()).collect::<Vec<_>>(), false);
        assert_eq!(names(&[]), None);
        assert_eq!(names(&["Ada"]).as_deref(), Some("“Ada” was not on the server yet. It is kept on this phone."));
        assert_eq!(names(&["Ada", "Bob"]).as_deref(), Some("“Ada”, “Bob” were not on the server yet. They are kept on this phone."));
        assert_eq!(names(&["Ada", "Bob", "Cy", "Di", "Ed"]).as_deref(), Some("“Ada”, “Bob”, “Cy” and 2 more were not on the server yet. They are kept on this phone."));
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
        assert!(back_text(&s.data, &[], &[]).is_empty());
        assert_eq!(back_text(&s.data, &[e("Tea", ""), e("Dentist", &cal)], &[]), ["“Tea” was not on the server yet. It is kept on this phone.", "“Dentist” was not moved yet. It is back in Home."]);
        let many: Vec<_> = (0..4).map(|n| e(&n.to_string(), "")).collect();
        assert_eq!(back_text(&s.data, &many, &[]), ["4 events were not on the server yet. They are back where they were."]);
    }
    fn blank() -> crate::store::Event {
        let mut s = Store::memory(Data::default());
        s.add_event_full("2026-12-28", "09:00", "x", 0);
        s.data.events.remove(0)
    }
}
