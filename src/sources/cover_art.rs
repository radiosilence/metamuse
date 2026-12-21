//! The Cover Art Archive: an album's front covers.

use futures_util::future::BoxFuture;
use serde::Deserialize;

use super::{Answers, Source, Subject};
use crate::model::{Found, Image, ImageKind, Kind};
use crate::net::Net;

const HOST: &str = "coverartarchive.org";

pub struct CoverArtArchive;

#[derive(Deserialize)]
struct Listing {
    images: Vec<Scan>,
}

#[derive(Deserialize)]
struct Scan {
    image: String,
    front: bool,
    approved: bool,
    #[serde(default)]
    thumbnails: Thumbnails,
}

#[derive(Deserialize, Default)]
struct Thumbnails {
    #[serde(rename = "500")]
    medium: Option<String>,
}

impl Source for CoverArtArchive {
    fn name(&self) -> &'static str {
        "coverartarchive"
    }

    fn host(&self) -> &'static str {
        HOST
    }

    fn kinds(&self) -> &'static [Kind] {
        &[Kind::Album]
    }

    fn fetch<'a>(&'a self, net: &'a Net, subjects: &'a [Subject]) -> BoxFuture<'a, Answers> {
        Box::pin(async move {
            let mut answers = Vec::with_capacity(subjects.len());
            for subject in subjects {
                let path = format!("/release-group/{}", subject.mbid);
                let listing: Option<Listing> = net.get(HOST, &path, &[]).await?;
                answers.push(listing.and_then(covers));
            }
            Ok(answers)
        })
    }
}

fn covers(listing: Listing) -> Option<Found> {
    let secure = |url: String| url.replacen("http://", "https://", 1);
    let images: Vec<Image> = listing
        .images
        .into_iter()
        .filter(|scan| scan.front && scan.approved)
        .map(|scan| Image {
            url: secure(scan.image),
            thumbnail_url: scan.thumbnails.medium.map(secure),
            width: None,
            height: None,
            kind: ImageKind::Cover,
            source: "Cover Art Archive".into(),
            credit: None,
            licence: None,
        })
        .collect();
    (!images.is_empty()).then(|| Found {
        images,
        ..Found::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_approved_front_covers_are_given() {
        let listing: Listing = serde_json::from_str(
            r#"{"images":[
                {"image":"http://x/1.png","front":true,"approved":true,"thumbnails":{"500":"http://x/1-500.jpg"}},
                {"image":"http://x/2.png","front":false,"approved":true,"thumbnails":{}},
                {"image":"http://x/3.png","front":true,"approved":false}
            ]}"#,
        )
        .unwrap();
        let found = covers(listing).expect("a cover");
        assert_eq!(found.images.len(), 1);
        assert_eq!(found.images[0].url, "https://x/1.png");
        assert_eq!(
            found.images[0].thumbnail_url.as_deref(),
            Some("https://x/1-500.jpg")
        );
    }
}
