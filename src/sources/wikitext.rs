//! What only a Wikipedia article's source has: its reviews, and the articles
//! its sections point to.
//!
//! An album's article has one or two `{{Album ratings}}` tables, each row a
//! publication, a score and a citation:
//!
//! ```text
//! | rev1 = ''[[Chicago Tribune]]''
//! | rev1score = {{Rating|3.5|4}}<ref name="Tribreview"/>
//! ```
//!
//! The citation, there or wherever in the article it is defined, holds the
//! review's address, critic and date. People write these by hand, so a row
//! that cannot be read is left out and the rest are kept. The critic's words, if
//! the article quotes any, are found by [`quotations`].

use std::collections::{HashMap, HashSet};
use std::panic::{self, AssertUnwindSafe};

use jiff::fmt::strtime;

use super::quotations::{self, Keys};
use crate::model::Review;

const TABLES: &[&str] = &["music ratings", "album ratings", "album reviews"];
/// Rows a table may have; the template itself stops at 15.
const MAX_ROWS: usize = 30;
/// Where a citation says what publication it is of.
const WORKS: [&str; 8] = [
    "encyclopedia",
    "journal",
    "magazine",
    "newspaper",
    "periodical",
    "publisher",
    "website",
    "work",
];

pub fn reviews(source: &str, article: &str) -> Vec<Review> {
    let source = without(source, "<!--", "-->");
    let citations = citations(&source);
    let mut reviews: Vec<(Review, Keys)> = Vec::new();
    for table in templates(&source).filter(|t| TABLES.contains(&t.name.as_str())) {
        // Aggregators have parameters of their own.
        for (key, publication, best) in [
            ("mc", "Metacritic", 100.0),
            ("adm", "AnyDecentMusic?", 10.0),
        ] {
            if let Some(cell) = table.get(key)
                && let Some((mut review, _)) = review(publication.into(), cell, &citations, article)
            {
                review.best = review.score.and(review.best.or(Some(best)));
                // An average has nobody's words.
                reviews.push((review, Keys::new()));
            }
        }
        for row in 1..=MAX_ROWS {
            let name = table.get(&format!("rev{row}")).map(text);
            let cell = table.get(&format!("rev{row}score"));
            if let (Some(name), Some(cell)) = (name, cell)
                && !name.is_empty()
            {
                reviews.extend(verdicts(&name, cell, &citations, article));
            }
        }
    }
    // The scores are worth having whatever becomes of this.
    if !survived(|| quotations::give(&mut reviews, &source, &citations, &works(&source))) {
        tracing::error!(
            article,
            "could not look for what critics are quoted as saying"
        );
    }
    reviews.into_iter().map(|(review, _)| review).collect()
}

/// Whether some work was finished, and did not panic. What it had changed by
/// then stays so.
fn survived(work: impl FnOnce()) -> bool {
    panic::catch_unwind(AssertUnwindSafe(work)).is_ok()
}

/// The publications an article on an album cites, books among them, less the
/// artist and the album, whose own site and sleeve notes can be cited as such.
fn works(source: &str) -> HashSet<String> {
    let about = templates(source).find(|t| t.name == "infobox album");
    let own: Vec<String> = about
        .iter()
        .flat_map(|t| [t.get("artist"), t.get("name")])
        .flatten()
        .map(text)
        .collect();
    // Short citations have the full ones in a list, outside any reference.
    templates(source)
        .filter(|t| t.name.starts_with("cit"))
        .flat_map(|t| {
            let is_book = t.name == "cite book" || t.get("isbn").is_some();
            let title = is_book.then_some("title");
            let named: Vec<String> = WORKS
                .into_iter()
                .chain(title)
                .filter_map(|key| t.get(key).map(text))
                .collect();
            named
        })
        .map(|name| quotations::loosely(&name).to_string())
        // `work=music` is no name.
        .filter(|name| name.contains(|c: char| c.is_uppercase() || c.is_ascii_digit()))
        .filter(|name| !own.iter().any(|own| quotations::loosely(own) == name))
        .collect()
}

/// A publication that reviewed the album twice has both scores in one cell, a
/// line each. Any other line break is part of a single verdict.
fn verdicts(
    publication: &str,
    cell: &str,
    citations: &HashMap<String, String>,
    article: &str,
) -> Vec<(Review, Keys)> {
    let read = |cell: &str| review(publication.to_string(), cell, citations, article);
    let each: Option<Vec<_>> = lines(cell)
        .into_iter()
        .map(|line| read(line).filter(|(r, _)| r.score.is_some()))
        .collect();
    each.unwrap_or_else(|| read(cell).into_iter().collect())
}

/// `cell` divided at each `<br>`, however it is written.
fn lines(cell: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut rest = cell;
    let lower = cell.to_ascii_lowercase();
    while let Some(at) = lower[cell.len() - rest.len()..].find("<br")
        && let Some(len) = rest[at..].find('>')
    {
        lines.push(&rest[..at]);
        rest = &rest[at + len + 1..];
    }
    lines.push(rest);
    lines
}

fn review(
    publication: String,
    cell: &str,
    citations: &HashMap<String, String>,
    article: &str,
) -> Option<(Review, Keys)> {
    let refs = refs(cell);
    let mut verdict = cell.to_string();
    for r in &refs {
        verdict = verdict.replace(r.whole, "");
    }
    let (verdict, linked) = unlinked(&verdict);
    let (rating, score, best) = rating(&verdict);
    let citation = refs
        .iter()
        .find_map(|r| match r.content {
            Some(content) => Some(content.to_string()),
            None => citations.get(r.name?).cloned(),
        })
        .map(|content| cite(&content))
        .unwrap_or_default();
    let url = citation.url.or(linked);
    if rating.is_none() && url.is_none() {
        return None;
    }
    let cited = refs
        .iter()
        .flat_map(|r| keys(r, citations))
        .flatten()
        .chain(
            templates(cell)
                .filter(|t| quotations::SHORT.contains(&t.name.as_str()))
                .map(|t| short(&t)),
        )
        .collect();
    let review = Review {
        publication,
        // A review cited from a printed magazine has no address of its own.
        url: url.unwrap_or_else(|| article.to_string()),
        rating,
        score,
        best,
        author: citation.author,
        published_at: citation.date,
        ..Review::default()
    };
    Some((review, cited))
}

/// What each of the things in a citation has in common with another citation of
/// the same: the name both go by, the address, or for something printed all that
/// is said of it.
pub fn keys(cited: &Ref<'_>, citations: &HashMap<String, String>) -> Vec<Keys> {
    let name: Keys = cited
        .name
        .filter(|name| !name.is_empty())
        .map(|name| format!("name:{name}"))
        .into_iter()
        .collect();
    let content = cited
        .content
        .or_else(|| citations.get(cited.name?).map(String::as_str));
    let mut each = Vec::new();
    for t in content.into_iter().flat_map(templates) {
        let key = if quotations::SHORT.contains(&t.name.as_str()) {
            Some(short(&t))
        } else if !t.name.starts_with("cit") {
            continue;
        } else if let Some(url) = t.get("url").filter(|url| !url.is_empty()) {
            let url = url.split_once("://").map_or(url, |(_, rest)| rest);
            let url = url.trim_start_matches("www.").trim_end_matches('/');
            Some(format!("url:{url}"))
        } else {
            printed(&t)
        };
        each.push(name.iter().cloned().chain(key).collect());
    }
    if each.is_empty() {
        each.push(name);
    }
    each
}

/// All that a citation says of something with no address, or nothing where
/// that is as true of another article in the same issue.
fn printed(citation: &Template) -> Option<String> {
    let said = |keys: &[&str]| -> Vec<String> {
        keys.iter()
            .map(|key| citation.get(key).map(text).unwrap_or_default())
            .collect()
    };
    let any = |keys: &[&str]| said(keys).iter().any(|value| !value.is_empty());
    let authors = ["author", "author1", "first", "first1", "last", "last1"];
    let issue = ["date", "issue", "number", "volume", "year"];
    let place = ["chapter", "page", "pages", "title"];
    let told = any(&place) || (any(&authors) && any(&issue));
    let all = [&authors[..], &issue, &place, &WORKS].concat();
    told.then(|| format!("print:{}|{}", citation.name, said(&all).join("|")).to_lowercase())
}

/// A citation by author and year, whatever the page.
pub fn short(template: &Template) -> String {
    let said: Vec<&str> = template.unnamed().collect();
    format!("short:{}", said.join("|")).to_lowercase()
}

/// A verdict without the links older articles give in place of a citation, and
/// where the first of them leads: `8/10 [https://zine.example/r link]`. A
/// link's words stay where they were if they are a score, or all there is.
fn unlinked(cell: &str) -> (String, Option<String>) {
    // What a footnote links to is not the review.
    let mut own = cell.to_string();
    while let Some(note) = note(&own) {
        own.replace_range(note, "");
    }
    let mut url = None;
    let mut worded = |keep: &dyn Fn(&str) -> bool| {
        let mut verdict = String::with_capacity(own.len());
        let mut rest = own.as_str();
        while let Some(link) = link(rest) {
            verdict.push_str(link.before);
            if keep(link.words) {
                verdict.push_str(link.words);
            }
            url = url.take().or_else(|| address(super::plain(link.url)));
            rest = link.after;
        }
        verdict.push_str(rest);
        // What stood around words that are gone.
        ["()", "( )", "''''"]
            .iter()
            .fold(verdict, |verdict, empty| verdict.replace(empty, ""))
    };
    let mut verdict = worded(&is_score);
    if rating(&verdict).0.is_none() {
        verdict = worded(&|words| !is_label(words));
    }
    let archived = templates(&own)
        .find(|t| t.name == "webarchive")
        .and_then(|t| address(text(t.get("url")?)));
    let is_dead = templates(&own).any(|t| DEAD.contains(&t.name.as_str()));
    (verdict, archived.or(url.filter(|_| !is_dead)))
}

const DEAD: [&str; 4] = ["broken link", "dead", "dead link", "deadlink"];
const FOOTNOTES: [&str; 5] = ["efn", "efn-ua", "notetag", "refn", "note"];

/// Where the first footnote written as a template is.
fn note(cell: &str) -> Option<std::ops::Range<usize>> {
    cell.match_indices("{{").find_map(|(at, _)| {
        let inner = &cell[at + 2..];
        let name = inner.split(['|', '}']).next()?.trim().to_lowercase();
        let end = closing(inner, BRACES)?;
        FOOTNOTES
            .contains(&name.as_str())
            .then_some(at..at + 2 + end + 2)
    })
}

/// Whether a link's words name the link and say nothing of the record.
fn is_label(words: &str) -> bool {
    // Text leaves these out.
    if templates(words).any(|t| ["rating", "rating-christgau", "stars"].contains(&t.name.as_str()))
    {
        return false;
    }
    let words = text(words).to_lowercase();
    let words = words.trim_matches(['(', ')', ' ']);
    let mut parts = words.split(['/', '-', '.']);
    let is_date = date(words).is_some()
        || (parts.clone().count() == 3
            && parts.all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit())));
    is_date || ["", "archive", "archived", "link", "review", "source"].contains(&words)
}

fn is_score(words: &str) -> bool {
    let (printed, score, best) = rating(words);
    let is_grade = printed.is_some_and(|printed| christgau(&printed) == Some(&printed));
    !is_label(words) && (is_grade || score.and(best).is_some())
}

/// A link to another site: `[https://zine.example/r words]`.
struct Link<'a> {
    before: &'a str,
    url: &'a str,
    words: &'a str,
    after: &'a str,
}

fn link(markup: &str) -> Option<Link<'_>> {
    let at = ["[http://", "[https://"]
        .iter()
        .filter_map(|open| markup.find(open))
        .min()?;
    let inner = &markup[at + 1..];
    let end = inner.find(']')?;
    let (url, words) = inner[..end]
        .split_once(char::is_whitespace)
        .unwrap_or((&inner[..end], ""));
    Some(Link {
        before: &markup[..at],
        url,
        words,
        after: &inner[end + 1..],
    })
}

/// What Robert Christgau's marks stand for, which the template draws.
fn christgau(mark: &str) -> Option<&str> {
    Some(match mark {
        "hm1" => "1-star Honorable Mention",
        "hm2" => "2-star Honorable Mention",
        "hm3" => "3-star Honorable Mention",
        "neither" | "Neither" => "Neither",
        "cut" | "Cut" => "Choice Cut",
        "dud" | "Dud" => "Dud",
        _ => {
            let (grade, sign) = mark.split_at_checked(1)?;
            let is_grade = ["A", "B", "C", "D", "E"].contains(&grade);
            return (is_grade && ["", "+", "-"].contains(&sign)).then_some(mark);
        }
    })
}

/// A verdict as printed, and as a number out of another where it is one.
fn rating(cell: &str) -> (Option<String>, Option<f64>, Option<f64>) {
    let mark = templates(cell)
        .find(|t| t.name == "rating-christgau")
        .and_then(|t| christgau(t.get("1")?.trim()).map(str::to_string));
    if mark.is_some() {
        return (mark, None, None);
    }
    let stars = templates(cell).find(|t| matches!(t.name.as_str(), "rating" | "stars"));
    let printed = match &stars {
        Some(t) => {
            let score = t.get("1").unwrap_or_default().trim();
            let best = t.get("2").map_or("5", str::trim);
            format!("{score}/{best}")
        }
        None => {
            let printed = text(cell);
            // `(5.1/10)`, but not `(A) or (B)`, nor the year in `(1998)`.
            let inner = printed
                .strip_prefix('(')
                .and_then(|rest| rest.strip_suffix(')'))
                .filter(|inner| match inner.split_once(')') {
                    Some((before, _)) => before.contains('('),
                    None => inner.parse::<f64>().is_err(),
                });
            inner.map_or(printed.as_str(), str::trim).to_string()
        }
    };
    if printed.is_empty() {
        return (None, None, None);
    }
    let number = |s: &str| s.trim().parse::<f64>().ok().filter(|n| n.is_finite());
    let (score, best) = if let Some((score, best)) = printed.split_once('/') {
        // Words can follow: `4/5 stars`.
        let best = best.trim_start();
        let end = best.find(|c: char| !c.is_ascii_digit() && c != '.');
        // Without its maximum a score cannot be read.
        match number(&best[..end.unwrap_or(best.len())]) {
            Some(best) => (number(score), Some(best)),
            None => (None, None),
        }
    } else if let Some(percent) = printed.strip_suffix('%') {
        (number(percent), Some(100.0))
    } else {
        (number(&printed), None)
    };
    match (score, best) {
        (Some(score), Some(best)) if best > 0.0 && (0.0..=best).contains(&score) => {
            (Some(printed), Some(score), Some(best))
        }
        (Some(score), None) => (Some(printed), Some(score), None),
        // Stars that are not numbers are a mistake, not a verdict.
        _ if stars.is_some() => (None, None, None),
        _ => (Some(printed), None, None),
    }
}

#[derive(Default)]
struct Citation {
    url: Option<String>,
    author: Option<String>,
    date: Option<String>,
}

fn cite(content: &str) -> Citation {
    let template = templates(content).find(|t| t.name.starts_with("cit"));
    let Some(t) = template else {
        let url = content.find("http").map(|at| {
            let end = content[at..]
                .find(|c: char| c.is_whitespace() || matches!(c, ']' | '|' | '}' | '<'))
                .map_or(content.len(), |len| at + len);
            content[at..end].to_string()
        });
        return Citation {
            url: url.and_then(address),
            ..Citation::default()
        };
    };
    let field = |names: &[&str]| {
        names
            .iter()
            .find_map(|name| t.get(name).map(text).filter(|v| !v.is_empty()))
    };
    // Unless the original is said to be live it is dead, or somebody else's.
    let live = field(&["url-status"]).is_some_and(|s| s == "live");
    let archived = field(&["archive-url", "archiveurl"]).filter(|_| !live);
    let author = field(&["last", "last1"]).map(|last| match field(&["first", "first1"]) {
        Some(first) => format!("{first} {last}"),
        None => last,
    });
    Citation {
        url: archived.or_else(|| field(&["url"])).and_then(address),
        author: author.or_else(|| field(&["author", "author1"])),
        date: field(&["date", "year"]).and_then(|d| date(&d)),
    }
}

fn address(url: String) -> Option<String> {
    (url.starts_with("https://") || url.starts_with("http://")).then_some(url)
}

/// A date as precisely as it was written.
fn date(written: &str) -> Option<String> {
    for format in ["%d %B %Y", "%B %d, %Y", "%Y-%m-%d", "%d %b %Y", "%b %d, %Y"] {
        if let Ok(date) = strtime::parse(format, written).and_then(|t| t.to_date()) {
            return Some(date.to_string());
        }
    }
    for format in ["%B %Y", "%b %Y"] {
        if let Ok(t) = strtime::parse(format, written)
            && let (Some(year), Some(month)) = (t.year(), t.month())
        {
            return Some(format!("{year:04}-{month:02}"));
        }
    }
    (written.len() == 4 && written.bytes().all(|b| b.is_ascii_digit())).then(|| written.to_string())
}

/// The notes in a section that point to an article on its subject.
const NOTES: &[&str] = &[
    "main",
    "main article",
    "further",
    "further information",
    "see also",
];

/// A section, and the articles its notes point to.
pub struct Noted {
    /// 1 for the opening, 2 for `== Heading ==`, and so on.
    pub level: usize,
    pub heading: String,
    pub articles: Vec<String>,
}

pub fn noted(source: &str) -> Vec<Noted> {
    let source = without(source, "<!--", "-->");
    let mut sections = vec![(1, String::new(), 0..source.len())];
    let mut at = 0;
    for line in source.split_inclusive('\n') {
        if let Some((level, heading)) = heading(line.trim()) {
            if let Some((_, _, body)) = sections.last_mut() {
                body.end = at;
            }
            sections.push((level, text(heading), at + line.len()..source.len()));
        }
        at += line.len();
    }
    sections
        .into_iter()
        .map(|(level, heading, body)| Noted {
            level,
            heading,
            articles: templates(&source[body])
                .filter(|t| NOTES.contains(&t.name.as_str()))
                .flat_map(|t| t.fields)
                // The named ones say how to show the others.
                .filter(|(key, _)| key.bytes().all(|b| b.is_ascii_digit()))
                .filter_map(|(_, title)| {
                    let title = title.split(['#', '{']).next()?.trim().replace('_', " ");
                    (!title.is_empty()).then_some(title)
                })
                .collect(),
        })
        .collect()
}

/// The level and words of a line that is a heading, in an article's source or
/// its plain text.
pub fn heading(line: &str) -> Option<(usize, &str)> {
    let level = line.bytes().take_while(|b| *b == b'=').count();
    (level >= 2 && line.len() > 2 * level && line.ends_with(&line[..level]))
        .then(|| (level, line[level..line.len() - level].trim()))
}

pub struct Template {
    /// In lower case.
    pub name: String,
    /// In lower case, or a position from 1 where unnamed.
    fields: Vec<(String, String)>,
}

impl Template {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// The values that have a position and no name.
    pub fn unnamed(&self) -> impl Iterator<Item = &str> {
        self.fields
            .iter()
            .filter(|(key, _)| key.bytes().all(|b| b.is_ascii_digit()))
            .map(|(_, value)| value.as_str())
    }
}

/// Every template in `source`, those inside others included.
pub fn templates(source: &str) -> impl Iterator<Item = Template> {
    source.match_indices("{{").filter_map(|(at, _)| {
        let inner = &source[at + 2..];
        // A name is short; most templates are passed over without being read.
        let name = inner.split(['|', '}', '\n', '{']).next()?.trim();
        let body = &inner[..closing(inner, BRACES)?];
        let mut fields = Vec::new();
        let mut position = 0;
        for part in split(body).into_iter().skip(1) {
            match part.split_once('=') {
                Some((key, value)) if !key.contains(['{', '[', '<']) => {
                    fields.push((key.trim().to_lowercase(), value.trim().to_string()));
                }
                _ => {
                    position += 1;
                    fields.push((position.to_string(), part.trim().to_string()));
                }
            }
        }
        Some(Template {
            name: name.to_lowercase().replace('_', " "),
            fields,
        })
    })
}

/// The marks around a template, and those around a link.
pub const BRACES: [&str; 2] = ["{{", "}}"];
pub const BRACKETS: [&str; 2] = ["[[", "]]"];

/// Where the marks opened just before `inner` close.
pub fn closing(inner: &str, [open, close]: [&str; 2]) -> Option<usize> {
    let bytes = inner.as_bytes();
    let (mut depth, mut i) = (1, 0);
    while i + 1 < bytes.len() {
        let mark = &bytes[i..i + 2];
        if mark == open.as_bytes() {
            depth += 1;
            i += 2;
        } else if mark == close.as_bytes() {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    None
}

/// Splits a template at its own `|`s, not those of links and templates in it.
fn split(body: &str) -> Vec<&str> {
    let bytes = body.as_bytes();
    let (mut parts, mut start, mut depth, mut i) = (Vec::new(), 0, 0usize, 0);
    while i < bytes.len() {
        match bytes.get(i..i + 2) {
            Some(b"{{" | b"[[") => {
                depth += 1;
                i += 2;
                continue;
            }
            Some(b"}}" | b"]]") => {
                depth = depth.saturating_sub(1);
                i += 2;
                continue;
            }
            _ => {}
        }
        if bytes[i] == b'|' && depth == 0 {
            parts.push(&body[start..i]);
            start = i + 1;
        }
        i += 1;
    }
    parts.push(&body[start..]);
    parts
}

pub struct Ref<'a> {
    pub whole: &'a str,
    pub name: Option<&'a str>,
    /// `None` for `<ref name="x"/>`, which points at a definition elsewhere.
    pub content: Option<&'a str>,
}

pub fn refs(source: &str) -> Vec<Ref<'_>> {
    let mut refs = Vec::new();
    let mut from = 0;
    while let Some(at) = source[from..].find("<ref").map(|i| from + i) {
        let Some(tag_end) = source[at..].find('>').map(|i| at + i) else {
            break;
        };
        let attributes = &source[at + 4..tag_end];
        // `<references>` is another tag.
        if !attributes.is_empty() && !attributes.starts_with([' ', '/', '\n']) {
            from = tag_end;
            continue;
        }
        let name = attributes.split_once("name").and_then(|(_, rest)| {
            let rest = rest.trim_start().strip_prefix('=')?.trim_start();
            match rest.chars().next()? {
                quote @ ('"' | '\'') => rest[1..].split(quote).next(),
                _ => rest.split([' ', '/']).next(),
            }
        });
        let (end, content) = if attributes.ends_with('/') {
            (tag_end + 1, None)
        } else {
            let Some(close) = source[tag_end..].find("</ref>").map(|i| tag_end + i) else {
                break;
            };
            (close + "</ref>".len(), Some(&source[tag_end + 1..close]))
        };
        refs.push(Ref {
            whole: &source[at..end],
            name: name.map(str::trim),
            content,
        });
        from = end;
    }
    refs
}

/// The citations defined in an article, by name.
fn citations(source: &str) -> HashMap<String, String> {
    refs(source)
        .into_iter()
        .filter_map(|r| Some((r.name?.to_string(), r.content?.to_string())))
        .collect()
}

/// Wiki markup as the text it shows; templates show nothing.
fn text(markup: &str) -> String {
    let mut out = String::with_capacity(markup.len());
    let mut rest = markup;
    while let Some(at) = rest.find("{{") {
        out.push_str(&rest[..at]);
        let inner = &rest[at + 2..];
        rest = closing(inner, BRACES).map_or("", |end| &inner[end + 2..]);
    }
    out.push_str(rest);

    let mut shown = String::with_capacity(out.len());
    let mut rest = out.as_str();
    while let Some(at) = rest.find("[[") {
        shown.push_str(&rest[..at]);
        let inner = &rest[at + 2..];
        let end = inner.find("]]").unwrap_or(inner.len());
        let link = &inner[..end];
        shown.push_str(link.rsplit('|').next().unwrap_or(link));
        rest = inner.get(end + 2..).unwrap_or("");
    }
    shown.push_str(rest);

    let mut out = String::with_capacity(shown.len());
    let mut rest = shown.as_str();
    while let Some(link) = link(rest) {
        out.push_str(link.before);
        out.push_str(if link.words.trim().is_empty() {
            let host = link.url.split('/').nth(2).unwrap_or(link.url);
            host.trim_start_matches("www.")
        } else {
            link.words
        });
        rest = link.after;
    }
    out.push_str(rest);
    super::plain(&out.replace("'''", "").replace("''", ""))
}

fn without(source: &str, open: &str, close: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut rest = source;
    while let Some(at) = rest.find(open) {
        out.push_str(&rest[..at]);
        rest = rest[at..]
            .find(close)
            .map_or("", |end| &rest[at + end + close.len()..]);
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARTICLE: &str = "https://en.wikipedia.org/wiki/OK_Computer";
    const SOURCE: &str = include_str!("../fixtures/ok_computer.wiki");

    fn from<'a>(reviews: &'a [Review], publication: &str) -> &'a Review {
        reviews
            .iter()
            .find(|r| r.publication == publication)
            .unwrap_or_else(|| panic!("no review from {publication}"))
    }

    #[test]
    fn every_row_of_both_tables_is_read() {
        let reviews = reviews(SOURCE, ARTICLE);
        assert_eq!(reviews.len(), 20);
        let tribune = from(&reviews, "Chicago Tribune");
        assert_eq!(tribune.rating.as_deref(), Some("3.5/4"));
        assert_eq!((tribune.score, tribune.best), (Some(3.5), Some(4.0)));
        assert_eq!(from(&reviews, "Pitchfork").score, Some(10.0));
    }

    #[test]
    fn two_scores_in_one_cell_are_two_reviews() {
        let source = r#"{{Album ratings
| rev1 = ''[[Pitchfork (website)|Pitchfork]]''
| rev1score = 8.1/10 <small>(1998)</small><ref>{{cite web|url=https://p.example/1998|date=1998}}</ref><BR />9.3/10 <small>(2017)</small><ref>{{cite web|url=https://p.example/2017|date=2017}}</ref>
| rev2 = Q
| rev2score = 4/5<br>(reissue)
}}"#;
        let reviews = reviews(source, ARTICLE);
        let scores: Vec<_> = reviews.iter().map(|r| (r.score, r.url.as_str())).collect();
        assert_eq!(
            scores,
            [
                (Some(8.1), "https://p.example/1998"),
                (Some(9.3), "https://p.example/2017"),
                (Some(4.0), ARTICLE),
            ]
        );
        assert_eq!(reviews[0].rating.as_deref(), Some("8.1/10 (1998)"));
    }

    #[test]
    fn a_letter_grade_is_kept_as_printed() {
        let reviews = reviews(SOURCE, ARTICLE);
        let weekly = from(&reviews, "Entertainment Weekly");
        assert_eq!(weekly.rating.as_deref(), Some("B+"));
        assert_eq!((weekly.score, weekly.best), (None, None));
    }

    #[test]
    fn a_citation_gives_the_critic_the_date_and_an_address_that_works() {
        let reviews = reviews(SOURCE, ARTICLE);
        let blender = from(&reviews, "Blender");
        assert_eq!(blender.author.as_deref(), Some("James Slaughter"));
        // Its own address is marked dead, so the archive's is given.
        assert!(blender.url.starts_with("https://web.archive.org/"));
        let nme = from(&reviews, "NME");
        assert_eq!(nme.author.as_deref(), Some("James Oldham"));
        assert_eq!(nme.published_at.as_deref(), Some("1997-06-14"));
    }

    #[test]
    fn a_review_without_an_address_points_at_the_article() {
        let reviews = reviews(SOURCE, ARTICLE);
        assert_eq!(from(&reviews, "The Rolling Stone Album Guide").url, ARTICLE);
    }

    #[test]
    fn aggregators_have_parameters_of_their_own() {
        let source = "{{Music ratings\n| MC = 84/100<ref>{{cite web|url=https://www.metacritic.com/x}}</ref>\n| ADM = 7.9\n}}";
        let reviews = reviews(source, ARTICLE);
        assert_eq!(from(&reviews, "Metacritic").score, Some(84.0));
        let any = from(&reviews, "AnyDecentMusic?");
        assert_eq!((any.score, any.best), (Some(7.9), Some(10.0)));
    }

    #[test]
    fn dates_keep_the_precision_they_were_written_with() {
        assert_eq!(date("14 June 1997").as_deref(), Some("1997-06-14"));
        assert_eq!(date("June 14, 1997").as_deref(), Some("1997-06-14"));
        assert_eq!(date("January 2019").as_deref(), Some("2019-01"));
        assert_eq!(date("1998").as_deref(), Some("1998"));
        assert_eq!(date("Winter 1998"), None);
    }

    #[test]
    fn a_sections_notes_name_the_articles_on_its_subject() {
        let source = "{{Infobox|name=X}}\n== Career ==\n\
            === 2007–2009: ''Graduation'' and [[MTV|awards]] <!-- linked --> ===\n\
            {{Main|Graduation (album){{!}}''Graduation''|l2=shown|X_awards controversy#Aftermath}}\n\
            {{Quote|Long.}}\n==Notes==\n{{see also|Y}}";
        let noted = noted(source);
        let read: Vec<_> = noted
            .iter()
            .map(|s| (s.level, s.heading.as_str(), s.articles.join("|")))
            .collect();
        assert_eq!(
            read,
            [
                (1, "", String::new()),
                (2, "Career", String::new()),
                (
                    3,
                    "2007–2009: Graduation and awards",
                    "Graduation (album)|X awards controversy".into()
                ),
                (2, "Notes", "Y".into()),
            ]
        );
    }

    #[test]
    fn printed_articles_are_told_apart_by_all_that_is_said_of_them() {
        let keys = |said: &str| {
            let source = format!("<ref>{{{{cite magazine|magazine=Q|{said}}}}}</ref>");
            keys(&refs(&source)[0], &HashMap::new()).remove(0)
        };
        let kent = "author=Nick Kent|date=July 1997";
        assert_eq!(keys(kent), keys("date=July 1997 | author = Nick Kent"));
        for (one, other) in [
            (kent, "author=Danny Eccleston|date=July 1997"),
            ("title=Albums|issue=1", "title=Albums|issue=2"),
            ("title=Albums|volume=1", "title=Albums|volume=2"),
            ("title=Albums|page=1", "title=Albums|page=2"),
            ("title=Albums|newspaper=A", "title=Albums|newspaper=B"),
            ("title=Albums|journal=A", "title=Albums|journal=B"),
        ] {
            assert!(!keys(one).is_empty());
            assert!(keys(one).is_disjoint(&keys(other)), "{one}");
        }
        // As true of any other article in the issue, or by the critic.
        assert_eq!(keys("date=July 1997"), Keys::new());
        assert_eq!(keys("author=Nick Kent"), Keys::new());
    }

    #[test]
    fn the_artist_and_the_album_are_not_publications_the_article_cites() {
        let source = "{{Infobox album|name=Load|artist=[[Metallica]]}}\
            <ref>{{cite AV media notes|title=Notes|work=''Load'' (booklet)}}</ref>\
            <ref>{{cite web|url=http://m.example|publisher=[[Metallica]]}}</ref>\
            <ref>{{cite book|title=Load: The Making|work=music}}</ref>\
            <ref>{{cite web|url=http://n.example|work=''[[NME]]''}}</ref>\
            <ref>{{cite magazine|periodical=The Wire}}</ref>\
            <ref>{{cite encyclopedia|encyclopedia=Grove Online}}</ref>\
            <ref>{{cite book|title=The Rough Guide: Rock|publisher=Penguin}}</ref>{{sfn|Cavanagh|1997}}\
            * {{cite magazine|last=Cavanagh|date=1997|magazine=Select}}";
        let mut works: Vec<String> = works(source).into_iter().collect();
        works.sort();
        assert_eq!(
            works,
            ["Grove", "NME", "Penguin", "Rough Guide", "Select", "Wire"]
        );
    }

    #[test]
    fn a_panic_ends_only_the_work_that_panicked() {
        assert!(survived(|| ()));
        assert!(!survived(|| panic!("as a slip in reading markup would")));
    }

    #[test]
    fn unfinished_markup_is_survived() {
        for source in [
            "{{Album ratings",
            "{{Album ratings|rev1=[[Q|rev1score={{Rating|",
            "{{Album ratings|rev1=Q|rev1score=5/5<ref name=}}",
            "{{Album ratings|rev1=Q|rev1score=5/5<ref>é",
            "{",
            "<ref",
            "{{Album ratings|rev1=Q|rev1score=[https://é é}}",
            "{{Album ratings|rev1=[https://é|rev1score={{Rating-Christgau|é}} [http://]}}",
            "é{{é|é}}é",
            "== Reception ==\n{{Album ratings|rev1=Q|rev1score=5/5<ref name=a/>}}\nQ [[é]é \"é\" é]].",
            "== Reception ==\n\"é{{'}}\"{{sfn|é}}{{é\"",
        ] {
            reviews(source, ARTICLE);
            noted(source);
        }
    }

    #[test]
    fn words_after_a_maximum_do_not_hide_it() {
        let read = |cell| {
            let (_, score, best) = rating(cell);
            (score, best)
        };
        assert_eq!(read("4/5 stars"), (Some(4.0), Some(5.0)));
        assert_eq!(read("8.5/10"), (Some(8.5), Some(10.0)));
        assert_eq!(read("4/five"), (None, None));
    }

    #[test]
    fn an_archived_copy_is_linked_unless_the_original_is_live() {
        let url = |status: &str| {
            cite(&format!(
                "{{{{cite web|url=https://zine.example/r|archive-url=https://web.archive.org/r{status}}}}}"
            ))
            .url
        };
        for status in ["", "|url-status=dead", "|url-status=usurped"] {
            assert_eq!(url(status).as_deref(), Some("https://web.archive.org/r"));
        }
        let live = url("|url-status=live");
        assert_eq!(live.as_deref(), Some("https://zine.example/r"));
    }

    #[test]
    fn brackets_around_a_whole_verdict_are_not_part_of_it() {
        for (cell, printed, score, best) in [
            ("(5.1/10)", "5.1/10", Some(5.1), Some(10.0)),
            ("(''9/10'') ", "9/10", Some(9.0), Some(10.0)),
            ("(85%)", "85%", Some(85.0), Some(100.0)),
            ("(B+)", "B+", None, None),
            ("(Positive)", "Positive", None, None),
            ("(mixed (at first))", "mixed (at first)", None, None),
            ("(A) or (B)", "(A) or (B)", None, None),
            ("{{unknown|4}} (1998)", "(1998)", None, None),
            ("8.1/10 (1998)", "8.1/10 (1998)", Some(8.1), Some(10.0)),
        ] {
            assert_eq!(rating(cell), (Some(printed.into()), score, best), "{cell}");
        }
        assert_eq!(rating("()"), (None, None, None));
        let source = "{{Album ratings|rev1=Q|rev1score=(4.4/10)<ref>{{cite web|url=https://q.example/1}}</ref>}}";
        assert_eq!(reviews(source, ARTICLE)[0].score, Some(4.4));
    }

    #[test]
    fn a_link_beside_a_score_leads_to_the_review() {
        let source = "{{Album ratings|rev1=[[AllMusic]]|rev1score={{rating|3|5}} [https://all.example/kills link]\
            |rev2=[[Drowned in Sound]]|rev2score=8/10 [http://dis.example/kills link]\
            |rev3=[[Robert Christgau]]|rev3score={{rating-Christgau|hm2}} [http://rc.example/?id=1 link]\
            |rev4=Zine|rev4score=[https://zine.example/kills 7/10]\
            |rev5=[https://q.example Q]|rev5score=4/5\
            |rev6=NME|rev6score=[https://nme.example/kills]\
            |rev7=Mojo|rev7score=[https://mojo.example/kills link]}}";
        let read: Vec<_> = reviews(source, ARTICLE)
            .into_iter()
            .map(|r| (r.publication, r.rating.unwrap_or_default(), r.score, r.url))
            .collect();
        let row = |name: &str, rating: &str, score, url: &str| {
            (name.to_string(), rating.to_string(), score, url.to_string())
        };
        assert_eq!(
            read,
            [
                row("AllMusic", "3/5", Some(3.0), "https://all.example/kills"),
                row(
                    "Drowned in Sound",
                    "8/10",
                    Some(8.0),
                    "http://dis.example/kills"
                ),
                row(
                    "Robert Christgau",
                    "2-star Honorable Mention",
                    None,
                    "http://rc.example/?id=1"
                ),
                row("Zine", "7/10", Some(7.0), "https://zine.example/kills"),
                row("Q", "4/5", Some(4.0), ARTICLE),
                row("NME", "", None, "https://nme.example/kills"),
                row("Mojo", "", None, "https://mojo.example/kills"),
            ]
        );
    }

    #[test]
    fn a_links_words_are_the_verdict_only_where_they_say_one() {
        for (cell, printed, score) in [
            (
                "[https://z.example/r 7/10] (reissue)",
                "7/10 (reissue)",
                Some(7.0),
            ),
            ("''[https://z.example/r 7/10]''", "7/10", Some(7.0)),
            ("([https://z.example/r 7/10])", "7/10", Some(7.0)),
            ("[https://z.example/r {{Rating|3|5}}]", "3/5", Some(3.0)),
            ("[https://z.example/r B+]", "B+", None),
            ("[https://z.example/r (favorable)]", "favorable", None),
            ("8/10 ([https://z.example/r link])", "8/10", Some(8.0)),
            ("85% ([https://z.example/r link])", "85%", Some(85.0)),
            ("B+ [https://z.example/r Zine review]", "B+", None),
            (
                "[https://z.example/r 8/10] [https://y.example link]",
                "8/10",
                Some(8.0),
            ),
            (
                "[https://z.example/r link] [https://y.example link]",
                "",
                None,
            ),
            ("[https://z.example/r 09/06/05]", "", None),
            ("[https://z.example/r 4/12/05]", "", None),
            ("[https://z.example/r 12 June 2005]", "", None),
        ] {
            let (verdict, url) = unlinked(cell);
            let (rating, read, _) = rating(&verdict);
            assert_eq!(
                (rating.unwrap_or_default().as_str(), read),
                (printed, score),
                "{cell}"
            );
            assert_eq!(url.as_deref(), Some("https://z.example/r"), "{cell}");
        }
    }

    #[test]
    fn a_link_leads_where_the_review_still_is() {
        for (cell, url) in [
            (
                "8/10 [https://z.example/r link] {{webarchive |url=https://web.archive.org/r |date=2024}}",
                Some("https://web.archive.org/r"),
            ),
            (
                "8/10 [https://z.example/r link]{{dead link|date=May 2020}}",
                None,
            ),
            (
                "8/10 {{usurped|1=[https://z.example/r link]}}",
                Some("https://z.example/r"),
            ),
            (
                "8/10 [https://z.example/r?a=1&amp;b=2 link]",
                Some("https://z.example/r?a=1&b=2"),
            ),
            ("4/5{{efn|From [https://z.example/about its scale].}}", None),
        ] {
            assert_eq!(unlinked(cell).1.as_deref(), url, "{cell}");
        }
    }

    #[test]
    fn a_publication_named_only_by_a_link_is_kept() {
        let source = "{{Album ratings|rev1=[https://www.zine.example/]|rev1score=4/5}}";
        assert_eq!(reviews(source, ARTICLE)[0].publication, "zine.example");
    }

    #[test]
    fn a_citation_is_preferred_to_a_link() {
        let source = "{{Album ratings|rev1=Q|rev1score=4/5 [https://q.example/old link]<ref>{{cite web|url=https://q.example/new}}</ref>}}";
        assert_eq!(reviews(source, ARTICLE)[0].url, "https://q.example/new");
    }

    #[test]
    fn christgaus_marks_are_read() {
        for (mark, printed) in [
            ("A-", Some("A-")),
            ("B", Some("B")),
            ("dud", Some("Dud")),
            ("é", None),
        ] {
            let (rating, ..) = rating(&format!("{{{{Rating-Christgau|{mark}}}}}"));
            assert_eq!(rating.as_deref(), printed);
        }
    }

    #[test]
    fn a_score_past_its_maximum_is_only_text() {
        let (printed, score, best) = rating("11/10");
        assert_eq!(printed.as_deref(), Some("11/10"));
        assert_eq!((score, best), (None, None));
    }
}
