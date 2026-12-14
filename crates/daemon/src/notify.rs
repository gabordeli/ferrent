//! Notification router: events → rules → durable outbox → webhook/Telegram.
//!
//! One record per (event, channel) is written before delivery, so a restart
//! resumes instead of duplicating. Webhooks POST JSON with an optional
//! HMAC signature; Telegram uses the Bot API with `retry_after` support.
//! Failures back off exponentially and dead-letter after [`MAX_ATTEMPTS`].
//! Telegram deliveries can be digested and held during quiet hours; webhooks
//! are always immediate.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::NotifySmtpConfig;
use crate::events::{EventKind, HookEvent};
use crate::state::TorrentQuery;
use crate::store::{StateStore, StoreError, StoreOp};

pub const DELIVERY_PREFIX: &str = "notify:delivery:";
pub const NEXT_KEY: &str = "notify:next";
pub const DEDUPE_PREFIX: &str = "notify:dedupe:";
pub const MAX_ATTEMPTS: u32 = 5;
pub const DEFAULT_TIMEOUT_MS: u64 = 5_000;
pub const BACKOFF_BASE_SECS: u64 = 5;
pub const BACKOFF_CAP_SECS: u64 = 300;
/// Telegram's message limit.
pub const TELEGRAM_MAX_CHARS: usize = 4_096;
/// Longest save path kept in a chat message before a middle elision.
const MESSAGE_PATH_CHARS: usize = 72;
/// Default API root (overridable per channel for tests).
pub const TELEGRAM_API_BASE: &str = "https://api.telegram.org";

/// One configured webhook channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct WebhookRule {
    pub url: String,
    pub secret: String,
    pub events: Vec<String>,
    pub enabled: bool,
    pub timeout_ms: u64,
}

impl Default for WebhookRule {
    fn default() -> Self {
        Self {
            url: String::new(),
            secret: String::new(),
            events: Vec::new(),
            enabled: true,
            timeout_ms: DEFAULT_TIMEOUT_MS,
        }
    }
}

impl WebhookRule {
    pub fn validate(&self) -> Result<(), String> {
        let url = self.url.trim();
        if url.is_empty() {
            return Err("webhook url must not be empty".to_owned());
        }
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err(format!("webhook url must be http(s), got {url:?}"));
        }
        if url
            .split_once("://")
            .map_or("", |(_, rest)| rest)
            .split('/')
            .next()
            .unwrap_or("")
            .is_empty()
        {
            return Err(format!("webhook url has no host: {url:?}"));
        }
        if !(100..=60_000).contains(&self.timeout_ms) {
            return Err("webhook timeout must be between 100 and 60000 ms".to_owned());
        }
        for event in &self.events {
            if EventKind::from_config(event).is_none() {
                return Err(format!("webhook event {event:?} is unknown"));
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn wants(&self, kind: EventKind) -> bool {
        self.events.is_empty()
            || self
                .events
                .iter()
                .any(|event| EventKind::from_config(event) == Some(kind))
    }
}

/// One configured Telegram channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct TelegramRule {
    pub bot_token: String,
    pub chat_id: String,
    /// Forum topic id; empty for the main chat.
    pub message_thread_id: String,
    pub events: Vec<String>,
    /// Only deliver events with this label (empty = every label).
    pub label: String,
    pub enabled: bool,
    /// API root; overridable for tests.
    pub api_base: String,
    pub timeout_ms: u64,
    /// `immediate` or `digest`.
    pub mode: String,
    /// One combined message per this many seconds; 0 when immediate.
    pub digest_every_secs: u64,
}

impl Default for TelegramRule {
    fn default() -> Self {
        Self {
            bot_token: String::new(),
            chat_id: String::new(),
            message_thread_id: String::new(),
            events: Vec::new(),
            label: String::new(),
            enabled: true,
            api_base: TELEGRAM_API_BASE.to_owned(),
            timeout_ms: DEFAULT_TIMEOUT_MS,
            mode: "immediate".to_owned(),
            digest_every_secs: 0,
        }
    }
}

/// Entries in one aggregated message; a bigger batch would be unreadable.
const DIGEST_BATCH: usize = 50;

/// The intervals the GUI offers; the config accepts anything in this range.
pub const DIGEST_PRESETS: [u64; 4] = [300, 900, 1800, 3600];

/// The effective digest interval of a channel.
///
/// `error` never waits: the caller passes the event kind and gets 0 for it.
#[must_use]
pub fn digest_interval(mode: &str, secs: u64) -> u64 {
    if mode.trim() == "digest" {
        secs.clamp(60, 3600)
    } else {
        0
    }
}

/// Checks the mode/interval pair of a channel.
pub fn validate_digest(mode: &str, secs: u64) -> Result<(), String> {
    match mode.trim() {
        "immediate" => Ok(()),
        "digest" if (60..=3600).contains(&secs) => Ok(()),
        "digest" => Err("a digest interval must be between 60 and 3600 seconds".to_owned()),
        other => Err(format!("unknown delivery mode {other:?}")),
    }
}

impl TelegramRule {
    pub fn validate(&self) -> Result<(), String> {
        if self.bot_token.trim().is_empty() {
            return Err("telegram bot_token must not be empty".to_owned());
        }
        if self.chat_id.trim().is_empty() {
            return Err("telegram chat_id must not be empty".to_owned());
        }
        let base = self.api_base.trim();
        if !(base.starts_with("http://") || base.starts_with("https://")) {
            return Err("telegram api_base must be http(s)".to_owned());
        }
        if !(100..=60_000).contains(&self.timeout_ms) {
            return Err("telegram timeout must be between 100 and 60000 ms".to_owned());
        }
        for event in &self.events {
            if EventKind::from_config(event).is_none() {
                return Err(format!("telegram event {event:?} is unknown"));
            }
        }
        validate_digest(&self.mode, self.digest_every_secs)?;
        Ok(())
    }

    #[must_use]
    pub fn wants(&self, kind: EventKind) -> bool {
        self.events.is_empty()
            || self
                .events
                .iter()
                .any(|event| EventKind::from_config(event) == Some(kind))
    }

    #[must_use]
    pub fn allows_label(&self, label: &str) -> bool {
        self.label.trim().is_empty() || self.label.trim() == label
    }
}

/// The configured rules for one enqueue pass.
#[derive(Debug, Clone, Copy)]
pub struct NotifyRules<'a> {
    pub webhooks: &'a [WebhookRule],
    pub telegram: &'a [TelegramRule],
    /// The single SMTP mailbox, when enabled.
    pub smtp: Option<&'a NotifySmtpConfig>,
    /// Where the sealing key lives; the queued delivery carries the path, not
    /// the plaintext password.
    pub key_path: &'a str,
    /// Global label filter; empty accepts every label.
    pub label_filter: &'a str,
    /// The notification timezone; the message clock is rendered in it.
    pub timezone: &'a chrono_tz::Tz,
}

impl NotifyRules<'_> {
    #[must_use]
    pub fn allows_label(&self, label: &str) -> bool {
        self.label_filter.trim().is_empty() || self.label_filter.trim() == label
    }

    /// The event time as a wall clock (`14:32`) in the notification timezone.
    #[must_use]
    pub fn clock(&self, at_unix: i64) -> String {
        chrono::DateTime::from_timestamp(at_unix, 0).map_or_else(String::new, |utc| {
            utc.with_timezone(self.timezone).format("%H:%M").to_string()
        })
    }
}

/// The Telegram endpoint of one delivery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelegramTarget {
    pub api_base: String,
    pub bot_token: String,
    pub chat_id: String,
    pub message_thread_id: String,
}

/// The SMTP endpoint of one delivery.
///
/// The password rides in the outbox like the Telegram bot token does: the
/// store is 0600 and the retry needs the credential after a restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmtpTarget {
    pub host: String,
    pub port: u16,
    pub username: String,
    /// The sealed value; [`send_email`] opens it with `key_path`.
    pub password: String,
    pub key_path: String,
    pub from: String,
    pub to: Vec<String>,
    pub tls: String,
}

/// One queued delivery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivery {
    pub seq: u64,
    pub event_seq: u64,
    pub event: EventKind,
    pub torrent_id: u64,
    pub name: String,
    pub infohash: String,
    pub label: String,
    pub url: String,
    pub secret: String,
    /// The engine's error text, empty for a healthy event.
    #[serde(default)]
    pub error: String,
    /// Where the torrent lives on disk when the event fired.
    #[serde(default)]
    pub save_path: String,
    /// The event time as a wall clock (`14:32`) in the notification timezone.
    #[serde(default)]
    pub clock: String,
    /// Set for Telegram deliveries.
    #[serde(default)]
    pub telegram: Option<TelegramTarget>,
    /// Set for SMTP deliveries.
    #[serde(default)]
    pub smtp: Option<SmtpTarget>,
    /// One combined message per this many seconds; 0 sends immediately.
    #[serde(default)]
    pub digest_every_secs: u64,
    pub timeout_ms: u64,
    pub attempt: u32,
    pub next_at: i64,
    pub dead: bool,
    pub last_status: Option<u16>,
    pub last_error: Option<String>,
    pub created_at: i64,
}

impl Delivery {
    #[must_use]
    pub fn body(&self) -> String {
        serde_json::json!({
            "event": self.event.as_str(),
            "torrent": {
                "id": self.torrent_id,
                "name": self.name,
                "infohash": self.infohash,
                "label": self.label,
                "save_path": self.save_path,
            },
            "error": self.error,
            "delivery": self.seq,
            "at": self.created_at,
        })
        .to_string()
    }

    #[must_use]
    pub fn signature(&self) -> Option<String> {
        if self.secret.is_empty() {
            None
        } else {
            Some(format!(
                "sha256={}",
                hex(&hmac_sha256(self.secret.as_bytes(), self.body().as_bytes()))
            ))
        }
    }

    /// Subject line of the e-mail delivery.
    #[must_use]
    pub fn email_subject(&self) -> String {
        format!("Ferrent: {} {name}", self.event.as_str(), name = self.name)
    }

    /// Plain-text body of the e-mail delivery.
    ///
    /// Telegram's HTML markup would show up as literal tags in a text mail, so
    /// the mailbox gets its own lines.
    #[must_use]
    pub fn email_body(&self) -> String {
        let mut body = format!("Event: {}\nTorrent: {}\n", self.event.as_str(), self.name);
        if !self.error.is_empty() {
            body.push_str(&format!("Error: {}\n", self.error));
        }
        if !self.save_path.is_empty() {
            body.push_str(&format!("Saved to: {}\n", self.save_path));
        }
        if !self.label.is_empty() {
            body.push_str(&format!("Label: {}\n", self.label));
        }
        if !self.infohash.is_empty() {
            body.push_str(&format!("Info hash: {}\n", self.infohash));
        }
        body.push_str(&format!("Torrent id: {}\n", self.torrent_id));
        if !self.clock.is_empty() {
            body.push_str(&format!("At: {}\n", self.clock));
        }
        body
    }

    /// HTML body of the e-mail delivery.
    ///
    /// Inline styles and a table layout only: mail clients strip stylesheets
    /// and ignore most modern CSS, so the card has to stand on its own.
    #[must_use]
    pub fn email_html(&self) -> String {
        let accent = match self.event {
            EventKind::Finished => "#16a34a",
            EventKind::Error => "#dc2626",
            _ => "#64748b",
        };
        let title = match self.event {
            EventKind::Finished => "Torrent finished",
            EventKind::Error => "Torrent failed",
            _ => "Torrent event",
        };
        let mut rows = String::new();
        if !self.error.is_empty() {
            rows.push_str(&meta_row("Error", &self.error));
        }
        if !self.save_path.is_empty() {
            rows.push_str(&meta_row("Saved to", &self.save_path));
        }
        if !self.label.is_empty() {
            rows.push_str(&meta_row("Label", &self.label));
        }
        if !self.infohash.is_empty() {
            rows.push_str(&meta_row("Info hash", &self.infohash));
        }
        rows.push_str(&meta_row("Torrent id", &self.torrent_id.to_string()));
        if !self.clock.is_empty() {
            rows.push_str(&meta_row("When", &self.clock));
        }
        format!(
            r#"<div style="background:#f2f5f9;padding:24px">
  <div style="max-width:560px;margin:0 auto;background:#ffffff;border:1px solid #e3e8ee;border-radius:12px;overflow:hidden">{header}
    <div style="padding:22px 24px 24px;font-family:-apple-system,Segoe UI,Roboto,Helvetica,Arial,sans-serif">
      <div style="display:inline-block;background:{accent};color:#ffffff;font-size:11px;font-weight:600;letter-spacing:0.06em;padding:4px 10px;border-radius:999px">{event}</div>
      <h1 style="margin:14px 0 4px;font-size:20px;line-height:1.3;color:#0d1b2a">{title}</h1>
      <p style="margin:0 0 18px;font-size:15px;line-height:1.4;color:#334155">{name}</p>
      <table role="presentation" cellpadding="0" cellspacing="0" style="width:100%;border-collapse:collapse;font-size:13px">{rows}</table>
    </div>{footer}
  </div>
</div>"#,
            header = EMAIL_HEADER,
            footer = email_footer("notification"),
            event = self.event.as_str(),
            title = title,
            name = escape_html(&self.name),
            rows = rows,
        )
    }

    /// HTML body for an aggregated e-mail.
    #[must_use]
    pub fn email_digest_html(&self, plain: &str) -> String {
        let rows = plain
            .lines()
            .map(|line| {
                format!(
                    "<div style=\"padding:3px 0;border-bottom:1px solid #f1f4f8\">{}</div>",
                    escape_html(line)
                )
            })
            .collect::<String>();
        format!(
            r#"<div style="background:#f2f5f9;padding:24px">
  <div style="max-width:560px;margin:0 auto;background:#ffffff;border:1px solid #e3e8ee;border-radius:12px;overflow:hidden">{header}
    <div style="padding:22px 24px 24px;font-family:-apple-system,Segoe UI,Roboto,Helvetica,Arial,sans-serif;font-size:14px;line-height:1.5;color:#334155">{rows}</div>{footer}
  </div>
</div>"#,
            header = EMAIL_HEADER,
            footer = email_footer("digest"),
            rows = rows,
        )
    }

    /// The Telegram message for one delivery.
    #[must_use]
    pub fn telegram_text(&self) -> String {
        let mut text = format!("<b>{}</b>", escape_html(self.event.as_str()));
        if !self.clock.is_empty() {
            text.push_str(&format!(" · {}", escape_html(&self.clock)));
        }
        text.push('\n');
        text.push_str(&escape_html(&self.name));
        if !self.error.is_empty() {
            text.push_str(&format!("\n{}", escape_html(&self.error)));
        }
        if !self.label.is_empty() {
            text.push_str(&format!("\nlabel: {}", escape_html(&self.label)));
        }
        if !self.save_path.is_empty() {
            text.push_str(&format!(
                "\nsaved to: {}",
                escape_html(&elide_middle(&self.save_path, MESSAGE_PATH_CHARS))
            ));
        }
        truncate_chars(&text, TELEGRAM_MAX_CHARS)
    }

    fn channel_key(&self) -> String {
        if let Some(target) = &self.smtp {
            format!("email:{}:{}", target.from, target.to.join(","))
        } else if let Some(target) = &self.telegram {
            format!("telegram:{}:{}", target.chat_id, target.message_thread_id)
        } else {
            format!("webhook:{}", self.url)
        }
    }

    /// `14:32 Name`, so a digest row says when it happened.
    fn clocked_name(&self) -> String {
        if self.clock.is_empty() {
            self.name.clone()
        } else {
            format!("{} {}", self.clock, self.name)
        }
    }
}

/// A send function: the delivery plus the digest bodies when the channel
/// aggregates (HTML for Telegram, plain for e-mail).
pub type Sender<'a> = &'a mut dyn FnMut(&Delivery, Option<&str>, Option<&str>) -> SendOutcome;

/// What one send attempt produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendOutcome {
    pub status: Option<u16>,
    pub error: Option<String>,
    /// Telegram 429 hint.
    pub retry_after: Option<u64>,
}

impl SendOutcome {
    #[must_use]
    pub fn ok(status: u16) -> Self {
        Self {
            status: Some(status),
            error: None,
            retry_after: None,
        }
    }

    #[must_use]
    pub fn failed(status: Option<u16>, error: impl Into<String>) -> Self {
        Self {
            status,
            error: Some(error.into()),
            retry_after: None,
        }
    }

    /// Whether another attempt can help (transport error, 5xx, 429).
    #[must_use]
    pub fn retryable(&self) -> bool {
        match self.status {
            Some(status) if (200..300).contains(&status) => false,
            Some(429) => true,
            Some(status) if status >= 500 => true,
            Some(_) => false,
            None => true,
        }
    }
}

fn agent(timeout_ms: u64) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_millis(timeout_ms.clamp(100, 60_000))))
        .http_status_as_error(false)
        .build()
        .into()
}

/// Sends one delivery (webhook JSON or Telegram message).
#[must_use]
pub fn send(delivery: &Delivery, html: Option<&str>, plain: Option<&str>) -> SendOutcome {
    match (&delivery.telegram, &delivery.smtp) {
        (Some(target), _) => send_telegram(delivery, target, html),
        (_, Some(target)) => send_email(delivery, target, plain),
        _ => send_webhook(delivery),
    }
}

/// Sends one e-mail through the configured mailbox.
#[must_use]
pub fn send_email(delivery: &Delivery, target: &SmtpTarget, text: Option<&str>) -> SendOutcome {
    use lettre::message::Mailbox;
    use lettre::transport::smtp::authentication::Credentials;

    let from: Mailbox = match target.from.parse() {
        Ok(mailbox) => mailbox,
        Err(error) => return SendOutcome::failed(None, format!("from: {error}")),
    };
    let mut builder = lettre::Message::builder()
        .from(from)
        .subject(delivery.email_subject());
    for address in &target.to {
        match address.parse::<Mailbox>() {
            Ok(mailbox) => builder = builder.to(mailbox),
            Err(error) => return SendOutcome::failed(None, format!("to {address}: {error}")),
        }
    }
    // `text` carries the Telegram digest markup; e-mail sends its own parts.
    use lettre::message::header::{ContentDisposition, ContentId, ContentType};
    use lettre::message::{MultiPart, SinglePart};
    let (body, html) = match text {
        Some(digest) => (digest.to_owned(), delivery.email_digest_html(digest)),
        None => (delivery.email_body(), delivery.email_html()),
    };
    let alternative = MultiPart::alternative_plain_html(body, html);
    let logo = SinglePart::builder()
        .header(ContentType::parse("image/png").expect("static content type"))
        .header(ContentId::from("ferrent-logo".to_owned()))
        .header(ContentDisposition::inline())
        .body(EMAIL_LOGO.to_vec());
    let message = MultiPart::related().multipart(alternative).singlepart(logo);
    let email = match builder.multipart(message) {
        Ok(email) => email,
        Err(error) => return SendOutcome::failed(None, error.to_string()),
    };
    let timeout = Some(Duration::from_millis(
        delivery.timeout_ms.clamp(100, 60_000),
    ));
    let transport = match target.tls.trim() {
        "implicit" => lettre::SmtpTransport::relay(&target.host),
        "none" => Ok(lettre::SmtpTransport::builder_dangerous(&target.host)),
        _ => lettre::SmtpTransport::starttls_relay(&target.host),
    };
    let mut transport = match transport {
        Ok(builder) => builder.port(target.port).timeout(timeout),
        Err(error) => return SendOutcome::failed(None, error.to_string()),
    };
    if !target.username.is_empty() {
        let password = match crate::secrets::SecretKey::load(std::path::Path::new(&target.key_path))
        {
            Ok(key) => match key.open(&target.password) {
                Ok(password) => password,
                Err(error) => return SendOutcome::failed(None, error),
            },
            Err(error) => return SendOutcome::failed(None, error),
        };
        transport = transport.credentials(Credentials::new(target.username.clone(), password));
    }
    use lettre::Transport as _;
    match transport.build().send(&email) {
        Ok(response) => SendOutcome::ok(u16::from(response.code())),
        Err(error) => SendOutcome::failed(None, error.to_string()),
    }
}

/// Sends the webhook JSON body.
#[must_use]
pub fn send_webhook(delivery: &Delivery) -> SendOutcome {
    let agent = agent(delivery.timeout_ms);
    let body = delivery.body();
    let mut request = agent
        .post(delivery.url.trim())
        .header("Content-Type", "application/json")
        .header("X-Ferrent-Event", delivery.event.as_str())
        .header("X-Ferrent-Delivery", delivery.seq.to_string());
    if let Some(signature) = delivery.signature() {
        request = request.header("X-Ferrent-Signature", signature);
    }
    match request.send(body.as_bytes()) {
        Ok(response) => SendOutcome::ok(response.status().as_u16()),
        Err(error) => SendOutcome::failed(None, error.to_string()),
    }
}

/// Sends one Telegram message; on 429 it reports the server's `retry_after`.
#[must_use]
pub fn send_telegram(
    delivery: &Delivery,
    target: &TelegramTarget,
    text: Option<&str>,
) -> SendOutcome {
    let agent = agent(delivery.timeout_ms);
    let url = format!(
        "{}/bot{}/sendMessage",
        target.api_base.trim_end_matches('/'),
        target.bot_token
    );
    let mut payload = serde_json::json!({
        "chat_id": target.chat_id,
        "text": text.map_or_else(|| delivery.telegram_text(), str::to_owned),
        "parse_mode": "HTML",
        "disable_web_page_preview": true,
    });
    if !target.message_thread_id.trim().is_empty() {
        payload["message_thread_id"] = serde_json::Value::String(target.message_thread_id.clone());
    }
    let body = payload.to_string();
    match agent
        .post(&url)
        .header("Content-Type", "application/json")
        .send(body.as_bytes())
    {
        Ok(response) => {
            let status = response.status().as_u16();
            if status == 429 {
                let body = response.into_body().read_to_string().unwrap_or_default();
                let retry_after = serde_json::from_str::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|value| {
                        value
                            .get("parameters")
                            .and_then(|parameters| parameters.get("retry_after"))
                            .and_then(serde_json::Value::as_u64)
                    });
                return SendOutcome {
                    status: Some(429),
                    error: Some("telegram rate limit".to_owned()),
                    retry_after,
                };
            }
            if (200..300).contains(&status) {
                return SendOutcome::ok(status);
            }
            let body = response.into_body().read_to_string().unwrap_or_default();
            SendOutcome::failed(Some(status), telegram_error(&body))
        }
        Err(error) => SendOutcome::failed(None, error.to_string()),
    }
}

/// The API's own explanation for a rejected message.
///
/// Telegram answers with `{"ok":false,"error_code":400,"description":"Bad
/// Request: chat not found"}`, and the description is the part an operator can
/// act on; a bare 400 next to an empty error is not.
fn telegram_error(body: &str) -> String {
    let description = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("description")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        });
    let text = description.unwrap_or_else(|| body.trim().to_owned());
    let text = text.trim();
    if text.is_empty() {
        return "the bot API rejected the message".to_owned();
    }
    text.chars().take(300).collect()
}

/// HMAC-SHA256 (RFC 2104).
#[must_use]
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut padded = [0_u8; 64];
    if key.len() > 64 {
        padded[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        padded[..key.len()].copy_from_slice(key);
    }
    let mut inner_pad = [0x36_u8; 64];
    let mut outer_pad = [0x5c_u8; 64];
    for index in 0..64 {
        inner_pad[index] ^= padded[index];
        outer_pad[index] ^= padded[index];
    }
    let mut inner = Sha256::new();
    inner.update(inner_pad);
    inner.update(data);
    let inner = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(outer_pad);
    outer.update(inner);
    outer.finalize().into()
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

fn delivery_key(seq: u64) -> String {
    format!("{DELIVERY_PREFIX}{seq:020}")
}

fn dedupe_key(event_seq: u64, channel: &str) -> String {
    format!(
        "{DEDUPE_PREFIX}{event_seq}:{}",
        hex(&Sha256::digest(channel.as_bytes()))
    )
}

fn finished_key(torrent_id: u64, infohash: &str) -> String {
    format!("notify:finished:{torrent_id}:{infohash}")
}

/// Backoff for the next attempt, in seconds.
#[must_use]
pub fn backoff_secs(attempt: u32) -> u64 {
    let factor = 1_u64 << attempt.saturating_sub(1).min(6);
    (BACKOFF_BASE_SECS * factor).min(BACKOFF_CAP_SECS)
}

/// Enqueues one delivery per matching channel.
pub fn enqueue(
    store: &mut dyn StateStore,
    event: &HookEvent,
    label: &str,
    rules: NotifyRules<'_>,
) -> Result<usize, StoreError> {
    enqueue_at(store, event, label, rules, now_unix())
}

/// Enqueues at a fixed clock, for tests.
pub fn enqueue_at(
    store: &mut dyn StateStore,
    event: &HookEvent,
    label: &str,
    rules: NotifyRules<'_>,
    now: i64,
) -> Result<usize, StoreError> {
    if !rules.allows_label(label) {
        return Ok(0);
    }
    // A finished torrent can emit a fresh Finished event after a restart or a
    // recheck. The event seq dedupe would treat that as a new notification,
    // so remember the completion itself: one finished message per torrent.
    let finished_marker = (event.kind == EventKind::Finished)
        .then(|| finished_key(event.torrent_id, &event.infohash));
    if let Some(key) = &finished_marker {
        if store.get(key)?.is_some() {
            return Ok(0);
        }
    }
    let error = event.error.clone().unwrap_or_default();
    let save_path = event.save_path.clone();
    let clock = rules.clock(event.at_unix);
    let mut queued = 0;
    let mut operations = Vec::new();
    let mut next = read_u64(store, NEXT_KEY)?;
    for rule in rules
        .webhooks
        .iter()
        .filter(|rule| rule.enabled && rule.wants(event.kind))
    {
        let url = rule.url.trim();
        let dedupe = dedupe_key(event.seq, &format!("webhook:{url}"));
        if store.get(&dedupe)?.is_some() {
            continue;
        }
        next = next.saturating_add(1);
        let delivery = Delivery {
            seq: next,
            event_seq: event.seq,
            event: event.kind,
            torrent_id: event.torrent_id,
            name: event.name.clone(),
            infohash: event.infohash.clone(),
            label: label.to_owned(),
            url: url.to_owned(),
            secret: rule.secret.clone(),
            error: error.clone(),
            save_path: save_path.clone(),
            clock: clock.clone(),
            telegram: None,
            smtp: None,
            // A digest would have to split a JSON body; webhooks stay immediate.
            digest_every_secs: 0,
            timeout_ms: rule.timeout_ms.clamp(100, 60_000),
            attempt: 0,
            next_at: now,
            dead: false,
            last_status: None,
            last_error: None,
            created_at: now,
        };
        push_delivery(&mut operations, &delivery, dedupe)?;
        queued += 1;
    }
    for rule in rules
        .telegram
        .iter()
        .filter(|rule| rule.enabled && rule.wants(event.kind) && rule.allows_label(label))
    {
        let target = TelegramTarget {
            api_base: rule.api_base.trim().to_owned(),
            bot_token: rule.bot_token.trim().to_owned(),
            chat_id: rule.chat_id.trim().to_owned(),
            message_thread_id: rule.message_thread_id.trim().to_owned(),
        };
        let dedupe = dedupe_key(
            event.seq,
            &format!("telegram:{}:{}", target.chat_id, target.message_thread_id),
        );
        if store.get(&dedupe)?.is_some() {
            continue;
        }
        next = next.saturating_add(1);
        let delivery = Delivery {
            seq: next,
            event_seq: event.seq,
            event: event.kind,
            torrent_id: event.torrent_id,
            name: event.name.clone(),
            infohash: event.infohash.clone(),
            label: label.to_owned(),
            url: String::new(),
            secret: String::new(),
            error: error.clone(),
            save_path: save_path.clone(),
            clock: clock.clone(),
            telegram: Some(target),
            smtp: None,
            digest_every_secs: if event.kind == EventKind::Error {
                0
            } else {
                digest_interval(&rule.mode, rule.digest_every_secs)
            },
            timeout_ms: rule.timeout_ms.clamp(100, 60_000),
            attempt: 0,
            next_at: now,
            dead: false,
            last_status: None,
            last_error: None,
            created_at: now,
        };
        push_delivery(&mut operations, &delivery, dedupe)?;
        queued += 1;
    }
    if let Some(smtp) = rules
        .smtp
        .filter(|smtp| smtp.enabled && smtp.wants(event.kind.as_str()))
    {
        let target = SmtpTarget {
            host: smtp.host.trim().to_owned(),
            port: smtp.port,
            username: smtp.username.trim().to_owned(),
            password: smtp.password.clone(),
            key_path: rules.key_path.to_owned(),
            from: smtp.from.trim().to_owned(),
            to: smtp
                .to
                .iter()
                .map(|address| address.trim().to_owned())
                .collect(),
            tls: smtp.tls.trim().to_owned(),
        };
        let dedupe = dedupe_key(
            event.seq,
            &format!("email:{}:{}", target.from, target.to.join(",")),
        );
        if store.get(&dedupe)?.is_none() {
            next = next.saturating_add(1);
            let delivery = Delivery {
                seq: next,
                event_seq: event.seq,
                event: event.kind,
                torrent_id: event.torrent_id,
                name: event.name.clone(),
                infohash: event.infohash.clone(),
                label: label.to_owned(),
                url: String::new(),
                secret: String::new(),
                error: error.clone(),
                save_path: save_path.clone(),
                clock: clock.clone(),
                telegram: None,
                smtp: Some(target),
                digest_every_secs: if event.kind == EventKind::Error {
                    0
                } else {
                    digest_interval(&smtp.mode, smtp.digest_every_secs)
                },
                timeout_ms: smtp.timeout_ms.clamp(100, 60_000),
                attempt: 0,
                next_at: now,
                dead: false,
                last_status: None,
                last_error: None,
                created_at: now,
            };
            push_delivery(&mut operations, &delivery, dedupe)?;
            queued += 1;
        }
    }
    if queued > 0 {
        if let Some(key) = finished_marker {
            operations.push(StoreOp::Put {
                key,
                value: b"1".to_vec(),
            });
        }
    }
    if !operations.is_empty() {
        operations.push(StoreOp::Put {
            key: NEXT_KEY.to_owned(),
            value: next.to_le_bytes().to_vec(),
        });
        store.batch(operations)?;
    }
    Ok(queued)
}

fn push_delivery(
    operations: &mut Vec<StoreOp>,
    delivery: &Delivery,
    dedupe: String,
) -> Result<(), StoreError> {
    let bytes =
        serde_json::to_vec(delivery).map_err(|error| StoreError::Backend(error.to_string()))?;
    operations.push(StoreOp::Put {
        key: delivery_key(delivery.seq),
        value: bytes,
    });
    operations.push(StoreOp::Put {
        key: dedupe,
        value: delivery.seq.to_le_bytes().to_vec(),
    });
    Ok(())
}

fn read_u64(store: &dyn StateStore, key: &str) -> Result<u64, StoreError> {
    Ok(store
        .get(key)?
        .and_then(|bytes| bytes.try_into().ok())
        .map(u64::from_le_bytes)
        .unwrap_or(0))
}

/// Every queued delivery, oldest first.
pub fn deliveries(store: &dyn StateStore) -> Result<Vec<Delivery>, StoreError> {
    let mut items: Vec<Delivery> = store
        .list(DELIVERY_PREFIX)?
        .into_iter()
        .filter_map(|(_, bytes)| serde_json::from_slice(&bytes).ok())
        .collect();
    items.sort_by_key(|delivery| delivery.seq);
    Ok(items)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutboxStatus {
    pub pending: u32,
    pub dead: u32,
    pub sent: u32,
    /// The rejection behind the newest delivery, empty when it did not fail.
    pub last_error: String,
}

pub fn status(store: &dyn StateStore) -> Result<OutboxStatus, StoreError> {
    let mut status = OutboxStatus::default();
    // Only the newest delivery speaks for the channel: a dead row stays in the
    // outbox forever, so an older rejection must not outlive a later success.
    let mut newest: Option<(u64, Option<String>)> = None;
    for delivery in deliveries(store)? {
        if delivery.dead {
            status.dead = status.dead.saturating_add(1);
        } else {
            status.pending = status.pending.saturating_add(1);
        }
        if newest.as_ref().is_some_and(|(seq, _)| delivery.seq < *seq) {
            continue;
        }
        let rejection = delivery.dead.then(|| {
            let channel = if delivery.smtp.is_some() {
                "email"
            } else if delivery.telegram.is_some() {
                "telegram"
            } else {
                "webhook"
            };
            let error = delivery.last_error.as_deref().unwrap_or("rejected");
            format!("{channel}: {error}")
        });
        newest = Some((delivery.seq, rejection));
    }
    status.last_error = newest
        .and_then(|(_, rejection)| rejection)
        .unwrap_or_default();
    Ok(status)
}

/// Digest and quiet-hours policy for Telegram deliveries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DigestPolicy {
    /// Send a digest after this many events; `0` sends immediately.
    pub events: usize,
    /// Send a digest after this many seconds even below `events`.
    pub window_secs: u64,
    /// Quiet hours as local minutes `[start, end)`.
    pub quiet: Option<(u32, u32)>,
    /// The local minute of `now` in the notification timezone.
    pub local_minute: u32,
}

impl DigestPolicy {
    #[must_use]
    pub fn quiet_now(&self) -> bool {
        match self.quiet {
            Some((start, end)) if start == end => false,
            Some((start, end)) if start < end => (start..end).contains(&self.local_minute),
            Some((start, end)) => self.local_minute >= start || self.local_minute < end,
            None => false,
        }
    }

    /// Minutes until quiet hours end (0 when not quiet).
    #[must_use]
    pub fn minutes_until_quiet_end(&self) -> u64 {
        match self.quiet {
            Some((_, end)) if self.quiet_now() => {
                u64::from((end + 1440 - self.local_minute % 1440) % 1440)
            }
            _ => 0,
        }
    }
}

/// Processes every due delivery.
pub fn process(
    store: &mut dyn StateStore,
    now: i64,
    policy: DigestPolicy,
    send: Sender<'_>,
) -> Result<OutboxStatus, StoreError> {
    let mut report = OutboxStatus::default();
    let mut digests: BTreeMap<String, Vec<Delivery>> = BTreeMap::new();
    let pending = deliveries(store)?;
    for mut delivery in pending {
        if delivery.dead || delivery.next_at > now || delivery.attempt >= MAX_ATTEMPTS {
            continue;
        }
        // A channel with an interval waits for its window; everything else
        // (including every error) sends on its own.
        if delivery.digest_every_secs > 0 {
            digests
                .entry(delivery.channel_key())
                .or_default()
                .push(delivery);
            continue;
        }
        apply_outcome(store, &mut delivery, now, policy, send, &mut report)?;
    }

    for (_, group) in digests {
        if group[0].telegram.is_some() && policy.quiet_now() {
            let until = i64::try_from(policy.minutes_until_quiet_end() * 60).unwrap_or(0);
            for mut delivery in group {
                delivery.next_at = now.saturating_add(until.max(1));
                let bytes = serde_json::to_vec(&delivery)
                    .map_err(|error| StoreError::Backend(error.to_string()))?;
                store.put(&delivery_key(delivery.seq), &bytes)?;
            }
            continue;
        }
        let oldest = group
            .iter()
            .map(|item| item.created_at)
            .min()
            .unwrap_or(now);
        let age = u64::try_from(now.saturating_sub(oldest)).unwrap_or(0);
        if age < group[0].digest_every_secs {
            continue;
        }
        for batch in group.chunks(DIGEST_BATCH) {
            let html = digest_text(batch);
            let plain = digest_plain(batch);
            let outcome = send(&batch[0], Some(&html), Some(&plain));
            if outcome
                .status
                .is_some_and(|status| (200..300).contains(&status))
            {
                for delivery in batch {
                    store.delete(&delivery_key(delivery.seq))?;
                    report.sent = report.sent.saturating_add(1);
                }
                continue;
            }
            for delivery in batch {
                let mut delivery = delivery.clone();
                delivery.attempt = delivery.attempt.saturating_add(1);
                delivery.last_status = outcome.status;
                delivery.last_error = outcome.error.clone();
                if !outcome.retryable() || delivery.attempt >= MAX_ATTEMPTS {
                    delivery.dead = true;
                    report.dead = report.dead.saturating_add(1);
                } else {
                    let seconds = outcome
                        .retry_after
                        .unwrap_or_else(|| backoff_secs(delivery.attempt));
                    let seconds = i64::try_from(seconds).unwrap_or(i64::MAX);
                    delivery.next_at = now.saturating_add(seconds.max(1));
                    report.pending = report.pending.saturating_add(1);
                }
                let bytes = serde_json::to_vec(&delivery)
                    .map_err(|error| StoreError::Backend(error.to_string()))?;
                store.put(&delivery_key(delivery.seq), &bytes)?;
            }
        }
    }
    Ok(report)
}

fn apply_outcome(
    store: &mut dyn StateStore,
    delivery: &mut Delivery,
    now: i64,
    policy: DigestPolicy,
    send: Sender<'_>,
    report: &mut OutboxStatus,
) -> Result<(), StoreError> {
    if delivery.telegram.is_some() && policy.quiet_now() {
        let until = i64::try_from(policy.minutes_until_quiet_end() * 60).unwrap_or(0);
        delivery.next_at = now.saturating_add(until.max(1));
        let bytes =
            serde_json::to_vec(delivery).map_err(|error| StoreError::Backend(error.to_string()))?;
        store.put(&delivery_key(delivery.seq), &bytes)?;
        return Ok(());
    }
    let outcome = send(delivery, None, None);
    delivery.attempt = delivery.attempt.saturating_add(1);
    delivery.last_status = outcome.status;
    delivery.last_error = outcome.error.clone();
    if outcome
        .status
        .is_some_and(|status| (200..300).contains(&status))
    {
        store.delete(&delivery_key(delivery.seq))?;
        report.sent = report.sent.saturating_add(1);
        return Ok(());
    }
    if !outcome.retryable() || delivery.attempt >= MAX_ATTEMPTS {
        delivery.dead = true;
        report.dead = report.dead.saturating_add(1);
    } else {
        let seconds = outcome
            .retry_after
            .unwrap_or_else(|| backoff_secs(delivery.attempt));
        let seconds = i64::try_from(seconds).unwrap_or(i64::MAX);
        delivery.next_at = now.saturating_add(seconds.max(1));
        report.pending = report.pending.saturating_add(1);
    }
    let bytes =
        serde_json::to_vec(delivery).map_err(|error| StoreError::Backend(error.to_string()))?;
    store.put(&delivery_key(delivery.seq), &bytes)?;
    Ok(())
}

/// One digest message for a group of Telegram deliveries.
#[must_use]
pub fn digest_text(group: &[Delivery]) -> String {
    let mut text = format!("<b>Ferrent</b> · {} event(s)", group.len());
    for delivery in group {
        text.push_str(&format!(
            "\n<b>{}</b> {}",
            escape_html(delivery.event.as_str()),
            escape_html(&delivery.clocked_name())
        ));
    }
    truncate_chars(&text, TELEGRAM_MAX_CHARS)
}

/// Plain-text rollup for the e-mail digest.
#[must_use]
pub fn digest_plain(group: &[Delivery]) -> String {
    let mut text = format!("Ferrent · {} event(s)\n", group.len());
    for delivery in group {
        text.push_str(&format!(
            "- {}: {}\n",
            delivery.event.as_str(),
            delivery.clocked_name()
        ));
    }
    truncate_chars(&text, 8000)
}

/// Logo embedded in the notification e-mail (96 px, sent as a CID part).
const EMAIL_LOGO: &[u8] = include_bytes!("../assets/ferrent-logo-96.png");

/// The card header: the mark beside the wordmark under a cyan accent bar.
const EMAIL_HEADER: &str = r#"<div style="height:4px;background:#8ee7ff"></div>
    <div style="background:#0d1b2a;padding:16px 24px">
      <table role="presentation" cellpadding="0" cellspacing="0"><tr>
        <td><img src="cid:ferrent-logo" width="36" height="36" alt="Ferrent" style="display:block;border:0;border-radius:9px"></td>
        <td style="padding-left:12px;vertical-align:middle;color:#8ee7ff;font:600 13px/1 -apple-system,Segoe UI,Roboto,Helvetica,Arial,sans-serif;letter-spacing:0.16em">FERRENT</td>
      </tr></table>
    </div>"#;

/// The card footer with the product name and the site.
fn email_footer(kind: &str) -> String {
    format!(
        r#"
    <div style="padding:14px 24px;border-top:1px solid #eef1f5;color:#7b8a9e;font-size:12px;font-family:-apple-system,Segoe UI,Roboto,Helvetica,Arial,sans-serif">
      Ferrent · {kind}
      <div style="margin-top:3px;color:#a3b0c2">ferrent-torrent.org</div>
    </div>"#
    )
}

/// Escapes the three characters Telegram's HTML mode interprets.
#[must_use]
pub fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// One label/value row of the e-mail card.
fn meta_row(label: &str, value: &str) -> String {
    format!(
        r#"<tr><td style="padding:7px 0;border-bottom:1px solid #f1f4f8;color:#94a3b8;width:120px">{label}</td><td style="padding:7px 0;border-bottom:1px solid #f1f4f8;color:#334155">{value}</td></tr>"#,
        label = escape_html(label),
        value = escape_html(value),
    )
}

/// Truncates to `max` characters (not bytes) with an ellipsis.
#[must_use]
pub fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut short: String = text.chars().take(max.saturating_sub(1)).collect();
    short.push('…');
    short
}

/// Shortens a long path in the middle, keeping the leaf name readable.
///
/// A tail truncation would cut exactly the part that tells the operator which
/// folder the torrent landed in.
fn elide_middle(path: &str, max: usize) -> String {
    let chars: Vec<char> = path.chars().collect();
    if chars.len() <= max || max < 8 {
        return path.to_owned();
    }
    let head = max / 3;
    let tail = max - head - 1;
    let start: String = chars[..head].iter().collect();
    let end: String = chars[chars.len() - tail..].iter().collect();
    format!("{start}…{end}")
}

/// Removes the dead letters.
pub fn clear_dead(store: &mut dyn StateStore) -> Result<u32, StoreError> {
    let dead: BTreeSet<u64> = deliveries(store)?
        .into_iter()
        .filter(|delivery| delivery.dead)
        .map(|delivery| delivery.seq)
        .collect();
    let count = u32::try_from(dead.len()).unwrap_or(u32::MAX);
    let operations = dead
        .into_iter()
        .map(|seq| StoreOp::Delete {
            key: delivery_key(seq),
        })
        .collect::<Vec<_>>();
    if !operations.is_empty() {
        store.batch(operations)?;
    }
    Ok(count)
}

impl crate::rpc::AppState {
    /// Marks every already-complete torrent as notified at startup.
    ///
    /// A restore can emit a fresh `Finished` event for a torrent that was
    /// complete long ago; without this seed the first restart after an upgrade
    /// would send one duplicate per such torrent.
    pub async fn seed_finished_notifications(&self) -> Result<u32, String> {
        let snapshot = self.mirror_handle().query(&TorrentQuery {
            limit: 0,
            ..TorrentQuery::default()
        });
        let store = self.store_handle();
        tokio::task::spawn_blocking(move || {
            let mut operations = Vec::new();
            for torrent in &snapshot {
                if torrent.progress >= 1.0 {
                    operations.push(StoreOp::Put {
                        key: finished_key(torrent.id, &torrent.infohash),
                        value: b"1".to_vec(),
                    });
                }
            }
            let count = u32::try_from(operations.len()).unwrap_or(u32::MAX);
            if !operations.is_empty() {
                let mut store = store.lock().expect("state store mutex poisoned");
                store.batch(operations)?;
                store.flush()?;
            }
            Ok::<u32, StoreError>(count)
        })
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
    }

    /// Appends an event to the hook journal and enqueues its notifications.
    pub async fn publish_event(&self, event: crate::events::NewEvent) -> Result<HookEvent, String> {
        let stored = crate::hooks::record_event(Arc::clone(&self.store), event).await?;
        self.log_event(
            crate::eventlog::Entry::at(
                stored.kind.as_str(),
                stored.torrent_id,
                stored.name.clone(),
            )
            .with_to(stored.kind.as_str())
            .with_detail(match &stored.error {
                Some(error) => error.clone(),
                None => stored.save_path.clone(),
            }),
            true,
        );
        let label = self
            .labels
            .lock()
            .expect("label state poisoned")
            .label(stored.torrent_id)
            .unwrap_or_default()
            .to_owned();
        let config = self.config.resolved().map_err(|error| error.to_string())?;
        if config.notify.enabled
            && (!config.notify.webhook.is_empty()
                || !config.notify.telegram.is_empty()
                || config.notify.smtp.enabled)
        {
            let queued = stored.clone();
            let webhooks = config.notify.webhook.clone();
            let telegram = config.notify.telegram.clone();
            let smtp = config.notify.smtp.clone();
            let label_filter = config.notify.label_filter.clone();
            let timezone: chrono_tz::Tz = config
                .notify
                .timezone
                .trim()
                .parse()
                .unwrap_or(chrono_tz::UTC);
            let key_path = crate::secrets::key_path(self.config.path())
                .display()
                .to_string();
            let store = Arc::clone(&self.store);
            tokio::task::spawn_blocking(move || {
                let rules = NotifyRules {
                    webhooks: &webhooks,
                    telegram: &telegram,
                    smtp: smtp.enabled.then_some(&smtp),
                    key_path: &key_path,
                    label_filter: &label_filter,
                    timezone: &timezone,
                };
                let mut store = store.lock().expect("state store mutex poisoned");
                enqueue(&mut **store, &queued, &label, rules).map_err(|error| error.to_string())?;
                store.flush().map_err(|error| error.to_string())
            })
            .await
            .map_err(|error| error.to_string())??;
        }
        Ok(stored)
    }

    /// Queues one synthetic delivery per enabled channel.
    pub async fn send_test_notification(&self) -> Result<u32, String> {
        let config = self.config.resolved().map_err(|error| error.to_string())?;
        let webhooks = config.notify.webhook.clone();
        let telegram = config.notify.telegram.clone();
        let smtp = config.notify.smtp.clone();
        if webhooks.is_empty() && telegram.is_empty() && !smtp.enabled {
            return Ok(0);
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as i64);
        let event = HookEvent {
            seq: u64::try_from(now).unwrap_or(u64::MAX),
            kind: EventKind::Finished,
            torrent_id: 0,
            name: "Ferrent test notification".to_owned(),
            save_path: String::new(),
            infohash: String::new(),
            error: None,
            at_unix: now / 1000,
        };
        let timezone: chrono_tz::Tz = config
            .notify
            .timezone
            .trim()
            .parse()
            .unwrap_or(chrono_tz::UTC);
        let key_path = crate::secrets::key_path(self.config.path())
            .display()
            .to_string();
        let store = Arc::clone(&self.store);
        tokio::task::spawn_blocking(move || {
            let mut store = store.lock().expect("state store mutex poisoned");
            let rules = NotifyRules {
                webhooks: &webhooks,
                telegram: &telegram,
                smtp: smtp.enabled.then_some(&smtp),
                key_path: &key_path,
                label_filter: "",
                timezone: &timezone,
            };
            let queued = enqueue_at(&mut **store, &event, "", rules, now / 1000)
                .map_err(|error| error.to_string())?;
            store.flush().map_err(|error| error.to_string())?;
            Ok(u32::try_from(queued).unwrap_or(u32::MAX))
        })
        .await
        .map_err(|error| error.to_string())?
    }

    /// Outbox counters for the status RPC.
    pub async fn notification_status(&self) -> Result<OutboxStatus, String> {
        let store = Arc::clone(&self.store);
        tokio::task::spawn_blocking(move || {
            let store = store.lock().expect("state store mutex poisoned");
            status(&**store).map_err(|error| error.to_string())
        })
        .await
        .map_err(|error| error.to_string())?
    }

    /// Drops the dead letters; the pending ones keep their schedule.
    pub async fn clear_dead_deliveries(&self) -> Result<u32, String> {
        let store = Arc::clone(&self.store);
        tokio::task::spawn_blocking(move || {
            let mut store = store.lock().expect("state store mutex poisoned");
            clear_dead(&mut **store).map_err(|error| error.to_string())
        })
        .await
        .map_err(|error| error.to_string())?
    }

    /// Runs one router pass now (used by the loop and the tests).
    pub async fn notify_tick(&self, now: i64) -> Result<OutboxStatus, String> {
        let config = self.config.resolved().map_err(|error| error.to_string())?;
        let policy = digest_policy(&config.notify)?;
        let store = Arc::clone(&self.store);
        tokio::task::spawn_blocking(move || {
            let mut store = store.lock().expect("state store mutex poisoned");
            let report =
                process(&mut **store, now, policy, &mut send).map_err(|error| error.to_string())?;
            store.flush().map_err(|error| error.to_string())?;
            Ok(report)
        })
        .await
        .map_err(|error| error.to_string())?
    }
}

/// Builds the digest/quiet policy for the current time.
fn digest_policy(config: &crate::config::NotifyConfig) -> Result<DigestPolicy, String> {
    let timezone: chrono_tz::Tz = config
        .timezone
        .trim()
        .parse()
        .map_err(|_| format!("unknown notification timezone {:?}", config.timezone))?;
    let local_minute = {
        use chrono::Timelike;
        let now = chrono::Utc::now().with_timezone(&timezone);
        now.hour() * 60 + now.minute()
    };
    Ok(DigestPolicy {
        events: usize::try_from(config.digest_events).unwrap_or(0),
        window_secs: config.digest_window_secs,
        quiet: parse_quiet(&config.quiet_start, &config.quiet_end)?,
        local_minute,
    })
}

/// Parses `HH:MM` quiet-hour bounds.
pub fn parse_quiet(start: &str, end: &str) -> Result<Option<(u32, u32)>, String> {
    let start = start.trim();
    let end = end.trim();
    if start.is_empty() && end.is_empty() {
        return Ok(None);
    }
    let parse = |text: &str, name: &str| -> Result<u32, String> {
        let (hours, minutes) = text
            .split_once(':')
            .ok_or_else(|| format!("{name} must be HH:MM"))?;
        let hours: u32 = hours
            .parse()
            .map_err(|_| format!("{name} hour is invalid"))?;
        let minutes: u32 = minutes
            .parse()
            .map_err(|_| format!("{name} minute is invalid"))?;
        if hours > 23 || minutes > 59 {
            return Err(format!("{name} is out of range"));
        }
        Ok(hours * 60 + minutes)
    };
    Ok(Some((
        parse(start, "quiet_start")?,
        parse(end, "quiet_end")?,
    )))
}

/// Starts the notification router loop.
pub fn spawn_notifier(state: Arc<crate::rpc::AppState>) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(1));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            if let Err(error) = state.notify_tick(now_unix()).await {
                eprintln!("notification router: {error}");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemoryStore;

    fn event(seq: u64) -> HookEvent {
        HookEvent {
            seq,
            kind: EventKind::Finished,
            torrent_id: seq,
            name: "movie.mkv".to_owned(),
            save_path: "/data".to_owned(),
            infohash: format!("{seq:040x}"),
            error: None,
            at_unix: 1,
        }
    }

    fn webhook(url: &str) -> WebhookRule {
        WebhookRule {
            url: url.to_owned(),
            ..WebhookRule::default()
        }
    }

    fn telegram(chat: &str) -> TelegramRule {
        TelegramRule {
            bot_token: "token".to_owned(),
            chat_id: chat.to_owned(),
            ..TelegramRule::default()
        }
    }

    fn test_delivery() -> Delivery {
        Delivery {
            seq: 1,
            event_seq: 1,
            event: EventKind::Finished,
            torrent_id: 7,
            name: "payload".to_owned(),
            infohash: String::new(),
            label: String::new(),
            url: String::new(),
            secret: String::new(),
            error: String::new(),
            save_path: String::new(),
            clock: String::new(),
            telegram: None,
            smtp: None,
            digest_every_secs: 0,
            timeout_ms: 5_000,
            attempt: 0,
            next_at: 0,
            dead: false,
            last_status: None,
            last_error: None,
            created_at: 0,
        }
    }

    #[test]
    fn email_delivery_reaches_a_plain_smtp_server() {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut captured = String::new();
            stream.write_all(b"220 test ESMTP\r\n").expect("greet");
            let mut in_data = false;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                if in_data {
                    if line == ".\r\n" {
                        stream.write_all(b"250 queued\r\n").expect("ack");
                        in_data = false;
                    } else {
                        captured.push_str(&line);
                    }
                    continue;
                }
                let upper = line.to_ascii_uppercase();
                if upper.starts_with("EHLO") || upper.starts_with("HELO") {
                    stream.write_all(b"250-test\r\n250 OK\r\n").expect("ehlo");
                } else if upper.starts_with("MAIL FROM") || upper.starts_with("RCPT TO") {
                    stream.write_all(b"250 ok\r\n").expect("rcpt");
                } else if upper.starts_with("DATA") {
                    stream.write_all(b"354 go\r\n").expect("data");
                    in_data = true;
                } else if upper.starts_with("QUIT") {
                    stream.write_all(b"221 bye\r\n").expect("quit");
                    break;
                } else {
                    stream.write_all(b"250 ok\r\n").expect("ok");
                }
            }
            captured
        });

        let target = SmtpTarget {
            host: "127.0.0.1".to_owned(),
            port,
            username: String::new(),
            password: String::new(),
            key_path: String::new(),
            from: "ferrent@example.org".to_owned(),
            to: vec!["ops@example.org".to_owned()],
            tls: "none".to_owned(),
        };
        let outcome = send_email(&test_delivery(), &target, None);
        assert!(
            outcome
                .status
                .is_some_and(|code| (200..300).contains(&code)),
            "{outcome:?}"
        );
        let captured = server.join().expect("server");
        assert!(
            captured.contains("Subject: Ferrent: finished payload"),
            "{captured}"
        );
        // The parts are quoted-printable, so a long word may carry a soft break.
        let decoded = captured.replace("=\r\n", "").replace("=\n", "");
        // The card and the inline logo travel together.
        assert!(captured.contains("multipart/related"), "{captured}");
        assert!(captured.contains("multipart/alternative"), "{captured}");
        assert!(captured.contains("cid:ferrent-logo"), "{captured}");
        assert!(captured.contains("image/png"), "{captured}");
        assert!(decoded.contains("FERRENT"), "{decoded}");
        // Plain text: no Telegram HTML leaks into the alternative.
        let plain = captured.split("text/html").next().unwrap_or_default();
        assert!(!plain.contains("<b>"), "{captured}");
        assert!(captured.contains("Event: finished"), "{captured}");
        assert!(captured.contains("Torrent: payload"), "{captured}");
    }

    const TEST_TZ: chrono_tz::Tz = chrono_tz::Europe::Budapest;

    fn rules<'a>(
        webhooks: &'a [WebhookRule],
        telegram_rules: &'a [TelegramRule],
    ) -> NotifyRules<'a> {
        NotifyRules {
            webhooks,
            telegram: telegram_rules,
            smtp: None,
            key_path: "",
            label_filter: "",
            timezone: &TEST_TZ,
        }
    }

    #[test]
    fn hmac_matches_rfc_4231_case_two() {
        let mac = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            hex(&mac),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn enqueue_is_deduped_per_event_and_channel() {
        let mut store = MemoryStore::new();
        let webhooks = vec![
            webhook("https://one.example/hook"),
            webhook("https://two.example/hook"),
        ];
        let telegram_rules = vec![telegram("42")];
        assert_eq!(
            enqueue_at(
                &mut store,
                &event(1),
                "movies",
                rules(&webhooks, &telegram_rules),
                100
            )
            .expect("queue"),
            3
        );
        assert_eq!(
            enqueue_at(
                &mut store,
                &event(1),
                "movies",
                rules(&webhooks, &telegram_rules),
                100
            )
            .expect("queue again"),
            0
        );
        let queued = deliveries(&store).expect("deliveries");
        assert_eq!(queued.len(), 3);
        assert!(queued.iter().any(|delivery| delivery.telegram.is_some()));
    }

    #[test]
    fn finished_notifications_are_deduped_per_torrent() {
        let mut store = MemoryStore::new();
        let webhooks = vec![webhook("https://one.example/hook")];
        let first = event(1);
        assert_eq!(
            enqueue_at(&mut store, &first, "movies", rules(&webhooks, &[]), 100)
                .expect("first finish"),
            1
        );
        // A restart or a recheck emits a new event seq for the same torrent;
        // the completion itself is already notified.
        let mut repeat = event(2);
        repeat.torrent_id = first.torrent_id;
        repeat.infohash = first.infohash.clone();
        assert_eq!(
            enqueue_at(&mut store, &repeat, "movies", rules(&webhooks, &[]), 100)
                .expect("repeat finish"),
            0
        );
        let other = event(3);
        assert_eq!(
            enqueue_at(&mut store, &other, "movies", rules(&webhooks, &[]), 100)
                .expect("other torrent"),
            1
        );
        let mut error = event(4);
        error.kind = EventKind::Error;
        assert_eq!(
            enqueue_at(&mut store, &error, "movies", rules(&webhooks, &[]), 100)
                .expect("error still notifies"),
            1
        );
    }

    #[test]
    fn labels_and_events_filter_the_channels() {
        let mut store = MemoryStore::new();
        let webhooks = vec![WebhookRule {
            events: vec!["error".to_owned()],
            ..webhook("https://one.example/hook")
        }];
        let telegram_rules = vec![TelegramRule {
            label: "movies".to_owned(),
            ..telegram("42")
        }];
        assert_eq!(
            enqueue_at(
                &mut store,
                &event(1),
                "series",
                rules(&webhooks, &telegram_rules),
                1
            )
            .expect("queue"),
            0
        );
        assert_eq!(
            enqueue_at(
                &mut store,
                &event(2),
                "movies",
                rules(&webhooks, &telegram_rules),
                1
            )
            .expect("queue"),
            1
        );
        let global = NotifyRules {
            webhooks: &[],
            telegram: &telegram_rules,
            smtp: None,
            key_path: "",
            label_filter: "series",
            timezone: &TEST_TZ,
        };
        assert_eq!(
            enqueue_at(&mut store, &event(3), "movies", global, 1).expect("queue"),
            0
        );
    }

    #[test]
    fn failures_back_off_and_dead_letter_after_five_attempts() {
        let mut store = MemoryStore::new();
        let webhooks = vec![webhook("https://one.example/hook")];
        enqueue_at(&mut store, &event(1), "", rules(&webhooks, &[]), 0).expect("queue");

        let mut now = 0;
        for attempt in 1..=MAX_ATTEMPTS {
            let report = process(&mut store, now, DigestPolicy::default(), &mut |_, _, _| {
                SendOutcome::failed(Some(500), "boom")
            })
            .expect("process");
            assert_eq!(report.pending, u32::from(attempt < MAX_ATTEMPTS));
            assert_eq!(report.dead, u32::from(attempt == MAX_ATTEMPTS));
            let delivery = &deliveries(&store).expect("deliveries")[0];
            if attempt < MAX_ATTEMPTS {
                assert!(!delivery.dead);
                assert_eq!(
                    delivery.next_at,
                    now + i64::try_from(backoff_secs(attempt)).unwrap()
                );
                now = delivery.next_at;
            } else {
                assert!(delivery.dead);
                assert_eq!(delivery.last_status, Some(500));
            }
        }
        let report = process(
            &mut store,
            now + 10_000,
            DigestPolicy::default(),
            &mut |_, _, _| SendOutcome::ok(200),
        )
        .expect("process");
        assert_eq!(report.sent, 0);
        assert_eq!(clear_dead(&mut store).expect("clear"), 1);
        assert!(deliveries(&store).expect("deliveries").is_empty());
    }

    #[test]
    fn a_two_hundred_acknowledges_and_a_four_hundred_dead_letters() {
        let mut store = MemoryStore::new();
        let webhooks = vec![webhook("https://one.example/hook")];
        enqueue_at(&mut store, &event(1), "", rules(&webhooks, &[]), 0).expect("queue");
        process(&mut store, 0, DigestPolicy::default(), &mut |_, _, _| {
            SendOutcome::ok(204)
        })
        .expect("process");
        assert!(deliveries(&store).expect("deliveries").is_empty());

        enqueue_at(&mut store, &event(2), "", rules(&webhooks, &[]), 0).expect("queue");
        process(&mut store, 0, DigestPolicy::default(), &mut |_, _, _| {
            SendOutcome::failed(Some(400), "bad")
        })
        .expect("process");
        assert!(deliveries(&store).expect("deliveries")[0].dead);
    }

    #[test]
    fn telegram_429_waits_the_server_hint() {
        let mut store = MemoryStore::new();
        enqueue_at(&mut store, &event(1), "", rules(&[], &[telegram("42")]), 0).expect("queue");
        let outcome = SendOutcome {
            status: Some(429),
            error: Some("rate limit".to_owned()),
            retry_after: Some(7),
        };
        let report = process(&mut store, 0, DigestPolicy::default(), &mut |_, _, _| {
            outcome.clone()
        })
        .expect("process");
        assert_eq!(report.pending, 1);
        let delivery = &deliveries(&store).expect("deliveries")[0];
        assert_eq!(
            delivery.next_at, 7,
            "retry_after wins over the exponential backoff"
        );
    }

    #[test]
    fn a_rejected_telegram_message_keeps_the_api_description() {
        assert_eq!(
            telegram_error(
                r#"{"ok":false,"error_code":400,"description":"Bad Request: chat not found"}"#
            ),
            "Bad Request: chat not found"
        );
        // A non-JSON body still says something.
        assert_eq!(telegram_error("  <html>502</html>\n"), "<html>502</html>");
        assert_eq!(telegram_error(""), "the bot API rejected the message");
        // The description is bounded so a chatty relay cannot bloat the outbox.
        let long = format!(r#"{{"description":"{}"}}"#, "x".repeat(600));
        assert_eq!(telegram_error(&long).chars().count(), 300);
    }

    #[test]
    fn the_status_names_the_rejection_behind_a_dead_delivery() {
        let mut store = MemoryStore::new();
        enqueue_at(&mut store, &event(1), "", rules(&[], &[telegram("42")]), 0).expect("queue");
        let outcome = SendOutcome::failed(Some(400), "Bad Request: chat not found");
        process(&mut store, 0, DigestPolicy::default(), &mut |_, _, _| {
            outcome.clone()
        })
        .expect("process");
        let report = status(&store).expect("status");
        assert_eq!(report.dead, 1);
        assert_eq!(report.last_error, "telegram: Bad Request: chat not found");

        // A newer delivery still in flight speaks for the channel instead.
        enqueue_at(&mut store, &event(2), "", rules(&[], &[telegram("42")]), 0).expect("queue");
        let report = status(&store).expect("status");
        assert_eq!(report.dead, 1);
        assert_eq!(report.pending, 1);
        assert!(report.last_error.is_empty(), "{report:?}");

        // Clearing the dead letters also retires the message and the counter.
        assert_eq!(clear_dead(&mut store).expect("clear"), 1);
        let report = status(&store).expect("status");
        assert_eq!(report.dead, 0);
        assert_eq!(report.pending, 1);
        assert!(report.last_error.is_empty(), "{report:?}");
    }

    #[test]
    fn quiet_hours_hold_telegram_but_not_webhooks() {
        let mut store = MemoryStore::new();
        let webhooks = vec![webhook("https://one.example/hook")];
        let digest = TelegramRule {
            mode: "digest".to_owned(),
            digest_every_secs: 300,
            ..telegram("42")
        };
        enqueue_at(&mut store, &event(1), "", rules(&webhooks, &[digest]), 0).expect("queue");
        let policy = DigestPolicy {
            quiet: Some((23 * 60, 7 * 60)),
            local_minute: 23 * 60 + 30,
            ..DigestPolicy::default()
        };
        // Due, but the quiet hours hold the digest.
        let report =
            process(&mut store, 301, policy, &mut |_, _, _| SendOutcome::ok(200)).expect("process");
        assert_eq!(report.sent, 1, "the webhook is immediate");
        let remaining = deliveries(&store).expect("deliveries");
        assert_eq!(remaining.len(), 1);
        assert!(remaining[0].telegram.is_some());
        assert_eq!(
            remaining[0].next_at,
            301 + 450 * 60,
            "held until 07:00 local"
        );
    }

    #[test]
    fn a_digest_channel_flushes_one_message_per_window() {
        let mut store = MemoryStore::new();
        let digest = TelegramRule {
            mode: "digest".to_owned(),
            digest_every_secs: 300,
            ..telegram("42")
        };
        for seq in 1..=3 {
            enqueue_at(
                &mut store,
                &event(seq),
                "",
                rules(&[], std::slice::from_ref(&digest)),
                0,
            )
            .expect("queue");
        }
        // Fresh events: the window has not passed yet.
        let report = process(&mut store, 10, DigestPolicy::default(), &mut |_, _, _| {
            SendOutcome::ok(200)
        })
        .expect("process");
        assert_eq!(report.sent, 0);

        let mut messages = Vec::new();
        let report = process(
            &mut store,
            301,
            DigestPolicy::default(),
            &mut |_, html, plain| {
                messages.push((
                    html.unwrap_or_default().to_owned(),
                    plain.unwrap_or_default().to_owned(),
                ));
                SendOutcome::ok(200)
            },
        )
        .expect("process");
        assert_eq!(report.sent, 3, "all three deliveries are cleared");
        assert_eq!(messages.len(), 1, "one combined message");
        assert!(messages[0].0.contains("3 event(s)"), "{}", messages[0].0);
        assert!(messages[0].1.contains("- finished:"), "{}", messages[0].1);

        // An error never waits for the window.
        let broken = HookEvent {
            kind: EventKind::Error,
            ..event(9)
        };
        enqueue_at(&mut store, &broken, "", rules(&[], &[digest]), 0).expect("queue");
        let report = process(&mut store, 302, DigestPolicy::default(), &mut |_, _, _| {
            SendOutcome::ok(200)
        })
        .expect("process");
        assert_eq!(report.sent, 1, "the error goes out immediately");
    }

    #[test]
    fn a_thousand_events_drain_within_a_minute() {
        let mut store = MemoryStore::new();
        let digest = TelegramRule {
            mode: "digest".to_owned(),
            digest_every_secs: 60,
            ..telegram("42")
        };
        for seq in 1..=1_000 {
            enqueue_at(
                &mut store,
                &event(seq),
                "",
                rules(&[], std::slice::from_ref(&digest)),
                0,
            )
            .expect("queue");
        }
        let started = std::time::Instant::now();
        let mut sent = 0;
        let report = process(&mut store, 61, DigestPolicy::default(), &mut |_, _, _| {
            sent += 1;
            SendOutcome::ok(200)
        })
        .expect("process");
        assert_eq!(report.sent, 1_000);
        assert_eq!(
            sent,
            1_000_usize.div_ceil(DIGEST_BATCH),
            "the batch cap splits the rollup"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn telegram_text_is_escaped_and_truncated() {
        let mut delivery = Delivery {
            seq: 1,
            event_seq: 1,
            event: EventKind::Finished,
            torrent_id: 1,
            name: "<movie> & more".to_owned(),
            infohash: String::new(),
            label: String::new(),
            url: String::new(),
            secret: String::new(),
            error: String::new(),
            save_path: String::new(),
            clock: String::new(),
            telegram: Some(TelegramTarget {
                api_base: TELEGRAM_API_BASE.to_owned(),
                bot_token: "t".to_owned(),
                chat_id: "1".to_owned(),
                message_thread_id: String::new(),
            }),
            smtp: None,
            digest_every_secs: 0,
            timeout_ms: 1000,
            attempt: 0,
            next_at: 0,
            dead: false,
            last_status: None,
            last_error: None,
            created_at: 1,
        };
        let text = delivery.telegram_text();
        assert!(text.contains("&lt;movie&gt; &amp; more"), "{text}");
        delivery.name = "x".repeat(5_000);
        assert_eq!(delivery.telegram_text().chars().count(), TELEGRAM_MAX_CHARS);
        assert!(delivery.telegram_text().ends_with('…'));
    }

    #[test]
    fn a_message_carries_the_reason_the_folder_and_the_time() {
        let mut delivery = test_delivery();
        delivery.name = "Some.Release.2026".to_owned();
        delivery.error = "tracker returned 403".to_owned();
        delivery.save_path = "/mnt/usbhdd2/_progress/Some.Release.2026".to_owned();
        delivery.clock = "14:32".to_owned();

        let text = delivery.telegram_text();
        assert!(text.starts_with("<b>finished</b> · 14:32"), "{text}");
        assert!(text.contains("\ntracker returned 403"), "{text}");
        assert!(text.contains("\nsaved to: /mnt/usbhdd2/"), "{text}");

        let body = delivery.email_body();
        assert!(body.contains("Error: tracker returned 403\n"), "{body}");
        assert!(body.contains("Saved to: /mnt/usbhdd2/_progress"), "{body}");
        assert!(body.ends_with("At: 14:32\n"), "{body}");

        let digest = digest_text(&[delivery.clone()]);
        assert!(digest.contains("14:32 Some.Release.2026"), "{digest}");
        assert!(digest_plain(&[delivery]).contains("- finished: 14:32 Some.Release.2026"));
    }

    #[test]
    fn a_long_path_keeps_its_leaf_in_the_message() {
        let long = format!("/mnt/{}sub/deep/Some.Release", "a".repeat(120));
        let short = elide_middle(&long, 40);
        assert_eq!(short.chars().count(), 40);
        assert!(short.contains('…'), "{short}");
        assert!(short.ends_with("deep/Some.Release"), "{short}");
        // A path that fits is untouched.
        assert_eq!(elide_middle("/data/film", 40), "/data/film");
    }

    #[test]
    fn quiet_bounds_parse_and_validate() {
        assert_eq!(parse_quiet("", "").expect("off"), None);
        assert_eq!(
            parse_quiet("23:00", "07:00").expect("parse"),
            Some((1380, 420))
        );
        assert!(parse_quiet("24:00", "07:00").is_err());
        assert!(parse_quiet("23:00", "7").is_err());
    }
}
