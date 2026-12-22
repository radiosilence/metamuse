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
    Err(if error["code"].as_str().is_some_and(passes) {
        net.refused(host, reason)
    } else {
        FetchError::Rejected {
            host: host.to_string(),
            reason,
        }
    })
}

/// Whether an error is of the moment, and not of what was asked.
fn passes(code: &str) -> bool {
    const PASSING: [&str; 5] = [
        "maxlag",
        "ratelimited",
        "readonly",
        "cirrussearch-too-busy-error",
        "cirrussearch-backend-error",
    ];
    PASSING.contains(&code) || code.starts_with("internal_api_error")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_error_that_will_pass_is_worth_asking_again() {
        let net = Net::new(0).expect("a client");
        let transient = |code| {
            let body = json!({"error": {"code": code, "info": "why"}});
            checked(&net, "commons.wikimedia.org", Some(body))
                .expect_err("an error")
                .is_transient()
        };
        assert!(transient("cirrussearch-backend-error"));
        assert!(transient("cirrussearch-too-busy-error"));
        assert!(transient("internal_api_error_DBQueryError"));
        assert!(!transient("badvalue"));
    }
}
