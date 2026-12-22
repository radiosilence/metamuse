//! Publications' own pages: the line a review gives of itself for link previews
//! and search engines, for reviews that another source found and nobody quotes.
//!
//! Only publications whose pages have been seen to say something of the record
//! are here. AllMusic, PopMatters and Uncut refuse automated requests, and
//! Rolling Stone and The A.V. Club describe themselves on every page. Each
//! site's `robots.txt` is followed.

use std::time::Instant;

use futures_util::future::BoxFuture;
use parking_lot::Mutex;
use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

use super::{Answers, DAY, Source, Subject, excerpt, plain};
use crate::model::{Excerpt, Found, Kind};
use crate::net::{FetchError, Net};

/// Each as it is stored, and where its reviews are.
const SITES: [(&str, &str); 5] = [
    ("pitchfork", "pitchfork.com"),
    ("guardian", "www.theguardian.com"),
    ("nme", "www.nme.com"),
    ("slant", "www.slantmagazine.com"),
    ("drownedinsound", "drownedinsound.com"),
];
/// A record may have been reviewed again when it was reissued.
const MAX_PAGES: usize = 2;
/// In characters.
const LONGEST: usize = 240;
/// Shorter ones are a label's name or a star rating.
const SHORTEST: usize = 40;

pub struct Preview {
    name: &'static str,
    host: &'static str,
    robots: Mutex<Option<(Instant, Robots)>>,
}

pub fn all() -> impl Iterator<Item = Preview> {
    SITES.into_iter().map(|(name, host)| Preview {
        name,
        host,
        robots: Mutex::new(None),
    })
}

impl Preview {
    async fn may_read(&self, net: &Net, path: &str) -> Result<bool, FetchError> {
        let held = |robots: &Option<(Instant, Robots)>| {
            let (read_at, robots) = robots.as_ref()?;
            (read_at.elapsed() < DAY).then(|| robots.allow(path))
        };
        if let Some(allowed) = held(&self.robots.lock()) {
            return Ok(allowed);
        }
        let written = known(net, self.host, net.site(self.host, "/robots.txt").await)?;
        let robots = Robots::read(&written.unwrap_or_default());
        let allowed = robots.allow(path);
        *self.robots.lock() = Some((Instant::now(), robots));
        Ok(allowed)
    }
}

/// What a publication sent. A page that has moved to a site that is not listed
/// is no more there than one that is gone, but one that is refused may be there
/// tomorrow.
fn known(
    net: &Net,
    host: &str,
    page: Result<Option<String>, FetchError>,
) -> Result<Option<String>, FetchError> {
    match page {
        Err(FetchError::Rejected { reason, .. })
            if ["401", "402", "403"]
                .iter()
                .any(|code| reason.starts_with(code)) =>
        {
            Err(net.refused(host, reason))
        }
        Err(FetchError::Rejected { .. }) => Ok(None),
        page => page,
    }
}

impl Source for Preview {
    fn name(&self) -> &'static str {
        self.name
    }

    fn host(&self) -> &'static str {
        self.host
    }

    fn kinds(&self) -> &'static [Kind] {
        &[Kind::Album]
    }

    fn needs(&self) -> &'static [&'static str] {
        &["wikipedia"]
    }

    fn fetch<'a>(&'a self, net: &'a Net, subjects: &'a [Subject]) -> BoxFuture<'a, Answers> {
        Box::pin(async move {
            let mut answers = Vec::with_capacity(subjects.len());
            for subject in subjects {
                let pages = subject
                    .reviews
                    .iter()
                    .filter(|review| review.excerpt.is_none())
                    .filter_map(|review| Some((&review.url, path(&review.url, self.host)?)))
                    .take(MAX_PAGES);
                let mut excerpts = Vec::new();
                for (url, path) in pages {
                    if !self.may_read(net, path).await? {
                        continue;
                    }
                    let page = known(net, self.host, net.site(self.host, path).await)?;
                    if let Some(text) = page.as_deref().and_then(says) {
                        excerpts.push(Excerpt {
                            url: url.clone(),
                            text,
                        });
                    }
                }
                answers.push((!excerpts.is_empty()).then(|| Found {
                    excerpts,
                    ..Found::default()
                }));
            }
            Ok(answers)
        })
    }
}

/// Where a review is at `host`, if it is there.
fn path<'a>(url: &'a str, host: &str) -> Option<&'a str> {
    let (site, path) = page(url)?;
    let is_here = site.eq_ignore_ascii_case(host.strip_prefix("www.").unwrap_or(host));
    (is_here && path.len() > 1 && !path.contains(|c: char| c.is_whitespace() || c.is_control()))
        .then_some(path)
}

/// The site and the path of an address, or of the original where it is that of
/// an archived copy, since most sites have moved their old pages and not removed
/// them.
fn page(url: &str) -> Option<(&str, &str)> {
    let bare = |url| str::strip_prefix(url, "https://").or_else(|| url.strip_prefix("http://"));
    let mut rest = bare(url)?;
    if let Some(archived) = rest.strip_prefix("web.archive.org/web/") {
        rest = bare(archived.split_once('/')?.1)?;
    }
    let (site, path) = rest.split_at(rest.find('/')?);
    let site = site.strip_prefix("www.").unwrap_or(site);
    Some((site, path.split('#').next()?))
}

/// Whether two addresses are of one page.
pub fn is_same_page(one: &str, other: &str) -> bool {
    let same = |((site, path), (other_site, other_path)): ((&str, &str), (&str, &str))| {
        site.eq_ignore_ascii_case(other_site)
            && path.trim_end_matches('/') == other_path.trim_end_matches('/')
    };
    one == other || page(one).zip(page(other)).is_some_and(same)
}

/// What a page says of the review on it, a sentence or two at most.
fn says(html: &str) -> Option<String> {
    let data = data(html);
    // An old address may lead to a list of reviews, which describes itself too.
    if !data.iter().any(is_article) {
        return None;
    }
    let (cut, whole): (Vec<_>, Vec<_>) = ["og:description", "description"]
        .into_iter()
        .filter_map(|name| meta(html, name))
        .map(|text| readable(&text))
        .partition(|text| is_cut(text));
    // How the review begins is better than a description cut short.
    let begins = data
        .iter()
        .find_map(review_body)
        .map(|text| readable(&text));
    whole.into_iter().chain(begins).chain(cut).find_map(|text| {
        // An article on several records, of which this is only one.
        let is_column = ["the rest of", "this week's", "this week’s"]
            .iter()
            .any(|sign| text.contains(sign));
        opening(&text).filter(|text| !is_column && text.chars().count() >= SHORTEST)
    })
}

fn is_cut(text: &str) -> bool {
    text.ends_with("...") || text.ends_with('…')
}

/// The whole sentences a text begins with that there is room for.
fn opening(text: &str) -> Option<String> {
    let mut kept = String::new();
    for sentence in sentences(text) {
        // For whoever sees the preview, and nothing of the record.
        let is_aside = (sentence.starts_with("Read ") && sentence.contains("review"))
            || ["Read more", "Check out "]
                .iter()
                .any(|aside| sentence.starts_with(aside));
        if is_aside {
            continue;
        }
        let room = kept.is_empty() || kept.chars().count() + sentence.chars().count() < LONGEST;
        if !room || (is_cut(sentence) && kept.chars().count() >= SHORTEST) {
            break;
        }
        if !kept.is_empty() {
            kept.push(' ');
        }
        kept.push_str(sentence);
    }
    if is_cut(&kept) {
        kept = format!("{}…", kept.trim_end_matches(['.', '…', ' ', ',']));
    }
    (!kept.is_empty()).then(|| excerpt(&kept, LONGEST))
}

/// A text divided after each full stop that a new sentence follows.
fn sentences(text: &str) -> Vec<&str> {
    let mut sentences = Vec::new();
    let mut from = 0;
    for (at, _) in text.match_indices(' ') {
        let ends = text[from..at].trim_end_matches(['"', '\'', '”', '’', ')']);
        let begins = text[at + 1..].trim_start_matches(['"', '\'', '“', '‘', '(']);
        // The last word of a sentence is not an initial or "Mr.".
        let word = ends.rsplit(' ').next().unwrap_or_default();
        let is_short = word.ends_with('.') && word.chars().count() <= 3;
        if ends.ends_with(['.', '!', '?', '…'])
            && !is_short
            && begins.starts_with(|c: char| c.is_uppercase() || c.is_ascii_digit())
        {
            sentences.push(&text[from..at]);
            from = at + 1;
        }
    }
    sentences.push(&text[from..]);
    sentences.retain(|sentence| !sentence.is_empty());
    sentences
}

/// Text from a page's head, on one line.
fn readable(markup: &str) -> String {
    let mut text = String::with_capacity(markup.len());
    let mut rest = markup;
    while let Some(at) = rest.find('&') {
        text.push_str(&rest[..at]);
        rest = &rest[at..];
        // The names `plain` knows are left to it.
        let (c, len) = character(rest).unwrap_or(("&".into(), 1));
        text.push_str(&c);
        rest = &rest[len..];
    }
    text.push_str(rest);
    plain(&text)
}

/// The character that an entity at the start of `text` stands for, and the
/// entity's length. One that would be read as markup is given by its name.
fn character(text: &str) -> Option<(String, usize)> {
    let end = text.find(';').filter(|end| *end <= 9)?;
    let entity = &text[1..end];
    let c = match entity {
        "rsquo" => "’".into(),
        "lsquo" => "‘".into(),
        "rdquo" => "”".into(),
        "ldquo" => "“".into(),
        "mdash" => "—".into(),
        "ndash" => "–".into(),
        "hellip" => "…".into(),
        "apos" => "'".into(),
        "pound" => "£".into(),
        "euro" => "€".into(),
        "oslash" => "ø".into(),
        "Oslash" => "Ø".into(),
        "aelig" => "æ".into(),
        "AElig" => "Æ".into(),
        "szlig" => "ß".into(),
        _ => match entity.strip_prefix('#') {
            Some(number) => {
                let code = match number.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                    None => number.parse().ok()?,
                };
                match char::from_u32(code)? {
                    '&' => "&amp;".into(),
                    '<' => "&lt;".into(),
                    '>' => "&gt;".into(),
                    c => c.to_string(),
                }
            }
            None => accented(entity)?,
        },
    };
    Some((c, end + 1))
}

/// A letter named with its accent, as `ouml`.
fn accented(entity: &str) -> Option<String> {
    let letter = entity.chars().next().filter(char::is_ascii_alphabetic)?;
    let accent = match &entity[1..] {
        "acute" => '\u{301}',
        "grave" => '\u{300}',
        "circ" => '\u{302}',
        "tilde" => '\u{303}',
        "uml" => '\u{308}',
        "ring" => '\u{30a}',
        "cedil" => '\u{327}',
        "caron" => '\u{30c}',
        _ => return None,
    };
    Some([letter, accent].into_iter().nfc().collect())
}

/// The content of the first `<meta>` with this name or property.
fn meta(html: &str, name: &str) -> Option<String> {
    html.match_indices("<meta").find_map(|(at, tag)| {
        let attributes = attributes(&html[at + tag.len()..]);
        let get = |key: &str| {
            let found = attributes.iter().find(|(k, _)| k.eq_ignore_ascii_case(key));
            found.map(|(_, value)| *value)
        };
        let is_it = |key: &str| get(key).is_some_and(|value| value.eq_ignore_ascii_case(name));
        (is_it("property") || is_it("name"))
            .then(|| get("content").map(str::to_string))
            .flatten()
    })
}

/// The attributes of a tag, from after its name to its end.
fn attributes(tag: &str) -> Vec<(&str, &str)> {
    let mut found = Vec::new();
    let mut rest = tag.trim_start();
    while !rest.is_empty() && !rest.starts_with('>') {
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '=' | '>'))
            .unwrap_or(rest.len());
        let (key, after) = rest.split_at(end);
        rest = after.trim_start();
        let Some(value) = rest.strip_prefix('=').map(str::trim_start) else {
            continue;
        };
        let (value, after) = match value.chars().next() {
            Some(quote @ ('"' | '\'')) => value[1..].split_once(quote).unwrap_or((&value[1..], "")),
            _ => value.split_at(
                value
                    .find(|c: char| c.is_whitespace() || c == '>')
                    .unwrap_or(value.len()),
            ),
        };
        found.push((key, value));
        rest = after.trim_start();
    }
    found
}

/// What a page tells search engines of itself.
fn data(html: &str) -> Vec<Value> {
    let scripts = html.split("<script").skip(1).filter_map(|script| {
        let (tag, rest) = script.split_once('>')?;
        let data = rest.split_once("</script>")?.0;
        tag.contains("application/ld+json")
            .then(|| serde_json::from_str(data).ok())?
    });
    scripts.collect()
}

/// Whether anything here is a review or an article of some kind.
fn is_article(data: &Value) -> bool {
    let is_one = |kind: &Value| {
        kind.as_str()
            .is_some_and(|kind| kind == "Review" || kind.ends_with("Article"))
    };
    match data {
        Value::Array(each) => each.iter().any(is_article),
        Value::Object(fields) => {
            let is_this = fields.get("@type").is_some_and(|kind| match kind {
                Value::Array(kinds) => kinds.iter().any(is_one),
                kind => is_one(kind),
            });
            is_this || fields.get("@graph").is_some_and(is_article)
        }
        _ => false,
    }
}

/// The review itself.
fn review_body(data: &Value) -> Option<String> {
    match data {
        Value::Array(each) => each.iter().find_map(review_body),
        Value::Object(fields) => match fields.get("reviewBody") {
            Some(Value::String(text)) => Some(text.clone()),
            _ => fields.values().find_map(review_body),
        },
        _ => None,
    }
}

/// What a site asks of robots, of this one by name or else of all of them.
struct Robots(Vec<(bool, String)>);

impl Robots {
    fn read(written: &str) -> Self {
        let (mut named, mut general) = (None, Vec::new());
        let (mut is_named, mut is_general, mut in_names) = (false, false, false);
        for line in written.lines() {
            let line = line.split('#').next().unwrap_or_default();
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let (key, value) = (key.trim().to_lowercase(), value.trim());
            if key == "user-agent" {
                if !in_names {
                    (is_named, is_general) = (false, false);
                }
                in_names = true;
                is_general |= value == "*";
                if value.eq_ignore_ascii_case(env!("CARGO_PKG_NAME")) {
                    is_named = true;
                    named.get_or_insert_with(Vec::new);
                }
                continue;
            }
            in_names = false;
            let allowed = match key.as_str() {
                "allow" => true,
                "disallow" => false,
                _ => continue,
            };
            if value.is_empty() {
                continue;
            }
            let rule = (allowed, value.to_string());
            if let Some(named) = named.as_mut().filter(|_| is_named) {
                named.push(rule.clone());
            }
            if is_general {
                general.push(rule);
            }
        }
        Self(named.unwrap_or(general))
    }

    /// The longest rule that matches decides, and allows if two are as long.
    fn allow(&self, path: &str) -> bool {
        let rule = self
            .0
            .iter()
            .filter(|(_, pattern)| matches(pattern, path))
            .max_by_key(|(allowed, pattern)| (pattern.len(), *allowed));
        rule.is_none_or(|(allowed, _)| *allowed)
    }
}

/// Whether a path begins as a rule says: `*` is anything, and `$` its end.
fn matches(pattern: &str, path: &str) -> bool {
    let (pattern, to_end) = match pattern.strip_suffix('$') {
        Some(pattern) => (pattern, true),
        None => (pattern, false),
    };
    let mut parts = pattern.split('*');
    let Some(mut rest) = path.strip_prefix(parts.next().unwrap_or_default()) else {
        return false;
    };
    let mut parts = parts.peekable();
    let has_wildcard = parts.peek().is_some();
    while let Some(part) = parts.next() {
        if to_end && parts.peek().is_none() {
            return rest.ends_with(part);
        }
        let Some(at) = rest.find(part) else {
            return false;
        };
        rest = &rest[at + part.len()..];
    }
    !to_end || has_wildcard || rest.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_review_is_at_a_site_only_by_its_address() {
        let site = "www.zine.example";
        for (url, there) in [
            ("https://www.zine.example/r/1", Some("/r/1")),
            ("http://zine.example/r?id=1#top", Some("/r?id=1")),
            (
                "https://web.archive.org/web/20041103132052/http://www.zine.example/r/1",
                Some("/r/1"),
            ),
            (
                "https://web.archive.org/web/2004/http://other.example/r",
                None,
            ),
            ("https://zine.example", None),
            ("https://zine.example/", None),
            ("https://zine.example@evil.example/r", None),
            ("https://zine.example.evil.example/r", None),
            ("https://evil.example/https://zine.example/r", None),
            ("https://zine.example/r r", None),
        ] {
            assert_eq!(path(url, site), there, "{url}");
        }
    }

    #[test]
    fn a_description_is_preferred_unless_it_was_cut_short() {
        let page = |described: &str| {
            format!(
                r#"<html><head><meta charset=utf-8><meta content="{described}" property='og:description'/>
                <script type="application/ld+json">{{"@graph":[{{"@type":"Review",
                "reviewBody":"I first heard them on a day of crushing bleakness. They made me feel better."}}]}}</script>"#
            )
        };
        assert_eq!(
            says(&page(
                "Simon is bewitched by the band&#x27;s singing drummer. Read our review."
            ))
            .as_deref(),
            Some("Simon is bewitched by the band's singing drummer.")
        );
        for cut in [
            "I first heard them on a day of crushing...",
            "I first heard&hellip;",
            "",
        ] {
            assert_eq!(
                says(&page(cut)).as_deref(),
                Some(
                    "I first heard them on a day of crushing bleakness. They made me feel better."
                )
            );
        }
        let label = page("(Rough Trade)");
        assert!(says(&label).is_some_and(|text| text.starts_with("I first")));
        assert_eq!(says(&label.replace("reviewBody", "name")), None);
        assert_eq!(
            says(&page("Read Ann’s review of the album.")).as_deref(),
            Some("I first heard them on a day of crushing bleakness. They made me feel better.")
        );
        let column = "The band return as enchanters - plus the rest of this week's new pop.";
        assert_eq!(says(&page(column).replace("reviewBody", "name")), None);
        let list = page("Reviews of the latest music, as well as lists and interviews.");
        assert_eq!(
            says(&list.replace("\"Review\"", "\"CollectionPage\"")),
            None
        );
        assert_eq!(says("<html>"), None);
        assert_eq!(says("<meta name=description content="), None);
    }

    #[test]
    fn a_page_keeps_its_review_when_its_address_is_written_otherwise() {
        let page = "http://www.zine.example/r/1";
        for (other, same) in [
            ("https://zine.example/r/1/", true),
            (
                "https://web.archive.org/web/2020/https://www.zine.example/r/1",
                true,
            ),
            ("https://zine.example/r/2", false),
            ("https://other.example/r/1", false),
            ("", false),
        ] {
            assert_eq!(is_same_page(page, other), same, "{other}");
        }
    }

    #[test]
    fn entities_become_what_they_stand_for() {
        assert_eq!(
            readable(
                "Bj&ouml;rk &#038; Nick&#8217;s &#x3C;b&#62; &amp; &Eacute;t&eacute; &bogus; &"
            ),
            "Björk & Nick’s <b> & Été &bogus; &"
        );
    }

    #[tokio::test]
    async fn a_page_that_is_refused_is_not_taken_to_be_missing() {
        let net = Net::against("http://127.0.0.1:9".into(), 0);
        let rejected = |reason: &str| {
            Err(FetchError::Rejected {
                host: "www.nme.com".into(),
                reason: reason.into(),
            })
        };
        let read = |reason| known(&net, "www.nme.com", rejected(reason));
        assert!(read("403 Forbidden").is_err_and(|e| e.is_transient()));
        assert!(matches!(read("410 Gone"), Ok(None)));
        assert!(matches!(read("redirected elsewhere"), Ok(None)));
    }

    #[test]
    fn what_was_cut_short_ends_at_a_sentence_if_it_can() {
        let read = |text: &str| opening(text).unwrap_or_default();
        assert_eq!(
            read("It seems like every week there is yet another band. They claim th..."),
            "It seems like every week there is yet another band."
        );
        assert_eq!(
            read("It seems like every week, ..."),
            "It seems like every week…"
        );
        assert_eq!(
            read("Produced by Mr. Albini at the J. R. studio, it is loud!"),
            "Produced by Mr. Albini at the J. R. studio, it is loud!"
        );
        let long = format!("{} end. More of it.", "word ".repeat(60).trim());
        assert!(read(&long).ends_with("word…"), "{}", read(&long));
        assert!(read(&long).chars().count() <= LONGEST + 1);
    }

    #[test]
    fn robots_are_told_what_they_may_read() {
        let robots = Robots::read(
            "User-agent: Other\nDisallow: /\n\nUser-agent: *\nUser-agent: Another\n\
             Disallow: /search # all of it\nDisallow: /*?print=\nDisallow: /reviews/old\n\
             Allow: /reviews/old/kept\nDisallow: /*.pdf$\nDisallow:\n",
        );
        for (path, allowed) in [
            ("/reviews/1", true),
            ("/search/x", false),
            ("/reviews/1?print=1", false),
            ("/reviews/old/1", false),
            ("/reviews/old/kept/1", true),
            ("/a.pdf", false),
            ("/a.pdf/b", true),
        ] {
            assert_eq!(robots.allow(path), allowed, "{path}");
        }
        assert!(Robots::read("").allow("/x"));
        let named = Robots::read("User-agent: *\nAllow: /\nUser-agent: metamuse\nDisallow: /\n");
        assert!(!named.allow("/x"));
    }
}
