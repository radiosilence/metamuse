//! What critics are quoted as saying, from the sentences of an album's article
//! that are about its reception:
//!
//! ```text
//! Alexis Petridis of ''[[The Guardian]]'' called it "the defining sound of
//! rock's post-Britpop shift".<ref name="Petridis"/>
//! ```
//!
//! A quotation is given to a review only where the sentence names its
//! publication and the citation is of that review, and not of something else by
//! the same critic. The words of one critic given to another are worse than
//! none, so where a sentence can be read in two ways nobody gets them. People
//! quote records, musicians and lists as well, and what cannot be told is left
//! out.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use super::wikitext::{self, Template};
use super::{bare, excerpt, holds, plain, words};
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

/// Where one clause ends and the next begins.
const BREAKS: [char; 5] = [',', ';', ':', '—', '–'];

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
    let publications: HashSet<String> = reviews
        .iter()
        .map(|(review, _)| known_as(&review.publication).to_string())
        .chain(works.iter().map(|work| known_as(work).to_string()))
        .collect();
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
            let text = plain(&decoded(line)).replace(['“', '”'], "\"");
            paragraph(reviews, &text, &cited, &publications);
        }
    }
}

fn paragraph(
    reviews: &mut [(Review, Keys)],
    text: &str,
    cited: &[Keys],
    publications: &HashSet<String>,
) {
    let Some(quotations) = quotations(text) else {
        return;
    };
    for range in sentences(text, &quotations) {
        let said = unquoted(&text[range.clone()]);
        let sentence = Sentence {
            text,
            quotations: quotations
                .iter()
                .filter(|q| range.contains(&q.start))
                .cloned()
                .collect(),
            named: publications
                .iter()
                .map(String::as_str)
                .filter(|name| last_named(&said, name).is_some())
                .collect(),
            range,
            said,
            cited,
        };
        for i in 0..reviews.len() {
            if reviews[i].0.excerpt.is_some() {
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
    /// The publications in that.
    named: Vec<&'a str>,
    /// What each citation in the article is of.
    cited: &'a [Keys],
}

impl Sentence<'_> {
    /// What comes before the marks around a quotation.
    fn before(&self, q: &Range<usize>) -> &str {
        &self.text[self.range.start..q.start - 1]
    }

    /// Whether a quotation in this is from the `i`th of the reviews, and can be
    /// from nothing else.
    fn quotes(&self, q: &Range<usize>, reviews: &[(Review, Keys)], i: usize) -> bool {
        let (review, keys) = &reviews[i];
        let publication = known_as(&review.publication);
        let (at, marks) = citations(self.text, q.start);
        let run: Vec<&Keys> = marks.iter().filter_map(|m| self.cited.get(*m)).collect();
        let cites = |keys: &Keys| run.iter().any(|cited| !cited.is_disjoint(keys));
        // Nothing tells one review by a publication from its other.
        let twice = reviews.iter().enumerate().any(|(other, (review, keys))| {
            other != i && known_as(&review.publication) == publication && cites(keys)
        });
        if !self.named.contains(&publication) || !cites(keys) || twice {
            return false;
        }
        let others = || self.named.iter().filter(|name| **name != publication);
        let critic = review.author.as_deref().and_then(surname);
        let by_critic = critic.is_none_or(|name| holds(&self.said, name));
        let names = |text: &str| {
            last_named(text, publication).is_some() || critic.is_some_and(|name| holds(text, name))
        };
        let clause = clause(self.before(q));
        if by_critic && names(clause) && others().all(|name| last_named(clause, name).is_none()) {
            return true;
        }
        // The words before it do not tell, so what is cited has to: this alone.
        let before = unquoted(self.before(q));
        let last = |name: &str| last_named(&before, name);
        let followed = self
            .quotations
            .iter()
            .any(|other| (q.end..at).contains(&other.start));
        let alone = others().next().is_none() && by_critic;
        run.iter().all(|cited| !cited.is_disjoint(keys))
            && others().all(|other| last(other) < last(publication))
            && ((!followed && at < self.range.end) || (alone && (!followed || names(&before))))
    }
}

/// The words that lead up to a quotation, less any that lead up to another or
/// are about something else.
fn clause(before: &str) -> &str {
    let since = before
        .rsplit(|c| c == '"' || is_cited(c))
        .next()
        .unwrap_or_default()
        .trim_end_matches([' ', ',', ':']);
    let clause = since.rsplit(BREAKS).next().unwrap_or_default();
    [" and ", " but ", " whereas ", " while "]
        .iter()
        .fold(clause, |clause, word| {
            clause.rsplit(word).next().unwrap_or_default()
        })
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
        .rsplit(BREAKS)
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
        && !of_another
        && !of_song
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

/// The sentences of a paragraph, each with the citations after it and without
/// the space before it.
fn sentences(text: &str, quotations: &[Range<usize>]) -> Vec<Range<usize>> {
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
        if at >= start && !inside && begins && !abbreviated(&text[start..at]) {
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

/// Where a text last names a publication, and not another whose name has the
/// first's in it: *Rolling Stone* is not *The Rolling Stone Album Guide*, nor
/// *The Times* the *Los Angeles Times*.
fn last_named(text: &str, publication: &str) -> Option<usize> {
    let name = known_as(publication);
    let capital = |word: &str| word.starts_with(char::is_uppercase);
    let whole = |at: usize| {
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
    };
    let mut found = text.rmatch_indices(name).map(|(at, _)| at);
    found.find(|at| !name.is_empty() && whole(*at))
}

fn surname(author: &str) -> Option<&str> {
    author
        .split_whitespace()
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
fn prose(source: &str, defined: &HashMap<String, String>) -> (String, Vec<Keys>) {
    let source = source.replace(is_private, "");
    let mut cited = Vec::new();
    let mut out = String::with_capacity(source.len());
    let mut rest = source.as_str();
    for r in wikitext::refs(&source) {
        if let Some((before, after)) = rest.split_once(r.whole) {
            out.push_str(before);
            cite(&mut out, &mut cited, wikitext::keys(&r, defined));
            rest = after;
        }
    }
    out.push_str(rest);
    let shown = shown(&out, &mut cited);
    (unstyled(&linked(&shown)).replace(APOSTROPHE, "'"), cited)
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

/// A line with its entities as the characters they stand for, but for those of
/// a tag. One that is not known cannot be read.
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
        match character(entity) {
            Some('<') => out.push_str("&lt;"),
            Some('>') => out.push_str("&gt;"),
            Some('&') => out.push_str("&amp;"),
            Some(c) if !is_private(c) && !c.is_control() => out.push(c),
            _ => out.push(UNREADABLE),
        }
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
        let Some(end) = wikitext::closing(inner, wikitext::BRACES) else {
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
    fn a_sentence_on_two_publications_gives_each_what_it_is_cited_for() {
        let kent = "as good as it is long";
        let cavanagh = "a record to be endured, not enjoyed";
        let both = [one("Mojo", kent), one("Q", cavanagh)].concat();
        let said = |first: &str, last: &str| {
            quoted(&format!(
                r#"Nick Kent of ''Mojo'' found it "{kent}"{first}, while ''Q'' called it "{cavanagh}".{last}"#
            ))
        };
        let (mojo, q) = (r#"<ref name="Kent"/>"#, "{{sfn|Cavanagh|1997|p=2}}");
        assert_eq!(said(mojo, q), both);
        // Each has its publication before it.
        assert_eq!(said("", &format!("{mojo}{q}")), both);
        // The second has the citation of the first.
        assert_eq!(said("", mojo), one("Mojo", kent));
        // The words before it tell whose it is, so its citation can be later.
        assert_eq!(said(mojo, &format!(" It sold.{q}")), both);
    }

    #[test]
    fn the_words_of_a_critic_who_is_not_in_the_table_are_nobodys() {
        let nick = "a dreary, bloodless waste of an hour";
        for nme in ["|work=NME", "", "|publisher=[[NME]]"] {
            let harris = format!("<ref>{{{{cite web|url=http://nme.example/1{nme}}}}}</ref>");
            for (first, last) in [("", harris.as_str()), (harris.as_str(), "")] {
                let prose = format!(
                    r#"John Harris of ''NME'' called it "one of the finest records of all"{first} and Nick Kent of ''Mojo'' found it "{nick}".{last}<ref name="Kent"/>"#
                );
                assert_eq!(quoted(&prose), one("Mojo", nick), "{prose}");
            }
        }
        // Only one of them is cited.
        let prose = r#"John Harris of ''NME'' called it "one of the finest records of all" and Nick Kent of ''Mojo'' agreed that it was "good".<ref name="Kent"/>"#;
        assert_eq!(quoted(prose), []);
        // Known to be a publication from what the article cites elsewhere.
        let prose = r#"It sold.<ref>{{cite web|url=http://nme.example/1|work=NME}}</ref> Nick Kent of ''Mojo'' found it "dull", where ''NME'' saw "one of the finest records of all".<ref name="Kent"/>"#;
        assert_eq!(quoted(prose), []);
    }

    #[test]
    fn several_citations_do_not_tell_so_the_words_before_have_to() {
        let said = "there will never be another like it";
        let prose = |before: &str| {
            quoted(&format!(
                r#"{before} "{said}".<ref name="Kent"/><ref>{{{{cite web|url=http://mojo.example/2012}}}}</ref>"#
            ))
        };
        assert_eq!(prose("Nick Kent of ''Mojo'' wrote that"), one("Mojo", said));
        assert_eq!(prose("''Mojo'' wrote that"), []);
        assert_eq!(
            prose("Nick Kent praised it in ''Mojo'', and others agreed that"),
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
        // Q is named as well, and nearer.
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
    fn where_the_critic_is_not_named_the_citation_has_to_follow() {
        let said = "there will never be another like it";
        let prose = |after: &str| quoted(&format!(r#"''Mojo'' wrote that "{said}"{after}"#));
        assert_eq!(prose(r#".<ref name="Kent"/>"#), one("Mojo", said));
        assert_eq!(prose(r#" and "wept".<ref name="Kent"/>"#), []);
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
            assert!(last_named(text, publication).is_some(), "{text}");
        }
        for (text, publication) in [
            ("In The Rolling Stone Album Guide, he", "Rolling Stone"),
            ("Writing in the Los Angeles Times, she", "The Times"),
            ("The rapper Q-Tip said", "Q"),
            ("It won the Mojo Award", "Mojo"),
            ("It has the spin of a machine", "Spin"),
        ] {
            assert_eq!(last_named(text, publication), None, "{text}");
        }
    }

    #[test]
    fn a_sentence_ends_outside_its_quotations_and_after_its_citations() {
        let text =
            "R. Kelly met St. Vincent. He said \"Go. Now.\"\u{f0000} She went. \"No\", he said.";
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
                "\"No\", he said."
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
