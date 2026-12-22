//! Wikimedia Commons: photographs of an artist, each with its author and
//! licence. The photograph and logo Wikidata chose come first, then those of
//! the artist's category, the files named after the artist before the others.

use futures_util::future::BoxFuture;
use serde_json::Value;

use super::{Answers, Source, Subject, filled, plain, wikimedia, words};
use crate::model::{Found, Image, ImageKind, Kind};
use crate::net::Net;

const HOST: &str = "commons.wikimedia.org";
const NAME: &str = "Wikimedia Commons";
/// One of the few widths Commons makes thumbnails at.
const THUMBNAIL: &str = "960";
/// A photograph narrower or shorter than this is not worth showing.
const MIN_SIDE: i64 = 300;
const MAX_IMAGES: usize = 20;

pub struct Commons;

impl Source for Commons {
    fn name(&self) -> &'static str {
        "commons"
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
                let ids = &subject.ids;
                let logo = ids.logo.as_deref();
                let mut images: Vec<Image> = Vec::new();
                let chosen: Vec<String> = [&ids.photo, &ids.logo]
                    .into_iter()
                    .flatten()
                    .map(|name| format!("File:{name}"))
                    .collect();
                if !chosen.is_empty() {
                    let pages = files(net, &[("titles", &chosen.join("|"))]).await?;
                    images.extend(pages.iter().filter_map(|p| image(p, logo)));
                    // The API answers in its own order.
                    images.sort_by_key(|i| i.kind == ImageKind::Logo);
                }
                if let Some(category) = &ids.commons_category {
                    let query = [
                        ("generator", "categorymembers"),
                        ("gcmtitle", &*format!("Category:{category}")),
                        ("gcmtype", "file"),
                        ("gcmlimit", "50"),
                    ];
                    let mut pages = files(net, &query).await?;
                    pages.retain(photographic);
                    pages.sort_by_key(|p| !named_after(p, category));
                    for found in pages.iter().filter_map(|p| image(p, logo)) {
                        if !images.iter().any(|i| i.url == found.url) {
                            images.push(found);
                        }
                    }
                }
                images.truncate(MAX_IMAGES);
                answers.push((!images.is_empty()).then(|| Found {
                    images,
                    ..Found::default()
                }));
            }
            Ok(answers)
        })
    }
}

async fn files(net: &Net, which: &[(&str, &str)]) -> Result<Vec<Value>, crate::net::FetchError> {
    let mut query = vec![
        ("action", "query"),
        ("prop", "imageinfo"),
        ("iiprop", "url|size|mime|extmetadata"),
        ("iiurlwidth", THUMBNAIL),
    ];
    query.extend(which);
    let mut body = wikimedia::get(net, HOST, &query).await?;
    Ok(match body["query"]["pages"].take() {
        Value::Array(pages) => pages,
        _ => Vec::new(),
    })
}

/// Whether a file nobody chose is in a format photographs come in. A PNG in an
/// artist's category is nearly always sheet music, a chart or a signature.
fn photographic(page: &Value) -> bool {
    matches!(
        page["imageinfo"][0]["mime"].as_str(),
        Some("image/jpeg" | "image/webp")
    )
}

/// Whether the file's name holds the words of the category's, less any `(band)`
/// after it. A file called something else is more often of a stage, a plaque or
/// a sleeve.
fn named_after(page: &Value, category: &str) -> bool {
    let artist = category.split(" (").next().unwrap_or(category);
    let (artist, title) = (
        artist.to_lowercase(),
        page["title"].as_str().unwrap_or_default().to_lowercase(),
    );
    let artist: Vec<&str> = words(&artist).collect();
    let title: Vec<&str> = words(&title).collect();
    !artist.is_empty() && title.windows(artist.len()).any(|run| run == artist)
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

    #[test]
    fn charts_are_left_out_and_files_named_after_the_artist_come_first() {
        let file = |title: &str, mime: &str| {
            let mut page = page(mime, 600);
            page["title"] = title.into();
            page
        };
        assert!(!photographic(&file("File:Creep.png", "image/png")));
        assert!(photographic(&file("File:Low.jpg", "image/jpeg")));
        let live = file("File:low live 2011.jpg", "image/jpeg");
        assert!(named_after(&live, "Low (band)"));
        let stage = file("File:Yellow stage.jpg", "image/jpeg");
        assert!(!named_after(&stage, "Low (band)"));
        assert!(!named_after(&stage, "!!!"));
    }

    #[test]
    fn small_photographs_and_other_media_are_left_out() {
        assert_eq!(image(&page("image/jpeg", 200), None), None);
        assert_eq!(image(&page("audio/ogg", 600), None), None);
        assert_eq!(image(&json!({"missing": true}), None), None);
    }
}
