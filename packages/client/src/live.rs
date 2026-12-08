//! GraphQL subscriptions over WebSocket.
//!
//! The Dagster webserver serves subscriptions on its GraphQL URL with the
//! `graphql-ws` protocol (the Apollo `subscriptions-transport-ws` messages):
//! `connection_init` → `connection_ack`, then `start` with the operation,
//! then a `data` message per result until `complete`; `ka` keeps the
//! connection alive. TLS uses the same configuration as HTTP, so
//! `tls_server_name` applies here too.
//!
//! [`Live::subscribe`] connects and returns a channel of results; the
//! connection closes when the receiver is dropped.

use std::sync::Arc;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

use crate::ClientError;

/// Results queued per subscription before the reader waits.
const QUEUE: usize = 64;

/// Where and how to open subscriptions for one environment.
#[derive(Debug, Clone)]
pub struct Live {
    url: String,
    tls: Arc<rustls::ClientConfig>,
}

impl Live {
    /// Subscriptions for the GraphQL endpoint at `url` (`http(s)://…`).
    #[must_use]
    pub fn new(url: &str, tls: Arc<rustls::ClientConfig>) -> Self {
        let url = url.trim();
        let url = url.strip_prefix("https://").map_or_else(
            || {
                url.strip_prefix("http://")
                    .map_or_else(|| url.to_owned(), |rest| format!("ws://{rest}"))
            },
            |rest| format!("wss://{rest}"),
        );
        Self { url, tls }
    }

    /// Start `document` with `variables`; each `data` payload's `data`
    /// arrives on the returned channel. Must be called within a Tokio
    /// runtime (the reader runs as a task on it).
    ///
    /// # Errors
    ///
    /// * [`ClientError::Network`] if the connection or handshake fails
    /// * [`ClientError::GraphQl`] if the server rejects the operation
    pub async fn subscribe(
        &self,
        document: String,
        variables: Value,
    ) -> Result<mpsc::Receiver<Result<Value, ClientError>>, ClientError> {
        let mut request = self
            .url
            .as_str()
            .into_client_request()
            .map_err(|e| ClientError::Setup(format!("bad subscription URL: {e}")))?;
        request.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            HeaderValue::from_static("graphql-ws"),
        );
        let connector = tokio_tungstenite::Connector::Rustls(Arc::clone(&self.tls));
        let (mut socket, _) =
            tokio_tungstenite::connect_async_tls_with_config(request, None, false, Some(connector))
                .await
                .map_err(|e| ClientError::Network(format!("subscription: {e}")))?;
        let send = |value: Value| Message::Text(value.to_string().into());
        socket
            .send(send(json!({"type": "connection_init", "payload": {}})))
            .await
            .map_err(|e| ClientError::Network(format!("subscription: {e}")))?;
        // Wait for the acknowledgement (keep-alives may come first).
        loop {
            let message = socket
                .next()
                .await
                .ok_or_else(|| ClientError::Network("subscription closed".to_owned()))?
                .map_err(|e| ClientError::Network(format!("subscription: {e}")))?;
            let Message::Text(text) = message else {
                continue;
            };
            let value: Value = serde_json::from_str(&text)
                .map_err(|e| ClientError::Decode(format!("subscription: {e}")))?;
            match value["type"].as_str() {
                Some("connection_ack") => break,
                Some("connection_error") => {
                    return Err(ClientError::GraphQl(value["payload"].to_string()));
                }
                _ => {}
            }
        }
        socket
            .send(send(json!({
                "id": "1",
                "type": "start",
                "payload": {"query": document, "variables": variables},
            })))
            .await
            .map_err(|e| ClientError::Network(format!("subscription: {e}")))?;
        let (sender, receiver) = mpsc::channel(QUEUE);
        tokio::spawn(async move {
            while let Some(message) = socket.next().await {
                let text = match message {
                    Ok(Message::Text(text)) => text,
                    Ok(Message::Ping(data)) => {
                        let _ = socket.send(Message::Pong(data)).await;
                        continue;
                    }
                    Ok(Message::Close(_)) => break,
                    Ok(_) => continue,
                    Err(e) => {
                        let _ = sender
                            .send(Err(ClientError::Network(format!("subscription: {e}"))))
                            .await;
                        break;
                    }
                };
                let Ok(value) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                let item = match value["type"].as_str() {
                    Some("data") => {
                        let payload = &value["payload"];
                        match payload.get("errors").and_then(Value::as_array) {
                            Some(errors) if !errors.is_empty() => {
                                Err(ClientError::GraphQl(errors[0]["message"].to_string()))
                            }
                            _ => Ok(payload["data"].clone()),
                        }
                    }
                    Some("error") => Err(ClientError::GraphQl(value["payload"].to_string())),
                    Some("complete") => break,
                    _ => continue,
                };
                if sender.send(item).await.is_err() {
                    // The receiver is gone: stop the subscription.
                    let _ = socket.send(send(json!({"id": "1", "type": "stop"}))).await;
                    break;
                }
            }
            let _ = socket.close(None).await;
        });
        Ok(receiver)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_become_websocket_urls() {
        let tls = Arc::new(crate::tls::client_config(None).unwrap());
        assert_eq!(
            Live::new("https://dagster.example.com/graphql", Arc::clone(&tls)).url,
            "wss://dagster.example.com/graphql"
        );
        assert_eq!(
            Live::new("http://localhost:3000/graphql", tls).url,
            "ws://localhost:3000/graphql"
        );
    }
}
