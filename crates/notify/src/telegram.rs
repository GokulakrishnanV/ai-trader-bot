use async_trait::async_trait;
use secrecy::{ExposeSecret, Secret};
use serde::Serialize;

use crate::describe::describe_signal;
use crate::notifier::{Channel, Notification, NotificationKind, Notifier, NotifyError};
use bot_core::market::TradeRecommendation;

/// Internal trait to allow mocking the HTTP client in tests without spinning up a server.
#[async_trait]
pub trait HttpClient: Send + Sync {
    async fn post_json(
        &self,
        url: &str,
        json_payload: &serde_json::Value,
    ) -> Result<String, String>;
}

/// Real implementation of HttpClient using reqwest.
pub struct ReqwestClient {
    client: reqwest::Client,
}

impl ReqwestClient {
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::new(),
        }
    }
}

impl Default for ReqwestClient {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl HttpClient for ReqwestClient {
    async fn post_json(
        &self,
        url: &str,
        json_payload: &serde_json::Value,
    ) -> Result<String, String> {
        let response = self
            .client
            .post(url)
            .json(json_payload)
            .send()
            .await
            .map_err(|e| e.to_string())?;

        if !response.status().is_success() {
            let error_text = response
                .text()
                .await
                .unwrap_or_else(|_| "Unknown error".to_string());
            return Err(format!("API error: {}", error_text));
        }

        Ok("".to_string())
    }
}

/// Payload sent to the Telegram API.
#[derive(Serialize)]
struct TelegramPayload {
    chat_id: String,
    text: String,
    parse_mode: String,
}

/// A [`Notifier`] implementation that sends messages to Telegram.
pub struct TelegramNotifier<C: HttpClient> {
    client: C,
    bot_token: Secret<String>,
    chat_id: String,
}

impl<C: HttpClient> TelegramNotifier<C> {
    pub fn new(client: C, bot_token: Secret<String>, chat_id: String) -> Self {
        Self {
            client,
            bot_token,
            chat_id,
        }
    }
}

#[async_trait]
impl<C: HttpClient> Notifier for TelegramNotifier<C> {
    async fn send(&self, msg: &Notification) -> Result<(), NotifyError> {
        let text = match &msg.kind {
            NotificationKind::Signal(signal) => {
                let marker = match signal.recommendation {
                    TradeRecommendation::Buy => "🟢",
                    TradeRecommendation::Sell => "🔴",
                };
                format!("{marker} {}", describe_signal(signal))
            }
            NotificationKind::System(system_msg) => {
                format!("🔧 *System Message*\n{}", system_msg)
            }
        };

        let payload = TelegramPayload {
            chat_id: self.chat_id.clone(),
            text,
            parse_mode: "Markdown".to_string(),
        };

        let url = secrecy::SecretString::new(format!(
            "https://api.telegram.org/bot{}/sendMessage",
            self.bot_token.expose_secret()
        ));

        let json_value =
            serde_json::to_value(&payload).map_err(|e| NotifyError::Send(e.to_string()))?;

        self.client
            .post_json(url.expose_secret(), &json_value)
            .await
            .map_err(|e| {
                let token = self.bot_token.expose_secret();
                NotifyError::Send(e.replace(token, "[REDACTED]"))
            })?;

        Ok(())
    }

    fn channel(&self) -> Channel {
        Channel::Telegram
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notifier::Severity;
    use bot_core::market::{Pair, TradeRecommendation};
    use rust_decimal::Decimal;
    use signal::engine::{Signal, SignalReason};
    use std::sync::Arc;
    use tokio::sync::Mutex;

    struct MockHttpClient {
        requests: Arc<Mutex<Vec<(String, serde_json::Value)>>>,
    }

    impl MockHttpClient {
        fn new() -> Self {
            Self {
                requests: Arc::new(Mutex::new(Vec::new())),
            }
        }
    }

    #[async_trait]
    impl HttpClient for MockHttpClient {
        async fn post_json(
            &self,
            url: &str,
            json_payload: &serde_json::Value,
        ) -> Result<String, String> {
            self.requests
                .lock()
                .await
                .push((url.to_string(), json_payload.clone()));
            Ok("".to_string())
        }
    }

    #[tokio::test]
    async fn test_telegram_notifier_formats_signal() {
        let mock_client = MockHttpClient::new();
        let requests = mock_client.requests.clone();

        let notifier = TelegramNotifier::new(
            mock_client,
            Secret::new("fake-token".to_string()),
            "chat-123".to_string(),
        );

        let signal = Signal {
            pair: Pair::new("WETH/USDC"),
            price: Decimal::new(2000, 0),
            recommendation: TradeRecommendation::Sell,
            reason: SignalReason::Momentum {
                rsi: Decimal::new(741, 1),
                macd_histogram: Decimal::new(-51, 2),
                rsi_threshold: 70,
            },
        };

        let msg = Notification {
            severity: Severity::Info,
            kind: NotificationKind::Signal(signal),
        };

        notifier.send(&msg).await.unwrap();

        let reqs = requests.lock().await;
        assert_eq!(reqs.len(), 1);

        let (url, payload) = &reqs[0];
        assert_eq!(url, "https://api.telegram.org/botfake-token/sendMessage");
        assert_eq!(payload["chat_id"], "chat-123");
        assert_eq!(payload["parse_mode"], "Markdown");

        let text = payload["text"].as_str().unwrap();
        assert_eq!(
            text,
            "🔴 SELL WETH/USDC at 2000\n\
             Why: RSI 74.1 is overbought (above 70) and MACD histogram -0.51 shows momentum turning down."
        );
    }

    struct FailingHttpClient;

    #[async_trait]
    impl HttpClient for FailingHttpClient {
        async fn post_json(
            &self,
            url: &str,
            _json_payload: &serde_json::Value,
        ) -> Result<String, String> {
            Err(format!("Connection timeout connecting to {}", url))
        }
    }

    #[tokio::test]
    async fn test_telegram_notifier_redacts_secret_in_error() {
        let notifier = TelegramNotifier::new(
            FailingHttpClient,
            Secret::new("super-secret-token-12345".to_string()),
            "chat-123".to_string(),
        );

        let msg = Notification {
            severity: Severity::Info,
            kind: NotificationKind::System("test alert".to_string()),
        };

        let err = notifier.send(&msg).await.unwrap_err();
        let err_str = err.to_string();
        assert!(
            !err_str.contains("super-secret-token-12345"),
            "Secret token leaked in error message!"
        );
        assert!(
            err_str.contains("[REDACTED]"),
            "Expected [REDACTED] in error message: {}",
            err_str
        );
    }
}
