//! CalDAV on top of `dav`: find an account's calendars, and learn what
//! changed in one calendar since the last sync. Network in, plain data
//! out: nothing here touches the store, the screen or the permissions.
//! Address books (CardDAV) work the same way and share the code: servers
//! have the same faults with both.
//!
//! Hrefs given out are absolute URLs. An href the caller already knows
//! comes back exactly as the caller wrote it, however the server spells it.

use crate::dav::{join, parse_multi, request, DavError, Entry, Http, Multi};
use chrono::{Duration, NaiveDate};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};

/// What a collection holds
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Calendar,
    Book,
}

/// A calendar or an address book on the server
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RemoteCal {
    pub href: String,
    pub name: String,
    /// `#RRGGBB`, or empty
    pub color: String,
    pub ctag: String,
    pub sync_token: String,
    pub writable: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Found {
    pub principal: String,
    pub home: String,
    pub calendars: Vec<RemoteCal>,
}

/// A resource the phone has seen
#[derive(Debug, Clone, Default)]
pub struct Known {
    pub href: String,
    pub etag: String,
    /// its text is kept on the phone (it touches the window)
    pub has_raw: bool,
}

pub struct SyncIn<'a> {
    /// the absolute URL of the calendar or address book
    pub cal: &'a str,
    pub ctag: &'a str,
    pub sync_token: &'a str,
    pub known: &'a [Known],
    /// the window of dates, both included. An address book has no dates:
    /// `from`, `to` and `daily` are not looked at
    pub from: NaiveDate,
    pub to: NaiveDate,
    /// ask for the whole window even when a token is stored: events move
    /// into the window without changing on the server
    pub daily: bool,
}

/// What to change on the phone. A resource that is in none of the lists
/// stays as it is
#[derive(Debug, Clone, Default)]
pub struct SyncOut {
    /// (href, etag, raw)
    pub fetched: Vec<(String, String, String)>,
    /// (href, etag) outside the window: keep no text for these
    pub index: Vec<(String, String)>,
    /// Gone from the server, OR no longer in the window: do not tell the
    /// user these were deleted, and do not drop queued edits for them
    pub removed: Vec<String>,
    /// To store for the next sync, always (also when `unchanged`). When
    /// not `complete`, `sync_token` is the old one (empty if there was
    /// none, or the server refused it) and `ctag` may be empty: the next
    /// sync then covers the same changes again
    pub ctag: String,
    pub sync_token: String,
    /// The server named no change at all. Not the same as nothing to fetch:
    /// the phone's file can be ahead of the list on the screen, when the
    /// shell stopped between the two
    pub unchanged: bool,
    /// False when the server left out a resource it was asked for, or its
    /// list of the window was cut short or in doubt. Only a complete
    /// daily pass counts as done
    pub complete: bool,
    /// Of an address book: the changes never came to an end, the server has
    /// more from `sync_token` on. So what is in no list here can still have
    /// changed, `complete` or not. Always false for a calendar
    pub more: bool,
}

impl SyncOut {
    /// Nothing the server has is left out: what it does not name is not
    /// there, or as it was
    pub fn whole(&self) -> bool {
        self.complete && !self.more
    }
}

const PRINCIPAL: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:"><d:prop><d:current-user-principal/></d:prop></d:propfind>"#;

const HOME: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><c:calendar-home-set/></d:prop></d:propfind>"#;

const BOOK_HOME: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:carddav"><d:prop><c:addressbook-home-set/></d:prop></d:propfind>"#;

const CALENDARS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:cs="http://calendarserver.org/ns/" xmlns:a="http://apple.com/ns/ical/"><d:prop><d:resourcetype/><d:displayname/><a:calendar-color/><cs:getctag/><d:sync-token/><c:supported-calendar-component-set/><d:current-user-privilege-set/></d:prop></d:propfind>"#;

const BOOKS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:cs="http://calendarserver.org/ns/"><d:prop><d:resourcetype/><d:displayname/><cs:getctag/><d:sync-token/><d:current-user-privilege-set/></d:prop></d:propfind>"#;

const STATE: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:cs="http://calendarserver.org/ns/"><d:prop><d:sync-token/><cs:getctag/></d:prop></d:propfind>"#;

/// {from} and {to}: `YYYYMMDD`
const WINDOW: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:getetag/></d:prop><c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VEVENT"><c:time-range start="{from}T000000Z" end="{to}T000000Z"/></c:comp-filter></c:comp-filter></c:filter></c:calendar-query>"#;

/// Everything in an address book
const ETAGS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:"><d:prop><d:getetag/></d:prop></d:propfind>"#;

const CARD: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:"><d:prop><d:getetag/><d:getcontentlength/></d:prop></d:propfind>"#;

const DELTA: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:sync-collection xmlns:d="DAV:"><d:sync-token>{token}</d:sync-token><d:sync-level>1</d:sync-level><d:prop><d:getetag/></d:prop></d:sync-collection>"#;

const MULTIGET: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<c:calendar-multiget xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:getetag/><c:calendar-data/></d:prop>{hrefs}</c:calendar-multiget>"#;

const BOOK_MULTIGET: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<c:addressbook-multiget xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:carddav"><d:prop><d:getetag/><c:address-data/></d:prop>{hrefs}</c:addressbook-multiget>"#;

/// Resources asked for in one multiget
const GROUP: usize = 50;
/// Parts of one truncated sync report read in one go
const MAX_PARTS: usize = 50;

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// A request that answers with a multistatus. Anything else (a sign-in
/// page, a reply cut short) is an error, never an empty list
fn ask(http: &dyn Http, method: &str, url: &str, depth: &str, body: &str) -> Result<(String, Multi), DavError> {
    let (at, r) = request(http, method, url, Some(depth), body, &[])?;
    let m = parse_multi(&r.body).map_err(|e| DavError::Net(format!("unreadable answer: {e}")))?;
    Ok((at, m))
}

// ---- discovery ----

/// The account's calendars, from the address the user typed (RFC 6764)
pub fn discover(http: &dyn Http, server: &str) -> Result<Found, DavError> {
    find(http, server, Kind::Calendar)
}

/// The account's address books (RFC 6764): `Found.calendars` holds them
pub fn discover_books(http: &dyn Http, server: &str) -> Result<Found, DavError> {
    find(http, server, Kind::Book)
}

fn find(http: &dyn Http, server: &str, kind: Kind) -> Result<Found, DavError> {
    let (well_known, home_of) = match kind {
        Kind::Calendar => ("/.well-known/caldav", HOME),
        Kind::Book => ("/.well-known/carddav", BOOK_HOME),
    };
    let mut places = vec![server.to_string(), join(server, well_known)];
    if url::Url::parse(server.trim()).is_ok_and(|u| u.path() == "/") {
        places.push(join(server, "/remote.php/dav/"));
    }
    // why it failed, when that says more than "nothing here"
    let mut why = DavError::NotFound;
    for place in places {
        let (at, r) = match request(http, "PROPFIND", &place, Some("0"), PRINCIPAL, &[]) {
            Ok(x) => x,
            Err(e @ (DavError::Auth | DavError::Net(_))) => return Err(e),
            Err(e) => {
                if e == DavError::NeedsHttps || matches!(e, DavError::Status(429 | 500..)) {
                    why = e;
                }
                continue;
            }
        };
        // a plain web page answers too: not a DAV place, try the next
        let entries = parse_multi(&r.body).map(|m| m.entries).unwrap_or_default();
        let Some(p) = entries.iter().find(|e| !e.principal.is_empty()) else { continue };
        let principal = join(&at, &p.principal);
        let (at, m) = ask(http, "PROPFIND", &principal, "0", home_of)?;
        let homes = m.entries.iter().map(|e| if kind == Kind::Book { &e.book_home } else { &e.home });
        let home = homes.into_iter().find(|h| !h.is_empty()).map(|h| join(&at, h)).ok_or(DavError::NotFound)?;
        let calendars = list_kind(http, &home, kind)?;
        if calendars.is_empty() {
            return Err(DavError::NotFound);
        }
        return Ok(Found { principal, home, calendars });
    }
    Err(why)
}

/// The calendars under `home` that hold events. All of them, or an error:
/// one that is not in the list is taken for gone
pub fn list(http: &dyn Http, home: &str) -> Result<Vec<RemoteCal>, DavError> {
    list_kind(http, home, Kind::Calendar)
}

/// The address books under `home`: as `list`, all of them or an error
pub fn list_books(http: &dyn Http, home: &str) -> Result<Vec<RemoteCal>, DavError> {
    list_kind(http, home, Kind::Book)
}

fn list_kind(http: &dyn Http, home: &str, kind: Kind) -> Result<Vec<RemoteCal>, DavError> {
    let ours = |e: &Entry| if kind == Kind::Book { e.is_book } else { e.is_calendar };
    let (at, m) = ask(http, "PROPFIND", home, "1", if kind == Kind::Book { BOOKS } else { CALENDARS })?;
    if m.entries.iter().any(|e| e.failed && !ours(e)) {
        return Err(DavError::Net("a part of the list is missing".into()));
    }
    let cals = m.entries.into_iter().filter(|e| ours(e) && (kind == Kind::Book || e.has_vevent));
    Ok(cals
        .map(|e| RemoteCal { href: join(&at, &e.href), name: e.name, color: e.color, ctag: e.ctag, sync_token: e.sync_token, writable: e.writable })
        .collect())
}

// ---- one calendar or address book ----

/// Does the resource show on any day from `from` to `to`?
pub fn in_window(raw: &str, from: NaiveDate, to: NaiveDate) -> bool {
    let (a, b) = (from.to_string(), to.to_string());
    crate::ics::parse(raw, from, to).events.iter().any(|e| e.date >= a && e.date <= b)
}

/// The path of a URL as sent on the wire, with its query
fn path(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(u) => u[url::Position::BeforePath..url::Position::AfterQuery].to_string(),
        Err(_) => url.to_string(),
    }
}

/// Resources by `Sync::key`: the href for the caller, and the etag
type Wanted = BTreeMap<String, (String, String)>;

/// Takes each group of cards as soon as it is read; false stops
type Group<'a> = &'a mut dyn FnMut(&SyncOut) -> bool;

struct Sync<'a> {
    http: &'a dyn Http,
    s: &'a SyncIn<'a>,
    known: HashMap<String, &'a Known>,
    /// the calendar's own key, without the last slash
    own: String,
    kind: Kind,
    /// for an address book only: a calendar comes in one piece
    group: Option<RefCell<Group<'a>>>,
    /// `group` said to stop: no request after that
    stopped: Cell<bool>,
}

impl<'a> Sync<'a> {
    fn new(http: &'a dyn Http, s: &'a SyncIn<'a>) -> Self {
        let mut c = Sync { http, s, known: HashMap::new(), own: String::new(), kind: Kind::Calendar, group: None, stopped: Cell::new(false) };
        c.own = c.key(s.cal).trim_end_matches('/').to_string();
        c.known = s.known.iter().map(|k| (c.key(&k.href), k)).collect();
        c
    }

    /// One name for a resource however it is written: a path or a full
    /// URL, `@` or `%40`. A `%2F` stays apart from a real slash
    fn key(&self, href: &str) -> String {
        let p = path(&join(self.s.cal, href)).replace("%2F", "%252F").replace("%2f", "%252F");
        percent_encoding::percent_decode_str(&p).decode_utf8_lossy().into_owned()
    }

    /// (key, href for the caller), or None for the calendar itself and
    /// for collections inside it
    fn member(&self, href: &str) -> Option<(String, String)> {
        let key = self.key(href);
        if href.is_empty() || key.ends_with('/') || key == self.own {
            return None;
        }
        let href = self.known.get(&key).map(|k| k.href.clone()).unwrap_or_else(|| join(self.s.cal, href));
        Some((key, href))
    }

    /// The phone already has this very version
    fn have(&self, key: &str, etag: &str) -> bool {
        !etag.is_empty() && self.known.get(key).is_some_and(|k| k.has_raw && k.etag == etag)
    }

    fn report(&self, body: &str, depth: &str) -> Result<Multi, DavError> {
        Ok(ask(self.http, "REPORT", self.s.cal, depth, body)?.1)
    }

    /// The calendar's token and ctag now
    fn state(&self) -> Result<Entry, DavError> {
        let (_, m) = ask(self.http, "PROPFIND", self.s.cal, "0", STATE)?;
        Ok(m.entries.into_iter().next().unwrap_or_default())
    }

    /// Gives `got` to `group`, and asks it if there is time for more
    fn go_on(&self, got: &SyncOut) -> bool {
        if let Some(group) = &self.group {
            self.stopped.set(!(group.borrow_mut())(got));
        }
        !self.stopped.get()
    }

    /// Adds what one group brought to `out`. The cards of an address book
    /// go to `group` first and leave only their names in `out`: all of
    /// them with their photos are too much to hold. False: stop
    fn hand(&self, mut got: SyncOut, out: &mut SyncOut) -> bool {
        if self.group.is_some() {
            if !(got.fetched.is_empty() && got.index.is_empty() && got.removed.is_empty()) {
                self.go_on(&got);
            }
            got.fetched.iter_mut().for_each(|c| c.2 = String::new());
        }
        out.fetched.append(&mut got.fetched);
        out.index.append(&mut got.index);
        out.removed.append(&mut got.removed);
        !self.stopped.get()
    }

    /// Reads the wanted resources into `out`. Those the server left
    /// without an answer, or is in trouble with, are in no list there. A
    /// group too big for one answer is asked for in halves; a resource too
    /// big by itself goes to `index`, so that it does not hold up the rest
    /// for good. True: each has its text or a clear "not there".
    ///
    /// `trouble` gets the hrefs with any other answer (503, 403, no text),
    /// also when a later group is an error: those are there as far as
    /// anyone knows, and never removed. One the server said nothing of is
    /// not in it
    fn fetch(&self, want: &Wanted, out: &mut SyncOut, trouble: &mut HashSet<String>) -> Result<bool, DavError> {
        let mut all = true;
        // the depth that each RFC wants
        let (get, depth) = if self.kind == Kind::Book { (BOOK_MULTIGET, "0") } else { (MULTIGET, "1") };
        let want: Vec<_> = want.iter().collect();
        let mut groups: Vec<&[_]> = want.chunks(GROUP).rev().collect();
        while let Some(group) = groups.pop() {
            let hrefs: String = group.iter().map(|(_, (href, _))| format!("<d:href>{}</d:href>", escape(&path(href)))).collect();
            let mut left: HashMap<&str, &(String, String)> = group.iter().map(|(k, v)| (k.as_str(), *v)).collect();
            let mut got = SyncOut::default();
            let m = match self.report(&get.replace("{hrefs}", &hrefs), depth) {
                Err(DavError::TooBig) => {
                    if let [(_, one)] = group {
                        got.index.push((*one).clone());
                        if !self.hand(got, out) {
                            return Ok(false);
                        }
                    } else {
                        let (a, b) = group.split_at(group.len() / 2);
                        groups.extend([b, a]);
                    }
                    continue;
                }
                r => r?,
            };
            // the server failed in the middle of its answer
            let mut cut = false;
            for e in m.entries {
                let key = self.key(&e.href);
                let read = e.status == 200 && !e.data.trim().is_empty();
                if !read && !matches!(e.own_status, 404 | 410) {
                    match left.get(key.as_str()) {
                        Some((href, _)) if e.failed || !matches!(e.status, 404 | 410) => {
                            trouble.insert(href.clone());
                        }
                        Some(_) => {}
                        None => cut |= e.failed,
                    }
                    continue;
                }
                let Some((href, listed)) = left.remove(key.as_str()) else { continue };
                let etag = if e.etag.is_empty() { listed.clone() } else { e.etag };
                if !read {
                    got.removed.push(href.clone());
                } else if self.kind == Kind::Book || in_window(&e.data, self.s.from, self.s.to) {
                    got.fetched.push((href.clone(), etag, e.data));
                } else {
                    got.index.push((href.clone(), etag));
                }
            }
            if cut {
                trouble.extend(left.values().map(|x| x.0.clone()));
            }
            all &= left.is_empty();
            if !self.hand(got, out) {
                return Ok(false);
            }
        }
        Ok(all)
    }

    /// The changes since the stored token (RFC 6578). None: the token is
    /// no good, use the window
    fn delta(&self) -> Result<Option<SyncOut>, DavError> {
        let mut token = self.s.sync_token.to_string();
        // the last word on each resource; no etag: deleted
        let mut seen: BTreeMap<String, (String, Option<String>)> = BTreeMap::new();
        let mut unended = true;
        for _ in 0..MAX_PARTS {
            let m = match self.report(&DELTA.replace("{token}", &escape(&token)), "0") {
                Err(DavError::Status(400 | 403 | 409 | 410 | 412)) => return Ok(None),
                r => r?,
            };
            // 507: there is more, from the new token on
            let mut more = false;
            for e in m.entries {
                if e.status == 507 {
                    more = true;
                } else if let Some((key, href)) = self.member(&e.href) {
                    seen.insert(key, (href, (e.own_status != 404).then_some(e.etag)));
                }
            }
            let moved = !m.sync_token.is_empty() && m.sync_token != token;
            if moved {
                token = m.sync_token;
            }
            if !more {
                unended = false;
                break;
            }
            if !moved {
                return Ok(None);
            }
        }
        // when the parts never end, the last token is a good place to go
        // on from at the next sync
        let mut out = SyncOut { ctag: self.s.ctag.to_string(), unchanged: seen.is_empty(), more: unended && self.kind == Kind::Book, ..Default::default() };
        let (mut want, mut gone) = (Wanted::new(), Wanted::new());
        for (key, (href, etag)) in seen {
            match etag {
                None => {
                    gone.insert(key, (href, String::new()));
                }
                Some(etag) if !self.have(&key, &etag) => {
                    want.insert(key, (href, etag));
                }
                Some(_) => {}
            }
        }
        let mut trouble = HashSet::new();
        out.complete = self.fetch(&want, &mut out, &mut trouble)?;
        if self.stopped.get() {
            return Ok(Some(SyncOut { sync_token: self.s.sync_token.to_string(), ..out }));
        }
        // Nextcloud also says "deleted" of one that was put back under the
        // same address since: asked for once more by name. When it says
        // nothing of one, or does not take the question, what the report
        // said is true. One it is in trouble with may be there
        match self.fetch(&gone, &mut out, &mut trouble) {
            // not now
            Err(e @ DavError::Status(408 | 423 | 425 | 429)) => return Err(e),
            Ok(_) | Err(DavError::NotFound | DavError::Status(400..=499)) => {}
            Err(e) => return Err(e),
        }
        out.complete &= trouble.is_empty();
        if self.stopped.get() {
            // the rest was not looked at again: not said yet
            return Ok(Some(SyncOut { complete: false, sync_token: self.s.sync_token.to_string(), ..out }));
        }
        let there: HashSet<&String> = out.fetched.iter().map(|x| &x.0).chain(out.index.iter().map(|x| &x.0)).collect();
        out.removed = gone.into_values().map(|x| x.0).filter(|h| !there.contains(h) && !trouble.contains(h)).chain(std::mem::take(&mut out.removed)).collect();
        out.removed.sort();
        out.removed.dedup();
        out.sync_token = if out.complete { token } else { self.s.sync_token.to_string() };
        Ok(Some(out))
    }

    /// The server's list: the events of the window, or a whole address book
    fn listed(&self) -> Result<Multi, DavError> {
        if self.kind == Kind::Book {
            return Ok(ask(self.http, "PROPFIND", self.s.cal, "1", ETAGS)?.1);
        }
        // a day more on each side: the server may see all-day events in
        // another time zone
        let day = |d: NaiveDate| d.format("%Y%m%d").to_string();
        self.report(&WINDOW.replace("{from}", &day(self.s.from - Duration::days(1))).replace("{to}", &day(self.s.to + Duration::days(2))), "1")
    }

    /// The whole window, compared with what the phone has. `now` was read
    /// before: a change made in the meantime comes again next time.
    /// `keep` is the token to go back to if something is missing
    fn window(&self, now: Entry, keep: &str) -> Result<SyncOut, DavError> {
        let mut whole = true;
        let mut here = HashSet::new();
        let mut want = Wanted::new();
        for e in self.listed()?.entries {
            if e.status == 507 {
                whole = false;
            } else if let Some((key, href)) = self.member(&e.href) {
                if !self.have(&key, &e.etag) {
                    want.insert(key.clone(), (href, e.etag));
                }
                here.insert(key);
            } else if (e.failed || e.own_status >= 400) && self.key(&e.href).trim_end_matches('/') == self.own {
                // the server failed on the whole: what is not listed may be there
                whole = false;
            }
        }
        let mut out = SyncOut::default();
        let mut gone: Vec<_> = self.known.iter().filter(|(key, k)| k.has_raw && !here.contains(*key)).collect();
        gone.sort_by_key(|(key, _)| *key);
        // not one listed: do not take the server's word for it, ask
        // for each by name
        let doubt = whole && here.is_empty() && !gone.is_empty();
        if doubt {
            want.extend(gone.iter().map(|(key, k)| (key.to_string(), (k.href.clone(), k.etag.clone()))));
        } else if whole {
            out.removed.extend(gone.iter().map(|(_, k)| k.href.clone()));
        }
        let mut trouble = HashSet::new();
        let mut all = self.fetch(&want, &mut out, &mut trouble)?;
        let book = self.kind == Kind::Book;
        if doubt && !(out.fetched.is_empty() && (out.index.is_empty() || !book)) {
            whole = false;
        } else if doubt && !all && trouble.is_empty() && !self.stopped.get() {
            // Nextcloud leaves the missing ones out of its answer: one of
            // each group is asked for by its own address. Of an address
            // book every one, up to the first that is there: contacts do
            // not come back by themselves
            let told: HashSet<&String> = out.removed.iter().chain(out.index.iter().map(|x| &x.0)).collect();
            let left: Vec<String> = gone.iter().map(|(_, k)| &k.href).filter(|h| !told.contains(h)).cloned().collect();
            all = true;
            for href in left.iter().step_by(if book { 1 } else { GROUP }) {
                all = all && self.go_on(&SyncOut::default()) && missing(self.http, href)?;
            }
            if all {
                out.removed.extend(left);
            }
        }
        whole &= all;
        out.complete = whole;
        if whole {
            out.sync_token = now.sync_token;
            out.ctag = now.ctag;
        } else {
            // no ctag: the next sync must not take this one for complete
            out.sync_token = keep.to_string();
        }
        Ok(out)
    }

    fn run(&self) -> Result<SyncOut, DavError> {
        let s = self.s;
        if s.daily && self.kind == Kind::Calendar {
            return self.window(self.state()?, s.sync_token);
        }
        if !s.sync_token.is_empty() {
            return match self.delta()? {
                Some(out) => Ok(out),
                None => self.window(self.state()?, ""),
            };
        }
        let now = self.state()?;
        if !s.ctag.is_empty() && now.ctag == s.ctag {
            return Ok(SyncOut { ctag: now.ctag, sync_token: now.sync_token, unchanged: true, complete: true, ..Default::default() });
        }
        self.window(now, "")
    }
}

/// Does the server say that there is nothing at this address?
fn missing(http: &dyn Http, url: &str) -> Result<bool, DavError> {
    match request(http, "GET", url, None, "", &[]) {
        Err(DavError::NotFound | DavError::Status(410)) => Ok(true),
        Ok(_) | Err(DavError::TooBig) => Ok(false),
        Err(e) => Err(e),
    }
}

/// One resource as the server has it now: (etag, raw). None: it is not
/// there. An answer that says neither is an error; so is a calendar that
/// is itself gone (`NotFound`)
pub fn read(http: &dyn Http, cal: &str, href: &str) -> Result<Option<(String, String)>, DavError> {
    let url = join(cal, href);
    let body = MULTIGET.replace("{hrefs}", &format!("<d:href>{}</d:href>", escape(&path(&url))));
    let (_, m) = ask(http, "REPORT", cal, "1", &body)?;
    if let Some(e) = m.entries.iter().find(|e| e.status == 200 && !e.data.trim().is_empty()) {
        return Ok(Some((e.etag.clone(), e.data.clone())));
    }
    // Nextcloud leaves a missing one out of the answer
    if m.entries.iter().any(|e| matches!(e.own_status, 404 | 410)) || (m.entries.is_empty() && missing(http, &url)?) {
        return Ok(None);
    }
    Err(DavError::Net("no answer for the resource".into()))
}

/// What changed in one calendar. With a token only the changes are asked
/// for; without one (first sync, a token the server forgot, a server with
/// no tokens) and once a day, the events of the window
pub fn sync(http: &dyn Http, s: &SyncIn) -> Result<SyncOut, DavError> {
    Sync::new(http, s).run()
}

/// What changed in an address book. `group` gets each group of cards as
/// soon as it is read (`fetched`, `index` and `removed`; no tokens): what
/// was read stays read when the rest fails. False stops: then the result
/// is not `complete`. An empty group only asks if there is time to go on.
/// The result has the tokens and everything that is `removed`, also what a
/// group had: only here `complete` says whether it can be taken for certain.
/// `fetched` and `index` are empty, the groups had them all.
///
/// The caller stores the cards in `index` (too big to read) as known too,
/// with `has_raw` true, or a full list asks for them each time; and `ctag`
/// and `sync_token` from every Ok, also one that is not `complete`: they
/// are then the ones to go on from. Except when the stored ones were cleared
/// while this ran (`Store::set_book_state` sees to both)
pub fn sync_book(http: &dyn Http, s: &SyncIn, group: &mut dyn FnMut(&SyncOut) -> bool) -> Result<SyncOut, DavError> {
    let c = Sync { kind: Kind::Book, group: Some(RefCell::new(group)), ..Sync::new(http, s) };
    let mut out = c.run()?;
    out.fetched.clear();
    out.index.clear();
    Ok(out)
}

// ---- one card as it is stored ----

/// `read_card`'s error for a card whose letters are lost: it stays so
pub const NOT_UTF8: &str = "the card is not UTF-8";

/// One card as the server stores it: (etag, raw). None: it is not there.
/// An address book that is itself gone is an error (`NotFound`).
///
/// Nextcloud gives a 4.0 card as 3.0 when no version is asked for, and a
/// 3.0 card as 4.0 when that is asked for. Written back, a converted card
/// would change what the user did not touch
pub fn read_card(http: &dyn Http, book: &str, href: &str) -> Result<Option<(String, String)>, DavError> {
    let url = join(book, href);
    // it can change between two requests: once more, then another time
    for _ in 0..2 {
        match stored(http, &url) {
            Ok(None) => {}
            Err(DavError::NotFound | DavError::Status(410)) => {
                ask(http, "PROPFIND", book, "0", STATE)?;
                return Ok(None);
            }
            r => return r,
        }
    }
    Err(DavError::Net("the card changes while it is read".into()))
}

/// None: the card changed between the requests
fn stored(http: &dyn Http, url: &str) -> Result<Option<(String, String)>, DavError> {
    let (_, m) = ask(http, "PROPFIND", url, "0", CARD)?;
    let e = m.entries.into_iter().next().unwrap_or_default();
    if matches!(e.own_status, 404 | 410) {
        return Err(DavError::NotFound);
    }
    if e.status == 0 || e.failed {
        return Err(DavError::Net("no answer for the card".into()));
    }
    let get = |accept: &[(&str, &str)]| {
        let (_, r) = request(http, "GET", url, None, "", accept)?;
        let start = r.body.trim_start_matches('\u{feff}').trim_start();
        if !start.get(..11).is_some_and(|s| s.eq_ignore_ascii_case("BEGIN:VCARD")) {
            return Err(DavError::Net("the answer is not a card".into()));
        }
        let etag = if e.etag.is_empty() { r.etag.clone() } else { e.etag.clone() };
        let same = r.etag.is_empty() || bare_etag(&r.etag) == bare_etag(&etag);
        Ok(same.then_some((etag, r.body)))
    };
    // The length says which form is stored, but the 3.0 that Nextcloud
    // makes can be as long as the 4.0 it has. Its etag is the MD5 of the
    // stored text (as on all servers with SabreDAV): where the etag can be
    // an MD5, that is asked first. When nothing fits, or there is no
    // length to compare, the answer without a version is taken for the
    // card: as stored, or the server's own 3.0, which other phones work with
    let sum = |c: &(String, String)| md5_hex(&c.1).eq_ignore_ascii_case(bare_etag(&c.0));
    let fits = |c: &(String, String)| e.length == Some(c.1.len() as u64);
    let Some(first) = get(&[])? else { return Ok(None) };
    let tag = bare_etag(&first.0);
    let can_be_sum = tag.len() == 32 && tag.bytes().all(|b| b.is_ascii_hexdigit());
    if sum(&first) || (fits(&first) && !can_be_sum) {
        return Ok(Some(first));
    }
    let four = match get(&[("Accept", "text/vcard; version=4.0")]) {
        // it has no such version to give
        Err(DavError::Status(400 | 406 | 415)) => first.clone(),
        r => match r? {
            // without an etag in the props, only the two answers can tell
            Some(four) if bare_etag(&four.0) == tag => four,
            _ => return Ok(None),
        },
    };
    let card = if sum(&four) || (!fits(&first) && fits(&four)) { four } else { first };
    // letters that were not UTF-8 are lost by now: written back, they
    // would be lost on the server too
    if card.1.contains('\u{fffd}') && !sum(&card) && !fits(&card) {
        return Err(DavError::Net(NOT_UTF8.into()));
    }
    Ok(Some(card))
}

/// The etag without what a web server in front adds when it packs the
/// answer: `W/"x"` (nginx), `"x-gzip"` (Apache)
pub(crate) fn bare_etag(etag: &str) -> &str {
    let e = etag.trim().trim_start_matches("W/").trim_matches('"');
    e.strip_suffix("-gzip").unwrap_or(e)
}

#[cfg(feature = "native")]
fn md5_hex(s: &str) -> String {
    format!("{:x}", md5::compute(s))
}

#[cfg(not(feature = "native"))]
fn md5_hex(_: &str) -> String {
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dav::Resp;
    use std::cell::{Cell, RefCell};

    const CAL: &str = "https://cloud.example.test/remote.php/dav/calendars/test/personal/";
    const DIR: &str = "/remote.php/dav/calendars/test/personal/";

    fn fixture(name: &str) -> String {
        let p = format!("{}/src/testdata/dav/{}", env!("CARGO_MANIFEST_DIR"), name);
        std::fs::read_to_string(&p).unwrap_or_else(|_| panic!("{p}"))
    }

    #[derive(Clone, Debug)]
    struct Call {
        method: String,
        url: String,
        depth: String,
        body: String,
    }

    /// As a body: the server sent more than we read
    const TOO_BIG: &str = "(too big)";

    type Answer = Result<(u16, String), String>;

    /// Answers through a function of the call, and records every call
    struct Fake<'a> {
        answer: Box<dyn Fn(&Call) -> Answer + 'a>,
        calls: RefCell<Vec<Call>>,
    }

    impl<'a> Fake<'a> {
        fn new(answer: impl Fn(&Call) -> Answer + 'a) -> Self {
            Fake { answer: Box::new(answer), calls: RefCell::new(Vec::new()) }
        }
        /// The kind of each call, in order
        fn kinds(&self) -> Vec<&'static str> {
            self.calls.borrow().iter().map(kind).collect()
        }
        fn body(&self, i: usize) -> String {
            self.calls.borrow()[i].body.clone()
        }
        fn urls(&self) -> Vec<String> {
            self.calls.borrow().iter().map(|c| c.url.clone()).collect()
        }
    }

    impl Http for Fake<'_> {
        fn send(&self, method: &str, url: &str, headers: &[(&str, &str)], body: &str) -> Result<Resp, String> {
            let depth = headers.iter().find(|(k, _)| *k == "Depth").map(|(_, v)| v.to_string()).unwrap_or_default();
            let c = Call { method: method.into(), url: url.into(), depth, body: body.into() };
            // no server would read it otherwise
            if method != "GET" {
                roxmltree::Document::parse(body).unwrap_or_else(|e| panic!("{e}: {body}"));
            }
            self.calls.borrow_mut().push(c.clone());
            let (status, body) = (self.answer)(&c)?;
            let too_big = body == TOO_BIG;
            Ok(Resp { status, body: if too_big { String::new() } else { body }, too_big, ..Default::default() })
        }
    }

    fn kind(c: &Call) -> &'static str {
        match c.method.as_str() {
            "PROPFIND" if c.body.contains("getetag") => "etags",
            "PROPFIND" => "props",
            "GET" => "file",
            "REPORT" if c.body.contains("sync-collection") => "delta",
            "REPORT" if c.body.contains("calendar-multiget") => "multiget",
            "REPORT" if c.body.contains("addressbook-multiget") => "cards",
            "REPORT" if c.body.contains("calendar-query") => "query",
            _ => "?",
        }
    }

    fn multi(inner: &str) -> Answer {
        Ok((207, format!(r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:cs="http://calendarserver.org/ns/" xmlns:b="urn:ietf:params:xml:ns:carddav">{inner}</d:multistatus>"#)))
    }
    fn tag(href: &str, etag: &str) -> String {
        format!("<d:response><d:href>{href}</d:href><d:propstat><d:prop><d:getetag>{etag}</d:getetag></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>")
    }
    fn bare(href: &str, status: u16) -> String {
        format!("<d:response><d:href>{href}</d:href><d:status>HTTP/1.1 {status} X</d:status></d:response>")
    }
    fn token(t: &str) -> String {
        format!("<d:sync-token>{t}</d:sync-token>")
    }
    fn props(tok: &str, ctag: &str) -> Answer {
        multi(&format!("<d:response><d:href>{DIR}</d:href><d:propstat><d:prop><d:sync-token>{tok}</d:sync-token><cs:getctag>{ctag}</cs:getctag></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"))
    }
    fn vevent(day: &str) -> String {
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:x\r\nDTSTART;VALUE=DATE:{day}\r\nSUMMARY:X\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n")
    }
    fn data(href: &str, etag: &str, day: &str) -> String {
        format!("<d:response><d:href>{href}</d:href><d:propstat><d:prop><d:getetag>{etag}</d:getetag><c:calendar-data>{}</c:calendar-data></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>", vevent(day))
    }
    /// The hrefs a multiget asks for
    fn asked(c: &Call) -> Vec<String> {
        c.body.split("<d:href>").skip(1).map(|p| p.split("</d:href>").next().unwrap().to_string()).collect()
    }
    /// Every href asked for, on a day inside the window
    fn all_data(c: &Call) -> Answer {
        multi(&asked(c).iter().map(|h| data(h, "new", "20261215")).collect::<String>())
    }

    /// ...but b.ics, which is not there
    fn data_but_b(c: &Call) -> Answer {
        multi(&asked(c).iter().map(|h| if h.ends_with("/b.ics") { bare(h, 404) } else { data(h, "new", "20261215") }).collect::<String>())
    }

    fn url(name: &str) -> String {
        format!("{CAL}{name}")
    }
    fn known(name: &str, etag: &str, has_raw: bool) -> Known {
        Known { href: url(name), etag: etag.into(), has_raw }
    }
    fn day(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }
    fn input<'a>(ctag: &'a str, sync_token: &'a str, known: &'a [Known]) -> SyncIn<'a> {
        SyncIn { cal: CAL, ctag, sync_token, known, from: day("2026-09-27"), to: day("2028-01-30"), daily: false }
    }
    fn hrefs(o: &SyncOut) -> Vec<&str> {
        o.fetched.iter().map(|f| f.0.as_str()).collect()
    }

    // ---- discovery ----

    #[test]
    fn discover_nextcloud() {
        let f = Fake::new(|c| match c.url.as_str() {
            "https://cloud.example.test/remote.php/dav/" => Ok((207, fixture("nextcloud-principal.xml"))),
            u if u.ends_with("/principals/users/test/") => Ok((207, fixture("nextcloud-home.xml"))),
            u if u.ends_with("/calendars/test/") => Ok((207, fixture("nextcloud-calendars.xml"))),
            u => panic!("{u}"),
        });
        let r = discover(&f, "https://cloud.example.test/remote.php/dav/").unwrap();
        assert_eq!(f.kinds(), ["props"; 3]);
        assert_eq!(f.calls.borrow().iter().map(|c| c.depth.clone()).collect::<Vec<_>>(), ["0", "0", "1"]);
        assert_eq!(r.principal, "https://cloud.example.test/remote.php/dav/principals/users/test/");
        assert_eq!(r.home, "https://cloud.example.test/remote.php/dav/calendars/test/");
        assert_eq!(r.calendars.len(), 2);
        let p = &r.calendars[0];
        assert_eq!((p.href.as_str(), p.name.as_str(), p.color.as_str(), p.writable), (CAL, "Personal", "#00679e", true));
        assert_eq!(p.sync_token, "http://sabre.io/ns/sync/2");
        assert_eq!(p.ctag, "http://sabre.io/ns/sync/2");
        assert!(!r.calendars[1].writable);
    }

    #[test]
    fn discover_icloud_hops_host() {
        let f = Fake::new(|c| match c.url.as_str() {
            "https://caldav.icloud.com/" | "https://p42-caldav.icloud.com/1234567890/principal/" => Ok((207, fixture("icloud-principal.xml"))),
            "https://p42-caldav.icloud.com/1234567890/calendars/" => Ok((207, fixture("icloud-calendars.xml"))),
            u => panic!("{u}"),
        });
        let r = discover(&f, "https://caldav.icloud.com/").unwrap();
        assert_eq!(r.principal, "https://p42-caldav.icloud.com/1234567890/principal/");
        assert_eq!(r.calendars.len(), 1);
        assert_eq!(r.calendars[0].name, "Home");
        assert_eq!(r.calendars[0].href, "https://p42-caldav.icloud.com/1234567890/calendars/home/");
    }

    /// The Nextcloud answers, with the principal only at `at`
    fn nextcloud_at<'a>(at: &'a str, other: u16) -> Fake<'a> {
        Fake::new(move |c| match c.url.as_str() {
            u if u == at => Ok((207, fixture("nextcloud-principal.xml"))),
            u if u.ends_with("/principals/users/test/") => Ok((207, fixture("nextcloud-home.xml"))),
            u if u.ends_with("/calendars/test/") => Ok((207, fixture("nextcloud-calendars.xml"))),
            _ => Ok((other, "<html>hello</html>".into())),
        })
    }

    #[test]
    fn discover_falls_back_to_well_known() {
        // not found, not allowed, a web page: all mean "not here"
        for other in [404, 405, 200] {
            let f = nextcloud_at("https://cloud.example.test/.well-known/caldav", other);
            assert_eq!(discover(&f, "https://cloud.example.test/").unwrap().calendars.len(), 2);
            assert_eq!(f.urls()[1], "https://cloud.example.test/.well-known/caldav");
            assert_eq!(f.urls().len(), 4);
        }
    }

    #[test]
    fn discover_tries_the_nextcloud_path_on_a_bare_host() {
        let at = "https://cloud.example.test/remote.php/dav/";
        let f = nextcloud_at(at, 404);
        assert!(discover(&f, "https://cloud.example.test").is_ok());
        assert_eq!(f.urls()[2], at);
        let f = nextcloud_at(at, 404);
        assert_eq!(discover(&f, "https://cloud.example.test/dav/").unwrap_err(), DavError::NotFound);
        assert_eq!(f.urls().len(), 2);
    }

    #[test]
    fn discover_errors() {
        // a wrong password or no network stops at once
        let f = Fake::new(|_| Ok((401, String::new())));
        assert_eq!(discover(&f, "https://cloud.example.test/").unwrap_err(), DavError::Auth);
        assert_eq!(f.urls().len(), 1);
        let f = Fake::new(|_| Err("timed out".into()));
        assert!(matches!(discover(&f, "https://cloud.example.test/"), Err(DavError::Net(_))));
        assert_eq!(f.urls().len(), 1);
        for code in [429, 503] {
            let f = Fake::new(move |_| Ok((code, String::new())));
            assert_eq!(discover(&f, "https://cloud.example.test/").unwrap_err(), DavError::Status(code));
        }
        let f = Fake::new(|_| Ok((404, String::new())));
        assert_eq!(discover(&f, "http://cloud.example.test/").unwrap_err(), DavError::NeedsHttps);
        assert!(f.urls().is_empty());
        // an account with no calendars
        let f = Fake::new(|c| match c.depth.as_str() {
            "1" => multi(""),
            _ => Ok((207, fixture("icloud-principal.xml"))),
        });
        assert_eq!(discover(&f, "https://caldav.icloud.com/").unwrap_err(), DavError::NotFound);
    }

    // ---- the window path ----

    #[test]
    fn first_sync_uses_time_range() {
        let f = Fake::new(|c| match kind(c) {
            "props" => props("t1", "c1"),
            "query" => multi(&(tag(DIR, "x") + &tag(&format!("{DIR}a.ics"), "1") + &tag(&format!("{DIR}far.ics"), "1"))),
            "multiget" => multi(&(data(&format!("{DIR}a.ics"), "1", "20261215") + &data(&format!("{DIR}far.ics"), "1", "20300101"))),
            k => panic!("{k}"),
        });
        let o = sync(&f, &input("", "", &[])).unwrap();
        // the token is read before the query: a change in between comes
        // again with the next sync instead of being lost
        assert_eq!(f.kinds(), ["props", "query", "multiget"]);
        assert_eq!(f.calls.borrow()[0].depth, "0");
        assert_eq!(f.calls.borrow()[1].depth, "1");
        assert!(f.body(1).contains(r#"<c:comp-filter name="VCALENDAR"><c:comp-filter name="VEVENT">"#), "{}", f.body(1));
        // a day more on each side, for the time zones
        assert!(f.body(1).contains(r#"time-range start="20260926T000000Z" end="20280201T000000Z""#), "{}", f.body(1));
        assert!(f.calls.borrow().iter().all(|c| !c.body.contains("sync-collection")));
        assert_eq!(hrefs(&o), [url("a.ics")]);
        assert_eq!(o.index, [(url("far.ics"), "1".to_string())]);
        assert_eq!((o.sync_token.as_str(), o.ctag.as_str(), o.unchanged), ("t1", "c1", false));
    }

    #[test]
    fn window_compares_etags() {
        let k = [known("same.ics", "1", true), known("changed.ics", "1", true), known("noraw.ics", "1", false), known("gone.ics", "1", true), known("old.ics", "1", false)];
        let f = Fake::new(|c| match kind(c) {
            "props" => props("", "c2"),
            "query" => multi(&[("same", "1"), ("changed", "2"), ("noraw", "1"), ("new", "1")].map(|(n, e)| tag(&format!("{DIR}{n}.ics"), e)).concat()),
            _ => all_data(c),
        });
        let o = sync(&f, &input("c1", "", &k)).unwrap();
        assert_eq!(f.kinds(), ["props", "query", "multiget"]);
        assert_eq!(hrefs(&o), [url("changed.ics"), url("new.ics"), url("noraw.ics")]);
        // old.ics has no text here: it is only outside the window
        assert_eq!(o.removed, [url("gone.ics")]);
        assert_eq!((o.ctag.as_str(), o.sync_token.as_str()), ("c2", ""));
    }

    #[test]
    fn daily_pass_fetches_new_in_window() {
        let k = [known("a.ics", "1", false), known("b.ics", "1", true)];
        let f = Fake::new(|c| match kind(c) {
            "props" => props("t1", "c1"),
            "query" => multi(&(tag(&format!("{DIR}a.ics"), "1") + &tag(&format!("{DIR}b.ics"), "1"))),
            "multiget" => all_data(c),
            k => panic!("{k}"),
        });
        let o = sync(&f, &SyncIn { daily: true, ..input("c1", "t1", &k) }).unwrap();
        assert!(o.complete);
        assert_eq!(hrefs(&o), [url("a.ics")]);
        assert!(o.removed.is_empty() && o.index.is_empty());
        assert_eq!(o.sync_token, "t1");
    }

    #[test]
    fn ctag_unchanged_does_nothing() {
        let k = [known("a.ics", "1", true)];
        let f = Fake::new(|_| props("", "c1"));
        let o = sync(&f, &input("c1", "", &k)).unwrap();
        assert!(o.unchanged && o.complete && o.removed.is_empty());
        assert_eq!(o.ctag, "c1");
        assert_eq!(f.kinds(), ["props"]);
    }

    // ---- the token path ----

    #[test]
    fn delta_sync_fetches_changed_and_drops_deleted() {
        let k = [known("nc-1.ics", "\"old\"", true), known("nc-2.ics", "\"2\"", true), known("nc-3.ics", "\"3\"", true)];
        let f = Fake::new(|c| match kind(c) {
            "delta" => Ok((207, fixture("nextcloud-sync-delta.xml"))),
            "multiget" => Ok((207, fixture("nextcloud-multiget.xml"))),
            k => panic!("{k}"),
        });
        let o = sync(&f, &input("", "http://sabre.io/ns/sync/4?a&b", &k)).unwrap();
        assert_eq!(f.kinds(), ["delta", "multiget", "multiget"], "what was deleted is asked for once more");
        assert!(f.body(0).contains("<d:sync-token>http://sabre.io/ns/sync/4?a&amp;b</d:sync-token>"));
        assert_eq!(asked(&f.calls.borrow()[1]), [format!("{DIR}nc-1.ics")]);
        assert_eq!(hrefs(&o), [url("nc-1.ics")]);
        assert_eq!(o.fetched[0].1, "\"0ccd2fe5eb43fdfccfb715a39f132d79\"");
        assert!(o.fetched[0].2.contains("SUMMARY:Standup (moved)"));
        assert_eq!(o.removed, [url("nc-2.ics")]);
        assert_eq!(o.sync_token, "http://sabre.io/ns/sync/6");
    }

    #[test]
    fn empty_delta_is_unchanged() {
        let k = [known("a.ics", "1", true)];
        let f = Fake::new(|_| multi(&token("t2")));
        let o = sync(&f, &input("", "t1", &k)).unwrap();
        assert!(o.unchanged && o.removed.is_empty());
        assert_eq!(o.sync_token, "t2");
        assert_eq!(f.kinds(), ["delta"]);
    }

    #[test]
    fn bad_token_falls_back_to_full() {
        for code in [400, 403, 409, 410, 412] {
            let f = Fake::new(|c| match kind(c) {
                "delta" => Ok((code, String::new())),
                "props" => props("t9", "c9"),
                "query" => multi(&tag(&format!("{DIR}a.ics"), "1")),
                _ => all_data(c),
            });
            let o = sync(&f, &input("", "t1", &[])).unwrap();
            assert_eq!(f.kinds(), ["delta", "props", "query", "multiget"], "{code}");
            assert!(f.body(2).contains("time-range"));
            assert_eq!(o.sync_token, "t9");
        }
    }

    #[test]
    fn other_errors_are_returned() {
        for (code, want) in [(401, DavError::Auth), (500, DavError::Status(500)), (503, DavError::Status(503)), (507, DavError::Full), (404, DavError::NotFound)] {
            let f = Fake::new(|_| Ok((code, String::new())));
            assert_eq!(sync(&f, &input("", "t1", &[])).unwrap_err(), want);
            assert_eq!(f.kinds(), ["delta"]);
        }
        let f = Fake::new(|_| Err("timed out".into()));
        assert_eq!(sync(&f, &input("", "t1", &[])).unwrap_err(), DavError::Net("timed out".into()));
        assert_eq!(f.kinds(), ["delta"]);
    }

    #[test]
    fn multiget_in_groups_of_50() {
        let f = Fake::new(|c| match kind(c) {
            "delta" => multi(&((0..120).map(|i| tag(&format!("{DIR}e{i}.ics"), "1")).collect::<String>() + &token("t2"))),
            _ => all_data(c),
        });
        let o = sync(&f, &input("", "t1", &[])).unwrap();
        assert_eq!(f.kinds(), ["delta", "multiget", "multiget", "multiget"]);
        assert_eq!(f.calls.borrow()[1..].iter().map(|c| asked(c).len()).collect::<Vec<_>>(), [50, 50, 20]);
        assert_eq!(o.fetched.len(), 120);
    }

    #[test]
    fn truncated_delta_continues() {
        let k = [known("a.ics", "0", true), known("b.ics", "0", true)];
        let f = Fake::new(|c| match kind(c) {
            "delta" if c.body.contains(">t1<") => multi(&(tag(&format!("{DIR}a.ics"), "1") + &tag(&format!("{DIR}b.ics"), "1") + &bare(DIR, 507) + &token("t2"))),
            // b.ics is deleted in the second part
            "delta" if c.body.contains(">t2<") => multi(&(tag(&format!("{DIR}c.ics"), "1") + &bare(&format!("{DIR}b.ics"), 404) + &token("t3"))),
            "multiget" => data_but_b(c),
            k => panic!("{k}"),
        });
        let o = sync(&f, &input("", "t1", &k)).unwrap();
        assert_eq!(f.kinds(), ["delta", "delta", "multiget", "multiget"]);
        assert_eq!(hrefs(&o), [url("a.ics"), url("c.ics")]);
        assert_eq!(o.removed, [url("b.ics")]);
        assert_eq!(o.sync_token, "t3");
    }

    #[test]
    fn truncated_delta_has_an_end() {
        // always more: stop after a while, and go on from there next time
        let n = std::cell::Cell::new(0);
        let f = Fake::new(|_| {
            n.set(n.get() + 1);
            multi(&(bare(DIR, 507) + &token(&format!("n{}", n.get()))))
        });
        let o = sync(&f, &input("", "t1", &[])).unwrap();
        assert_eq!(f.kinds().len(), MAX_PARTS);
        assert_eq!(o.sync_token, format!("n{MAX_PARTS}"));
        // truncated without a new token: the window instead
        let f = Fake::new(|c| match kind(c) {
            "delta" => multi(&(bare(DIR, 507) + &token("t1"))),
            "props" => props("t5", ""),
            _ => multi(""),
        });
        let o = sync(&f, &input("", "t1", &[])).unwrap();
        assert_eq!(f.kinds(), ["delta", "props", "query"]);
        assert_eq!(o.sync_token, "t5");
    }

    // ---- nothing lost, nothing dropped by mistake ----

    #[test]
    fn failed_window_query_removes_nothing() {
        let k = [known("a.ics", "1", true), known("b.ics", "1", true)];
        let cut = multi(&tag(&format!("{DIR}a.ics"), "1")).unwrap().1.replace("</d:multistatus>", "");
        for body in [String::new(), "<html>sign in</html>".into(), cut] {
            let f = Fake::new(|c| if kind(c) == "props" { props("t2", "c2") } else { Ok((207, body.clone())) });
            assert!(matches!(sync(&f, &input("c1", "", &k)), Err(DavError::Net(_))), "{body}");
        }
    }

    #[test]
    fn empty_window_is_checked_before_removing() {
        // no event listed: each known one is asked for, and only a 404 drops it
        let k = [known("a.ics", "1", true), known("b.ics", "1", true)];
        let f = Fake::new(|c| match kind(c) {
            "props" => props("t2", "c2"),
            "query" => multi(""),
            _ => multi(&asked(c).iter().map(|h| bare(h, 404)).collect::<String>()),
        });
        let o = sync(&f, &input("c1", "", &k)).unwrap();
        assert_eq!(f.kinds(), ["props", "query", "multiget"]);
        assert_eq!(o.removed, [url("a.ics"), url("b.ics")]);
        assert!(o.complete);
        assert_eq!(o.sync_token, "t2");
        // they are all there: the list was wrong, so ask it again next time
        let f = Fake::new(|c| match kind(c) {
            "props" => props("t2", "c2"),
            "query" => multi(""),
            _ => all_data(c),
        });
        let o = sync(&f, &input("c1", "", &k)).unwrap();
        assert!(o.removed.is_empty() && !o.complete);
        assert_eq!((o.sync_token.as_str(), o.ctag.as_str()), ("", ""));
    }

    #[test]
    fn a_missing_one_is_left_out_of_nextclouds_answer() {
        // one: it is asked for by its own address, and only a 404 is a no
        let one = |status| Fake::new(move |c| Ok(if kind(c) == "file" { (status, String::new()) } else { (207, fixture("nextcloud-multiget-missing.xml")) }));
        let f = one(404);
        assert_eq!(read(&f, CAL, &url("a.ics")), Ok(None));
        assert_eq!(f.urls(), [CAL.to_string(), url("a.ics")]);
        assert!(matches!(read(&one(200), CAL, &url("a.ics")), Err(DavError::Net(_))));
        assert_eq!(read(&one(503), CAL, &url("a.ics")), Err(DavError::Status(503)));

        // the whole window: one of each group is asked for
        let k: Vec<Known> = (0..60).map(|i| known(&format!("{i:02}.ics"), "1", true)).collect();
        let all = |status| {
            Fake::new(move |c| match kind(c) {
                "props" => props("t2", "c2"),
                "query" => multi(""),
                "file" => Ok((status, String::new())),
                _ => Ok((207, fixture("nextcloud-multiget-missing.xml"))),
            })
        };
        let f = all(404);
        let o = sync(&f, &input("c1", "", &k)).unwrap();
        assert_eq!(f.kinds(), ["props", "query", "multiget", "multiget", "file", "file"]);
        assert_eq!((o.removed.len(), o.complete, o.sync_token.as_str()), (60, true, "t2"));
        // it is there: the list was wrong
        let o = sync(&all(200), &input("c1", "", &k)).unwrap();
        assert_eq!((o.removed.len(), o.complete, o.sync_token.as_str()), (0, false, ""));
    }

    #[test]
    fn deleted_and_put_back_on_nextcloud() {
        // deleted and put back under the same address since the last sync:
        // the report says 404 for it, but it is there
        let k = [known("u.ics", "1", true)];
        let there = Cell::new(true);
        let f = Fake::new(|c| match kind(c) {
            "delta" => Ok((207, fixture("nextcloud-sync-delta-back.xml"))),
            _ if there.get() => multi(&data(&format!("{DIR}u.ics"), "2", "20261215")),
            _ => Ok((207, fixture("nextcloud-multiget-missing.xml"))),
        });
        let o = sync(&f, &input("", "t1", &k)).unwrap();
        assert_eq!((hrefs(&o), &o.removed), (vec![url("u.ics").as_str()], &vec![url("u-deleted.ics")]));
        assert!(o.complete && o.sync_token.ends_with("/9"));
        // gone for good: left out of the second answer as well
        there.set(false);
        let o = sync(&f, &input("", "t1", &k)).unwrap();
        assert_eq!((o.fetched.len(), o.removed.len(), o.complete), (0, 2, true));
        assert_eq!(f.kinds(), ["delta", "multiget"].repeat(2));
    }

    #[test]
    fn no_second_look_at_what_is_gone() {
        // it does not answer for missing ones: what the report said is true
        let k = [known("u.ics", "1", true)];
        for (status, ok) in [(400, true), (403, true), (404, true), (410, true), (401, false), (408, false), (429, false), (500, false), (503, false), (507, false)] {
            let f = Fake::new(|c| match kind(c) {
                "delta" => Ok((207, fixture("nextcloud-sync-delta-back.xml"))),
                _ => Ok((status, String::new())),
            });
            let o = sync(&f, &input("", "t1", &k));
            assert_eq!(o.is_ok(), ok, "{status}");
            if let Ok(o) = o {
                assert_eq!((o.fetched.len(), o.removed.len(), o.complete), (0, 2, true), "{status}");
            }
        }
        let f = Fake::new(|c| if kind(c) == "delta" { Ok((207, fixture("nextcloud-sync-delta-back.xml"))) } else { Err("Network Error".into()) });
        assert!(sync(&f, &input("", "t1", &k)).is_err());
    }

    #[test]
    fn a_list_with_a_hole_in_it() {
        let cal = |n: &str| format!("<d:response><d:href>{DIR}{n}/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/><c:calendar/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>");
        let half = |status: &str| format!("<d:response><d:href>{DIR}b/</d:href><d:propstat><d:prop><d:displayname>b</d:displayname></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat><d:propstat><d:prop><d:resourcetype/></d:prop><d:status>HTTP/1.1 {status}</d:status></d:propstat></d:response>");
        for (more, whole) in [
            (String::new(), true),
            (bare(&format!("{DIR}b/"), 404), true),
            (bare(&format!("{DIR}b/"), 403), true),
            (half("404 Not Found"), true),
            (bare(DIR, 507), false),
            (bare(&format!("{DIR}b/"), 500), false),
            (bare(&format!("{DIR}b/"), 503), false),
            (half("500 Internal Server Error"), false),
        ] {
            let f = Fake::new(|_| multi(&(cal("a") + &more)));
            let l = list(&f, CAL);
            assert_eq!(l.as_ref().map(|l| l.len()).ok(), whole.then_some(1), "{more}");
        }
    }

    #[test]
    fn delta_from_radicale() {
        const RAD: &str = "https://rad.example.test/test/personal/";
        let k = ["a.ics", "b.ics"].map(|n| Known { href: format!("{RAD}{n}"), etag: "1".into(), has_raw: true });
        let f = Fake::new(|c| if kind(c) == "delta" { Ok((207, fixture("radicale-sync-delta.xml"))) } else { data_but_b(c) });
        let o = sync(&f, &SyncIn { cal: RAD, ..input("", "t1", &k) }).unwrap();
        assert_eq!((hrefs(&o), &o.removed), (vec![k[0].href.as_str()], &vec![k[1].href.clone()]));
        assert!(o.complete && o.sync_token.ends_with("127a"));
    }

    #[test]
    fn truncated_window_removes_nothing_and_keeps_the_token() {
        let k = [known("a.ics", "1", true), known("b.ics", "1", true)];
        let f = Fake::new(|c| match kind(c) {
            "props" => props("t2", "c2"),
            "query" => multi(&(tag(&format!("{DIR}a.ics"), "1") + &bare(DIR, 507))),
            k => panic!("{k}"),
        });
        let o = sync(&f, &SyncIn { daily: true, ..input("c1", "t1", &k) }).unwrap();
        assert!(o.removed.is_empty() && o.fetched.is_empty() && !o.complete);
        assert_eq!((o.sync_token.as_str(), o.ctag.as_str()), ("t1", ""));
    }

    #[test]
    fn missing_from_multiget_is_asked_again() {
        // b.ics is left out, c.ics fails, d.ics is gone by now, e.ics has no text
        let k = [known("b.ics", "0", true), known("c.ics", "0", true)];
        let answer = |c: &Call| match kind(c) {
            "delta" => multi(&(["a", "b", "c", "d", "e"].map(|n| tag(&format!("{DIR}{n}.ics"), "1")).concat() + &token("t2"))),
            "multiget" => multi(&(data(&format!("{DIR}a.ics"), "1", "20261215") + &bare(&format!("{DIR}c.ics"), 500) + &bare(&format!("{DIR}d.ics"), 404) + &tag(&format!("{DIR}e.ics"), "1"))),
            k => panic!("{k}"),
        };
        let f = Fake::new(answer);
        let o = sync(&f, &input("", "t1", &k)).unwrap();
        assert_eq!(hrefs(&o), [url("a.ics")]);
        assert!(o.index.is_empty());
        assert_eq!(o.removed, [url("d.ics")]);
        // the token stays, so the next report lists them again
        assert_eq!(o.sync_token, "t1");
        assert!(!o.complete);
        // next time: a.ics is known by now and not fetched twice
        let k = [known("a.ics", "1", true), known("b.ics", "0", true), known("c.ics", "0", true)];
        let f = Fake::new(|c| if kind(c) == "delta" { answer(c) } else { all_data(c) });
        let o = sync(&f, &input("", "t1", &k)).unwrap();
        assert_eq!(hrefs(&o), ["b.ics", "c.ics", "d.ics", "e.ics"].map(url));
        assert_eq!(o.sync_token, "t2");
        assert!(o.complete);
        // a first sync with a hole starts over: no token, no ctag
        let f = Fake::new(|c| match kind(c) {
            "props" => props("t2", "c2"),
            "query" => multi(&tag(&format!("{DIR}a.ics"), "1")),
            _ => multi(""),
        });
        let o = sync(&f, &input("", "", &[])).unwrap();
        assert_eq!((o.sync_token.as_str(), o.ctag.as_str()), ("", ""));
    }

    #[test]
    fn incomplete_daily_pass() {
        let k = [known("a.ics", "1", false)];
        let f = Fake::new(|c| match kind(c) {
            "props" => props("t2", "c2"),
            "query" => multi(&tag(&format!("{DIR}a.ics"), "1")),
            _ => multi(""),
        });
        let o = sync(&f, &SyncIn { daily: true, ..input("c1", "t1", &k) }).unwrap();
        assert!(!o.complete && !o.unchanged);
        assert_eq!(o.sync_token, "t1");
    }

    #[test]
    fn too_big_group_is_split() {
        let f = Fake::new(|c| match kind(c) {
            "delta" => multi(&((10..70).map(|i| tag(&format!("{DIR}e{i}.ics"), "1")).collect::<String>() + &token("t2"))),
            _ if asked(c).len() > 13 => Ok((207, TOO_BIG.into())),
            _ => all_data(c),
        });
        let o = sync(&f, &input("", "t1", &[])).unwrap();
        // 50 -> 25 + 25 -> 12 + 13 each, then the last 10
        assert_eq!(f.calls.borrow()[1..].iter().map(|c| asked(c).len()).collect::<Vec<_>>(), [50, 25, 12, 13, 25, 12, 13, 10]);
        assert_eq!(hrefs(&o), (10..70).map(|i| url(&format!("e{i}.ics"))).collect::<Vec<_>>());
        assert!(o.complete && o.index.is_empty());
        assert_eq!(o.sync_token, "t2");
    }

    #[test]
    fn one_too_big_resource_is_only_indexed() {
        let k = [known("b.ics", "0", true)];
        let f = Fake::new(|c| match kind(c) {
            "delta" => multi(&(["a", "b", "c", "d"].map(|n| tag(&format!("{DIR}{n}.ics"), "1")).concat() + &token("t2"))),
            _ if asked(c).iter().any(|h| h.ends_with("/b.ics")) => Ok((207, TOO_BIG.into())),
            _ => all_data(c),
        });
        let o = sync(&f, &input("", "t1", &k)).unwrap();
        assert_eq!(hrefs(&o), ["a.ics", "c.ics", "d.ics"].map(url));
        assert_eq!(o.index, [(url("b.ics"), "1".to_string())]);
        assert!(o.complete && o.removed.is_empty());
        assert_eq!(o.sync_token, "t2");
    }

    #[test]
    fn unreadable_multiget_is_not_split() {
        let f = Fake::new(|c| match kind(c) {
            "delta" => multi(&(["a", "b"].map(|n| tag(&format!("{DIR}{n}.ics"), "1")).concat() + &token("t2"))),
            _ => Ok((200, "<html>sign in</html>".into())),
        });
        assert!(matches!(sync(&f, &input("", "t1", &[])), Err(DavError::Net(_))));
        assert_eq!(f.kinds(), ["delta", "multiget"]);
    }

    #[test]
    fn only_a_response_404_means_deleted() {
        // a.ics has no etag to give, which is not the same as deleted
        let no_etag = |h: &str| format!("<d:response><d:href>{h}</d:href><d:propstat><d:prop><d:getetag/></d:prop><d:status>HTTP/1.1 404 Not Found</d:status></d:propstat></d:response>");
        let k = [known("a.ics", "1", true), known("b.ics", "1", true)];
        let delta = multi(&(no_etag(&format!("{DIR}a.ics")) + &bare(&format!("{DIR}b.ics"), 404) + &token("t2")));
        let f = Fake::new(|c| if kind(c) == "delta" { delta.clone() } else { data_but_b(c) });
        let o = sync(&f, &input("", "t1", &k)).unwrap();
        assert_eq!(hrefs(&o), [url("a.ics")]);
        assert_eq!(o.removed, [url("b.ics")]);
        // the same answer to the multiget does not delete it either
        let f = Fake::new(|c| if kind(c) == "delta" { delta.clone() } else { multi(&no_etag(&asked(c)[0])) });
        let o = sync(&f, &input("", "t1", &k)).unwrap();
        assert_eq!(o.removed, [url("b.ics")]);
        assert!(!o.complete);
    }

    #[test]
    fn deleted_then_changed_across_parts() {
        let k = [known("a.ics", "0", true)];
        let f = Fake::new(|c| match kind(c) {
            "delta" if c.body.contains(">t1<") => multi(&(bare(&format!("{DIR}a.ics"), 404) + &bare(DIR, 507) + &token("t2"))),
            "delta" => multi(&(tag(&format!("{DIR}a.ics"), "2") + &token("t3"))),
            _ => all_data(c),
        });
        let o = sync(&f, &input("", "t1", &k)).unwrap();
        assert_eq!(hrefs(&o), [url("a.ics")]);
        assert!(o.removed.is_empty());
        assert_eq!(o.sync_token, "t3");
    }

    #[test]
    fn leaving_the_window() {
        let k = [known("a.ics", "1", true), known("b.ics", "1", true)];
        // moved to a far day: the delta brings it, only the etag is kept
        let f = Fake::new(|c| match kind(c) {
            "delta" => multi(&(tag(&format!("{DIR}a.ics"), "2") + &token("t2"))),
            _ => multi(&data(&format!("{DIR}a.ics"), "2", "20300101")),
        });
        let o = sync(&f, &input("", "t1", &k)).unwrap();
        assert_eq!(o.index, [(url("a.ics"), "2".to_string())]);
        assert!(o.fetched.is_empty() && o.removed.is_empty());
        // the days went by: the daily pass no longer lists it
        let f = Fake::new(|c| match kind(c) {
            "props" => props("t2", "c2"),
            "query" => multi(&tag(&format!("{DIR}b.ics"), "1")),
            k => panic!("{k}"),
        });
        let o = sync(&f, &SyncIn { daily: true, ..input("c1", "t1", &k) }).unwrap();
        assert_eq!(o.removed, [url("a.ics")]);
        assert!(o.complete && o.fetched.is_empty() && o.index.is_empty());
    }

    #[test]
    fn hrefs_match_however_written() {
        // known as a path with %40, listed absolute with @, fetched as a path
        let k = [known("a%40x.ics", "1", true), known("b.ics", "1", true)];
        let f = Fake::new(|c| match kind(c) {
            "props" => props("t2", "c2"),
            // the calendar itself, without its last slash and absolute
            "query" => multi(&(tag(CAL.trim_end_matches('/'), "9") + &tag(&url("a@x.ics"), "2") + &tag("b.ics", "1") + &tag(&url("n.ics?p=1&amp;q=2"), "1"))),
            _ => multi(&(data(&format!("{DIR}a@x.ics"), "2", "20261215") + &data(&format!("{DIR}n.ics?p=1&amp;q=2"), "1", "20261215"))),
        });
        let o = sync(&f, &input("c1", "", &k)).unwrap();
        assert_eq!(asked(&f.calls.borrow()[2]), [format!("{DIR}a%40x.ics"), format!("{DIR}n.ics?p=1&amp;q=2")]);
        // the caller's own spelling comes back
        assert_eq!(hrefs(&o), [url("a%40x.ics"), url("n.ics?p=1&q=2")]);
        assert!(o.removed.is_empty());
        assert_eq!(o.sync_token, "t2");
    }

    #[test]
    fn window_of_dates() {
        let (from, to) = (day("2026-12-01"), day("2026-12-31"));
        assert!(in_window(&vevent("20261201"), from, to));
        assert!(in_window(&vevent("20261231"), from, to));
        assert!(!in_window(&vevent("20261130"), from, to));
        assert!(!in_window(&vevent("20270101"), from, to));
        // an old series that still goes on
        let series = |rule: &str| vevent("20200106").replace("SUMMARY", &format!("RRULE:{rule}\r\nSUMMARY"));
        assert!(in_window(&series("FREQ=WEEKLY"), from, to));
        assert!(!in_window(&series("FREQ=WEEKLY;COUNT=3"), from, to));
        // a task is not an event
        assert!(!in_window(&vevent("20261215").replace("VEVENT", "VTODO"), from, to));
        assert!(!in_window("", from, to));
    }

    // ---- address books ----

    const BOOK: &str = "https://cloud.example.test/remote.php/dav/addressbooks/users/test/contacts/";
    const BDIR: &str = "/remote.php/dav/addressbooks/users/test/contacts/";

    fn vcf(n: &str) -> String {
        format!("{BOOK}{n}.vcf")
    }
    fn vcard(version: &str, n: &str) -> String {
        format!("BEGIN:VCARD\r\nVERSION:{version}\r\nUID:{n}\r\nFN:Ada {n}\r\nEND:VCARD\r\n")
    }
    fn card(href: &str, etag: &str) -> String {
        format!("<d:response><d:href>{href}</d:href><d:propstat><d:prop><d:getetag>{etag}</d:getetag><b:address-data>{}</b:address-data></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>", vcard("3.0", "x"))
    }
    /// Every card asked for
    fn all_cards(c: &Call) -> Answer {
        multi(&asked(c).iter().map(|h| card(h, "new")).collect::<String>())
    }
    fn have(n: &str, etag: &str) -> Known {
        Known { href: vcf(n), etag: etag.into(), has_raw: true }
    }
    fn book<'a>(ctag: &'a str, sync_token: &'a str, known: &'a [Known]) -> SyncIn<'a> {
        SyncIn { cal: BOOK, ..input(ctag, sync_token, known) }
    }
    /// The groups that came, and the end. `stop`: after so many calls, the
    /// empty ones between two questions included
    fn sync_groups(f: &Fake, s: &SyncIn, stop: usize) -> (Vec<SyncOut>, Result<SyncOut, DavError>) {
        let mut got: Vec<SyncOut> = Vec::new();
        let mut calls = 0;
        let end = sync_book(f, s, &mut |g| {
            if !nothing(g) {
                got.push(g.clone());
            }
            calls += 1;
            calls < stop
        });
        (got, end)
    }
    fn nothing(o: &SyncOut) -> bool {
        o.fetched.is_empty() && o.index.is_empty() && o.removed.is_empty()
    }

    /// (server, principal, home, the list of the home): the answers of a
    /// server with that home, found at `at`
    fn book_server<'a>(at: &'a str, principal: &'a str, home: &'a str, books: &'a str) -> Fake<'a> {
        let prop = |p: String| multi(&format!("<d:response><d:href>/</d:href><d:propstat><d:prop>{p}</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"));
        Fake::new(move |c| {
            let to = |x: &str| c.url == join(at, x);
            if c.body.contains("current-user-principal") && c.url == at {
                prop(format!("<d:current-user-principal><d:href>{principal}</d:href></d:current-user-principal>"))
            } else if c.body.contains("addressbook-home-set") && to(principal) {
                prop(format!("<b:addressbook-home-set><d:href>{home}</d:href></b:addressbook-home-set>"))
            } else if c.depth == "1" && to(home) {
                Ok((207, fixture(books)))
            } else {
                Ok((404, String::new()))
            }
        })
    }

    #[test]
    fn finds_books() {
        let found = |f: &Fake, server: &str| {
            let r = discover_books(f, server).unwrap();
            (r.home, r.calendars.into_iter().map(|b| (b.href, b.name, b.writable)).collect::<Vec<_>>())
        };
        let b = |href: &str, name: &str, writable| (href.to_string(), name.to_string(), writable);

        let at = "https://cloud.example.test/remote.php/dav/";
        let home = "/remote.php/dav/addressbooks/users/test/";
        let f = book_server(at, "/remote.php/dav/principals/users/test/", home, "nextcloud-books.xml");
        let (h, l) = found(&f, "https://cloud.example.test");
        assert_eq!(f.urls()[..3], ["https://cloud.example.test".to_string(), "https://cloud.example.test/.well-known/carddav".into(), at.into()]);
        assert_eq!(h, join(at, home));
        assert_eq!(l.len(), 4);
        assert_eq!(l[0], b(BOOK, "Contacts", true));
        assert_eq!(l[3], b(&join(at, &format!("{home}z-app-generated--contactsinteraction--recent/")), "Recently contacted", false));

        let f = book_server("https://rad.example.test/", "/test/", "/test/", "radicale-books.xml");
        assert_eq!(found(&f, "https://rad.example.test/").1, [b("https://rad.example.test/test/work/", "Work", true)]);

        let f = book_server("https://contacts.icloud.com/", "/1234567890/principal/", "https://p42-contacts.icloud.com:443/1234567890/carddavhome/", "icloud-books.xml");
        assert_eq!(found(&f, "https://contacts.icloud.com/").1, [b("https://p42-contacts.icloud.com/1234567890/carddavhome/card/", "", true)]);

        let at = "https://carddav.fastmail.com/.well-known/carddav";
        let dir = "https://carddav.fastmail.com/dav/addressbooks/user/test@example.test/";
        let f = book_server(at, "/dav/principals/user/test@example.test/", "/dav/addressbooks/user/test@example.test/", "fastmail-books.xml");
        assert_eq!(found(&f, "https://carddav.fastmail.com/").1, [b(&format!("{dir}Default/"), "Personal", true), b(&format!("{dir}Directory/"), "Everyone", false)]);
    }

    #[test]
    fn lists_only_books() {
        let f = Fake::new(|_| Ok((207, fixture("radicale-books.xml"))));
        let l = list_books(&f, "https://rad.example.test/test/").unwrap();
        assert_eq!(l.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["Work"]);
        assert!(l[0].writable && l[0].sync_token.starts_with("http://radicale.org/ns/sync/") && l[0].ctag == l[0].sync_token);
        // and no address book among the calendars
        assert_eq!(list(&f, "https://rad.example.test/test/").unwrap().iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["Personal"]);
        let f = Fake::new(|_| Ok((207, fixture("nextcloud-books.xml"))));
        let l = list_books(&f, &join(BOOK, "..")).unwrap();
        assert_eq!(l.iter().map(|b| b.writable).collect::<Vec<_>>(), [true, true, false, false]);
        // a list with a hole is no list
        let f = Fake::new(|_| multi(&bare(BDIR, 500)));
        assert!(matches!(list_books(&f, BOOK), Err(DavError::Net(_))));
    }

    #[test]
    fn delta_of_a_book() {
        let k = [have("a", "0"), have("b", "0"), have("back", "0"), have("same", "1")];
        let f = Fake::new(|c| match kind(c) {
            "delta" => multi(&(tag(&format!("{BDIR}a.vcf"), "1") + &tag(&format!("{BDIR}same.vcf"), "1") + &tag(&format!("{BDIR}n.vcf"), "1") + &bare(&format!("{BDIR}b.vcf"), 404) + &bare(&format!("{BDIR}back.vcf"), 404) + &token("t2"))),
            // Nextcloud leaves b.vcf out: it is not there
            "cards" => multi(&asked(c).iter().filter(|h| !h.ends_with("/b.vcf")).map(|h| card(h, "2")).collect::<String>()),
            k => panic!("{k}"),
        });
        let (g, end) = sync_groups(&f, &book("c1", "t1", &k), 9);
        let end = end.unwrap();
        assert_eq!(f.kinds(), ["delta", "cards", "cards"]);
        assert_eq!(f.calls.borrow().iter().map(|c| c.depth.clone()).collect::<Vec<_>>(), ["0", "0", "0"]);
        assert_eq!(g.iter().map(hrefs).collect::<Vec<_>>(), [vec![vcf("a").as_str(), &vcf("n")], vec![vcf("back").as_str()]]);
        assert_eq!((g[0].fetched[0].1.as_str(), g[0].fetched[0].2.replace("\r\n", "\n")), ("2", vcard("3.0", "x").replace("\r\n", "\n")));
        assert!(g.iter().all(|g| g.sync_token.is_empty() && g.ctag.is_empty() && g.removed.is_empty()));
        // the end has the token, and what no group got
        assert_eq!(end.removed, [vcf("b")]);
        assert!(end.fetched.is_empty() && end.index.is_empty() && end.complete && !end.unchanged);
        assert_eq!(end.sync_token, "t2");

        // nothing new: no group
        let f = Fake::new(|_| multi(&token("t3")));
        let (g, end) = sync_groups(&f, &book("c1", "t2", &k), 9);
        let end = end.unwrap();
        assert!(g.is_empty() && end.unchanged && end.complete);
        assert_eq!(end.sync_token, "t3");

        // one left without an answer: the token stays
        let f = Fake::new(|c| if kind(c) == "delta" { multi(&(tag(&format!("{BDIR}a.vcf"), "1") + &token("t2"))) } else { multi("") });
        let (g, end) = sync_groups(&f, &book("c1", "t1", &k), 9);
        let end = end.unwrap();
        assert!(g.is_empty() && !end.complete && nothing(&end));
        assert_eq!(end.sync_token, "t1");
    }

    #[test]
    fn the_end_repeats_what_is_gone() {
        // a group said it, before it was known whether the sync completes
        let k = [have("b", "0")];
        let f = Fake::new(|c| if kind(c) == "delta" { multi(&(bare(&format!("{BDIR}b.vcf"), 404) + &token("t2"))) } else { multi(&bare(&format!("{BDIR}b.vcf"), 404)) });
        let (g, end) = sync_groups(&f, &book("", "t1", &k), 9);
        let end = end.unwrap();
        assert_eq!((g.len(), &g[0].removed, g[0].complete), (1, &vec![vcf("b")], false));
        assert_eq!((&end.removed, end.complete), (&vec![vcf("b")], true));
    }

    #[test]
    fn full_list_when_the_token_is_refused() {
        let k = [have("a", "0"), have("gone", "1"), have("same", "1")];
        // `daily` is for calendars: a book has no days
        for (tok, daily, first) in [("t1", true, 1), ("t1", false, 1), ("", false, 0)] {
            let f = Fake::new(|c| match kind(c) {
                "delta" => Ok((403, String::new())),
                "props" => props("t9", "c9"),
                "etags" => multi(&(tag(BDIR, "x") + &tag(&format!("{BDIR}a.vcf"), "1") + &tag(&format!("{BDIR}same.vcf"), "1") + &tag(&format!("{BDIR}n.vcf"), "1"))),
                "cards" => all_cards(c),
                k => panic!("{k}"),
            });
            let (g, end) = sync_groups(&f, &SyncIn { daily, ..book("c1", tok, &k) }, 9);
            let end = end.unwrap();
            assert_eq!(f.kinds()[first..], ["props", "etags", "cards"]);
            assert_eq!(f.calls.borrow()[first + 1].depth, "1");
            assert_eq!(hrefs(&g[0]), [vcf("a"), vcf("n")]);
            assert_eq!((g.len(), &end.removed), (1, &vec![vcf("gone")]));
            assert!(end.complete && end.fetched.is_empty());
            assert_eq!((end.sync_token.as_str(), end.ctag.as_str()), ("t9", "c9"));
        }
        // no token, the ctag as it was: nothing to list
        let f = Fake::new(|_| props("", "c1"));
        let (g, end) = sync_groups(&f, &book("c1", "", &k), 9);
        assert!(g.is_empty() && end.unwrap().unchanged);
        assert_eq!(f.kinds(), ["props"]);
    }

    #[test]
    fn groups_come_one_by_one() {
        let many = |c: &Call| match kind(c) {
            "delta" => multi(&((0..120).map(|i| tag(&format!("{BDIR}{i:03}.vcf"), "1")).collect::<String>() + &bare(&format!("{BDIR}z.vcf"), 404) + &token("t2"))),
            "props" => props("t2", "c2"),
            "etags" => multi(&(0..120).map(|i| tag(&format!("{BDIR}{i:03}.vcf"), "1")).collect::<String>()),
            "cards" => multi(&asked(c).iter().filter(|h| !h.ends_with("/z.vcf")).map(|h| card(h, "1")).collect::<String>()),
            k => panic!("{k}"),
        };
        let k = [have("z", "1")];
        for (tok, before) in [("t1", vec!["delta"]), ("", vec!["props", "etags"])] {
            // each is given before the next is asked for
            let f = Fake::new(many);
            let mut sizes = Vec::new();
            let end = sync_book(&f, &book("c1", tok, &k), &mut |g| {
                sizes.push((g.fetched.len(), f.kinds().iter().filter(|k| **k == "cards").count()));
                true
            })
            .unwrap();
            assert_eq!(sizes, [(50, 1), (50, 2), (20, 3)]);
            assert!(end.complete && end.fetched.is_empty());
            assert_eq!((end.sync_token.as_str(), &end.removed), ("t2", &vec![vcf("z")]));

            // stopped after the first
            let f = Fake::new(many);
            let (g, end) = sync_groups(&f, &book("c1", tok, &k), 1);
            let end = end.unwrap();
            assert_eq!(f.kinds(), [before, vec!["cards"]].concat());
            assert_eq!((g.len(), g[0].fetched.len()), (1, 50));
            assert!(!end.complete && !end.unchanged && end.fetched.is_empty());
            assert_eq!(end.sync_token, tok);
            // a deletion in the changes was not looked at a second time:
            // not said yet. One that a whole list shows is sure
            assert_eq!(end.removed.is_empty(), tok == "t1");
        }
        // on the last group too, and in the second look at what is gone
        let f = Fake::new(|c| if kind(c) == "delta" { multi(&(bare(&format!("{BDIR}y.vcf"), 404) + &bare(&format!("{BDIR}z.vcf"), 404) + &token("t2"))) } else { multi(&card(&asked(c)[0], "3")) });
        let (g, end) = sync_groups(&f, &book("", "t1", &k), 1);
        let end = end.unwrap();
        assert_eq!((hrefs(&g[0]), end.complete, end.sync_token.as_str()), (vec![vcf("y").as_str()], false, "t1"));
        assert!(end.removed.is_empty());
    }

    #[test]
    fn changes_without_an_end_say_so() {
        let n = Cell::new(0);
        let f = Fake::new(|c| match kind(c) {
            "delta" => {
                n.set(n.get() + 1);
                multi(&(tag(&format!("{BDIR}{:03}.vcf", n.get()), "1") + &bare(BDIR, 507) + &token(&format!("n{}", n.get()))))
            }
            _ => all_cards(c),
        });
        let end = sync_groups(&f, &book("", "t1", &[]), 9).1.unwrap();
        assert_eq!((end.complete, end.more, end.whole()), (true, true, false));
        assert_eq!(end.sync_token, format!("n{MAX_PARTS}"), "the next one goes on from there");
        // a calendar's result says nothing of it
        let f = Fake::new(|_| {
            n.set(n.get() + 1);
            multi(&(bare(DIR, 507) + &token(&format!("n{}", n.get()))))
        });
        let o = sync(&f, &input("", "t1", &[])).unwrap();
        assert!(o.complete && !o.more);
        // one that ends in its last part has no more
        n.set(0);
        let f = Fake::new(|c| match kind(c) {
            "delta" => {
                n.set(n.get() + 1);
                multi(&(if n.get() < MAX_PARTS { bare(BDIR, 507) } else { String::new() } + &token(&format!("n{}", n.get()))))
            }
            _ => all_cards(c),
        });
        assert!(sync_groups(&f, &book("", "t1", &[]), 9).1.unwrap().whole());
    }

    #[test]
    fn a_failure_after_some_groups() {
        let n = Cell::new(0);
        let f = Fake::new(|c| match kind(c) {
            "delta" => multi(&((0..60).map(|i| tag(&format!("{BDIR}{i:03}.vcf"), "1")).collect::<String>() + &token("t2"))),
            _ if n.replace(1) == 0 => all_cards(c),
            _ => Err("timed out".into()),
        });
        let (g, end) = sync_groups(&f, &book("", "t1", &[]), 9);
        assert_eq!((g.len(), g[0].fetched.len(), end.unwrap_err()), (1, 50, DavError::Net("timed out".into())));
    }

    #[test]
    fn a_card_too_big_is_only_listed() {
        let f = Fake::new(|c| match kind(c) {
            "delta" => multi(&(["a", "b", "c", "d"].map(|n| tag(&format!("{BDIR}{n}.vcf"), "1")).concat() + &token("t2"))),
            _ if asked(c).iter().any(|h| h.ends_with("/b.vcf")) => Ok((207, TOO_BIG.into())),
            _ => all_cards(c),
        });
        let (g, end) = sync_groups(&f, &book("", "t1", &[]), 9);
        assert_eq!(g.iter().flat_map(hrefs).collect::<Vec<_>>(), ["a", "c", "d"].map(vcf));
        assert_eq!(g.iter().flat_map(|g| g.index.clone()).collect::<Vec<_>>(), [(vcf("b"), "1".to_string())]);
        let end = end.unwrap();
        assert!(end.complete && nothing(&end));
        assert_eq!(end.sync_token, "t2");
    }

    #[test]
    fn an_empty_list_is_not_believed() {
        let k: Vec<Known> = (0..60).map(|i| have(&format!("{i:02}"), "1")).collect();
        let run = |cards: &dyn Fn(&Call) -> Answer, file: u16, stop: usize| {
            let f = Fake::new(|c| match kind(c) {
                "props" => props("t2", "c2"),
                "etags" => multi(""),
                "file" => Ok((file, String::new())),
                _ => cards(c),
            });
            let (g, end) = sync_groups(&f, &book("c1", "", &k), stop);
            (f.kinds(), g, end.unwrap())
        };
        // all there: the list was wrong
        let (kinds, g, end) = run(&all_cards, 200, 9);
        assert_eq!(kinds, ["props", "etags", "cards", "cards"]);
        assert_eq!(g.iter().map(|g| g.fetched.len()).collect::<Vec<_>>(), [50, 10]);
        assert!(nothing(&end) && !end.complete);
        assert_eq!((end.sync_token.as_str(), end.ctag.as_str()), ("", ""));
        // a 404 for each: gone. The groups say it, and the end once more
        let gone = |c: &Call| multi(&asked(c).iter().map(|h| bare(h, 404)).collect::<String>());
        let (_, g, end) = run(&gone, 200, 9);
        assert_eq!(g.iter().map(|g| g.removed.len()).collect::<Vec<_>>(), [50, 10]);
        assert_eq!((end.removed.len(), end.fetched.len(), end.index.len(), end.complete), (60, 0, 0, true));
        // left out of the answer (Nextcloud): each by its own address
        let silent = |_: &Call| multi("");
        let (kinds, g, end) = run(&silent, 404, 999);
        assert_eq!((&kinds[..4], &kinds[4..]), (&["props", "etags", "cards", "cards"][..], &["file"; 60][..]));
        assert_eq!((g.len(), end.removed.len(), end.complete, end.sync_token.as_str()), (0, 60, true, "t2"));
        let (kinds, _, end) = run(&silent, 200, 999);
        assert_eq!(kinds.len(), 5, "the first one there is enough");
        assert!(nothing(&end) && !end.complete);
        // the stop rule is asked before each
        let (kinds, _, end) = run(&silent, 404, 4);
        assert_eq!(kinds[4..], ["file"; 3]);
        assert!(nothing(&end) && !end.complete);
        assert_eq!((end.sync_token.as_str(), end.ctag.as_str()), ("", ""));
        // stopped: no question more
        let (kinds, _, end) = run(&gone, 404, 1);
        assert_eq!(kinds, ["props", "etags", "cards"]);
        assert_eq!((end.removed.len(), end.complete), (50, false));

        for body in ["<html>sign in</html>", ""] {
            let f = Fake::new(|c| if kind(c) == "props" { props("t2", "c2") } else { Ok((200, body.into())) });
            assert!(matches!(sync_groups(&f, &book("c1", "", &k), 9).1, Err(DavError::Net(_))));
        }
    }

    #[test]
    fn one_missing_card_does_not_take_the_others_along() {
        // the list is empty and the answer says nothing: one is gone, but
        // another of the same group is there
        let k: Vec<Known> = (0..60).map(|i| have(&format!("{i:02}"), "1")).collect();
        let f = Fake::new(|c| match kind(c) {
            "props" => props("t2", "c2"),
            "file" => Ok((if c.url == vcf("03") { 200 } else { 404 }, String::new())),
            _ => multi(""),
        });
        let (_, end) = sync_groups(&f, &book("c1", "", &k), 999);
        let end = end.unwrap();
        assert_eq!(f.kinds()[4..], ["file"; 4]);
        assert!(nothing(&end) && !end.complete);
        assert_eq!((end.sync_token.as_str(), end.ctag.as_str()), ("", ""));
        // one that is only too big to read is there as well
        let k = [have("a", "1"), have("b", "1")];
        let f = Fake::new(|c| match kind(c) {
            "props" => props("t2", "c2"),
            "cards" if asked(c).iter().any(|h| h.ends_with("/a.vcf")) => Ok((207, TOO_BIG.into())),
            "file" => Ok((404, String::new())),
            _ => multi(""),
        });
        let (g, end) = sync_groups(&f, &book("c1", "", &k), 999);
        let end = end.unwrap();
        assert_eq!((g.len(), g[0].index.len()), (1, 1));
        assert!(nothing(&end) && !end.complete && !f.kinds().contains(&"file"));
    }

    #[test]
    fn one_in_trouble_is_not_gone() {
        // the same for both kinds
        let both = |answer: &dyn Fn(&Call, &str) -> Answer, tok: &str| {
            let (kc, kb) = (["a", "b"].map(|n| known(&format!("{n}.ics"), "1", true)), ["a", "b"].map(|n| have(n, "1")));
            let fc = Fake::new(|c| answer(c, DIR));
            let fb = Fake::new(|c| answer(c, BDIR));
            [sync(&fc, &input("c1", tok, &kc)).unwrap(), sync_groups(&fb, &book("c1", tok, &kb), 999).1.unwrap()]
        };
        let half = |h: &str| format!("<d:response><d:href>{h}</d:href><d:propstat><d:prop><d:getetag>1</d:getetag></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat><d:propstat><d:prop><c:calendar-data/><b:address-data/></d:prop><d:status>HTTP/1.1 500 X</d:status></d:propstat></d:response>");
        // what the answer says of b; the last: the whole answer was cut short
        let troubles: [&dyn Fn(&str, &str) -> String; 5] = [&|h, _| bare(h, 503), &|h, _| bare(h, 403), &|h, _| half(h), &|h, _| tag(h, "1"), &|_, dir| bare(dir, 507)];
        for (i, trouble) in troubles.iter().enumerate() {
            let of_b = |c: &Call, dir: &str| multi(&asked(c).iter().filter(|h| h.contains("/b.")).map(|h| trouble(h, dir)).collect::<String>());
            // an empty list, and nothing of a, which is gone
            for o in both(
                &|c, dir| match kind(c) {
                    "props" => props("t2", "c2"),
                    "query" | "etags" => multi(""),
                    "file" => Ok((404, String::new())),
                    _ => of_b(c, dir),
                },
                "",
            ) {
                assert!(!o.removed.iter().any(|h| h.contains("/b.")) && !o.complete, "{i} {o:?}");
                assert_eq!((o.sync_token.as_str(), o.ctag.as_str()), ("", ""));
            }
            // "deleted" in the changes, looked at once more
            for o in both(
                &|c, dir| match kind(c) {
                    "delta" => {
                        let ext = if dir == DIR { "ics" } else { "vcf" };
                        multi(&(bare(&format!("{dir}b.{ext}"), 404) + &token("t2")))
                    }
                    _ => of_b(c, dir),
                },
                "t1",
            ) {
                assert!(o.removed.is_empty() && !o.complete, "{i} {o:?}");
                assert_eq!(o.sync_token, "t1");
            }
        }
    }

    #[test]
    fn trouble_is_kept_over_the_groups() {
        // 60 are deleted, says the report. Looked at once more: trouble
        // with one in the first group, and the second is refused whole
        let answer = |c: &Call, dir: &str, ext: &str| match kind(c) {
            "delta" => multi(&((0..60).map(|i| bare(&format!("{dir}{i:02}.{ext}"), 404)).collect::<String>() + &token("t2"))),
            _ if asked(c).len() == 50 => multi(&bare(&format!("{dir}00.{ext}"), 503)),
            _ => Ok((403, String::new())),
        };
        let kc: Vec<Known> = (0..60).map(|i| known(&format!("{i:02}.ics"), "1", true)).collect();
        let kb: Vec<Known> = (0..60).map(|i| have(&format!("{i:02}"), "1")).collect();
        let fc = Fake::new(|c| answer(c, DIR, "ics"));
        let fb = Fake::new(|c| answer(c, BDIR, "vcf"));
        for (o, there) in [(sync(&fc, &input("", "t1", &kc)).unwrap(), url("00.ics")), (sync_groups(&fb, &book("", "t1", &kb), 999).1.unwrap(), vcf("00"))] {
            assert!(!o.removed.contains(&there) && !o.complete, "{there}");
            assert_eq!((o.removed.len(), o.sync_token.as_str()), (59, "t1"));
        }
    }

    #[test]
    fn a_list_that_failed_in_the_middle() {
        let half = |dir: &str| format!("<d:response><d:href>{dir}</d:href><d:propstat><d:prop><d:getetag/></d:prop><d:status>HTTP/1.1 500 X</d:status></d:propstat></d:response>");
        let no_etag = |dir: &str| format!("<d:response><d:href>{dir}</d:href><d:propstat><d:prop><d:getetag/></d:prop><d:status>HTTP/1.1 404 Not Found</d:status></d:propstat></d:response>");
        let entries: [(&dyn Fn(&str) -> String, bool); 7] = [
            (&|d| bare(d, 500), false),
            (&|d| bare(d.trim_end_matches('/'), 503), false),
            (&|d| bare(d, 507), false),
            (&|d| bare(d, 429), false),
            (&|d| bare(d, 403), false),
            (&half, false),
            // it has no etag of its own: nothing wrong
            (&no_etag, true),
        ];
        let kc = ["a", "b"].map(|n| known(&format!("{n}.ics"), "1", true));
        let kb = ["a", "b"].map(|n| have(n, "1"));
        for (i, (own, whole)) in entries.iter().enumerate() {
            let answer = |c: &Call, dir: &str, ext: &str| if kind(c) == "props" { props("t2", "c2") } else { multi(&(own(dir) + &tag(&format!("{dir}a.{ext}"), "1"))) };
            let fc = Fake::new(|c| answer(c, DIR, "ics"));
            let fb = Fake::new(|c| answer(c, BDIR, "vcf"));
            for o in [sync(&fc, &input("c1", "", &kc)).unwrap(), sync_groups(&fb, &book("c1", "", &kb), 999).1.unwrap()] {
                assert_eq!((o.removed.len(), o.complete), (*whole as usize, *whole), "{i} {o:?}");
                assert_eq!(o.sync_token, if *whole { "t2" } else { "" });
            }
        }
    }

    /// One card on a server that may turn one version into the other
    struct OneCard {
        /// given without a version, and for 4.0
        plain: String,
        four: (u16, String),
        etag: String,
        length: String,
        /// the etag that the GETs say, in order: then `etag`
        got: RefCell<Vec<String>>,
        /// the status of the card, and of its address book
        status: (u16, u16),
        calls: RefCell<Vec<String>>,
    }

    impl OneCard {
        fn new(stored: &str, plain: &str, four: &str, etag: &str) -> Self {
            OneCard { plain: plain.into(), four: (200, four.into()), etag: etag.into(), length: stored.len().to_string(), got: RefCell::default(), status: (207, 207), calls: RefCell::default() }
        }
        fn read(&self) -> Result<Option<(String, String)>, DavError> {
            self.calls.borrow_mut().clear();
            read_card(self, BOOK, "x.vcf")
        }
    }

    impl Http for OneCard {
        fn send(&self, method: &str, url: &str, headers: &[(&str, &str)], _: &str) -> Result<Resp, String> {
            let accept = headers.iter().find(|(k, _)| *k == "Accept").map(|(_, v)| *v).unwrap_or("");
            self.calls.borrow_mut().push(format!("{method} {}{}", url.trim_start_matches(BOOK), accept.trim_start_matches("text/vcard; version=")).trim().to_string());
            if method == "PROPFIND" {
                let status = if url == BOOK { self.status.1 } else { self.status.0 };
                let body = multi(&format!("<d:response><d:href>/x.vcf</d:href><d:propstat><d:prop><d:getetag>{}</d:getetag><d:getcontentlength>{}</d:getcontentlength></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>", self.etag, self.length)).unwrap().1;
                return Ok(Resp { status, body, ..Default::default() });
            }
            let mut got = self.got.borrow_mut();
            let etag = if got.is_empty() { self.etag.clone() } else { got.remove(0) };
            let (status, body) = if accept.is_empty() { (200, self.plain.clone()) } else { self.four.clone() };
            Ok(Resp { status, body, etag, ..Default::default() })
        }
    }

    const ONE: [&str; 2] = ["PROPFIND x.vcf", "GET x.vcf"];
    const BOTH: [&str; 3] = ["PROPFIND x.vcf", "GET x.vcf", "GET x.vcf4.0"];

    #[test]
    fn reads_the_stored_version() {
        let (v3, v4) = (vcard("3.0", "x"), vcard("4.0", "x"));
        // what the server makes of it is longer
        let (as3, as4) = (v3.replace("FN", "PRODID:-//Sabre\r\nFN"), v4.replace("FN", "PRODID:-//Sabre\r\nFN"));
        let ok = |c: &OneCard, raw: &str| assert_eq!(c.read(), Ok(Some((c.etag.clone(), raw.to_string()))));

        // a 4.0 card, given as 3.0 when no version is asked for
        let c = OneCard::new(&v4, &as3, &v4, "\"e1\"");
        ok(&c, &v4);
        assert_eq!(*c.calls.borrow(), BOTH);
        // a 3.0 card, given as 4.0 when that is asked for
        let c = OneCard::new(&v3, &v3, &as4, "\"e1\"");
        ok(&c, &v3);
        assert_eq!(*c.calls.borrow(), ONE);
        // neither fits: the server's own 3.0
        let c = OneCard { length: "7".into(), ..OneCard::new(&v4, &as3, &as4, "\"e1\"") };
        ok(&c, &as3);
        // no such version there, or no length said
        let c = OneCard { four: (406, String::new()), length: "7".into(), ..OneCard::new(&v3, &v3, "", "\"e1\"") };
        ok(&c, &v3);
        let c = OneCard { length: String::new(), ..OneCard::new(&v3, &v3, &as4, "\"e1\"") };
        ok(&c, &v3);
        assert_eq!(*c.calls.borrow(), BOTH);
        // bytes, not letters
        let long = v4.replace("Ada", "Zoë");
        let c = OneCard::new(&long, &long, "", "\"e1\"");
        ok(&c, &long);
        assert_eq!(*c.calls.borrow(), ONE);
    }

    #[test]
    fn an_etag_that_is_the_md5_of_the_card() {
        // Nextcloud: the 3.0 it makes can be as long as the 4.0 it has
        let (v3, v4) = (vcard("3.0", "x"), vcard("4.0", "x"));
        let md5 = |s: &str| format!("\"{:x}\"", md5::compute(s));
        let c = OneCard::new(&v4, &v3, &v4, &md5(&v4));
        assert_eq!(c.read(), Ok(Some((md5(&v4), v4.clone()))));
        assert_eq!(*c.calls.borrow(), BOTH);
        let c = OneCard::new(&v3, &v3, &v4, &md5(&v3));
        assert_eq!(c.read(), Ok(Some((md5(&v3), v3.clone()))));
        assert_eq!(*c.calls.borrow(), ONE);
        // it only looks like one: then the length counts
        let c = OneCard::new(&v3, &v3, &v4.replace("FN", "X:y\r\nFN"), &md5("other"));
        assert_eq!(c.read(), Ok(Some((md5("other"), v3.clone()))));
    }

    #[test]
    fn a_card_that_changes_while_it_is_read() {
        let v3 = vcard("3.0", "x");
        let new = |got: &[&str]| OneCard { got: RefCell::new(got.iter().map(|s| s.to_string()).collect()), ..OneCard::new(&v3, &v3, "", "\"e2\"") };
        let good = Ok(Some(("\"e2\"".to_string(), v3.clone())));
        let c = new(&["\"e1\""]);
        assert_eq!(c.read(), good);
        assert_eq!(*c.calls.borrow(), [ONE, ONE].concat());
        let c = new(&["\"e3\"", "\"e4\""]);
        assert!(matches!(c.read(), Err(DavError::Net(_))));
        assert_eq!(c.calls.borrow().len(), 4);
        // the same one as written by a web server that packs, or left out
        for e in ["W/\"e2\"", "\"e2-gzip\"", ""] {
            let c = new(&[e]);
            assert_eq!(c.read(), good, "{e}");
            assert_eq!(*c.calls.borrow(), ONE);
        }
    }

    #[test]
    fn no_etag_in_the_props() {
        let (v3, v4) = (vcard("3.0", "x"), vcard("4.0", "x"));
        let new = |got: [&str; 2]| OneCard { got: RefCell::new(got.map(String::from).to_vec()), length: (v4.len() + 9).to_string(), ..OneCard::new(&v4, &v3, &v4, "") };
        // changed between the two forms: they are not of the same card
        let c = new(["\"e1\"", "\"e2\""]);
        assert!(!matches!(c.read(), Ok(Some((e, _))) if e == "\"e1\""));
        assert_eq!(c.calls.borrow()[..4], [&BOTH[..], &ONE[..1]].concat());
        assert_eq!(new(["\"e1\"", "\"e1\""]).read(), Ok(Some(("\"e1\"".into(), v3.clone()))));
    }

    #[test]
    fn letters_that_were_lost() {
        // the text was not UTF-8: written back, the lost letters would stay lost
        let lost = vcard("3.0", "x").replace("Ada", "Zo\u{fffd}");
        for length in ["7", ""] {
            let c = OneCard { length: length.into(), ..OneCard::new(&lost, &lost, &lost, "\"e\"") };
            assert!(matches!(c.read(), Err(DavError::Net(_))), "{length}");
            let c = OneCard { four: (406, String::new()), ..c };
            assert!(matches!(c.read(), Err(DavError::Net(_))), "{length}");
        }
        // stored just so by someone else: that is the card
        assert_eq!(OneCard::new(&lost, &lost, "", "\"e\"").read(), Ok(Some(("\"e\"".into(), lost.clone()))));
    }

    #[test]
    fn a_card_that_is_not_there() {
        let v3 = vcard("3.0", "x");
        let with = |card, book| OneCard { status: (card, book), ..OneCard::new(&v3, &v3, "", "\"e\"") };
        let c = with(404, 207);
        assert_eq!(c.read(), Ok(None));
        assert_eq!(*c.calls.borrow(), ["PROPFIND x.vcf", "PROPFIND"]);
        assert_eq!(with(410, 207).read(), Ok(None));
        // the whole address book is gone: that says nothing of the card
        assert_eq!(with(404, 404).read(), Err(DavError::NotFound));
        assert_eq!(with(503, 207).read(), Err(DavError::Status(503)));
        assert_eq!(with(401, 207).read(), Err(DavError::Auth));
        // a sign-in page is no card
        let page = OneCard::new("<html>", "<html>", "<html>", "\"e\"");
        assert!(matches!(page.read(), Err(DavError::Net(_))));
    }
}
