//! Settings workbench: the daemon configuration form and the label editor.
//!
//! The numeric fields are kept as strings so a partially typed value is never
//! lost. `ConfigForm::render` writes the whole document back through
//! `toml_edit`, which preserves comments and the keys the form does not touch.

use ferrent_protocol::v1::{Label as ProtoLabel, LabelEntry};
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, value};

/// Fixed size of the settings modal, per the M4-T5 design.
pub const MODAL_WIDTH: f32 = 900.0;
pub const MODAL_HEIGHT: f32 = 640.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Connection,
    Session,
    AutoAdd,
    Hooks,
    Scheduler,
    Notifications,
    Storage,
    Labels,
    Rss,
    Users,
    Appearance,
}

impl Tab {
    pub const ALL: [Self; 11] = [
        Self::Connection,
        Self::Session,
        Self::AutoAdd,
        Self::Hooks,
        Self::Scheduler,
        Self::Notifications,
        Self::Storage,
        Self::Labels,
        Self::Rss,
        Self::Users,
        Self::Appearance,
    ];

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Connection => crate::i18n::t("Connection"),
            Self::Session => crate::i18n::t("Session"),
            Self::AutoAdd => crate::i18n::t("AutoAdd"),
            Self::Hooks => crate::i18n::t("Hooks"),
            Self::Scheduler => crate::i18n::t("Scheduler"),
            Self::Notifications => crate::i18n::t("Notifications"),
            Self::Storage => crate::i18n::t("Storage"),
            Self::Labels => crate::i18n::t("Labels"),
            Self::Rss => "RSS",
            Self::Users => crate::i18n::t("Users"),
            Self::Appearance => crate::i18n::t("Appearance"),
        }
    }

    #[must_use]
    pub fn hint(self) -> &'static str {
        match self {
            Self::Connection => {
                crate::i18n::t("Daemon paths and bind address; changes apply on restart.")
            }
            Self::Session => {
                crate::i18n::t("Engine limits; changes apply as soon as they are saved.")
            }
            Self::AutoAdd => crate::i18n::t(
                "Watch directories; a 1 s scan picks up new .torrent and .magnet files.",
            ),
            Self::Hooks => {
                crate::i18n::t("Programs run on added, finished, removed and error events.")
            }
            Self::Scheduler => crate::i18n::t(
                "A 24×7 weekly grid: green = session defaults, yellow = limits, red = pause.",
            ),
            Self::Notifications => crate::i18n::t(
                "Webhook channels fed by the event journal, with retry and a dead-letter box.",
            ),
            Self::Storage => crate::i18n::t(
                "Filesystem zones: each label's library folder and the staging folder per disk.",
            ),
            Self::Labels => crate::i18n::t("Definitions, limits and auto-assignment rules."),
            Self::Rss => crate::i18n::t("Feeds the daemon polls; add them like servers."),
            Self::Users => crate::i18n::t(
                "Roles for the token file's admin and the configured users; changes take effect at once.",
            ),
            Self::Appearance => {
                crate::i18n::t("Dark or light, with an accent colour; saved to gui.toml.")
            }
        }
    }
}

/// One editable configuration field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigField {
    DataDir,
    DownloadDir,
    Bind,
    ListenPort,
    TokenFile,
    DownloadRateLimit,
    UploadRateLimit,
    ActiveDownloads,
    ActiveSeeds,
    ActiveLimit,
    ProxyType,
    ProxyHost,
    ProxyPort,
    ProxyUsername,
    ProxyPassword,
    Encryption,
}

impl ConfigField {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::DataDir => crate::i18n::t("Data directory"),
            Self::DownloadDir => crate::i18n::t("Download directory"),
            Self::Bind => crate::i18n::t("Bind address"),
            Self::ListenPort => crate::i18n::t("Incoming port (TCP+UDP)"),
            Self::TokenFile => crate::i18n::t("Token file"),
            Self::DownloadRateLimit => crate::i18n::t("Download limit (KiB/s)"),
            Self::UploadRateLimit => crate::i18n::t("Upload limit (KiB/s)"),
            Self::ActiveDownloads => crate::i18n::t("Active downloads"),
            Self::ActiveSeeds => crate::i18n::t("Active seeds"),
            Self::ActiveLimit => crate::i18n::t("Active torrents"),
            Self::ProxyType => crate::i18n::t("Proxy type (none/http/socks5/…)"),
            Self::ProxyHost => crate::i18n::t("Proxy host"),
            Self::ProxyPort => crate::i18n::t("Proxy port"),
            Self::ProxyUsername => crate::i18n::t("Proxy user"),
            Self::ProxyPassword => crate::i18n::t("Proxy password"),
            Self::Encryption => crate::i18n::t("Encryption (enabled/forced/disabled)"),
        }
    }

    /// Key used by `GetConfig.env_locked`.
    #[must_use]
    pub fn locked_key(self) -> &'static str {
        match self {
            Self::DataDir => "data_dir",
            Self::DownloadDir => "download_dir",
            Self::Bind => "bind",
            Self::TokenFile => "token_file",
            Self::DownloadRateLimit
            | Self::UploadRateLimit
            | Self::ActiveDownloads
            | Self::ActiveSeeds
            | Self::ActiveLimit
            | Self::ListenPort
            | Self::ProxyType
            | Self::ProxyHost
            | Self::ProxyPort
            | Self::ProxyUsername
            | Self::ProxyPassword
            | Self::Encryption => "",
        }
    }
}

/// The editable view of the daemon configuration document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigForm {
    pub data_dir: String,
    pub download_dir: String,
    pub bind: String,
    pub listen_port: String,
    pub token_file: String,
    pub download_rate_limit: String,
    pub upload_rate_limit: String,
    pub active_downloads: String,
    pub active_seeds: String,
    pub active_limit: String,
    pub seed_mode: bool,
    pub add_paused: bool,
    pub queue_enabled: bool,
    pub proxy_type: String,
    pub proxy_host: String,
    pub proxy_port: String,
    pub proxy_username: String,
    pub proxy_password: String,
    pub encryption: String,
    pub proxy_peer_connections: bool,
    pub upnp: bool,
    pub natpmp: bool,
    pub dht: bool,
    pub pex: bool,
    pub lsd: bool,
    pub random_port: bool,
}

/// Boolean network switches rendered as checkboxes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkFlag {
    ProxyPeerConnections,
    Upnp,
    Natpmp,
    Dht,
    Pex,
    Lsd,
    RandomPort,
}

impl NetworkFlag {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::ProxyPeerConnections => crate::i18n::t("Proxy peer connections"),
            Self::Upnp => crate::i18n::t("UPnP port mapping"),
            Self::Natpmp => crate::i18n::t("NAT-PMP port mapping"),
            Self::Dht => crate::i18n::t("DHT (public swarm)"),
            Self::Pex => crate::i18n::t("Peer exchange (PEX)"),
            Self::Lsd => crate::i18n::t("Local service discovery (LSD)"),
            Self::RandomPort => crate::i18n::t("Random incoming port on each start"),
        }
    }
}

impl Default for ConfigForm {
    fn default() -> Self {
        Self {
            data_dir: String::new(),
            download_dir: String::new(),
            bind: String::new(),
            listen_port: "0".to_owned(),
            token_file: String::new(),
            download_rate_limit: "0".to_owned(),
            upload_rate_limit: "0".to_owned(),
            active_downloads: "0".to_owned(),
            active_seeds: "0".to_owned(),
            active_limit: "0".to_owned(),
            seed_mode: false,
            add_paused: false,
            queue_enabled: true,
            proxy_type: String::new(),
            proxy_host: String::new(),
            proxy_port: "0".to_owned(),
            proxy_username: String::new(),
            proxy_password: String::new(),
            encryption: String::new(),
            proxy_peer_connections: false,
            upnp: true,
            natpmp: true,
            dht: true,
            pex: true,
            lsd: true,
            random_port: false,
        }
    }
}

impl ConfigForm {
    /// Reads the known keys out of a configuration document.
    ///
    /// A missing key means "use the daemon default", which the form shows as
    /// an empty field.
    pub fn from_toml(raw: &str) -> Result<Self, String> {
        let doc: DocumentMut = raw
            .parse()
            .map_err(|error| format!("invalid TOML: {error}"))?;
        let text = |key: &str| {
            doc.get(key)
                .and_then(Item::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let number = |section: &str, key: &str| {
            doc.get(section)
                .and_then(|item| item.get(key))
                .and_then(Item::as_integer)
                .unwrap_or(0)
                .to_string()
        };
        // Rate limits are stored in bytes per second but edited in KiB/s.
        let kib = |section: &str, key: &str| {
            format_kib_rate(
                doc.get(section)
                    .and_then(|item| item.get(key))
                    .and_then(Item::as_integer)
                    .and_then(|value| u64::try_from(value).ok())
                    .unwrap_or(0),
            )
        };
        let section_text = |section: &str, key: &str| {
            doc.get(section)
                .and_then(|item| item.get(key))
                .and_then(Item::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let flag = |section: &str, key: &str, default: bool| {
            doc.get(section)
                .and_then(|item| item.get(key))
                .and_then(Item::as_bool)
                .unwrap_or(default)
        };

        Ok(Self {
            data_dir: text("data_dir"),
            download_dir: text("download_dir"),
            bind: text("bind"),
            listen_port: number("network", "listen_port"),
            token_file: text("token_file"),
            download_rate_limit: kib("session", "download_rate_limit"),
            upload_rate_limit: kib("session", "upload_rate_limit"),
            active_downloads: number("session", "active_downloads"),
            active_seeds: number("session", "active_seeds"),
            active_limit: number("session", "active_limit"),
            seed_mode: flag("session", "seed_mode", false),
            add_paused: flag("session", "add_paused", false),
            queue_enabled: flag("queue", "enabled", true),
            proxy_type: section_text("network", "proxy_type"),
            proxy_host: section_text("network", "proxy_host"),
            proxy_port: number("network", "proxy_port"),
            proxy_username: section_text("network", "proxy_username"),
            proxy_password: section_text("network", "proxy_password"),
            encryption: section_text("network", "encryption"),
            proxy_peer_connections: flag("network", "proxy_peer_connections", false),
            upnp: flag("network", "upnp", true),
            natpmp: flag("network", "natpmp", true),
            dht: flag("network", "dht", true),
            pex: flag("network", "pex", true),
            lsd: flag("network", "lsd", true),
            random_port: flag("network", "random_port", false),
        })
    }

    /// Returns the field value.
    #[must_use]
    pub fn text(&self, field: ConfigField) -> &str {
        match field {
            ConfigField::DataDir => &self.data_dir,
            ConfigField::DownloadDir => &self.download_dir,
            ConfigField::Bind => &self.bind,
            ConfigField::ListenPort => &self.listen_port,
            ConfigField::TokenFile => &self.token_file,
            ConfigField::DownloadRateLimit => &self.download_rate_limit,
            ConfigField::UploadRateLimit => &self.upload_rate_limit,
            ConfigField::ActiveDownloads => &self.active_downloads,
            ConfigField::ActiveSeeds => &self.active_seeds,
            ConfigField::ActiveLimit => &self.active_limit,
            ConfigField::ProxyType => &self.proxy_type,
            ConfigField::ProxyHost => &self.proxy_host,
            ConfigField::ProxyPort => &self.proxy_port,
            ConfigField::ProxyUsername => &self.proxy_username,
            ConfigField::ProxyPassword => &self.proxy_password,
            ConfigField::Encryption => &self.encryption,
        }
    }

    /// Replaces one text field.
    pub fn set_text(&mut self, field: ConfigField, text: String) {
        match field {
            ConfigField::DataDir => self.data_dir = text,
            ConfigField::DownloadDir => self.download_dir = text,
            ConfigField::Bind => self.bind = text,
            ConfigField::ListenPort => self.listen_port = text,
            ConfigField::TokenFile => self.token_file = text,
            ConfigField::DownloadRateLimit => self.download_rate_limit = text,
            ConfigField::UploadRateLimit => self.upload_rate_limit = text,
            ConfigField::ActiveDownloads => self.active_downloads = text,
            ConfigField::ActiveSeeds => self.active_seeds = text,
            ConfigField::ActiveLimit => self.active_limit = text,
            ConfigField::ProxyType => self.proxy_type = text,
            ConfigField::ProxyHost => self.proxy_host = text,
            ConfigField::ProxyPort => self.proxy_port = text,
            ConfigField::ProxyUsername => self.proxy_username = text,
            ConfigField::ProxyPassword => self.proxy_password = text,
            ConfigField::Encryption => self.encryption = text,
        }
    }

    /// Returns one of the network checkboxes.
    #[must_use]
    pub fn network_flag(&self, flag: NetworkFlag) -> bool {
        match flag {
            NetworkFlag::ProxyPeerConnections => self.proxy_peer_connections,
            NetworkFlag::Upnp => self.upnp,
            NetworkFlag::Natpmp => self.natpmp,
            NetworkFlag::Dht => self.dht,
            NetworkFlag::Pex => self.pex,
            NetworkFlag::Lsd => self.lsd,
            NetworkFlag::RandomPort => self.random_port,
        }
    }

    /// Replaces one of the network checkboxes.
    pub fn set_network_flag(&mut self, flag: NetworkFlag, value: bool) {
        match flag {
            NetworkFlag::ProxyPeerConnections => self.proxy_peer_connections = value,
            NetworkFlag::Upnp => self.upnp = value,
            NetworkFlag::Natpmp => self.natpmp = value,
            NetworkFlag::Dht => self.dht = value,
            NetworkFlag::Pex => self.pex = value,
            NetworkFlag::Lsd => self.lsd = value,
            NetworkFlag::RandomPort => self.random_port = value,
        }
    }

    /// Checks the values the daemon would reject anyway, with a clearer message.
    pub fn validate(&self) -> Result<(), String> {
        let bind = self.bind.trim();
        if !bind.is_empty() {
            let Some((host, port)) = bind.rsplit_once(':') else {
                return Err("Bind address must be host:port".to_owned());
            };
            if host.trim().is_empty() {
                return Err("Bind address must have a host".to_owned());
            }
            let port: u16 = port
                .parse()
                .map_err(|_| "Bind address has an invalid port".to_owned())?;
            if port == 0 {
                return Err("Bind address must not use port 0".to_owned());
            }
        }
        for (name, text) in [
            ("Download limit", &self.download_rate_limit),
            ("Upload limit", &self.upload_rate_limit),
        ] {
            parse_kib_rate(text, name)?;
        }
        let listen_port = parse_number(&self.listen_port, "Incoming port", u64::from(u16::MAX))?;
        if listen_port != 0 && listen_port < 1024 {
            return Err("Incoming port must be 0 (default) or at least 1024".to_owned());
        }
        if self.random_port && listen_port != 0 {
            return Err("A random port needs the incoming port field to be 0".to_owned());
        }
        for (name, text) in [
            ("Active downloads", &self.active_downloads),
            ("Active seeds", &self.active_seeds),
            ("Active torrents", &self.active_limit),
        ] {
            parse_number(text, name, u64::from(u32::MAX))?;
        }
        for (name, text) in [
            ("Data directory", &self.data_dir),
            ("Download directory", &self.download_dir),
            ("Token file", &self.token_file),
        ] {
            if text.trim().is_empty() {
                continue;
            }
            if text.trim() != text {
                return Err(format!("{name} must not start or end with whitespace"));
            }
        }
        Ok(())
    }

    /// Writes the form back into `raw`, keeping everything else intact.
    pub fn render(&self, raw: &str) -> Result<String, String> {
        self.validate()?;
        let mut doc: DocumentMut = raw
            .parse()
            .map_err(|error| format!("invalid TOML: {error}"))?;

        set_text(&mut doc, "data_dir", &self.data_dir);
        set_text(&mut doc, "download_dir", &self.download_dir);
        set_text(&mut doc, "bind", &self.bind);
        set_text(&mut doc, "token_file", &self.token_file);

        set_number(
            &mut doc,
            "session",
            "download_rate_limit",
            parse_kib_rate(&self.download_rate_limit, "Download limit")?,
        )?;
        set_number(
            &mut doc,
            "session",
            "upload_rate_limit",
            parse_kib_rate(&self.upload_rate_limit, "Upload limit")?,
        )?;
        for (key, name, text) in [
            (
                "active_downloads",
                "Active downloads",
                &self.active_downloads,
            ),
            ("active_seeds", "Active seeds", &self.active_seeds),
            ("active_limit", "Active torrents", &self.active_limit),
        ] {
            set_number(
                &mut doc,
                "session",
                key,
                parse_number(text, name, u64::from(u32::MAX))?,
            )?;
        }
        set_bool(&mut doc, "session", "seed_mode", self.seed_mode);
        set_bool(&mut doc, "session", "add_paused", self.add_paused);
        set_bool(&mut doc, "queue", "enabled", self.queue_enabled);
        set_number(
            &mut doc,
            "network",
            "listen_port",
            parse_number(&self.listen_port, "Incoming port", u64::from(u16::MAX))?,
        )?;
        set_str(&mut doc, "network", "proxy_type", self.proxy_type.trim());
        set_str(&mut doc, "network", "proxy_host", self.proxy_host.trim());
        set_number(
            &mut doc,
            "network",
            "proxy_port",
            parse_number(&self.proxy_port, "Proxy port", u64::from(u16::MAX))?,
        )?;
        set_str(
            &mut doc,
            "network",
            "proxy_username",
            self.proxy_username.trim(),
        );
        set_str(
            &mut doc,
            "network",
            "proxy_password",
            self.proxy_password.trim(),
        );
        set_str(&mut doc, "network", "encryption", self.encryption.trim());
        set_bool(
            &mut doc,
            "network",
            "proxy_peer_connections",
            self.proxy_peer_connections,
        );
        set_bool(&mut doc, "network", "upnp", self.upnp);
        set_bool(&mut doc, "network", "natpmp", self.natpmp);
        set_bool(&mut doc, "network", "dht", self.dht);
        set_bool(&mut doc, "network", "pex", self.pex);
        set_bool(&mut doc, "network", "lsd", self.lsd);
        set_bool(&mut doc, "network", "random_port", self.random_port);

        Ok(doc.to_string())
    }
}

fn parse_number(text: &str, name: &str, max: u64) -> Result<u64, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(0);
    }
    let number: u64 = text
        .parse()
        .map_err(|_| format!("{name} must be a whole number"))?;
    if number > max {
        return Err(format!("{name} is too large"));
    }
    Ok(number)
}

/// Formats a byte-per-second limit for the GUI, in KiB/s.
///
/// The config keeps bytes per second; the three decimals make the
/// `B/s -> KiB/s -> B/s` round-trip lossless to within one byte.
fn format_kib_rate(bytes: u64) -> String {
    if bytes == 0 {
        return "0".to_owned();
    }
    let mut text = format!("{:.3}", bytes as f64 / 1024.0);
    while text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    text
}

/// Parses a KiB/s field into the byte-per-second value stored in the config.
fn parse_kib_rate(text: &str, name: &str) -> Result<u64, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(0);
    }
    let kib: f64 = text
        .parse()
        .map_err(|_| format!("{name} must be a number in KiB/s"))?;
    if !kib.is_finite() || kib < 0.0 {
        return Err(format!("{name} must not be negative"));
    }
    let bytes = kib * 1024.0;
    if bytes > u64::MAX as f64 {
        return Err(format!("{name} is too large"));
    }
    Ok(bytes.round() as u64)
}

fn set_text(doc: &mut DocumentMut, key: &str, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        doc.remove(key);
    } else {
        doc[key] = value(text);
    }
}

fn set_number(doc: &mut DocumentMut, section: &str, key: &str, number: u64) -> Result<(), String> {
    let number = i64::try_from(number)
        .map_err(|_| format!("{section}.{key} is larger than TOML can store"))?;
    table(doc, section)[key] = value(number);
    Ok(())
}

fn set_bool(doc: &mut DocumentMut, section: &str, key: &str, flag: bool) {
    table(doc, section)[key] = value(flag);
}

fn set_str(doc: &mut DocumentMut, section: &str, key: &str, text: &str) {
    table(doc, section)[key] = value(text);
}

fn table<'a>(doc: &'a mut DocumentMut, key: &str) -> &'a mut Table {
    if !doc.get(key).is_some_and(Item::is_table) {
        doc[key] = Item::Table(Table::new());
    }
    doc[key]
        .as_table_mut()
        .expect("the section was just created as a table")
}

/// Parses `#RRGGBB` (or `#RRGGBBAA`) into a colour; alpha is ignored.
#[must_use]
pub fn color_from_hex(hex: &str) -> Option<iced::Color> {
    let hex = hex.strip_prefix('#')?;
    if hex.len() != 6 && hex.len() != 8 {
        return None;
    }
    let channel = |range: std::ops::Range<usize>| u8::from_str_radix(hex.get(range)?, 16).ok();
    Some(iced::Color::from_rgb8(
        channel(0..2)?,
        channel(2..4)?,
        channel(4..6)?,
    ))
}

/// What happens to a file after the engine accepted it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SuccessAction {
    #[default]
    Delete,
    Keep,
    Move,
}

impl SuccessAction {
    pub const ALL: [Self; 3] = [Self::Delete, Self::Keep, Self::Move];

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Delete => crate::i18n::t("Delete"),
            Self::Keep => crate::i18n::t("Keep"),
            Self::Move => crate::i18n::t("Move"),
        }
    }

    #[must_use]
    pub fn as_toml(self) -> &'static str {
        match self {
            Self::Delete => "delete",
            Self::Keep => "keep",
            Self::Move => "move",
        }
    }

    #[must_use]
    pub fn from_toml(text: &str) -> Self {
        match text {
            "keep" => Self::Keep,
            "move" => Self::Move,
            _ => Self::Delete,
        }
    }
}

/// One editable AutoAdd watch directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WatchRow {
    pub path: String,
    pub enabled: bool,
    pub label: String,
    pub save_path: String,
    pub add_paused: bool,
    pub on_success: SuccessAction,
    pub move_to: String,
    pub min_free_bytes: String,
}

impl WatchRow {
    /// The row as configured (always enabled) for a new entry.
    #[must_use]
    pub fn new() -> Self {
        Self {
            enabled: true,
            ..Self::default()
        }
    }

    /// Replaces one text field.
    pub fn set(&mut self, field: WatchField, text: String) {
        match field {
            WatchField::Path => self.path = text,
            WatchField::Label => self.label = text,
            WatchField::SavePath => self.save_path = text,
            WatchField::MoveTo => self.move_to = text,
            WatchField::MinFree => self.min_free_bytes = text,
        }
    }

    /// Returns the text of one field.
    #[must_use]
    pub fn text(&self, field: WatchField) -> &str {
        match field {
            WatchField::Path => &self.path,
            WatchField::Label => &self.label,
            WatchField::SavePath => &self.save_path,
            WatchField::MoveTo => &self.move_to,
            WatchField::MinFree => &self.min_free_bytes,
        }
    }
}

/// One editable text of a watch row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchField {
    Path,
    Label,
    SavePath,
    MoveTo,
    MinFree,
}

impl WatchField {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Path => crate::i18n::t("Watch path"),
            Self::Label => crate::i18n::t("Label"),
            Self::SavePath => crate::i18n::t("Save path"),
            Self::MoveTo => crate::i18n::t("Move to"),
            Self::MinFree => crate::i18n::t("Defer below free bytes (0 = off)"),
        }
    }
}

/// The watch directory table of the configuration document.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutoAddForm {
    pub rows: Vec<WatchRow>,
}

impl AutoAddForm {
    /// Reads the `[[autoadd]]` array of tables.
    pub fn from_toml(raw: &str) -> Result<Self, String> {
        let doc: DocumentMut = raw
            .parse()
            .map_err(|error| format!("invalid TOML: {error}"))?;
        let Some(item) = doc.get("autoadd") else {
            return Ok(Self::default());
        };
        let Item::ArrayOfTables(array) = item else {
            return Err("autoadd must be an array of tables".to_owned());
        };
        let mut rows = Vec::with_capacity(array.len());
        for table in array.iter() {
            let text = |key: &str| {
                table
                    .get(key)
                    .and_then(Item::as_str)
                    .unwrap_or_default()
                    .to_owned()
            };
            let flag = |key: &str, default: bool| {
                table.get(key).and_then(Item::as_bool).unwrap_or(default)
            };
            rows.push(WatchRow {
                path: text("path"),
                enabled: flag("enabled", true),
                label: text("label"),
                save_path: text("save_path"),
                add_paused: flag("add_paused", false),
                on_success: SuccessAction::from_toml(&text("on_success")),
                move_to: text("move_to"),
                min_free_bytes: table
                    .get("min_free_bytes")
                    .and_then(Item::as_integer)
                    .filter(|value| *value > 0)
                    .map_or_else(String::new, |value| value.to_string()),
            });
        }
        Ok(Self { rows })
    }

    /// Checks the rows before they are written to the document.
    pub fn validate(&self) -> Result<(), String> {
        let mut seen = std::collections::BTreeSet::new();
        for (index, row) in self.rows.iter().enumerate() {
            let path = row.path.trim();
            if path.is_empty() {
                return Err(format!(
                    "AutoAdd row {}: watch path must not be empty",
                    index + 1
                ));
            }
            if !seen.insert(path.to_owned()) {
                return Err(format!("AutoAdd row {}: duplicate watch path", index + 1));
            }
            let threshold = row.min_free_bytes.trim();
            if !threshold.is_empty() {
                let free: i64 = threshold.parse().map_err(|_| {
                    format!(
                        "AutoAdd row {}: free-space threshold must be a whole number",
                        index + 1
                    )
                })?;
                if free < 0 {
                    return Err(format!(
                        "AutoAdd row {}: free-space threshold must not be negative",
                        index + 1
                    ));
                }
            }
            if row.on_success == SuccessAction::Move {
                let target = row.move_to.trim();
                if target.is_empty() {
                    return Err(format!(
                        "AutoAdd row {}: Move needs a destination",
                        index + 1
                    ));
                }
                if target == path {
                    return Err(format!(
                        "AutoAdd row {}: Move destination must differ from the watch path",
                        index + 1
                    ));
                }
            }
        }
        Ok(())
    }

    /// Replaces the `autoadd` array in an already rendered document.
    pub fn render_into(&self, doc: &mut DocumentMut) -> Result<(), String> {
        self.validate()?;
        if self.rows.is_empty() {
            doc.remove("autoadd");
            return Ok(());
        }
        let mut array = ArrayOfTables::new();
        for row in &self.rows {
            let mut table = Table::new();
            table["path"] = value(row.path.trim());
            table["enabled"] = value(row.enabled);
            if !row.label.trim().is_empty() {
                table["label"] = value(row.label.trim());
            }
            if !row.save_path.trim().is_empty() {
                table["save_path"] = value(row.save_path.trim());
            }
            if row.add_paused {
                table["add_paused"] = value(true);
            }
            table["on_success"] = value(row.on_success.as_toml());
            if row.on_success == SuccessAction::Move {
                table["move_to"] = value(row.move_to.trim());
            }
            if let Ok(free) = row.min_free_bytes.trim().parse::<i64>() {
                if free > 0 {
                    table["min_free_bytes"] = value(free);
                }
            }
            array.push(table);
        }
        doc["autoadd"] = Item::ArrayOfTables(array);
        Ok(())
    }

    /// Adds an empty row and returns its index.
    pub fn add(&mut self) -> usize {
        self.rows.push(WatchRow::new());
        self.rows.len() - 1
    }

    /// Removes one row.
    pub fn remove(&mut self, index: usize) {
        if index < self.rows.len() {
            self.rows.remove(index);
        }
    }
}

/// One entry of the RSS rule label picker; the empty name is the feed label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelChoice(pub String);

impl std::fmt::Display for LabelChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0.is_empty() {
            f.write_str(crate::i18n::t("(feed label)"))
        } else {
            f.write_str(&self.0)
        }
    }
}

/// One editable title rule of a feed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RssRuleRow {
    pub filter: String,
    pub label: String,
}

impl RssRuleRow {
    /// The compiled regex, or the error for the rule editor.
    pub fn compile(&self) -> Result<regex::Regex, String> {
        regex::Regex::new(self.filter.trim()).map_err(|error| error.to_string())
    }
}

/// One editable RSS feed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RssRow {
    pub url: String,
    pub label: String,
    pub save_path: String,
    pub filter: String,
    pub rules: Vec<RssRuleRow>,
    pub links_are_torrents: bool,
    pub enabled: bool,
}

impl RssRow {
    /// A feed as configured (enabled) for a new entry.
    #[must_use]
    pub fn new() -> Self {
        Self {
            enabled: true,
            ..Self::default()
        }
    }

    /// Replaces one text field.
    pub fn set(&mut self, field: RssField, text: String) {
        match field {
            RssField::Url => self.url = text,
            RssField::Label => self.label = text,
            RssField::SavePath => self.save_path = text,
            RssField::Filter => self.filter = text,
        }
    }

    /// Returns the text of one field.
    #[must_use]
    pub fn text(&self, field: RssField) -> &str {
        match field {
            RssField::Url => &self.url,
            RssField::Label => &self.label,
            RssField::SavePath => &self.save_path,
            RssField::Filter => &self.filter,
        }
    }

    /// Adds an empty rule and returns its index.
    pub fn add_rule(&mut self) -> usize {
        self.rules.push(RssRuleRow::default());
        self.rules.len() - 1
    }

    /// Removes one rule.
    pub fn remove_rule(&mut self, index: usize) {
        if index < self.rules.len() {
            self.rules.remove(index);
        }
    }

    /// Moves a rule up (-1) or down (+1) in the evaluation order.
    pub fn move_rule(&mut self, index: usize, delta: i32) {
        let Some(target) = index
            .checked_add_signed(delta as isize)
            .filter(|target| *target < self.rules.len())
        else {
            return;
        };
        if index < self.rules.len() {
            self.rules.swap(index, target);
        }
    }

    /// A stable signature of what the preview depends on.
    #[must_use]
    pub fn preview_signature(&self) -> String {
        let mut signature = format!(
            "{}\u{1f}{}\u{1f}{}",
            self.url.trim(),
            self.filter.trim(),
            self.links_are_torrents
        );
        for rule in &self.rules {
            signature.push('\u{1f}');
            signature.push_str(rule.filter.trim());
            signature.push('\u{1e}');
            signature.push_str(rule.label.trim());
        }
        signature
    }
}

/// One editable text of a feed row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RssField {
    Url,
    Label,
    SavePath,
    Filter,
}

impl RssField {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Url => crate::i18n::t("Feed URL"),
            Self::Label => crate::i18n::t("Label"),
            Self::SavePath => crate::i18n::t("Save path"),
            Self::Filter => crate::i18n::t("Title regex (empty = all)"),
        }
    }
}

/// The `[rss]` table of the configuration document.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RssForm {
    pub enabled: bool,
    pub poll_secs: String,
    pub rows: Vec<RssRow>,
}

impl RssForm {
    /// Reads the `[rss]` table and its `[[rss.feed]]` array.
    pub fn from_toml(raw: &str) -> Result<Self, String> {
        let doc: DocumentMut = raw
            .parse()
            .map_err(|error| format!("invalid TOML: {error}"))?;
        let Some(item) = doc.get("rss") else {
            return Ok(Self::default());
        };
        let Item::Table(table) = item else {
            return Err("rss must be a table".to_owned());
        };
        let mut rows = Vec::new();
        if let Some(item) = table.get("feed") {
            let Item::ArrayOfTables(array) = item else {
                return Err("rss.feed must be an array of tables".to_owned());
            };
            for feed in array.iter() {
                let text = |key: &str| {
                    feed.get(key)
                        .and_then(Item::as_str)
                        .unwrap_or_default()
                        .to_owned()
                };
                let mut rules = Vec::new();
                if let Some(item) = feed.get("rule") {
                    let Item::ArrayOfTables(array) = item else {
                        return Err("rss.feed.rule must be an array of tables".to_owned());
                    };
                    for rule in array.iter() {
                        rules.push(RssRuleRow {
                            filter: rule
                                .get("filter")
                                .and_then(Item::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                            label: rule
                                .get("label")
                                .and_then(Item::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                        });
                    }
                }
                rows.push(RssRow {
                    url: text("url"),
                    label: text("label"),
                    save_path: text("save_path"),
                    filter: text("filter"),
                    rules,
                    links_are_torrents: feed
                        .get("links_are_torrents")
                        .and_then(Item::as_bool)
                        .unwrap_or(false),
                    enabled: feed.get("enabled").and_then(Item::as_bool).unwrap_or(true),
                });
            }
        }
        Ok(Self {
            enabled: table
                .get("enabled")
                .and_then(Item::as_bool)
                .unwrap_or(false),
            poll_secs: table
                .get("poll_secs")
                .and_then(Item::as_integer)
                .filter(|value| *value > 0)
                .map_or_else(String::new, |value| value.to_string()),
            rows,
        })
    }

    /// Checks the rows before they are written to the document.
    pub fn validate(&self) -> Result<(), String> {
        if self.enabled && self.rows.is_empty() {
            return Err(
                crate::i18n::t("RSS: add at least one feed or turn the watcher off").to_owned(),
            );
        }
        let mut seen = std::collections::BTreeSet::new();
        for (index, row) in self.rows.iter().enumerate() {
            let url = row.url.trim();
            if url.is_empty() {
                return Err(crate::i18n::t_fmt(
                    "RSS row {}: feed URL must not be empty",
                    &[&(index + 1).to_string()],
                ));
            }
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                return Err(crate::i18n::t_fmt(
                    "RSS row {}: feed URL must start with http:// or https://",
                    &[&(index + 1).to_string()],
                ));
            }
            if !seen.insert(url.to_owned()) {
                return Err(crate::i18n::t_fmt(
                    "RSS row {}: duplicate feed URL",
                    &[&(index + 1).to_string()],
                ));
            }
            for (rule_index, rule) in row.rules.iter().enumerate() {
                if rule.filter.trim().is_empty() {
                    return Err(crate::i18n::t_fmt(
                        "RSS row {}: rule {} needs a regex",
                        &[&(index + 1).to_string(), &(rule_index + 1).to_string()],
                    ));
                }
                rule.compile().map_err(|error| {
                    crate::i18n::t_fmt(
                        "RSS row {}: rule {} is not a valid regex: {}",
                        &[
                            &(index + 1).to_string(),
                            &(rule_index + 1).to_string(),
                            &error,
                        ],
                    )
                })?;
            }
        }
        let poll = self.poll_secs.trim();
        if !poll.is_empty() && poll.parse::<u64>().map_or(true, |secs| secs < 60) {
            return Err(crate::i18n::t(
                "RSS poll interval must be a whole number of seconds (at least 60)",
            )
            .to_owned());
        }
        Ok(())
    }

    /// Replaces the `[rss]` table in an already rendered document.
    pub fn render_into(&self, doc: &mut DocumentMut) -> Result<(), String> {
        self.validate()?;
        if self.rows.is_empty() && !self.enabled && self.poll_secs.trim().is_empty() {
            doc.remove("rss");
            return Ok(());
        }
        let mut rss = Table::new();
        rss["enabled"] = value(self.enabled);
        if let Ok(secs) = self.poll_secs.trim().parse::<u64>() {
            if secs > 0 {
                rss["poll_secs"] = value(secs as i64);
            }
        }
        if !self.rows.is_empty() {
            let mut array = ArrayOfTables::new();
            for row in &self.rows {
                let mut table = Table::new();
                table["url"] = value(row.url.trim());
                if !row.label.trim().is_empty() {
                    table["label"] = value(row.label.trim());
                }
                if !row.save_path.trim().is_empty() {
                    table["save_path"] = value(row.save_path.trim());
                }
                if !row.filter.trim().is_empty() {
                    table["filter"] = value(row.filter.trim());
                }
                if row.links_are_torrents {
                    table["links_are_torrents"] = value(true);
                }
                table["enabled"] = value(row.enabled);
                if !row.rules.is_empty() {
                    let mut rules = ArrayOfTables::new();
                    for rule in &row.rules {
                        let mut entry = Table::new();
                        entry["filter"] = value(rule.filter.trim());
                        if !rule.label.trim().is_empty() {
                            entry["label"] = value(rule.label.trim());
                        }
                        rules.push(entry);
                    }
                    table["rule"] = Item::ArrayOfTables(rules);
                }
                array.push(table);
            }
            rss["feed"] = Item::ArrayOfTables(array);
        }
        // Replace the keys in place so the decor (a comment above [rss])
        // survives the rewrite.
        if let Some(existing) = doc.get_mut("rss").and_then(Item::as_table_mut) {
            let keys: Vec<String> = existing.iter().map(|(key, _)| key.to_owned()).collect();
            for key in keys {
                existing.remove(&key);
            }
            for (key, item) in rss.iter() {
                existing[key] = item.clone();
            }
        } else {
            doc["rss"] = Item::Table(rss);
        }
        Ok(())
    }

    /// Adds a feed row and returns its index.
    pub fn add(&mut self) -> usize {
        self.rows.push(RssRow::new());
        self.rows.len() - 1
    }

    /// Removes one row.
    pub fn remove(&mut self, index: usize) {
        if index < self.rows.len() {
            self.rows.remove(index);
        }
    }
}

/// Runtime counters for one watch directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutoAddStatusRow {
    pub path: String,
    pub enabled: bool,
    pub label: String,
    pub move_to: String,
    pub pending: u32,
    pub added: u32,
    pub duplicates: u32,
    pub invalid: u32,
    pub deferred: u32,
    pub last_error: String,
    pub last_scan_unix: i64,
}

impl AutoAddStatusRow {
    /// One-line summary for the table.
    #[must_use]
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if self.added > 0 {
            parts.push(format!("{} added", self.added));
        }
        if self.duplicates > 0 {
            parts.push(format!("{} duplicate", self.duplicates));
        }
        if self.pending > 0 {
            parts.push(format!("{} pending", self.pending));
        }
        if self.invalid > 0 {
            parts.push(format!("{} invalid", self.invalid));
        }
        if self.deferred > 0 {
            parts.push(format!("{} deferred", self.deferred));
        }
        if parts.is_empty() {
            "idle".to_owned()
        } else {
            parts.join(" · ")
        }
    }
}

/// The journal event a hook listens to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HookEvent {
    #[default]
    Added,
    Finished,
    Removed,
    Error,
    DiskLow,
    DiskOk,
}

impl HookEvent {
    pub const ALL: [Self; 6] = [
        Self::Added,
        Self::Finished,
        Self::Removed,
        Self::Error,
        Self::DiskLow,
        Self::DiskOk,
    ];

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Finished => "finished",
            Self::Removed => "removed",
            Self::Error => "error",
            Self::DiskLow => "disk_low",
            Self::DiskOk => "disk_ok",
        }
    }

    #[must_use]
    pub fn as_toml(self) -> &'static str {
        self.label()
    }

    #[must_use]
    pub fn from_toml(text: &str) -> Self {
        match text.trim() {
            "finished" | "complete" => Self::Finished,
            "removed" => Self::Removed,
            "error" => Self::Error,
            "disk_low" => Self::DiskLow,
            "disk_ok" => Self::DiskOk,
            _ => Self::Added,
        }
    }
}

/// Event names accepted by the notification channels.
pub const EVENT_NAMES: [&str; 6] = [
    "added", "finished", "removed", "error", "disk_low", "disk_ok",
];

/// One editable hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookRow {
    pub event: HookEvent,
    pub command: String,
    /// Whitespace separated argv template.
    pub args: String,
    pub shell: bool,
    pub timeout_secs: String,
    pub enabled: bool,
}

impl Default for HookRow {
    fn default() -> Self {
        Self {
            event: HookEvent::Added,
            command: String::new(),
            args: "{id} {name} {path} {infohash} {label}".to_owned(),
            shell: false,
            timeout_secs: "60".to_owned(),
            enabled: true,
        }
    }
}

impl HookRow {
    /// Replaces one text field.
    pub fn set(&mut self, field: HookField, text: String) {
        match field {
            HookField::Command => self.command = text,
            HookField::Args => self.args = text,
            HookField::Timeout => self.timeout_secs = text,
        }
    }

    /// Returns the text of one field.
    #[must_use]
    pub fn text(&self, field: HookField) -> &str {
        match field {
            HookField::Command => &self.command,
            HookField::Args => &self.args,
            HookField::Timeout => &self.timeout_secs,
        }
    }
}

/// One editable text of a hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookField {
    Command,
    Args,
    Timeout,
}

impl HookField {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Command => crate::i18n::t("Command"),
            Self::Args => crate::i18n::t("Arguments (whitespace separated)"),
            Self::Timeout => crate::i18n::t("Timeout (seconds)"),
        }
    }
}

/// The `[[hook]]` table of the configuration document.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookForm {
    pub rows: Vec<HookRow>,
}

impl HookForm {
    /// Reads the `[[hook]]` array of tables.
    pub fn from_toml(raw: &str) -> Result<Self, String> {
        let doc: DocumentMut = raw
            .parse()
            .map_err(|error| format!("invalid TOML: {error}"))?;
        let Some(item) = doc.get("hook") else {
            return Ok(Self::default());
        };
        let Item::ArrayOfTables(array) = item else {
            return Err("hook must be an array of tables".to_owned());
        };
        let mut rows = Vec::with_capacity(array.len());
        for table in array.iter() {
            let text = |key: &str| {
                table
                    .get(key)
                    .and_then(Item::as_str)
                    .unwrap_or_default()
                    .to_owned()
            };
            let flag = |key: &str, default: bool| {
                table.get(key).and_then(Item::as_bool).unwrap_or(default)
            };
            let args = table
                .get("args")
                .and_then(Item::as_array)
                .map(|array| {
                    array
                        .iter()
                        .filter_map(|item| item.as_str())
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_else(|| HookRow::default().args);
            rows.push(HookRow {
                event: HookEvent::from_toml(&text("event")),
                command: text("command"),
                args,
                shell: flag("shell", false),
                timeout_secs: table
                    .get("timeout_secs")
                    .and_then(Item::as_integer)
                    .map_or_else(|| "60".to_owned(), |value| value.to_string()),
                enabled: flag("enabled", true),
            });
        }
        Ok(Self { rows })
    }

    /// Checks the rows before they are written to the document.
    pub fn validate(&self) -> Result<(), String> {
        for (index, row) in self.rows.iter().enumerate() {
            if row.command.trim().is_empty() {
                return Err(format!("Hook {}: command must not be empty", index + 1));
            }
            let timeout: u64 = row
                .timeout_secs
                .trim()
                .parse()
                .map_err(|_| format!("Hook {}: timeout must be a whole number", index + 1))?;
            if timeout == 0 || timeout > 3600 {
                return Err(format!(
                    "Hook {}: timeout must be between 1 and 3600 seconds",
                    index + 1
                ));
            }
        }
        Ok(())
    }

    /// Replaces the `hook` array in an already rendered document.
    pub fn render_into(&self, doc: &mut DocumentMut) -> Result<(), String> {
        self.validate()?;
        if self.rows.is_empty() {
            doc.remove("hook");
            return Ok(());
        }
        let mut array = ArrayOfTables::new();
        for row in &self.rows {
            let mut table = Table::new();
            table["event"] = value(row.event.as_toml());
            table["command"] = value(row.command.trim());
            let mut args = toml_edit::Array::new();
            for argument in row.args.split_whitespace() {
                args.push(argument);
            }
            if !args.is_empty() {
                table["args"] = value(args);
            }
            if row.shell {
                table["shell"] = value(true);
            }
            if let Ok(timeout) = row.timeout_secs.trim().parse::<i64>() {
                table["timeout_secs"] = value(timeout);
            }
            if !row.enabled {
                table["enabled"] = value(false);
            }
            array.push(table);
        }
        doc["hook"] = Item::ArrayOfTables(array);
        Ok(())
    }

    /// Adds an empty row and returns its index.
    pub fn add(&mut self) -> usize {
        self.rows.push(HookRow::default());
        self.rows.len() - 1
    }

    /// Removes one row.
    pub fn remove(&mut self, index: usize) {
        if index < self.rows.len() {
            self.rows.remove(index);
        }
    }
}

/// One finished hook run, as shown in the Hooks tab.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookRunRow {
    pub event: String,
    pub torrent_name: String,
    pub command: String,
    pub succeeded: bool,
    pub exit_code: i32,
    pub timed_out: bool,
    pub duration_ms: u64,
    pub stdout: String,
    pub stderr: String,
    pub at_unix: i64,
}

impl HookRunRow {
    /// One-line table summary.
    #[must_use]
    pub fn summary(&self) -> String {
        let status = if self.timed_out {
            "timeout".to_owned()
        } else if self.succeeded {
            "ok".to_owned()
        } else {
            format!("exit {}", self.exit_code)
        };
        format!(
            "{} · {} · {status} · {} ms",
            self.event, self.torrent_name, self.duration_ms
        )
    }

    /// The error text to show under the row, when any.
    #[must_use]
    pub fn detail(&self) -> Option<&str> {
        if !self.stderr.is_empty() {
            Some(&self.stderr)
        } else if !self.stdout.is_empty() {
            Some(&self.stdout)
        } else {
            None
        }
    }
}

/// One cell of the scheduler grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SchedulerLevel {
    #[default]
    Green,
    Yellow,
    Red,
}

impl SchedulerLevel {
    #[must_use]
    pub fn letter(self) -> char {
        match self {
            Self::Green => 'g',
            Self::Yellow => 'y',
            Self::Red => 'r',
        }
    }

    #[must_use]
    pub fn from_letter(letter: char) -> Option<Self> {
        match letter {
            'g' => Some(Self::Green),
            'y' => Some(Self::Yellow),
            'r' => Some(Self::Red),
            _ => None,
        }
    }

    /// Next level when the cell is clicked.
    #[must_use]
    pub fn cycle(self) -> Self {
        match self {
            Self::Green => Self::Yellow,
            Self::Yellow => Self::Red,
            Self::Red => Self::Green,
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Green => "green",
            Self::Yellow => "yellow",
            Self::Red => "red",
        }
    }
}

/// The `[scheduler]` table of the configuration document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchedulerForm {
    pub enabled: bool,
    pub download_rate_limit: String,
    pub upload_rate_limit: String,
    /// Session queue caps, edited next to the rate limits.
    pub active_downloads: String,
    pub active_seeds: String,
    pub pause_seeding: bool,
    /// Seven rows (Monday first) of 24 cells.
    pub grid: Vec<Vec<SchedulerLevel>>,
}

impl Default for SchedulerForm {
    fn default() -> Self {
        Self {
            enabled: false,
            download_rate_limit: "0".to_owned(),
            upload_rate_limit: "0".to_owned(),
            active_downloads: "0".to_owned(),
            active_seeds: "0".to_owned(),
            pause_seeding: true,
            grid: vec![vec![SchedulerLevel::Green; 24]; 7],
        }
    }
}

impl SchedulerForm {
    /// Reads the `[scheduler]` table.
    pub fn from_toml(raw: &str) -> Result<Self, String> {
        let doc: DocumentMut = raw
            .parse()
            .map_err(|error| format!("invalid TOML: {error}"))?;
        let session = doc.get("session").and_then(Item::as_table);
        let session_number = |key: &str| {
            session
                .and_then(|table| table.get(key))
                .and_then(Item::as_integer)
                .unwrap_or(0)
                .to_string()
        };
        // The queue caps live in `[session]`, so they are read even when the
        // config has no `[scheduler]` table yet.
        let mut form = Self {
            active_downloads: session_number("active_downloads"),
            active_seeds: session_number("active_seeds"),
            ..Self::default()
        };
        let Some(item) = doc.get("scheduler") else {
            return Ok(form);
        };
        let Item::Table(table) = item else {
            return Err("scheduler must be a table".to_owned());
        };
        let kib = |key: &str| {
            format_kib_rate(
                table
                    .get(key)
                    .and_then(Item::as_integer)
                    .and_then(|value| u64::try_from(value).ok())
                    .unwrap_or(0),
            )
        };
        let flag =
            |key: &str, default: bool| table.get(key).and_then(Item::as_bool).unwrap_or(default);
        form.enabled = flag("enabled", false);
        form.download_rate_limit = kib("download_rate_limit");
        form.upload_rate_limit = kib("upload_rate_limit");
        form.pause_seeding = flag("pause_seeding", true);
        if let Some(week) = table.get("week").and_then(Item::as_array) {
            if week.len() != 7 {
                return Err("scheduler week must have 7 rows".to_owned());
            }
            for (day, row) in week.iter().enumerate() {
                let Some(row) = row.as_str() else {
                    return Err("scheduler week rows must be strings".to_owned());
                };
                let letters: Vec<char> = row.chars().collect();
                if letters.len() != 24 {
                    return Err("scheduler week rows must have 24 characters".to_owned());
                }
                for (hour, letter) in letters.into_iter().enumerate() {
                    form.grid[day][hour] = SchedulerLevel::from_letter(letter)
                        .ok_or_else(|| "scheduler cells must be g, y or r".to_owned())?;
                }
            }
        }
        Ok(form)
    }

    /// Checks the form before it is written back.
    pub fn validate(&self) -> Result<(), String> {
        if self.grid.len() != 7 || self.grid.iter().any(|row| row.len() != 24) {
            return Err("Scheduler grid must be 7×24".to_owned());
        }
        for (label, text) in [
            ("Download limit", &self.download_rate_limit),
            ("Upload limit", &self.upload_rate_limit),
        ] {
            parse_kib_rate(text, &format!("Scheduler {label}"))?;
        }
        for (label, text) in [
            ("Active downloads", &self.active_downloads),
            ("Active seeds", &self.active_seeds),
        ] {
            if !text.trim().is_empty() {
                text.trim()
                    .parse::<u64>()
                    .map_err(|_| format!("Scheduler {label} must be a whole number"))?;
            }
        }
        Ok(())
    }

    /// Writes the form back into an already rendered document.
    pub fn render_into(&self, doc: &mut DocumentMut) -> Result<(), String> {
        self.validate()?;
        let limits = (
            i64::try_from(parse_kib_rate(
                &self.download_rate_limit,
                "Scheduler download limit",
            )?)
            .map_err(|_| "Scheduler download limit is too large".to_owned())?,
            i64::try_from(parse_kib_rate(
                &self.upload_rate_limit,
                "Scheduler upload limit",
            )?)
            .map_err(|_| "Scheduler upload limit is too large".to_owned())?,
        );
        let mut table = Table::new();
        table["enabled"] = value(self.enabled);
        // The grid is evaluated in UTC; the timezone field was more
        // confusion than value, so a save pins it.
        table["timezone"] = value("UTC");
        table["download_rate_limit"] = value(limits.0);
        table["upload_rate_limit"] = value(limits.1);
        table["pause_seeding"] = value(self.pause_seeding);
        let mut week = toml_edit::Array::new();
        for row in &self.grid {
            week.push(row.iter().map(|cell| cell.letter()).collect::<String>());
        }
        table["week"] = value(week);
        doc["scheduler"] = Item::Table(table);

        // The queue caps live in `[session]`, next to the rate limits in the
        // UI. Keep the rest of the session table as the form rendered it.
        let mut session = doc
            .get("session")
            .and_then(Item::as_table)
            .cloned()
            .unwrap_or_default();
        session["active_downloads"] =
            value(self.active_downloads.trim().parse::<i64>().unwrap_or(0));
        session["active_seeds"] = value(self.active_seeds.trim().parse::<i64>().unwrap_or(0));
        doc["session"] = Item::Table(session);
        Ok(())
    }

    /// Cycles one cell.
    pub fn cycle(&mut self, day: usize, hour: usize) {
        if let Some(cell) = self.grid.get_mut(day).and_then(|row| row.get_mut(hour)) {
            *cell = cell.cycle();
        }
    }

    /// Number of non-green cells, for the tab summary.
    #[must_use]
    pub fn marked_cells(&self) -> usize {
        self.grid
            .iter()
            .flatten()
            .filter(|cell| **cell != SchedulerLevel::Green)
            .count()
    }
}

/// One editable webhook channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookRow {
    pub url: String,
    pub secret: String,
    /// Comma separated event kinds; empty means every kind.
    pub events: String,
    pub enabled: bool,
    pub timeout_ms: String,
}

impl Default for WebhookRow {
    fn default() -> Self {
        Self {
            url: String::new(),
            secret: String::new(),
            events: String::new(),
            enabled: true,
            timeout_ms: "5000".to_owned(),
        }
    }
}

impl WebhookRow {
    /// Replaces one text field.
    pub fn set(&mut self, field: WebhookField, text: String) {
        match field {
            WebhookField::Url => self.url = text,
            WebhookField::Secret => self.secret = text,
            WebhookField::Events => self.events = text,
            WebhookField::Timeout => self.timeout_ms = text,
        }
    }

    /// Returns the text of one field.
    #[must_use]
    pub fn text(&self, field: WebhookField) -> &str {
        match field {
            WebhookField::Url => &self.url,
            WebhookField::Secret => &self.secret,
            WebhookField::Events => &self.events,
            WebhookField::Timeout => &self.timeout_ms,
        }
    }

    /// Parses the event list; empty means every kind.
    #[must_use]
    pub fn event_list(&self) -> Vec<String> {
        self.events
            .split(',')
            .map(str::trim)
            .filter(|event| !event.is_empty())
            .map(str::to_owned)
            .collect()
    }
}

/// One editable text of a webhook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebhookField {
    Url,
    Secret,
    Events,
    Timeout,
}

impl WebhookField {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Url => crate::i18n::t("URL"),
            Self::Secret => crate::i18n::t("HMAC secret"),
            Self::Events => crate::i18n::t("Events (comma separated; empty = all)"),
            Self::Timeout => crate::i18n::t("Timeout (ms)"),
        }
    }
}

/// The delivery picker's options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigestChoice {
    Immediate,
    M5,
    M15,
    M30,
    M60,
}

impl DigestChoice {
    pub const ALL: [Self; 5] = [Self::Immediate, Self::M5, Self::M15, Self::M30, Self::M60];

    /// The value the form stores.
    #[must_use]
    pub fn value(self) -> &'static str {
        match self {
            Self::Immediate => "immediate",
            Self::M5 => "5",
            Self::M15 => "15",
            Self::M30 => "30",
            Self::M60 => "60",
        }
    }

    #[must_use]
    pub fn from_value(value: &str) -> Self {
        match value {
            "5" => Self::M5,
            "15" => Self::M15,
            "30" => Self::M30,
            "60" => Self::M60,
            _ => Self::Immediate,
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Immediate => crate::i18n::t("Immediately"),
            Self::M5 => crate::i18n::t("Every 5 minutes"),
            Self::M15 => crate::i18n::t("Every 15 minutes"),
            Self::M30 => crate::i18n::t("Every 30 minutes"),
            Self::M60 => crate::i18n::t("Every 60 minutes"),
        }
    }
}

impl std::fmt::Display for DigestChoice {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.label())
    }
}

/// The GUI's delivery choices: `immediate` or a minute count.
pub const DIGEST_CHOICES: [&str; 5] = ["immediate", "5", "15", "30", "60"];

/// Maps the stored mode/interval pair onto one choice.
#[must_use]
pub fn digest_choice(mode: &str, secs: i64) -> String {
    if mode.trim() == "digest" {
        let minutes = (secs / 60).clamp(1, 60).to_string();
        if DIGEST_CHOICES.contains(&minutes.as_str()) {
            return minutes;
        }
    }
    "immediate".to_owned()
}

/// Splits a choice into the stored mode/interval pair.
#[must_use]
pub fn digest_parts(choice: &str) -> (&'static str, i64) {
    match choice {
        "5" => ("digest", 300),
        "15" => ("digest", 900),
        "30" => ("digest", 1800),
        "60" => ("digest", 3600),
        _ => ("immediate", 0),
    }
}

/// Asks the bot for the first chat that messaged it.
///
/// The bot cannot start a conversation, so the user presses Start in Telegram
/// first; `getUpdates` then carries the chat id.
pub fn find_telegram_chat(api_base: &str, token: &str) -> Result<String, String> {
    let token = token.trim();
    if token.is_empty() {
        return Err("the bot token is empty".to_owned());
    }
    let base = api_base.trim().trim_end_matches('/');
    let base = if base.is_empty() {
        "https://api.telegram.org"
    } else {
        base
    };
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(15)))
        .http_status_as_error(false)
        .build()
        .into();
    let response = agent
        .get(format!("{base}/bot{token}/getUpdates"))
        .call()
        .map_err(|error| error.to_string())?;
    let mut body = response.into_body();
    let bytes = body
        .with_config()
        .limit(1024 * 1024)
        .read_to_vec()
        .map_err(|error| error.to_string())?;
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    if !value
        .get("ok")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
    {
        return Err(value
            .get("description")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("the bot API refused the request")
            .to_owned());
    }
    let chat = value
        .get("result")
        .and_then(serde_json::Value::as_array)
        .and_then(|updates| {
            updates.iter().find_map(|update| {
                ["message", "edited_message", "channel_post"]
                    .iter()
                    .find_map(|key| update.get(*key)?.get("chat")?.get("id")?.as_i64())
            })
        });
    chat.map(|id| id.to_string())
        .ok_or_else(|| "no message yet — press Start in Telegram first".to_owned())
}

/// The `[notify]` table of the configuration document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotifyForm {
    pub enabled: bool,
    pub webhooks: Vec<WebhookRow>,
    pub telegram: Vec<TelegramRow>,
    pub quiet_start: String,
    pub quiet_end: String,
    pub timezone: String,
    pub label_filter: String,
    pub smtp_enabled: bool,
    pub smtp_host: String,
    pub smtp_port: String,
    pub smtp_tls: String,
    pub smtp_user: String,
    pub smtp_password: String,
    pub smtp_from: String,
    pub smtp_to: String,
    pub smtp_events: String,
    /// `immediate` or a minute count.
    pub smtp_digest: String,
}

impl Default for NotifyForm {
    fn default() -> Self {
        Self {
            enabled: true,
            webhooks: Vec::new(),
            telegram: Vec::new(),
            quiet_start: String::new(),
            quiet_end: String::new(),
            timezone: "UTC".to_owned(),
            label_filter: String::new(),
            smtp_enabled: false,
            smtp_host: String::new(),
            smtp_port: "587".to_owned(),
            smtp_tls: "starttls".to_owned(),
            smtp_user: String::new(),
            smtp_password: String::new(),
            smtp_from: String::new(),
            smtp_to: String::new(),
            smtp_events: "finished, error".to_owned(),
            smtp_digest: "immediate".to_owned(),
        }
    }
}

impl NotifyForm {
    /// Reads `[notify]` and its `[[notify.webhook]]` tables.
    pub fn from_toml(raw: &str) -> Result<Self, String> {
        let doc: DocumentMut = raw
            .parse()
            .map_err(|error| format!("invalid TOML: {error}"))?;
        let Some(item) = doc.get("notify") else {
            return Ok(Self::default());
        };
        let Item::Table(table) = item else {
            return Err("notify must be a table".to_owned());
        };
        let text = |key: &str, fallback: &str| {
            table
                .get(key)
                .and_then(Item::as_str)
                .unwrap_or(fallback)
                .to_owned()
        };
        let mut form = Self {
            enabled: table.get("enabled").and_then(Item::as_bool).unwrap_or(true),
            webhooks: Vec::new(),
            telegram: Vec::new(),
            quiet_start: text("quiet_start", ""),
            quiet_end: text("quiet_end", ""),
            timezone: text("timezone", "UTC"),
            label_filter: text("label_filter", ""),
            ..Self::default()
        };
        if let Some(Item::Table(smtp)) = table.get("smtp") {
            let text = |key: &str, fallback: &str| {
                smtp.get(key)
                    .and_then(Item::as_str)
                    .unwrap_or(fallback)
                    .to_owned()
            };
            let join = |key: &str| {
                smtp.get(key)
                    .and_then(Item::as_array)
                    .map(|array| {
                        array
                            .iter()
                            .filter_map(|item| item.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default()
            };
            form.smtp_enabled = smtp.get("enabled").and_then(Item::as_bool).unwrap_or(false);
            form.smtp_host = text("host", "");
            form.smtp_port = smtp
                .get("port")
                .and_then(Item::as_integer)
                .map_or_else(|| "587".to_owned(), |value| value.to_string());
            form.smtp_tls = text("tls", "starttls");
            form.smtp_user = text("username", "");
            form.smtp_password = text("password", "");
            form.smtp_from = text("from", "");
            form.smtp_to = join("to");
            form.smtp_events = join("events");
            form.smtp_digest = digest_choice(
                smtp.get("mode")
                    .and_then(Item::as_str)
                    .unwrap_or("immediate"),
                smtp.get("digest_every_secs")
                    .and_then(Item::as_integer)
                    .unwrap_or(0),
            );
        }
        if let Some(item) = table.get("webhook") {
            let Item::ArrayOfTables(array) = item else {
                return Err("notify.webhook must be an array of tables".to_owned());
            };
            for entry in array.iter() {
                let text = |key: &str, fallback: &str| {
                    entry
                        .get(key)
                        .and_then(Item::as_str)
                        .unwrap_or(fallback)
                        .to_owned()
                };
                let join = |key: &str| {
                    entry
                        .get(key)
                        .and_then(Item::as_array)
                        .map(|array| {
                            array
                                .iter()
                                .filter_map(|item| item.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        })
                        .unwrap_or_default()
                };
                form.webhooks.push(WebhookRow {
                    url: text("url", ""),
                    secret: text("secret", ""),
                    events: join("events"),
                    enabled: entry.get("enabled").and_then(Item::as_bool).unwrap_or(true),
                    timeout_ms: entry
                        .get("timeout_ms")
                        .and_then(Item::as_integer)
                        .map_or_else(|| "5000".to_owned(), |value| value.to_string()),
                });
            }
        }
        if let Some(item) = table.get("telegram") {
            let Item::ArrayOfTables(array) = item else {
                return Err("notify.telegram must be an array of tables".to_owned());
            };
            for entry in array.iter() {
                let text = |key: &str, fallback: &str| {
                    entry
                        .get(key)
                        .and_then(Item::as_str)
                        .unwrap_or(fallback)
                        .to_owned()
                };
                let join = |key: &str| {
                    entry
                        .get(key)
                        .and_then(Item::as_array)
                        .map(|array| {
                            array
                                .iter()
                                .filter_map(|item| item.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        })
                        .unwrap_or_default()
                };
                form.telegram.push(TelegramRow {
                    bot_token: text("bot_token", ""),
                    chat_id: text("chat_id", ""),
                    thread_id: text("message_thread_id", ""),
                    events: join("events"),
                    label: text("label", ""),
                    enabled: entry.get("enabled").and_then(Item::as_bool).unwrap_or(true),
                    api_base: text("api_base", "https://api.telegram.org"),
                    timeout_ms: entry
                        .get("timeout_ms")
                        .and_then(Item::as_integer)
                        .map_or_else(|| "5000".to_owned(), |value| value.to_string()),
                    digest: digest_choice(
                        entry
                            .get("mode")
                            .and_then(Item::as_str)
                            .unwrap_or("immediate"),
                        entry
                            .get("digest_every_secs")
                            .and_then(Item::as_integer)
                            .unwrap_or(0),
                    ),
                });
            }
        }
        Ok(form)
    }

    /// Checks every channel before it is written back.
    pub fn validate(&self) -> Result<(), String> {
        for (index, row) in self.telegram.iter().enumerate() {
            if row.bot_token.trim().is_empty() {
                return Err(format!(
                    "Telegram {}: bot token must not be empty",
                    index + 1
                ));
            }
            if row.chat_id.trim().is_empty() {
                return Err(format!("Telegram {}: chat id must not be empty", index + 1));
            }
            let base = row.api_base.trim();
            if !(base.starts_with("http://") || base.starts_with("https://")) {
                return Err(format!("Telegram {}: API base must be http(s)", index + 1));
            }
            let timeout: u64 =
                row.timeout_ms.trim().parse().map_err(|_| {
                    format!("Telegram {}: timeout must be a whole number", index + 1)
                })?;
            if !(100..=60_000).contains(&timeout) {
                return Err(format!(
                    "Telegram {}: timeout must be between 100 and 60000 ms",
                    index + 1
                ));
            }
            for event in row.event_list() {
                if !EVENT_NAMES.contains(&event.as_str()) {
                    return Err(format!("Telegram {}: unknown event {event:?}", index + 1));
                }
            }
        }
        if self.timezone.trim().is_empty() {
            return Err("Notification timezone must not be empty".to_owned());
        }
        for (index, row) in self.webhooks.iter().enumerate() {
            let url = row.url.trim();
            if url.is_empty() {
                return Err(format!("Webhook {}: URL must not be empty", index + 1));
            }
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                return Err(format!("Webhook {}: URL must be http(s)", index + 1));
            }
            let timeout: u64 =
                row.timeout_ms.trim().parse().map_err(|_| {
                    format!("Webhook {}: timeout must be a whole number", index + 1)
                })?;
            if !(100..=60_000).contains(&timeout) {
                return Err(format!(
                    "Webhook {}: timeout must be between 100 and 60000 ms",
                    index + 1
                ));
            }
            for event in row.event_list() {
                if !EVENT_NAMES.contains(&event.as_str()) {
                    return Err(format!("Webhook {}: unknown event {event:?}", index + 1));
                }
            }
        }
        Ok(())
    }

    /// Writes the table back into an already rendered document.
    pub fn render_into(&self, doc: &mut DocumentMut) -> Result<(), String> {
        self.validate()?;
        let mut table = Table::new();
        table["enabled"] = value(self.enabled);
        let mut array = ArrayOfTables::new();
        for row in &self.webhooks {
            let mut entry = Table::new();
            entry["url"] = value(row.url.trim());
            if !row.secret.trim().is_empty() {
                entry["secret"] = value(row.secret.trim());
            }
            let events = row.event_list();
            if !events.is_empty() {
                let mut list = toml_edit::Array::new();
                for event in events {
                    list.push(event);
                }
                entry["events"] = value(list);
            }
            entry["enabled"] = value(row.enabled);
            if let Ok(timeout) = row.timeout_ms.trim().parse::<i64>() {
                entry["timeout_ms"] = value(timeout);
            }
            array.push(entry);
        }
        table["webhook"] = Item::ArrayOfTables(array);
        let mut telegram = ArrayOfTables::new();
        for row in &self.telegram {
            let mut entry = Table::new();
            entry["bot_token"] = value(row.bot_token.trim());
            entry["chat_id"] = value(row.chat_id.trim());
            if !row.thread_id.trim().is_empty() {
                entry["message_thread_id"] = value(row.thread_id.trim());
            }
            let events = row.event_list();
            if !events.is_empty() {
                let mut list = toml_edit::Array::new();
                for event in events {
                    list.push(event);
                }
                entry["events"] = value(list);
            }
            if !row.label.trim().is_empty() {
                entry["label"] = value(row.label.trim());
            }
            entry["enabled"] = value(row.enabled);
            entry["api_base"] = value(row.api_base.trim());
            if let Ok(timeout) = row.timeout_ms.trim().parse::<i64>() {
                entry["timeout_ms"] = value(timeout);
            }
            let (mode, secs) = digest_parts(&row.digest);
            entry["mode"] = value(mode);
            if secs > 0 {
                entry["digest_every_secs"] = value(secs);
            }
            telegram.push(entry);
        }
        table["telegram"] = Item::ArrayOfTables(telegram);
        if !self.quiet_start.trim().is_empty() {
            table["quiet_start"] = value(self.quiet_start.trim());
        }
        if !self.quiet_end.trim().is_empty() {
            table["quiet_end"] = value(self.quiet_end.trim());
        }
        table["timezone"] = value(self.timezone.trim());
        if !self.label_filter.trim().is_empty() {
            table["label_filter"] = value(self.label_filter.trim());
        }
        let mut smtp = Table::new();
        smtp["enabled"] = value(self.smtp_enabled);
        smtp["host"] = value(self.smtp_host.trim());
        if let Ok(port) = self.smtp_port.trim().parse::<i64>() {
            smtp["port"] = value(port);
        }
        smtp["tls"] = value(self.smtp_tls.trim());
        smtp["username"] = value(self.smtp_user.trim());
        // The daemon seals a plaintext password before it is stored; a sealed
        // value comes back unchanged and must not be rewritten.
        if !self.smtp_password.trim().is_empty() {
            smtp["password"] = value(self.smtp_password.trim());
        }
        smtp["from"] = value(self.smtp_from.trim());
        let recipients: Vec<&str> = self
            .smtp_to
            .split(',')
            .map(str::trim)
            .filter(|address| !address.is_empty())
            .collect();
        if !recipients.is_empty() {
            let mut list = toml_edit::Array::new();
            for address in recipients {
                list.push(address);
            }
            smtp["to"] = value(list);
        }
        let events: Vec<&str> = self
            .smtp_events
            .split(',')
            .map(str::trim)
            .filter(|event| !event.is_empty())
            .collect();
        if !events.is_empty() {
            let mut list = toml_edit::Array::new();
            for event in events {
                list.push(event);
            }
            smtp["events"] = value(list);
        }
        let (mode, secs) = digest_parts(&self.smtp_digest);
        smtp["mode"] = value(mode);
        if secs > 0 {
            smtp["digest_every_secs"] = value(secs);
        }
        table["smtp"] = Item::Table(smtp);
        doc["notify"] = Item::Table(table);
        Ok(())
    }

    /// The current text of one SMTP field.
    #[must_use]
    pub fn smtp_text(&self, field: SmtpField) -> &str {
        match field {
            SmtpField::Host => &self.smtp_host,
            SmtpField::Port => &self.smtp_port,
            SmtpField::Tls => &self.smtp_tls,
            SmtpField::User => &self.smtp_user,
            SmtpField::Password => &self.smtp_password,
            SmtpField::From => &self.smtp_from,
            SmtpField::To => &self.smtp_to,
            SmtpField::Events => &self.smtp_events,
        }
    }

    /// Replaces one SMTP field.
    pub fn set_smtp(&mut self, field: SmtpField, text: String) {
        match field {
            SmtpField::Host => self.smtp_host = text,
            SmtpField::Port => self.smtp_port = text,
            SmtpField::Tls => self.smtp_tls = text,
            SmtpField::User => self.smtp_user = text,
            SmtpField::Password => self.smtp_password = text,
            SmtpField::From => self.smtp_from = text,
            SmtpField::To => self.smtp_to = text,
            SmtpField::Events => self.smtp_events = text,
        }
    }

    /// Replaces one digest scalar.
    pub fn set_digest(&mut self, field: DigestField, text: String) {
        match field {
            DigestField::QuietStart => self.quiet_start = text,
            DigestField::QuietEnd => self.quiet_end = text,
            DigestField::Timezone => self.timezone = text,
            DigestField::LabelFilter => self.label_filter = text,
        }
    }

    /// Returns one digest scalar.
    #[must_use]
    pub fn digest_text(&self, field: DigestField) -> &str {
        match field {
            DigestField::QuietStart => &self.quiet_start,
            DigestField::QuietEnd => &self.quiet_end,
            DigestField::Timezone => &self.timezone,
            DigestField::LabelFilter => &self.label_filter,
        }
    }

    /// Adds an empty Telegram channel and returns its index.
    pub fn add_telegram(&mut self) -> usize {
        self.telegram.push(TelegramRow::default());
        self.telegram.len() - 1
    }

    /// Removes one Telegram channel.
    pub fn remove_telegram(&mut self, index: usize) {
        if index < self.telegram.len() {
            self.telegram.remove(index);
        }
    }

    /// The selected Telegram channel.
    #[must_use]
    pub fn selected_telegram(&self, index: Option<usize>) -> Option<&TelegramRow> {
        index.and_then(|index| self.telegram.get(index))
    }

    /// The selected webhook.
    #[must_use]
    pub fn selected(&self, index: Option<usize>) -> Option<&WebhookRow> {
        index.and_then(|index| self.webhooks.get(index))
    }

    /// Adds an empty webhook and returns its index.
    pub fn add(&mut self) -> usize {
        self.webhooks.push(WebhookRow::default());
        self.webhooks.len() - 1
    }

    /// Removes one webhook.
    pub fn remove(&mut self, index: usize) {
        if index < self.webhooks.len() {
            self.webhooks.remove(index);
        }
    }
}

/// One editable Telegram channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelegramRow {
    pub bot_token: String,
    pub chat_id: String,
    pub thread_id: String,
    /// Comma separated event kinds; empty means every kind.
    pub events: String,
    pub label: String,
    pub enabled: bool,
    pub api_base: String,
    pub timeout_ms: String,
    /// `immediate` or a minute count (5/15/30/60).
    pub digest: String,
}

impl Default for TelegramRow {
    fn default() -> Self {
        Self {
            bot_token: String::new(),
            chat_id: String::new(),
            thread_id: String::new(),
            events: String::new(),
            label: String::new(),
            enabled: true,
            api_base: "https://api.telegram.org".to_owned(),
            timeout_ms: "5000".to_owned(),
            digest: "immediate".to_owned(),
        }
    }
}

impl TelegramRow {
    pub fn set_digest(&mut self, choice: String) {
        self.digest = choice;
    }
}

impl TelegramRow {
    pub fn set(&mut self, field: TelegramField, text: String) {
        match field {
            TelegramField::Token => self.bot_token = text,
            TelegramField::ChatId => self.chat_id = text,
            TelegramField::ThreadId => self.thread_id = text,
            TelegramField::Events => self.events = text,
            TelegramField::Label => self.label = text,
            TelegramField::ApiBase => self.api_base = text,
            TelegramField::Timeout => self.timeout_ms = text,
        }
    }

    #[must_use]
    pub fn text(&self, field: TelegramField) -> &str {
        match field {
            TelegramField::Token => &self.bot_token,
            TelegramField::ChatId => &self.chat_id,
            TelegramField::ThreadId => &self.thread_id,
            TelegramField::Events => &self.events,
            TelegramField::Label => &self.label,
            TelegramField::ApiBase => &self.api_base,
            TelegramField::Timeout => &self.timeout_ms,
        }
    }

    #[must_use]
    pub fn event_list(&self) -> Vec<String> {
        self.events
            .split(',')
            .map(str::trim)
            .filter(|event| !event.is_empty())
            .map(str::to_owned)
            .collect()
    }
}

/// One editable text of a Telegram channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TelegramField {
    Token,
    ChatId,
    ThreadId,
    Events,
    Label,
    ApiBase,
    Timeout,
}

impl TelegramField {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Token => crate::i18n::t("Bot token"),
            Self::ChatId => crate::i18n::t("Chat id"),
            Self::ThreadId => crate::i18n::t("Message thread id"),
            Self::Events => crate::i18n::t("Events (comma separated; empty = all)"),
            Self::Label => crate::i18n::t("Only this label (empty = all)"),
            Self::ApiBase => crate::i18n::t("API base"),
            Self::Timeout => crate::i18n::t("Timeout (ms)"),
        }
    }
}

/// One editable digest/quiet-hours scalar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigestField {
    QuietStart,
    QuietEnd,
    Timezone,
    LabelFilter,
}

impl DigestField {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::QuietStart => crate::i18n::t("Quiet start (HH:MM)"),
            Self::QuietEnd => crate::i18n::t("Quiet end (HH:MM)"),
            Self::Timezone => crate::i18n::t("Timezone"),
            Self::LabelFilter => crate::i18n::t("Only this label (empty = all)"),
        }
    }
}

/// One SMTP mailbox field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmtpField {
    Host,
    Port,
    Tls,
    User,
    Password,
    From,
    To,
    Events,
}

impl SmtpField {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Host => crate::i18n::t("SMTP host"),
            Self::Port => crate::i18n::t("Port"),
            Self::Tls => crate::i18n::t("TLS (starttls/implicit/none)"),
            Self::User => crate::i18n::t("Username"),
            Self::Password => crate::i18n::t("Password"),
            Self::From => crate::i18n::t("From address"),
            Self::To => crate::i18n::t("To addresses (comma separated)"),
            Self::Events => crate::i18n::t("Events (comma separated)"),
        }
    }
}

/// One label row plus its assignment count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelRow {
    pub label: ProtoLabel,
    pub torrent_count: u32,
    /// The daemon's resolved first save path for this label.
    pub download_path: String,
}

impl From<LabelEntry> for LabelRow {
    fn from(entry: LabelEntry) -> Self {
        Self {
            label: entry.label.unwrap_or_default(),
            torrent_count: entry.torrent_count,
            download_path: entry.download_path,
        }
    }
}

/// One editable field of the label editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LabelField {
    Name,
    Color,
    MovePath,
    DownloadRateLimit,
    UploadRateLimit,
    ConnectionsLimit,
    UploadSlotsLimit,
    MatchTrackers,
    MatchName,
}

impl LabelField {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Name => crate::i18n::t("Name"),
            Self::Color => crate::i18n::t("Colour"),
            Self::MovePath => crate::i18n::t("Move on complete"),
            Self::DownloadRateLimit => crate::i18n::t("Download limit (KiB/s)"),
            Self::UploadRateLimit => crate::i18n::t("Upload limit (KiB/s)"),
            Self::ConnectionsLimit => crate::i18n::t("Connections"),
            Self::UploadSlotsLimit => crate::i18n::t("Upload slots"),
            Self::MatchTrackers => crate::i18n::t("Match trackers"),
            Self::MatchName => crate::i18n::t("Match name regex"),
        }
    }
}

/// The editable view of one label definition.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LabelForm {
    pub name: String,
    pub color: String,
    pub move_completed_path: String,
    pub download_rate_limit: String,
    pub upload_rate_limit: String,
    pub connections_limit: String,
    pub upload_slots_limit: String,
    pub match_trackers: String,
    pub match_name: String,
}

impl LabelForm {
    /// Replaces one text field.
    pub fn set(&mut self, field: LabelField, text: String) {
        match field {
            LabelField::Name => self.name = text,
            LabelField::Color => self.color = text,
            LabelField::MovePath => self.move_completed_path = text,
            LabelField::DownloadRateLimit => self.download_rate_limit = text,
            LabelField::UploadRateLimit => self.upload_rate_limit = text,
            LabelField::ConnectionsLimit => self.connections_limit = text,
            LabelField::UploadSlotsLimit => self.upload_slots_limit = text,
            LabelField::MatchTrackers => self.match_trackers = text,
            LabelField::MatchName => self.match_name = text,
        }
    }

    /// Returns the text of one field.
    #[must_use]
    pub fn text(&self, field: LabelField) -> &str {
        match field {
            LabelField::Name => &self.name,
            LabelField::Color => &self.color,
            LabelField::MovePath => &self.move_completed_path,
            LabelField::DownloadRateLimit => &self.download_rate_limit,
            LabelField::UploadRateLimit => &self.upload_rate_limit,
            LabelField::ConnectionsLimit => &self.connections_limit,
            LabelField::UploadSlotsLimit => &self.upload_slots_limit,
            LabelField::MatchTrackers => &self.match_trackers,
            LabelField::MatchName => &self.match_name,
        }
    }

    #[must_use]
    pub fn from_label(label: &ProtoLabel) -> Self {
        let numbers = |value: u64| {
            if value == 0 {
                String::new()
            } else {
                value.to_string()
            }
        };
        let rates = |value: u64| {
            if value == 0 {
                String::new()
            } else {
                format_kib_rate(value)
            }
        };
        Self {
            name: label.name.clone(),
            color: label.color.clone(),
            move_completed_path: label.move_completed_path.clone(),
            download_rate_limit: rates(label.download_rate_limit),
            upload_rate_limit: rates(label.upload_rate_limit),
            connections_limit: numbers(u64::from(label.connections_limit)),
            upload_slots_limit: numbers(u64::from(label.upload_slots_limit)),
            match_trackers: label.match_trackers.join(", "),
            match_name: label.match_name.clone(),
        }
    }

    /// Converts the form into the RPC message, applying the same rules as the
    /// daemon so obvious mistakes are caught before the round-trip.
    pub fn to_label(&self) -> Result<ProtoLabel, String> {
        let name = self.name.trim().to_ascii_lowercase();
        if name.is_empty() || name.len() > 64 {
            return Err("Label name must be 1–64 characters".to_owned());
        }
        if !name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "._-".contains(character))
        {
            return Err("Label name may contain letters, digits, '.', '_' and '-'".to_owned());
        }
        let color = self.color.trim().to_owned();
        if !color.is_empty() {
            let hex = color.strip_prefix('#').unwrap_or("");
            if !(hex.len() == 6 || hex.len() == 8)
                || !hex.chars().all(|character| character.is_ascii_hexdigit())
            {
                return Err("Colour must be #RRGGBB or #RRGGBBAA".to_owned());
            }
        }
        let trackers: Vec<String> = self
            .match_trackers
            .split(',')
            .map(str::trim)
            .filter(|tracker| !tracker.is_empty())
            .map(str::to_owned)
            .collect();
        Ok(ProtoLabel {
            name,
            color,
            move_completed_path: self.move_completed_path.trim().to_owned(),
            download_rate_limit: parse_kib_rate(&self.download_rate_limit, "Download limit")?,
            upload_rate_limit: parse_kib_rate(&self.upload_rate_limit, "Upload limit")?,
            connections_limit: parse_number(
                &self.connections_limit,
                "Connections limit",
                u64::from(u32::MAX),
            )? as u32,
            upload_slots_limit: parse_number(
                &self.upload_slots_limit,
                "Upload slots limit",
                u64::from(u32::MAX),
            )? as u32,
            match_trackers: trackers,
            match_name: self.match_name.trim().to_owned(),
        })
    }
}

/// Numeric fields of the storage tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageField {
    MinFree,
    Margin,
    Poll,
}

impl StorageField {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::MinFree => crate::i18n::t("Minimum free (bytes)"),
            Self::Margin => crate::i18n::t("Recovery margin (bytes)"),
            Self::Poll => crate::i18n::t("Poll interval (s)"),
        }
    }
}

/// One editable storage zone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZoneRow {
    pub path: String,
    /// Label of a library zone; empty for a staging zone.
    pub label: String,
    pub staging: bool,
    pub enabled: bool,
}

impl ZoneRow {
    #[must_use]
    pub fn new() -> Self {
        Self {
            path: String::new(),
            label: String::new(),
            staging: false,
            enabled: true,
        }
    }

    /// Shorthand for the zone list.
    #[must_use]
    pub fn summary(&self) -> String {
        if self.staging {
            "staging".to_owned()
        } else if self.label.trim().is_empty() {
            "library".to_owned()
        } else {
            self.label.trim().to_owned()
        }
    }
}

impl Default for ZoneRow {
    fn default() -> Self {
        Self::new()
    }
}

/// `[diskguard]`: the zone list and the guard thresholds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageForm {
    pub enabled: bool,
    pub min_free: String,
    pub margin: String,
    pub poll_secs: String,
    /// `true` allows an add below the floor, `false` rejects it.
    pub on_low_notify: bool,
    /// Refuses an add whose payload plus the margin does not fit.
    pub require_space: bool,
    pub zones: Vec<ZoneRow>,
}

impl Default for StorageForm {
    fn default() -> Self {
        Self {
            enabled: false,
            min_free: "0".to_owned(),
            margin: "0".to_owned(),
            poll_secs: "30".to_owned(),
            on_low_notify: false,
            require_space: false,
            zones: Vec::new(),
        }
    }
}

impl StorageForm {
    /// Reads the `[diskguard]` table and its zones.
    pub fn from_toml(raw: &str) -> Result<Self, String> {
        let doc: DocumentMut = raw
            .parse()
            .map_err(|error| format!("invalid TOML: {error}"))?;
        let Some(item) = doc.get("diskguard") else {
            return Ok(Self::default());
        };
        let Item::Table(table) = item else {
            return Err("diskguard must be a table".to_owned());
        };
        let number = |key: &str, fallback: u64| {
            table
                .get(key)
                .and_then(Item::as_integer)
                .map_or_else(|| fallback.to_string(), |value| value.to_string())
        };
        let mut form = Self {
            enabled: table
                .get("enabled")
                .and_then(Item::as_bool)
                .unwrap_or(false),
            min_free: number("min_free_bytes", 0),
            margin: number("margin_bytes", 0),
            poll_secs: number("poll_secs", 30),
            on_low_notify: table
                .get("on_low")
                .and_then(Item::as_str)
                .is_some_and(|value| value == "notify"),
            require_space: table
                .get("require_space_for_torrent")
                .and_then(Item::as_bool)
                .unwrap_or(false),
            zones: Vec::new(),
        };
        if let Some(Item::ArrayOfTables(array)) = table.get("zone") {
            for entry in array.iter() {
                form.zones.push(ZoneRow {
                    path: entry
                        .get("path")
                        .and_then(Item::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    label: entry
                        .get("label")
                        .and_then(Item::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    staging: entry
                        .get("staging")
                        .and_then(Item::as_bool)
                        .unwrap_or(false),
                    enabled: entry.get("enabled").and_then(Item::as_bool).unwrap_or(true),
                });
            }
        }
        Ok(form)
    }

    /// Checks the thresholds and the zone roles before writing back.
    pub fn validate(&self) -> Result<(), String> {
        let poll = self.poll_secs.trim().parse::<u64>().unwrap_or(0);
        if !(1..=3_600).contains(&poll) {
            return Err("Storage poll must be between 1 and 3600 seconds".to_owned());
        }
        let mut paths = std::collections::BTreeSet::new();
        let mut labels = std::collections::BTreeSet::new();
        for (index, zone) in self.zones.iter().enumerate() {
            let path = zone.path.trim();
            if path.is_empty() {
                return Err(format!("Zone {}: path must not be empty", index + 1));
            }
            if !path.starts_with('/') {
                return Err(format!("Zone {}: path must be absolute", index + 1));
            }
            if !paths.insert(path.to_owned()) {
                return Err(format!("Zone {}: duplicate path {path}", index + 1));
            }
            if zone.staging {
                if !zone.label.trim().is_empty() {
                    return Err(format!("Zone {}: a staging zone has no label", index + 1));
                }
            } else {
                let label = zone.label.trim();
                if label.is_empty() {
                    return Err(format!("Zone {}: a library zone needs a label", index + 1));
                }
                if !labels.insert(label.to_lowercase()) {
                    return Err(format!(
                        "Zone {}: label {label} already has a library zone",
                        index + 1
                    ));
                }
            }
        }
        Ok(())
    }

    /// Writes `[diskguard]` and the zone array back.
    pub fn render_into(&self, doc: &mut DocumentMut) -> Result<(), String> {
        self.validate()?;
        let mut table = Table::new();
        table["enabled"] = value(self.enabled);
        table["min_free_bytes"] = value(
            self.min_free
                .trim()
                .parse::<i64>()
                .map_err(|_| "Storage minimum free must be a whole number".to_owned())?,
        );
        table["margin_bytes"] = value(
            self.margin
                .trim()
                .parse::<i64>()
                .map_err(|_| "Storage margin must be a whole number".to_owned())?,
        );
        table["poll_secs"] = value(
            self.poll_secs
                .trim()
                .parse::<i64>()
                .map_err(|_| "Storage poll must be a whole number".to_owned())?,
        );
        table["on_low"] = value(if self.on_low_notify {
            "notify"
        } else {
            "reject"
        });
        table["require_space_for_torrent"] = value(self.require_space);
        if !self.zones.is_empty() {
            let mut array = ArrayOfTables::new();
            for zone in &self.zones {
                let mut entry = Table::new();
                entry["path"] = value(zone.path.trim());
                if zone.staging {
                    entry["staging"] = value(true);
                } else {
                    entry["label"] = value(zone.label.trim());
                }
                if !zone.enabled {
                    entry["enabled"] = value(false);
                }
                array.push(entry);
            }
            table["zone"] = Item::ArrayOfTables(array);
        }
        doc["diskguard"] = Item::Table(table);
        Ok(())
    }

    /// Reads one numeric field.
    #[must_use]
    pub fn text(&self, field: StorageField) -> &str {
        match field {
            StorageField::MinFree => &self.min_free,
            StorageField::Margin => &self.margin,
            StorageField::Poll => &self.poll_secs,
        }
    }

    /// Writes one numeric field.
    pub fn set_text(&mut self, field: StorageField, text: String) {
        match field {
            StorageField::MinFree => self.min_free = text,
            StorageField::Margin => self.margin = text,
            StorageField::Poll => self.poll_secs = text,
        }
    }

    /// Adds an empty zone and returns its index.
    pub fn add_zone(&mut self) -> usize {
        self.zones.push(ZoneRow::new());
        self.zones.len() - 1
    }

    /// Removes one zone.
    pub fn remove_zone(&mut self, index: usize) {
        if index < self.zones.len() {
            self.zones.remove(index);
        }
    }
}

/// One zone as the daemon reported it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ZoneView {
    pub path: String,
    pub label: String,
    pub staging: bool,
    pub enabled: bool,
}

/// One filesystem as the daemon reported it (read-only in the form).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiskRow {
    pub mount: String,
    pub fs: String,
    pub free: u64,
    pub total: u64,
    pub torrents: u32,
    pub low: bool,
    pub zones: Vec<ZoneView>,
}

/// Everything the settings modal shows.
/// One configured user as the daemon reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserRow {
    pub name: String,
    pub role: String,
    pub has_token: bool,
    pub has_password: bool,
}

impl From<ferrent_protocol::v1::UserInfo> for UserRow {
    fn from(info: ferrent_protocol::v1::UserInfo) -> Self {
        Self {
            name: info.name,
            role: info.role,
            has_token: info.has_token,
            has_password: info.has_password,
        }
    }
}

/// The Users tab form field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserField {
    Name,
    Password,
}

/// The Users tab: a list and one form that acts on the typed name.
#[derive(Debug, Clone)]
pub struct UsersTab {
    pub rows: Vec<UserRow>,
    pub audit: Vec<crate::connection::AuditRow>,
    /// Name the form actions apply to; clicking a row fills it.
    pub name: String,
    pub password: String,
    /// "viewer", "operator" or "admin".
    pub role: String,
    /// The token of the last create/rotate, shown once.
    pub issued: String,
    pub message: String,
    pub error: Option<String>,
}

impl Default for UsersTab {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            audit: Vec::new(),
            name: String::new(),
            password: String::new(),
            // The same default as `ferrent-cli user add`.
            role: "viewer".to_owned(),
            issued: String::new(),
            message: String::new(),
            error: None,
        }
    }
}

impl UsersTab {
    /// The role buttons, weakest first.
    pub const ROLES: [&'static str; 3] = ["viewer", "operator", "admin"];

    pub fn apply_rows(&mut self, rows: Vec<UserRow>) {
        self.rows = rows;
    }

    /// The form is usable with a name; a password is only needed to add or
    /// change one.
    #[must_use]
    pub fn has_name(&self) -> bool {
        !self.name.trim().is_empty()
    }
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub tab: Tab,
    pub loading: bool,
    pub message: String,
    pub error: Option<String>,
    pub revision: u64,
    pub env_locked: Vec<String>,
    pub raw: String,
    pub baseline: ConfigForm,
    pub form: ConfigForm,
    pub autoadd: AutoAddForm,
    pub autoadd_baseline: AutoAddForm,
    pub autoadd_selected: Option<usize>,
    pub autoadd_status: Vec<AutoAddStatusRow>,
    pub hooks: HookForm,
    pub hooks_baseline: HookForm,
    pub scheduler: SchedulerForm,
    pub scheduler_baseline: SchedulerForm,
    pub notify: NotifyForm,
    pub notify_baseline: NotifyForm,
    pub notify_selected: Option<usize>,
    pub notify_telegram: Option<usize>,
    pub notify_status: Option<(u32, u32, u32, String)>,
    pub storage: StorageForm,
    pub storage_baseline: StorageForm,
    pub storage_disks: Vec<DiskRow>,
    pub zone_selected: Option<usize>,
    pub hooks_selected: Option<usize>,
    pub hook_runs: Vec<HookRunRow>,
    pub hook_pending: u32,
    pub labels: Vec<LabelRow>,
    pub label_selected: Option<String>,
    pub label_new: bool,
    pub label_form: LabelForm,
    pub label_baseline: LabelForm,
    pub confirming_delete: bool,
    /// RSS feeds as reported by the daemon (read-only here).
    pub rss_feeds: Vec<ferrent_protocol::v1::RssFeed>,
    pub rss: RssForm,
    pub rss_baseline: RssForm,
    pub rss_selected: Option<usize>,
    /// Last preview: the feed's item count and the classified items.
    pub rss_preview: Option<(u32, Vec<ferrent_protocol::v1::RssPreviewItem>)>,
    /// Signature of the feed state that produced the preview above.
    pub rss_preview_for: Option<String>,
    pub rss_preview_error: Option<String>,
    pub rss_preview_loading: bool,
    /// The feed editor fills the content area; the list has a back arrow.
    pub rss_editor_open: bool,
    /// The label editor fills the content area; the list has a back arrow.
    pub labels_editor_open: bool,
    /// The RSS rules page fills the content area (a step deeper than the feed).
    pub rss_rules_open: bool,
    /// The notification channel editor fills the content area.
    pub notify_editor_open: bool,
    /// The watch-directory editor fills the content area.
    pub autoadd_editor_open: bool,
    /// The hook editor fills the content area.
    pub hooks_editor_open: bool,
    pub users: UsersTab,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            tab: Tab::Connection,
            loading: false,
            message: String::new(),
            error: None,
            revision: 0,
            env_locked: Vec::new(),
            raw: String::new(),
            baseline: ConfigForm::default(),
            form: ConfigForm::default(),
            autoadd: AutoAddForm::default(),
            autoadd_baseline: AutoAddForm::default(),
            autoadd_selected: None,
            autoadd_status: Vec::new(),
            hooks: HookForm::default(),
            hooks_baseline: HookForm::default(),
            scheduler: SchedulerForm::default(),
            scheduler_baseline: SchedulerForm::default(),
            notify: NotifyForm::default(),
            notify_baseline: NotifyForm::default(),
            notify_selected: None,
            notify_telegram: None,
            notify_status: None,
            storage: StorageForm::default(),
            storage_baseline: StorageForm::default(),
            storage_disks: Vec::new(),
            zone_selected: None,
            hooks_selected: None,
            hook_runs: Vec::new(),
            hook_pending: 0,
            labels: Vec::new(),
            label_selected: None,
            label_new: false,
            label_form: LabelForm::default(),
            label_baseline: LabelForm::default(),
            confirming_delete: false,
            rss_feeds: Vec::new(),
            rss: RssForm::default(),
            rss_baseline: RssForm::default(),
            rss_selected: None,
            rss_preview: None,
            rss_preview_for: None,
            rss_preview_error: None,
            rss_preview_loading: false,
            rss_editor_open: false,
            rss_rules_open: false,
            labels_editor_open: false,
            notify_editor_open: false,
            autoadd_editor_open: false,
            hooks_editor_open: false,
            users: UsersTab::default(),
        }
    }
}

impl Settings {
    /// Replaces the loaded configuration snapshot and resets the form.
    pub fn apply_snapshot(
        &mut self,
        toml: &str,
        revision: u64,
        env_locked: Vec<String>,
    ) -> Result<(), String> {
        let form = ConfigForm::from_toml(toml)?;
        let autoadd = AutoAddForm::from_toml(toml)?;
        let hooks = HookForm::from_toml(toml)?;
        let scheduler = SchedulerForm::from_toml(toml)?;
        let notify = NotifyForm::from_toml(toml)?;
        let storage = StorageForm::from_toml(toml)?;
        let rss = RssForm::from_toml(toml)?;
        self.raw = toml.to_owned();
        self.revision = revision;
        self.env_locked = env_locked;
        self.baseline = form.clone();
        self.form = form;
        self.autoadd_baseline = autoadd.clone();
        self.autoadd = autoadd;
        self.autoadd_selected = None;
        self.hooks_baseline = hooks.clone();
        self.hooks = hooks;
        self.scheduler_baseline = scheduler.clone();
        self.scheduler = scheduler;
        self.notify_baseline = notify.clone();
        self.notify = notify;
        self.storage_baseline = storage.clone();
        self.storage = storage;
        self.rss_baseline = rss.clone();
        self.rss = rss;
        self.rss_selected = None;
        self.rss_preview = None;
        self.rss_preview_for = None;
        self.rss_preview_error = None;
        self.rss_preview_loading = false;
        self.zone_selected = None;
        self.notify_selected = None;
        self.notify_telegram = None;
        self.hooks_selected = None;
        Ok(())
    }

    #[must_use]
    pub fn dirty(&self) -> bool {
        self.form != self.baseline
    }

    /// Whether the given tab has unsaved edits.
    #[must_use]
    pub fn dirty_tab(&self, tab: Tab) -> bool {
        match tab {
            Tab::AutoAdd => self.autoadd != self.autoadd_baseline,
            Tab::Hooks => self.hooks != self.hooks_baseline,
            Tab::Scheduler => self.scheduler != self.scheduler_baseline,
            Tab::Notifications => self.notify != self.notify_baseline,
            Tab::Storage => self.storage != self.storage_baseline,
            Tab::Labels => self.label_dirty(),
            Tab::Connection | Tab::Session => self.dirty(),
            Tab::Rss => self.rss != self.rss_baseline,
            Tab::Users => false,
            Tab::Appearance => false,
        }
    }

    /// Renders the whole configuration document: the typed fields plus the
    /// watch directory table.
    pub fn render(&self) -> Result<String, String> {
        let mut doc: DocumentMut = self
            .form
            .render(&self.raw)?
            .parse()
            .map_err(|error| format!("invalid TOML: {error}"))?;
        self.autoadd.render_into(&mut doc)?;
        self.hooks.render_into(&mut doc)?;
        self.scheduler.render_into(&mut doc)?;
        self.notify.render_into(&mut doc)?;
        self.storage.render_into(&mut doc)?;
        self.rss.render_into(&mut doc)?;
        Ok(doc.to_string())
    }

    /// The selected RSS feed row.
    #[must_use]
    pub fn selected_rss(&self) -> Option<&RssRow> {
        let index = self.rss_selected?;
        self.rss.rows.get(index)
    }

    /// The selected RSS feed row, mutably.
    pub fn selected_rss_mut(&mut self) -> Option<&mut RssRow> {
        let index = self.rss_selected?;
        self.rss.rows.get_mut(index)
    }

    /// Adds an RSS feed row and selects it.
    pub fn add_rss(&mut self) {
        self.rss_selected = Some(self.rss.add());
    }

    /// Removes the selected RSS feed row.
    pub fn remove_rss(&mut self) {
        let Some(index) = self.rss_selected else {
            return;
        };
        self.rss.remove(index);
        self.rss_selected = if self.rss.rows.is_empty() {
            None
        } else {
            Some(index.min(self.rss.rows.len() - 1))
        };
    }

    /// The selected watch row.
    #[must_use]
    pub fn selected_watch(&self) -> Option<&WatchRow> {
        let index = self.autoadd_selected?;
        self.autoadd.rows.get(index)
    }

    /// The selected watch row, mutably.
    pub fn selected_watch_mut(&mut self) -> Option<&mut WatchRow> {
        let index = self.autoadd_selected?;
        self.autoadd.rows.get_mut(index)
    }

    /// The selected hook row.
    #[must_use]
    pub fn selected_hook(&self) -> Option<&HookRow> {
        let index = self.hooks_selected?;
        self.hooks.rows.get(index)
    }

    /// The selected hook row, mutably.
    pub fn selected_hook_mut(&mut self) -> Option<&mut HookRow> {
        let index = self.hooks_selected?;
        self.hooks.rows.get_mut(index)
    }

    /// Adds a hook row and selects it.
    pub fn add_hook(&mut self) {
        self.hooks_selected = Some(self.hooks.add());
    }

    /// Removes the selected hook row.
    pub fn remove_hook(&mut self) {
        let Some(index) = self.hooks_selected else {
            return;
        };
        self.hooks.remove(index);
        self.hooks_selected = if self.hooks.rows.is_empty() {
            None
        } else {
            Some(index.min(self.hooks.rows.len() - 1))
        };
    }

    /// Adds a watch row and selects it.
    pub fn add_watch(&mut self) {
        self.autoadd_selected = Some(self.autoadd.add());
    }

    /// Removes the selected watch row.
    pub fn remove_watch(&mut self) {
        let Some(index) = self.autoadd_selected else {
            return;
        };
        self.autoadd.remove(index);
        self.autoadd_selected = if self.autoadd.rows.is_empty() {
            None
        } else {
            Some(index.min(self.autoadd.rows.len() - 1))
        };
    }

    #[must_use]
    pub fn label_dirty(&self) -> bool {
        self.label_form != self.label_baseline
    }

    #[must_use]
    pub fn locked(&self, field: ConfigField) -> bool {
        let key = field.locked_key();
        !key.is_empty() && self.env_locked.iter().any(|locked| locked == key)
    }

    #[must_use]
    pub fn current_label(&self) -> Option<&LabelRow> {
        let selected = self.label_selected.as_deref()?;
        self.labels.iter().find(|row| row.label.name == selected)
    }

    /// Loads one label into the editor.
    pub fn select_label(&mut self, name: &str) {
        let Some(row) = self.labels.iter().find(|row| row.label.name == name) else {
            return;
        };
        self.label_selected = Some(row.label.name.clone());
        self.label_new = false;
        self.label_form = LabelForm::from_label(&row.label);
        self.label_baseline = self.label_form.clone();
        self.confirming_delete = false;
        self.error = None;
    }

    /// Clears the editor for a new label.
    pub fn new_label(&mut self) {
        self.label_selected = None;
        self.label_new = true;
        self.label_form = LabelForm::default();
        self.label_baseline = LabelForm::default();
        self.confirming_delete = false;
        self.error = None;
    }

    /// Replaces the label list, keeping the editor untouched.
    ///
    /// A selected label that disappeared (deleted on another client) resets the
    /// editor so the next Save cannot resurrect it by accident.
    pub fn set_rows(&mut self, rows: Vec<LabelRow>) {
        self.labels = rows;
        if let Some(selected) = self.label_selected.clone() {
            if !self.labels.iter().any(|row| row.label.name == selected) {
                self.label_selected = None;
                self.label_new = false;
                self.label_form = LabelForm::default();
                self.label_baseline = LabelForm::default();
                self.confirming_delete = false;
            }
        }
    }

    /// Inserts or replaces one row after a successful save.
    pub fn upsert_row(&mut self, label: ProtoLabel, torrent_count: u32) {
        let name = label.name.clone();
        match self.labels.iter_mut().find(|row| row.label.name == name) {
            Some(row) => {
                row.label = label.clone();
                row.torrent_count = torrent_count;
            }
            None => self.labels.push(LabelRow {
                label: label.clone(),
                torrent_count,
                download_path: String::new(),
            }),
        }
        self.labels
            .sort_by(|left, right| left.label.name.cmp(&right.label.name));
        self.label_selected = Some(name.clone());
        self.label_new = false;
        self.label_form = LabelForm::from_label(&label);
        self.label_baseline = self.label_form.clone();
        self.confirming_delete = false;
    }

    /// Drops one row after a successful delete.
    pub fn remove_row(&mut self, name: &str) {
        self.labels.retain(|row| row.label.name != name);
        if self.label_selected.as_deref() == Some(name) {
            self.label_selected = None;
            self.label_form = LabelForm::default();
            self.label_baseline = LabelForm::default();
        }
        self.confirming_delete = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_document_means_defaults() {
        let form = ConfigForm::from_toml("").expect("empty config parses");
        assert_eq!(form, ConfigForm::default());
        assert!(form.queue_enabled, "the daemon defaults the queue to on");
        assert!(!form.seed_mode);
        assert!(!form.add_paused, "adding paused is opt-in");
    }

    #[test]
    fn add_paused_survives_a_document_roundtrip() {
        let form = ConfigForm::from_toml("[session]\nadd_paused = true\n").expect("config");
        assert!(form.add_paused);
        let rendered = form.render("").expect("render");
        assert!(rendered.contains("add_paused = true"), "{rendered}");
        assert!(
            ConfigForm::from_toml(&rendered)
                .expect("reparse")
                .add_paused
        );
    }

    #[test]
    fn the_chat_lookup_needs_a_token() {
        assert!(find_telegram_chat("", "").is_err());
    }

    #[test]
    fn the_delivery_choice_maps_to_mode_and_interval() {
        assert_eq!(digest_choice("immediate", 0), "immediate");
        assert_eq!(digest_choice("digest", 900), "15");
        assert_eq!(digest_parts("15"), ("digest", 900));
        assert_eq!(digest_parts("immediate"), ("immediate", 0));
        assert_eq!(digest_parts("bogus"), ("immediate", 0));
    }

    #[test]
    fn smtp_fields_round_trip_and_keep_the_stored_password() {
        let form = NotifyForm {
            smtp_enabled: true,
            smtp_host: "smtp.example.org".to_owned(),
            smtp_port: "587".to_owned(),
            smtp_tls: "starttls".to_owned(),
            smtp_user: "user@example.org".to_owned(),
            smtp_password: "enc:sealed".to_owned(),
            smtp_from: "ferrent@example.org".to_owned(),
            smtp_to: "a@example.org, b@example.org".to_owned(),
            smtp_events: "finished, error".to_owned(),
            smtp_digest: "15".to_owned(),
            ..NotifyForm::default()
        };
        let mut doc = DocumentMut::new();
        form.render_into(&mut doc).expect("render");
        let rendered = doc.to_string();
        assert!(rendered.contains("[notify.smtp]"), "{rendered}");
        let parsed = NotifyForm::from_toml(&rendered).expect("reparse");
        assert!(parsed.smtp_enabled);
        assert_eq!(parsed.smtp_host, "smtp.example.org");
        assert_eq!(parsed.smtp_port, "587");
        assert_eq!(parsed.smtp_to, "a@example.org, b@example.org");
        // A sealed password comes back verbatim; the form never re-seals it.
        assert_eq!(parsed.smtp_password, "enc:sealed");
        assert_eq!(parsed.smtp_digest, "15", "digest survives the roundtrip");
        assert!(rendered.contains("mode = \"digest\""), "{rendered}");
        assert!(rendered.contains("digest_every_secs = 900"), "{rendered}");
    }

    #[test]
    fn a_telegram_digest_survives_the_roundtrip() {
        let form = NotifyForm {
            telegram: vec![TelegramRow {
                bot_token: "t".to_owned(),
                chat_id: "1".to_owned(),
                digest: "30".to_owned(),
                ..TelegramRow::default()
            }],
            ..NotifyForm::default()
        };
        let mut doc = DocumentMut::new();
        form.render_into(&mut doc).expect("render");
        let parsed = NotifyForm::from_toml(&doc.to_string()).expect("reparse");
        assert_eq!(parsed.telegram[0].digest, "30");
    }

    #[test]
    fn discovery_flags_round_trip_and_off_is_rendered() {
        let mut form = ConfigForm::default();
        assert!(form.network_flag(NetworkFlag::Dht));
        assert!(form.network_flag(NetworkFlag::Pex));
        assert!(form.network_flag(NetworkFlag::Lsd));

        form.set_network_flag(NetworkFlag::Dht, false);
        form.set_network_flag(NetworkFlag::Pex, false);
        let rendered = form.render("").expect("render");
        assert!(rendered.contains("dht = false"), "{rendered}");
        assert!(rendered.contains("pex = false"), "{rendered}");
        assert!(!rendered.contains("lsd = false"), "{rendered}");

        let parsed = ConfigForm::from_toml(&rendered).expect("reparse");
        assert!(!parsed.dht && !parsed.pex && parsed.lsd);
    }

    #[test]
    fn rate_limits_round_trip_in_kib() {
        assert_eq!(format_kib_rate(50_000), "48.828");
        assert_eq!(parse_kib_rate("48.828", "limit").expect("parse"), 50_000);
        assert_eq!(format_kib_rate(5_000), "4.883");
        assert_eq!(parse_kib_rate("4.883", "limit").expect("parse"), 5_000);
        assert_eq!(format_kib_rate(1_024), "1");
        assert_eq!(parse_kib_rate("1", "limit").expect("parse"), 1_024);
        assert_eq!(format_kib_rate(0), "0");
        assert_eq!(parse_kib_rate("", "limit").expect("parse"), 0);
        assert!(parse_kib_rate("fast", "limit").is_err());
        assert!(parse_kib_rate("-1", "limit").is_err());
    }

    #[test]
    fn scheduler_rate_limits_are_edited_in_kib() {
        let week = vec!["g".repeat(24); 7]
            .iter()
            .map(|row| format!("\"{row}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let raw = format!(
            "[session]\nactive_downloads = 10\nactive_seeds = 100\n\n[scheduler]\nenabled = true\ntimezone = \"UTC\"\ndownload_rate_limit = 50000\nupload_rate_limit = 5000\npause_seeding = true\nweek = [{week}]\n"
        );
        let form = SchedulerForm::from_toml(&raw).expect("scheduler");
        assert_eq!(form.download_rate_limit, "48.828");
        assert_eq!(form.upload_rate_limit, "4.883");

        let mut doc: DocumentMut = raw.parse().expect("toml");
        form.render_into(&mut doc).expect("render");
        let rendered = doc.to_string();
        assert!(
            rendered.contains("download_rate_limit = 50000"),
            "{rendered}"
        );
        assert!(rendered.contains("upload_rate_limit = 5000"), "{rendered}");
        assert!(rendered.contains("active_downloads = 10"), "{rendered}");
    }

    #[test]
    fn render_preserves_comments_and_untouched_keys() {
        let raw = "# keep me\ndata_dir = \"/srv/ferrent\"\n\n[session]\n# limits\nupload_rate_limit = 10\n";
        let mut form = ConfigForm::from_toml(raw).expect("config");
        form.upload_rate_limit = "2".to_owned();
        form.active_limit = "12".to_owned();
        let rendered = form.render(raw).expect("render");

        assert!(rendered.contains("# keep me"), "{rendered}");
        assert!(rendered.contains("# limits"), "{rendered}");
        assert!(
            rendered.contains("data_dir = \"/srv/ferrent\""),
            "{rendered}"
        );
        assert!(rendered.contains("upload_rate_limit = 2048"), "{rendered}");
        assert!(rendered.contains("active_limit = 12"), "{rendered}");

        let reloaded = ConfigForm::from_toml(&rendered).expect("reparse");
        assert_eq!(reloaded, form);
    }

    #[test]
    fn empty_text_removes_the_key() {
        let raw = "data_dir = \"/srv/ferrent\"\n";
        let mut form = ConfigForm::from_toml(raw).expect("config");
        form.data_dir.clear();
        let rendered = form.render(raw).expect("render");
        assert!(!rendered.contains("data_dir"), "{rendered}");
    }

    #[test]
    fn invalid_values_are_rejected_before_saving() {
        let mut form = ConfigForm {
            bind: "localhost".to_owned(),
            ..ConfigForm::default()
        };
        assert!(form.render("").is_err());
        form.bind = "127.0.0.1:0".to_owned();
        assert!(form.render("").is_err());
        form.bind = String::new();
        form.download_rate_limit = "fast".to_owned();
        assert!(form.render("").is_err());
        form.download_rate_limit = String::new();
        assert!(form.render("").is_ok());
    }

    #[test]
    fn env_locked_fields_are_reported() {
        let mut settings = Settings::default();
        settings
            .apply_snapshot("", 3, vec!["bind".to_owned(), "data_dir".to_owned()])
            .expect("snapshot");
        assert_eq!(settings.revision, 3);
        assert!(settings.locked(ConfigField::Bind));
        assert!(settings.locked(ConfigField::DataDir));
        assert!(!settings.locked(ConfigField::DownloadDir));
        assert!(!settings.locked(ConfigField::ActiveLimit));
        assert!(!settings.dirty());
    }

    #[test]
    fn label_form_round_trips_and_splits_trackers() {
        let form = LabelForm {
            name: " Movies ".to_owned(),
            color: "#112233".to_owned(),
            move_completed_path: "/mnt/media/movies".to_owned(),
            download_rate_limit: "1".to_owned(),
            upload_rate_limit: String::new(),
            connections_limit: "40".to_owned(),
            upload_slots_limit: "4".to_owned(),
            match_trackers: " tracker.example , other.example ".to_owned(),
            match_name: ".*\\.mkv".to_owned(),
        };
        let label = form.to_label().expect("valid label");
        assert_eq!(label.name, "movies");
        assert_eq!(
            label.match_trackers,
            vec!["tracker.example".to_owned(), "other.example".to_owned()]
        );
        assert_eq!(label.connections_limit, 40);
        assert_eq!(label.upload_slots_limit, 4);
        assert_eq!(label.download_rate_limit, 1024);
        assert_eq!(label.upload_rate_limit, 0);

        let back = LabelForm::from_label(&label);
        assert_eq!(back.match_trackers, "tracker.example, other.example");
        assert_eq!(back.connections_limit, "40");
        assert_eq!(back.upload_slots_limit, "4");
        assert_eq!(back.download_rate_limit, "1");
        assert!(back.upload_rate_limit.is_empty());
    }

    #[test]
    fn label_validation_matches_the_daemon() {
        let mut form = LabelForm::default();
        assert!(form.to_label().is_err(), "an empty name is invalid");

        form.name = "with space".to_owned();
        assert!(form.to_label().is_err());

        form.name = "movies".to_owned();
        form.color = "red".to_owned();
        assert!(form.to_label().is_err());

        form.color = "#a1b2c3".to_owned();
        assert!(form.to_label().is_ok());

        form.connections_limit = "-1".to_owned();
        assert!(form.to_label().is_err());
    }

    #[test]
    fn autoadd_rows_round_trip_through_the_document() {
        let raw = "# keep this comment\ndata_dir = \"/srv/ferrent\"\n\n[[autoadd]]\npath = \"/data/watch\"\nlabel = \"movies\"\non_success = \"move\"\nmove_to = \"/data/done\"\n\n[[autoadd]]\npath = \"/data/watch2\"\nenabled = false\nadd_paused = true\n";
        let form = ConfigForm::from_toml(raw).expect("config");
        let autoadd = AutoAddForm::from_toml(raw).expect("autoadd");
        assert_eq!(autoadd.rows.len(), 2);
        assert_eq!(autoadd.rows[0].label, "movies");
        assert_eq!(autoadd.rows[0].on_success, SuccessAction::Move);
        assert!(!autoadd.rows[1].enabled);
        assert!(autoadd.rows[1].add_paused);

        let mut settings = Settings {
            raw: raw.to_owned(),
            form,
            autoadd,
            ..Settings::default()
        };
        settings.autoadd.rows[0].label = "films".to_owned();
        settings.autoadd.rows[1].min_free_bytes = "1048576".to_owned();
        settings.autoadd.rows.push(WatchRow {
            path: "/data/watch3".to_owned(),
            enabled: true,
            on_success: SuccessAction::Keep,
            ..WatchRow::default()
        });
        let rendered = settings.render().expect("render");
        assert!(rendered.contains("# keep this comment"), "{rendered}");
        assert!(rendered.contains("label = \"films\""), "{rendered}");
        assert!(rendered.contains("path = \"/data/watch3\""), "{rendered}");
        assert_eq!(
            AutoAddForm::from_toml(&rendered).expect("reparse"),
            settings.autoadd
        );
    }

    #[test]
    fn rss_rows_round_trip_through_the_document() {
        let raw = "# keep this comment\n[rss]\nenabled = true\npoll_secs = 900\n\n[[rss.feed]]\nurl = \"https://example.org/a.xml\"\nlabel = \"movies\"\nfilter = \"2160p\"\n\n[[rss.feed]]\nurl = \"https://example.org/b.xml\"\nenabled = false\n";
        let mut settings = Settings {
            raw: raw.to_owned(),
            ..Settings::default()
        };
        settings
            .apply_snapshot(raw, 1, Vec::new())
            .expect("snapshot");
        assert_eq!(settings.rss.rows.len(), 2);
        assert!(settings.rss.enabled);
        assert_eq!(settings.rss.poll_secs, "900");
        assert!(!settings.rss.rows[1].enabled);
        assert_eq!(settings.rss.rows[0].filter, "2160p");

        settings.rss.rows[0].label = "films".to_owned();
        settings.rss.add();
        settings.rss.rows[2].url = "https://example.org/c.xml".to_owned();
        settings.rss.rows[0].links_are_torrents = true;
        settings.rss.rows[0].add_rule();
        settings.rss.rows[0].rules[0].filter = r"(?i)\[Film".to_owned();
        settings.rss.rows[0].rules[0].label = "filmek".to_owned();
        settings.rss.rows[0].add_rule();
        settings.rss.rows[0].rules[1].filter = r"(?i)\[Sorozat".to_owned();
        settings.rss.rows[0].rules[1].label = "sorozatok".to_owned();
        let rendered = settings.render().expect("render");
        assert!(rendered.contains("# keep this comment"), "{rendered}");
        assert!(rendered.contains("[[rss.feed]]"), "{rendered}");
        assert!(
            rendered.contains("url = \"https://example.org/c.xml\""),
            "{rendered}"
        );
        assert!(rendered.contains("links_are_torrents = true"), "{rendered}");
        assert!(rendered.contains("[[rss.feed.rule]]"), "{rendered}");
        assert!(
            rendered.contains(r"filter = '(?i)\[Film'")
                || rendered.contains(r#"filter = "(?i)\[Film""#),
            "{rendered}"
        );
        assert_eq!(
            RssForm::from_toml(&rendered).expect("reparse"),
            settings.rss
        );

        // Reordering changes the evaluation order and survives the rewrite.
        settings.rss.rows[0].move_rule(0, 1);
        assert_eq!(settings.rss.rows[0].rules[0].label, "sorozatok");
        let rendered = settings.render().expect("render");
        let reparsed = RssForm::from_toml(&rendered).expect("reparse");
        assert_eq!(reparsed.rows[0].rules[0].label, "sorozatok");
    }

    #[test]
    fn rss_rules_need_a_valid_regex() {
        let mut form = RssForm {
            enabled: true,
            ..RssForm::default()
        };
        form.add();
        form.rows[0].url = "https://example.org/feed.xml".to_owned();
        assert!(form.validate().is_ok());

        form.rows[0].add_rule();
        form.rows[0].rules[0].filter = "(".to_owned();
        let error = form.validate().expect_err("bad regex");
        assert!(
            error.contains("szabály") || error.contains("rule"),
            "{error}"
        );

        form.rows[0].rules[0].filter = r"(?i)\[Film".to_owned();
        assert!(form.validate().is_ok());
    }

    #[test]
    fn rss_enabled_needs_a_feed_and_valid_urls() {
        let mut form = RssForm {
            enabled: true,
            ..RssForm::default()
        };
        assert!(form.validate().is_err());

        form.add();
        form.rows[0].url = "ftp://example.org/feed".to_owned();
        assert!(form.validate().is_err());

        form.rows[0].url = "https://example.org/feed.xml".to_owned();
        assert!(form.validate().is_ok());

        form.poll_secs = "5".to_owned();
        assert!(form.validate().is_err());
        form.poll_secs = "300".to_owned();
        assert!(form.validate().is_ok());
    }

    #[test]
    fn hook_rows_round_trip_through_the_document() {
        let raw = "[[hook]]\nevent = \"finished\"\ncommand = \"/usr/local/bin/notify\"\ntimeout_secs = 5\n\n[[hook]]\nevent = \"added\"\ncommand = \"/bin/echo\"\nargs = [\"{id}\", \"{name}\"]\nshell = true\nenabled = false\n";
        let mut settings = Settings {
            raw: raw.to_owned(),
            ..Settings::default()
        };
        settings
            .apply_snapshot(raw, 1, Vec::new())
            .expect("snapshot");
        assert_eq!(settings.hooks.rows.len(), 2);
        assert_eq!(settings.hooks.rows[0].event, HookEvent::Finished);
        assert_eq!(settings.hooks.rows[0].timeout_secs, "5");
        assert_eq!(settings.hooks.rows[1].args, "{id} {name}");
        assert!(!settings.dirty_tab(Tab::Hooks));

        settings.hooks.rows[1].enabled = true;
        settings.hooks.rows[0].timeout_secs = "30".to_owned();
        assert!(settings.dirty_tab(Tab::Hooks));
        let rendered = settings.render().expect("render");
        assert!(rendered.contains("timeout_secs = 30"), "{rendered}");
        assert!(
            rendered.contains("args = [\"{id}\", \"{name}\"]"),
            "{rendered}"
        );
        assert_eq!(
            HookForm::from_toml(&rendered).expect("reparse"),
            settings.hooks
        );
    }

    #[test]
    fn hook_validation_reports_the_row() {
        let mut form = HookForm::default();
        form.add();
        assert!(form.validate().is_err(), "empty command");
        form.rows[0].command = "/bin/true".to_owned();
        assert!(form.validate().is_ok());
        form.rows[0].timeout_secs = "0".to_owned();
        assert!(form.validate().is_err());
        form.rows[0].timeout_secs = "nope".to_owned();
        assert!(form.validate().is_err());
        form.rows[0].timeout_secs = "60".to_owned();
        assert!(form.validate().is_ok());

        let mut settings = Settings::default();
        settings.add_hook();
        assert_eq!(settings.hooks_selected, Some(0));
        assert!(settings.dirty_tab(Tab::Hooks));
        settings.remove_hook();
        assert!(settings.hooks.rows.is_empty());
        assert!(!settings.dirty_tab(Tab::Hooks));
    }

    #[test]
    fn hook_run_summary_shows_the_outcome() {
        let run = HookRunRow {
            event: "finished".to_owned(),
            torrent_name: "movie".to_owned(),
            succeeded: true,
            duration_ms: 12,
            ..HookRunRow::default()
        };
        assert_eq!(run.summary(), "finished · movie · ok · 12 ms");
        let failed = HookRunRow {
            exit_code: 3,
            succeeded: false,
            ..run.clone()
        };
        assert_eq!(failed.summary(), "finished · movie · exit 3 · 12 ms");
        let timed_out = HookRunRow {
            timed_out: true,
            stderr: "killed".to_owned(),
            ..run
        };
        assert_eq!(timed_out.summary(), "finished · movie · timeout · 12 ms");
        assert_eq!(timed_out.detail(), Some("killed"));
    }

    #[test]
    fn autoadd_validation_reports_the_row() {
        let mut form = AutoAddForm::default();
        assert!(form.validate().is_ok(), "an empty table is valid");
        form.add();
        assert!(form.validate().is_err(), "empty path");
        form.rows[0].path = "/data/watch".to_owned();
        assert!(form.validate().is_ok());
        form.rows[0].on_success = SuccessAction::Move;
        assert!(form.validate().is_err(), "move without a destination");
        form.rows[0].move_to = "/data/watch".to_owned();
        assert!(form.validate().is_err(), "same destination");
        form.rows[0].move_to = "/data/done".to_owned();
        assert!(form.validate().is_ok());
        form.rows.push(WatchRow {
            path: "/data/watch".to_owned(),
            ..WatchRow::default()
        });
        assert!(form.validate().is_err(), "duplicate path");

        let mut settings = Settings::default();
        settings.add_watch();
        assert_eq!(settings.autoadd_selected, Some(0));
        assert!(settings.dirty_tab(Tab::AutoAdd));
        settings.remove_watch();
        assert!(settings.autoadd.rows.is_empty());
        assert_eq!(settings.autoadd_selected, None);
        assert!(!settings.dirty_tab(Tab::AutoAdd));
    }

    #[test]
    fn autoadd_status_summary_counts_the_runs() {
        let row = AutoAddStatusRow {
            added: 3,
            duplicates: 1,
            ..AutoAddStatusRow::default()
        };
        assert_eq!(row.summary(), "3 added · 1 duplicate");
        assert_eq!(AutoAddStatusRow::default().summary(), "idle");
    }

    #[test]
    fn notify_rows_round_trip_through_the_document() {
        let raw = "[notify]\nenabled = true\n\n[[notify.webhook]]\nurl = \"https://example.test/hook\"\nsecret = \"s3cret\"\nevents = [\"finished\", \"error\"]\ntimeout_ms = 2000\n";
        let mut settings = Settings {
            raw: raw.to_owned(),
            ..Settings::default()
        };
        settings
            .apply_snapshot(raw, 1, Vec::new())
            .expect("snapshot");
        assert_eq!(settings.notify.webhooks.len(), 1);
        assert_eq!(settings.notify.webhooks[0].events, "finished, error");
        assert_eq!(settings.notify.webhooks[0].secret, "s3cret");
        assert!(!settings.dirty_tab(Tab::Notifications));

        settings.notify.webhooks[0].enabled = false;
        assert!(settings.dirty_tab(Tab::Notifications));
        let rendered = settings.render().expect("render");
        assert_eq!(
            NotifyForm::from_toml(&rendered).expect("reparse"),
            settings.notify
        );
        assert!(
            rendered.contains("url = \"https://example.test/hook\""),
            "{rendered}"
        );
    }

    #[test]
    fn notify_validation_matches_the_daemon() {
        let mut form = NotifyForm::default();
        form.add();
        assert!(form.validate().is_err(), "empty URL");
        form.webhooks[0].url = "ftp://x/y".to_owned();
        assert!(form.validate().is_err());
        form.webhooks[0].url = "https://x/y".to_owned();
        assert!(form.validate().is_ok());
        form.webhooks[0].timeout_ms = "1".to_owned();
        assert!(form.validate().is_err());
        form.webhooks[0].timeout_ms = "5000".to_owned();
        form.webhooks[0].events = "nope".to_owned();
        assert!(form.validate().is_err());
        form.webhooks[0].events = "finished, error".to_owned();
        assert!(form.validate().is_ok());
        assert_eq!(form.webhooks[0].event_list(), vec!["finished", "error"]);
    }

    #[test]
    fn label_rows_follow_the_saved_definition() {
        let mut settings = Settings::default();
        settings.upsert_row(
            ProtoLabel {
                name: "movies".to_owned(),
                color: "#112233".to_owned(),
                ..ProtoLabel::default()
            },
            3,
        );
        let row = settings.current_label().expect("selected row");
        assert_eq!(row.torrent_count, 3);
        assert!(!settings.label_dirty());

        settings.label_form.color = "#445566".to_owned();
        assert!(settings.label_dirty());
        settings.select_label("movies");
        assert!(!settings.label_dirty(), "reselecting resets the baseline");

        settings.remove_row("movies");
        assert!(settings.current_label().is_none());
        assert!(settings.labels.is_empty());
    }
}

#[cfg(test)]
mod storage_tests {
    use super::*;

    const RAW: &str = r#"
download_dir = "/data/downloads"

[diskguard]
enabled = true
min_free_bytes = 1073741824
margin_bytes = 536870912
poll_secs = 30
on_low = "notify"
require_space_for_torrent = true

[[diskguard.zone]]
path = "/mnt/usbhdd2/Filmek"
label = "Filmek"

[[diskguard.zone]]
path = "/mnt/usbhdd2/_progress"
staging = true
"#;

    #[test]
    fn zones_and_thresholds_roundtrip() {
        let mut settings = Settings::default();
        settings
            .apply_snapshot(RAW, 1, Vec::new())
            .expect("snapshot");
        assert!(settings.storage.enabled);
        assert_eq!(settings.storage.min_free, "1073741824");
        assert_eq!(settings.storage.margin, "536870912");
        assert!(settings.storage.on_low_notify);
        assert!(settings.storage.require_space);
        assert_eq!(settings.storage.zones.len(), 2);
        assert!(settings.storage.zones[1].staging);

        let index = settings.storage.add_zone();
        settings.storage.zones[index].path = "/mnt/usbhdd3/for-seed".to_owned();
        settings.storage.zones[index].label = "seed".to_owned();
        let rendered = settings.render().expect("render");
        let reparsed = StorageForm::from_toml(&rendered).expect("reparse");
        assert_eq!(reparsed.zones.len(), 3);
        assert_eq!(reparsed.zones[2].label, "seed");
        assert!(reparsed.zones[2].enabled);
        assert_eq!(reparsed.poll_secs, "30");
        assert!(reparsed.require_space);
    }

    #[test]
    fn role_mistakes_are_rejected() {
        let mut settings = Settings::default();
        settings
            .apply_snapshot(RAW, 1, Vec::new())
            .expect("snapshot");

        settings.storage.zones[1].label = "Filmek".to_owned();
        let error = settings.render().expect_err("staging with a label");
        assert!(error.contains("staging"), "{error}");

        settings.storage.zones[1].label.clear();
        settings.storage.zones[0].label = "movie".to_owned();
        let index = settings.storage.add_zone();
        settings.storage.zones[index].path = "/mnt/usbhdd1/Filmek".to_owned();
        settings.storage.zones[index].label = "MOVIE".to_owned();
        let error = settings.render().expect_err("duplicate label");
        assert!(error.contains("already"), "{error}");

        settings.storage.zones[index].label = "other".to_owned();
        settings.storage.zones[index].path = "/mnt/usbhdd2/Filmek".to_owned();
        let error = settings.render().expect_err("duplicate path");
        assert!(error.contains("duplicate path"), "{error}");

        settings.storage.zones[index].path = "relative/Filmek".to_owned();
        let error = settings.render().expect_err("relative path");
        assert!(error.contains("absolute"), "{error}");

        settings.storage.zones[index].path = "/mnt/usbhdd1/Other".to_owned();
        settings.storage.poll_secs = "0".to_owned();
        let error = settings.render().expect_err("bad poll");
        assert!(error.contains("poll"), "{error}");
    }
}
