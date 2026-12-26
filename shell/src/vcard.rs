//! vCard (.vcf) files: the way contacts move between phones. Reads 2.1,
//! 3.0 and 4.0 (the name and every phone number with its kind), writes 3.0,
//! the version every Android and iPhone imports. For CardDAV it also changes
//! one card of another app (`patch`) and leaves the rest of it as it is.
//! Plain text work, no interface: the callers run it off the interface
//! thread.

use crate::store::{number_key, Contact, PhoneNumber};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

/// What the phone shows of a card
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Shown {
    pub name: String,
    pub numbers: Vec<PhoneNumber>,
}

/// A number the person wants. `from`: its place in the numbers before;
/// None: new
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Wanted {
    pub number: String,
    pub label: String,
    pub from: Option<usize>,
}

/// A contact as the person wants it
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Edit {
    pub name: String,
    pub numbers: Vec<Wanted>,
}

impl Edit {
    pub fn shown(&self) -> Shown {
        Shown { name: self.name.clone(), numbers: self.numbers.iter().map(|n| PhoneNumber::new(&n.number, &n.label)).collect() }
    }
}

/// The contacts in a .vcf file. A card with no phone number is left out
/// (a contact here is reached by its number); a card with no name is named
/// by its first number
pub fn parse(text: &str) -> Vec<Contact> {
    let mut out = Vec::new();
    let mut card: Option<Card> = None;
    for line in lines(text) {
        let Some(p) = prop(&line.text) else { continue };
        if p.is("BEGIN", "VCARD") {
            card = Some(Card::default());
        } else if p.is("END", "VCARD") {
            out.extend(card.take().and_then(Card::finish));
        } else if let Some(c) = card.as_mut() {
            c.add(&p);
        }
    }
    out
}

/// The first card in `raw`: its UID ("" with none) and what the phone shows.
/// No number is fine. None: not a card
pub fn read(raw: &str) -> Option<(String, Shown)> {
    let mut card: Option<Card> = None;
    for line in lines(raw) {
        let Some(p) = prop(&line.text) else { continue };
        if p.is("BEGIN", "VCARD") {
            card = Some(Card::default());
        } else if let Some(mut c) = card.take() {
            if p.is("END", "VCARD") {
                return Some((std::mem::take(&mut c.uid), c.shown()));
            }
            c.add(&p);
            card = Some(c);
        }
    }
    None
}

#[derive(Default)]
struct Card {
    full: String,
    /// N: family;given;middle;prefix;suffix (still escaped)
    n: String,
    org: String,
    uid: String,
    numbers: Vec<PhoneNumber>,
}

impl Card {
    fn add(&mut self, p: &Prop) {
        match p.name.as_str() {
            "FN" => self.full = p.text(),
            "N" => self.n = p.text(),
            "ORG" => self.org = p.text(),
            "UID" => self.uid = p.value.trim().to_string(),
            "TEL" => {
                let num = p.number();
                if !num.is_empty() {
                    self.numbers.push(PhoneNumber::new(&num, label(&p.params)));
                }
            }
            _ => {}
        }
    }

    fn finish(self) -> Option<Contact> {
        let s = self.shown();
        (!s.numbers.is_empty()).then(|| Contact::new(&s.name, s.numbers))
    }

    fn shown(self) -> Shown {
        let mut seen = HashSet::new();
        let mut numbers = self.numbers;
        numbers.retain(|n| seen.insert(number_key(&n.number)));
        let name = [unescape(&self.full), name_from_n(&self.n), unescape(&self.org).replace(';', " ").trim().to_string()]
            .into_iter()
            .find(|s| !s.trim().is_empty())
            .or_else(|| numbers.first().map(|n| n.number.clone()))
            .unwrap_or_default();
        Shown { name: name.trim().to_string(), numbers }
    }
}

/// "Rossi;Mario;;Dott.;" → "Dott. Mario Rossi"
fn name_from_n(n: &str) -> String {
    let f: Vec<String> = split_unescaped(n, ';').iter().map(|s| unescape(s).trim().to_string()).collect();
    let get = |i: usize| f.get(i).cloned().unwrap_or_default();
    [get(3), get(1), get(2), get(0), get(4)].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
}

const MOBILE: &[&str] = &["cell", "mobile", "iphone"];
const OTHER: &[&str] = &["fax", "pager", "car", "isdn", "modem", "bbs", "video", "textphone", "main"];

/// The kind of a number from its TYPE parameters: "TEL;TYPE=CELL",
/// "TEL;CELL;VOICE" (2.1), "TEL;TYPE=\"work,voice\"" (4.0)
fn label(params: &[&str]) -> &'static str {
    let words: Vec<String> = params.iter().filter_map(|p| type_param(p)).flat_map(|(_, v)| v.split(',')).map(word).collect();
    kind(&words)
}

/// A TYPE parameter, cut where its words start: "TYPE=" and "a,b". A 2.1
/// one is only a word
fn type_param(p: &str) -> Option<(&str, &str)> {
    match p.split_once('=') {
        Some((k, _)) => k.trim().eq_ignore_ascii_case("TYPE").then(|| p.split_at(k.len() + 1)),
        None => Some(("", p)),
    }
}

/// A word of a TYPE, to compare
fn word(w: &str) -> String {
    bare(w).to_ascii_lowercase()
}

fn bare(w: &str) -> &str {
    w.trim().trim_matches('"').trim()
}

/// A word that says a kind. VOICE, PREF, TEXT and what we do not know do not
fn is_kind(w: &str) -> bool {
    MOBILE.contains(&w) || OTHER.contains(&w) || matches!(w, "home" | "work")
}

/// The kind that the words of a TYPE stand for
fn kind(words: &[String]) -> &'static str {
    let has = |w: &[&str]| words.iter().any(|t| w.contains(&t.as_str()));
    if has(MOBILE) {
        "mobile"
    } else if has(OTHER) {
        "other"
    } else if has(&["home"]) {
        "home"
    } else if has(&["work"]) {
        "work"
    } else if words.iter().all(|t| matches!(t.as_str(), "pref" | "text" | "msg" | "")) {
        // no kind at all: a mobile, as most numbers are today
        "mobile"
    } else {
        // "voice" alone (how Android writes "other"), or a word we do not know
        "other"
    }
}

/// The word this phone writes for a kind
fn type_word(label: &str) -> &'static str {
    match label {
        "home" => "HOME",
        "work" => "WORK",
        "other" => "VOICE",
        _ => "CELL",
    }
}

/// A line of the file with the lines that continue it: as it is written,
/// line end included, and as it reads
struct Line<'a> {
    raw: &'a str,
    text: String,
}

/// The file as whole lines: folded lines joined (3.0/4.0: a line that
/// starts with a space or a tab goes on the one before), and
/// quoted-printable soft breaks (a line ending in "=") joined too
fn lines(text: &str) -> Vec<Line<'_>> {
    let mut out: Vec<Line> = Vec::new();
    let mut soft = false;
    let mut head = Head::default();
    // where the line being read starts, and where the next one does
    let (mut start, mut next) = (0, 0);
    for seg in text.split('\n') {
        let from = next;
        next = (from + seg.len() + 1).min(text.len());
        let mut line = seg.strip_suffix('\r').unwrap_or(seg);
        if from == 0 {
            line = line.trim_start_matches('\u{feff}');
        }
        match out.last_mut() {
            Some(last) if soft => {
                last.text.pop(); // the "=" of the soft break
                last.text.push_str(line.trim_start());
                last.raw = &text[start..next];
            }
            Some(last) if line.starts_with([' ', '\t']) => {
                last.text.push_str(&line[1..]);
                last.raw = &text[start..next];
            }
            _ => {
                start = from;
                head = Head::default();
                out.push(Line { raw: &text[start..next], text: line.to_string() });
            }
        }
        soft = out.last().is_some_and(|l| head.says_qp(&l.text) && l.text.ends_with('='));
    }
    out
}

/// A line cut in its pieces
struct Prop<'a> {
    /// The name as written, with the group: "item1.TEL" (Apple)
    full: &'a str,
    group: &'a str,
    /// In capitals, without the group
    name: String,
    params: Vec<&'a str>,
    value: &'a str,
}

fn prop(line: &str) -> Option<Prop<'_>> {
    let (head, value) = split_value(line)?;
    let mut quoted = false;
    let mut parts = head.split(|c| {
        quoted ^= c == '"';
        c == ';' && !quoted
    });
    let full = parts.next().unwrap_or("");
    let (group, name) = full.rsplit_once('.').unwrap_or(("", full));
    Some(Prop { full, group, name: name.to_ascii_uppercase(), params: parts.collect(), value })
}

impl Prop<'_> {
    fn is(&self, name: &str, value: &str) -> bool {
        self.name == name && self.value.trim().eq_ignore_ascii_case(value)
    }

    fn text(&self) -> String {
        text_value(&self.params, self.value)
    }

    /// The number of a TEL. 4.0 may write it as a link: tel:+39...
    fn number(&self) -> String {
        let text = self.text();
        unescape(link(&text).unwrap_or(&text)).trim().to_string()
    }

    /// The line with another value, given escaped. It is plain text now, so
    /// the parameters of quoted-printable go
    fn with(&self, value: &str) -> String {
        let mut params: Vec<String> = self.params.iter().map(|p| p.to_string()).collect();
        self.plain(&mut params);
        self.line(&params, value)
    }

    fn plain(&self, params: &mut Vec<String>) {
        if says_qp(&self.params) {
            params.retain(|p| {
                let p = p.to_ascii_uppercase();
                p != "QUOTED-PRINTABLE" && !p.starts_with("ENCODING=") && !p.starts_with("CHARSET=")
            });
        }
    }

    fn line(&self, params: &[String], value: &str) -> String {
        let mut out = self.full.to_string();
        for p in params {
            out.push(';');
            out.push_str(p);
        }
        out.push(':');
        out.push_str(value);
        out
    }
}

/// The part of a line before its value, looked for while the line grows:
/// each byte is read once, however many lines it goes on for
#[derive(Default)]
struct Head {
    read: usize,
    quoted: bool,
    qp: Option<bool>,
}

impl Head {
    fn says_qp(&mut self, line: &str) -> bool {
        if self.qp.is_none() {
            let colon = value_at(&line[self.read..], &mut self.quoted);
            self.qp = colon.map(|i| line[..self.read + i].to_ascii_uppercase().contains("QUOTED-PRINTABLE"));
            self.read = line.len();
        }
        self.qp == Some(true)
    }
}

/// The first colon outside quotes
fn value_at(text: &str, quoted: &mut bool) -> Option<usize> {
    text.find(|c| {
        *quoted ^= c == '"';
        c == ':' && !*quoted
    })
}

/// "TEL;TYPE=\"a:b\":value" → ("TEL;TYPE=\"a:b\"", "value"): the first
/// colon outside quotes
fn split_value(line: &str) -> Option<(&str, &str)> {
    value_at(line, &mut false).map(|i| (&line[..i], &line[i + 1..]))
}

/// A text value, decoded: quoted-printable and the charset of old phones
/// (2.1); the escapes are kept, for N and ORG to split on
fn text_value(params: &[&str], value: &str) -> String {
    if !says_qp(params) {
        return value.to_string();
    }
    let upper: Vec<String> = params.iter().map(|p| p.to_ascii_uppercase()).collect();
    let bytes = qp_decode(value);
    let latin = upper.iter().any(|p| p.starts_with("CHARSET=") && !p.contains("UTF-8") && !p.contains("UTF8"));
    match String::from_utf8(bytes) {
        Ok(s) if !latin => s,
        // ISO-8859-1 and Windows-1252: each byte is its own character
        Ok(s) => s.bytes().map(|b| b as char).collect(),
        Err(e) => e.into_bytes().into_iter().map(|b| b as char).collect(),
    }
}

fn says_qp(params: &[&str]) -> bool {
    params.iter().any(|p| p.eq_ignore_ascii_case("QUOTED-PRINTABLE") || p.eq_ignore_ascii_case("ENCODING=QUOTED-PRINTABLE"))
}

fn qp_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'=' {
            if let (Some(h), Some(l)) = (hex(b.get(i + 1)), hex(b.get(i + 2))) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

fn hex(c: Option<&u8>) -> Option<u8> {
    (*c? as char).to_digit(16).map(|d| d as u8)
}

/// Splits on `sep` where it is not escaped with a backslash
fn split_unescaped(s: &str, sep: char) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut esc = false;
    for ch in s.chars() {
        if esc {
            out.last_mut().unwrap().push('\\');
            out.last_mut().unwrap().push(ch);
            esc = false;
        } else if ch == '\\' {
            esc = true;
        } else if ch == sep {
            out.push(String::new());
        } else {
            out.last_mut().unwrap().push(ch);
        }
    }
    if esc {
        out.last_mut().unwrap().push('\\');
    }
    out
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(ch) = it.next() {
        if ch == '\\' {
            match it.next() {
                Some('n') | Some('N') => out.push(' '),
                Some(c) => out.push(c),
                None => {}
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}

/// Lines longer than 75 bytes are folded (a break, then a space), never in
/// the middle of a character
fn fold(line: &str, out: &mut String) {
    let mut n = 0;
    for ch in line.chars() {
        if n + ch.len_utf8() > 75 {
            out.push_str("\r\n ");
            n = 1;
        }
        out.push(ch);
        n += ch.len_utf8();
    }
    out.push_str("\r\n");
}

/// The contacts as one vCard 3.0 file
pub fn write(contacts: &[Contact]) -> String {
    let mut out = String::new();
    for c in contacts {
        out.push_str("BEGIN:VCARD\r\nVERSION:3.0\r\n");
        fold(&format!("FN:{}", escape(&c.name)), &mut out);
        fold(&format!("N:;{};;;", escape(&c.name)), &mut out);
        for n in &c.numbers {
            fold(&tel_line(n), &mut out);
        }
        out.push_str("END:VCARD\r\n");
    }
    out
}

fn tel_line(n: &PhoneNumber) -> String {
    format!("TEL;TYPE={}:{}", type_word(&n.label), escape(&n.number))
}

/// A new card for the server, 3.0
pub fn write_card(uid: &str, want: &Shown) -> String {
    // a line break in a value would start a line of its own
    let clean = |s: &str| s.chars().filter(|c| !c.is_control()).collect::<String>();
    let mut out = String::from("BEGIN:VCARD\r\nVERSION:3.0\r\n");
    fold(&format!("FN:{}", escape(&want.name)), &mut out);
    fold(&format!("N:{}", new_n(&want.name)), &mut out);
    fold(&format!("UID:{}", clean(uid)), &mut out);
    for n in &want.numbers {
        fold(&tel_line(&PhoneNumber::new(&clean(&n.number), &n.label)), &mut out);
    }
    out.push_str("END:VCARD\r\n");
    out
}

/// `raw` (a card as a server keeps it) changed from `before`, what `read`
/// gives for it, to `want`. Only the lines that must change do, the others
/// stay byte for byte. None when the result does not read as `want`, when
/// `before` is not this card (the places in `want` count on it), for
/// version 2.1, and for a text that is not one card
pub fn patch(raw: &str, before: &Shown, want: &Edit) -> Option<String> {
    let lines = lines(raw);
    let props: Vec<Option<Prop>> = lines.iter().map(|l| prop(&l.text)).collect();
    let all = |name: &str| -> Vec<usize> { (0..props.len()).filter(|&i| props[i].as_ref().is_some_and(|p| p.is(name, "VCARD"))).collect() };
    let (&[begin], &[end]) = (&all("BEGIN")[..], &all("END")[..]) else { return None };
    let old = props.iter().flatten().any(|p| p.name == "VERSION" && p.value.trim().starts_with('2'));
    if old || begin > end || read(raw)?.1 != *before {
        return None;
    }
    // where each number of the card goes
    let mut to: Vec<Option<&Wanted>> = vec![None; before.numbers.len()];
    for w in &want.numbers {
        if let Some(i) = w.from {
            if to.get_mut(i)?.replace(w).is_some() {
                return None;
            }
        }
    }
    let card = Patch { lines: &lines, props: &props, begin, end };
    let shown = want.shown();
    let good = |rename| Some(card.write(before, want, &to, rename)).filter(|out| read(out).is_some_and(|(_, s)| s == shown));
    // a card with no name shows its first number: when that one changes, the
    // name shown must be written to stay
    good(before.name != want.name).or_else(|| good(true))
}

/// The new text of a line, by its place; None: the line goes
type Changes = BTreeMap<usize, Option<String>>;

struct Patch<'a> {
    lines: &'a [Line<'a>],
    props: &'a [Option<Prop<'a>>],
    /// The BEGIN and the END of the card
    begin: usize,
    end: usize,
}

impl Patch<'_> {
    fn write(&self, before: &Shown, want: &Edit, to: &[Option<&Wanted>], rename: bool) -> String {
        let mut new = Changes::new();
        let mut added = Vec::new();
        if rename {
            self.rename(&before.name, &want.name, &mut new, &mut added);
        }
        self.renumber(before, to, &mut new);
        added.extend(want.numbers.iter().filter(|w| w.from.is_none()).map(|w| tel_line(&PhoneNumber::new(&w.number, &w.label))));

        let mut out = String::new();
        for (i, l) in self.lines.iter().enumerate() {
            if i == self.end {
                for a in &added {
                    push_line(a, self.lines[self.begin].raw, &mut out);
                }
            }
            match new.get(&i) {
                Some(Some(text)) => push_line(text, l.raw, &mut out),
                Some(None) => {}
                None => out.push_str(l.raw),
            }
        }
        out
    }

    /// The lines of the card with this name
    fn named(&self, name: &str) -> Vec<(usize, &Prop<'_>)> {
        (self.begin..self.end).filter_map(|i| self.props[i].as_ref().filter(|p| p.name == name).map(|p| (i, p))).collect()
    }

    /// The line `read` takes, the last one, and its copies
    fn read_ones(&self, name: &str) -> Vec<(usize, &Prop<'_>)> {
        let mut all = self.named(name);
        if let Some(text) = all.last().map(|(_, p)| p.text()) {
            all.retain(|(_, p)| p.text() == text);
        }
        all
    }

    fn renumber(&self, before: &Shown, to: &[Option<&Wanted>], new: &mut Changes) {
        let places: HashMap<_, usize> = before.numbers.iter().enumerate().map(|(i, n)| (number_key(&n.number), i)).collect();
        let mut groups = HashSet::new();
        for (i, p) in self.named("TEL") {
            let number = p.number();
            let Some(&at) = places.get(&number_key(&number)).filter(|_| !number.is_empty()) else { continue };
            let Some(w) = to[at] else {
                new.insert(i, None);
                groups.insert(p.group.to_ascii_lowercase());
                continue;
            };
            let (old, want) = (&before.numbers[at], PhoneNumber::new(&w.number, &w.label));
            let mut params: Vec<String> = p.params.iter().map(|x| x.to_string()).collect();
            let mut value = p.value.to_string();
            // a line that has the number a second time can have a kind that
            // was never shown: that one stays
            let kind = want.label != old.label && label(&p.params) == old.label;
            if kind {
                retype(&mut params, &want.label);
            }
            let digits = want.number != old.number && want.number != number;
            if digits {
                p.plain(&mut params);
                value = tel_value(p, &mut params, &want.number);
            }
            if kind || digits {
                new.insert(i, Some(p.line(&params, &value)));
            }
        }
        // the Apple label of a number that went, unless its group has more
        groups.remove("");
        let mut labels = Vec::new();
        for i in self.begin..self.end {
            let Some(p) = self.props[i].as_ref().filter(|p| !p.group.is_empty() && new.get(&i) != Some(&None)) else { continue };
            let group = p.group.to_ascii_lowercase();
            if p.name == "X-ABLABEL" {
                labels.push((i, group));
            } else {
                groups.remove(&group);
            }
        }
        new.extend(labels.into_iter().filter(|(_, g)| groups.contains(g)).map(|(i, _)| (i, None)));
    }

    fn rename(&self, old: &str, name: &str, new: &mut Changes, added: &mut Vec<String>) {
        let full = self.read_ones("FN");
        if full.is_empty() {
            added.push(format!("FN:{}", escape(name)));
        }
        new.extend(full.iter().map(|(i, p)| (*i, Some(p.with(&escape(name))))));

        let orgs = self.named("ORG");
        if !orgs.is_empty() && self.named("X-ABSHOWAS").iter().any(|(_, p)| p.value.trim().eq_ignore_ascii_case("COMPANY")) {
            let first = |p: &Prop| split_unescaped(&p.text(), ';').first().map(|s| unescape(s).trim().to_string());
            let mut mine: Vec<_> = orgs.iter().filter(|(_, p)| first(p).as_deref() == Some(old)).collect();
            if mine.is_empty() {
                mine.extend(orgs.last());
            }
            for (i, p) in mine {
                let mut parts = split_unescaped(&p.text(), ';');
                parts[0] = escape(name);
                new.insert(*i, Some(p.with(&parts.join(";"))));
            }
            return;
        }
        for (i, p) in self.read_ones("N") {
            let text = p.text();
            let changed = change_n(&text, old, name);
            if changed != text {
                new.insert(i, Some(p.with(&changed)));
            }
        }
    }
}

/// `text` folded, with the line end that `like` has
fn push_line(text: &str, like: &str, out: &mut String) {
    let mut line = String::new();
    fold(text, &mut line);
    out.push_str(line.trim_end_matches("\r\n"));
    out.push_str(if like.ends_with("\r\n") { "\r\n" } else { "\n" });
}

/// What a tel: link has after the "tel:"
fn link(value: &str) -> Option<&str> {
    let value = value.trim();
    value.get(..4).filter(|s| s.eq_ignore_ascii_case("tel:")).map(|_| &value[4..])
}

/// The value of a TEL with another number: a link stays a link. One with a
/// space or the like in it is no link, so it is written as text
fn tel_value(p: &Prop, params: &mut Vec<String>, number: &str) -> String {
    let uri = |x: &str| x.split_once('=').is_some_and(|(k, v)| k.trim().eq_ignore_ascii_case("VALUE") && bare(v).eq_ignore_ascii_case("uri"));
    let is_link = link(&p.text()).is_some() || p.params.iter().any(|x| uri(x));
    if is_link && number.chars().all(|c| c.is_ascii_alphanumeric() || "+-.()*;=".contains(c)) {
        return format!("tel:{number}");
    }
    params.retain(|x| !uri(x));
    escape(number)
}

/// Makes the TYPE parameters say `want`: the words that say a kind go, and
/// its word is in the place of the first one
fn retype(params: &mut Vec<String>, want: &str) {
    let new = type_word(want);
    let left: Vec<String> = params.iter().filter_map(|p| type_param(p)).flat_map(|(_, v)| v.split(',')).map(word).filter(|w| !is_kind(w)).collect();
    // VOICE, or a word we do not know, is enough for "other"
    let mut put = want != "other" || kind(&left) != "other";
    params.retain_mut(|p| {
        let Some((start, v)) = type_param(p) else { return true };
        // one pair of quotes around all the words, or none that we touch
        let inner = v.strip_prefix('"').and_then(|v| v.strip_suffix('"')).filter(|v| !v.contains('"'));
        let mut words: Vec<String> = Vec::new();
        let mut same = true;
        for w in inner.unwrap_or(v).split(',') {
            if !is_kind(&word(w)) {
                words.push(w.to_string());
                continue;
            }
            same = false;
            if std::mem::take(&mut put) {
                // quotes and small letters as they were there
                let small = !w.chars().any(|c| c.is_ascii_uppercase());
                words.push(w.replacen(bare(w), &if small { new.to_ascii_lowercase() } else { new.to_string() }, 1));
            }
        }
        if !same {
            let q = if inner.is_some() { "\"" } else { "" };
            *p = format!("{start}{q}{}{q}", words.join(","));
        }
        !words.is_empty()
    });
    if put {
        params.push(format!("TYPE={new}"));
    }
}

/// A name split by its words when nothing else says how
#[derive(Default)]
struct Split<'a> {
    prefix: Vec<&'a str>,
    given: Vec<&'a str>,
    family: Vec<&'a str>,
    suffix: Vec<&'a str>,
}

/// The last word is the family name, but not a "Jr". One word is the given
/// name, after a title the family name
fn split_name<'a>(words: &[&'a str]) -> Split<'a> {
    let (words, suffix) = words.split_at(words.len() - end_suffixes(words));
    let (prefix, words) = words.split_at(start_titles(words));
    let given = if prefix.is_empty() && words.len() == 1 { 1 } else { words.len().saturating_sub(1) };
    let (given, family) = words.split_at(given);
    Split { prefix: prefix.to_vec(), given: given.to_vec(), family: family.to_vec(), suffix: suffix.to_vec() }
}

/// How many words at the end are suffixes; a name is more than those
fn end_suffixes(words: &[&str]) -> usize {
    words.iter().skip(1).rev().take_while(|w| is_suffix(w)).count()
}

/// How many words at the start are titles; a name is more than those
fn start_titles(words: &[&str]) -> usize {
    words.iter().take(words.len().saturating_sub(1)).take_while(|w| is_prefix(w)).count()
}

/// Which words are in brackets, all of "(from work)"
fn in_brackets(words: &[&str]) -> Vec<bool> {
    let mut out = vec![false; words.len()];
    let mut start = None;
    for (i, w) in words.iter().enumerate() {
        if w.starts_with(['(', '[', '（']) {
            start = start.or(Some(i));
        }
        if w.trim_end_matches([',', '.']).ends_with([')', ']', '）']) {
            if let Some(s) = start.take() {
                out[s..=i].fill(true);
            }
        }
    }
    out
}

/// A word that can be a given name: not "Dr.", "R." or "Mr"
fn is_name(w: &str) -> bool {
    w.starts_with(char::is_alphanumeric) && !w.ends_with('.') && !is_prefix(w) && !is_suffix(w)
}

fn is_prefix(w: &str) -> bool {
    matches!(key(w).as_str(), "mr" | "mrs" | "ms" | "dr" | "prof" | "sig" | "dott")
}

fn is_suffix(w: &str) -> bool {
    matches!(key(w).as_str(), "jr" | "sr" | "ii" | "iii" | "iv" | "phd" | "ph.d" | "md" | "m.d")
}

/// N for a new name. What is in brackets is no part of it
fn new_n(name: &str) -> String {
    let all: Vec<&str> = name.split_whitespace().collect();
    let words: Vec<&str> = all.iter().zip(in_brackets(&all)).filter(|(_, b)| !b).map(|(w, _)| *w).collect();
    let s = if words.is_empty() { Split { given: all, ..Default::default() } } else { split_name(&words) };
    let text = |words: Vec<&str>| words.iter().map(|w| clean(w)).collect::<Vec<_>>().join(" ");
    format!("{};{};;{};{}", text(s.family), text(s.given), text(s.prefix), text(s.suffix))
}

/// A word to compare: "Rossi," is "rossi", "Jr." is "jr"
fn key(w: &str) -> String {
    let short = w.trim_matches([',', '.']);
    if short.is_empty() { w } else { short }.to_lowercase()
}

/// A word to write in N, where a comma would make a list
fn clean(w: &str) -> String {
    let short = w.trim_matches(',');
    escape(if short.is_empty() { w } else { short })
}

const FAMILY: usize = 0;
const GIVEN: usize = 1;
const MIDDLE: usize = 2;
const PREFIX: usize = 3;
const SUFFIX: usize = 4;

fn is_title(part: usize) -> bool {
    part == PREFIX || part == SUFFIX
}

/// A word of N as it is written
struct Slot {
    /// What is before it: a space, or the comma of a list
    sep: String,
    raw: String,
    key: String,
    /// The name before had it. The others the person never saw
    shown: bool,
    /// The new name has it, the name before did not
    claimed: bool,
    /// What is there now, escaped; None: the same
    now: Option<Vec<String>>,
    before: Vec<String>,
    after: Vec<String>,
}

#[derive(Default)]
struct Part {
    slots: Vec<Slot>,
    /// What is after the last word
    tail: String,
    /// New words at the end
    more: Vec<String>,
}

impl Part {
    fn new(raw: &str) -> Part {
        let mut part = Part::default();
        let (mut sep, mut cur) = (String::new(), String::new());
        let mut it = raw.chars();
        loop {
            let c = it.next();
            let mut piece = String::from_iter(c);
            let mut between = c.is_none_or(|c| c == ',' || c.is_whitespace());
            if c == Some('\\') {
                let next = it.next();
                piece.extend(next);
                between = matches!(next, Some('n' | 'N'));
            }
            if !between {
                cur.push_str(&piece);
                continue;
            }
            if !cur.is_empty() {
                let raw = std::mem::take(&mut cur);
                part.slots.push(Slot { sep: std::mem::take(&mut sep), key: key(&unescape(&raw)), raw, shown: false, claimed: false, now: None, before: vec![], after: vec![] });
            }
            sep.push_str(&piece);
            if c.is_none() {
                part.tail = sep;
                return part;
            }
        }
    }

    /// It has words, and the names before and after have none of them
    fn hidden(&self) -> bool {
        !self.slots.is_empty() && self.slots.iter().all(|s| !s.shown && !s.claimed)
    }

    /// Puts words where a word went, else before the ones that were never
    /// shown
    fn put(&mut self, words: &[&str]) {
        let words: Vec<String> = words.iter().map(|w| clean(w)).collect();
        let claimed = self.slots.iter().any(|s| s.claimed);
        if let Some(s) = self.slots.iter_mut().find(|s| s.now.as_ref().is_some_and(|n| n.is_empty())) {
            s.now = Some(words);
        } else if let Some(s) = self.slots.first_mut().filter(|_| !claimed) {
            s.before.extend(words);
        } else {
            self.more.extend(words);
        }
    }

    fn text(&self) -> String {
        let mut out = String::new();
        let mut put = |sep: &str, w: &str| {
            let first = out.is_empty();
            let start = self.slots.first().map_or("", |s| s.sep.as_str());
            out.push_str(match (first, sep) {
                (true, _) => start,
                (false, "") => " ",
                (false, s) => s,
            });
            out.push_str(w);
        };
        for s in &self.slots {
            s.before.iter().for_each(|w| put("", w));
            match &s.now {
                None => put(&s.sep, &s.raw),
                Some(words) => words.iter().enumerate().for_each(|(i, w)| put(if i == 0 { &s.sep } else { "" }, w)),
            }
            s.after.iter().for_each(|w| put("", w));
        }
        self.more.iter().for_each(|w| put("", w));
        if !out.is_empty() || self.slots.is_empty() {
            out.push_str(&self.tail);
        }
        out
    }
}

/// Where a word of the name before is in N
#[derive(Clone, Copy, PartialEq)]
enum At {
    Nowhere,
    /// Part and place there
    Word(usize, usize),
    /// It stands for the given name N has: Bob for Robert
    Nick,
}

/// A word of the name before
struct Old<'a> {
    text: &'a str,
    key: String,
    bracket: bool,
    at: At,
    /// What it becomes; None: it goes
    to: Option<&'a str>,
    /// New words next to it
    before: Vec<&'a str>,
    after: Vec<&'a str>,
}

impl Old<'_> {
    /// Not a title and not in brackets: those say nothing about whose name
    /// it is
    fn names(&self) -> bool {
        !self.bracket && !is_prefix(self.text) && !is_suffix(self.text) && !matches!(self.at, At::Word(p, _) if is_title(p))
    }
}

/// A word of the new name
struct New<'a> {
    text: &'a str,
    key: String,
    bracket: bool,
    /// The old word it is, or stands for
    from: Option<usize>,
    /// It has its place in N already
    done: bool,
}

/// The value `n` of an N when the name changes from `old` to `new`. A new
/// name is written new. When some of the old one is left, only the parts
/// whose words changed do, and what `old` did not show stays. In doubt `n`
/// stays: FN has the name anyway
fn change_n(n: &str, old: &str, new: &str) -> String {
    let raw = split_unescaped(n, ';');
    let mut parts: Vec<Part> = raw.iter().take(5).map(|r| Part::new(r)).collect();
    parts.resize_with(5, Part::default);
    let words: Vec<&str> = old.split_whitespace().collect();
    let mut was: Vec<Old> = words.iter().zip(in_brackets(&words)).map(|(&text, bracket)| Old { text, key: key(text), bracket, at: At::Nowhere, to: None, before: vec![], after: vec![] }).collect();
    let words: Vec<&str> = new.split_whitespace().collect();
    let mut now: Vec<New> = words.iter().zip(in_brackets(&words)).map(|(&text, bracket)| New { text, key: key(text), bracket, from: None, done: false }).collect();
    // no name of a person is this long, and comparing takes its square
    if was.len() > 100 || now.len() > 100 {
        return n.to_string();
    }
    find_old(&mut parts, &mut was);
    if !was.iter().any(|o| o.names() && o.at != At::Nowhere) {
        // N is about another name, or its parts are not words of the old one
        return match change_joined(&mut parts, old, new) {
            Some(true) => join_n(&parts, raw),
            Some(false) => new_n(new),
            None => n.to_string(),
        };
    }

    // only capitals or spaces are others
    let tight = |s: &str| s.split_whitespace().collect::<String>().to_lowercase();
    if tight(old) == tight(new) {
        if was.len() == now.len() {
            was.iter_mut().zip(&now).for_each(|(o, w)| o.to = Some(w.text));
            apply(&mut parts, &was);
        }
        return join_n(&parts, raw);
    }

    let gaps = match_words(&was, &mut now);
    if !now.iter().any(|w| !w.bracket && w.from.is_some_and(|i| was[i].names())) {
        return new_n(new);
    }
    claim_hidden(&mut parts, &mut now);
    now.iter_mut().filter(|w| w.bracket && w.from.is_none()).for_each(|w| w.done = true);
    let suffix = take_suffixes(&parts, &was, &mut now);
    if let Some(split) = split_single(&parts, &was, &now) {
        for w in &now {
            if let Some(i) = w.from.filter(|&i| matches!(was[i].at, At::Word(p, _) if is_title(p))) {
                was[i].to = Some(w.text);
            }
        }
        apply(&mut parts, &was);
        for (p, words) in [(FAMILY, split.family), (GIVEN, split.given), (PREFIX, split.prefix), (SUFFIX, split.suffix)] {
            if !words.is_empty() {
                parts[p].put(&words);
            }
        }
    } else {
        find_nickname(&parts, &mut was);
        let titles = start_titles(&words);
        take_place(&was, &mut now, 0..titles, PREFIX);
        // "John Smith III (work)": not at the end, and still no family name
        now.iter_mut().skip(1).filter(|w| w.from.is_none() && is_suffix(w.text)).for_each(|w| w.done = true);
        pair_changed(&was, &mut now, gaps);
        for w in &now {
            if let Some(i) = w.from {
                was[i].to = Some(w.text);
            }
        }
        add_words(&mut was, &now);
        apply(&mut parts, &was);
    }
    if !suffix.is_empty() {
        parts[SUFFIX].put(&suffix);
    }
    join_n(&parts, raw)
}

/// When one part has all of the old name, it does not say which word is the
/// family name: the new name, split, if it has more than one word
fn split_single<'a>(parts: &[Part], was: &[Old], now: &[New<'a>]) -> Option<Split<'a>> {
    let filled = parts[..PREFIX].iter().filter(|p| !p.slots.is_empty()).count();
    if filled != 1 || was.iter().any(|o| o.at == At::Nowhere) {
        return None;
    }
    let in_title = |w: &New| w.from.is_some_and(|i| matches!(was[i].at, At::Word(p, _) if is_title(p)));
    let words: Vec<&str> = now.iter().filter(|w| !w.done && !w.bracket && !in_title(w)).map(|w| w.text).collect();
    Some(split_name(&words)).filter(|s| !s.family.is_empty() && !s.given.is_empty())
}

fn join_n(parts: &[Part], raw: Vec<String>) -> String {
    let mut out: Vec<String> = parts.iter().map(|p| p.text()).collect();
    // an N can have fewer parts than five, and newer ones have more
    while out.len() > raw.len() && out.last().is_some_and(|t| t.is_empty()) {
        out.pop();
    }
    out.extend(raw.into_iter().skip(5));
    out.join(";")
}

/// Finds the old words in N: whole parts first, the longest before the
/// others ("Luca De Luca"), then what is left word by word
fn find_old(parts: &mut [Part], was: &mut [Old]) {
    let mut order: Vec<usize> = [PREFIX, GIVEN, MIDDLE, FAMILY, SUFFIX].into_iter().filter(|&p| !parts[p].slots.is_empty()).collect();
    order.sort_by_key(|&p| std::cmp::Reverse(parts[p].slots.len()));
    for whole in [true, false] {
        for &p in &order {
            let slots = &mut parts[p].slots;
            let len = if whole { slots.len() } else { 1 };
            for first in (0..slots.len()).step_by(len) {
                if slots[first].shown || len > was.len() {
                    continue;
                }
                let run = &mut slots[first..first + len];
                let spot = (0..=was.len() - len).find(|&s| was[s..s + len].iter().zip(run.iter()).all(|(o, slot)| o.at == At::Nowhere && o.key == slot.key));
                let Some(spot) = spot else { continue };
                for (k, slot) in run.iter_mut().enumerate() {
                    slot.shown = true;
                    was[spot + k].at = At::Word(p, first + k);
                }
            }
        }
    }
}

/// "山田太郎" is family and given name without a space, in one order or the
/// other: the one that is still there stays. False: neither is, it is a new
/// name. None: `old` is no such name
fn change_joined(parts: &mut [Part], old: &str, new: &str) -> Option<bool> {
    let text = |p: usize| parts[p].slots.iter().map(|s| unescape(&s.raw)).collect::<String>();
    let (family, given) = (text(FAMILY), text(GIVEN));
    let both = [format!("{family}{given}"), format!("{given}{family}")];
    let old = both.iter().position(|b| b == old.trim()).filter(|_| !family.is_empty() && !given.is_empty())?;
    // only a space more, or the other order: the parts are the same
    if both.contains(&new.split_whitespace().collect()) {
        return Some(true);
    }
    let order = if old == 0 { [(FAMILY, &family), (GIVEN, &given)] } else { [(GIVEN, &given), (FAMILY, &family)] };
    let new = new.trim();
    let (part, rest) = match (new.strip_prefix(order[0].1.as_str()), new.strip_suffix(order[1].1.as_str())) {
        (Some(rest), None) => (order[1].0, rest),
        (None, Some(rest)) => (order[0].0, rest),
        _ => return Some(false),
    };
    parts[part].slots.iter_mut().for_each(|s| s.now = Some(vec![]));
    parts[part].put(&rest.split_whitespace().collect::<Vec<_>>());
    Some(true)
}

/// Gives each new word the old word it is: those in the same order first,
/// then those that moved. Returns the gaps between the first, as ranges of
/// old and of new words
fn match_words(was: &[Old], now: &mut [New]) -> Vec<(std::ops::Range<usize>, std::ops::Range<usize>)> {
    let mut common = vec![vec![0u32; now.len() + 1]; was.len() + 1];
    for i in (0..was.len()).rev() {
        for j in (0..now.len()).rev() {
            common[i][j] = if was[i].key == now[j].key { common[i + 1][j + 1] + 1 } else { common[i + 1][j].max(common[i][j + 1]) };
        }
    }
    let mut taken = vec![false; was.len()];
    let mut gaps = Vec::new();
    let (mut i, mut j, mut gap) = (0, 0, (0, 0));
    while i < was.len() && j < now.len() {
        if was[i].key == now[j].key {
            now[j].from = Some(i);
            taken[i] = true;
            gaps.push((gap.0..i, gap.1..j));
            (i, j) = (i + 1, j + 1);
            gap = (i, j);
        } else if common[i + 1][j] >= common[i][j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    gaps.push((gap.0..was.len(), gap.1..now.len()));
    for w in now.iter_mut().filter(|w| w.from.is_none()) {
        w.from = (0..was.len()).find(|&i| !taken[i] && was[i].key == w.key);
        if let Some(i) = w.from {
            taken[i] = true;
        }
    }
    gaps
}

/// A word the person adds can be one that N has and the old name did not
/// show: it is there already
fn claim_hidden(parts: &mut [Part], now: &mut [New]) {
    for w in now.iter_mut().filter(|w| w.from.is_none()) {
        let slot = [PREFIX, GIVEN, MIDDLE, FAMILY, SUFFIX].into_iter().find_map(|p| parts[p].slots.iter().position(|s| !s.shown && !s.claimed && s.key == w.key).map(|k| (p, k)));
        if let Some((p, k)) = slot {
            parts[p].slots[k].claimed = true;
            w.done = true;
        }
    }
}

/// The new suffixes at the end of the name, when N has none that stays. When
/// it has, they take the place of one that went, or N does not get them: they
/// are no family name
fn take_suffixes<'a>(parts: &[Part], was: &[Old], now: &mut [New<'a>]) -> Vec<&'a str> {
    let stays = |s: &Slot| !s.shown || now.iter().any(|w| w.from.is_some() && w.key == s.key);
    let filled = parts[SUFFIX].slots.iter().any(stays);
    let words: Vec<&str> = now.iter().map(|w| w.text).collect();
    let first = now.len() - end_suffixes(&words);
    if filled {
        take_place(was, now, first..now.len(), SUFFIX);
        return Vec::new();
    }
    let first = (first..now.len()).rev().take_while(|&j| now[j].from.is_none() && !now[j].done).last().unwrap_or(now.len());
    now[first..].iter_mut().for_each(|w| w.done = true);
    words[first..].to_vec()
}

/// Gives new titles the place of old ones that went from this part of N. The
/// others N does not get: they are no given or family name
fn take_place(was: &[Old], now: &mut [New], titles: std::ops::Range<usize>, part: usize) {
    for j in titles {
        if now[j].from.is_none() && !now[j].done {
            now[j].from = (0..was.len()).find(|&i| matches!(was[i].at, At::Word(p, _) if p == part) && now.iter().all(|w| w.from != Some(i)));
            now[j].done = now[j].from.is_none();
        }
    }
}

/// Finds the word that stands for a given name the old name did not show:
/// "Bob Smith" for Smith;Robert. Only the one word before the family name
/// does so for sure
fn find_nickname(parts: &[Part], was: &mut [Old]) {
    let family = was.iter().position(|o| matches!(o.at, At::Word(FAMILY, _))).unwrap_or(0);
    let mut before = was[..family].iter_mut().filter(|o| o.at == At::Nowhere && !o.bracket && is_name(o.text));
    if let (true, Some(o), None) = (parts[GIVEN].hidden(), before.next(), before.next()) {
        o.at = At::Nick;
    }
}

/// In each gap the new words stand for the old ones, the first for the first
/// and the last for the last
fn pair_changed(was: &[Old], now: &mut [New], gaps: Vec<(std::ops::Range<usize>, std::ops::Range<usize>)>) {
    let mut taken = vec![false; was.len()];
    now.iter().filter_map(|w| w.from).for_each(|i| taken[i] = true);
    for (olds, news) in gaps {
        let mut olds: Vec<usize> = olds.filter(|&i| !taken[i]).collect();
        let news: Vec<usize> = news.filter(|&j| now[j].from.is_none() && !now[j].done).collect();
        let (Some(&first), Some(&last)) = (news.first(), news.last()) else { continue };
        // a title only becomes a title: "Dott." to "Ing.", not to "Anna"
        let dot = |s: &str| s.ends_with('.');
        olds.retain(|&i| match was[i].at {
            At::Word(PREFIX, _) => dot(was[i].text) == dot(now[first].text),
            At::Word(SUFFIX, _) => dot(was[i].text) == dot(now[last].text),
            _ => true,
        });
        while olds.len() > news.len() {
            // which one goes: first what is not the given or family name
            let rank = |i: usize| match was[i].at {
                At::Nowhere => 0,
                At::Word(p, _) if is_title(p) => 1,
                At::Word(MIDDLE, _) => 2,
                _ => 3,
            };
            let low = (0..olds.len()).min_by_key(|&k| rank(olds[k])).filter(|&k| rank(olds[k]) < 3);
            olds.remove(low.unwrap_or(if news.len() > 1 { olds.len() - 2 } else { 0 }));
        }
        for (k, &i) in olds.iter().enumerate() {
            let last = k > 0 && k == olds.len() - 1;
            now[news[if last { news.len() - 1 } else { k }]].from = Some(i);
        }
    }
}

/// An added word goes with the one before it or the one after it, rather
/// not with a title. When N has neither, it does not get this one
fn add_words<'a>(was: &mut [Old<'a>], now: &[New<'a>]) {
    for (j, w) in now.iter().enumerate().filter(|(_, w)| w.from.is_none() && !w.done) {
        let prev = now[..j].iter().rev().find_map(|x| x.from).map(|i| (i, true));
        let next = now[j..].iter().find_map(|x| x.from).map(|i| (i, false));
        let rank = |&(i, _): &(usize, bool)| match was[i].at {
            At::Word(SUFFIX, _) if is_suffix(w.text) => 0,
            At::Word(p, _) if is_title(p) => 2,
            _ => 1,
        };
        let near = [prev, next].into_iter().flatten().filter(|(i, _)| was[*i].at != At::Nowhere).min_by_key(rank);
        match near {
            Some((i, true)) => was[i].after.push(w.text),
            Some((i, false)) => was[i].before.push(w.text),
            None => {}
        }
    }
}

/// Writes in N what became of the old words
fn apply(parts: &mut [Part], was: &[Old]) {
    let all = |words: &[&str]| words.iter().map(|w| clean(w)).collect::<Vec<_>>();
    for o in was {
        let At::Word(p, k) = o.at else { continue };
        let slot = &mut parts[p].slots[k];
        slot.now = match o.to {
            Some(t) if clean(t) == clean(o.text) => None,
            Some(t) => Some(vec![clean(t)]),
            None => Some(vec![]),
        };
        slot.before = all(&o.before);
        slot.after = all(&o.after);
    }
    if let Some(o) = was.iter().find(|o| o.at == At::Nick) {
        let slots = &mut parts[GIVEN].slots;
        // a second given name is as good as a middle one: it stays
        if let Some(t) = o.to.filter(|t| is_name(t) && key(t) != o.key) {
            slots[0].now = Some(vec![clean(t)]);
            slots[0].before = all(&o.before);
            slots[0].after = all(&o.after);
        } else {
            slots[0].before = all(&o.before);
            slots.last_mut().unwrap().after = all(&o.after);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nums(c: &Contact) -> Vec<(&str, &str)> {
        c.numbers.iter().map(|n| (n.number.as_str(), n.label.as_str())).collect()
    }

    #[test]
    fn version_3_with_folded_lines() {
        let f = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Ada Love\r\n lace\r\nN:Lovelace;Ada;;;\r\nTEL;TYPE=CELL:+39 333 1\r\nTEL;TYPE=WORK,VOICE:02 555 1\r\nTEL;TYPE=FAX:02 555 2\r\nEND:VCARD\r\n";
        let v = parse(f);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].name, "Ada Lovelace");
        assert_eq!(nums(&v[0]), vec![("+39 333 1", "mobile"), ("02 555 1", "work"), ("02 555 2", "other")]);
    }

    #[test]
    fn version_2_1_quoted_printable_from_old_phones() {
        // a Nokia: 2.1 bare types, a UTF-8 name in quoted-printable with a soft break
        let f = "BEGIN:VCARD\nVERSION:2.1\nN;CHARSET=UTF-8;ENCODING=QUOTED-PRINTABLE:Ni=C3=B1o;Jos=\n=C3=A9;;;\nTEL;CELL;VOICE:+34600111222\nTEL;HOME:912345678\nEND:VCARD\n";
        let v = parse(f);
        assert_eq!(v[0].name, "José Niño");
        assert_eq!(nums(&v[0]), vec![("+34600111222", "mobile"), ("912345678", "home")]);
        // an older one in Latin-1
        let f = "BEGIN:VCARD\r\nVERSION:2.1\r\nFN;CHARSET=ISO-8859-1;ENCODING=QUOTED-PRINTABLE:Nicol=F2\r\nTEL:123\r\nEND:VCARD\r\n";
        assert_eq!(parse(f)[0].name, "Nicolò");
    }

    #[test]
    fn version_4_and_apple() {
        let f = "BEGIN:VCARD\nVERSION:4.0\nFN:Zoë 李\nTEL;VALUE=uri;TYPE=\"home,voice\":tel:+1-555-0100\nitem1.TEL;type=pref:+39 06 1\nitem1.X-ABLabel:_$!<Other>!$_\nPHOTO;ENCODING=b;TYPE=JPEG:AAAA\n BBBB\nEND:VCARD\n";
        let v = parse(f);
        assert_eq!(v[0].name, "Zoë 李");
        assert_eq!(nums(&v[0]), vec![("+1-555-0100", "home"), ("+39 06 1", "mobile")]);
    }

    #[test]
    fn names_and_cards_left_out() {
        let f = "BEGIN:VCARD\nVERSION:3.0\nN:Rossi;Mario;;Dott.;\nTEL:1\nEND:VCARD\n\
                 BEGIN:VCARD\nVERSION:3.0\nFN:No number\nEMAIL:a@b.c\nEND:VCARD\n\
                 BEGIN:VCARD\nVERSION:3.0\nORG:Pizzeria\\, Da Gino;\nTEL:2\nTEL:2\nEND:VCARD\n\
                 BEGIN:VCARD\nVERSION:3.0\nTEL:+39 3\nEND:VCARD\n";
        let v = parse(f);
        assert_eq!(v.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), vec!["Dott. Mario Rossi", "Pizzeria, Da Gino", "+39 3"]);
        assert_eq!(v[1].numbers.len(), 1);
    }

    #[test]
    fn write_then_read_back() {
        let long = "Bartholomew Ignatius Maximilian Featherstonehaugh-Cholmondeley, Jr; ñ";
        let list = vec![
            Contact::new(long, vec![PhoneNumber::new("+39 333 1", "mobile"), PhoneNumber::new("02 1", "work")]),
            Contact::new("Bea", vec![PhoneNumber::new("06 2", "home"), PhoneNumber::new("06 3", "other")]),
        ];
        let f = write(&list);
        assert!(f.lines().all(|l| l.len() <= 76));
        assert!(f.starts_with("BEGIN:VCARD\r\nVERSION:3.0\r\n"));
        assert_eq!(parse(&f), list);
    }

    /// The wanted contact when nothing is changed yet
    fn edit(raw: &str) -> (Shown, Edit) {
        let s = read(raw).unwrap().1;
        let numbers = s.numbers.iter().enumerate().map(|(i, n)| Wanted { number: n.number.clone(), label: n.label.clone(), from: Some(i) }).collect();
        (s.clone(), Edit { name: s.name, numbers })
    }

    fn patched(raw: &str, change: impl Fn(&mut Edit)) -> String {
        let (before, mut want) = edit(raw);
        change(&mut want);
        let out = patch(raw, &before, &want).unwrap();
        assert_eq!(read(&out).unwrap().1, want.shown());
        out
    }

    /// The lines that differ, each as (before, after); both have as many
    fn changed<'a>(a: &'a str, b: &'a str) -> Vec<(&'a str, &'a str)> {
        let (x, y): (Vec<_>, Vec<_>) = (a.split_inclusive('\n').collect(), b.split_inclusive('\n').collect());
        assert_eq!(x.len(), y.len(), "{b}");
        x.into_iter().zip(y).filter(|(x, y)| x != y).collect()
    }

    fn card(version: &str, body: &[&str]) -> String {
        format!("BEGIN:VCARD\r\nVERSION:{version}\r\n{}\r\nEND:VCARD\r\n", body.join("\r\n"))
    }

    /// The value of the first line that starts with `name`, after a rename
    fn renamed(body: &[&str], name: &str) -> String {
        let out = patched(&card("3.0", body), |e| e.name = name.into());
        assert!(out.contains(&format!("\r\nFN:{}\r\n", escape(name))), "{out}");
        out.split("\r\n").find(|l| l.starts_with("N:")).unwrap_or("").to_string()
    }

    /// The TEL line of a card with `tel` only, its kind changed
    fn relabelled(tel: &str, label: &str) -> String {
        let out = patched(&card("3.0", &["FN:Ada", tel]), |e| e.numbers[0].label = label.into());
        out.split("\r\n").nth(3).unwrap().to_string()
    }

    #[test]
    fn patch_keeps_every_other_line() {
        let photo = format!("PHOTO;ENCODING=b;TYPE=JPEG:{}", "\r\n QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVo=".repeat(41));
        let raw = card("3.0", &["PRODID:-//Apple Inc.//iOS 18.1//EN", "N:Lovelace;Ada;;;", "FN:Ada Lovelace", "EMAIL;type=INTERNET;type=pref:ada@example.org", &photo, "item1.TEL;type=pref:+39 02 1", "item1.X-ABLabel:Boat", "NOTE:one\\, two\\n", "\tthree: four", "X-FOO", "UID:u-1"]);
        let out = patched(&raw, |e| e.name = "Ada Byron".into());
        assert_eq!(changed(&raw, &out), vec![("N:Lovelace;Ada;;;\r\n", "N:Byron;Ada;;;\r\n"), ("FN:Ada Lovelace\r\n", "FN:Ada Byron\r\n")]);

        let raw = card("4.0", &["FN;PREF=1:Ada Lovelace", "N;SORT-AS=\"a;b\":Lovelace;Ada;;;", "TEL;VALUE=uri;TYPE=\"voice,cell\":tel:+39333", "EMAIL:ada@example.org", &photo, "X-FOO:a;b"]);
        let out = patched(&raw, |e| e.name = "Ada Byron".into());
        assert_eq!(changed(&raw, &out), vec![("FN;PREF=1:Ada Lovelace\r\n", "FN;PREF=1:Ada Byron\r\n"), ("N;SORT-AS=\"a;b\":Lovelace;Ada;;;\r\n", "N;SORT-AS=\"a;b\":Byron;Ada;;;\r\n")]);

        // nothing changed: the same bytes, whatever the line ends
        let odd = "\u{feff}BEGIN:VCARD\nVERSION:3.0\r\nFN:Ada\n\nTEL;FAX:02 1\nTEL:\nEND:VCARD";
        assert_eq!(patched(odd, |_| ()), odd);
        assert_eq!(changed(odd, &patched(odd, |e| e.name = "Bea".into())), vec![("FN:Ada\n", "FN:Bea\n")]);
    }

    #[test]
    fn patch_changes_one_number() {
        let raw = card("3.0", &["FN:Ada", "TEL;TYPE=HOME:02 1", "item2.TEL;TYPE=CELL,VOICE;TYPE=PREF:+39 333 1", "item2.X-ABLabel:Boat", "TEL;TYPE=WORK,FAX:02 3"]);
        let old = "item2.TEL;TYPE=CELL,VOICE;TYPE=PREF:+39 333 1\r\n";
        let out = patched(&raw, |e| e.numbers[1].number = "+39 333 2".into());
        assert_eq!(changed(&raw, &out), vec![(old, "item2.TEL;TYPE=CELL,VOICE;TYPE=PREF:+39 333 2\r\n")]);
        let out = patched(&raw, |e| e.numbers[1].label = "work".into());
        assert_eq!(changed(&raw, &out), vec![(old, "item2.TEL;TYPE=WORK,VOICE;TYPE=PREF:+39 333 1\r\n")]);
        // a fax shows as "other" and stays a fax
        let out = patched(&raw, |e| e.numbers[2].number = "02 4".into());
        assert_eq!(changed(&raw, &out), vec![("TEL;TYPE=WORK,FAX:02 3\r\n", "TEL;TYPE=WORK,FAX:02 4\r\n")]);

        // 4.0: still a link; one that cannot be a link is written as text
        let raw = card("4.0", &["FN:Ada", "TEL;VALUE=uri;PREF=1;TYPE=\"voice,cell\":tel:+39333"]);
        let old = "TEL;VALUE=uri;PREF=1;TYPE=\"voice,cell\":tel:+39333\r\n";
        assert_eq!(changed(&raw, &patched(&raw, |e| e.numbers[0].number = "+39334".into())), vec![(old, "TEL;VALUE=uri;PREF=1;TYPE=\"voice,cell\":tel:+39334\r\n")]);
        assert_eq!(changed(&raw, &patched(&raw, |e| e.numbers[0].number = "+39 334".into())), vec![(old, "TEL;PREF=1;TYPE=\"voice,cell\":+39 334\r\n")]);
        assert_eq!(changed(&raw, &patched(&raw, |e| e.numbers[0].label = "home".into())), vec![(old, "TEL;VALUE=uri;PREF=1;TYPE=\"voice,home\":tel:+39333\r\n")]);
    }

    #[test]
    fn a_kind_changes_only_the_words_that_say_one() {
        for (tel, label, want) in [
            ("TEL;type=IPHONE;type=CELL;type=VOICE;type=pref:1", "work", "TEL;type=WORK;type=VOICE;type=pref:1"),
            ("TEL;type=pref:1", "work", "TEL;type=pref;TYPE=WORK:1"),
            ("TEL:1", "home", "TEL;TYPE=HOME:1"),
            ("TEL;CELL;VOICE:1", "home", "TEL;HOME;VOICE:1"),
            ("TEL;TYPE=WORK,FAX:1", "work", "TEL;TYPE=WORK:1"),
            ("TEL;TYPE=HOME,CELL:1", "home", "TEL;TYPE=HOME:1"),
            ("TEL;TYPE=HOME,CELL:1", "work", "TEL;TYPE=WORK:1"),
            ("TEL;TYPE=WORK,PREF:1", "mobile", "TEL;TYPE=CELL,PREF:1"),
            ("TEL;TYPE=WORK,VOICE:1", "other", "TEL;TYPE=VOICE:1"),
            ("TEL;TYPE=CELL:1", "other", "TEL;TYPE=VOICE:1"),
            ("TEL;TYPE=VOICE:1", "work", "TEL;TYPE=VOICE;TYPE=WORK:1"),
            ("TEL;TYPE=WORK,FAX:1", "home", "TEL;TYPE=HOME:1"),
            ("TEL;TYPE=text,work,x-boat,cell,PREF:1", "home", "TEL;TYPE=text,home,x-boat,PREF:1"),
            ("TEL;TYPE=x-boat:1", "work", "TEL;TYPE=x-boat;TYPE=WORK:1"),
            ("TEL;TYPE=\"voice\",\"cell\":1", "work", "TEL;TYPE=\"voice\",\"work\":1"),
        ] {
            assert_eq!(relabelled(tel, label), want, "{tel} to {label}");
        }
    }

    #[test]
    fn patch_removes_a_number_and_its_label() {
        let raw = card("3.0", &["FN:Ada", "item1.TEL:02 1", "item1.X-ABLabel:Boat", "item2.TEL:02 2", "item2.X-ABLabel:Car", "TEL;TYPE=HOME:021"]);
        let out = patched(&raw, |e| drop(e.numbers.remove(0)));
        assert_eq!(out, card("3.0", &["FN:Ada", "item2.TEL:02 2", "item2.X-ABLabel:Car"]));
        // no number left is fine
        assert_eq!(patched(&raw, |e| e.numbers.clear()), card("3.0", &["FN:Ada"]));
        // another line of the group still needs the label
        let raw = card("3.0", &["FN:Ada", "item1.TEL:02 1", "item1.EMAIL:a@b.c", "ITEM1.X-ABLabel:Boat"]);
        assert_eq!(patched(&raw, |e| e.numbers.clear()), card("3.0", &["FN:Ada", "item1.EMAIL:a@b.c", "ITEM1.X-ABLabel:Boat"]));
    }

    #[test]
    fn a_number_that_is_there_twice() {
        let raw = card("3.0", &["FN:Ada", "TEL;TYPE=CELL:02 1", "NOTE:x", "TEL;TYPE=FAX:021"]);
        assert_eq!(read(&raw).unwrap().1.numbers.len(), 1);
        assert_eq!(patched(&raw, |e| e.numbers[0].number = "02 5".into()), card("3.0", &["FN:Ada", "TEL;TYPE=CELL:02 5", "NOTE:x", "TEL;TYPE=FAX:02 5"]));
        // the kind shown is that of the first line: the fax was never shown
        assert_eq!(patched(&raw, |e| e.numbers[0].label = "home".into()), card("3.0", &["FN:Ada", "TEL;TYPE=HOME:02 1", "NOTE:x", "TEL;TYPE=FAX:021"]));
    }

    #[test]
    fn patch_adds_a_number() {
        for v in ["3.0", "4.0"] {
            let raw = card(v, &["FN:Ada", "TEL;TYPE=CELL:1", "NOTE:x"]);
            let out = patched(&raw, |e| {
                for (n, l) in [("2", "mobile"), ("3", "home"), ("4", "work"), ("5", "other")] {
                    e.numbers.push(Wanted { number: n.into(), label: l.into(), from: None });
                }
            });
            assert_eq!(out, card(v, &["FN:Ada", "TEL;TYPE=CELL:1", "NOTE:x", "TEL;TYPE=CELL:2", "TEL;TYPE=HOME:3", "TEL;TYPE=WORK:4", "TEL;TYPE=VOICE:5"]));
        }
    }

    #[test]
    fn names_change_part_by_part() {
        let n = "N:De Luca;Maria;;Dott.;";
        let full = ["FN:Dott. Maria De Luca", n];
        let short = ["FN:Maria De Luca", n];
        assert_eq!(renamed(&full, "Dott. Mara De Luca"), "N:De Luca;Mara;;Dott.;");
        assert_eq!(renamed(&short, "Mara De Luca"), "N:De Luca;Mara;;Dott.;");
        assert_eq!(renamed(&short, "Maria Pia De Luca"), "N:De Luca;Maria Pia;;Dott.;");
        assert_eq!(renamed(&full, "Ada Lovelace"), "N:Lovelace;Ada;;;");
        assert_eq!(renamed(&full, "Ada"), "N:;Ada;;;");
        // the title is all that is left of the old name
        assert_eq!(renamed(&full, "Dott. Ada Lovelace"), "N:Lovelace;Ada;;Dott.;");
        assert_eq!(renamed(&full, "Anna De Luca"), "N:De Luca;Anna;;;");
        assert_eq!(renamed(&full, "Maria De Luca"), "N:De Luca;Maria;;;");
        assert_eq!(renamed(&full, "Dott. Anna Maria De Luca"), "N:De Luca;Anna Maria;;Dott.;");
        assert_eq!(renamed(&full, "Ing. Anna De Luca"), "N:De Luca;Anna;;Ing.;");
        assert_eq!(renamed(&full, "Anna Maria De Luca"), "N:De Luca;Anna Maria;;;");
        assert_eq!(renamed(&short, "Maria Rossi"), "N:Rossi;Maria;;Dott.;");
        assert_eq!(renamed(&["FN:Maria Rossi", "N:Rossi;Maria;;Dott.,Ing.;"], "Maria De Luca"), "N:De Luca;Maria;;Dott.,Ing.;");
        // the same word twice, another order, another case
        assert_eq!(renamed(&["FN:Luca De Luca", "N:De Luca;Luca;;;"], "Marco De Luca"), "N:De Luca;Marco;;;");
        assert_eq!(renamed(&["FN:Rossi Maria", "N:Rossi;Maria;;;"], "Maria Rossi"), "N:Rossi;Maria;;;");
        assert_eq!(renamed(&["FN:maria de luca", "N:de luca;maria;;Dott.;"], "Maria De Luca"), n);
        // what N does not say
        assert_eq!(renamed(&["FN:Maria De Luca (work)", n], "Maria De Luca (gym)"), n);
        assert_eq!(renamed(&["FN:Bob Smith", "N:Smith;Robert;;;"], "Rob Smith"), "N:Smith;Rob;;;");
        assert_eq!(renamed(&["FN:Ada"], "Bea"), "");
        // escapes
        assert_eq!(patched(&card("3.0", &["FN:Ada Rossi\\, Jr", "N:Rossi\\,;Ada;;;Jr"]), |e| e.name = "Ada; Rossi, Jr".into()), card("3.0", &["FN:Ada\\; Rossi\\, Jr", "N:Rossi\\,;Ada\\;;;;Jr"]));
    }

    #[test]
    fn a_name_the_card_does_not_have() {
        // FN is missing: the name came from N, from ORG, from the number
        let raw = card("3.0", &["N:Rossi;Mario;;;", "TEL:1"]);
        assert_eq!(patched(&raw, |e| e.name = "Mario Bianchi".into()), card("3.0", &["N:Bianchi;Mario;;;", "TEL:1", "FN:Mario Bianchi"]));
        // named by its number: the name shown stays when the number changes
        let raw = card("3.0", &["FN:", "TEL:1"]);
        assert_eq!(patched(&raw, |e| e.numbers[0].number = "2".into()), card("3.0", &["FN:1", "TEL:2"]));
        // two names: only the one shown, and its copies
        let raw = card("4.0", &["FN;LANGUAGE=ja:李", "FN:Ada", "FN;PREF=1:Ada", "TEL:1"]);
        assert_eq!(patched(&raw, |e| e.name = "Bea".into()), card("4.0", &["FN;LANGUAGE=ja:李", "FN:Bea", "FN;PREF=1:Bea", "TEL:1"]));
        // quoted-printable has no place in 3.0, but is met: the new text is plain
        let raw = card("3.0", &["FN;CHARSET=UTF-8;ENCODING=QUOTED-PRINTABLE;X-A=1:Jos=C3=\r\n=A9", "TEL:1"]);
        assert_eq!(patched(&raw, |e| e.name = "Zoë".into()), card("3.0", &["FN;X-A=1:Zoë", "TEL:1"]));
    }

    #[test]
    fn a_company_keeps_its_departments() {
        let raw = card("3.0", &["N:;;;;", "FN:Acme", "ORG:Acme;Sales\\; EU", "X-ABShowAs:COMPANY", "TEL:1"]);
        let out = patched(&raw, |e| e.name = "Acme Ltd".into());
        assert_eq!(changed(&raw, &out), vec![("FN:Acme\r\n", "FN:Acme Ltd\r\n"), ("ORG:Acme;Sales\\; EU\r\n", "ORG:Acme Ltd;Sales\\; EU\r\n")]);
    }

    #[test]
    fn write_then_read() {
        let kinds = [("+39 333 1", "mobile"), ("02 1", "home"), ("02 2", "work"), ("02 3", "other")];
        for name in ["Ada Lovelace", "Rossi, Mario; \\ \"Jr\"", "Zoë 李", "Ada", &"Ñandú ".repeat(30).trim().to_string()] {
            let want = Shown { name: name.into(), numbers: kinds.iter().map(|(n, l)| PhoneNumber::new(n, l)).collect() };
            let out = write_card("u-1", &want);
            assert_eq!(read(&out), Some(("u-1".into(), want)));
            assert!(out.split("\r\n").all(|l| l.len() <= 75 && !l.contains('\n')));
        }
        let want = Shown { name: "Maria Pia Rossi".into(), numbers: vec![PhoneNumber::new("1", "work")] };
        assert_eq!(write_card("u", &want), "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Maria Pia Rossi\r\nN:Rossi;Maria Pia;;;\r\nUID:u\r\nTEL;TYPE=WORK:1\r\nEND:VCARD\r\n");
        // no number, no name
        assert_eq!(read(&card("3.0", &["UID:u", "EMAIL:a@b.c"])), Some(("u".into(), Shown::default())));
    }

    #[test]
    fn patch_says_no() {
        let (before, want) = (Shown { name: "Ada".into(), numbers: vec![] }, Edit { name: "Bea".into(), numbers: vec![] });
        let one = card("3.0", &["FN:Ada"]);
        assert!(patch(&one, &before, &want).is_some());
        assert_eq!(patch(&card("2.1", &["FN:Ada"]), &before, &want), None);
        assert_eq!(patch(&format!("{one}{one}"), &before, &want), None);
        for raw in ["", "<html>Sign in</html>", "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Ada\r\n"] {
            assert_eq!(patch(raw, &before, &want), None);
            assert_eq!(read(raw), None);
        }
        // `before` is not this card: the places of the numbers mean nothing
        assert_eq!(patch(&card("3.0", &["FN:Ada", "TEL:1"]), &before, &want), None);
        // a number that would be a line of its own, one place used twice, one that is not there
        let new = |number: &str, from| Wanted { number: number.into(), label: "work".into(), from };
        for numbers in [vec![new("1\r\nNOTE:x", None)], vec![new("1", Some(0))]] {
            assert_eq!(patch(&one, &before, &Edit { name: "Ada".into(), numbers }), None);
        }
        let raw = card("3.0", &["FN:Ada", "TEL:1"]);
        assert_eq!(patch(&raw, &read(&raw).unwrap().1, &Edit { name: "Ada".into(), numbers: vec![new("1", Some(0)), new("2", Some(0))] }), None);
    }

    #[test]
    fn a_word_that_n_has_is_not_added_again() {
        for (full, n, name) in [
            ("John Smith", "N:Smith;John;Quincy;;", "John Quincy Smith"),
            ("Maria De Luca", "N:De Luca;Maria;;Dott.;", "Dott. Maria De Luca"),
            ("John Smith", "N:Smith;John;Quincy;;Jr.", "John Smith Jr."),
            ("John Smith", "N:Smith;John;Quincy;;Jr.", "John Smith, jr"),
            ("Bob Smith", "N:Smith;Robert;;;", "Robert Smith"),
        ] {
            assert_eq!(renamed(&[&format!("FN:{full}"), n], name), n, "{name}");
        }
    }

    #[test]
    fn what_the_name_did_not_show_is_kept() {
        let bob = ["FN:Bob Smith", "N:Smith;Robert;James;Dr.;"];
        assert_eq!(renamed(&bob, "Rob Smith"), "N:Smith;Rob;James;Dr.;");
        assert_eq!(renamed(&bob, "Bob Jones"), "N:Jones;Robert;James;Dr.;");
        assert_eq!(renamed(&bob, "Smith"), bob[1]);
        assert_eq!(renamed(&["FN:Bob Smith (work)", bob[1]], "Bob Smith (gym)"), bob[1]);
        assert_eq!(renamed(&["FN:Maria Rossi", "N:De Luca;Maria;;;"], "Maria Bianchi"), "N:De Luca;Maria;;;");
        // a second given name is as good as a middle one
        assert_eq!(renamed(&["FN:Bob Smith", "N:Smith;Robert Lee;;;"], "Rob Smith"), "N:Smith;Rob Lee;;;");
        assert_eq!(renamed(&["FN:John Smith", "N:Smith;John Quincy;;;"], "Ada Smith"), "N:Smith;Ada Quincy;;;");
        // a family name that was never shown stays
        let work = ["FN:Bob from work", "N:Smith;Bob;;;"];
        assert_eq!(renamed(&work, "Bob from gym"), work[1]);
        assert_eq!(renamed(&work, "Rob from gym"), "N:Smith;Rob;;;");
        assert_eq!(renamed(&["FN:Bob Plumber", work[1]], "Bob Carpenter"), work[1]);
        assert_eq!(renamed(&["FN:Bob from work", "N:;Bob;;;"], "Bob from gym"), "N:;Bob;;;");
        // words that may not stand for Robert
        for (old, new) in [("Smith plumber", "Smith electrician"), ("Mr Smith", "Dr Smith"), ("Uncle Bob Smith", "Aunt Bob Smith"), ("Bob Smith", "R. Smith"), ("Bob Smith", "Mr Smith"), ("(from work) Smith", "(from gym) Smith"), ("(from work) Smith", "[at the gym] Smith"), ("Bob Smith", "(Rob) Smith"), ("Bob Smith", "Bob Smith (from work)")] {
            assert_eq!(renamed(&[&format!("FN:{old}"), "N:Smith;Robert;;;"], new), "N:Smith;Robert;;;", "{old} to {new}");
        }
        assert_eq!(renamed(&["FN:Dr. Bob", "N:Smith;Robert;;Dr.;"], "Dr. Rob"), "N:Smith;Robert;;Dr.;");
        // N is about somebody else, or empty
        assert_eq!(renamed(&["FN:Acme", "N:Rossi;Mario;;;"], "Acme Ltd"), "N:Rossi;Mario;;;");
        assert_eq!(renamed(&["FN:Acme", "N:;;;;"], "Acme Ltd"), "N:;;;;");
    }

    #[test]
    fn a_new_name_is_written_new() {
        let bob = ["FN:Bob Smith", "N:Smith;Robert;James;Dr.;"];
        let plumber = ["FN:Bob Plumber", "N:Smith;Bob;;;"];
        for (card, name, n) in [
            (bob, "Ada Jones", "N:Jones;Ada;;;"),
            (bob, "Rob", "N:;Rob;;;"),
            (bob, "Mr Jones", "N:Jones;;;Mr;"),
            (bob, "Robert Jones", "N:Jones;Robert;;;"),
            (bob, "Ada Maria Jones Jr. (work)", "N:Jones;Ada Maria;;;Jr."),
            (plumber, "Mr Ada Carpenter", "N:Carpenter;Ada;;Mr;"),
            (plumber, "Prof. Dr. Ada Carpenter", "N:Carpenter;Ada;;Prof. Dr.;"),
            (plumber, "(from work)", "N:;(from work);;;"),
            (["FN:Bob", plumber[1]], "Rob", "N:;Rob;;;"),
            // a title and brackets are nothing of the old name
            (["FN:Dr. Bob Smith (work)", bob[1]], "Dr. Ada Jones (work)", "N:Jones;Ada;;Dr.;"),
            (["FN:Mr Smith", "N:Smith;Robert;;;"], "Mr Jones", "N:Jones;;;Mr;"),
        ] {
            assert_eq!(renamed(&card, name), n, "{name}");
        }
        let want = Shown { name: "Dott. Ada Lovelace (work)".into(), numbers: vec![] };
        assert!(write_card("u", &want).contains("\r\nN:Lovelace;Ada;;Dott.;\r\n"));
    }

    #[test]
    fn capitals_and_spaces_are_the_same_name() {
        let n = "N:Smith;Robert;;;";
        assert_eq!(renamed(&["FN:bob Smith", n], "Bob Smith"), n);
        assert_eq!(renamed(&["FN:bob smith", n], "BOB SMITH"), "N:SMITH;Robert;;;");
        assert_eq!(renamed(&["FN:bob Smith", n], "Bob Jones"), "N:Jones;Robert;;;");
        assert_eq!(renamed(&["FN:BobSmith Lee", "N:Lee;BobSmith;;;"], "Bob Smith Lee"), "N:Lee;BobSmith;;;");
        assert_eq!(renamed(&["FN:Bob  Smith", n], "Bob Smith"), n);
        // a title is no given name
        assert_eq!(renamed(&["FN:Bob Smith", "N:Smith;Bob;;;"], "Mr Bob Smith"), "N:Smith;Bob;;;");
        assert_eq!(renamed(&["FN:Dott. Bob Smith", "N:Smith;Bob;;Dott.;"], "Prof Bob Smith"), "N:Smith;Bob;;Prof;");
    }

    #[test]
    fn a_name_in_one_part_only() {
        assert_eq!(renamed(&["FN:Ada", "N:;Ada;;;"], "Ada Lovelace"), "N:Lovelace;Ada;;;");
        assert_eq!(renamed(&["FN:Mario Rossi", "N:;Mario Rossi;;;"], "Mario Bianchi"), "N:Bianchi;Mario;;;");
        assert_eq!(renamed(&["FN:Maria", "N:;Maria;;Dott.;"], "Maria Rossi"), "N:Rossi;Maria;;Dott.;");
        assert_eq!(renamed(&["FN:Ada", "N:;Ada;;;"], "Ada (work)"), "N:;Ada;;;");
        assert_eq!(renamed(&["FN:rossi", "N:rossi;;;;"], "Rossi"), "N:Rossi;;;;");
    }

    #[test]
    fn names_without_spaces() {
        let yamada = ["FN:山田太郎", "N:山田;太郎;;;"];
        assert_eq!(renamed(&yamada, "山田花子"), "N:山田;花子;;;");
        assert_eq!(renamed(&yamada, "佐藤太郎"), "N:佐藤;太郎;;;");
        assert_eq!(renamed(&yamada, "佐藤花子"), "N:;佐藤花子;;;");
        assert_eq!(renamed(&["FN:太郎山田", yamada[1]], "花子山田"), "N:山田;花子;;;");
        // only a space, or the other order
        for old in ["FN:山田太郎", "FN:太郎山田"] {
            for new in ["山田 太郎", "太郎 山田", "山田\u{3000}太郎"] {
                assert_eq!(renamed(&[old, yamada[1]], new), yamada[1], "{old} to {new}");
            }
        }
    }

    #[test]
    fn jr_is_a_suffix() {
        let john = ["FN:John Smith", "N:Smith;John;;;"];
        assert_eq!(renamed(&john, "John Smith Jr."), "N:Smith;John;;;Jr.");
        assert_eq!(renamed(&john, "John Smith, III"), "N:Smith;John;;;III");
        assert_eq!(renamed(&["FN:John Smith Jr.", "N:Smith;John;;;Jr."], "John Smith III"), "N:Smith;John;;;III");
        assert_eq!(renamed(&["FN:John Smith", "N:Smith;John"], "John Smith PhD"), "N:Smith;John;;;PhD");
        // N has another one: no part gets it
        let jr = "N:Smith;John;;;Jr.";
        assert_eq!(renamed(&["FN:John Smith", jr], "John Smith III"), jr);
        assert_eq!(renamed(&["FN:John Smith (work)", john[1]], "John Smith III (work)"), john[1]);
        assert_eq!(renamed(&["FN:John Smith", jr], "John III"), "N:;John;;;Jr.");
        assert_eq!(renamed(&["FN:John Smith Jr. PhD", "N:Smith;John;;;Jr. PhD"], "John Smith III PhD"), "N:Smith;John;;;III PhD");
        let want = Shown { name: "John Smith, Jr".into(), numbers: vec![] };
        assert!(write_card("u", &want).contains("\r\nN:Smith;John;;;Jr\r\n"));
    }

    #[test]
    fn numbers_as_links_and_with_pauses() {
        let raw = card("3.0", &["FN:Ada", "TEL;TYPE=CELL:1\\,\\,23", "TEL;TYPE=HOME:4,,5", "TEL;VALUE=uri;TYPE=work:TEL:+396"]);
        let numbers: Vec<String> = read(&raw).unwrap().1.numbers.into_iter().map(|n| n.number).collect();
        assert_eq!(numbers, ["1,,23", "4,,5", "+396"]);
        assert_eq!(patched(&raw, |_| ()), raw);
        let out = patched(&raw, |e| {
            e.numbers[0].label = "work".into();
            e.numbers[1].number = "4,,6".into();
            e.numbers[2].number = "+397".into();
        });
        assert_eq!(out, card("3.0", &["FN:Ada", "TEL;TYPE=WORK:1\\,\\,23", "TEL;TYPE=HOME:4\\,\\,6", "TEL;VALUE=uri;TYPE=work:tel:+397"]));
        let want = Shown { name: "Ada".into(), numbers: vec![PhoneNumber::new("1,,2;3", "work")] };
        assert_eq!(read(&write_card("u", &want)).unwrap().1, want);
    }

    /// Each of these takes hours when the time grows with the square
    #[test]
    fn a_soft_break_on_very_many_lines() {
        let n = 400_000;
        for head in ["NOTE;ENCODING=QUOTED-PRINTABLE:", "NOTE", "NOTE;X=\""] {
            let more = if head.ends_with(':') { "aaaaaaaaaaaa=\r\n" } else { " aaaaaaaaaaa=\r\n" };
            let raw = card("3.0", &["FN:Ada", &format!("{head}=\r\n{}", more.repeat(n))]);
            assert!(patched(&raw, |e| e.name = "Bea".into()).len() == raw.len());
        }
    }

    #[test]
    fn a_card_with_very_many_numbers() {
        let tels: Vec<String> = (0..200_000).map(|i| format!("TEL:+44{}", 1_000_000 + i)).collect();
        let raw = format!("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Ada\r\n{}\r\nEND:VCARD\r\n", tels.join("\r\n"));
        assert_eq!(parse(&raw)[0].numbers.len(), tels.len());
        patched(&raw, |e| e.numbers.iter_mut().for_each(|n| n.label = "work".into()));
    }

    #[test]
    fn very_many_numbers_with_labels_go() {
        let tels: String = (0..100_000).map(|i| format!("item{i}.TEL:+44{}\r\nitem{i}.X-ABLabel:Boat\r\n", 1_000_000 + i)).collect();
        let raw = format!("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Ada\r\n{tels}END:VCARD\r\n");
        assert_eq!(patched(&raw, |e| e.numbers.clear()), card("3.0", &["FN:Ada"]));
    }

    #[test]
    fn the_same_number_in_the_ways_it_is_written() {
        let raw = card("3.0", &["FN:Ada", "TEL:+39 333 123 4567", "TEL:0039333-1234567", "TEL:3331234567", "TEL:Vodafone", "TEL:VODAFONE", "TEL:39 1", "TEL:1"]);
        let numbers: Vec<String> = read(&raw).unwrap().1.numbers.into_iter().map(|n| n.number).collect();
        assert_eq!(numbers, ["+39 333 123 4567", "Vodafone", "39 1", "1"]);
    }
}
