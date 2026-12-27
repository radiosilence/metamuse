use axum::body::Body;
use serde_json::{Value, json};
use tower::ServiceExt;

use super::*;
use crate::lookup::tests::{OK_COMPUTER, RADIOHEAD, Test};

fn app(test: &Test) -> Router {
    admitting(test, Access::Anybody)
}

fn admitting(test: &Test, access: Access) -> Router {
    let options = Options {
        behind_proxy: false,
        any_host: true,
        access,
    };
    router(api::schema(test.service.clone()), options)
}

async fn body(response: Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), MAX_BODY)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn cached(etag: Option<&str>) -> Request {
    // {artists(refs:[{mbid:"…"}],waitMs:10000){status artist{name}}}
    let uri = format!(
        "/graphql?query=%7Bartists(refs:%5B%7Bmbid:%22{RADIOHEAD}%22%7D%5D,waitMs:10000)%7Bstatus%20artist%7Bname%7D%7D%7D"
    );
    let mut request = Request::builder().uri(uri);
    if let Some(etag) = etag {
        request = request.header(header::IF_NONE_MATCH, etag);
    }
    request.body(Body::empty()).unwrap()
}

fn posted(path: &str, body: &Value) -> Request {
    Request::post(path)
        .header(header::HOST, "metamuse.test")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream")
        .body(Body::from(body.to_string()))
        .unwrap()
}

#[tokio::test]
async fn a_complete_answer_may_be_cached_and_is_not_sent_twice() {
    let test = Test::stocked().await;
    let first = app(&test).oneshot(cached(None)).await.unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let control = first.headers()[header::CACHE_CONTROL].to_str().unwrap();
    assert_eq!(control, format!("private, max-age={MAX_AGE}"));
    let etag = first.headers()[header::ETAG].to_str().unwrap().to_string();
    assert_eq!(
        body(first).await["data"]["artists"][0],
        json!({"status": "READY", "artist": {"name": "Radiohead"}})
    );
    let second = app(&test).oneshot(cached(Some(&etag))).await.unwrap();
    assert_eq!(second.status(), StatusCode::NOT_MODIFIED);
}

#[tokio::test]
async fn a_key_is_asked_for_everywhere_but_the_health_check() {
    let test = Test::new().await;
    let status = |path: &str, authorization: Option<&str>| {
        let mut request = posted(path, &json!({"query": "{__typename}"}));
        if let Some(value) = authorization {
            let value = HeaderValue::from_str(value).unwrap();
            request.headers_mut().insert(header::AUTHORIZATION, value);
        }
        let app = admitting(&test, Access::Key("secret".into()));
        async move { app.oneshot(request).await.unwrap().status() }
    };
    for path in ["/graphql", "/mcp", "/mcp/more"] {
        for wrong in [None, Some("Bearer "), Some("Bearer secreT"), Some("secret")] {
            let status = status(path, wrong).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} {wrong:?}");
        }
    }
    assert_eq!(
        status("/graphql", Some("bearer secret")).await,
        StatusCode::OK
    );
    let health = Request::get("/healthz").body(Body::empty()).unwrap();
    let app = admitting(&test, Access::Key("secret".into()));
    let health = app.oneshot(health).await.unwrap();
    assert_eq!(health.status(), StatusCode::OK);
}

#[tokio::test]
async fn strangers_are_told_everything_but_what_others_asked_about() {
    let test = Test::stocked().await;
    let ask = |path: &str, asked: &Value, authorization: Option<&'static str>| {
        let mut request = posted(path, asked);
        if let Some(value) = authorization {
            let value = HeaderValue::from_static(value);
            request.headers_mut().insert(header::AUTHORIZATION, value);
        }
        let app = admitting(&test, Access::Open("secret".into()));
        async move { app.oneshot(request).await.unwrap() }
    };
    let query = format!("{{artists(refs:[{{mbid:\"{RADIOHEAD}\"}}],waitMs:10000){{status}}}}");
    let answer = body(ask("/graphql", &json!({ "query": query }), None).await).await;
    assert_eq!(answer["data"]["artists"][0]["status"], "READY");

    let changes = json!({"query": "{changes{position}}"});
    let tool = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "metamuse", "arguments": changes}});
    let fields = json!({"query": "{__schema{queryType{fields{name}}}}"});
    for (key, told) in [(None, false), (Some("Bearer secret"), true)] {
        let answer = body(ask("/graphql", &changes, key).await).await;
        assert_eq!(answer["data"]["changes"]["position"].is_string(), told);
        let why = answer["errors"][0]["message"].as_str().unwrap_or_default();
        assert_eq!(why.contains("Unknown field"), !told, "{answer}");
        let answer = body(ask("/mcp", &tool, key).await).await;
        assert_eq!(answer["result"]["isError"], !told, "{answer}");
        let answer = body(ask("/graphql", &fields, key).await).await;
        assert_eq!(answer.to_string().contains("changes"), told, "{answer}");
    }
    let wrong = ask("/graphql", &changes, Some("Bearer secreT")).await;
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn an_unfinished_answer_is_never_cached() {
    let test = Test::stocked().await;
    let uri = format!(
        "/graphql?query=%7Bartists(refs:%5B%7Bmbid:%22{RADIOHEAD}%22%7D%5D)%7Bstatus%7D%7D"
    );
    let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
    let response = app(&test).oneshot(request).await.unwrap();
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
}

#[tokio::test]
async fn a_query_too_large_is_refused_before_any_of_it_is_looked_up() {
    let test = Test::new().await;
    let refs = vec![json!({"name": "x"}); 101];
    let query = "query($refs:[ArtistRef!]!){artists(refs:$refs){status}}";
    let request = json!({"query": query, "variables": {"refs": refs}});
    let response = app(&test).oneshot(posted("/graphql", &request)).await;
    assert!(body(response.unwrap()).await["errors"].is_array());

    let many: String = (0..20)
        .map(|i| format!("a{i}:artists(refs:$refs){{status}}"))
        .collect();
    let query = format!("query($refs:[ArtistRef!]!){{{many}}}");
    let request = json!({"query": query, "variables": {"refs": &refs[..100]}});
    let response = app(&test).oneshot(posted("/graphql", &request)).await;
    assert!(body(response.unwrap()).await["errors"].is_array());
    assert_eq!(test.sources.asked(""), 0);
}

#[tokio::test]
async fn mcp_offers_two_tools_and_answers_through_them() {
    let test = Test::stocked().await;
    let call = |id: u32, method: &str, params: Value| {
        let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let app = app(&test);
        async move { body(app.oneshot(posted("/mcp", &request)).await.unwrap()).await }
    };
    let tools = call(1, "tools/list", json!({})).await;
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .expect("a list of tools")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(names, ["metamuse", "metamuse_schema"]);

    let query = "query($n:String){artists(refs:[{name:$n}],waitMs:10000){status artist{mbid}}}";
    let arguments = json!({"query": query, "variables": "{\"n\":\"Radiohead\"}"});
    let params = json!({"name": "metamuse", "arguments": arguments});
    let answer = call(2, "tools/call", params).await;
    let text = answer["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("no text in {answer}"));
    assert!(text.contains(RADIOHEAD), "{text}");
}

#[test]
fn only_the_address_the_proxy_wrote_is_believed() {
    let mut headers = HeaderMap::new();
    headers.append("x-forwarded-for", HeaderValue::from_static("10.0.0.1"));
    headers.append(
        "x-forwarded-for",
        HeaderValue::from_static("1.2.3.4, 203.0.113.9"),
    );
    assert_eq!(forwarded_for(&headers), "203.0.113.9".parse().ok());
}

#[tokio::test]
async fn changes_are_followed_from_a_position_and_a_strange_one_is_refused() {
    let test = Test::stocked().await;
    let ask = |query: String| {
        let app = app(&test);
        async move {
            let request = posted("/graphql", &json!({ "query": query }));
            body(app.oneshot(request).await.unwrap()).await
        }
    };
    let changes = |after: &str| {
        let fields = "position more changed { kind mbid asked { name } finished }";
        ask(format!("{{ changes{after} {{ {fields} }} }}"))
    };
    let start = changes("").await["data"]["changes"].clone();
    assert_eq!(start["changed"], json!([]));
    ask(
        "{ artists(refs: [{name: \"Radiohead\", albums: [\"X\"]}], waitMs: 9000) { status } }"
            .into(),
    )
    .await;
    let after = format!("(after: {}, first: 1)", start["position"]);
    let page = changes(&after).await["data"]["changes"].clone();
    assert_eq!(page["more"], true);
    let named =
        json!({"kind": "ARTIST", "mbid": null, "asked": {"name": "Radiohead"}, "finished": true});
    assert_eq!(page["changed"], json!([named]));
    let page = changes(&format!("(after: {})", page["position"])).await["data"]["changes"].clone();
    let radiohead = json!({"kind": "ARTIST", "mbid": RADIOHEAD, "asked": null, "finished": true});
    assert_eq!(page["changed"], json!([radiohead]));
    assert_eq!(page["more"], false);

    for strange in ["", "f00-1-1"] {
        let refused = changes(&format!("(after: \"{strange}\")")).await;
        assert_eq!(
            refused["errors"][0]["extensions"]["code"],
            "POSITION_UNKNOWN"
        );
    }
    let many: String = (0..11)
        .map(|i| format!("a{i}: changes(first: 1000) {{ position }}"))
        .collect();
    assert!(ask(format!("{{ {many} }}")).await["errors"].is_array());
}

#[tokio::test]
async fn changes_are_never_cached_even_beside_an_answer_that_may_be() {
    let test = Test::stocked().await;
    let uri = format!(
        "/graphql?query=%7Bartists(refs:%5B%7Bmbid:%22{RADIOHEAD}%22%7D%5D,waitMs:10000)%7Bstatus%7Dchanges%7Bposition%7D%7D"
    );
    let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
    let response = app(&test).oneshot(request).await.unwrap();
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
}

#[tokio::test]
async fn an_album_is_listed_by_the_most_exact_thing_it_was_sent_with_and_then_by_its_id() {
    const RELEASE: &str = "0b6b4ba0-d36f-47bd-b4ea-6a5b91842d29";
    for (group, by_release) in [(OK_COMPUTER, false), ("not an id", true)] {
        let test = Test::stocked().await;
        test.sources.on(
            &format!("musicbrainz.org/ws/2/release/{RELEASE}"),
            json!({"release-group": {"id": OK_COMPUTER, "title": "OK Computer"}}),
        );
        let query = format!(
            "{{ albums(waitMs: 9000, refs: [{{releaseGroupMbid: \"{group}\", \
                 releaseMbid: \"{RELEASE}\", artist: \"Radiohead\", title: \"OK Computer\"}}]) \
                 {{ album {{ releaseGroupMbid }} }} }}"
        );
        let start = test.service.changes(None, 1).await.unwrap().unwrap();
        let ask = |query: String| {
            let request = posted("/graphql", &json!({ "query": query }));
            let app = app(&test);
            async move { body(app.oneshot(request).await.unwrap()).await }
        };
        let answer = ask(query).await;
        let id = &answer["data"]["albums"][0]["album"]["releaseGroupMbid"];
        assert_eq!(id, OK_COMPUTER);
        let listed = ask(format!(
            "{{ changes(after: \"{}\") \
                 {{ changed {{ mbid asked {{ artist title releaseMbid }} }} }} }}",
            start.position
        ));
        let mut expected = vec![json!({"mbid": OK_COMPUTER, "asked": null})];
        if by_release {
            let asked = json!({"artist": null, "title": null, "releaseMbid": RELEASE});
            expected.insert(0, json!({"mbid": null, "asked": asked}));
        }
        let listed = listed.await["data"]["changes"]["changed"].clone();
        assert_eq!(listed, json!(expected));
    }
}
