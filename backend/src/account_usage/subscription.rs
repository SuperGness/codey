use anyhow::{Context, Result, bail};
use reqwest::{Client, RequestBuilder};
use serde_json::Value;

use super::{
    MAX_ACCOUNT_USAGE_RESPONSE_BYTES, account_usage_http_client, official_account_request,
    string_field, unix_timestamp,
};
use crate::official_accounts::{OfficialAccountRecord, jwt_claims};

const CHATGPT_API: &str = "https://chatgpt.com/backend-api";

pub(crate) async fn query_subscription_expiry(
    record: &OfficialAccountRecord,
    upstream_proxy: Option<&str>,
) -> Result<Option<u64>> {
    let token = record.auth["tokens"]["access_token"]
        .as_str()
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .context("Codex 官方访问令牌缺失")?;
    let account_id = record
        .account_id
        .clone()
        .or_else(|| organization_id(&record.auth, token));
    let client = account_usage_http_client(upstream_proxy).await?;
    fetch_expiry(&client, CHATGPT_API, token, account_id.as_deref()).await
}

// 组织 ID 可能指向另一个工作区，仅在登录信息没有 ChatGPT 账号 ID 时使用。
fn organization_id(auth: &Value, access_token: &str) -> Option<String> {
    let namespace = "https://api.openai.com/auth";
    if let Some(claims) = auth["tokens"]["id_token"].as_str().and_then(jwt_claims)
        && let Some(orgs) = claims[namespace]["organizations"].as_array()
        && let Some(org) = orgs
            .iter()
            .find(|org| org["is_default"] == true)
            .or_else(|| orgs.first())
        && let Some(id) = string_field(org, &["id"])
    {
        return Some(id);
    }
    let claims = jwt_claims(access_token)?;
    string_field(&claims[namespace], &["poid"])
}

async fn request_json(request: RequestBuilder, token: &str) -> Result<Value> {
    let response = official_account_request(request, token)
        .header("Origin", "https://chatgpt.com")
        .header("Referer", "https://chatgpt.com/")
        .send()
        .await
        .context("请求官方订阅信息失败")?;
    if !response.status().is_success() {
        bail!("官方订阅接口返回 {}", response.status());
    }
    let body = crate::http_response::read_bounded_body(
        response,
        MAX_ACCOUNT_USAGE_RESPONSE_BYTES,
        "官方订阅响应",
    )
    .await?;
    serde_json::from_slice(&body).context("官方订阅响应格式无效")
}

async fn fetch_expiry(
    client: &Client,
    base: &str,
    token: &str,
    account_id: Option<&str>,
) -> Result<Option<u64>> {
    let check = request_json(
        client.get(format!("{base}/accounts/check/v4-2023-04-27")),
        token,
    )
    .await;
    let mut target_id = account_id;
    if let Ok(payload) = &check
        && let Some((id, entry)) = matching_account(payload, account_id)
    {
        if let Ok(Some(expires_at)) = future_expiry(&entry["entitlement"]["expires_at"]) {
            return Ok(Some(expires_at));
        }
        target_id = Some(id);
    }

    // 部分 Plus 账号只有订阅接口提供本期截止时间。工作区不匹配时也只查原账号。
    let Some(id) = target_id.filter(|id| !id.is_empty() && *id != "default") else {
        return check.map(|_| None);
    };
    let subscription = request_json(
        client
            .get(format!("{base}/subscriptions"))
            .query(&[("account_id", id)]),
        token,
    )
    .await?;
    match &subscription["active_until"] {
        Value::Null => Ok(None),
        Value::String(value) if value.trim().is_empty() => Ok(None),
        value => future_expiry(value),
    }
}

fn future_expiry(value: &Value) -> Result<Option<u64>> {
    let invalid = "官方返回的套餐到期时间格式无效";
    let text = value
        .as_str()
        .map(str::trim)
        .filter(|text| text.is_ascii())
        .context(invalid)?;
    let time = crate::chrono::DateTime::parse_from_rfc3339(text).context(invalid)?;
    Ok(u64::try_from(time.timestamp())
        .ok()
        .filter(|time| *time > unix_timestamp()))
}

fn matching_account<'a>(
    payload: &'a Value,
    account_id: Option<&str>,
) -> Option<(&'a str, &'a Value)> {
    let accounts = payload["accounts"].as_object()?;
    let mut candidates = accounts.iter().filter_map(|(key, entry)| {
        let account = &entry["account"];
        if deactivated(entry) || deactivated(account) {
            return None;
        }
        // 映射键可能是 default，优先使用记录里的实际账号 ID。
        let id = account["account_id"]
            .as_str()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .unwrap_or(key);
        Some((id, entry))
    });
    if let Some(expected) = account_id {
        return candidates.find(|(id, _)| id.eq_ignore_ascii_case(expected));
    }
    // 仅凭访问令牌导入时可能没有 ID。多工作区下不能随意挑一个付费套餐。
    candidates.find(|(_, entry)| accounts.len() == 1 || entry["account"]["is_default"] == true)
}

fn deactivated(value: &Value) -> bool {
    ["deactivated", "is_deactivated", "disabled", "is_disabled"]
        .iter()
        .any(|key| value[*key] == true)
        || ["deactivated_at", "disabled_at", "deleted_at"]
            .iter()
            .any(|key| {
                value[*key]
                    .as_str()
                    .is_some_and(|date| !date.trim().is_empty())
            })
        || ["status", "state"].iter().any(|key| {
            value[*key].as_str().is_some_and(|status| {
                matches!(
                    status.trim().to_ascii_lowercase().as_str(),
                    "deactivated" | "disabled" | "deleted" | "inactive" | "suspended"
                )
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    #[test]
    fn missing_account_id_uses_the_default_organization_before_poid() {
        use super::super::tests::unsigned_jwt;
        let id_token = unsigned_jwt(json!({"https://api.openai.com/auth": {
            "organizations": [{"id": "other"}, {"id": "selected", "is_default": true}]
        }}));
        let token = unsigned_jwt(json!({"https://api.openai.com/auth": {"poid": "fallback"}}));
        let auth = json!({"tokens": {"id_token": id_token}});
        assert_eq!(organization_id(&auth, &token).as_deref(), Some("selected"));
        assert_eq!(
            organization_id(&json!({}), &token).as_deref(),
            Some("fallback")
        );
    }

    #[test]
    fn account_selection_respects_the_actual_id_and_ignores_disabled_workspaces() {
        let payload = json!({"accounts": {
            "personal": { "account": {"account_id": "workspace", "is_default": true} },
            "default": { "account": {"account_id": "PERSONAL"} },
            "removed": { "account": {"is_deactivated": true} },
            "closed": { "state": "disabled" },
            "team": { "account": {"plan_type": "team"} }
        }});
        let find = |id| matching_account(&payload, id).map(|(key, _)| key);
        assert_eq!(find(Some("personal")), Some("PERSONAL"));
        assert_eq!(find(Some("team")), Some("team"));
        assert_eq!(find(Some("removed")), None);
        assert_eq!(find(Some("closed")), None);
        assert_eq!(find(Some("unknown")), None);
        assert_eq!(find(None), Some("workspace"));
        let ambiguous = json!({"accounts": {"one": {}, "two": {}}});
        assert!(matching_account(&ambiguous, None).is_none());
    }

    // 仅监听本机，依次核对请求路径和凭据，缺少预期请求或多发一次都会失败。
    async fn lookup(responses: Vec<(&str, u16, Value)>) -> Result<Option<u64>> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/backend-api", listener.local_addr().unwrap());
        let client = super::super::account_usage_default_client_builder()
            .no_proxy()
            .build()
            .unwrap();
        let server = async {
            for (path, status, body) in responses {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut headers = String::new();
                while !headers.ends_with("\r\n\r\n") {
                    assert_ne!(stream.read_line(&mut headers).await.unwrap(), 0);
                }
                assert!(headers.starts_with(&format!("GET /backend-api/{path} HTTP/1.1\r\n")));
                assert!(headers.contains("authorization: Bearer test-token\r\n"));
                assert_eq!(
                    headers
                        .lines()
                        .filter(|line| line.starts_with("user-agent:"))
                        .collect::<Vec<_>>(),
                    ["user-agent: codex_cli_rs"]
                );
                assert!(headers.contains("origin: https://chatgpt.com\r\n"));
                assert!(headers.contains("referer: https://chatgpt.com/\r\n"));
                let response = format!(
                    "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}"
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
            drop(listener);
        };
        let (_, result) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(
                server,
                fetch_expiry(&client, &base, "test-token", Some("acct+a"))
            )
        })
        .await
        .unwrap();
        result
    }

    const CHECK: &str = "accounts/check/v4-2023-04-27";
    const SUBSCRIPTION: &str = "subscriptions?account_id=acct%2Ba";

    #[tokio::test]
    async fn matching_entitlement_uses_the_local_offset_without_a_second_request() {
        let payload = json!({"accounts": {
            "default": {
                "account": {"account_id": "acct+a"},
                "entitlement": {"expires_at": "2099-12-31T23:59:00+08:00"}
            }
        }});
        assert_eq!(
            lookup(vec![(CHECK, 200, payload)]).await.unwrap(),
            Some(4_102_415_940)
        );
    }

    #[tokio::test]
    async fn missing_expired_or_unrelated_entitlements_use_the_target_subscription() {
        for (status, payload) in [
            (
                200,
                json!({"accounts": {"acct+a": {"account": {"plan_type": "plus"}}}}),
            ),
            (
                200,
                json!({"accounts": {"acct+a": {"entitlement": {"expires_at": "2000-01-01T00:00:00Z"}}}}),
            ),
            (
                200,
                json!({"accounts": {"workspace": {
                    "account": {"is_default": true},
                    "entitlement": {"expires_at": "2099-01-01T00:00:00Z"}
                }}}),
            ),
            (403, json!({})),
        ] {
            let result = lookup(vec![
                (CHECK, status, payload),
                (
                    SUBSCRIPTION,
                    200,
                    json!({"active_until": "2099-12-31T15:59:00.000Z", "will_renew": true}),
                ),
            ])
            .await
            .unwrap();
            assert_eq!(result, Some(4_102_415_940));
        }
    }

    #[tokio::test]
    async fn expired_subscription_does_not_supply_an_expiry() {
        let result = lookup(vec![
            (CHECK, 200, json!({"accounts": {}})),
            (
                SUBSCRIPTION,
                200,
                json!({"active_until": "2000-01-01T08:00:00+08:00"}),
            ),
        ])
        .await
        .unwrap();
        assert_eq!(result, None);
    }

    #[tokio::test]
    async fn subscription_never_uses_token_expiry_or_exposes_error_bodies() {
        let lookup_result = |status, body| {
            lookup(vec![
                (CHECK, 200, json!({"accounts": {}})),
                (SUBSCRIPTION, status, body),
            ])
        };
        assert_eq!(
            lookup_result(
                200,
                json!({"exp": 4_102_415_940_u64, "expires_at": "2099-12-31T00:00:00Z"})
            )
            .await
            .unwrap(),
            None
        );
        assert!(
            lookup_result(200, json!({"active_until": "invalid"}))
                .await
                .is_err()
        );
        let error = lookup_result(401, json!({"error": "sensitive"}))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("401"));
        assert!(!error.to_string().contains("sensitive"));
        assert!(!error.is::<super::super::AccountUsageUnauthorized>());
    }
}
