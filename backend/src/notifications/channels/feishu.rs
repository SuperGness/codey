use anyhow::Result;
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};

use super::{
    Confirmation, DeliveryError, DeliveryFailure, NotificationChannelAdapter,
    bounded_remote_message, redact_url,
};
use crate::notifications::formatting::{format_duration, format_timestamp, markdown_text_value};
use crate::notifications::{NotificationChannelConfig, NotificationEvent};

pub(super) struct FeishuChannel<'a> {
    config: &'a NotificationChannelConfig,
}

impl<'a> FeishuChannel<'a> {
    pub(super) fn new(config: &'a NotificationChannelConfig) -> Self {
        Self { config }
    }
}

impl NotificationChannelAdapter for FeishuChannel<'_> {
    fn display_name(&self) -> &'static str {
        "飞书"
    }

    fn configuration_error(&self) -> Option<&'static str> {
        self.config.feishu_webhook_url().err()
    }

    fn build_request(&self, client: &Client, event: &NotificationEvent) -> Result<RequestBuilder> {
        let body = feishu_body(event)?;
        let url = self
            .config
            .feishu_webhook_url()
            .map_err(anyhow::Error::msg)?;
        Ok(client
            .post(url)
            .header("Content-Type", "application/json; charset=utf-8")
            .json(&body))
    }

    fn validate_response(&self, body: &str) -> Confirmation {
        validate_feishu_response(body)
    }

    fn sanitize_error(&self, error: &str) -> String {
        redact_url(error, &self.config.url)
    }
}

fn feishu_body(event: &NotificationEvent) -> Result<Value> {
    let (title, template) = match event.event.as_str() {
        "session.completed" => ("Codex会话完成", "green"),
        "session.failed" => ("Codex会话失败", "red"),
        "session.waiting" | "codey.test" => ("Codex会话等待介入", "orange"),
        _ => ("Codex会话等待介入", "orange"),
    };
    let session_name = markdown_text_value(&event.session_name, "未命名会话");
    let model = markdown_text_value(&event.model, "Codex");
    let reasoning_effort = markdown_text_value(&event.reasoning_effort, "默认");
    let sent_at = markdown_text_value(&format_timestamp(&event.timestamp), "未知");
    let body = json!({
        "msg_type": "interactive",
        "card": {
            "config": {"wide_screen_mode": true},
            "header": {
                "template": template,
                "title": {
                    "tag": "plain_text",
                    "content": title,
                },
            },
            "elements": [{
                "tag": "div",
                "fields": [
                    {
                        "is_short": false,
                        "text": {
                            "tag": "lark_md",
                            "content": format!("**会话标题**\n{session_name}"),
                        },
                    },
                    {
                        "is_short": true,
                        "text": {
                            "tag": "lark_md",
                            "content": format!("**使用模型**\n{model}"),
                        },
                    },
                    {
                        "is_short": true,
                        "text": {
                            "tag": "lark_md",
                            "content": format!("**推理深度**\n{reasoning_effort}"),
                        },
                    },
                    {
                        "is_short": false,
                        "text": {
                            "tag": "lark_md",
                            "content": format!("**发送时间**\n{sent_at}"),
                        },
                    },
                    {
                        "is_short": false,
                        "text": {
                            "tag": "lark_md",
                            "content": format!("**耗时**\n{}", format_duration(event.duration_ms)),
                        },
                    },
                ],
            }],
        },
    });
    Ok(body)
}

fn feishu_response_code(value: &Value) -> Option<i64> {
    value
        .get("code")
        .or_else(|| value.get("StatusCode"))
        .and_then(Value::as_i64)
}

fn validate_feishu_response(body: &str) -> Confirmation {
    let value = serde_json::from_str::<Value>(body)
        .map_err(|_| DeliveryError::uncertain("飞书机器人返回了无法解析的响应"))?;
    let code = feishu_response_code(&value)
        .ok_or_else(|| DeliveryError::uncertain("飞书机器人响应缺少状态码"))?;
    if code == 0 {
        return Ok(Some(code));
    }
    let message = value
        .get("msg")
        .or_else(|| value.get("StatusMessage"))
        .and_then(Value::as_str)
        .unwrap_or("未知错误");
    Err(DeliveryError::new(
        DeliveryFailure::Retryable,
        Some(code),
        format!(
            "飞书机器人返回错误 {code}：{}",
            bounded_remote_message(message)
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notifications::NotificationEvent;

    #[test]
    fn card_body_uses_custom_bot_schema() {
        let mut event =
            NotificationEvent::new("session.completed", "s1", "p1", "gpt-5.4", 192_300, None)
                .with_session_name("发布 Codey 版本")
                .with_reasoning_effort("xhigh");
        event.timestamp = "2026-07-21 20:30:00".to_string();
        let body = feishu_body(&event).unwrap();
        assert_eq!(body["msg_type"], "interactive");
        assert_eq!(body["card"]["header"]["title"]["content"], "Codex会话完成");
        assert_eq!(body["card"]["header"]["template"], "green");
        let fields = body["card"]["elements"][0]["fields"].as_array().unwrap();
        assert_eq!(fields.len(), 5);
        assert!(
            fields[0]["text"]["content"]
                .as_str()
                .unwrap()
                .contains("会话标题")
        );
        assert!(
            fields[0]["text"]["content"]
                .as_str()
                .unwrap()
                .contains("发布 Codey 版本")
        );
        assert!(
            fields[1]["text"]["content"]
                .as_str()
                .unwrap()
                .contains("gpt-5.4")
        );
        assert!(
            fields[2]["text"]["content"]
                .as_str()
                .unwrap()
                .contains("xhigh")
        );
        assert!(
            fields[3]["text"]["content"]
                .as_str()
                .unwrap()
                .contains("发送时间")
        );
        assert!(
            fields[3]["text"]["content"]
                .as_str()
                .unwrap()
                .contains("2026-07-21 20:30:00")
        );
        assert!(
            fields[4]["text"]["content"]
                .as_str()
                .unwrap()
                .contains("3 分 12 秒")
        );
        assert!(body.get("content").is_none());
        let serialized = serde_json::to_string(&body).unwrap();
        assert!(!serialized.contains("\"session_id\""));
        assert!(!serialized.contains("\"profile_id\""));
        assert!(!serialized.contains("\"error\""));
        assert!(body.get("sign").is_none());
    }

    #[test]
    fn waiting_and_failure_cards_have_distinct_titles_and_colors() {
        let waiting = NotificationEvent::new("session.waiting", "s1", "p1", "Codex", 0, None);
        let waiting_body = feishu_body(&waiting).unwrap();
        assert_eq!(
            waiting_body["card"]["header"]["title"]["content"],
            "Codex会话等待介入"
        );
        assert_eq!(waiting_body["card"]["header"]["template"], "orange");

        let failed = NotificationEvent::new("session.failed", "s1", "p1", "Codex", 500, None);
        let failed_body = feishu_body(&failed).unwrap();
        assert_eq!(
            failed_body["card"]["header"]["title"]["content"],
            "Codex会话失败"
        );
        assert_eq!(failed_body["card"]["header"]["template"], "red");
    }

    #[test]
    fn response_requires_an_explicit_success_code() {
        assert!(validate_feishu_response(r#"{"code":0,"msg":"success"}"#).is_ok());
        assert!(
            validate_feishu_response(r#"{"code":19021,"msg":"sign fail"}"#)
                .unwrap_err()
                .message
                .contains("19021")
        );
        assert!(validate_feishu_response("not json").is_err());
        assert!(validate_feishu_response(r#"{"msg":"success"}"#).is_err());
    }

    #[test]
    fn explicit_feishu_rejections_remain_retryable() {
        let config = NotificationChannelConfig::default();
        let channel = FeishuChannel::new(&config);
        for body in [r#"{"code":19021}"#, r#"{"StatusCode":9499}"#] {
            assert_eq!(
                channel.validate_response(body).unwrap_err().kind,
                DeliveryFailure::Retryable
            );
        }
        assert!(channel.validate_response(r#"{"StatusCode":0}"#).is_ok());
    }

    #[test]
    fn transport_errors_do_not_expose_the_webhook_url() {
        let config = NotificationChannelConfig {
            kind: crate::notifications::NotificationChannelKind::Feishu,
            url: "https://open.feishu.cn/open-apis/bot/v2/hook/secret?sign=private".to_string(),
            ..NotificationChannelConfig::default()
        };
        let channel = FeishuChannel::new(&config);

        let error = channel.sanitize_error(
            "request to https://open.feishu.cn/open-apis/bot/v2/hook/secret?sign=private failed",
        );

        assert!(!error.contains("hook/secret"));
        assert!(!error.contains("sign=private"));
        assert!(error.contains("***"));
    }
}
