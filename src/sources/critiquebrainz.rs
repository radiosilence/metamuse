//! CritiqueBrainz: album reviews under Creative Commons licences, the BBC's
//! archive among them, so they are given whole.

use futures_util::future::BoxFuture;
use serde::Deserialize;

use super::{Answers, Source, Subject, excerpt, filled};
use crate::model::{Found, Kind, Review};
use crate::net::Net;

const HOST: &str = "critiquebrainz.org";
const EXCERPT: usize = 280;

pub struct CritiqueBrainz;

#[derive(Deserialize)]
struct Page {
    reviews: Vec<Written>,
}

#[derive(Deserialize)]
struct Written {
    id: String,
    text: Option<String>,
    rating: Option<f64>,
    license_id: Option<String>,
    language: Option<String>,
    published_on: Option<String>,
    source: Option<String>,
    #[serde(default)]
    is_draft: bool,
    #[serde(default)]
    is_hidden: bool,
    user: Option<User>,
}

#[derive(Deserialize)]
struct User {
    display_name: Option<String>,
}

impl Source for CritiqueBrainz {
    fn name(&self) -> &'static str {
        "critiquebrainz"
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
                let query = [
                    ("entity_id", subject.mbid.as_str()),
                    ("entity_type", "release_group"),
                    ("limit", "50"),
                ];
                let page: Option<Page> = net.get(HOST, "/ws/1/review/", &query).await?;
                let reviews: Vec<Review> = page
                    .map(|p| p.reviews)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(review)
                    .collect();
                answers.push((!reviews.is_empty()).then(|| Found {
                    reviews,
                    ..Found::default()
                }));
            }
            Ok(answers)
        })
    }
}

fn review(written: Written) -> Option<Review> {
    let english = written.language.as_deref().is_none_or(|l| l == "en");
    if written.is_draft || written.is_hidden || !english {
        return None;
    }
    let text = filled(written.text);
    if text.is_none() && written.rating.is_none() {
        return None;
    }
    Some(Review {
        publication: filled(written.source).unwrap_or_else(|| "CritiqueBrainz".into()),
        // The BBC's own pages have gone, so a review is linked where it is kept.
        url: format!("https://critiquebrainz.org/review/{}", written.id),
        rating: written.rating.map(|r| format!("{r}/5")),
        score: written.rating,
        best: written.rating.map(|_| 5.0),
        author: written.user.and_then(|u| filled(u.display_name)),
        published_at: written
            .published_on
            .and_then(|on| jiff::fmt::rfc2822::parse(&on).ok())
            .map(|at| at.date().to_string()),
        excerpt: text.as_deref().map(|t| excerpt(t, EXCERPT)),
        text,
        licence: written.license_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_review_keeps_its_publication_date_and_licence() {
        let written: Written = serde_json::from_str(
            r#"{"id":"c508","text":"A classic.","rating":null,"license_id":"CC BY-NC-SA 3.0","language":"en",
                "published_on":"Wed, 25 Apr 2007 00:00:00 GMT","source":"BBC","user":{"display_name":"Jon Lusk"}}"#,
        )
        .unwrap();
        let review = review(written).expect("a review");
        assert_eq!(review.publication, "BBC");
        assert_eq!(review.published_at.as_deref(), Some("2007-04-25"));
        assert_eq!(review.licence.as_deref(), Some("CC BY-NC-SA 3.0"));
        assert_eq!((review.rating, review.score), (None, None));
    }

    #[test]
    fn drafts_are_left_out() {
        let written: Written =
            serde_json::from_str(r#"{"id":"1","text":"x","is_draft":true}"#).unwrap();
        assert_eq!(review(written), None);
    }
}
