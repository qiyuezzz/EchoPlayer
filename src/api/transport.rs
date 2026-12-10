//! 适配 QQ 登录接口的重试策略、业务错误码和回调文本格式。

use qqmusic_api::{
    ApiTransport, Client, Credential, HttpBody, Platform, QmError, ReqwestApiTransport, RetryClass,
    TransportRequest, TransportResponse,
};
use serde_json::Value;
use std::sync::Arc;

struct LoginTransport {
    inner: Arc<dyn ApiTransport>,
}

impl LoginTransport {
    fn new(inner: Arc<dyn ApiTransport>) -> Self {
        Self { inner }
    }
}

#[async_trait::async_trait]
impl ApiTransport for LoginTransport {
    async fn execute(
        &self,
        mut request: TransportRequest,
    ) -> qqmusic_api::Result<TransportResponse> {
        let qr_poll = request.url == "https://ssl.ptlogin2.qq.com/ptqrlogin";
        let exchange = match &request.body {
            HttpBody::Json(body) => {
                body.pointer("/req/module").and_then(|value| value.as_str())
                    == Some("QQConnectLogin.LoginServer")
                    && body.pointer("/req/method").and_then(|value| value.as_str())
                        == Some("QQLogin")
            }
            _ => false,
        };
        if exchange
            || request.url == "https://graph.qq.com/oauth2.0/authorize"
            || request
                .url
                .starts_with("https://ssl.ptlogin2.graph.qq.com/check_sig?")
        {
            // 授权码交换和登录跳转可能改变服务端会话，按写操作处理重试。
            request.retry = RetryClass::Write;
        }
        let mut response = self.inner.execute(request).await?;
        if exchange
            && let Ok(body) = serde_json::from_slice::<Value>(&response.body)
            && let Some(code) = [&body["code"], &body["req"]["code"], &body["req_0"]["code"]]
                .into_iter()
                .filter_map(|value| value.as_i64().or_else(|| value.as_str()?.parse().ok()))
                .find(|code| *code != 0)
        {
            return Err(QmError::CgiApi {
                code,
                data: String::new(),
            });
        }
        if qr_poll
            && response.status == 200
            && response.final_url.split('?').next() == Some("https://ssl.ptlogin2.qq.com/ptqrlogin")
            && let Some(body) = normalize_callback(&response.body)
        {
            response.body = body;
        }
        Ok(response)
    }
}

fn normalize_callback(body: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(body)
        .ok()?
        .trim()
        .trim_start_matches('\u{feff}')
        .trim();
    if !text.starts_with("ptuiCB(") {
        return None;
    }
    if text.ends_with(')') {
        Some(format!("{text};").into_bytes())
    } else if text.ends_with(");") && text.as_bytes() != body {
        Some(text.as_bytes().to_vec())
    } else {
        None
    }
}

pub fn new_qq_client(credential: Option<Credential>) -> qqmusic_api::Result<Client> {
    let transport = ReqwestApiTransport::new(Default::default())?;
    Ok(Client::new_with_transport(
        credential,
        Some(Platform::Web),
        Arc::new(LoginTransport::new(Arc::new(transport))),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_optional_ptlogin_callback_semicolon() {
        let raw = b"ptuiCB('66','0','','0','waiting','')";
        assert_eq!(
            normalize_callback(raw).unwrap(),
            b"ptuiCB('66','0','','0','waiting','');"
        );
        assert!(normalize_callback(b"ptuiCB('66','0','','0','waiting','');").is_none());
        assert!(normalize_callback(b"<html>error</html>").is_none());
    }
}
