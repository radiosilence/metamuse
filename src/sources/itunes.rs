//! iTunes: moving pictures of an artist, which are Apple's previews of their
//! music videos. Reached only by an id Wikidata or MusicBrainz vouches for.
//!
//! The previews are for streaming from Apple beside a link to the video there,
//! so only their addresses are held.

use futures_util::future::BoxFuture;
use serde::Deserialize;

use super::{Answers, Source, Subject};
use crate::model::{Found, Kind, Motion, MotionKind};
use crate::net::{FetchError, Net};

const HOST: &str = "itunes.apple.com";
const MAX_VIDEOS: usize = 12;

pub struct Itunes;

#[derive(Deserialize)]
struct Page {
    results: Vec<Item>,
}

/// The artist, and then their videos.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    kind: Option<String>,
    artist_id: Option<u64>,
    track_name: Option<String>,
    preview_url: Option<String>,
    artwork_url100: Option<String>,
    track_view_url: Option<String>,
}

impl Source for Itunes {
    fn name(&self) -> &'static str {
        "itunes"
    }

    fn host(&self) -> &'static str {
        HOST
    }

    fn kinds(&self) -> &'static [Kind] {
        &[Kind::Artist]
    }

    fn needs(&self) -> &'static [&'static str] {
        &["musicbrainz", "wikidata"]
    }

    fn fetch<'a>(&'a self, net: &'a Net, subjects: &'a [Subject]) -> BoxFuture<'a, Answers> {
        Box::pin(async move {
            let mut answers = Vec::with_capacity(subjects.len());
            for subject in subjects {
                let Some(id) = &subject.ids.apple else {
                    answers.push(None);
                    continue;
                };
                let query = [
                    ("id", id.as_str()),
                    ("entity", "musicVideo"),
                    ("limit", "50"),
                ];
                let page: Option<Page> =
                    net.get(HOST, "/lookup", &query)
                        .await
                        .map_err(|e| match e {
                            // How it says that it has been asked too often.
                            FetchError::Rejected { reason, .. } if reason.starts_with("403") => {
                                net.refused(HOST, reason)
                            }
                            e => e,
                        })?;
                let motion = page.map(|p| videos(p, id)).unwrap_or_default();
                answers.push((!motion.is_empty()).then(|| Found {
                    motion,
                    ..Found::default()
                }));
            }
            Ok(answers)
        })
    }
}

/// The artist's own videos: the list also has those they are a guest in.
fn videos(page: Page, artist: &str) -> Vec<Motion> {
    page.results
        .into_iter()
        .filter(|item| {
            item.kind.as_deref() == Some("music-video")
                && item.artist_id.is_some_and(|id| id.to_string() == artist)
        })
        .filter_map(|item| {
            let url = item.preview_url.filter(|u| u.starts_with("https://"))?;
            let (width, height) = size(&url);
            Some(Motion {
                width,
                height,
                url,
                // The size is part of the address, and it is made to fit.
                poster_url: item
                    .artwork_url100
                    .map(|u| u.replace("/100x100bb.", "/1280x1280bb.")),
                title: item.track_name,
                kind: MotionKind::MusicVideo,
                source: "iTunes".into(),
                link: item.track_view_url,
            })
        })
        .take(MAX_VIDEOS)
        .collect()
}

/// From the address, which has `.640x480.` or only a width, `.1920w.`.
fn size(url: &str) -> (Option<i32>, Option<i32>) {
    url.rsplit('.')
        .find_map(|part| {
            if let Some((width, height)) = part.split_once('x') {
                return Some((Some(width.parse().ok()?), Some(height.parse().ok()?)));
            }
            Some((Some(part.strip_suffix('w')?.parse().ok()?), None))
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_artists_own_videos_with_a_preview_are_kept() {
        let page = serde_json::from_str(
            r#"{"resultCount":4,"results":[
            {"wrapperType":"artist","artistId":657515,"artistName":"Radiohead"},
            {"kind":"music-video","artistId":657515,"trackName":"Creep",
             "previewUrl":"https://video-ssl.itunes.apple.com/v4/mzvf_1.1920w.h264lc.U.p.m4v",
             "artworkUrl100":"https://is1-ssl.mzstatic.com/image/thumb/a.jpg/100x100bb.jpg",
             "trackViewUrl":"https://music.apple.com/us/music-video/creep/1540423644?uo=4"},
            {"kind":"music-video","artistId":657515,"trackName":"No preview"},
            {"kind":"music-video","artistId":1,"trackName":"A guest",
             "previewUrl":"https://video-ssl.itunes.apple.com/v4/mzvf_2.640x480.h264lc.U.p.m4v"}]}"#,
        )
        .unwrap();
        let videos = videos(page, "657515");
        assert_eq!(videos.len(), 1);
        assert_eq!(videos[0].title.as_deref(), Some("Creep"));
        assert_eq!((videos[0].width, videos[0].height), (Some(1920), None));
        assert_eq!(
            videos[0].poster_url.as_deref(),
            Some("https://is1-ssl.mzstatic.com/image/thumb/a.jpg/1280x1280bb.jpg")
        );
    }

    #[test]
    fn a_size_is_read_from_the_address() {
        let of = |part| size(&format!("https://v.example/a/mzvf_1.{part}.h264lc.U.p.m4v"));
        assert_eq!(of("640x480"), (Some(640), Some(480)));
        assert_eq!(of("other"), (None, None));
    }
}
