//! What critics are quoted as saying, from the sentences of an album's article
//! that are about its reception:
//!
//! ```text
//! Alexis Petridis of ''[[The Guardian]]'' called it "the defining sound of
//! rock's post-Britpop shift".<ref name="Petridis"/>
//! ```
//!
//! A quotation is given to a review only where the sentence names its
//! publication and nobody else who could have said it, and everything cited
//! after it is that review. The words of one critic given to another are worse
//! than none, so no attempt is made to read a sentence about two of them. People
//! quote records, musicians and lists as well, and what cannot be told is left
//! out.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use super::wikitext::{self, Template};
use super::{bare, excerpt, holds, words};
use crate::model::Review;

/// Fewer words than this say too little by themselves.
const MIN_WORDS: usize = 5;
/// A longer quotation is cut, in characters.
const EXCERPT: usize = 280;
/// How the words begin that name a section in which critics give their opinion
/// of a record.
const RECEPTION: [&str; 11] = [
    "apprais",
    "assess",
    "critic",
    "legacy",
    "reapprais",
    "reassess",
    "reevaluat",
    "recept",
    "response",
    "retrospect",
    "review",
];
/// Templates that show something beside the text, or nothing.
const ASIDES: [&str; 4] = ["clear", "efn", "refn", "rp"];
/// Citations by author and year.
pub const SHORT: [&str; 4] = ["harv", "harvnb", "sfn", "sfnp"];

/// Words that turn a quotation after them into what the critic did not find,
/// and how such words begin.
const DENIALS: [&str; 16] = [
    "barely", "cannot", "hardly", "instead", "mistake", "neither", "never", "no", "none", "nor",
    "not", "rarely", "rather", "seldom", "unlike", "without",
];
const DENYING: [&str; 5] = ["absen", "avoid", "eschew", "fail", "lack"];

/// Words that make a record another than the one reviewed, and for a record.
const OTHERS: [&str; 8] = [
    "debut",
    "earlier",
    "first",
    "last",
    "preceding",
    "previous",
    "prior",
    "second",
];
const RECORDS: [&str; 9] = [
    "album", "albums", "effort", "lp", "record", "records", "release", "releases", "work",
];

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

/// Whether a character has no meaning of its own, so that it can have one here.
fn is_private(c: char) -> bool {
    is_cited(c) || ('\u{E000}'..='\u{F8FF}').contains(&c)
}

/// Puts what critics are quoted as saying in `source` in those of their
/// `reviews` that have no words. `works` are the publications that the article
/// cites, whether they reviewed the record or not.
pub fn give(
    reviews: &mut [(Review, Keys)],
    source: &str,
    defined: &HashMap<String, String>,
    works: &HashSet<String>,
) {
    let (prose, cited) = prose(source, defined);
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
            let text = decoded(&untagged(line)).replace(['“', '”'], "\"");
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            paragraph(reviews, &text, &cited, works);
        }
    }
}

fn paragraph(
    reviews: &mut [(Review, Keys)],
    text: &str,
    cited: &[Vec<Keys>],
    works: &HashSet<String>,
) {
    let Some(quotations) = quotations(text) else {
        return;
    };
    for range in sentences(text, &quotations) {
        let sentence = Sentence {
            text,
            quotations: quotations
                .iter()
                .filter(|q| range.contains(&q.start))
                .cloned()
                .collect(),
            said: unquoted(&text[range.clone()]),
            range,
            cited,
        };
        for i in 0..reviews.len() {
            if reviews[i].0.excerpt.is_some() || !sentence.is_about(reviews, i, works) {
                continue;
            }
            let longest = sentence
                .quotations
                .iter()
                .filter(|q| sentence.quotes(q, reviews, i))
                .filter(|q| opinion(sentence.before(q), &text[(*q).clone()]))
                .map(|q| text[q.clone()].replace(is_cited, ""))
                .max_by_key(String::len);
            reviews[i].0.excerpt = longest.map(|quotation| {
                excerpt(quotation.trim_end_matches([' ', ',', ';', ':']), EXCERPT)
            });
        }
    }
}

struct Sentence<'a> {
    /// The paragraph it is in.
    text: &'a str,
    range: Range<usize>,
    quotations: Vec<Range<usize>>,
    /// What it says itself, without what it quotes.
    said: String,
    /// What each citation in the article is of. One can be of several things.
    cited: &'a [Vec<Keys>],
}

impl Sentence<'_> {
    /// Whether this names the publication of the `i`th of the reviews, and no
    /// other publication or critic.
    fn is_about(&self, reviews: &[(Review, Keys)], i: usize, works: &HashSet<String>) -> bool {
        let review = &reviews[i].0;
        let own = known_as(&review.publication);
        if !names(&self.said, own) {
            return false;
        }
        let author = review.author.as_deref().unwrap_or_default();
        // *The Times* is no other in the name of the *Los Angeles Times*.
        let rest = self.said.replace(own, "").replace(author, "");
        let is_named = |name: &str| {
            let within = own.contains(name) || author.contains(name);
            mentions(if within { &rest } else { &self.said }, name)
        };
        let publications = reviews
            .iter()
            .map(|(review, _)| review.publication.as_str())
            .chain(works.iter().map(String::as_str))
            .map(loosely)
            .filter(|name| *name != loosely(own));
        let critics = reviews
            .iter()
            .filter_map(|(review, _)| surname(review.author.as_deref()?))
            .filter(|name| Some(*name) != surname(author));
        !publications.chain(critics).any(is_named)
    }

    /// Whether everything cited for a quotation in this is the `i`th of the
    /// reviews.
    fn quotes(&self, q: &Range<usize>, reviews: &[(Review, Keys)], i: usize) -> bool {
        let (review, keys) = &reviews[i];
        let publication = known_as(&review.publication);
        let (at, marks) = citations(self.text, q.start);
        let cited = || {
            marks
                .iter()
                .filter_map(|mark| self.cited.get(*mark))
                .flatten()
        };
        // Nothing tells one review by a publication from its other.
        let twice = reviews.iter().enumerate().any(|(other, (review, keys))| {
            other != i
                && known_as(&review.publication) == publication
                && cited().any(|cited| !cited.is_disjoint(keys))
        });
        let critic = review.author.as_deref().and_then(surname);
        let before = unquoted(self.before(q));
        let led = names(&before, publication) || critic.is_some_and(|name| holds(&before, name));
        cited().next().is_some()
            && cited().all(|cited| !cited.is_disjoint(keys))
            && !twice
            // The citation of a later sentence needs more to go on.
            && (at < self.range.end || critic.is_none_or(|name| holds(&self.said, name)))
            // Nobody known is named before the first of several quotations.
            && (led || self.quotations.len() == 1)
    }

    /// What comes before the marks around a quotation.
    fn before(&self, q: &Range<usize>) -> &str {
        &self.text[self.range.start..q.start - 1]
    }
}

/// The first citations from the start of a quotation, which may come sentences
/// later, and where they are. One that is doubted cites nothing.
fn citations(text: &str, start: usize) -> (usize, Vec<usize>) {
    let mark = |c: char| is_cited(c) || c == UNREADABLE;
    let at = text[start..].find(mark).map_or(text.len(), |i| start + i);
    let marks = text[at..].chars().take_while(|c| mark(*c));
    let marks: Option<Vec<usize>> = marks
        .map(|c| is_cited(c).then(|| (c as u32 - FIRST) as usize))
        .collect();
    (at, marks.unwrap_or_default())
}

/// Whether a quotation is what the critic thinks of the record, given what is
/// `before` its marks in the sentence.
fn opinion(before: &str, quotation: &str) -> bool {
    // "Six- to- ten" is one word.
    let counted = quotation
        .split_whitespace()
        .filter(|word| word.contains(char::is_alphanumeric) && !word.ends_with('-'));
    // The end of something that begins outside: "the best 'out of the East Coast
    // in years'".
    let rest = quotation.starts_with("of ") || quotation.starts_with("out of ");
    let unquoted = unquoted(before);
    let clause = unquoted
        .trim_end_matches([' ', ',', ':'])
        .rsplit([',', ';', ':', '—', '–'])
        .next()
        .and_then(|clause| clause.rsplit(" but ").next())
        .unwrap_or_default();
    // "Its list of", "in its flouting of", "the same mistake of": a part of
    // something else that the sentence says.
    let part = clause.ends_with(" of");
    let clause = clause.to_lowercase();
    let denied = ["n't", "n’t", "far from"]
        .iter()
        .any(|said| clause.contains(said))
        || words(&clause).any(|word| {
            DENIALS.contains(&word) || DENYING.iter().any(|start| word.starts_with(start))
        });
    // "Their previous album", "its predecessor".
    let mut told_apart = words(&clause).skip_while(|word| !OTHERS.contains(word));
    let of_another_record = told_apart.any(|word| RECORDS.contains(&word))
        || words(&clause).any(|word| word.starts_with("predecessor"));
    // "Quoted the singer as saying".
    let of_another = words(&unquoted).any(|word| word.starts_with("quot"));
    // After the title of a song it may be of that, and not of the record.
    let of_song = before.split('"').skip(1).step_by(2).any(title);
    counted.count() >= MIN_WORDS
        && !quotation.contains(UNREADABLE)
        && !title(quotation)
        && !rest
        && !part
        && !denied
        && !of_another_record
        && !of_another
        && !of_song
}

/// Where the words inside each pair of quotation marks are, or nothing if the
/// marks do not pair up: an inch mark or a slip would turn everything after it
/// inside out.
pub fn quotations(text: &str) -> Option<Vec<Range<usize>>> {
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

/// The sentences of a paragraph, each with the citations after it and without
/// the space before it.
pub fn sentences(text: &str, quotations: &[Range<usize>]) -> Vec<Range<usize>> {
    let mut sentences = Vec::new();
    let mut start = 0;
    for (at, _) in text.match_indices(['.', '!', '?']) {
        let rest = &text[at + 1..];
        let closed = rest.trim_start_matches(|c: char| is_cited(c) || "\"')]".contains(c));
        let mut end = text.len() - closed.len();
        // A mark that opens a quotation closes no sentence.
        let opens = quotations
            .iter()
            .map(|q| q.start - 1)
            .find(|open| (at + 1..end).contains(open));
        end = opens.unwrap_or(end);
        // Inside a quotation that goes on after this.
        let inside = quotations.iter().any(|q| q.contains(&at) && end <= q.end);
        let spaced = text[end..].trim_start();
        let next = spaced.trim_start_matches(['"', '\'', '[', '(']);
        let begins = (opens.is_some() || text[end..].starts_with(char::is_whitespace))
            && next.starts_with(|c: char| c.is_uppercase() || c.is_ascii_digit());
        // "Kid A." is no initial where a quotation closes after it.
        let closes = end > at + 1;
        if at >= start && !inside && begins && (closes || !abbreviated(&text[start..at])) {
            sentences.push(start..end);
            start = text.len() - spaced.len();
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

/// A text without what it quotes: the parts between marks are by turns outside
/// and inside them.
fn unquoted(text: &str) -> String {
    text.split('"').step_by(2).collect()
}

/// A publication's name less what is only sometimes written: "The", and what
/// tells it from another of the name.
fn known_as(publication: &str) -> &str {
    let name = bare(publication).trim();
    name.strip_prefix("The ").unwrap_or(name)
}

/// A name less all that is often left out of it as well, to find it by.
pub fn loosely(name: &str) -> &str {
    let name = known_as(name.split(':').next().unwrap_or(name));
    let ends = [
        " Magazine",
        " magazine",
        " Media",
        " Online",
        ".co.uk",
        ".com",
        ".net",
        ".org",
    ];
    ends.iter()
        .fold(name, |name, end| name.strip_suffix(end).unwrap_or(name))
}

/// Whether a text has a name in it as whole words, whatever is around them.
fn mentions(text: &str, name: &str) -> bool {
    !name.is_empty()
        && text.match_indices(name).any(|(at, _)| {
            !text[..at].ends_with(char::is_alphanumeric)
                && !text[at + name.len()..].starts_with(char::is_alphanumeric)
        })
}

/// Whether a text names a publication, and not another whose name has the
/// first's in it: *Rolling Stone* is not *The Rolling Stone Album Guide*, nor
/// *The Times* the *Los Angeles Times*.
fn names(text: &str, publication: &str) -> bool {
    let name = known_as(publication);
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
    // "Kent, Nick", and "Sammy Davis, Jr.".
    let name = author.split(',').next()?;
    name.split_whitespace()
        .rfind(|word| !["Jr", "Jr.", "Sr", "Sr.", "II", "III"].contains(word))
}

/// Whether a quotation is the title of a song, a record or a list: most of the
/// words that carry meaning have a capital, and none of the long ones lacks it.
fn title(quotation: &str) -> bool {
    let long = |word: &str| word.chars().count();
    let small = |word: &&str| word.starts_with(char::is_lowercase);
    let (others, capitals): (Vec<_>, Vec<_>) = words(quotation)
        .filter(|word| long(word) > 3)
        .partition(small);
    capitals.len() >= others.len() && others.iter().all(|word| long(word) < 5)
}

/// The text of an article with each citation as one character, and what each
/// of them cites.
fn prose(source: &str, defined: &HashMap<String, String>) -> (String, Vec<Vec<Keys>>) {
    let source = source.replace(is_private, "");
    let mut citing = Citing {
        defined,
        cited: Vec::new(),
    };
    let mut out = String::with_capacity(source.len());
    let mut rest = source.as_str();
    for r in wikitext::refs(&source) {
        if let Some((before, after)) = rest.split_once(r.whole) {
            out.push_str(before);
            out.push(citing.mark(wikitext::keys(&r, defined)));
            rest = after;
        }
    }
    out.push_str(rest);
    let mut text = unstyled(&linked(&citing.shown(&out))).replace(APOSTROPHE, "'");
    // What is left of markup that was not whole.
    for left in ["[[", "]]", "{{", "}}"] {
        text = text.replace(left, &UNREADABLE.to_string());
    }
    (text, citing.cited)
}

/// `markup` without the apostrophes that make it italic or bold. In
/// `''Mojo'''s` the first of three is the word's own.
fn unstyled(markup: &str) -> String {
    let mut out = String::with_capacity(markup.len());
    let (mut italic, mut bold) = (false, false);
    let mut rest = markup;
    while let Some(at) = rest.find(['\'', '\n']) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        if let Some(after) = rest.strip_prefix('\n') {
            // Neither goes on into the next line.
            (italic, bold) = (false, false);
            out.push('\n');
            rest = after;
            continue;
        }
        let after = rest.trim_start_matches('\'');
        let marks = rest.len() - after.len();
        let within =
            out.ends_with(|c: char| !c.is_whitespace()) && after.starts_with(char::is_alphanumeric);
        let own = match marks {
            1 => 1,
            2 => {
                italic = !italic;
                0
            }
            3 if italic && !bold && within => {
                italic = false;
                1
            }
            3 | 4 => {
                bold = !bold;
                marks - 3
            }
            _ => {
                (italic, bold) = (!italic, !bold);
                marks - 5
            }
        };
        out.extend(std::iter::repeat_n('\'', own));
        rest = after;
    }
    out.push_str(rest);
    out
}

/// A line without its tags. One that does more than change how a word looks
/// cannot be read.
fn untagged(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(at) = rest.find('<') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let name = rest.trim_start_matches('/');
        let name = name
            .split(|c: char| !c.is_ascii_alphanumeric())
            .next()
            .unwrap_or_default()
            .to_lowercase();
        if !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
            out.push('<');
            continue;
        }
        match name.as_str() {
            "br" => out.push(' '),
            "b" | "em" | "i" | "nowiki" | "small" | "span" | "strong" => {}
            _ => out.push(UNREADABLE),
        }
        match rest.split_once('>') {
            Some((_, after)) => rest = after,
            None => out.push(UNREADABLE),
        }
    }
    out.push_str(rest);
    out
}

/// A line with its entities as the characters they stand for. One that is not
/// known cannot be read.
fn decoded(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let entity = rest[1..]
            .split_once(';')
            .map(|(name, _)| name)
            .filter(|name| {
                let name = name.strip_prefix('#').unwrap_or(name);
                // `R&B;` has none.
                (2..=10).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric())
            });
        let Some(entity) = entity else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let known = character(entity).filter(|c| !is_private(*c) && !c.is_control());
        out.push(known.unwrap_or(UNREADABLE));
        rest = &rest[entity.len() + 2..];
    }
    out.push_str(rest);
    out
}

fn character(entity: &str) -> Option<char> {
    if let Some(number) = entity.strip_prefix('#') {
        let code = match number.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16),
            None => number.parse(),
        };
        return code.ok().and_then(char::from_u32);
    }
    Some(match entity {
        "amp" => '&',
        "apos" => '\'',
        "emsp" | "ensp" | "hairsp" | "nbsp" | "thinsp" => ' ',
        "gt" => '>',
        "hellip" => '…',
        "ldquo" => '“',
        "lsquo" => '‘',
        "lt" => '<',
        "mdash" => '—',
        "minus" => '−',
        "ndash" => '–',
        "quot" => '"',
        "rdquo" => '”',
        "rsquo" => '’',
        _ => return None,
    })
}

/// Reads templates, some of which cite.
struct Citing<'a> {
    /// What is in each named citation, wherever the article has it.
    defined: &'a HashMap<String, String>,
    cited: Vec<Vec<Keys>>,
}

impl Citing<'_> {
    /// The character that stands for the next citation.
    fn mark(&mut self, keys: Vec<Keys>) -> char {
        let mark = u32::try_from(self.cited.len())
            .ok()
            .and_then(|n| char::from_u32(FIRST + n));
        self.cited.push(keys);
        mark.filter(|c| is_cited(*c)).unwrap_or(UNREADABLE)
    }

    /// `markup` with its templates as what they show.
    fn shown(&mut self, markup: &str) -> String {
        let mut out = String::with_capacity(markup.len());
        let mut rest = markup;
        while let Some(at) = rest.find("{{") {
            out.push_str(&rest[..at]);
            let inner = &rest[at + 2..];
            let Some(end) = wikitext::closing(inner, wikitext::BRACES) else {
                out.push(UNREADABLE);
                return out;
            };
            match wikitext::templates(&rest[at..at + end + 4]).next() {
                Some(template) => self.template(&template, &mut out),
                None => out.push(UNREADABLE),
            }
            rest = &inner[end + 2..];
        }
        out.push_str(rest);
        out
    }

    fn template(&mut self, template: &Template, out: &mut String) {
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
            // `{{sic|compl|imentary}}` is one word, and `{{sic|?}}` a remark.
            "sic" => {
                let word: String = template
                    .unnamed()
                    .filter(|p| !["!", "?"].contains(p))
                    .collect();
                out.push_str(&self.shown(&word));
            }
            "em" | "nowrap" => {
                let words: String = template.unnamed().collect();
                // Words with an equals sign in them are taken for a name.
                if words.is_empty() {
                    out.push(UNREADABLE);
                }
                out.push_str(&self.shown(&words));
            }
            "r" => {
                for name in template.unnamed() {
                    let cited = wikitext::Ref {
                        whole: "",
                        name: Some(name),
                        content: None,
                    };
                    let mark = self.mark(wikitext::keys(&cited, self.defined));
                    out.push(mark);
                }
            }
            _ if SHORT.contains(&name) => {
                let mark = self.mark(vec![Keys::from([wikitext::short(template)])]);
                out.push(mark);
            }
            _ if ASIDES.contains(&name) => {}
            _ => out.push(UNREADABLE),
        }
    }
}

/// `markup` with its links as what they show, less pictures and their captions.
/// The words of a link to another site are kept, but not to be quoted.
fn linked(markup: &str) -> String {
    let mut out = String::with_capacity(markup.len());
    let mut rest = markup;
    while let Some(at) = rest.find('[') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        if let Some(inner) = rest.strip_prefix("[[") {
            let Some(end) = wikitext::closing(inner, wikitext::BRACKETS) else {
                out.push(UNREADABLE);
                return out;
            };
            let link = &inner[..end];
            let target = link.trim_start_matches(':').to_lowercase();
            if !target.starts_with("file:") && !target.starts_with("image:") {
                out.push_str(link.rsplit('|').next().unwrap_or(link));
            }
            rest = &inner[end + 2..];
        } else if ["[http://", "[https://", "[//"]
            .iter()
            .any(|start| rest.starts_with(start))
        {
            out.push(UNREADABLE);
            let address = rest.find([' ', ']', '\n']).unwrap_or(rest.len());
            rest = &rest[address..];
        } else {
            out.push('[');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const REVIEWS: &str = r#"{{Album ratings
| rev1 = ''[[Mojo (magazine)|Mojo]]''
| rev1score = 5/5<ref name="Kent">{{cite magazine|last=Kent|first=Nick|title=Future|date=July 1997}}</ref>
| rev2 = ''[[Rolling Stone]]''
| rev2score = 4/5<ref>{{cite web|url=https://www.stone.example/r/|last=Kemp|first=Mark}}</ref>
| rev3 = ''[[Q (magazine)|Q]]''
| rev3score = 5/5{{sfn|Cavanagh|1997|p=1}}
| rev4 = ''[[Pitchfork (website)|Pitchfork]]''
| rev4score = 8/10<ref name="p1">{{cite web|url=https://p.example/1}}</ref><br>10/10<ref name="p2">{{cite web|url=https://p.example/2}}</ref>
}}
"#;

    /// What each publication is quoted as saying in a section of an article.
    fn quoted_under(heading: &str, prose: &str) -> Vec<(String, String)> {
        let source = format!("{REVIEWS}\n== {heading} ==\n{prose}\n");
        let reviews = wikitext::reviews(&source, "https://en.wikipedia.org/wiki/X");
        let said = |r: Review| Some((r.publication, r.excerpt?));
        reviews.into_iter().filter_map(said).collect()
    }

    fn quoted(prose: &str) -> Vec<(String, String)> {
        quoted_under("Critical reception", prose)
    }

    fn one(publication: &str, quotation: &str) -> Vec<(String, String)> {
        vec![(publication.into(), quotation.into())]
    }

    #[test]
    fn a_critic_is_quoted_whether_for_or_against() {
        assert_eq!(
            quoted(
                r#"[[Nick Kent]] wrote in ''[[Mojo (magazine)|Mojo]]'' that "others may end up selling more".<ref name="Kent"/>"#
            ),
            one("Mojo", "others may end up selling more")
        );
        assert_eq!(
            quoted(
                r#"''Mojo''{{'}}s Nick Kent called it "a dreary, bloodless waste of an hour," and left.<ref name=Kent />"#
            ),
            one("Mojo", "a dreary, bloodless waste of an hour")
        );
    }

    #[test]
    fn a_sentence_with_somebody_else_in_it_is_not_used() {
        let said = "there will never be another like it";
        // What the article cites elsewhere.
        let cited = "It sold.<ref>{{cite web|url=http://nme.example/1|work=NME.com}}</ref>\
            <ref>{{cite magazine|periodical=The Wire|title=A}}</ref>\
            <ref>{{cite book|title=The Rough Guide: Rock|page=1}}</ref>";
        let kent = r#"<ref name="Kent"/>"#;
        let prose = |sentence: &str| quoted(&format!("{cited} {sentence}{kent}"));
        assert_eq!(
            prose(&format!(r#"Nick Kent of ''Mojo'' found it "{said}"."#)),
            one("Mojo", said)
        );
        for sentence in [
            // In the table, before and after.
            r#"Nick Kent of ''Mojo'' found it "as good as it is long", while ''Q'' called it "SAID"."#,
            r#"''Q'' was cool, and Nick Kent of ''Mojo'' found it "SAID"."#,
            r#"''Mojo'' and ''Q'' called it "SAID" and "as good as it is long", respectively."#,
            // Cited elsewhere.
            r#"John Harris of ''NME'' called it "SAID", and Nick Kent of ''Mojo'' agreed."#,
            r#"Nick Kent of ''Mojo'' called it "SAID", as had the June ''NME''."#,
            r#"Nick Kent of ''Mojo'' called it "SAID", "SAID" to ''The Wire''."#,
            r#"Nick Kent of ''Mojo'' called it "SAID", unlike the ''Rough Guide''."#,
            // The critic of another review.
            r#"Nick Kent of ''Mojo'' liked it, but Kemp thought "SAID"."#,
        ] {
            assert_eq!(prose(&sentence.replace("SAID", said)), [], "{sentence}");
        }
    }

    #[test]
    fn a_name_in_the_publications_own_is_nobody_else() {
        let source = r#"{{Album ratings
| rev1 = ''[[Los Angeles Times]]''
| rev1score = 5/5<ref name="a">{{cite web|url=http://la.example/1|last=Hilburn|first=Dave Thomas}}</ref>
| rev2 = ''[[The Times]]''
| rev2score = 5/5<ref name="b">{{cite web|url=http://t.example/1|last=Thomas|first=Ann}}</ref>
}}
== Reception ==
Dave Thomas Hilburn of the ''Los Angeles Times'' called it "a record of rare and lasting beauty".<ref name="a"/>
"#;
        let reviews = wikitext::reviews(source, "https://en.wikipedia.org/wiki/X");
        let given: Vec<bool> = reviews.iter().map(|r| r.excerpt.is_some()).collect();
        assert_eq!(given, [true, false]);
    }

    #[test]
    fn a_surname_is_found_in_either_order() {
        for (author, name) in [
            ("Nick Kent", "Kent"),
            ("Kent, Nick", "Kent"),
            ("Sammy Davis, Jr.", "Davis"),
            ("Sammy Davis Jr.", "Davis"),
        ] {
            assert_eq!(surname(author), Some(name));
        }
        assert_eq!(surname(""), None);
    }

    #[test]
    fn everything_cited_has_to_be_the_review() {
        let said = "there will never be another like it";
        let (kent, other) = (
            "{{cite magazine|last=Kent|first=Nick|title=Future|date=July 1997}}",
            "{{cite web|url=http://mojo.example/2012}}",
        );
        let prose = |citations: &str| {
            quoted(&format!(
                r#"Nick Kent of ''Mojo'' wrote that "{said}".{citations}"#
            ))
        };
        assert_eq!(prose(&format!("<ref>{kent}</ref>")), one("Mojo", said));
        assert_eq!(prose("{{r|Kent}}"), one("Mojo", said));
        assert_eq!(prose("{{r|Kent|p1}}"), []);
        assert_eq!(prose(&format!("<ref>{kent} {other}</ref>")), []);
        assert_eq!(prose(&format!("<ref>{kent}</ref><ref>{other}</ref>")), []);
        assert_eq!(prose(&format!("<ref>{kent} {{{{cite web}}}}</ref>")), []);
    }

    #[test]
    fn markup_that_is_not_understood_is_not_quoted() {
        let prose = |said: &str| {
            quoted(&format!(
                r#"Nick Kent of ''Mojo'' said "{said}".<ref name="Kent"/>"#
            ))
        };
        for (markup, shown) in [
            (
                "a work<br/>of rare<br>and lasting beauty",
                "a work of rare and lasting beauty",
            ),
            (
                "a {{sic|compl|imentary|hide=y}} word on it all",
                "a complimentary word on it all",
            ),
            (
                "a word{{sic|?}} or two on it all",
                "a word or two on it all",
            ),
            (
                "a <i>work</i> of rare &amp; lasting beauty",
                "a work of rare & lasting beauty",
            ),
            (
                "a &lt;b&gt; of rare and lasting beauty",
                "a <b> of rare and lasting beauty",
            ),
            (
                "I <3 this rare and lasting beauty",
                "I <3 this rare and lasting beauty",
            ),
        ] {
            assert_eq!(prose(markup), one("Mojo", shown), "{markup}");
        }
        for markup in [
            "a [https://x.example work] of rare and lasting beauty",
            "a <math>work</math> of rare and lasting beauty",
            "a {{lang|fr|oeuvre}} of rare and lasting beauty",
            "a {{nowrap|work = play}} of rare and lasting beauty",
            "a work]] of rare and lasting beauty",
        ] {
            assert_eq!(prose(markup), [], "{markup}");
        }
        // The name of a publication is still seen in one.
        assert_eq!(
            prose(r#"a work of rare and lasting beauty", like [https://q.example ''Q''], "yes"#),
            []
        );
    }

    #[test]
    fn a_sentence_after_the_first_is_read_like_it() {
        let said = "there will never be another like it";
        let prose = |sentence: &str| quoted(&format!(r#"It sold. {sentence}.<ref name="Kent"/>"#));
        assert_eq!(
            prose(&format!(r#"In ''Mojo'', Nick Kent wrote that "{said}""#)),
            one("Mojo", said)
        );
        // Q is named as well.
        assert_eq!(
            prose(&format!(
                r#"In ''Q'' it was "{said}" to Nick Kent of ''Mojo''"#
            )),
            []
        );
    }

    #[test]
    fn a_quotation_that_opens_right_after_a_full_stop_is_read() {
        let prose = r#"It was praised." A work of rare and lasting beauty", wrote Nick Kent of ''Mojo''.<ref name="Kent"/>"#;
        assert_eq!(
            quoted(prose),
            one("Mojo", "A work of rare and lasting beauty")
        );
    }

    #[test]
    fn a_slip_anywhere_in_an_article_is_survived() {
        let prose = r#"It sold. [[Nick Kent|Kent]] of ''Mojo'''s staff said "a dreary, bloodless waste &mdash; of an hour".<ref name="Kent"/> {{nowrap|"It was" (not) good."}}{{sfn|É|1}}"#;
        let source = format!("== Reception ==\n{prose}\n");
        let slips = [
            "\"",
            ".",
            ".\"",
            "'",
            "[[",
            "]]",
            "{{",
            "}}",
            "&",
            ";",
            "<",
            "é ",
            "\u{f0000}",
        ];
        for (at, _) in source.char_indices() {
            for slip in slips {
                let slipped = format!("{}{slip}{}", &source[..at], &source[at..]);
                let review = Review {
                    publication: "Mojo".into(),
                    author: Some("Nick Kent".into()),
                    ..Review::default()
                };
                let mut reviews = [(review, Keys::from(["name:Kent".to_string()]))];
                give(&mut reviews, &slipped, &HashMap::new(), &HashSet::new());
            }
        }
    }

    #[test]
    fn a_quotation_cited_to_two_reviews_by_one_publication_is_of_neither() {
        let prose = r#"''Pitchfork'' called it "a perfect record, and a sad one".<ref name="p1"/><ref name="p2"/>"#;
        assert_eq!(quoted(prose), []);
    }

    #[test]
    fn entities_and_apostrophes_are_what_they_show() {
        let prose = r#"''Mojo'''s Nick Kent said &ldquo;''Kid A'''s a '''great''' record&mdash;R&B; at 3&#58;00&#x2014;&hellip; ''one'' of ''theirs''&rdquo;.<ref name="Kent"/>"#;
        assert_eq!(
            quoted(prose),
            one(
                "Mojo",
                "Kid A's a great record—R&B; at 3:00—… one of theirs"
            )
        );
        assert_eq!(
            unstyled("''Mojo'''s '''''x''''' '''y''' ''''z'''"),
            "Mojo's x y 'z"
        );
        // Nothing is said by what cannot be read.
        let prose =
            r#"Nick Kent of ''Mojo'' said "it is a &hearts; of rare beauty".<ref name="Kent"/>"#;
        assert_eq!(quoted(prose), []);
    }

    #[test]
    fn where_the_critic_is_not_named_the_citation_is_in_the_sentence() {
        let said = "there will never be another like it";
        let prose = |after: &str| quoted(&format!(r#"''Mojo'' wrote that "{said}"{after}"#));
        assert_eq!(prose(r#".<ref name="Kent"/>"#), one("Mojo", said));
        assert_eq!(
            prose(r#" and "wept".<ref name="Kent"/>"#),
            one("Mojo", said)
        );
        assert_eq!(prose(r#". It sold.<ref name="Kent"/>"#), []);
        assert_eq!(
            prose(r#".<ref>{{cite web|url=http://mojo.example/2012}}</ref>"#),
            []
        );
        // Nobody is known to have written this one, so nobody is missing.
        let prose = format!(r#"''Q'' wrote that "{said}". It sold.{{{{sfn|Cavanagh|1997}}}}"#);
        assert_eq!(quoted(&prose), one("Q", said));
    }

    #[test]
    fn what_is_cited_is_the_review_itself() {
        let said = |citation: &str| {
            quoted(&format!(
                r#"Mark Kemp of ''Rolling Stone'' said it was "a stunning piece of art rock".{citation}"#
            ))
        };
        let found = one("Rolling Stone", "a stunning piece of art rock");
        // The same address, cited again.
        assert_eq!(
            said("<ref>{{cite web|url=http://stone.example/r}}</ref>"),
            found
        );
        // Before the closing mark, where some put it.
        let prose = r#"Mark Kemp of ''Rolling Stone'' said it was "a stunning piece of art rock.<ref>{{cite web|url=http://stone.example/r}}</ref>""#;
        assert_eq!(
            quoted(prose),
            one("Rolling Stone", "a stunning piece of art rock.")
        );
        // One citation can serve several sentences.
        let later = " He liked it.<ref>{{cite web|url=http://stone.example/r}}</ref>";
        assert_eq!(said(later), found);
        for other in [
            "",
            "<ref>{{cite web|url=http://stone.example/list}}</ref>",
            r#"<ref name="Kent"/><!-- --> It sold.<ref>{{cite web|url=http://stone.example/r}}</ref>"#,
            "<ref>{{cite web|url=http://stone.example/r}}</ref>{{failed verification}}",
            "{{citation needed}} It sold.<ref>{{cite web|url=http://stone.example/r}}</ref>",
        ] {
            assert_eq!(said(other), [], "{other}");
        }
    }

    #[test]
    fn two_reviews_by_one_publication_are_told_apart_by_what_is_cited() {
        let source = format!(
            "{REVIEWS}\n== Legacy ==\n''Pitchfork'' called it \"a perfect record, and a sad one\".<ref name=\"p2\"/>"
        );
        let reviews = wikitext::reviews(&source, "https://en.wikipedia.org/wiki/X");
        let given: Vec<_> = reviews
            .iter()
            .filter(|r| r.excerpt.is_some())
            .map(|r| r.score)
            .collect();
        assert_eq!(given, [Some(10.0)]);
    }

    #[test]
    fn only_sections_on_its_reception_are_read() {
        let prose = r#"Nick Kent of ''Mojo'' called it "a record made in a haunted house".<ref name="Kent"/>"#;
        for heading in ["Reception", "Release and reviews", "Legacy", "Reappraisal"] {
            assert_eq!(quoted_under(heading, prose).len(), 1, "{heading}");
        }
        for heading in ["Recording", "Songs", "Release"] {
            assert_eq!(quoted_under(heading, prose), [], "{heading}");
        }
        let inside = format!("=== Contemporary ===\n{prose}\n== Tour ==\n");
        assert_eq!(quoted(&inside).len(), 1);
    }

    #[test]
    fn a_quotation_is_an_opinion_and_no_title_or_scrap() {
        for quotation in [
            "a record of rare and lasting beauty",
            "Sufjan Stevens' new album, Carrie & Lowell, is his best",
            "a bit of an Essential Slowdive in itself",
        ] {
            assert!(opinion("He called it ", quotation), "{quotation}");
        }
        for quotation in [
            "dated and very, very long",
            "The 500 Greatest Albums of All Time",
            "Exit Music (For a Film) and Let Down",
            "Songs from the Big Chair",
            "a \u{e000} of rare and lasting beauty",
            "six- to- ten minute long epics",
            "out of the East Coast in years",
        ] {
            let short = quotation.starts_with("dated");
            assert_eq!(opinion("He called it ", quotation), short, "{quotation}");
        }
        assert!(!opinion("He called it ", "dated ... and very long"));
    }

    #[test]
    fn what_a_critic_did_not_find_is_not_what_they_think() {
        let said = "aspirational rock and roll swagger";
        for before in [
            "He felt that it lacked ",
            "He found that instead of ",
            "He said that it didn't have ",
            "He liked it, in its flouting of ",
            "He put it on a list of ",
            "Unlike the ",
            "He heard a dirge rather than ",
            "He wrote that nobody cannot hear ",
            "It was neither good nor ",
            "He found it far from ",
            "He said that it failed to be ",
            "He said that it was not: ",
            "He quoted the singer, who called it ",
            "He said that the previous album had ",
            "He wrote that their first two studio albums were ",
            "He preferred its predecessor, and the last record's ",
            "He heard in their debut album ",
            "He said it lacked \"tunes\" and ",
            "He liked the song \"Inertia Creeps\", saying it had ",
        ] {
            assert!(!opinion(before, said), "{before}");
        }
        for before in [
            "He called it ",
            "Though he did not like the first, he found ",
            "He said it lacked \"tunes\" but had ",
            "He said it \"never drags\" and has ",
            "Unlike their last album, he said, it has ",
            "He first called the band's sound ",
        ] {
            assert!(opinion(before, said), "{before}");
        }
    }

    #[test]
    fn the_longest_quotation_in_the_first_sentence_is_given() {
        let prose = r#"Nick Kent of ''Mojo'' called it "a very good record indeed" and "a record to be played for twenty years".<ref name="Kent"/> Kent of ''Mojo'' later said "it is a record that I was too kind to in those days".<ref name="Kent"/>"#;
        assert_eq!(
            quoted(prose),
            one("Mojo", "a record to be played for twenty years")
        );
        let long = "good and ".repeat(60);
        let prose = format!(r#"Nick Kent of ''Mojo'' called it "{long}bad".<ref name="Kent"/>"#);
        let cut = &quoted(&prose)[0].1;
        assert!(cut.ends_with('…') && cut.chars().count() <= EXCERPT + 1);
    }

    #[test]
    fn a_publication_is_not_another_with_a_longer_name() {
        for (text, publication) in [
            ("Kemp, in Rolling Stone, called it", "Rolling Stone"),
            ("Rolling Stone's Mark Kemp", "Rolling Stone"),
            ("In a 2011 Guardian article", "The Guardian"),
            ("In The Times, she", "The Times"),
            ("Writing in Q, he", "Q (US)"),
        ] {
            assert!(names(text, publication), "{text}");
        }
        for (text, publication) in [
            ("In The Rolling Stone Album Guide, he", "Rolling Stone"),
            ("Writing in the Los Angeles Times, she", "The Times"),
            ("The rapper Q-Tip said", "Q"),
            ("It won the Mojo Award", "Mojo"),
            ("It has the spin of a machine", "Spin"),
        ] {
            assert!(!names(text, publication), "{text}");
        }
    }

    #[test]
    fn a_sentence_ends_outside_its_quotations_and_after_its_citations() {
        let text = "R. Kelly met St. Vincent. He said \"Go. Now.\"\u{f0000} She went. \"No\", he said. \"It is no Kid A.\" It is.";
        let quotations = quotations(text).expect("they pair up");
        let sentences: Vec<&str> = sentences(text, &quotations)
            .into_iter()
            .map(|s| &text[s])
            .collect();
        assert_eq!(
            sentences,
            [
                "R. Kelly met St. Vincent.",
                "He said \"Go. Now.\"\u{f0000}",
                "She went.",
                "\"No\", he said.",
                "\"It is no Kid A.\"",
                "It is."
            ]
        );
    }

    #[test]
    fn marks_that_do_not_pair_up_say_nothing() {
        assert_eq!(quotations("A 12\" single called \"X\""), None);
        assert_eq!(quotations("The 12\" and the 7\" singles"), None);
        assert_eq!(quotations("Called \"X\".").map(|q| q.len()), Some(1));
    }

    #[test]
    fn markup_in_a_quotation_is_what_it_shows() {
        let prose = r#"Nick Kent of ''Mojo'' [[File:X.jpg|thumb|"A [[band]]"]] said “''[[OK Computer|It]]''{{'}}s{{nbsp}}a 'great' record{{snd}}{{sic|definately}} [[one]] of{{efn|Or not.}} theirs”.<ref name="Kent"/>"#;
        assert_eq!(
            quoted(prose),
            one("Mojo", "It's a 'great' record – definately one of theirs")
        );
    }
}
