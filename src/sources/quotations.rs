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
//! the same critic. Where the sentence names another publication too, or not the
//! critic, the citation has to come right after the quotation. People quote
//! records, musicians and lists as well, so what cannot be told is left out.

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

/// Words that turn a quotation after them into what the critic did not find.
const DENIALS: [&str; 8] = [
    "hardly", "instead", "neither", "never", "no", "not", "unlike", "without",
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
        let said = unquoted(&text[sentence.clone()]);
        let named: Vec<usize> = (0..reviews.len())
            .filter(|i| last_named(&said, &reviews[*i].0.publication).is_some())
            .collect();
        for i in &named {
            let (review, keys) = &reviews[*i];
            if review.excerpt.is_some() {
                continue;
            }
            // One publication can have two reviews.
            let others: Vec<&str> = named
                .iter()
                .map(|other| reviews[*other].0.publication.as_str())
                .filter(|other| bare(other) != bare(&review.publication))
                .collect();
            let critic = review.author.as_deref().and_then(surname);
            let told = others.is_empty() && critic.is_none_or(|name| holds(&said, name));
            let longest = within
                .iter()
                .filter(|q| {
                    let before = &text[sentence.start..q.start - 1];
                    let (at, marks) = citations(text, q.start);
                    let cites = marks
                        .iter()
                        .filter_map(|mark| cited.get(*mark))
                        .any(|cited| !cited.is_disjoint(keys));
                    // Where the sentence leaves it open whose words these are,
                    // the citation right after them has to tell.
                    let attached = || {
                        let last = |name: &str| last_named(&unquoted(before), name);
                        at < sentence.end
                            && !within
                                .iter()
                                .any(|other| (q.end..at).contains(&other.start))
                            && others
                                .iter()
                                .all(|other| last(other) < last(&review.publication))
                    };
                    cites && (told || attached()) && opinion(before, &text[(*q).clone()])
                })
                .map(|q| text[q.clone()].replace(is_cited, ""))
                .max_by_key(String::len)
                .map(|quotation| {
                    excerpt(quotation.trim_end_matches([' ', ',', ';', ':']), EXCERPT)
                });
            reviews[*i].0.excerpt = longest;
        }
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
        .rsplit([',', ';', ':', '—', '–'])
        .next()
        .and_then(|clause| clause.rsplit(" but ").next())
        .unwrap_or_default();
    // "Its list of", "in its flouting of", "the same mistake of": a part of
    // something else that the sentence says.
    let part = clause.trim_end().ends_with(" of");
    let clause = clause.to_lowercase();
    let denied = clause.contains("n't")
        || clause.contains("n’t")
        || words(&clause).any(|word| {
            DENIALS.contains(&word) || word.starts_with("lack") || word.starts_with("avoid")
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

/// A text without what it quotes: the parts between marks are by turns outside
/// and inside them.
fn unquoted(text: &str) -> String {
    text.split('"').step_by(2).collect()
}

/// Where a text last names a publication, and not another whose name has the
/// first's in it: *Rolling Stone* is not *The Rolling Stone Album Guide*, nor
/// *The Times* the *Los Angeles Times*.
fn last_named(text: &str, publication: &str) -> Option<usize> {
    let name = bare(publication);
    let name = name.strip_prefix("The ").unwrap_or(name);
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
    let mut found = text.match_indices(name).map(|(at, _)| at);
    found.rfind(|at| !name.is_empty() && whole(*at))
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
    let mut cited = Vec::new();
    let mut out = String::with_capacity(source.len());
    let mut rest = source;
    for r in wikitext::refs(source) {
        if let Some((before, after)) = rest.split_once(r.whole) {
            out.push_str(before);
            cite(&mut out, &mut cited, wikitext::keys(&r, defined));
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
        // The other quotation stands between the first and its citation.
        assert_eq!(said("", &format!("{mojo}{q}")), one("Q", cavanagh));
        // These are the words of one with the citation of the other.
        assert_eq!(said("", mojo), []);
        // The citation is another sentence's.
        assert_eq!(said(mojo, &format!(" It sold.{q}")), one("Mojo", kent));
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
            .map(|s| text[s].trim())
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
