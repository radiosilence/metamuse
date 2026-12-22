//! What Wikidata, Wikipedia and Commons have in common: one API, and errors
//! sent with a 200.

use serde_json::Value;

use crate::net::{FetchError, Net};

const PATH: &str = "/w/api.php";
pub const LICENCE: &str = "CC BY-SA 4.0";

pub async fn get(net: &Net, host: &str, query: &[(&str, &str)]) -> Result<Value, FetchError> {
    let mut query = query.to_vec();
    query.extend([("format", "json"), ("formatversion", "2")]);
    let body = net.get(host, PATH, &query).await?;
    checked(net, host, body)
}

pub async fn post(net: &Net, host: &str, form: &[(&str, &str)]) -> Result<Value, FetchError> {
    let mut form = form.to_vec();
    form.extend([("format", "json"), ("formatversion", "2")]);
    let body = net.post(host, PATH, &form).await?;
    checked(net, host, body)
}

fn checked(net: &Net, host: &str, body: Option<Value>) -> Result<Value, FetchError> {
    let body = body.unwrap_or(Value::Null);
    let Some(error) = body.get("error") else {
        return Ok(body);
    };
    let reason = error["info"].as_str().unwrap_or("unexplained").to_string();
    Err(match error["code"].as_str() {
        Some("maxlag" | "ratelimited" | "readonly" | "cirrussearch-too-busy-error") => {
            net.refused(host, reason)
        }
        Some(code) if code.starts_with("internal_api_error") => net.refused(host, reason),
        _ => FetchError::Rejected {
            host: host.to_string(),
            reason,
        },
    })
}
