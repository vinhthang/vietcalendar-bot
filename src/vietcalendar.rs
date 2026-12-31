//! Client for `get_today_lunar` on the `vietcalendar` MCP endpoint.

use std::time::Duration;

use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::json;
use time::Date;

use crate::models::LunarDate;

const TOTAL_LIMIT: Duration = Duration::from_secs(3);

time::serde::format_description!(iso_date, Date, "[year]-[month]-[day]");

/// Today in Vietnam (UTC+7), as computed by `vietcalendar`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Today {
    #[serde(with = "iso_date")]
    pub solar_date: Date,
    pub lunar_date: LunarDate,
    #[serde(rename = "is_vietnam_holiday")]
    pub is_holiday: bool,
}

#[derive(Deserialize)]
struct RpcReply {
    result: Option<ToolResult>,
    error: Option<RpcError>,
}

#[derive(Deserialize)]
struct ToolResult {
    content: Vec<Content>,
}

#[derive(Deserialize)]
struct Content {
    text: String,
}

#[derive(Deserialize)]
struct RpcError {
    message: String,
}

#[derive(Clone)]
pub struct Calendar {
    http: reqwest::Client,
    endpoint: String,
}

impl Calendar {
    pub fn new(base_url: &str) -> Result<Self, reqwest::Error> {
        Self::with_limit(base_url, TOTAL_LIMIT)
    }

    fn with_limit(base_url: &str, limit: Duration) -> Result<Self, reqwest::Error> {
        Ok(Self {
            http: reqwest::Client::builder().timeout(limit).build()?,
            endpoint: format!("{base_url}/mcp"),
        })
    }

    pub async fn today(&self) -> Result<Today, String> {
        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "get_today_lunar", "arguments": {} }
        });
        let response = self
            .http
            .post(&self.endpoint)
            .json(&request)
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if response.status() != StatusCode::OK {
            return Err(format!("the calendar answered {}", response.status()));
        }
        // An error arrives with HTTP 200 as well.
        let reply: RpcReply = response.json().await.map_err(|error| error.to_string())?;
        if let Some(error) = reply.error {
            return Err(format!("the calendar reported: {}", error.message));
        }
        let text = reply
            .result
            .and_then(|result| result.content.into_iter().next())
            .ok_or("the calendar's answer has no content")?
            .text;
        serde_json::from_str(&text).map_err(|error| format!("unexpected calendar data: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::http::StatusCode;
    use axum::routing::post;
    use serde_json::{Value, json};
    use time::macros::date;
    use tokio::net::TcpListener;

    use super::*;

    async fn serve(app: Router) -> Calendar {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        Calendar::with_limit(&url, Duration::from_millis(500)).unwrap()
    }

    async fn answering(status: StatusCode, body: Value) -> Calendar {
        let answer = move || async move { (status, axum::Json(body)) };
        serve(Router::new().route("/mcp", post(answer))).await
    }

    fn tool_result(text: &str) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": { "content": [{ "type": "text", "text": text }] }
        })
    }

    #[tokio::test]
    async fn decodes_the_nested_result_including_lunar_february_30() {
        let payload = json!({
            "solar_date": "2023-03-21",
            "lunar_date": { "day": 30, "month": 2, "year": 2023, "is_leap": false },
            "is_vietnam_holiday": true,
            "timezone": "UTC+7 (Indochina Time)"
        });
        let received = Arc::new(Mutex::new(Value::Null));
        let seen = received.clone();
        let answer = move |axum::Json(request): axum::Json<Value>| async move {
            *seen.lock().unwrap() = request;
            axum::Json(tool_result(&payload.to_string()))
        };
        let calendar = serve(Router::new().route("/mcp", post(answer))).await;

        assert_eq!(
            calendar.today().await,
            Ok(Today {
                solar_date: date!(2023 - 03 - 21),
                lunar_date: LunarDate {
                    day: 30,
                    month: 2,
                    year: 2023,
                    is_leap: false
                },
                is_holiday: true
            })
        );
        assert_eq!(
            *received.lock().unwrap(),
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": { "name": "get_today_lunar", "arguments": {} }
            })
        );
    }

    #[tokio::test]
    async fn a_json_rpc_error_with_http_200_is_a_failure() {
        let error = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "error": { "code": -32602, "message": "Unknown tool" }
        });
        let result = answering(StatusCode::OK, error).await.today().await;
        assert!(result.unwrap_err().contains("Unknown tool"));
    }

    #[tokio::test]
    async fn undecodable_results_are_failures() {
        for text in [
            "not json",
            "{}",
            r#"{"solar_date":"2023-02-30","lunar_date":{"day":1,"month":1,"year":2023,"is_leap":false},"is_vietnam_holiday":false}"#,
        ] {
            let calendar = answering(StatusCode::OK, tool_result(text)).await;
            assert!(calendar.today().await.is_err(), "{text}");
        }
        for body in [json!({}), json!([]), json!({ "result": { "content": [] } })] {
            assert!(answering(StatusCode::OK, body).await.today().await.is_err());
        }
    }

    #[tokio::test]
    async fn only_http_200_is_accepted() {
        let valid = r#"{"solar_date":"2023-03-21","lunar_date":{"day":30,"month":2,"year":2023,"is_leap":false},"is_vietnam_holiday":false}"#;
        for status in [StatusCode::SERVICE_UNAVAILABLE, StatusCode::ACCEPTED] {
            let calendar = answering(status, tool_result(valid)).await;
            assert!(calendar.today().await.is_err(), "{status}");
        }
        let calendar = answering(StatusCode::OK, tool_result(valid)).await;
        assert!(calendar.today().await.is_ok());
    }

    #[tokio::test]
    async fn slow_and_unreachable_servers_are_failures() {
        let slow = || async { tokio::time::sleep(Duration::from_secs(5)).await };
        let calendar = serve(Router::new().route("/mcp", post(slow))).await;
        assert!(calendar.today().await.is_err());
        assert!(
            Calendar::new("http://127.0.0.1:1")
                .unwrap()
                .today()
                .await
                .is_err()
        );
    }

    #[test]
    fn the_total_limit_is_three_seconds() {
        assert_eq!(TOTAL_LIMIT, Duration::from_secs(3));
    }
}
