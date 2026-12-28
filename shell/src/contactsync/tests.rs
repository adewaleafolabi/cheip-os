use super::*;
use crate::calcache::Item;
use crate::dav::Resp;
use crate::drafts::tests::STOP;
use crate::store::{AddressBook, Data, PhoneNumber};
use crate::vcard::{Edit, Wanted};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

mod random;

const HOST: &str = "https://dav.example.test";
const HOME_PATH: &str = "/card/";
const BOOK: &str = "a1/b1";

fn path(n: &str) -> String {
    format!("/card/home/{n}.vcf")
}

/// A card as another app writes it, with lines the phone does not show
fn text(n: &str, name: &str, numbers: &[&str]) -> String {
    let tel: String = numbers.iter().map(|t| format!("TEL;TYPE=CELL:{t}\r\n")).collect();
    format!("BEGIN:VCARD\r\nVERSION:3.0\r\nUID:uid-{n}\r\nFN:{name}\r\nN:;{name};;;\r\n{tel}EMAIL:{n}@example.test\r\nX-NOTE:keep me\r\nEND:VCARD\r\n")
}

fn shown(name: &str, numbers: &[&str]) -> Shown {
    Shown { name: name.into(), numbers: numbers.iter().map(|n| PhoneNumber::new(n, "mobile")).collect() }
}

// ---- a small CardDAV server ----

#[derive(Clone, Debug)]
struct Call {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Call {
    fn header(&self, k: &str) -> &str {
        self.headers.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str()).unwrap_or("")
    }

    fn kind(&self) -> &'static str {
        match self.method.as_str() {
            "PUT" => "put",
            "DELETE" => "delete",
            "GET" => "get",
            "PROPFIND" if self.body.contains("resourcetype") => "list",
            "PROPFIND" if self.body.contains("getcontentlength") => "props",
            "PROPFIND" if self.body.contains("getetag") => "etags",
            "PROPFIND" => "state",
            _ if self.body.contains("sync-collection") => "delta",
            _ => "cards",
        }
    }
}

/// What happens to one request instead of the server's own answer
enum Fault {
    Status(u16),
    /// done on the server, but the answer never comes
    Lost,
    /// never got there
    Down,
    TooBig,
    /// all well: for the ones after it
    None,
}

/// Something that happens after the answer to a request of this kind
type During<'a> = (&'static str, Box<dyn Fn(&Server<'a>) + 'a>);

#[derive(Default)]
struct Server<'a> {
    /// path → etag, text
    items: RefCell<BTreeMap<String, Copy>>,
    /// what changed when: its length is the sync token
    log: RefCell<Vec<String>>,
    faults: RefCell<VecDeque<(&'static str, Fault)>>,
    calls: RefCell<Vec<Call>>,
    /// PUT answers carry no etag
    shy: Cell<bool>,
    /// writes numbers without spaces, whatever it gets
    tidy: Cell<bool>,
    /// keeps new cards under addresses of its own
    own: Cell<bool>,
    /// writes the names of cards in its lists in another way
    odd: Cell<bool>,
    /// takes a second card with the same UID
    twins: Cell<bool>,
    /// its lists have a card in another version (3.0 for a 4.0 one), where a
    /// `\:` of the card reads differently
    converts: Cell<bool>,
    /// its lists have an etag, and no text that can be read
    blank: Cell<bool>,
    /// gives new cards a UID of its own
    renames: Cell<bool>,
    /// the books listed; empty: just "home"
    books: RefCell<Vec<&'static str>>,
    during: RefCell<VecDeque<During<'a>>>,
}

impl<'a> Server<'a> {
    fn set(&self, path: &str, raw: &str) -> String {
        self.log.borrow_mut().push(path.into());
        let etag = format!("\"v{}\"", self.log.borrow().len());
        self.items.borrow_mut().insert(path.into(), (etag.clone(), raw.into()));
        etag
    }
    fn card(&self, n: &str, name: &str, numbers: &[&str]) {
        self.set(&path(n), &text(n, name, numbers));
    }
    fn drop_card(&self, path: &str) {
        self.items.borrow_mut().remove(path);
        self.log.borrow_mut().push(path.into());
    }
    fn raw(&self, n: &str) -> Option<String> {
        self.items.borrow().get(&path(n)).map(|x| x.1.clone())
    }
    /// What each card shows, by name
    fn all(&self) -> Vec<Shown> {
        let mut v: Vec<Shown> = self.items.borrow().values().map(|(_, raw)| vcard::read(raw).unwrap().1).collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }
    fn fail(&self, kind: &'static str, f: Fault) {
        self.faults.borrow_mut().push_back((kind, f));
    }
    fn then(&self, kind: &'static str, f: impl Fn(&Server<'a>) + 'a) {
        self.during.borrow_mut().push_back((kind, Box::new(f)));
    }
    fn count(&self, kind: &str) -> usize {
        self.calls.borrow().iter().filter(|c| c.kind() == kind).count()
    }
    /// The conditions of the PUTs and DELETEs
    fn conditions(&self) -> Vec<(String, String)> {
        self.calls.borrow().iter().filter(|c| matches!(c.kind(), "put" | "delete")).map(|c| (c.header("If-Match").into(), c.header("If-None-Match").into())).collect()
    }

    fn answer(&self, c: &Call) -> (u16, String, String) {
        let say = |status: u16| (status, String::new(), String::new());
        let ok = |inner: String| (207, String::new(), format!(r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:carddav" xmlns:cs="http://calendarserver.org/ns/">{inner}</d:multistatus>"#));
        let prop = |path: &str, p: String| format!("<d:response><d:href>{path}</d:href><d:propstat><d:prop>{p}</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>");
        let gone = |path: &str| format!("<d:response><d:href>{path}</d:href><d:status>HTTP/1.1 404 Not Found</d:status></d:response>");
        let spelt = |p: &String| if self.odd.get() { p.replace(".vcf", "%2Evcf") } else { p.clone() };
        let books = self.books.borrow().clone();
        let books = if books.is_empty() { vec!["home"] } else { books };
        if c.kind() == "list" {
            return ok(books.iter().map(|n| prop(&format!("{HOME_PATH}{n}/"), format!("<d:resourcetype><d:collection/><c:addressbook/></d:resourcetype><d:displayname>{n}</d:displayname>"))).collect());
        }
        if !books.iter().any(|n| c.path.starts_with(&format!("{HOME_PATH}{n}/"))) {
            return say(404);
        }
        let n = self.log.borrow().len();
        let now = self.items.borrow().get(&c.path).cloned();
        let blocked = (c.header("If-None-Match") == "*" && now.is_some())
            || match c.header("If-Match") {
                "" => false,
                "*" => now.is_none(),
                m => now.as_ref().is_some_and(|x| x.0 != m) || (now.is_none() && c.kind() == "put"),
            };
        match (c.kind(), now) {
            ("put" | "delete", _) if blocked => say(412),
            ("put", now) => {
                let (uid, _) = vcard::read(&c.body).expect("a card");
                let twin = self.items.borrow().iter().any(|(p, (_, raw))| *p != c.path && vcard::read(raw).unwrap().0 == uid);
                if twin && !self.twins.get() {
                    return say(409);
                }
                let path = if self.own.get() && now.is_none() { path(&format!("own{n}")) } else { c.path.clone() };
                let raw = if self.tidy.get() { c.body.split_inclusive('\n').map(|l| if l.starts_with("TEL") { l.replace(' ', "") } else { l.into() }).collect() } else { c.body.clone() };
                let raw = if self.renames.get() && now.is_none() { raw.replace(&format!("UID:{uid}"), &format!("UID:own{n}")) } else { raw };
                let etag = self.set(&path, &raw);
                (if now.is_some() { 204 } else { 201 }, if self.shy.get() { String::new() } else { etag }, String::new())
            }
            ("get" | "delete", None) => say(404),
            ("get", Some((etag, raw))) => (200, etag, raw),
            ("delete", _) => {
                self.drop_card(&c.path);
                say(204)
            }
            ("props", None) => say(404),
            ("props", Some((etag, raw))) => ok(prop(&c.path, format!("<d:getetag>{etag}</d:getetag><d:getcontentlength>{}</d:getcontentlength>", raw.len()))),
            ("state", _) => ok(prop(&c.path, format!("<d:sync-token>{n}</d:sync-token>"))),
            ("etags", _) => ok(self.items.borrow().iter().filter(|(p, _)| p.starts_with(&c.path)).map(|(p, (e, _))| prop(&spelt(p), format!("<d:getetag>{e}</d:getetag>"))).collect()),
            ("delta", _) => {
                let from: usize = c.body.split("<d:sync-token>").nth(1).unwrap().split('<').next().unwrap().parse().unwrap();
                let changed: BTreeSet<String> = self.log.borrow()[from..].iter().filter(|p| p.starts_with(&c.path)).cloned().collect();
                let each = changed.iter().map(|p| match self.items.borrow().get(p) {
                    Some((e, _)) => prop(p, format!("<d:getetag>{e}</d:getetag>")),
                    None => gone(p),
                });
                ok(each.collect::<String>() + &format!("<d:sync-token>{n}</d:sync-token>"))
            }
            _ => {
                let asked = c.body.split("<d:href>").skip(1).map(|p| p.split("</d:href>").next().unwrap());
                ok(asked
                    .map(|p| match self.items.borrow().get(&p.replace("%2E", ".")) {
                        Some((e, raw)) => {
                            let raw = if self.blank.get() { "?".into() } else if self.converts.get() { raw.replace("\\:", "\\\\:") } else { raw.clone() };
                            prop(p, format!("<d:getetag>{e}</d:getetag><c:address-data>{raw}</c:address-data>"))
                        }
                        None => gone(p),
                    })
                    .collect())
            }
        }
    }
}

impl Http for Server<'_> {
    fn send(&self, method: &str, url: &str, headers: &[(&str, &str)], body: &str) -> Result<Resp, String> {
        let path = url::Url::parse(url).unwrap().path().to_string();
        let c = Call { method: method.into(), path, headers: headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), body: body.into() };
        self.calls.borrow_mut().push(c.clone());
        let first = self.faults.borrow().front().is_some_and(|f| f.0 == c.kind());
        let fault = if first { self.faults.borrow_mut().pop_front().map(|f| f.1) } else { None };
        let r = match fault {
            Some(Fault::Status(s)) => Ok((s, String::new(), String::new())),
            Some(Fault::Down) => Err("Connection Failed".into()),
            Some(Fault::TooBig) => return Ok(Resp { status: 200, too_big: true, ..Default::default() }),
            Some(Fault::Lost) => {
                self.answer(&c);
                Err("Network Error".into())
            }
            Some(Fault::None) | None => Ok(self.answer(&c)),
        };
        let now = self.during.borrow().front().is_some_and(|d| d.0 == c.kind());
        if let Some((_, f)) = now.then(|| self.during.borrow_mut().pop_front()).flatten() {
            f(self);
        }
        r.map(|(status, etag, body)| Resp { status, etag, body, ..Default::default() })
    }
}

// ---- a phone ----

struct Phone {
    store: RefCell<Store>,
    /// looks before the screen goes off
    left: Cell<i32>,
    /// the permission was taken away
    gone: Cell<bool>,
    now: Cell<i64>,
}

impl Desk for Phone {
    fn with<R: Send + 'static>(&self, f: impl FnOnce(&mut Store) -> R + Send + 'static) -> Option<R> {
        Some(f(&mut self.store.borrow_mut()))
    }
    fn go_on(&self) -> bool {
        self.left.set(self.left.get() - 1);
        self.left.get() >= 0 && !self.gone.get()
    }
    fn allowed(&self) -> bool {
        !self.gone.get()
    }
    fn load(&self, _: &str) -> Option<Vec<Item>> {
        panic!("that is for calendars")
    }
    fn save(&self, _: &str, _: &[Item]) -> bool {
        panic!("that is for calendars")
    }
    fn forget(&self, _: &[String]) {}
    fn show(&self) {}
}

fn account() -> Account {
    Account { user: "ada".into(), server: HOST.into(), card_home: format!("{HOST}{HOME_PATH}"), contacts: true, ..Default::default() }
}

/// The numbers of `had` stay in their places, others are new
fn edit(had: &Shown, name: &str, numbers: &[&str]) -> Edit {
    let from = |n: &str| had.numbers.iter().position(|x| x.number == n);
    Edit { name: name.into(), numbers: numbers.iter().map(|n| Wanted { number: n.to_string(), label: "mobile".into(), from: from(n) }).collect() }
}

impl Phone {
    fn new() -> Phone {
        let mut s = Store::memory(Data::default());
        s.add_account(account());
        Phone { store: RefCell::new(s), left: Cell::new(1000), gone: Cell::new(false), now: Cell::new(0) }
    }
    /// A phone and a server that have the same: Ada, with number 1
    fn with_ada<'a>() -> (Phone, Server<'a>) {
        let (p, h) = (Phone::new(), Server::default());
        h.card("ada", "Ada", &["1"]);
        p.well(&h);
        assert_eq!(p.names(), ["Ada"]);
        (p, h)
    }
    fn sync(&self, http: &Server) -> Outcome {
        http.calls.borrow_mut().clear();
        self.now.set(self.now.get() + 1000);
        run_guarded(http, self, "a1", self.now.get())
    }
    /// A sync with nothing to tell, and nothing left to do
    fn well(&self, http: &Server) {
        let o = self.sync(http);
        assert_eq!((o.toasts, o.error, o.next), (vec![], None, Pause::None));
        assert!(self.queue().is_empty());
        self.same(http);
    }
    /// Phone and server have the same
    fn same(&self, http: &Server) {
        let s = self.store.borrow();
        let phone: BTreeMap<String, (String, Shown)> = s.cards.contacts.iter().map(|c| (c.href[HOST.len()..].to_string(), (c.etag.clone(), Shown { name: c.name.clone(), numbers: c.numbers.clone() }))).collect();
        let server = http.items.borrow().iter().map(|(p, (e, raw))| (p.clone(), (e.clone(), vcard::read(raw).unwrap().1))).collect();
        assert_eq!(phone, server);
    }
    fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = self.store.borrow().people().map(|p| p.name.to_string()).collect();
        v.sort();
        v
    }
    fn find(&self, name: &str) -> (i64, Shown) {
        let s = self.store.borrow();
        let p = s.people().find(|p| p.name == name).unwrap_or_else(|| panic!("no {name}"));
        (p.id, Shown { name: p.name.into(), numbers: p.numbers.to_vec() })
    }
    fn edit(&self, name: &str, new: &str, numbers: &[&str]) {
        let (id, had) = self.find(name);
        assert_eq!(self.store.borrow_mut().save_person(id, "", edit(&had, new, numbers)), Some(id));
    }
    fn add(&self, name: &str, number: &str) -> i64 {
        self.store.borrow_mut().save_person(0, BOOK, edit(&Shown::default(), name, &[number])).unwrap()
    }
    fn delete(&self, name: &str) {
        let id = self.find(name).0;
        self.store.borrow_mut().remove_person(id);
    }
    fn queue(&self) -> Vec<CardChange> {
        self.store.borrow().data.card_changes.clone()
    }
    fn book(&self) -> AddressBook {
        self.store.borrow().data.books[0].clone()
    }
    fn account(&self) -> Account {
        self.store.borrow().data.accounts[0].clone()
    }
    /// Is the contact the phone's own?
    fn own(&self, name: &str) -> bool {
        self.store.borrow().people().any(|p| p.name == name && p.book.is_empty())
    }
}

const CHANGED: &str = "“Ada L.” was changed on the server. The server copy is kept.";

// ---- edits ----

#[test]
fn edit_keeps_a_new_email() {
    let (p, h) = Phone::with_ada();
    // on the server a new email and a photo since the last sync
    let raw = text("ada", "Ada", &["1"]).replace("EMAIL:ada@", "PHOTO:AAAA\r\nEMAIL:new@");
    let etag = h.set(&path("ada"), &raw);
    p.edit("Ada", "Ada", &["1", "2"]);
    p.well(&h);
    assert_eq!(h.conditions(), [(etag, String::new())]);
    assert_eq!(h.raw("ada").unwrap(), raw.replace("END:VCARD", "TEL;TYPE=CELL:2\r\nEND:VCARD"));
    let put = h.calls.borrow().iter().find(|c| c.kind() == "put").unwrap().clone();
    assert_eq!(put.header("Content-Type"), "text/vcard; charset=utf-8");
}

/// A phone and a server whose lists read differently from its cards
fn with_odd_ada<'a>() -> (Phone, Server<'a>) {
    let (p, h) = (Phone::new(), Server::default());
    h.converts.set(true);
    h.set(&path("ada"), &text("ada", r"Ada\: B", &["1", r"2\:3"]));
    p.sync(&h);
    assert_eq!(p.names(), [r"Ada\: B"]);
    (p, h)
}

/// Nextcloud: a list can read differently from the card itself. With the same
/// etag it is the same card, and nobody changed it
#[test]
fn a_card_that_reads_differently_in_a_list() {
    let start = with_odd_ada;
    let quiet = |p: &Phone, h: &Server| {
        let o = p.sync(h);
        assert_eq!((o.toasts, o.error, p.queue()), (vec![], None, vec![]));
    };
    // only what the person changed is another line
    let (p, h) = start();
    let raw = h.raw("ada").unwrap();
    p.edit(r"Ada\: B", r"Ada\: B", &["1", r"2\:3", "4"]);
    quiet(&p, &h);
    assert_eq!(h.raw("ada").unwrap(), raw.replace("END:VCARD", "TEL;TYPE=CELL:4\r\nEND:VCARD"));
    quiet(&p, &h);
    assert_eq!(h.count("put"), 0);
    let (p, h) = start();
    p.edit(r"Ada\: B", "Bea", &["1", r"2\:3", "5"]);
    quiet(&p, &h);
    let raw = h.raw("ada").unwrap();
    assert!(raw.contains("FN:Bea\r\n") && raw.contains("CELL:2\\:3\r\n") && raw.contains("CELL:5\r\n"), "{raw}");
    let (p, h) = start();
    p.delete(r"Ada\: B");
    quiet(&p, &h);
    assert_eq!((h.all(), p.names()), (vec![], vec![]));
    // a new etag: somebody did change it
    let (p, h) = start();
    p.edit(r"Ada\: B", "Bea", &["1"]);
    h.set(&path("ada"), &text("ada", r"Ada\: C", &["1"]));
    let o = p.sync(&h);
    let told = vec!["“Bea” was changed on the server. The server copy is kept.".to_string()];
    assert_eq!((o.toasts, h.count("put")), (told.clone(), 0));
    // a weak one says nothing about that
    let (p, h) = start();
    h.items.borrow_mut().get_mut(&path("ada")).unwrap().0 = "W/\"1\"".into();
    p.store.borrow_mut().compare_all(BOOK);
    p.sync(&h);
    p.edit(r"Ada\: B", "Bea", &["1"]);
    let o = p.sync(&h);
    assert_eq!((o.toasts, h.count("put")), (told, 0));
}

/// The phone stops after each file that is written while such a card is
/// changed: what the person did still goes up
#[test]
fn a_stop_while_a_card_reads_differently() {
    let dir = std::env::temp_dir().join(format!("cheip-reads-{}", std::process::id()));
    for delete in [false, true] {
        for files in 0..12 {
            let _ = std::fs::remove_dir_all(&dir);
            let (p, h) = with_odd_ada();
            p.store.borrow_mut().path = Some(dir.join("data.json"));
            if delete {
                p.delete(r"Ada\: B");
            } else {
                p.edit(r"Ada\: B", "Bea", &["1", r"2\:3"]);
            }
            assert!(p.store.borrow().save_all());
            STOP.with(|s| s.set(Some(files)));
            let first = p.sync(&h).toasts;
            STOP.with(|s| s.set(None));
            *p.store.borrow_mut() = Store::open(dir.clone());
            let o = p.sync(&h);
            assert_eq!((first, o.toasts, o.error, p.queue()), (vec![], vec![], None, vec![]), "delete {delete}, stopped after {files} files");
            let names: Vec<String> = h.all().into_iter().map(|s| s.name).collect();
            assert_eq!((names, p.names().len()), if delete { (vec![], 0) } else { (vec!["Bea".to_string()], 1) }, "delete {delete}, stopped after {files} files");
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// The list gave a new etag, but its text could not be read: the phone has
/// that etag and still shows the version before, so it proves nothing
#[test]
fn an_etag_without_its_card_proves_nothing() {
    for delete in [false, true] {
        for lost in [false, true] {
            let (p, h) = Phone::with_ada();
            h.card("ada", "Ada King", &["1"]);
            if lost {
                // a text that is no card
                h.blank.set(true);
            } else {
                h.fail("cards", Fault::TooBig);
            }
            assert_eq!(p.sync(&h).error, None);
            h.blank.set(false);
            let etag = h.items.borrow()[&path("ada")].0.clone();
            assert_eq!((p.names(), p.store.borrow().cards.contacts[0].etag.clone()), (vec!["Ada".to_string()], etag));
            // also after a restart
            let file = p.store.borrow().cards_text().unwrap();
            p.store.borrow_mut().settle_cards(Some(&file));
            if delete {
                p.delete("Ada");
            } else {
                p.edit("Ada", "Ada L.", &["1"]);
            }
            let told = CHANGED.replace("Ada L.", if delete { "Ada" } else { "Ada L." });
            assert_eq!((p.sync(&h).toasts, h.count("put") + h.count("delete")), (vec![told], 0));
            assert_eq!((h.all(), p.names()), (vec![shown("Ada King", &["1"])], vec!["Ada King".to_string()]));
            p.well(&h);
        }
    }
}

/// Reading it another way is not a clash: a real one after it has its own try
#[test]
fn a_clash_after_a_card_reads_differently() {
    let (p, h) = with_odd_ada();
    p.edit(r"Ada\: B", "Bea", &["1", r"2\:3"]);
    h.fail("put", Fault::Status(412));
    let o = p.sync(&h);
    assert_eq!((o.toasts, o.error, p.queue(), h.count("put")), (vec![], None, vec![], 2));
    assert_eq!(h.all()[0].name, "Bea");
    // somebody deletes it after the second look
    let (p, h) = with_odd_ada();
    p.edit(r"Ada\: B", "Bea", &["1", r"2\:3"]);
    h.then("get", |_| {});
    h.then("get", |h| h.drop_card(&path("ada")));
    h.fail("put", Fault::Status(404));
    let o = p.sync(&h);
    assert_eq!((o.toasts, h.count("put"), p.names()), (vec!["“Bea” was deleted on the server.".to_string()], 1, vec![]));
}

#[test]
fn edit_against_a_new_name_loses() {
    let (p, h) = Phone::with_ada();
    h.card("ada", "Ada King", &["1"]);
    p.edit("Ada", "Ada L.", &["1"]);
    let o = p.sync(&h);
    assert_eq!((o.toasts, o.error, h.count("put")), (vec![CHANGED.to_string()], None, 0));
    assert_eq!(p.names(), ["Ada King"]);
    p.well(&h);
    // the same between the look and the PUT
    p.edit("Ada King", "Ada L.", &["1"]);
    h.then("get", |h| h.card("ada", "Ada Byron", &["1"]));
    assert_eq!(p.sync(&h).toasts, [CHANGED]);
    assert_eq!((h.count("put"), p.names()), (1, vec!["Ada Byron".to_string()]));
    p.well(&h);
}

#[test]
fn an_edit_the_server_has_already() {
    let (p, h) = Phone::with_ada();
    h.card("ada", "Ada L.", &["1"]);
    p.edit("Ada", "Ada L.", &["1"]);
    p.well(&h);
    assert_eq!(h.count("put"), 0);
}

#[test]
fn an_edit_of_a_contact_deleted_there() {
    let (p, h) = Phone::with_ada();
    h.drop_card(&path("ada"));
    p.edit("Ada", "Ada L.", &["1"]);
    let o = p.sync(&h);
    assert_eq!((o.toasts, h.count("put")), (vec!["“Ada L.” was deleted on the server.".to_string()], 0));
    assert!(p.names().is_empty());
    p.well(&h);
    // deleted on both sides: nothing to tell
    let (p, h) = Phone::with_ada();
    h.drop_card(&path("ada"));
    p.delete("Ada");
    p.well(&h);
}

#[test]
fn an_edit_after_a_lost_answer_goes_up() {
    let (p, h) = Phone::with_ada();
    p.edit("Ada", "Ada L.", &["1", "2"]);
    h.fail("put", Fault::Lost);
    // and the phone does not get to the download
    h.fail("delta", Fault::Down);
    let o = p.sync(&h);
    assert_eq!((o.error.as_deref(), o.next), (Some("No network"), Pause::Failed));
    assert_eq!(h.all(), [shown("Ada L.", &["1", "2"])]);
    p.edit("Ada L.", "Ada Lovelace", &["2", "3"]);
    p.well(&h);
    assert_eq!(h.all(), [shown("Ada Lovelace", &["2", "3"])]);
    assert!(h.raw("ada").unwrap().contains("X-NOTE:keep me"));
    // lost, and nothing changed since: seen, not sent again
    p.edit("Ada Lovelace", "Ada K.", &["2"]);
    h.fail("put", Fault::Lost);
    h.fail("delta", Fault::Down);
    p.sync(&h);
    p.well(&h);
    assert_eq!(h.count("put"), 0);
}

#[test]
fn edited_while_it_is_sent() {
    let (p, h) = Phone::with_ada();
    p.edit("Ada", "Ada L.", &["1"]);
    h.then("put", |_| p.edit("Ada L.", "Ada Lovelace", &["1", "2"]));
    let o = p.sync(&h);
    assert_eq!((o.toasts.len(), o.next), (0, Pause::None), "it has a turn of its own");
    assert_eq!((h.all(), p.names()), (vec![shown("Ada L.", &["1"])], vec!["Ada Lovelace".to_string()]));
    p.well(&h);
    assert_eq!(h.all(), [shown("Ada Lovelace", &["1", "2"])]);
    // deleted meanwhile
    p.edit("Ada Lovelace", "Ada", &["1"]);
    h.then("put", |_| p.delete("Ada"));
    p.sync(&h);
    p.well(&h);
    assert!(h.all().is_empty());
}

#[test]
fn a_server_that_gives_no_etag() {
    let (p, h) = Phone::with_ada();
    h.shy.set(true);
    p.edit("Ada", "Ada L.", &["1"]);
    p.add("Bea", "5 6");
    p.well(&h);
    // it writes numbers in its own way: that shows, and is no conflict
    h.tidy.set(true);
    p.edit("Bea", "Bea", &["5 6", "7 8"]);
    p.well(&h);
    assert_eq!(p.find("Bea").1, shown("Bea", &["56", "78"]));
    // the phone has that before the download
    p.edit("Bea", "Bea", &["56", "9 0"]);
    h.fail("delta", Fault::Down);
    p.sync(&h);
    assert_eq!(p.find("Bea").1, shown("Bea", &["56", "90"]));
    p.same(&h);
    // the card cannot be read again: the next sync does it
    p.edit("Bea", "Bea C.", &["56"]);
    h.fail("get", Fault::None);
    h.fail("get", Fault::Status(500));
    let o = p.sync(&h);
    assert_eq!((o.toasts.len(), o.error, o.next, h.count("put")), (0, None, Pause::Short, 1));
    p.well(&h);
    assert_eq!(h.count("put"), 0);
}

#[test]
fn twice_412_waits() {
    let (p, h) = Phone::with_ada();
    p.edit("Ada", "Ada L.", &["1"]);
    let twice = || {
        h.fail("put", Fault::Status(412));
        h.fail("put", Fault::Status(412));
    };
    twice();
    let o = p.sync(&h);
    assert_eq!((o.toasts.len(), o.error, o.next), (1, None, Pause::Short));
    assert!(o.toasts[0].starts_with("The server does not take “Ada L.” yet."));
    assert_eq!((h.count("put"), p.queue().len(), p.names()), (2, 1, vec!["Ada L.".to_string()]));
    // told once
    twice();
    assert!(p.sync(&h).toasts.is_empty());
    // once is no trouble
    h.fail("put", Fault::Status(412));
    p.well(&h);
    assert_eq!(h.all(), [shown("Ada L.", &["1"])]);
}

#[test]
fn a_card_that_cannot_be_patched_is_refused() {
    let say = "“Ada L.” could not be changed on the server.";
    let old = text("ada", "Ada", &["1"]).replace("VERSION:3.0", "VERSION:2.1");
    let lost = text("ada", "Ada", &["1"]).replace("keep me", "caf\u{fffd}");
    for raw in [old, lost] {
        let (p, h) = (Phone::new(), Server::default());
        h.set(&path("ada"), &raw);
        p.well(&h);
        p.edit("Ada", "Ada L.", &["1"]);
        let o = p.sync(&h);
        assert_eq!((o.toasts, h.count("put"), h.raw("ada")), (vec![say.to_string()], 0, Some(raw)));
        assert_eq!(p.names(), ["Ada"]);
        p.well(&h);
        // to delete it nothing has to be written
        p.delete("Ada");
        p.well(&h);
        assert!(h.all().is_empty());
    }
    // too big to read
    let (p, h) = Phone::with_ada();
    p.edit("Ada", "Ada L.", &["1"]);
    h.fail("get", Fault::TooBig);
    let o = p.sync(&h);
    assert_eq!((o.toasts, o.error, h.count("put")), (vec![say.to_string()], None, 0));
    p.well(&h);
}

#[test]
fn a_card_with_lost_letters_is_refused() {
    let (p, h) = Phone::with_ada();
    // the text as `Basic` gives it: shorter or longer than the server says
    struct Latin<'a, 'b>(&'a Server<'b>);
    impl Http for Latin<'_, '_> {
        fn send(&self, method: &str, url: &str, headers: &[(&str, &str)], body: &str) -> Result<Resp, String> {
            let mut r = self.0.send(method, url, headers, body)?;
            if method == "GET" {
                r.body = r.body.replace("keep me", "k\u{fffd}ep me");
            }
            Ok(r)
        }
    }
    p.edit("Ada", "Ada L.", &["1"]);
    let o = run_guarded(&Latin(&h), &p, "a1", 5000);
    assert_eq!((o.toasts, o.error, h.count("put")), (vec!["“Ada L.” could not be changed on the server.".to_string()], None, 0));
    assert!(p.queue().is_empty());
}

#[test]
fn a_refused_edit_shows_what_the_server_has() {
    // the first edit got there, its answer did not; the second is refused
    let (p, h) = Phone::with_ada();
    p.edit("Ada", "Ada L.", &["1"]);
    h.fail("put", Fault::Lost);
    h.fail("delta", Fault::Down);
    p.sync(&h);
    p.edit("Ada L.", "Ada Lovelace", &["1"]);
    h.fail("put", Fault::Status(403));
    h.fail("delta", Fault::Down);
    let o = p.sync(&h);
    assert_eq!(o.toasts, ["“Ada Lovelace” could not be changed on the server."]);
    assert_eq!(p.names(), ["Ada L."]);
    p.well(&h);
    // changed again meanwhile: nothing to tell, that one goes up
    p.edit("Ada L.", "Ada B.", &["1"]);
    h.fail("put", Fault::Status(403));
    h.then("put", |_| p.edit("Ada B.", "Ada C.", &["1"]));
    assert!(p.sync(&h).toasts.is_empty());
    p.well(&h);
    assert_eq!(p.names(), ["Ada C."]);
}

#[test]
fn one_book_of_two_contacts_with_one_number() {
    let (p, h) = Phone::with_ada();
    h.card("bea", "Bea", &["1"]);
    p.well(&h);
    let bea = h.raw("bea");
    p.edit("Ada", "Ada L.", &["1", "2"]);
    p.well(&h);
    assert_eq!((h.raw("bea"), p.names()), (bea, vec!["Ada L.".to_string(), "Bea".to_string()]));
}

// ---- deletes ----

#[test]
fn a_delete_after_a_lost_edit_goes_up() {
    let (p, h) = Phone::with_ada();
    p.edit("Ada", "Ada L.", &["1"]);
    h.fail("put", Fault::Lost);
    h.fail("delta", Fault::Down);
    p.sync(&h);
    p.delete("Ada L.");
    p.well(&h);
    assert_eq!((h.conditions(), h.all().len()), (vec![("\"v2\"".to_string(), String::new())], 0));
    // the answer to the delete is lost
    let (p, h) = Phone::with_ada();
    p.delete("Ada");
    h.fail("delete", Fault::Lost);
    h.fail("delta", Fault::Down);
    p.sync(&h);
    assert!(h.all().is_empty() && p.names().is_empty());
    p.well(&h);
}

#[test]
fn a_delete_of_a_changed_card_is_not_made() {
    let (p, h) = Phone::with_ada();
    h.card("ada", "Ada King", &["1"]);
    p.delete("Ada");
    let o = p.sync(&h);
    assert_eq!((o.toasts, h.count("delete")), (vec!["“Ada” was changed on the server. The server copy is kept.".to_string()], 0));
    assert_eq!(p.names(), ["Ada King"]);
    p.well(&h);
}

#[test]
fn a_delete_the_server_does_not_want() {
    // with 403, or as Nextcloud with a "not found" that is not true
    for faults in [vec![403], vec![404, 404]] {
        let (p, h) = Phone::with_ada();
        p.delete("Ada");
        for s in faults {
            h.fail("delete", Fault::Status(s));
        }
        assert_eq!(p.sync(&h).toasts, ["“Ada” could not be changed on the server."]);
        assert_eq!(p.names(), ["Ada"]);
        p.well(&h);
    }
}

// ---- new contacts ----

#[test]
fn a_new_one_goes_up() {
    let (p, h) = (Phone::new(), Server::default());
    h.card("ada", "Ada", &["1"]);
    p.well(&h);
    let id = p.add("Bea", "2");
    p.well(&h);
    assert_eq!(h.conditions(), [(String::new(), "*".to_string())]);
    assert_eq!((h.all(), p.find("Bea").0), (vec![shown("Ada", &["1"]), shown("Bea", &["2"])], id));
    assert!(p.store.borrow().data.contacts.is_empty(), "it is the server's now");
}

#[test]
fn a_new_one_sent_twice_is_there_once() {
    for own in [false, true] {
        let (p, h) = Phone::with_ada();
        h.own.set(own);
        let id = p.add("Bea", "2");
        h.fail("put", Fault::Lost);
        h.fail("delta", Fault::Down);
        p.sync(&h);
        p.well(&h);
        assert_eq!((h.all().len(), p.names(), p.find("Bea").0), (2, vec!["Ada".to_string(), "Bea".to_string()], id));
        // the download after it finds it as well
        p.add("Cleo", "3");
        h.fail("put", Fault::Lost);
        p.sync(&h);
        p.well(&h);
        assert_eq!((h.all().len(), p.names().len()), (3, 3));
    }
}

#[test]
fn a_new_one_there_without_a_download() {
    // it is at our address: that says it, when the book cannot be read
    let (p, h) = Phone::with_ada();
    p.add("Bea", "2");
    h.fail("put", Fault::Lost);
    h.fail("delta", Fault::Down);
    p.sync(&h);
    for new in ["Bea", "Bea B."] {
        p.edit("Bea", new, &["2"]);
        h.fail("delta", Fault::Status(500));
        h.fail("delta", Fault::Down);
        let o = p.sync(&h);
        assert_eq!(h.count("put"), usize::from(new == "Bea B."), "only the edit");
        assert_eq!((o.toasts.len(), h.all()[1].name.as_str(), p.queue().len()), (0, new, 0));
        if new == "Bea" {
            p.well(&h);
            h.drop_card(&path("ada"));
            p.well(&h);
            h.card("ada", "Ada", &["1"]);
            p.delete("Bea");
            p.well(&h);
            p.add("Bea", "2");
            h.fail("put", Fault::Lost);
            h.fail("delta", Fault::Down);
            p.sync(&h);
        }
    }
    p.well(&h);
}

#[test]
fn a_new_one_edited_after_a_lost_answer() {
    for own in [false, true] {
        let (p, h) = Phone::with_ada();
        h.own.set(own);
        let id = p.add("Bea", "2");
        h.fail("put", Fault::Lost);
        h.fail("delta", Fault::Down);
        p.sync(&h);
        p.edit("Bea", "Bea B.", &["2", "3"]);
        p.well(&h);
        assert_eq!((h.all(), p.find("Bea B.").0), (vec![shown("Ada", &["1"]), shown("Bea B.", &["2", "3"])], id));
    }
}

#[test]
fn a_new_one_changed_there_after_a_lost_answer() {
    let (p, h) = Phone::with_ada();
    let id = p.add("Bea", "2");
    h.fail("put", Fault::Lost);
    h.fail("delta", Fault::Down);
    p.sync(&h);
    let at = h.items.borrow().keys().find(|k| **k != path("ada")).unwrap().clone();
    let raw = h.items.borrow()[&at].1.replace("Bea", "Beatrice");
    h.set(&at, &raw);
    p.edit("Bea", "Bea B.", &["2"]);
    assert_eq!(p.sync(&h).toasts, ["“Bea B.” was changed on the server. The server copy is kept."]);
    assert_eq!((p.names(), p.find("Beatrice").0), (vec!["Ada".to_string(), "Beatrice".to_string()], id));
    p.well(&h);
}

#[test]
fn refused_new_ones_stay_on_the_phone() {
    let say = "“Bea” could not be saved to home. It is kept on this phone.";
    for status in [403, 404, 409, 415] {
        let (p, h) = Phone::with_ada();
        let id = p.add("Bea", "2");
        h.fail("put", Fault::Status(status));
        let o = p.sync(&h);
        assert_eq!((o.toasts, o.error, h.count("put")), (vec![say.to_string()], None, 1), "{status}");
        assert!(p.own("Bea") && p.find("Bea").0 == id);
        p.well(&h);
        assert_eq!(h.all().len(), 1);
    }
    // what cannot be written as a card is never sent
    let (p, h) = Phone::with_ada();
    p.add("Bea", "2\u{7}");
    let o = p.sync(&h);
    assert_eq!((o.toasts.len(), h.count("put")), (1, 0));
    assert!(p.own("Bea"));
}

/// 503 for each card in the download
struct Sick<'a, 'b>(&'a Server<'b>);

impl Http for Sick<'_, '_> {
    fn send(&self, m: &str, u: &str, h: &[(&str, &str)], b: &str) -> Result<Resp, String> {
        let mut r = self.0.send(m, u, h, b)?;
        if b.contains("multiget") {
            r.body = r.body.replace("200 OK", "503 Service Unavailable");
        }
        Ok(r)
    }
}

#[test]
fn a_new_one_is_not_sent_again_unseen() {
    // the server takes a second one: only a whole search says that the first
    // is not there
    for sick in [false, true] {
        let (p, h) = (Phone::new(), Server::default());
        p.well(&h);
        h.own.set(true);
        h.twins.set(true);
        let id = p.add("Bea", "2");
        h.fail("put", Fault::Lost);
        h.fail("delta", Fault::Down);
        p.sync(&h);
        h.calls.borrow_mut().clear();
        if sick {
            run_guarded(&Sick(&h), &p, "a1", 5000);
        } else {
            h.fail("delta", Fault::Status(500));
            h.fail("delta", Fault::Status(500));
            p.sync(&h);
        }
        assert_eq!((h.count("put"), h.all().len(), p.queue().len()), (0, 1, 1));
        assert!(!p.own("Bea"));
        p.well(&h);
        assert_eq!((h.count("put"), h.all().len(), p.names(), p.find("Bea").0), (0, 1, vec!["Bea".to_string()], id));
    }
}

#[test]
fn a_new_one_the_server_says_it_has() {
    // it says "done" and has nothing, or what it has could not be read: the
    // contact is never sent again, and stays on the phone
    for unread in [false, true] {
        for new in ["Bea", "Bea B."] {
            let (p, h) = Phone::with_ada();
            let id = p.add("Bea", "2");
            h.fail("put", Fault::Status(201));
            if unread {
                h.fail("props", Fault::Status(500));
            }
            let o = p.sync(&h);
            assert_eq!((o.toasts.len(), o.error, o.next, h.count("put")), (0, None, Pause::Short, 1));
            assert_eq!((p.names().len(), p.queue().len(), p.own("Bea")), (2, 1, false));
            // that goes into the file
            let q = p.queue();
            assert_eq!(serde_json::from_str::<Vec<CardChange>>(&serde_json::to_string(&q).unwrap()).unwrap(), q);
            p.edit("Bea", new, &["2"]);
            // no whole search: it waits
            h.fail("delta", Fault::Status(500));
            h.fail("delta", Fault::Status(500));
            p.sync(&h);
            assert_eq!((h.count("put"), p.queue().len(), p.own(new)), (0, 1, false));
            assert_eq!(p.sync(&h).toasts, [format!("“{new}” could not be saved to home. It is kept on this phone.")]);
            assert_eq!((h.count("put"), p.own(new), p.find(new).0), (0, true, id));
            p.well(&h);
            assert_eq!((h.count("put"), h.all().len(), p.names().len()), (0, 1, 2));
        }
    }
    // it is there, only the look at it failed
    let (p, h) = Phone::with_ada();
    h.shy.set(true);
    let id = p.add("Cleo", "3");
    h.fail("put", Fault::None);
    h.fail("props", Fault::Status(500));
    p.sync(&h);
    p.well(&h);
    assert_eq!((h.count("put"), h.all().len(), p.find("Cleo").0), (0, 2, id));
    // it is under an address of the server's own: found, not sent again
    h.own.set(true);
    h.shy.set(true);
    h.twins.set(true);
    let id = p.add("Dora", "4");
    assert_eq!((p.sync(&h).toasts.len(), h.count("put")), (0, 1));
    p.well(&h);
    assert_eq!((h.count("put"), h.all().len(), p.names().len(), p.find("Dora").0), (0, 3, 3, id));
}

#[test]
fn a_new_one_under_another_uid() {
    // nothing says that it is ours: once there, once on the phone
    let (p, h) = Phone::with_ada();
    [&h.own, &h.shy, &h.twins, &h.renames].iter().for_each(|f| f.set(true));
    p.add("Bea", "2");
    let (mut puts, mut told) = (0, vec![]);
    for _ in 0..3 {
        told.extend(p.sync(&h).toasts);
        puts += h.count("put");
    }
    assert_eq!((puts, told), (1, vec!["“Bea” could not be saved to home. It is kept on this phone.".to_string()]));
    p.well(&h);
    assert_eq!((h.all().len(), p.names(), p.own("Bea")), (2, vec!["Ada".to_string(), "Bea".into(), "Bea".into()], true));
}

#[test]
fn numbers_the_server_writes_in_its_own_way() {
    let lost = |p: &Phone, h: &Server| {
        h.fail("put", Fault::Lost);
        h.fail("delta", Fault::Down);
        p.sync(h);
    };
    // a new one, as it was and edited since
    for new in ["Bea", "Bea B."] {
        let (p, h) = Phone::with_ada();
        h.tidy.set(true);
        h.shy.set(true);
        p.add("Bea", "5 6");
        lost(&p, &h);
        p.edit("Bea", new, &["5 6"]);
        p.well(&h);
        assert_eq!((h.all()[1].clone(), h.count("put")), (shown(new, &["56"]), usize::from(new != "Bea")));
        // an edit
        p.edit(new, "Bea C.", &["56", "7 8"]);
        lost(&p, &h);
        p.edit("Bea C.", "Bea D.", &["56", "7 8", "9"]);
        p.well(&h);
        assert_eq!(h.all()[1], shown("Bea D.", &["56", "78", "9"]));
        // edited again while it is sent
        p.edit("Bea D.", "Bea E.", &["1 0"]);
        h.then("put", |_| p.edit("Bea E.", "Bea F.", &["1 0"]));
        p.sync(&h);
        p.well(&h);
        assert_eq!(h.all()[1], shown("Bea F.", &["10"]));
    }
    // only the writing of a number changed on the phone: that goes up
    let (p, h) = Phone::with_ada();
    h.card("ada", "Ada", &["5 6"]);
    p.well(&h);
    p.edit("Ada", "Ada", &["56"]);
    p.well(&h);
    assert_eq!((h.count("put"), h.all()), (1, vec![shown("Ada", &["56"])]));
    // and it is over when the server goes on writing it as before
    h.tidy.set(true);
    h.shy.set(true);
    p.edit("Ada", "Ada", &["5 6"]);
    p.sync(&h);
    assert_eq!((h.count("put"), p.queue()), (1, vec![]));
    p.well(&h);
    assert_eq!((h.count("put"), p.find("Ada").1), (0, shown("Ada", &["56"])));
    // also with another one made while the first is sent
    p.edit("Ada", "Ada", &["5 6"]);
    h.then("put", |_| p.edit("Ada", "Ada", &["5-6"]));
    p.sync(&h);
    p.well(&h);
    p.well(&h);
    assert_eq!((h.count("put"), h.all()), (0, vec![shown("Ada", &["5-6"])]));
}

#[test]
fn a_put_nobody_saw_arrive() {
    // done, but the look at it fails: what was sent is not what is there
    for meanwhile in [true, false] {
        let (p, h) = Phone::with_ada();
        h.tidy.set(true);
        h.shy.set(true);
        p.edit("Ada", "Ada L.", &["5 6"]);
        h.fail("props", Fault::None);
        h.fail("props", Fault::Status(503));
        h.fail("delta", Fault::Down);
        if meanwhile {
            h.then("put", |_| p.delete("Ada L."));
        }
        assert_eq!((p.sync(&h).toasts.len(), h.count("put")), (0, 1));
        if !meanwhile {
            p.delete("Ada L.");
        }
        p.well(&h);
        assert_eq!((h.all(), p.names().len()), (vec![], 0));
    }
    // nothing more from the person: seen the next time, not sent again
    let (p, h) = Phone::with_ada();
    h.tidy.set(true);
    h.shy.set(true);
    p.edit("Ada", "Ada L.", &["5 6"]);
    h.fail("props", Fault::None);
    h.fail("props", Fault::Status(503));
    p.sync(&h);
    p.well(&h);
    assert_eq!((h.count("put"), p.find("Ada L.").1), (0, shown("Ada L.", &["56"])));
}

/// The server said that it has the edit, and nobody could look. What the
/// edit was made on is there only when somebody put it back
#[test]
fn a_put_back_after_a_put_nobody_saw() {
    let unseen = |numbers: &[&str]| {
        let (p, h) = Phone::with_ada();
        h.shy.set(true);
        p.edit("Ada", "Ada L.", numbers);
        h.fail("props", Fault::None);
        h.fail("props", Fault::Status(507));
        assert_eq!((p.sync(&h).toasts.len(), h.count("put"), p.queue().len()), (0, 1, 1));
        (p, h)
    };
    for more in [false, true] {
        let (p, h) = unseen(&["1"]);
        if more {
            p.edit("Ada L.", "Ada M.", &["1"]);
        }
        h.card("ada", "Ada", &["1"]);
        let name = if more { "Ada M." } else { "Ada L." };
        assert_eq!(p.sync(&h).toasts, [CHANGED.replace("Ada L.", name)]);
        assert_eq!((h.count("put"), h.all()), (0, vec![shown("Ada", &["1"])]));
        p.well(&h);
    }
    // the server writes the numbers with their country: that is the edit
    for more in [false, true] {
        let (p, h) = unseen(&["333 1234567"]);
        h.card("ada", "Ada L.", &["+39 333 1234567"]);
        if more {
            p.edit("Ada L.", "Ada M.", &["333 1234567", "2"]);
        }
        p.well(&h);
        let want = if more { shown("Ada M.", &["+39 333 1234567", "2"]) } else { shown("Ada L.", &["+39 333 1234567"]) };
        assert_eq!((h.count("put"), h.all()), (usize::from(more), vec![want]));
    }
    // another number is somebody's change
    let (p, h) = unseen(&["333 1234567"]);
    h.card("ada", "Ada L.", &["333 7654321"]);
    assert_eq!((p.sync(&h).toasts, h.count("put")), (vec![CHANGED.to_string()], 0));
}

/// A desk whose phone can stop
struct Stops<'a>(&'a Phone, &'a Cell<bool>);

impl Desk for Stops<'_> {
    fn with<R: Send + 'static>(&self, f: impl FnOnce(&mut Store) -> R + Send + 'static) -> Option<R> {
        if self.1.get() { None } else { self.0.with(f) }
    }
    fn go_on(&self) -> bool {
        !self.1.get()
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

#[test]
fn a_new_one_answered_before_the_phone_stopped() {
    // it says "done" and keeps nothing, and the phone stops while it looks
    let stop = Cell::new(false);
    let (p, h) = Phone::with_ada();
    p.add("Bea", "2");
    h.fail("put", Fault::Status(201));
    h.then("props", |_| stop.set(true));
    run_guarded(&h, &Stops(&p, &stop), "a1", 5000);
    assert!(stop.get());
    let o = p.sync(&h);
    assert_eq!((h.count("put"), o.toasts), (0, vec!["“Bea” could not be saved to home. It is kept on this phone.".to_string()]));
    assert!(p.own("Bea"));
    p.well(&h);
}

#[test]
fn a_new_one_the_list_does_not_name() {
    // the server has it at our address, and its list of changes leaves it out
    let quiet = || {
        let (p, h) = Phone::with_ada();
        h.shy.set(true);
        let id = p.add("Bea", "2");
        h.then("put", |h| drop(h.log.borrow_mut().pop()));
        h.fail("props", Fault::Status(500));
        assert_eq!((p.sync(&h).toasts.len(), h.count("put"), p.queue().len()), (0, 1, 1));
        (p, h, id)
    };
    let (p, h, id) = quiet();
    p.well(&h);
    assert_eq!((h.count("put"), h.all().len(), p.find("Bea").0, p.own("Bea")), (0, 2, id, false));
    // edited since: that goes up as an edit
    let (p, h, id) = quiet();
    p.edit("Bea", "Bea B.", &["2"]);
    p.well(&h);
    assert_eq!((h.count("put"), h.all().len(), p.find("Bea B.").0), (1, 2, id));
    // it is there, but cannot be read: it is not the phone's own again
    let (p, h, _) = quiet();
    h.fail("get", Fault::TooBig);
    let o = p.sync(&h);
    assert_eq!((o.toasts, o.error, o.next), (vec!["The server does not take “Bea” yet. It is kept on this phone and tried again.".to_string()], None, Pause::Short));
    assert_eq!((h.count("put"), p.queue().len(), p.own("Bea")), (0, 1, false));
    p.well(&h);
    // no answer says nothing about it
    let (p, h, _) = quiet();
    h.fail("props", Fault::Status(500));
    p.sync(&h);
    assert_eq!((h.count("put"), p.queue().len(), p.own("Bea")), (0, 1, false));
    p.well(&h);
}

#[test]
fn another_number_is_not_another_writing() {
    let (p, h) = Phone::with_ada();
    p.edit("Ada", "Ada", &["333 1234567"]);
    h.fail("put", Fault::Lost);
    h.fail("delta", Fault::Down);
    p.sync(&h);
    let theirs = shown("Ada", &["+39 333 1234567"]);
    h.card("ada", "Ada", &["+39 333 1234567"]);
    p.edit("Ada", "Ada", &["9"]);
    assert_eq!(p.sync(&h).toasts, ["“Ada” was changed on the server. The server copy is kept."]);
    assert_eq!((h.count("put"), h.all(), p.find("Ada").1), (0, vec![theirs.clone()], theirs));
}

#[test]
fn a_new_one_refused_after_a_lost_answer() {
    // it is there, under an address of the server's own; the book cannot be
    // read
    let (p, h) = Phone::with_ada();
    h.own.set(true);
    p.add("Bea", "2");
    h.fail("put", Fault::Lost);
    h.fail("delta", Fault::Down);
    p.sync(&h);
    for told in [1, 0] {
        h.fail("delta", Fault::Status(500));
        h.fail("delta", Fault::Status(500));
        let o = p.sync(&h);
        assert_eq!((o.toasts.len(), h.count("put"), p.queue().len()), (told, 0, 1));
        assert!(!p.own("Bea"));
    }
    p.well(&h);
    assert_eq!((h.all().len(), p.names().len()), (2, 2));
    // never got there: once the book was read that is sure
    p.add("Cleo", "3");
    h.fail("put", Fault::Down);
    p.sync(&h);
    h.fail("put", Fault::Status(403));
    assert_eq!(p.sync(&h).toasts, ["“Cleo” could not be saved to home. It is kept on this phone."]);
    assert!(p.own("Cleo"));
    p.well(&h);
}

#[test]
fn an_edit_before_the_servers_address_is_known() {
    let (p, h) = Phone::with_ada();
    h.own.set(true);
    let id = p.add("Bea", "2");
    h.fail("put", Fault::None);
    h.fail("delta", Fault::Down);
    p.sync(&h);
    p.edit("Bea", "Bea B.", &["2"]);
    // not at our address: no word of a deleted contact
    let o = p.sync(&h);
    assert_eq!((o.toasts.len(), o.error, o.next), (0, None, Pause::Short));
    p.well(&h);
    assert_eq!((h.all()[1].clone(), p.find("Bea B.").0), (shown("Bea B.", &["2"]), id));
}

#[test]
fn a_contact_of_the_phone_moves() {
    let (p, h) = Phone::with_ada();
    let id = p.store.borrow_mut().save_person(0, "", edit(&Shown::default(), "Own", &["9"])).unwrap();
    p.well(&h);
    assert_eq!(h.all().len(), 1, "not without being asked");
    p.store.borrow_mut().save_person(id, BOOK, edit(&shown("Own", &["9"]), "Own", &["9"]));
    p.well(&h);
    assert_eq!((h.all().len(), p.find("Own").0, p.own("Own")), (2, id, false));
}

// ---- a server in trouble ----

#[test]
fn a_401_stops_and_keeps_the_queue() {
    for kind in ["list", "props", "put", "delta"] {
        let (p, h) = Phone::with_ada();
        p.edit("Ada", "Ada L.", &["1"]);
        p.add("Bea", "2");
        h.fail(kind, Fault::Status(401));
        let o = p.sync(&h);
        assert_eq!((o.error.as_deref(), o.next, o.toasts.len()), (Some("Wrong username or password"), Pause::Password, 0), "{kind}");
        assert_eq!(p.account().card_error, "Wrong username or password");
        assert_eq!(h.calls.borrow().last().unwrap().kind(), kind, "nothing after it");
        assert_eq!(p.queue().len(), if kind == "delta" { 0 } else { 2 });
        p.well(&h);
        assert_eq!((p.account().card_error.as_str(), p.account().card_sync), ("", p.now.get()));
        assert_eq!((p.account().last_sync, h.all().len()), (0, 2));
    }
}

#[test]
fn a_full_or_busy_server_keeps_it() {
    for (status, say) in [(507, "The server is full"), (503, "The server did not answer"), (429, "The server did not answer")] {
        let (p, h) = Phone::with_ada();
        p.edit("Ada", "Ada L.", &["1"]);
        p.add("Bea", "2");
        h.fail("put", Fault::Status(status));
        let o = p.sync(&h);
        assert_eq!((o.error.as_deref(), o.next, o.toasts.len()), (Some(say), Pause::Failed, 0));
        assert_eq!((h.count("put"), p.queue().len(), p.names()), (1, 2, vec!["Ada L.".to_string(), "Bea".to_string()]));
        p.well(&h);
        assert_eq!(h.all().len(), 2);
    }
}

#[test]
fn one_in_trouble_does_not_hold_up_the_rest() {
    let (p, h) = Phone::with_ada();
    p.edit("Ada", "Ada L.", &["1"]);
    p.add("Bea", "2");
    h.fail("props", Fault::Status(500));
    let o = p.sync(&h);
    assert_eq!((o.error.as_deref(), p.queue().len(), h.all().len()), (Some("The server did not answer"), 1, 2));
    p.well(&h);
}

#[test]
fn the_password_is_in_no_text() {
    struct Secret<'a, 'b>(&'a Server<'b>);
    impl Http for Secret<'_, '_> {
        fn send(&self, m: &str, u: &str, h: &[(&str, &str)], b: &str) -> Result<Resp, String> {
            self.0.send(m, u, h, b).map_err(|_| "Basic c2VjcmV0 secret".into())
        }
        fn auth(&self) -> Option<String> {
            Some("Basic c2VjcmV0".into())
        }
    }
    let (p, h) = Phone::with_ada();
    p.edit("Ada", "Ada L.", &["1"]);
    h.fail("props", Fault::Down);
    let o = run_guarded(&Secret(&h), &p, "a1", 5000);
    assert_eq!(o.error.as_deref(), Some("The server did not answer"));
    assert!(!format!("{o:?}{:?}", p.account()).contains("c2VjcmV0"));
}

#[test]
fn a_panic_is_an_error_of_the_account() {
    struct Bad;
    impl Http for Bad {
        fn send(&self, _: &str, _: &str, _: &[(&str, &str)], _: &str) -> Result<Resp, String> {
            panic!("a test")
        }
    }
    let (p, h) = Phone::with_ada();
    let o = run_guarded(&Bad, &p, "a1", 5000);
    assert_eq!((o.error, o.next), (Some(p.account().card_error), Pause::Failed));
    assert!(!p.account().card_error.is_empty() && p.account().error.is_empty());
    p.well(&h);
}

#[test]
fn a_panic_keeps_what_was_told() {
    struct Late<'a, 'b>(&'a Server<'b>);
    impl Http for Late<'_, '_> {
        fn send(&self, m: &str, u: &str, h: &[(&str, &str)], b: &str) -> Result<Resp, String> {
            assert!(!b.contains("sync-collection"), "a test");
            self.0.send(m, u, h, b)
        }
    }
    let (p, h) = Phone::with_ada();
    h.card("ada", "Ada King", &["1"]);
    p.edit("Ada", "Ada L.", &["1"]);
    let o = run_guarded(&Late(&h), &p, "a1", 5000);
    assert_eq!((o.toasts, o.next), (vec![CHANGED.to_string()], Pause::Failed));
}

/// Contacts goes off during a sync, or off and on again: what that one finds
/// and says is not for the account as it is now
#[test]
fn switched_off_during_the_sync() {
    let off = |p: &Phone, again: bool| {
        let mut s = p.store.borrow_mut();
        s.contacts_off("a1");
        if again {
            s.data.accounts[0].contacts = true;
            s.set_books("a1", &[RemoteCal { href: format!("{HOST}/card/home/"), name: "home".into(), writable: true, ..Default::default() }]);
        }
    };
    for again in [false, true] {
        for down in [false, true] {
            for kind in ["list", "delta", "cards", "get"] {
                let why = format!("again {again} down {down} {kind}");
                let (p, h) = Phone::with_ada();
                h.card("bea", "Bea", &["2"]);
                p.edit("Ada", "Ada L.", &["1"]);
                h.then(kind, |_| off(&p, again));
                if down {
                    h.fail(kind, Fault::Status(503));
                }
                let o = p.sync(&h);
                assert!(h.during.borrow().is_empty(), "{why}");
                assert_eq!((p.account().card_sync, p.account().card_error.as_str()), (0, ""), "{why}");
                assert_eq!((o.error, o.next), (None, Pause::None), "nothing holds back the first sync: {why}");
                assert!(p.names().is_empty(), "{why}");
                assert_eq!(p.store.borrow().data.books.len(), usize::from(again), "{why}");
                if again {
                    p.well(&h);
                    assert_eq!((p.names().len(), p.account().card_sync), (2, p.now.get()), "{why}");
                }
            }
        }
    }
}

/// ...and when it stopped on something nobody thought of
#[test]
fn a_panic_after_contacts_went_off() {
    let (p, h) = Phone::with_ada();
    h.then("delta", |_| {
        p.store.borrow_mut().contacts_off("a1");
        p.store.borrow_mut().data.accounts[0].contacts = true;
        panic!("as a test");
    });
    let o = run_guarded(&h, &p, "a1", 5000);
    assert_eq!((o.error, o.next, p.account().card_error.as_str()), (None, Pause::None, ""));
}

// ---- the list of books ----

#[test]
fn the_books_are_found_first() {
    // no address known yet, and nothing there
    let (p, h) = (Phone::new(), Server::default());
    p.store.borrow_mut().data.accounts[0].card_home.clear();
    let none = Fault::Status(404);
    h.fail("state", none);
    let o = p.sync(&h);
    assert_eq!((o.error.as_deref(), o.next), (Some("No contacts found at this address"), Pause::Failed));
    // on the address for contacts, when there is one
    p.store.borrow_mut().data.accounts[0].card_server = "https://card.example.test".into();
    struct Finds<'a, 'b>(&'a Server<'b>);
    impl Http for Finds<'_, '_> {
        fn send(&self, m: &str, u: &str, h: &[(&str, &str)], b: &str) -> Result<Resp, String> {
            let say = |p: &str| Ok(Resp { status: 207, body: format!(r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:carddav"><d:response><d:href>/</d:href><d:propstat><d:prop>{p}</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#), ..Default::default() });
            if b.contains("current-user-principal/") {
                assert_eq!(u, "https://card.example.test/");
                return say("<d:current-user-principal><d:href>/me/</d:href></d:current-user-principal>");
            }
            if b.contains("addressbook-home-set") {
                return say(&format!("<c:addressbook-home-set><d:href>{HOME_PATH}</d:href></c:addressbook-home-set>"));
            }
            self.0.send(m, u, h, b)
        }
    }
    h.card("ada", "Ada", &["1"]);
    let o = run_guarded(&Finds(&h), &p, "a1", 5000);
    assert_eq!((o.error, p.names()), (None, vec!["Ada".to_string()]));
    assert_eq!((p.account().card_home.as_str(), p.account().home.as_str()), ("https://card.example.test/card/", ""));
}

#[test]
fn a_missing_book_holds_its_changes() {
    let start = || {
        let (p, h) = Phone::with_ada();
        h.card("bea", "Bea", &["2"]);
        h.card("cleo", "Cleo", &["3"]);
        p.well(&h);
        p.edit("Ada", "Ada L.", &["1"]);
        p.delete("Bea");
        p.add("Dora", "4");
        h.books.replace(vec!["work"]);
        let o = p.sync(&h);
        assert_eq!((o.toasts.len(), o.error, o.next), (0, None, Pause::Short));
        assert_eq!((h.count("put") + h.count("delete"), p.queue().len()), (0, 3));
        assert_eq!((p.names(), p.book().missing_since), (vec!["Ada L.".to_string(), "Cleo".into(), "Dora".into()], p.now.get()));
        (p, h)
    };
    // one list was wrong
    let (p, h) = start();
    h.books.replace(vec!["home"]);
    p.well(&h);
    assert_eq!((h.all().len(), p.book().missing_since), (3, 0));
    // a second one soon after says nothing new; a later one does
    let (p, h) = start();
    p.now.set(p.now.get() - 900);
    assert_eq!((p.sync(&h).toasts.len(), p.queue().len()), (0, 3));
    let o = p.sync(&h);
    assert_eq!(o.toasts, ["The address book of “Ada L.” is no longer on the server. The contact is kept on this phone.", "“Bea” could not be removed from home: that address book is no longer on the server.", "“Dora” could not be saved to home. It is kept on this phone."]);
    assert_eq!(p.names(), ["Ada L.", "Dora"]);
    assert!(p.own("Ada L.") && p.own("Dora") && p.queue().is_empty());
}

#[test]
fn a_book_that_goes_after_the_list() {
    for new in [false, true] {
        let (p, h) = Phone::with_ada();
        if new {
            p.add("Bea", "2");
        } else {
            p.edit("Ada", "Ada L.", &["1"]);
        }
        h.then("list", |h| {
            h.books.replace(vec!["work"]);
        });
        let o = p.sync(&h);
        assert_eq!((o.toasts.len(), o.error, p.queue().len(), h.count("list")), (0, None, 1, 2));
        assert_ne!(p.book().missing_since, 0);
        h.books.replace(vec!["home"]);
        p.well(&h);
    }
}

#[test]
fn nothing_is_sent_without_a_list() {
    let (p, h) = Phone::with_ada();
    p.edit("Ada", "Ada L.", &["1"]);
    h.fail("list", Fault::Status(500));
    let o = p.sync(&h);
    assert_eq!((o.error.as_deref(), h.count("put"), h.count("delta")), (Some("The server did not answer"), 0, 1));
    // a list with nothing in it is not believed
    let (p, h) = Phone::with_ada();
    h.books.replace(vec!["x/../../none"]);
    struct Empty<'a, 'b>(&'a Server<'b>);
    impl Http for Empty<'_, '_> {
        fn send(&self, m: &str, u: &str, h: &[(&str, &str)], b: &str) -> Result<Resp, String> {
            if b.contains("resourcetype") {
                return Ok(Resp { status: 207, body: r#"<d:multistatus xmlns:d="DAV:"/>"#.into(), ..Default::default() });
            }
            self.0.send(m, u, h, b)
        }
    }
    h.books.replace(vec![]);
    let o = run_guarded(&Empty(&h), &p, "a1", 5000);
    assert_eq!((o.error.as_deref(), p.names()), (Some("The server lists no address books for this account"), vec!["Ada".to_string()]));
}

#[test]
fn a_hidden_book_is_read_only_after_a_change() {
    let (p, h) = Phone::with_ada();
    p.edit("Ada", "Ada L.", &["1"]);
    p.store.borrow_mut().data.books[0].shown = false;
    p.well(&h);
    assert_eq!((h.count("put"), h.count("delta")), (1, 1));
    p.sync(&h);
    assert_eq!(h.count("delta"), 0);
}

#[test]
fn an_account_without_contacts_is_left_alone() {
    let (p, h) = Phone::with_ada();
    let _ = p.store.borrow_mut().contacts_off("a1");
    let o = p.sync(&h);
    assert_eq!((o.error, h.calls.borrow().len(), p.account().card_sync), (None, 0, 0));
    // switched off while a card is on its way
    let (p, h) = Phone::with_ada();
    p.edit("Ada", "Ada L.", &["1"]);
    p.add("Bea", "2");
    h.then("put", |_| {
        let _ = p.store.borrow_mut().contacts_off("a1");
    });
    let o = p.sync(&h);
    assert_eq!((o.toasts.len(), o.error, p.names(), p.account().card_sync), (0, None, vec!["Bea".to_string()], 0));
    assert!(p.own("Bea") && p.store.borrow().cards.contacts.is_empty());
}

// ---- the download ----

fn many<'a>(n: usize) -> Server<'a> {
    let h = Server::default();
    for i in 0..n {
        h.card(&format!("{i:03}"), &format!("N{i:03}"), &[&format!("70{i:03}")]);
    }
    h
}

#[test]
fn a_first_sync_goes_on_where_it_stopped() {
    let (p, h) = (Phone::new(), many(220));
    let asked = |h: &Server| h.calls.borrow().iter().filter(|c| c.kind() == "cards").map(|c| c.body.matches("<d:href>").count()).collect::<Vec<_>>();
    for (n, have) in [(1, 50), (2, 150)] {
        for _ in 0..n {
            h.fail("cards", Fault::None);
        }
        h.fail("cards", Fault::Down);
        assert_eq!(p.sync(&h).error.as_deref(), Some("No network"));
        assert_eq!((p.names().len(), p.book().sync_token.as_str()), (have, ""));
    }
    p.well(&h);
    assert_eq!(asked(&h), [50, 20]);
    assert_eq!((p.names().len(), p.book().sync_token.as_str()), (220, "220"));
    p.well(&h);
    assert_eq!((asked(&h).len(), h.count("etags")), (0, 0));
}

#[test]
fn screen_off_finishes_the_book() {
    let (p, h) = (Phone::new(), many(120));
    h.books.replace(vec!["home", "work"]);
    h.set("/card/work/w.vcf", &text("w", "Work", &["8"]));
    // the list, then the first book
    p.left.set(2);
    let o = p.sync(&h);
    assert_eq!((o.error, o.next, p.names().len()), (None, Pause::None, 120));
    assert_eq!((p.book().sync_token.as_str(), p.account().card_sync), ("121", 0));
    p.left.set(1000);
    p.well(&h);
    assert_eq!(p.names().len(), 121);
    // and no change after the one under way
    p.edit("N000", "A", &["70000"]);
    p.edit("N001", "B", &["70001"]);
    p.left.set(2);
    p.sync(&h);
    assert_eq!((h.count("put"), p.queue().len()), (1, 1));
}

#[test]
fn permission_off_stops_at_once() {
    let (p, h) = (Phone::new(), many(120));
    h.then("cards", |_| p.gone.set(true));
    let o = p.sync(&h);
    assert_eq!((o.error, o.next, h.calls.borrow().last().unwrap().kind()), (None, Pause::None, "cards"));
    assert_eq!((h.count("cards"), p.names().len(), p.account().card_error.as_str()), (1, 50, ""));
    p.gone.set(false);
    p.well(&h);
    // between the look and the PUT
    p.edit("N000", "A", &["70000"]);
    h.then("get", |_| p.gone.set(true));
    let o = p.sync(&h);
    assert_eq!((o.error, h.count("put"), p.queue().len()), (None, 0, 1));
    p.gone.set(false);
    p.well(&h);
}

#[test]
fn an_edit_during_the_download_stays() {
    let (p, h) = Phone::with_ada();
    h.card("ada", "Ada", &["1", "2"]);
    h.then("cards", |_| {
        p.edit("Ada", "Ada L.", &["1"]);
        p.add("Bea", "5");
    });
    let o = p.sync(&h);
    assert_eq!((o.toasts.len(), p.names()), (0, vec!["Ada L.".to_string(), "Bea".to_string()]));
    // the server's Ada has another number since: it wins, and it is told
    assert_eq!(p.sync(&h).toasts, [CHANGED]);
    assert_eq!(p.names(), ["Ada", "Bea"]);
    p.well(&h);
    // nothing changed there: it goes up
    h.card("cleo", "Cleo", &["3"]);
    h.then("cards", |_| p.edit("Ada", "Ada L.", &["1", "2"]));
    p.sync(&h);
    p.well(&h);
    assert_eq!(p.names(), ["Ada L.", "Bea", "Cleo"]);
}

#[test]
fn an_edit_whose_contact_comes_back() {
    // cards.json was lost, and the server's list writes the address in
    // another way than the change has it
    let (p, h) = Phone::with_ada();
    p.edit("Ada", "Ada L.", &["1"]);
    let id = p.find("Ada L.").0;
    {
        let mut s = p.store.borrow_mut();
        s.cards.contacts.clear();
        s.compare_all(BOOK);
    }
    h.odd.set(true);
    h.fail("put", Fault::Status(500));
    p.sync(&h);
    assert_eq!((p.names(), p.queue().len()), (vec!["Ada L.".to_string()], 1));
    p.well(&h);
    assert_eq!((h.all(), p.find("Ada L.").0), (vec![shown("Ada L.", &["1"])], id));
}

#[test]
fn too_many_changes_for_one_answer() {
    let (p, h) = Phone::with_ada();
    h.card("bea", "Bea", &["2"]);
    h.drop_card(&path("ada"));
    h.fail("delta", Fault::TooBig);
    p.well(&h);
    assert_eq!((h.count("etags"), p.names()), (1, vec!["Bea".to_string()]));
}

#[test]
fn a_card_in_trouble_is_asked_for_again() {
    let (p, h) = Phone::with_ada();
    h.card("bea", "Bea", &["2"]);
    let o = run_guarded(&Sick(&h), &p, "a1", 5000);
    assert_eq!((o.error, o.next, p.names()), (None, Pause::Short, vec!["Ada".to_string()]));
    p.well(&h);
    assert_eq!(p.names().len(), 2);
}

#[test]
fn a_photo_stays_off_the_interface_thread() {
    let raw = text("ada", "Dott. Ada; di Rossi", &["1", "2"]).replace("X-NOTE", &format!("PHOTO:{}\r\nX-NOTE", "A".repeat(100_000)));
    let small = slim(&raw);
    assert!(small.len() < 300);
    assert_eq!(vcard::read(&small), vcard::read(&raw));
    assert_eq!((slim("not a card"), vcard::read(&slim("BEGIN:VCARD\r\nUID:x\r\nEND:VCARD"))), (String::new(), Some(("x".into(), Shown::default()))));
}

#[test]
fn a_full_phone_stops() {
    let dir = std::env::temp_dir().join(format!("cheip-contactsync-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("cards.json.tmp")).unwrap();
    let (p, h) = (Phone::new(), many(120));
    p.store.borrow_mut().path = Some(dir.join("data.json"));
    let o = p.sync(&h);
    assert_eq!(o.error.as_deref(), Some("The contacts could not be saved on the phone"));
    assert!(h.count("cards") <= 1);
    std::fs::remove_dir(dir.join("cards.json.tmp")).unwrap();
    p.well(&h);
    assert_eq!(Store::open(dir.clone()).people().count(), 120);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn nothing_is_sent_that_is_not_noted() {
    let dir = std::env::temp_dir().join(format!("cheip-contactsync-note-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("data.json.tmp")).unwrap();
    let (p, h) = Phone::with_ada();
    p.store.borrow_mut().path = Some(dir.join("data.json"));
    p.edit("Ada", "Ada L.", &["1"]);
    p.add("Bea", "2");
    let o = p.sync(&h);
    assert_eq!((o.error.as_deref(), o.next), (Some("The contacts could not be saved on the phone"), Pause::Failed));
    assert_eq!((h.count("props"), h.count("put"), p.queue().len()), (0, 0, 2));
    std::fs::remove_dir(dir.join("data.json.tmp")).unwrap();
    p.well(&h);
    assert_eq!(h.all().len(), 2);
    let _ = std::fs::remove_dir_all(dir);
}

/// A write waits for the card, and these are on the interface thread
#[test]
fn no_step_on_the_store_writes_a_file() {
    struct Watch<'a>(&'a Phone, std::path::PathBuf);
    impl Desk for Watch<'_> {
        fn with<R: Send + 'static>(&self, f: impl FnOnce(&mut Store) -> R + Send + 'static) -> Option<R> {
            let files = || ["cards.json", "data.json"].map(|f| std::fs::read(self.1.join(f)).ok());
            let before = files();
            let r = self.0.with(f);
            assert!(files() == before, "written on the interface thread");
            r
        }
        fn go_on(&self) -> bool {
            true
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
    let dir = std::env::temp_dir().join(format!("cheip-contactsync-watch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (p, h) = (Phone::new(), many(120));
    p.store.borrow_mut().path = Some(dir.join("data.json"));
    let desk = Watch(&p, dir.clone());
    let sync = |at| {
        let o = run_guarded(&h, &desk, "a1", at);
        assert_eq!((o.toasts, o.error, o.next), (vec![], None, Pause::None));
        // and what the phone knows is in the files
        let (s, r) = (p.store.borrow(), Store::open(dir.clone()));
        assert_eq!((&r.cards, serde_json::to_string(&r.data).unwrap()), (&s.cards, serde_json::to_string(&s.data).unwrap()));
    };
    sync(1000);
    p.edit("N000", "A", &["70000"]);
    p.delete("N001");
    p.add("Bea", "5");
    sync(2000);
    assert_eq!((h.all().len(), p.queue().len()), (120, 0));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_download_writes_data_once() {
    let saves = |n: usize| {
        let (p, h) = (Phone::new(), many(n));
        let before = p.store.borrow().saves.get();
        p.well(&h);
        assert_eq!(h.count("cards"), n.div_ceil(50));
        let after = p.store.borrow().saves.get();
        after - before
    };
    assert_eq!(saves(40), saves(220));
}

#[test]
fn the_providers_contacts_have_a_host_of_their_own() {
    struct Ask(RefCell<Vec<String>>);
    impl Http for Ask {
        fn send(&self, _: &str, url: &str, _: &[(&str, &str)], _: &str) -> Result<Resp, String> {
            self.0.borrow_mut().push(url.into());
            Err("Connection Failed".into())
        }
    }
    for (server, kept, first) in [
        ("https://caldav.icloud.com/", "", "https://contacts.icloud.com/"),
        ("https://caldav.fastmail.com/", "", "https://carddav.fastmail.com/"),
        ("https://dav.example.test/x/", "", "https://dav.example.test/x/"),
        ("https://dav.example.test/", "https://cards.example.test/", "https://cards.example.test/"),
    ] {
        let p = Phone::new();
        {
            let a = &mut p.store.borrow_mut().data.accounts[0];
            (a.server, a.card_server, a.card_home) = (server.into(), kept.into(), String::new());
        }
        let http = Ask(RefCell::default());
        run_guarded(&http, &p, "a1", 1);
        assert_eq!(http.0.borrow().first().map(String::as_str), Some(first));
    }
}
