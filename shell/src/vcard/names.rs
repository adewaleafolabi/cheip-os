//! How `N` (family;given;middle;prefix;suffix) follows a new `FN`, the one
//! name the phone shows and changes.
//!
//! - The same words, other capitals or spaces: the words of N that FN showed
//!   take the new capitals.
//! - No word of the old name is left: N is written new (`new_n`), but an N
//!   that had no word of the old name is about another name and stays.
//! - Else each word of N follows its word in FN. What FN did not show stays,
//!   and so does N where it is not clear what a word is: FN has it anyway.
//! - "(from work)" is one unit. It only takes the place of another one, and
//!   says nothing about whose name it is, so words and brackets are never
//!   compared with each other.

use super::{escape, split_unescaped, unescape};
use std::ops::Range;

const FAMILY: usize = 0;
const GIVEN: usize = 1;
const MIDDLE: usize = 2;
const PREFIX: usize = 3;
const SUFFIX: usize = 4;

/// Where a word is most likely meant to be, the first before the others
const ORDER: [usize; 5] = [PREFIX, GIVEN, MIDDLE, FAMILY, SUFFIX];

/// No name of a person has more words, and comparing takes their square
const MOST: usize = 100;

const OPEN: [char; 3] = ['(', '[', '（'];
const CLOSE: [char; 3] = [')', ']', '）'];

/// The words as units, each with whether it is a bracketed span. A bracket
/// that is never closed is a word
fn units(words: &[&str]) -> Vec<(Range<usize>, bool)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let (mut opened, mut closed) = (0, 0);
        let end = (i..words.len().min(i + MOST)).take_while(|_| words[i].starts_with(OPEN)).find(|&j| {
            opened += words[j].matches(OPEN).count();
            closed += words[j].matches(CLOSE).count();
            closed >= opened && words[j].trim_end_matches([',', '.']).ends_with(CLOSE)
        });
        out.push((i..end.unwrap_or(i) + 1, end.is_some()));
        i = end.unwrap_or(i) + 1;
    }
    out
}

/// The words of a name, and its bracketed spans
fn split_brackets(name: &str) -> (Vec<String>, Vec<String>) {
    let all: Vec<&str> = name.split_whitespace().collect();
    let (brackets, words): (Vec<_>, Vec<_>) = units(&all).into_iter().partition(|(_, bracket)| *bracket);
    let text = |of: Vec<(Range<usize>, bool)>| of.into_iter().map(|(r, _)| all[r].join(" ")).collect();
    (text(words), text(brackets))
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

fn is_prefix(w: &str) -> bool {
    matches!(key(w).as_str(), "mr" | "mrs" | "ms" | "dr" | "prof" | "sig" | "dott")
}

fn is_suffix(w: &str) -> bool {
    matches!(key(w).as_str(), "jr" | "sr" | "ii" | "iii" | "iv" | "phd" | "ph.d" | "md" | "m.d")
}

/// A word that can be a given name: not "Dr.", "R." or "Mr"
fn is_name(w: &str) -> bool {
    w.starts_with(char::is_alphanumeric) && !w.ends_with('.') && !is_prefix(w) && !is_suffix(w)
}

/// How many words at the start are titles; a name is more than those
fn start_titles(words: &[String]) -> usize {
    words.iter().take(words.len().saturating_sub(1)).take_while(|w| is_prefix(w)).count()
}

/// How many words at the end are suffixes; a name is more than those
fn end_suffixes(words: &[String]) -> usize {
    words.iter().skip(1).rev().take_while(|w| is_suffix(w)).count()
}

/// Words by the part of N they go in when nothing else says how: the last is
/// the family name, but not a "Jr". One word is the given name, after a
/// title the family name
fn split_name(words: &[String]) -> [Vec<String>; 5] {
    let (words, suffix) = words.split_at(words.len() - end_suffixes(words));
    let (prefix, words) = words.split_at(start_titles(words));
    let given = if prefix.is_empty() && words.len() == 1 { 1 } else { words.len().saturating_sub(1) };
    let (given, family) = words.split_at(given);
    [family.to_vec(), given.to_vec(), vec![], prefix.to_vec(), suffix.to_vec()]
}

/// N for a new name
pub(super) fn new_n(name: &str) -> String {
    let (words, brackets) = split_brackets(name);
    let mut parts = split_name(&words);
    parts[GIVEN].extend(brackets);
    parts.map(|p| p.iter().map(|w| clean(w)).collect::<Vec<_>>().join(" ")).join(";")
}

/// A word or a bracketed span of N as it is written
struct Slot {
    /// What is before it: a space, or the comma of a list
    sep: String,
    raw: String,
    key: String,
    bracket: bool,
    /// The old or the new name has it: `new` is what it becomes, nothing
    /// when it goes. The others the person never saw, they stay
    shown: bool,
    new: Vec<String>,
}

#[derive(Default)]
struct Part {
    slots: Vec<Slot>,
    /// New words before and after the slots
    front: Vec<String>,
    back: Vec<String>,
    /// What is after the last word
    tail: String,
}

impl Part {
    fn new(raw: &str) -> Part {
        // each word with what is before it; the last one is the empty tail
        let mut words = vec![(String::new(), String::new())];
        let mut it = raw.chars();
        while let Some(c) = it.next() {
            let mut piece = String::from(c);
            let mut between = c == ',' || c.is_whitespace();
            if c == '\\' {
                let next = it.next();
                piece.extend(next);
                between = matches!(next, Some('n' | 'N'));
            }
            if between && !words.last().unwrap().1.is_empty() {
                words.push(Default::default());
            }
            let (sep, word) = words.last_mut().unwrap();
            if between { sep } else { word }.push_str(&piece);
        }
        let tail = if words.last().unwrap().1.is_empty() { words.pop().unwrap().0 } else { String::new() };
        let texts: Vec<String> = words.iter().map(|(_, w)| unescape(w)).collect();
        let slot = |(r, bracket): (Range<usize>, bool)| {
            let raw = words[r.start].1.clone() + &words[r.start + 1..r.end].iter().map(|(sep, w)| format!("{sep}{w}")).collect::<String>();
            let text = unescape(&raw).split_whitespace().collect::<Vec<_>>().join(" ");
            Slot { sep: words[r.start].0.clone(), raw, key: key(&text), bracket, shown: false, new: vec![] }
        };
        let slots = units(&texts.iter().map(|t| t.as_str()).collect::<Vec<_>>()).into_iter().map(slot).collect();
        Part { slots, tail, ..Default::default() }
    }

    fn words(&self) -> impl Iterator<Item = &Slot> {
        self.slots.iter().filter(|s| !s.bracket)
    }

    /// It has words, and the person saw none of them
    fn hidden(&self) -> bool {
        self.words().next().is_some() && self.words().all(|s| !s.shown)
    }

    /// Puts words where one went, else before what is there
    fn put(&mut self, words: &[String]) {
        let gone = self.slots.iter_mut().find(|s| !s.bracket && s.shown && s.new.is_empty());
        gone.map_or(&mut self.front, |s| &mut s.new).extend(words.iter().map(|w| clean(w)));
    }

    fn text(&self) -> String {
        let start = self.slots.first().map_or("", |s| s.sep.as_str());
        let mut out = String::new();
        let mut put = |sep: &str, w: &str| {
            out.push_str(if out.is_empty() { start } else if sep.is_empty() { " " } else { sep });
            out.push_str(w);
        };
        self.front.iter().for_each(|w| put("", w));
        for s in &self.slots {
            if !s.shown {
                put(&s.sep, &s.raw);
            }
            s.new.iter().enumerate().for_each(|(i, w)| put(if i == 0 { &s.sep } else { "" }, w));
        }
        self.back.iter().for_each(|w| put("", w));
        if !out.is_empty() || self.slots.is_empty() {
            out.push_str(&self.tail);
        }
        out
    }
}

/// A word of the old name
struct Old {
    text: String,
    key: String,
    /// Its part of N and its slot there
    at: Option<(usize, usize)>,
    /// The slot has another word, the given name this one stands for: Bob
    /// for Robert
    nick: bool,
}

impl Old {
    fn in_title(&self) -> bool {
        self.at.is_some_and(|(p, _)| p >= PREFIX)
    }

    /// A title says nothing about whose name it is
    fn names(&self) -> bool {
        !self.in_title() && !is_prefix(&self.text) && !is_suffix(&self.text)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Place {
    /// Not known yet
    Open,
    In(usize, usize),
    /// Only FN has it, as it had the word before it
    Nowhere,
    /// A title that N does not get
    Dropped,
}

/// A word of the new name
struct New {
    text: String,
    key: String,
    /// The old word it is, or takes the place of
    from: Option<usize>,
    at: Place,
}

impl New {
    fn is_added(&self) -> bool {
        self.from.is_none() && self.at == Place::Open
    }
}

/// The value `n` of an N when the name changes from `old` to `new`
pub(super) fn change_n(n: &str, old: &str, new: &str) -> String {
    let ((old_words, old_brackets), (new_words, new_brackets)) = (split_brackets(old), split_brackets(new));
    if [&old_words, &old_brackets, &new_words, &new_brackets].iter().any(|w| w.len() > MOST) {
        return n.to_string();
    }
    let raw = split_unescaped(n, ';');
    let mut parts: Vec<Part> = raw.iter().take(5).map(|r| Part::new(r)).collect();
    parts.resize_with(5, Part::default);
    let written_new = || [vec![new_n(new)], raw.iter().skip(5).cloned().collect()].concat().join(";");

    let mut was = find_old(&mut parts, old_words, false);
    let mut was_brackets = find_old(&mut parts, old_brackets, true);
    let (mut now, gaps) = match_words(&was, new_words);
    let (mut now_brackets, _) = match_words(&was_brackets, new_brackets);

    let tight = |s: &str| s.split_whitespace().collect::<String>().to_lowercase();
    if tight(old) == tight(new) {
        // a word that was split or joined has no new one: it stays
        for s in parts.iter_mut().flat_map(|p| &mut p.slots) {
            s.shown = false;
        }
        write(&mut parts, &was, &mut now);
        write(&mut parts, &was_brackets, &mut now_brackets);
        return join_n(&parts, &raw);
    }

    let mut slots = parts.iter().flat_map(|p| &p.slots).peekable();
    if slots.peek().is_some() && slots.all(|s| s.bracket) {
        return written_new();
    }
    if was.iter().any(|o| o.names() && o.at.is_some()) {
        if !now.iter().any(|w| w.from.is_some_and(|i| was[i].names())) {
            return written_new();
        }
        // "John Smith III (work)": the last word is not the end
        let end = now.last().is_some_and(|w| new.trim_end().ends_with(&w.text));
        change_words(&mut parts, &mut was, &mut now, gaps, end);
    } else {
        match change_joined(&mut parts, &was, &now) {
            Some(true) => {}
            Some(false) => return written_new(),
            None => return n.to_string(),
        }
    }
    change_brackets(&mut parts, &mut was_brackets, &mut now_brackets);
    join_n(&parts, &raw)
}

fn join_n(parts: &[Part], raw: &[String]) -> String {
    let mut out: Vec<String> = parts.iter().map(|p| p.text()).collect();
    // an N can have fewer parts than five, and newer ones have more
    while out.len() > raw.len() && out.last().is_some_and(|t| t.is_empty()) {
        out.pop();
    }
    out.extend(raw.iter().skip(5).cloned());
    out.join(";")
}

/// Finds the old words, or brackets, in N: whole parts first, the longest
/// before the others ("Luca De Luca"), then what is left one by one
fn find_old(parts: &mut [Part], texts: Vec<String>, bracket: bool) -> Vec<Old> {
    let mut was: Vec<Old> = texts.into_iter().map(|text| Old { key: key(&text), text, at: None, nick: false }).collect();
    let of_kind = |part: &Part| (0..part.slots.len()).filter(|&k| part.slots[k].bracket == bracket).collect::<Vec<_>>();
    let mut order: Vec<(usize, Vec<usize>)> = ORDER.into_iter().map(|p| (p, of_kind(&parts[p]))).filter(|(_, ks)| !ks.is_empty()).collect();
    order.sort_by_key(|(_, ks)| std::cmp::Reverse(ks.len()));
    for whole in [true, false] {
        for (p, ks) in &order {
            let slots = &mut parts[*p].slots;
            for run in ks.chunks(if whole { ks.len() } else { 1 }) {
                if slots[run[0]].shown {
                    continue;
                }
                let spot = was.windows(run.len()).position(|w| w.iter().zip(run).all(|(o, &k)| o.at.is_none() && o.key == slots[k].key));
                for (i, &k) in run.iter().enumerate().take_while(|_| spot.is_some()) {
                    slots[k].shown = true;
                    was[spot.unwrap() + i].at = Some((*p, k));
                }
            }
        }
    }
    was
}

/// Ranges of old and of new words between two words that stay
type Gaps = Vec<(Range<usize>, Range<usize>)>;

/// Gives each new word the old word it is: those in the same order first,
/// then those that moved. The gaps are between the first
fn match_words(was: &[Old], texts: Vec<String>) -> (Vec<New>, Gaps) {
    let mut now: Vec<New> = texts.into_iter().map(|text| New { key: key(&text), text, from: None, at: Place::Open }).collect();
    let mut common = vec![vec![0u32; now.len() + 1]; was.len() + 1];
    for i in (0..was.len()).rev() {
        for j in (0..now.len()).rev() {
            common[i][j] = if was[i].key == now[j].key { common[i + 1][j + 1] + 1 } else { common[i + 1][j].max(common[i][j + 1]) };
        }
    }
    let mut gaps = Vec::new();
    let (mut i, mut j, mut gap) = (0, 0, (0, 0));
    while i < was.len() && j < now.len() {
        if was[i].key == now[j].key {
            now[j].from = Some(i);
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
    for j in 0..now.len() {
        if now[j].from.is_none() {
            now[j].from = (0..was.len()).find(|&i| was[i].key == now[j].key && is_gone(i, &now));
        }
    }
    (now, gaps)
}

/// No new word is the old word `i`, or has its place
fn is_gone(i: usize, now: &[New]) -> bool {
    now.iter().all(|w| w.from != Some(i))
}

/// A word the person adds can be one that N has and the old name did not
/// show: it is there already
fn claim_hidden(parts: &mut [Part], now: &mut [New], bracket: bool) {
    for w in now.iter_mut().filter(|w| w.is_added()) {
        let slot = ORDER.into_iter().find_map(|p| parts[p].slots.iter().position(|s| !s.shown && s.bracket == bracket && s.key == w.key).map(|k| (p, k)));
        if let Some((p, k)) = slot {
            parts[p].slots[k].shown = true;
            w.at = Place::In(p, k);
        }
    }
}

/// Gives the new words that have an old one its place
fn settle(parts: &mut [Part], was: &[Old], now: &mut [New]) {
    for w in now {
        let Some(i) = w.from else { continue };
        w.at = was[i].at.map_or(Place::Nowhere, |(p, k)| Place::In(p, k));
        if let Some((p, k)) = was[i].at {
            parts[p].slots[k].shown = true;
        }
    }
}

/// Writes the new words in their places. One that did not change stays as N
/// has it, whose capitals can be others
fn write(parts: &mut [Part], was: &[Old], now: &mut [New]) {
    settle(parts, was, now);
    for w in now {
        let Place::In(p, k) = w.at else { continue };
        let slot = &mut parts[p].slots[k];
        let same = match w.from.map(|i| &was[i]) {
            Some(o) if o.nick => o.key == w.key || !is_name(&w.text),
            Some(o) => clean(&o.text) == clean(&w.text),
            None => slot.key == w.key,
        };
        let comma = if w.from.is_some() && slot.raw.ends_with("\\,") { "\\," } else { "" };
        slot.new.push(if same { slot.raw.clone() } else { clean(&w.text) + comma });
    }
}

/// Brackets that changed take the place of those that went, in their order
fn change_brackets(parts: &mut [Part], was: &mut [Old], now: &mut [New]) {
    claim_hidden(parts, now, true);
    for i in 0..was.len() {
        // FN had it twice and N once: the one in N is the one that is left
        if was[i].at.is_some() && is_gone(i, now) {
            if let Some(k) = (0..was.len()).find(|&k| was[k].key == was[i].key && was[k].at.is_none() && !is_gone(k, now)) {
                was[k].at = was[i].at.take();
            }
        }
        if let Some(j) = now.iter().position(|w| w.is_added()).filter(|_| is_gone(i, now)) {
            now[j].from = Some(i);
        }
    }
    write(parts, was, now);
}

/// Changes the words of N when some of the old name is left. `end`: the last
/// word is the end of the name
fn change_words(parts: &mut [Part], was: &mut [Old], now: &mut Vec<New>, gaps: Gaps, end: bool) {
    let texts: Vec<String> = now.iter().map(|w| w.text.clone()).collect();
    let names_end = now.len() - end_suffixes(&texts);
    claim_hidden(parts, now, false);
    let suffixes = (1..now.len()).filter(|&j| is_suffix(&texts[j])).collect();
    place_titles(parts, was, now, suffixes, SUFFIX, if end { names_end } else { texts.len() });
    if split_single(parts, was, now) {
        return;
    }
    place_titles(parts, was, now, (0..start_titles(&texts)).collect(), PREFIX, texts.len());
    find_nickname(parts, was);
    pair_changed(was, now, gaps);
    settle(parts, was, now);
    add_words(parts, now, names_end);
    write(parts, was, now);
}

/// Gives the new titles `js` the places of old ones that went from this part
/// of N. The others are no given or family name either: N gets them only
/// from `add` on, and when it has no other there
fn place_titles(parts: &mut [Part], was: &[Old], now: &mut [New], js: Vec<usize>, part: usize, add: usize) {
    let gone: Vec<usize> = (0..was.len()).filter(|&i| was[i].at.is_some_and(|(p, _)| p == part) && is_gone(i, now)).collect();
    let empty = parts[part].words().count() == gone.len();
    let mut gone = gone.into_iter();
    for j in js {
        if !now[j].is_added() {
            continue;
        }
        now[j].from = gone.next();
        if now[j].from.is_none() {
            now[j].at = Place::Dropped;
            if empty && j >= add {
                parts[part].back.push(clean(&now[j].text));
            }
        }
    }
}

/// When one part has all of the old name, it does not say which word is the
/// family name: with a new word the name is split again. False: it is not so
fn split_single(parts: &mut [Part], was: &[Old], now: &mut Vec<New>) -> bool {
    let filled = parts[..PREFIX].iter().filter(|p| p.words().next().is_some()).count();
    if filled != 1 || was.iter().any(|o| o.at.is_none()) {
        return false;
    }
    let is_free = |w: &New| w.at == Place::Open && !w.from.is_some_and(|i| was[i].in_title());
    let split = split_name(&now.iter().filter(|w| is_free(w)).map(|w| w.text.clone()).collect::<Vec<_>>());
    if !now.iter().any(|w| w.is_added()) || split[FAMILY].is_empty() || split[GIVEN].is_empty() {
        return false;
    }
    now.retain(|w| !is_free(w));
    write(parts, was, now);
    parts.iter_mut().zip(&split).filter(|(_, words)| !words.is_empty()).for_each(|(part, words)| part.put(words));
    true
}

/// Finds the word that stands for a given name the old name did not show:
/// "Bob Smith" for Smith;Robert. Only the one word before the family name
/// does so for sure
fn find_nickname(parts: &[Part], was: &mut [Old]) {
    let family = was.iter().position(|o| o.at.is_some_and(|(p, _)| p == FAMILY)).unwrap_or(0);
    let mut before = was[..family].iter_mut().filter(|o| o.at.is_none() && is_name(&o.text));
    if let (true, Some(o), None) = (parts[GIVEN].hidden(), before.next(), before.next()) {
        // a second given name is as good as a middle one: it stays
        o.at = parts[GIVEN].slots.iter().position(|s| !s.bracket && is_name(&unescape(&s.raw))).map(|k| (GIVEN, k));
        o.nick = true;
    }
}

/// In each gap the new words take the places of the old ones, the first of
/// the first and the last of the last
fn pair_changed(was: &[Old], now: &mut [New], gaps: Gaps) {
    for (olds, news) in gaps {
        let mut olds: Vec<usize> = olds.filter(|&i| is_gone(i, now)).collect();
        let news: Vec<usize> = news.filter(|&j| now[j].is_added()).collect();
        let (Some(&first), Some(&last)) = (news.first(), news.last()) else { continue };
        // a title only becomes a title: "Dott." to "Ing.", not to "Anna"
        let dots = |i: usize, j: usize| was[i].text.ends_with('.') && now[j].text.ends_with('.');
        olds.retain(|&i| match was[i].at {
            Some((PREFIX, _)) => dots(i, first),
            Some((SUFFIX, _)) => dots(i, last),
            _ => true,
        });
        // too many: first those go that are not the given or family name
        let rank = |i: usize| was[i].at.map_or(0, |(p, _)| [3, 3, 2, 1, 1][p]);
        while olds.len() > news.len() {
            let low = (0..olds.len()).min_by_key(|&k| rank(olds[k])).filter(|&k| rank(olds[k]) < 3);
            olds.remove(low.unwrap_or(if news.len() > 1 { olds.len() - 2 } else { 0 }));
        }
        for (k, &i) in olds.iter().enumerate() {
            let end = k > 0 && k == olds.len() - 1;
            now[if end { last } else { news[k] }].from = Some(i);
        }
    }
}

/// An added word goes with the one before it or the one after it, rather
/// not with a title. N does not get it when it has neither, or when the word
/// can be the given or family name that FN did not show
fn add_words(parts: &[Part], now: &mut [New], names_end: usize) {
    for j in 0..now.len() {
        if now[j].at != Place::Open {
            continue;
        }
        let known = |w: &&New| !matches!(w.at, Place::Open | Place::Dropped);
        let near = [now[..j].iter().rev().find(known), now[j..].iter().find(known)];
        let near = near.into_iter().flatten().map(|w| w.at);
        let place = near.filter(|at| matches!(at, Place::In(..))).min_by_key(|at| matches!(at, Place::In(PREFIX | SUFFIX, _)));
        let unclear = parts[FAMILY].hidden() && j + 1 == names_end || parts[GIVEN].hidden() && matches!(place, Some(Place::In(FAMILY, _)));
        now[j].at = place.filter(|_| !unclear).unwrap_or(Place::Nowhere);
    }
}

/// "山田太郎" is family and given name without a space, in one order or the
/// other: the one that is still there stays. False: neither is, it is a new
/// name. None: the old name is no such name
fn change_joined(parts: &mut [Part], was: &[Old], now: &[New]) -> Option<bool> {
    let text = |p: usize| parts[p].words().map(|s| unescape(&s.raw)).collect::<String>();
    let (family, given) = (text(FAMILY), text(GIVEN));
    let both = [format!("{family}{given}"), format!("{given}{family}")];
    let [old] = was else { return None };
    let old = both.iter().position(|b| *b == old.text).filter(|_| !family.is_empty() && !given.is_empty())?;
    let new = now.iter().map(|w| w.text.as_str()).collect::<Vec<_>>();
    // only a space more, or the other order: the parts are the same
    if both.contains(&new.concat()) {
        return Some(true);
    }
    let new = new.join(" ");
    let [first, last] = if old == 0 { [(FAMILY, &family), (GIVEN, &given)] } else { [(GIVEN, &given), (FAMILY, &family)] };
    let (part, rest) = match (new.strip_prefix(first.1.as_str()), new.strip_suffix(last.1.as_str())) {
        (Some(rest), None) => (last.0, rest),
        (None, Some(rest)) => (first.0, rest),
        _ => return Some(false),
    };
    parts[part].slots.iter_mut().filter(|s| !s.bracket).for_each(|s| s.shown = true);
    parts[part].put(&rest.split_whitespace().map(String::from).collect::<Vec<_>>());
    Some(true)
}
