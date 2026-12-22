//! What critics are quoted as saying, from the sentences of an album's article
//! that are about its reception:
//!
//! ```text
//! Alexis Petridis of ''[[The Guardian]]'' called it "the defining sound of
//! rock's post-Britpop shift".<ref name="Petridis"/>
//! ```
//!
//! A quotation is given to a review only where the sentence names its
//! publication and critic, and cites the review and not something else by them.
//! People quote records, musicians and lists too, so what cannot be told is
//! left out.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use super::wikitext::{self, Template};
use super::{bare, excerpt, holds, plain, words};
use crate::model::Review;

/// Fewer words than this say too little by themselves.
const MIN_WORDS: usize = 4;
/// A longer quotation is cut, in characters.
const EXCERPT: usize = 280;
/// How the words begin that name a section in which critics give their opinion
/// of a record.
const RECEPTION: [&str; 8] = [
    "apprais",
    "assessment",
    "critic",
    "legacy",
    "recept",
    "response",
    "retrospect",
    "review",
];
/// Templates that show something beside the text, or nothing.
const ASIDES: [&str; 4] = ["clear", "efn", "refn", "rp"];
/// Citations by author and year.
pub const SHORT: [&str; 4] = ["harv", "harvnb", "sfn", "sfnp"];

/// What identifies the thing cited. Two citations with one of these in common
/// are of the same thing.
pub type Keys = HashSet<String>;

/// Stands for markup that cannot be read.
const UNREADABLE: char = '\u{E000}';
/// Stands for an apostrophe while two of them still mean italics.
const APOSTROPHE: char = '\u{E001}';
/// Stands for the first citation in an article, the next for the second.
const FIRST: u32 = 0xF0000;

fn is_cited(c: char) -> bool {
    ('\u{F0000}'..='\u{FFFFD}').contains(&c)
}

/// Puts what critics are quoted as saying in `source` in those of their
/// `reviews` that have no words.
pub fn give(reviews: &mut [(Review, Keys)], source: &str, citations: &HashMap<String, String>) {
    let (prose, cited) = prose(source, citations);
    let mut around: Vec<(usize, bool)> = Vec::new();
    for line in prose.lines().map(str::trim) {
        if let Some((level, heading)) = wikitext::heading(line) {
            around.retain(|(outer, _)| *outer < level);
            let heading = heading.to_lowercase();
            let begins = |word: &str| RECEPTION.iter().any(|start| word.starts_with(start));
            around.push((level, words(&heading).any(begins)));
        } else if around.iter().any(|(_, reception)| *reception)
            // Tables and lists are not sentences.
            && !line.starts_with(['|', '!', '{', '*', '#', ':', ';'])
        {
            paragraph(reviews, &plain(line), &cited);
        }
    }
}

fn paragraph(reviews: &mut [(Review, Keys)], text: &str, cited: &[Keys]) {
    let Some(quotations) = quotations(text) else {
        return;
    };
    for sentence in sentences(text, &quotations) {
        let within: Vec<_> = quotations
            .iter()
            .filter(|q| sentence.contains(&q.start))
            .cloned()
            .collect();
        let said = outside(text, &sentence, &within);
        let named: Vec<usize> = (0..reviews.len())
            .filter(|i| names(&said, &reviews[*i].0.publication))
            .collect();
        let Some(first) = named.first() else { continue };
        let publication = reviews[*first].0.publication.clone();
        for q in &within {
            let quote = &text[q.clone()];
            let n = quote.split_whitespace().count();
            if n < 4 {
                continue;
            }
            let after = citations_after(text, q, &sentence);
            let keys: Vec<&Keys> = after
                .iter()
                .filter_map(|c| cited.get((*c as u32 - FIRST) as usize))
                .collect();
            let mut why = Vec::new();
            if named
                .iter()
                .any(|i| reviews[*i].0.publication != publication)
            {
                why.push("TWO".to_string());
            }
            let hit: Vec<usize> = named
                .iter()
                .copied()
                .filter(|i| keys.iter().any(|k| !k.is_disjoint(&reviews[*i].1)))
                .collect();
            if hit.is_empty() {
                why.push(
                    if keys.is_empty() {
                        "NOCITE"
                    } else {
                        "OTHERCITE"
                    }
                    .to_string(),
                );
            }
            for i in if hit.is_empty() { &named } else { &hit } {
                match reviews[*i].0.author.as_deref().and_then(surname) {
                    Some(s) if !holds(&said, s) => why.push(format!("NOTBY {s}")),
                    None => why.push("anon".into()),
                    Some(s) => why.push(format!("by {s}")),
                }
            }
            if title(quote) {
                why.push("TITLE".into());
            }
            println!(
                "[{publication}] {n}w {why:?}\n      {}",
                text[sentence.clone()].replace(is_cited, "°")
            );
            println!("      >> {quote}");
        }
    }
}

/// The citations straight after a quotation, or failing any the ones next
/// before it, in its sentence.
fn citations_after(text: &str, q: &Range<usize>, sentence: &Range<usize>) -> Vec<char> {
    let group = |text: &str| -> Vec<char> {
        text.chars()
            .skip_while(|c| !is_cited(*c))
            .take_while(|c| is_cited(*c))
            .collect()
    };
    let after = group(&text[q.end..sentence.end]);
    if after.is_empty() {
        let before: String = text[sentence.start..q.start].chars().rev().collect();
        return group(&before);
    }
    after
}

/// Where the words inside each pair of quotation marks are, or nothing if the
/// marks do not pair up: an inch mark or a slip would turn everything after it
/// inside out.
fn quotations(text: &str) -> Option<Vec<Range<usize>>> {
    let marks: Vec<usize> = text.match_indices('"').map(|(at, _)| at).collect();
    let (pairs, []) = marks.as_chunks::<2>() else {
        return None;
    };
    let mut quotations = Vec::with_capacity(pairs.len());
    for [open, close] in pairs {
        let before = text[..*open].chars().next_back();
        let after = text[close + 1..].chars().next();
        if [before, after]
            .into_iter()
            .flatten()
            .any(char::is_alphanumeric)
        {
            return None;
        }
        quotations.push(open + 1..*close);
    }
    Some(quotations)
}

/// The sentences of a paragraph, each with the citations after it.
fn sentences(text: &str, quotations: &[Range<usize>]) -> Vec<Range<usize>> {
    let mut sentences = Vec::new();
    let mut start = 0;
    for (at, _) in text.match_indices(['.', '!', '?']) {
        let rest = &text[at + 1..];
        let closed = rest.trim_start_matches(|c: char| is_cited(c) || "\"')]".contains(c));
        let end = text.len() - closed.len();
        // Inside a quotation that goes on after this.
        let inside = quotations.iter().any(|q| q.contains(&at) && end <= q.end);
        let next = closed
            .trim_start()
            .trim_start_matches(['"', '\'', '[', '(']);
        let begins = closed.starts_with(char::is_whitespace)
            && next.starts_with(|c: char| c.is_uppercase() || c.is_ascii_digit());
        if at >= start && !inside && begins && !abbreviated(&text[start..at]) {
            sentences.push(start..end);
            start = end;
        }
    }
    sentences.push(start..text.len());
    sentences
}

/// Whether a full stop after this belongs to its last word: "St. Anger",
/// "R. Kelly".
fn abbreviated(text: &str) -> bool {
    let last = text
        .rsplit(|c: char| c.is_whitespace() || c == '.')
        .next()
        .unwrap_or_default();
    let mut chars = last.chars();
    let initial = chars.next().is_some_and(char::is_uppercase) && chars.next().is_none();
    initial || ["Dr", "Jr", "Mr", "Mrs", "Ms", "Sr", "St", "feat", "vs"].contains(&last)
}

/// A sentence without what it quotes.
fn outside(text: &str, sentence: &Range<usize>, quotations: &[Range<usize>]) -> String {
    let mut out = String::new();
    let mut from = sentence.start;
    for q in quotations {
        out.push_str(&text[from..q.start]);
        from = q.end;
    }
    out.push_str(&text[from..sentence.end.max(from)]);
    out
}

/// Whether a text names a publication, and not another whose name has the
/// first's in it: *Rolling Stone* is not *The Rolling Stone Album Guide*, nor
/// *The Times* the *Los Angeles Times*.
fn names(text: &str, publication: &str) -> bool {
    let name = bare(publication);
    let name = name.strip_prefix("The ").unwrap_or(name);
    let capital = |word: &str| word.starts_with(char::is_uppercase);
    !name.is_empty()
        && text.match_indices(name).any(|(at, _)| {
            let (before, after) = (&text[..at], &text[at + name.len()..]);
            let joined = before.ends_with(|c: char| c.is_alphanumeric() || c == '-')
                || after.starts_with(|c: char| c.is_alphanumeric() || c == '-');
            let longer = after.strip_prefix(' ').is_some_and(capital)
                || before.strip_suffix(' ').is_some_and(|before| {
                    // The first word of a sentence has a capital anyway.
                    before
                        .rsplit_once(' ')
                        .is_some_and(|(_, word)| capital(word) && word != "The")
                });
            !joined && !longer
        })
}

fn surname(author: &str) -> Option<&str> {
    author
        .split_whitespace()
        .rfind(|word| !["Jr", "Jr.", "Sr", "Sr.", "II", "III"].contains(word))
}

/// Whether most of the words that carry meaning have a capital, as in a title.
fn title(quotation: &str) -> bool {
    let (capitals, others): (Vec<_>, Vec<_>) = words(quotation)
        .filter(|word| word.chars().count() > 3)
        .partition(|word| word.starts_with(char::is_uppercase));
    capitals.len() >= others.len()
}

/// The text of an article with each citation as one character, and what each
/// of them cites.
fn prose(source: &str, citations: &HashMap<String, String>) -> (String, Vec<Keys>) {
    let mut cited = Vec::new();
    let mut out = String::with_capacity(source.len());
    let mut rest = source;
    for r in wikitext::refs(source) {
        if let Some((before, after)) = rest.split_once(r.whole) {
            out.push_str(before);
            cite(&mut out, &mut cited, wikitext::keys(&r, citations));
            rest = after;
        }
    }
    out.push_str(rest);
    let shown = shown(&out, &mut cited);
    let text = linked(&shown)
        .replace("'''", "")
        .replace("''", "")
        .replace(APOSTROPHE, "'")
        .replace(['“', '”'], "\"");
    (text, cited)
}

fn cite(out: &mut String, cited: &mut Vec<Keys>, keys: Keys) {
    let mark = u32::try_from(cited.len())
        .ok()
        .and_then(|n| char::from_u32(FIRST + n));
    out.push(mark.filter(|c| is_cited(*c)).unwrap_or(UNREADABLE));
    cited.push(keys);
}

/// `markup` with its templates as what they show.
fn shown(markup: &str, cited: &mut Vec<Keys>) -> String {
    let mut out = String::with_capacity(markup.len());
    let mut rest = markup;
    while let Some(at) = rest.find("{{") {
        out.push_str(&rest[..at]);
        let inner = &rest[at + 2..];
        let Some(end) = wikitext::closing(inner) else {
            out.push(UNREADABLE);
            return out;
        };
        if let Some(template) = wikitext::templates(&rest[at..at + end + 4]).next() {
            template_shown(&template, &mut out, cited);
        }
        rest = &inner[end + 2..];
    }
    out.push_str(rest);
    out
}

fn template_shown(template: &Template, out: &mut String, cited: &mut Vec<Keys>) {
    let name = template.name.as_str();
    match name {
        "'" | "'-" | "-'" => out.push(APOSTROPHE),
        "'s" => out.extend([APOSTROPHE, 's']),
        "' \"" | "'\"" => out.extend([APOSTROPHE, '"']),
        "\" '" | "\"'" => out.extend(['"', APOSTROPHE]),
        "nbsp" | "spaces" | "space" | "narrow no-break space" => out.push(' '),
        "snd" | "spnd" | "spaced ndash" => out.push_str(" – "),
        "ndash" | "en dash" => out.push('–'),
        "mdash" | "em dash" => out.push('—'),
        "sic" | "em" | "nowrap" => {
            let inner = shown(template.get("1").unwrap_or_default(), cited);
            out.push_str(&inner);
        }
        "r" => {
            let name = template.get("1").unwrap_or_default();
            cite(out, cited, Keys::from([format!("name:{name}")]));
        }
        _ if SHORT.contains(&name) => cite(out, cited, Keys::from([wikitext::short(template)])),
        _ if ASIDES.contains(&name) => {}
        _ => out.push(UNREADABLE),
    }
}

/// `markup` with its links as what they show, less pictures and their captions.
fn linked(markup: &str) -> String {
    let mut out = String::with_capacity(markup.len());
    let mut rest = markup;
    while let Some(at) = rest.find("[[") {
        out.push_str(&rest[..at]);
        let inner = &rest[at + 2..];
        let mut depth = 1;
        let end = inner.match_indices(['[', ']']).find_map(|(i, mark)| {
            let twice = inner[i..].starts_with(&mark.repeat(2));
            let _ = twice;
            depth += if mark == "[" { 1 } else { -1 };
            (depth == -1).then_some(i)
        });
        let Some(end) = end else {
            out.push(UNREADABLE);
            return out;
        };
        let link = &inner[..end - 1];
        let target = link.trim_start_matches(':').to_lowercase();
        if !target.starts_with("file:") && !target.starts_with("image:") {
            out.push_str(link.rsplit('|').next().unwrap_or(link));
        }
        rest = &inner[end + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn dump() {
        for f in ["markup.json", "markup2.json"] {
            let path = format!("{}/{f}", std::env::var("ALBUMS").expect("ALBUMS"));
            let all: std::collections::BTreeMap<String, String> =
                serde_json::from_str(&std::fs::read_to_string(path).expect("file")).expect("json");
            for (title, source) in all {
                println!("===== {title}");
                super::wikitext::reviews(&source, "https://en.wikipedia.org/wiki/X");
            }
        }
    }
}
