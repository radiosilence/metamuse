//! English Wikipedia: an article's opening as a biography or description, its
//! sections on controversies, and the scores in its table of reviews, with what
//! it quotes the critics as saying.
//!
//! The article on a little-known artist can open with one line and tell the
//! rest under "History", so a biography goes on from an opening that short.
//!
//! A controversy may have an article of its own, which the artist's names in a
//! note at the top of a section. The opening of that article is given too,
//! unless the section with the note is itself given, being its summary.

use std::ops::Range;

use futures_util::future::BoxFuture;
use serde_json::Value;

use super::wikitext::Noted;
use super::{Answers, Source, Subject, bare, holds, quotations, wikimedia, wikitext, words};
use crate::model::{Controversy, Found, Kind, Text, fold};
use crate::net::{FetchError, Net};

const HOST: &str = "en.wikipedia.org";
const NAME: &str = "Wikipedia";
/// An opening of fewer characters is not a biography by itself.
const BRIEF: usize = 300;
/// A biography that goes on from its opening stops before it is longer.
const BIOGRAPHY: usize = 1500;
/// A shorter line is not a paragraph, and one without its full stop has to be
/// longer to be one.
const SENTENCE: usize = 40;
const UNENDED: usize = 80;
/// How the heading of a section of lists or notes ends: "Band members", "See
/// also".
const LISTS: [&str; 16] = [
    "also",
    "awards",
    "bibliography",
    "citations",
    "discography",
    "filmography",
    "line-up",
    "lineup",
    "links",
    "members",
    "nominations",
    "notes",
    "personnel",
    "reading",
    "references",
    "sources",
];
/// The most articles Wikipedia gives the openings of at once.
const MAX_LINKED: usize = 20;
/// The most articles on one side of an artist read for controversies.
const MAX_ASPECTS: usize = 3;
/// What a heading calls a dispute of the artist's own, wherever it is in it.
const DISPUTES: [&str; 9] = [
    "controvers",
    "legal issues",
    "legal problems",
    "legal troubles",
    "legal difficulties",
    "sexual offence",
    "sexual offense",
    "sex offence",
    "sex offense",
];
/// How the words of a heading that names something held against the artist
/// begin. "Assault" and "scandal" are not here: the one may have been suffered,
/// and the other is a common title. Nor are "arrest", "trial" and "prison",
/// which also happen to musicians for what a government thinks of them.
const CHARGES: [&str; 5] = [
    "allegation",
    "accusation",
    "antisemit",
    "racist",
    "misconduct",
];
/// What makes a conviction one for a crime, and not a belief.
const CRIMES: [&str; 9] = [
    "abuse",
    "assault",
    "criminal",
    "drug",
    "fraud",
    "manslaughter",
    "murder",
    "rape",
    "sexual",
];
/// The same in the heading of a chapter, where racism or antisemitism beside a
/// record and a tour is as often what the artist met with.
const CHAPTER_CHARGES: [&str; 3] = ["allegation", "accusation", "misconduct"];
/// How the words begin that a paragraph about a charge has in it.
const CHARGED: [&str; 12] = [
    "abus",
    "accusa",
    "accuse",
    "accusi",
    "allegat",
    "alleged",
    "alleges",
    "alleging",
    "assault",
    "harass",
    "misconduct",
    "rape",
];
/// And those of one after it on what was answered, without which the charge
/// would be told from one side.
const ANSWERED: [&str; 14] = [
    "acquit",
    "apolog",
    "charged",
    "countersu",
    "defam",
    "denial",
    "denie",
    "deny",
    "false",
    "investigat",
    "lawsuit",
    "plead",
    "sued",
    "withdr",
];
/// And of one directly after it on what came of it. They are common in any
/// account of a career.
const ENDED: [&str; 6] = [
    "charges", "cleared", "convict", "dismiss", "respon", "settle",
];
/// Words beside a charge that put it on somebody else: "Campaign against racist
/// policing", "Allegations against a director".
const OPPOSED: [&str; 5] = ["against", "opposition", "opposing", "fighting", "activis"];
/// Headings under which a conviction is of whoever killed the artist.
const VICTIM: [&str; 4] = ["death", "killing", "murder", "shooting"];
/// How the title of an article given over to one side of an artist begins. Its
/// sections on controversies are as the artist's own article would have them.
const ASPECTS: [&str; 3] = ["public image of", "personal life of", "views of"];

pub struct Wikipedia;

impl Source for Wikipedia {
    fn name(&self) -> &'static str {
        "wikipedia"
    }

    fn revision(&self) -> i64 {
        6
    }

    fn host(&self) -> &'static str {
        HOST
    }

    fn needs(&self) -> &'static [&'static str] {
        &["wikidata"]
    }

    fn fetch<'a>(&'a self, net: &'a Net, subjects: &'a [Subject]) -> BoxFuture<'a, Answers> {
        Box::pin(async move {
            let mut answers = Vec::with_capacity(subjects.len());
            for subject in subjects {
                let Some(title) = &subject.ids.wikipedia else {
                    answers.push(None);
                    continue;
                };
                let page = whole(net, title).await?;
                let mut found = article(&page, subject.kind);
                if let Some(found) = &mut found
                    && subject.kind == Kind::Artist
                {
                    elsewhere(net, &page, &mut found.controversies).await?;
                }
                answers.push(found);
            }
            Ok(answers)
        })
    }
}

async fn whole(net: &Net, title: &str) -> Result<Value, FetchError> {
    let query = [
        ("action", "query"),
        ("prop", "extracts|info|revisions"),
        ("inprop", "url"),
        ("explaintext", "1"),
        ("rvprop", "content|timestamp"),
        ("rvslots", "main"),
        ("redirects", "1"),
        ("titles", title),
    ];
    let mut body = wikimedia::get(net, HOST, &query).await?;
    let page = body.pointer_mut("/query/pages/0").map(Value::take);
    Ok(page.unwrap_or_default())
}

fn article(page: &Value, kind: Kind) -> Option<Found> {
    let url = page["fullurl"].as_str()?;
    let text = match kind {
        Kind::Artist => biography(page)?,
        Kind::Album => opening(page)?,
    };
    Some(Found {
        texts: vec![Text {
            text,
            source: NAME.into(),
            url: url.to_string(),
            licence: Some(wikimedia::LICENCE.into()),
        }],
        reviews: wikitext::reviews(markup(page), url),
        controversies: controversies(page),
        ..Found::default()
    })
}

fn markup(page: &Value) -> &str {
    page["revisions"][0]["slots"]["main"]["content"]
        .as_str()
        .unwrap_or_default()
}

fn opening(page: &Value) -> Option<String> {
    let opening = sections(page["extract"].as_str()?).into_iter().next()?.text;
    (!opening.is_empty()).then_some(opening)
}

/// The opening of an artist's article and, where it is brief, the paragraphs of
/// the sections after it until it no longer is. The section that gets it there
/// goes on for as long as there is room. A controversy is given as one, and not
/// here.
fn biography(page: &Value) -> Option<String> {
    let length = |text: &str| text.chars().count();
    let sections = sections(page["extract"].as_str()?);
    let mut told = sections.first()?.text.clone();
    let headings: Vec<_> = sections.iter().map(|s| (s.level, s.heading)).collect();
    let disputed = disputed(&headings);
    let artist = page["title"].as_str().unwrap_or_default();
    let charged: Vec<&str> = charged(&sections, artist)
        .into_iter()
        .flat_map(|(_, paragraphs)| paragraphs)
        .collect();
    let numbered: Vec<_> = sections.iter().enumerate().skip(1).collect();
    for section in numbered.chunk_by(|_, (_, next)| next.level > 2) {
        if length(&told) >= BRIEF {
            break;
        }
        if listed(section[0].1.heading) {
            continue;
        }
        let paragraphs = section
            .iter()
            .filter(|(_, part)| !listed(part.heading))
            .filter(|(i, _)| !disputed.iter().any(|range| range.contains(i)))
            .flat_map(|(_, part)| paragraphs(&part.text))
            .filter(|paragraph| !charged.iter().any(|told| told.contains(paragraph)));
        for paragraph in paragraphs {
            let room = BIOGRAPHY.saturating_sub(length(&told));
            let fits = length(paragraph) <= room;
            let more = if fits {
                paragraph
            } else if length(&told) < BRIEF {
                beginning(paragraph, room)
            } else {
                ""
            };
            if !told.is_empty() && !more.is_empty() {
                told.push('\n');
            }
            told.push_str(more);
            if !fits {
                break;
            }
        }
    }
    (!told.is_empty()).then_some(told)
}

/// Whether a heading names nothing but lists and notes. The chapter "2002–2004:
/// New members" is neither.
fn listed(heading: &str) -> bool {
    let heading = heading.to_lowercase();
    let items = items(&heading);
    !items.is_empty()
        && !chapter(&heading)
        && items
            .iter()
            .all(|item| LISTS.iter().any(|end| item.trim().ends_with(end)))
}

/// The lines of a section's plain text that are paragraphs of its own words.
/// Items of lists are not, nor what introduces them, nor quotations set apart,
/// which have marks around them or a line after them with a dash and a name.
fn paragraphs(text: &str) -> impl Iterator<Item = &str> {
    let dashed = |line: &str| line.starts_with(['—', '–', '-']);
    let next = text.lines().skip(1).map(Some).chain([None]);
    text.lines()
        .zip(next)
        .filter(move |(line, next)| is_prose(line) && !dashed(line) && !next.is_some_and(dashed))
        .map(|(line, _)| line)
}

fn is_prose(line: &str) -> bool {
    let marks = ['"', '“', '”'];
    // Marks inside these are of a quotation in it where the first opens one.
    let quoted = line
        .strip_prefix(marks)
        .and_then(|rest| rest.strip_suffix(marks))
        .is_some_and(|inner| {
            let first = inner.split_once(marks);
            first.is_none_or(|(before, _)| before.ends_with([' ', '(']))
        });
    let ended = line
        .trim_end_matches(['"', '”', '\'', ')', ']', ' '])
        .ends_with(['.', '!', '?', '…']);
    let length = line.chars().count();
    // "Ann (born 1951) – voice, guitar" can be long.
    let unended = length >= UNENDED && !line.ends_with(':') && !line.contains(" – ");
    !quoted && ((ended && length >= SENTENCE) || unended)
}

/// The sentences at the start of a paragraph that fit in so many characters.
fn beginning(paragraph: &str, room: usize) -> &str {
    let quoted = quotations::quotations(paragraph).unwrap_or_default();
    let end = quotations::sentences(paragraph, &quoted)
        .into_iter()
        .map(|sentence| sentence.end)
        .take_while(|end| paragraph[..*end].chars().count() <= room)
        .last();
    &paragraph[..end.unwrap_or_default()]
}

/// The sections of an article that are about controversies.
fn controversies(page: &Value) -> Vec<Controversy> {
    let sections = sections(page["extract"].as_str().unwrap_or_default());
    let headings: Vec<_> = sections.iter().map(|s| (s.level, s.heading)).collect();
    disputed(&headings)
        .into_iter()
        .filter_map(|range| {
            let heading = sections[range.start].heading;
            // The section's own text, then that of the sections inside it.
            let text = sections[range]
                .iter()
                .map(|s| s.text.as_str())
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            let anchor = format!("#{}", heading.replace(' ', "_"));
            controversy(page, heading, text, &anchor)
        })
        .collect()
}

fn controversy(page: &Value, heading: &str, text: String, anchor: &str) -> Option<Controversy> {
    let url = page["fullurl"].as_str()?;
    let revised = page["revisions"][0]["timestamp"].as_str();
    (!text.is_empty()).then(|| Controversy {
        heading: heading.to_string(),
        text,
        source: NAME.into(),
        url: format!("{url}{anchor}"),
        as_of: revised.and_then(|r| r.get(..10)).map(String::from),
        licence: Some(wikimedia::LICENCE.into()),
    })
}

/// Adds the controversies that an artist's article leaves to other articles.
async fn elsewhere(net: &Net, page: &Value, held: &mut Vec<Controversy>) -> Result<(), FetchError> {
    let artist = page["title"].as_str().unwrap_or_default();
    let noted = wikitext::noted(markup(page));
    let written = sections(page["extract"].as_str().unwrap_or_default());
    let (given, others) = disputes(&noted, &written, artist);
    if !others.is_empty() {
        // Those given are asked for too, since two titles can lead to one
        // article.
        let titles: Vec<&str> = others
            .iter()
            .chain(&given)
            .copied()
            .take(MAX_LINKED)
            .collect();
        let query = [
            ("action", "query"),
            ("prop", "extracts|info|revisions"),
            ("inprop", "url"),
            ("exintro", "1"),
            ("explaintext", "1"),
            ("exlimit", "max"),
            ("rvprop", "timestamp"),
            ("redirects", "1"),
            ("titles", &titles.join("|")),
        ];
        let body = wikimedia::get(net, HOST, &query).await?;
        held.extend(openings(&body["query"], &given, &others, artist));
    }
    if held.is_empty() {
        for title in aspects(&noted, artist) {
            let page = whole(net, title).await?;
            // The title may lead elsewhere.
            if page["title"]
                .as_str()
                .is_some_and(|title| aspect(title, artist))
            {
                held.extend(controversies(&page));
            }
            if !held.is_empty() {
                break;
            }
        }
    }
    if held.is_empty() {
        held.extend(in_chapters(page));
    }
    Ok(())
}

/// What the chapters of a career whose headings name a charge say of it, and
/// nothing else from them.
fn in_chapters(page: &Value) -> Vec<Controversy> {
    let sections = sections(page["extract"].as_str().unwrap_or_default());
    let artist = page["title"].as_str().unwrap_or_default();
    charged(&sections, artist)
        .into_iter()
        .filter_map(|(heading, paragraphs)| {
            let anchor = format!("#{}", heading.replace(' ', "_"));
            controversy(page, heading, paragraphs.join("\n"), &anchor)
        })
        .collect()
}

/// The headings of those chapters, each with the paragraphs about the charge.
fn charged<'a>(sections: &'a [Section<'_>], artist: &str) -> Vec<(&'a str, Vec<&'a str>)> {
    let mut found = Vec::new();
    for (i, section) in sections.iter().enumerate() {
        if !names_charge(section.heading, artist) {
            continue;
        }
        let inside = sections[i + 1..]
            .iter()
            .take_while(|s| s.level > section.level);
        let mut kept: Vec<&str> = Vec::new();
        let mut follows = false;
        for paragraph in std::iter::once(section)
            .chain(inside)
            .flat_map(|s| s.text.lines())
        {
            let lower = paragraph.to_lowercase();
            let answers = !kept.is_empty() && begins(&lower, &ANSWERED);
            follows = begins(&lower, &CHARGED) || answers || (follows && begins(&lower, &ENDED));
            if follows {
                kept.push(paragraph);
            }
        }
        if !kept.is_empty() && !kept.iter().any(|told| accuses(told, artist)) {
            found.push((section.heading, kept));
        }
    }
    found
}

/// Whether a chapter's heading lists a charge, and not one that it says is
/// against somebody else.
fn names_charge(heading: &str, artist: &str) -> bool {
    let heading = heading.to_lowercase();
    let artist = bare(artist).to_lowercase();
    chapter(&heading)
        && items(&heading).into_iter().any(|item| {
            let own = item.split_once("against ").is_some_and(|(_, whom)| {
                let whom = words(whom).next();
                whom.is_some_and(|whom| words(&artist).any(|word| word == whom))
            });
            begins(item, &CHAPTER_CHARGES) && (own || !opposed(item))
        })
}

/// Whether a text has the artist making the charge: "Glass alleged that".
fn accuses(text: &str, artist: &str) -> bool {
    let (text, artist) = (text.to_lowercase(), bare(artist).to_lowercase());
    let said: Vec<&str> = words(&text).collect();
    said.windows(2).any(|pair| {
        words(&artist).any(|word| word == pair[0])
            && [
                "accused", "accuses", "accusing", "alleged", "alleges", "alleging",
            ]
            .contains(&pair[1])
    })
}

/// The articles named in notes on one side of the artist, in order.
fn aspects<'a>(noted: &'a [Noted], artist: &str) -> Vec<&'a str> {
    let mut titles: Vec<&str> = Vec::new();
    for title in noted.iter().flat_map(|section| &section.articles) {
        if aspect(title, artist) && !titles.contains(&title.as_str()) {
            titles.push(title);
        }
    }
    titles.truncate(MAX_ASPECTS);
    titles
}

/// The articles on an artist's controversies named in notes: those summarised
/// in sections that are given anyway, and the others. A section can be a note
/// and nothing else, so what is `written` in each is looked at.
fn disputes<'a>(
    noted: &'a [Noted],
    written: &[Section<'_>],
    artist: &str,
) -> (Vec<&'a str>, Vec<&'a str>) {
    let summarised = |noted: &Noted| {
        written.iter().enumerate().any(|(i, section)| {
            let inside = written[i + 1..]
                .iter()
                .take_while(|s| s.level > section.level);
            section.level == noted.level
                && fold(section.heading) == fold(&noted.heading)
                && (!section.text.is_empty() || inside.into_iter().any(|s| !s.text.is_empty()))
        })
    };
    let headings: Vec<_> = noted.iter().map(|s| (s.level, &*s.heading)).collect();
    let ranges = disputed(&headings);
    let (mut given, mut others) = (Vec::new(), Vec::new());
    for (i, section) in noted.iter().enumerate() {
        let into = if ranges.iter().any(|range| range.contains(&i)) && summarised(section) {
            &mut given
        } else {
            &mut others
        };
        let titles = section.articles.iter().map(String::as_str);
        into.extend(titles.filter(|title| own_dispute(title, artist)));
    }
    (given, others)
}

/// The openings in an answer of the articles that `others` lead to and `given`
/// do not. A title can lead to an article on something larger, an awards show
/// or the artist, so what each is called is looked at again.
fn openings(query: &Value, given: &[&str], others: &[&str], artist: &str) -> Vec<Controversy> {
    let led_to = |title: &str| {
        ["normalized", "redirects"]
            .into_iter()
            .fold(title.to_string(), |title, step| {
                query[step]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|moved| moved["from"] == *title)
                    .and_then(|moved| moved["to"].as_str())
                    .map_or(title, String::from)
            })
    };
    let mut told: Vec<String> = given.iter().map(|title| led_to(title)).collect();
    let mut found = Vec::new();
    for title in others.iter().map(|title| led_to(title)) {
        if told.contains(&title) || !own_dispute(&title, artist) {
            continue;
        }
        let pages = query["pages"].as_array().into_iter().flatten();
        found.extend(
            pages
                .filter(|page| page["title"] == *title)
                .filter_map(|page| controversy(page, &title, opening(page)?, "")),
        );
        told.push(title);
    }
    found
}

/// Whether an article is about a controversy of the artist's, by its title. A
/// record can be called "Controversy", and has its artist in brackets.
fn own_dispute(title: &str, artist: &str) -> bool {
    let subject = bare(title).to_lowercase();
    // What is held against the artist is not held against anybody else.
    let name = bare(artist).to_lowercase();
    let own = match subject.split_once(&format!("against {name}")) {
        Some((before, after)) if !after.starts_with(char::is_alphanumeric) => {
            format!("{before}{name}{after}")
        }
        _ => subject.clone(),
    };
    holds(&subject, artist) && (controversial(&own, &[]) || subject.starts_with("trial of "))
}

fn aspect(title: &str, artist: &str) -> bool {
    let subject = title.to_lowercase();
    let subject = subject.strip_prefix("political ").unwrap_or(&subject);
    ASPECTS.iter().any(|start| subject.starts_with(start)) && holds(title, artist)
}

/// The runs of sections that are about controversies, each a section and those
/// inside it, from every section's level and heading.
fn disputed(headings: &[(usize, &str)]) -> Vec<Range<usize>> {
    let mut ranges: Vec<Range<usize>> = Vec::new();
    let mut around: Vec<(usize, &str)> = Vec::new();
    for (i, &(level, heading)) in headings.iter().enumerate() {
        around.retain(|(outer, _)| *outer < level);
        let above: Vec<&str> = around.iter().map(|(_, heading)| *heading).collect();
        around.push((level, heading));
        if ranges.last().is_none_or(|last| last.end <= i) && controversial(heading, &above) {
            let inside = headings[i + 1..].iter().take_while(|(l, _)| *l > level);
            ranges.push(i..i + 1 + inside.count());
        }
    }
    ranges
}

/// Whether a heading says its section is about a controversy, given those
/// `above` it. Missing one is better than calling something else one, so a
/// heading that lists more than two things has to say so of each of them.
fn controversial(heading: &str, above: &[&str]) -> bool {
    let heading = heading.to_lowercase();
    if chapter(&heading) {
        return false;
    }
    let opposed = opposed(&heading);
    let killed = above
        .iter()
        .any(|heading| begins(&heading.to_lowercase(), &VICTIM));
    let dispute = |item: &str| {
        DISPUTES.iter().any(|dispute| item.contains(dispute))
            || (!opposed && begins(item, &CHARGES))
    };
    // A lawsuit may be the artist's own, so beside anything else it says little.
    let ruling = |item: &str| {
        let convicted =
            begins(item, &["conviction"]) && words(item).any(|word| CRIMES.contains(&word));
        !opposed && (begins(item, &["lawsuit"]) || (convicted && !killed))
    };
    let items = items(&heading);
    match items.len() {
        0 => false,
        1 | 2 if items.iter().any(|item| dispute(item)) => true,
        _ => items.iter().all(|item| dispute(item) || ruling(item)),
    }
}

/// Whether what a heading names is held against somebody else.
fn opposed(heading: &str) -> bool {
    // "Anti" is whole, since "antisemitism" begins with it.
    begins(heading, &OPPOSED) || words(heading).any(|word| word == "anti")
}

fn begins(text: &str, starts: &[&str]) -> bool {
    words(text).any(|word| starts.iter().any(|start| word.starts_with(start)))
}

/// The things a heading lists.
fn items(heading: &str) -> Vec<&str> {
    heading
        .split(',')
        .flat_map(|part| part.split(" and "))
        .flat_map(|part| part.split(" & "))
        .filter(|item| !item.trim().is_empty())
        .collect()
}

/// Whether a heading is a chapter of a career: "2009–2012: Third album, lawsuit
/// and tour", or the same with the years after it. It is mostly about the rest
/// of what it lists, which may include a record called "Controversy".
fn chapter(heading: &str) -> bool {
    let year = |word: &str| word.len() == 4 && word.bytes().all(|b| b.is_ascii_digit());
    let titled = heading
        .split_once(':')
        .is_some_and(|(before, _)| words(before).any(year));
    let sides: Vec<&str> = heading.split(['–', '—', '-']).map(str::trim).collect();
    titled
        || sides.windows(2).any(|pair| {
            words(pair[0]).last().is_some_and(year)
                && (pair[1].starts_with(|c: char| c.is_ascii_digit())
                    || pair[1].starts_with("present"))
        })
}

struct Section<'a> {
    /// 1 for the opening, 2 for `== Heading ==`, and so on.
    level: usize,
    heading: &'a str,
    text: String,
}

/// An article's plain text by section, the opening first.
fn sections(extract: &str) -> Vec<Section<'_>> {
    let mut sections = vec![Section {
        level: 1,
        heading: "",
        text: String::new(),
    }];
    for line in extract.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some((level, heading)) = wikitext::heading(line) {
            sections.push(Section {
                level,
                heading,
                text: String::new(),
            });
        } else if let Some(section) = sections.last_mut() {
            if !section.text.is_empty() {
                section.text.push('\n');
            }
            section.text.push_str(line);
        }
    }
    sections
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ARTICLE: &str = "An English band.\n\n\nThey formed in 1985.\n\n== History ==\nLong.\n\n== Controversies ==\n\n=== The shirt ===\nIt was worn.\n=== The tour controversy ===\nIt went ahead.\n== Members ==\nFive.";

    fn page(title: &str, extract: &str) -> Value {
        json!({
            "title": title,
            "extract": extract,
            "fullurl": format!("https://en.wikipedia.org/wiki/{}", title.replace(' ', "_")),
            "revisions": [{"timestamp": "2026-12-01T10:00:00Z"}]
        })
    }

    #[test]
    fn the_opening_is_the_text_before_the_first_heading() {
        let found = article(&page("Band", ARTICLE), Kind::Album).expect("an article");
        assert_eq!(
            found.texts[0].text,
            "An English band.\nThey formed in 1985."
        );
        assert_eq!(found.texts[0].licence.as_deref(), Some("CC BY-SA 4.0"));
    }

    const FORMED: &str = "They met at a school in Leeds, and played there.";
    const PARTED: &str = "They \"parted\" after a last tour of the north (in 2001.)";
    const JOINED: &str = "Cat joined from another band of theirs in 2002.";

    /// The lines of the biography in an article on an artist.
    fn told(extract: &str) -> Vec<String> {
        let found = article(&page("Band", extract), Kind::Artist).expect("an article");
        found.texts[0].text.lines().map(String::from).collect()
    }

    #[test]
    fn a_brief_opening_goes_on_until_it_is_not() {
        let history = format!(
            "== Members ==\n{JOINED}\n== Discography ==\n=== Notes on it ===\n{JOINED}\n\
             == Name ==\n{FORMED}\n== History ==\n=== Flag controversy ===\n{JOINED}\n\
             === Line-up changes ===\n{PARTED}\n=== 2002–2004: New members ===\n{JOINED}"
        );
        let brief = format!("A band.\n{history}");
        assert_eq!(told(&brief), ["A band.", FORMED, PARTED, JOINED]);
        // One that says enough is left alone.
        let long = "They played. ".repeat(24);
        assert_eq!(told(&format!("{long}\n{history}")), [long.trim()]);
        // And so is an album's, however short.
        let album = article(&page("Album", &brief), Kind::Album).expect("an article");
        assert_eq!(album.texts[0].text, "A band.");
    }

    #[test]
    fn a_biography_stops_at_a_paragraph_once_it_is_not_brief() {
        let lengths = |paragraphs: &[usize]| {
            let paragraphs: Vec<_> = paragraphs
                .iter()
                .map(|len| format!("{}.", "a".repeat(len - 1)))
                .collect();
            let extract = format!(
                "A band.\n== History ==\n{}\n== Style ==\n{FORMED}",
                paragraphs.join("\n")
            );
            told(&extract).iter().map(String::len).collect::<Vec<_>>()
        };
        assert_eq!(lengths(&[600, 600, 600]), [7, 600, 600]);
        assert_eq!(lengths(&[600, 200, 600]), [7, 600, 200, 600]);
        assert_eq!(lengths(&[100, 100]), [7, 100, 100, FORMED.len()]);
        // Still brief, so what does not fit is cut at a sentence.
        let sentence = "He met R. Kelly in St. Ives and said \"No. Never.\" to him. ";
        let extract = format!(
            "A band.\n== History ==\n{FORMED}\n{}\n{JOINED}",
            sentence.repeat(40)
        );
        let told = told(&extract);
        assert_eq!((told.len(), told[1].as_str()), (3, FORMED));
        assert!(told[2].ends_with("to him."), "{}", told[2]);
        assert!((1400..1500).contains(&told.join("\n").len()));
    }

    #[test]
    fn a_heading_is_of_lists_only_where_all_of_it_is() {
        for heading in [
            "Band members",
            "Awards and nominations",
            "Notes & references",
        ] {
            assert!(listed(heading), "{heading}");
        }
        for heading in [
            "",
            "History and members",
            "Background and line-up",
            // Its lists are told by their lines, and some of these are prose.
            "Albums",
            "2002–2004: New members",
        ] {
            assert!(!listed(heading), "{heading}");
        }
    }

    #[test]
    fn a_paragraph_is_told_from_an_item_and_from_a_quotation() {
        let unended = "On 18 April 2011 The Ultra Girls released their debut UK single \"Girls Will Be Girls\"";
        let titled =
            "\"Girls Will Be Girls\" was their first single, and a critic called it \"no hit.\"";
        for line in [FORMED, PARTED, unended, titled] {
            assert_eq!(paragraphs(line).collect::<Vec<_>>(), [line]);
        }
        for line in [
            "Help!",
            "Ann (born 1951) – voice, guitar, violin, bowed psaltery, dulcimer, bones and English concertina",
            "The members of the band, who were drawn from others in and around the city of Leeds, were:",
            "\"Every track is a warm breeze to counter the chill of daily life.\"",
            "“We called it \"Help\" because we needed some, and nobody came.”",
        ] {
            assert_eq!(paragraphs(line).count(), 0, "{line}");
        }
        // The words of whoever the next line names.
        let text =
            format!("{FORMED}\n{JOINED}\n— Ann, to a magazine in the spring of 2002.\n{PARTED}");
        assert_eq!(paragraphs(&text).collect::<Vec<_>>(), [FORMED, PARTED]);
    }

    #[test]
    fn a_heading_names_a_controversy_only_where_it_is_the_artists_own() {
        for heading in [
            "Controversies",
            "Politics and controversy",
            "Legal issues",
            "Violence and legal difficulties",
            "Antisemitism and Nazism",
            "Abuse allegations",
            "2023 misconduct allegation",
            "Racist comments",
            "Racist comments and support for a party",
            "Sexual offences and other criminal activity",
            "Criminal conviction",
            "Lawsuits",
            "Controversy over a video, false accusation threats, and defamation lawsuit",
            "2011 Fox & Friends controversy",
        ] {
            assert!(controversial(heading, &[]), "{heading}");
        }
        for heading in [
            "",
            "Politics",
            "Public image",
            "Anti-racist activism",
            "Campaign against antisemitism",
            "Sexual harassment allegations against Lars von Trier",
            "Anti-racist work",
            "Scandal",
            "Assault and recovery",
            "Arrest and imprisonment",
            "Religious convictions",
            "Lawsuits and financial troubles",
            "Aesthetics, image and controversy",
            "Controversies, Revolver and final tour",
        ] {
            assert!(!controversial(heading, &[]), "{heading}");
        }
        assert!(!controversial("Murder conviction", &["Death", "Trial"]));
        assert!(controversial("Murder conviction", &["Later life"]));
    }

    /// What is given from one chapter of the article on Dan Smith.
    fn charge(heading: &str, chapter: &str) -> Option<String> {
        let extract =
            format!("A singer.\n== {heading} ==\n{chapter}\n== Later ==\nHe was accused.");
        let mut found = in_chapters(&page("Dan Smith", &extract));
        assert!(found.len() < 2);
        found.pop().map(|found| found.text)
    }

    #[test]
    fn a_chapter_that_names_a_charge_gives_what_it_says_of_it() {
        let heading = "2017: Fifth album, allegations and tour";
        assert_eq!(
            charge(
                heading,
                "They grew accustomed to acclaim for Allegiance.\nCat alleged that he had hurt her.\n\
                 The case was settled.\nThe tour was cancelled.\nHe dismissed his drummer.\n\
                 Smith called it false, and filed a lawsuit.\nHe rested."
            )
            .as_deref(),
            Some(
                "Cat alleged that he had hurt her.\nThe case was settled.\n\
                 Smith called it false, and filed a lawsuit."
            )
        );
        assert_eq!(charge(heading, "He toured."), None);
        assert_eq!(
            charge(
                heading,
                "=== Statement ===\nCat said he abused her.\n=== Response ===\nHe denied it."
            )
            .as_deref(),
            Some("Cat said he abused her.\nHe denied it.")
        );
    }

    #[test]
    fn a_chapter_is_read_only_for_a_charge_against_the_artist() {
        let told = "Cat was accused of nothing, and he of abuse.";
        for (heading, given) in [
            ("2017: Fifth album and allegations against Smith", true),
            (
                "2019: Tour against knife crime, misconduct allegations",
                true,
            ),
            ("2017–2019: Tour and accusations", true),
            ("2017: Allegations against a promoter", false),
            ("2017: Fifth album and cancelled dates", false),
            ("2017–2018: Lawsuit and tour", false),
            ("2018–2019: Racist abuse, third album and tour", false),
        ] {
            assert_eq!(charge(heading, told).is_some(), given, "{heading}");
        }
        let accuser = "In October Smith alleged that a producer had abused him.";
        assert_eq!(charge("2017: Abuse allegations and tour", accuser), None);
    }

    #[test]
    fn a_charge_is_not_in_the_biography_too() {
        let extract = format!(
            "Two.\n== 2017: Debut and allegations ==\n{FORMED}\nCat alleged that they had stolen from her."
        );
        assert_eq!(told(&extract), ["Two.", FORMED]);
    }

    #[test]
    fn a_chapter_of_a_career_is_not_a_controversy() {
        for heading in [
            "2009–2012: Third album, lawsuit and world tour",
            "2021–present: Side projects, Israel controversy and return to touring",
            "1980–1983: Dirty Mind, Controversy, and 1999",
            "First abuse accusations and first marriage (1993–1995)",
            "Since 2022: Controversy",
            "Controversies (2001-02)",
            "Allegations (2019 – present)",
        ] {
            assert!(!controversial(heading, &[]), "{heading}");
        }
        assert!(controversial("Controversy over a song (1992)", &[]));
    }

    #[test]
    fn a_controversy_holds_its_subsections_and_nothing_after_them() {
        let found = article(&page("Band", ARTICLE), Kind::Artist).expect("an article");
        let [controversy] = &found.controversies[..] else {
            panic!("one section is about controversies");
        };
        assert_eq!(controversy.text, "It was worn.\nIt went ahead.");
        assert_eq!(
            controversy.url,
            "https://en.wikipedia.org/wiki/Band#Controversies"
        );
        assert_eq!(controversy.as_of.as_deref(), Some("2026-12-01"));
    }

    #[test]
    fn an_article_is_about_a_controversy_of_the_artist_it_names() {
        for (title, artist) in [
            (
                "1993 Michael Jackson sexual abuse allegations",
                "Michael Jackson",
            ),
            ("Trial of Michael Jackson", "Michael Jackson"),
            ("Joni Mitchell blackface controversy", "Joni Mitchell"),
            (
                "Sexual assault allegations against Kanye West",
                "Kanye West",
            ),
        ] {
            assert!(own_dispute(title, artist), "{title}");
        }
        for (title, artist) in [
            ("Controversy (Prince album)", "Prince (musician)"),
            (
                "Super Bowl XXXVIII halftime show controversy",
                "Janet Jackson",
            ),
            ("Murder of John Lennon", "John Lennon"),
            ("Kanye West–Taylor Swift feud", "Taylor Swift"),
            ("Michael Jackson", "Michael Jackson"),
            ("Kanye West allegations against Adidas", "Kanye West"),
        ] {
            assert!(!own_dispute(title, artist), "{title}");
        }
        assert!(aspect("Political views of Nicki Minaj", "Nicki Minaj"));
        assert!(aspect("Public image of Eminem", "Eminem"));
        assert!(!aspect("Public image of Eminem", "D12"));
        assert!(!aspect("Eminem albums discography", "Eminem"));
    }

    #[test]
    fn an_article_that_a_given_section_summarises_is_told_apart() {
        let noted = wikitext::noted(
            "== Name ==\n{{further|Ann Ode school controversy}}\n\
             == Controversies ==\nLong.\n=== School ===\n{{main|Ann Ode–School controversy}}\n\
             == 1999–2001: Third ==\n{{main|Third (album)|Ann Ode flag controversy}}",
        );
        let written = sections(
            "== Name ==\nShort.\n== Controversies ==\nLong.\n=== School ===\nIt was a school.\n\
             == 1999–2001: Third ==\nLong.",
        );
        let (given, others) = disputes(&noted, &written, "Ann Ode");
        assert_eq!(given, ["Ann Ode–School controversy"]);
        assert_eq!(
            others,
            ["Ann Ode school controversy", "Ann Ode flag controversy"]
        );
    }

    #[test]
    fn a_section_with_only_a_note_leaves_the_controversy_to_its_article() {
        let noted = wikitext::noted(
            "== Controversies ==\n=== School ===\n{{main|Ann Ode school controversy}}\n\
             === Flag ===\n{{main|Ann Ode flag controversy}}\nIt was red.",
        );
        let written = sections("== Controversies ==\n=== School ===\n=== Flag ===\nIt was red.");
        let (given, others) = disputes(&noted, &written, "Ann Ode");
        assert_eq!(given, ["Ann Ode flag controversy"]);
        assert_eq!(others, ["Ann Ode school controversy"]);
    }

    #[test]
    fn each_side_of_an_artist_is_read_once_and_only_so_many() {
        let noted = wikitext::noted(
            "== Life ==\n{{main|Personal life of Ann Ode}}\n== Image ==\n\
             {{main|Public image of Ann Ode|Personal life of Ann Ode}}\n\
             == Views ==\n{{see also|Views of Bob|Political views of Ann Ode|Views of Ann Ode}}",
        );
        assert_eq!(
            aspects(&noted, "Ann Ode"),
            [
                "Personal life of Ann Ode",
                "Public image of Ann Ode",
                "Political views of Ann Ode"
            ]
        );
    }

    #[test]
    fn a_title_that_leads_to_a_wider_article_gives_nothing() {
        let query = json!({
            "redirects": [
                {"from": "Ann Ode–School controversy", "to": "Ann Ode school controversy"},
                {"from": "Ann Ode awards controversy", "to": "2009 Awards"}
            ],
            "pages": [
                page("Ann Ode school controversy", "It was about a school."),
                page("2009 Awards", "The 2009 Awards were given."),
                page("Ann Ode flag controversy", "It was about a flag.\n== Flag ==\nRed."),
                {"title": "Ann Ode lyrics controversy", "missing": true}
            ]
        });
        let others = [
            "Ann Ode school controversy",
            "Ann Ode awards controversy",
            "Ann Ode flag controversy",
            "Ann Ode flag controversy",
            "Ann Ode lyrics controversy",
        ];
        let found = openings(&query, &["Ann Ode–School controversy"], &others, "Ann Ode");
        let [flag] = &found[..] else {
            panic!("one article is new: {found:?}");
        };
        assert_eq!(flag.heading, "Ann Ode flag controversy");
        assert_eq!(flag.text, "It was about a flag.");
        assert_eq!(
            flag.url,
            "https://en.wikipedia.org/wiki/Ann_Ode_flag_controversy"
        );
    }

    #[test]
    fn a_missing_page_is_nothing() {
        for kind in [Kind::Artist, Kind::Album] {
            assert_eq!(article(&json!({"title": "X", "missing": true}), kind), None);
            assert_eq!(article(&Value::Null, kind), None);
        }
    }
}
