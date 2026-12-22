//! Wikimedia Commons: photographs of an artist, each with its author and
//! licence. The photograph and logo Wikidata chose come first, then the files
//! whose structured data says that they depict the artist. These are two
//! sources, so that a search that fails, as they do when Commons is busy, does
//! not take the chosen photograph with it.
//!
//! The files directly in an artist's category are asked for only where few are
//! said to depict them. Commons sorts a large category into smaller ones, which
//! leaves tickets, houses and fan art behind; a small one is mostly concert
//! photographs that nobody has described yet.

use std::collections::HashMap;

use futures_util::future::BoxFuture;
use serde_json::Value;

use super::{Answers, Source, Subject, bare, filled, holds, plain, wikimedia};
use crate::model::{Found, Ids, Image, ImageKind, Kind};
use crate::net::Net;

const HOST: &str = "commons.wikimedia.org";
const NAME: &str = "Wikimedia Commons";
/// One of the few widths Commons makes thumbnails at.
const THUMBNAIL: &str = "960";
/// A photograph narrower or shorter than this is not worth showing.
const MIN_SIDE: i64 = 300;
const MAX_IMAGES: usize = 20;
/// With this many photographs said to be of the artist, the category is not read.
const ENOUGH: usize = 10;
/// A picture of more things than this is a collage, a poster or a mistake.
const MAX_DEPICTED: usize = 5;
/// Properties in a file's structured data. The second is copied from what the
/// camera recorded, so a scan or a design is without it.
const DEPICTS: &str = "P180";
const EXPOSURE: &str = "P6757";
/// Words in the title or categories of what is also said to depict an artist: a
/// likeness, a place, or a design too plain for copyright, as a record's label
/// is and no photograph can be. Plural where the singular is also a venue.
const NOT_IN_PERSON: [&str; 27] = [
    "poster",
    "posters",
    "statue",
    "statues",
    "sculpture",
    "sculptures",
    "mural",
    "murals",
    "graffiti",
    "drawing",
    "drawings",
    "painting",
    "paintings",
    "plaque",
    "plaques",
    "cover",
    "covers",
    "in art",
    "street art",
    "works of art",
    "tickets",
    "houses",
    "hotels",
    "streets",
    "ineligible",
    "textlogo",
    "trademark",
];

/// The photograph and logo that Wikidata names.
pub struct Chosen;

impl Source for Chosen {
    fn name(&self) -> &'static str {
        "commons"
    }

    fn revision(&self) -> i64 {
        2
    }

    fn host(&self) -> &'static str {
        HOST
    }

    /// Sleeves are not freely licensed, so an album has nothing here.
    fn kinds(&self) -> &'static [Kind] {
        &[Kind::Artist]
    }

    fn needs(&self) -> &'static [&'static str] {
        &["wikidata"]
    }

    fn fetch<'a>(&'a self, net: &'a Net, subjects: &'a [Subject]) -> BoxFuture<'a, Answers> {
        Box::pin(async move {
            let mut answers = Vec::with_capacity(subjects.len());
            for subject in subjects {
                let titles = chosen(&subject.ids);
                let mut images = Vec::new();
                if !titles.is_empty() {
                    let pages = files(net, &[("titles", &titles.join("|"))]).await?;
                    let logo = subject.ids.logo.as_deref();
                    images.extend(pages.iter().filter_map(|p| image(p, logo)));
                    // The API answers in its own order.
                    images.sort_by_key(|i| i.kind == ImageKind::Logo);
                }
                answers.push(pictured(images));
            }
            Ok(answers)
        })
    }
}

/// The other photographs of an artist.
pub struct Photographs;

impl Source for Photographs {
    fn name(&self) -> &'static str {
        "commons_photographs"
    }

    fn host(&self) -> &'static str {
        HOST
    }

    fn kinds(&self) -> &'static [Kind] {
        &[Kind::Artist]
    }

    fn needs(&self) -> &'static [&'static str] {
        &["wikidata"]
    }

    fn fetch<'a>(&'a self, net: &'a Net, subjects: &'a [Subject]) -> BoxFuture<'a, Answers> {
        Box::pin(async move {
            let mut answers = Vec::with_capacity(subjects.len());
            for subject in subjects {
                let ids = &subject.ids;
                let category = ids.commons_category.as_deref();
                let name = category.or(ids.wikipedia.as_deref()).unwrap_or_default();
                let mut described = Vec::new();
                if let Some(item) = &ids.wikidata {
                    let query = [
                        ("generator", "search"),
                        (
                            "gsrsearch",
                            &*format!("filetype:bitmap haswbstatement:{DEPICTS}={item}"),
                        ),
                        ("gsrnamespace", "6"),
                        ("gsrlimit", "50"),
                    ];
                    described = files(net, &query).await?;
                    described.retain(|p| depicts(p, item, name) && image(p, None).is_some());
                }
                let mut undescribed = Vec::new();
                if let Some(category) = category
                    && described.len() < ENOUGH
                {
                    let query = [
                        ("generator", "categorymembers"),
                        ("gcmtitle", &*format!("Category:{category}")),
                        ("gcmtype", "file"),
                        ("gcmlimit", "50"),
                    ];
                    undescribed = files(net, &query).await?;
                    undescribed.retain(|p| photographic(p, category));
                }
                let chosen = chosen(ids);
                let mut pages = [varied(described, name), varied(undescribed, name)].concat();
                pages.retain(|p| !chosen.iter().any(|title| p["title"] == **title));
                let images = pages.iter().filter_map(|p| image(p, None));
                answers.push(pictured(images.take(MAX_IMAGES - chosen.len()).collect()));
            }
            Ok(answers)
        })
    }
}

/// The titles of the files that Wikidata names.
fn chosen(ids: &Ids) -> Vec<String> {
    [&ids.photo, &ids.logo]
        .into_iter()
        .flatten()
        .map(|name| format!("File:{name}"))
        .collect()
}

fn pictured(images: Vec<Image>) -> Option<Found> {
    (!images.is_empty()).then(|| Found {
        images,
        ..Found::default()
    })
}

async fn files(net: &Net, which: &[(&str, &str)]) -> Result<Vec<Value>, crate::net::FetchError> {
    let mut query = vec![
        ("action", "query"),
        ("prop", "imageinfo|revisions"),
        ("iiprop", "url|size|mime|extmetadata"),
        ("iiurlwidth", THUMBNAIL),
        ("rvprop", "content"),
        ("rvslots", "mediainfo"),
    ];
    query.extend(which);
    let mut body = wikimedia::get(net, HOST, &query).await?;
    let pages = body.pointer_mut("/query/pages").map(Value::take);
    Ok(match pages {
        Some(Value::Array(pages)) => pages,
        _ => Vec::new(),
    })
}

/// What a file's structured data says of it, by property.
fn statements(page: &Value) -> Value {
    page["revisions"][0]["slots"]["mediainfo"]["content"]
        .as_str()
        .and_then(|content| serde_json::from_str::<Value>(content).ok())
        .map(|mut data| data["statements"].take())
        .unwrap_or_default()
}

/// Whether a file is said to be of the artist, in person and in few enough
/// other things to be recognised.
fn depicts(page: &Value, item: &str, name: &str) -> bool {
    let statements = statements(page);
    let depicted = statements[DEPICTS]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    depicted.len() <= MAX_DEPICTED
        && depicted
            .iter()
            .any(|s| s["mainsnak"]["datavalue"]["value"]["id"] == item)
        && !belongings(page, name)
        && in_person(page, name)
}

/// Whether a file in the artist's category that nobody has described is likely
/// a photograph of them: from a camera, or named after them.
fn photographic(page: &Value, category: &str) -> bool {
    let statements = statements(page);
    page["imageinfo"][0]["mime"] == "image/jpeg"
        && statements[DEPICTS].is_null()
        && (!statements[EXPOSURE].is_null() || named_after(page, category))
        && !belongings(page, category)
        && in_person(page, category)
}

/// Whether a file is named after something of the artist's: their house, shirt
/// or signature.
fn belongings(page: &Value, name: &str) -> bool {
    let title = page["title"].as_str().unwrap_or_default();
    // An apostrophe parts words, whichever way it is written.
    holds(title, name) && holds(title, &format!("{} s", bare(name)))
}

/// Whether nothing says that a file is of a likeness, a place or a design,
/// apart from what the artist is called.
fn in_person(page: &Value, name: &str) -> bool {
    let categories = &page["imageinfo"][0]["extmetadata"]["Categories"]["value"];
    [&page["title"], categories]
        .into_iter()
        .filter_map(Value::as_str)
        .all(|text| {
            !NOT_IN_PERSON
                .iter()
                .any(|words| holds(text, words) && !holds(name, words))
        })
}

/// Files named after the artist before the others, and among each of those one
/// from every occasion before a second from any. Pictures of one occasion are
/// uploaded together, under names that differ in a number.
fn varied(mut pages: Vec<Value>, name: &str) -> Vec<Value> {
    let mut occasions: HashMap<String, usize> = HashMap::new();
    pages.sort_by_cached_key(|page| {
        let title = page["title"].as_str().unwrap_or_default().to_lowercase();
        let title = title.rsplit_once('.').map_or(&*title, |(title, _)| title);
        let occasion: Vec<&str> = title
            .split(|c: char| !c.is_alphabetic())
            .filter(|word| word.chars().nth(1).is_some() && *word != "cropped")
            .collect();
        let taken = occasions.entry(occasion.join(" ")).or_default();
        *taken += 1;
        (!named_after(page, name), *taken)
    });
    pages
}

/// Whether the file's name holds the words of the category's, less any `(band)`
/// after it.
fn named_after(page: &Value, category: &str) -> bool {
    let title = page["title"].as_str().unwrap_or_default();
    holds(title, category)
}

/// `logo` is the file Wikidata says is one. Any other drawing in a category
/// may be sheet music or a diagram, and is left out.
fn image(page: &Value, logo: Option<&str>) -> Option<Image> {
    let info = &page["imageinfo"][0];
    let named = page["title"].as_str().and_then(|t| t.strip_prefix("File:"));
    let kind = match info["mime"].as_str()? {
        "image/jpeg" | "image/png" | "image/webp" | "image/svg+xml"
            if named.is_some() && named == logo =>
        {
            ImageKind::Logo
        }
        "image/jpeg" | "image/png" | "image/webp" => ImageKind::Photo,
        _ => return None,
    };
    let (width, height) = (info["width"].as_i64()?, info["height"].as_i64()?);
    if kind == ImageKind::Photo && width.min(height) < MIN_SIDE {
        return None;
    }
    let meta = |key: &str| {
        info["extmetadata"][key]["value"]
            .as_str()
            .map(plain)
            .and_then(|v| filled(Some(v)))
    };
    let url = |key: &str| {
        // Commons marks its addresses with where they were handed out.
        info[key]
            .as_str()
            .map(|u| u.split('?').next().unwrap_or(u).to_string())
    };
    Some(Image {
        url: url("url")?,
        thumbnail_url: url("thumburl"),
        width: width.try_into().ok(),
        height: height.try_into().ok(),
        kind,
        source: NAME.into(),
        credit: meta("Artist"),
        licence: meta("LicenseShortName"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn page(mime: &str, width: i64) -> Value {
        json!({"title": "File:X.jpg", "imageinfo": [{
            "mime": mime, "width": width, "height": 450,
            "url": "https://upload.wikimedia.org/x.jpg?utm_source=commons",
            "thumburl": "https://upload.wikimedia.org/960px-x.jpg?utm_source=commons",
            "extmetadata": {
                "Artist": {"value": "<a href=\"//x\">SteelersFan UK06</a>"},
                "LicenseShortName": {"value": "CC BY 3.0"}
            }
        }]})
    }

    #[test]
    fn a_photograph_carries_its_author_and_licence() {
        let image = image(&page("image/jpeg", 600), None).expect("a photograph");
        assert_eq!(image.url, "https://upload.wikimedia.org/x.jpg");
        assert_eq!(image.credit.as_deref(), Some("SteelersFan UK06"));
        assert_eq!(image.licence.as_deref(), Some("CC BY 3.0"));
        assert_eq!(image.kind, ImageKind::Photo);
    }

    #[test]
    fn only_the_file_wikidata_names_is_a_logo() {
        let kind = |mime, logo| image(&page(mime, 600), logo).map(|i| i.kind);
        assert_eq!(kind("image/png", Some("X.jpg")), Some(ImageKind::Logo));
        assert_eq!(kind("image/svg+xml", Some("X.jpg")), Some(ImageKind::Logo));
        assert_eq!(kind("image/png", Some("Y.png")), Some(ImageKind::Photo));
        assert_eq!(kind("image/svg+xml", None), None);
    }

    /// A file as Commons gives it, with its categories and structured data.
    fn file(title: &str, categories: &str, statements: Value) -> Value {
        let mut page = page("image/jpeg", 600);
        page["title"] = format!("File:{title}").into();
        page["imageinfo"][0]["extmetadata"]["Categories"] = json!({"value": categories});
        let data = json!({"statements": statements}).to_string();
        page["revisions"] = json!([{"slots": {"mediainfo": {"content": data}}}]);
        page
    }

    fn of(items: &[&str]) -> Value {
        let depicted: Vec<Value> = items
            .iter()
            .map(|id| json!({"mainsnak": {"datavalue": {"value": {"id": id}}}}))
            .collect();
        json!({"P180": depicted})
    }

    #[test]
    fn a_picture_is_of_the_artist_where_its_data_says_so() {
        let is_of = |title, categories, items: &[&str]| {
            depicts(&file(title, categories, of(items)), "Q44190", "Radiohead")
        };
        assert!(is_of("Berlin 06.jpg", "Radiohead in 2025", &["Q44190"]));
        assert!(is_of("Yorke.jpg", "Thom Yorke", &["Q207798", "Q44190"]));
        // Of somebody else, or of too much to tell.
        assert!(!is_of("Radiohead.jpg", "Cover bands", &["Q1"]));
        let crowd = ["Q1", "Q2", "Q3", "Q4", "Q5", "Q44190"];
        assert!(!is_of("Bands.jpg", "Radiohead", &crowd));
        // Of a likeness.
        assert!(!is_of(
            "Radiohead.jpg",
            "Radiohead|Murals in Leeds",
            &["Q44190"]
        ));
        assert!(!is_of("Radiohead poster.jpg", "Radiohead", &["Q44190"]));
        assert!(!is_of("Creep.jpg", "PD ineligible|Vinyl", &["Q44190"]));
    }

    #[test]
    fn an_undescribed_file_is_from_a_camera_or_named_after_the_artist() {
        let taken =
            |title, statements| photographic(&file(title, "Low (band)", statements), "Low (band)");
        let exposure = json!({"P6757": [{"mainsnak": {}}]});
        assert!(taken("Festival (12 of 40).jpg", exposure));
        // No statements at all come as a list.
        assert!(taken("Low live 2011.jpg", json!([])));
        assert!(!taken("Setlist.jpg", json!([])));
        let unaccented = file("Sigur Ros live 2005.jpg", "Sigur Rós", json!([]));
        assert!(photographic(&unaccented, "Sigur Rós"));
        let live = file("Poster Children live.jpg", "Poster Children", json!([]));
        assert!(photographic(&live, "Poster Children"));
        // Somebody has said what it is of, and not that it is of them.
        assert!(!taken("Low live 2011.jpg", of(&["Q1"])));
        let mut chart = file("Low.png", "Low (band)", json!([]));
        chart["imageinfo"][0]["mime"] = "image/png".into();
        assert!(!photographic(&chart, "Low (band)"));
    }

    #[test]
    fn what_an_artist_owns_is_not_the_artist() {
        let owned = |title| belongings(&file(title, "", json!([])), "Low (band)");
        assert!(owned("Duluth. Low's first house.jpg"));
        assert!(owned("Low’s van.jpg"));
        assert!(!owned("Low, Shrewsbury.jpg"));
        assert!(!owned("Slow's van.jpg"));
        let festival = file("Festival's end.jpg", "", json!([]));
        assert!(!belongings(&festival, "!!! (band)"));
    }

    #[test]
    fn each_occasion_is_shown_once_before_any_is_shown_twice() {
        let titles = [
            "Stage.jpg",
            "Low, Berlin 06.jpg",
            "Low, Berlin 07.jpg",
            "Low, Leeds.jpg",
            "Low, Leeds (cropped).jpg",
        ];
        let pages = titles.map(|title| file(title, "", json!([]))).to_vec();
        let varied = varied(pages, "Low (band)");
        let order: Vec<_> = varied
            .iter()
            .filter_map(|p| p["title"].as_str()?.strip_prefix("File:"))
            .collect();
        assert_eq!(
            order,
            [
                "Low, Berlin 06.jpg",
                "Low, Leeds.jpg",
                "Low, Berlin 07.jpg",
                "Low, Leeds (cropped).jpg",
                "Stage.jpg",
            ]
        );
    }

    #[test]
    fn small_photographs_and_other_media_are_left_out() {
        assert_eq!(image(&page("image/jpeg", 200), None), None);
        assert_eq!(image(&page("audio/ogg", 600), None), None);
        assert_eq!(image(&json!({"missing": true}), None), None);
    }
}
