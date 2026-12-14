//! Ferrent GUI shell: server profiles, TLS pinning, virtualized torrent
//! table, server-side filtering/sorting, and optimistic actions.

// A release build opens a window, not a console: the CI artifact was a
// "PE32+ executable (console)" until this. Debug keeps the console for panics.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::Write as _;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use ferrent_gui::actions::{self, TorrentAction};
use ferrent_gui::config::{
    GuiConfig, PinDecision, ServerProfile, TablePrefs, WindowState, parse_hex,
};
use ferrent_gui::connection::{self, ListQuery, Page, ServerConfig, ServerStatus};
use ferrent_gui::i18n;
use ferrent_gui::icons::{self, glyph};
use ferrent_gui::import;
use ferrent_gui::instance;
use ferrent_gui::scan;
use ferrent_gui::search::{self, Hit, SearchState};
use ferrent_gui::settings::{
    self, ConfigField, DigestField, DiskRow, HookEvent, HookField, LabelField, RssField,
    SchedulerLevel, Settings, StorageField, SuccessAction, Tab, UserField, WatchField,
    WebhookField,
};
use ferrent_gui::table::{
    self, Column, ContextMenu, MenuAction, ROW_HEIGHT, Table, TableMessage, VISIBLE_ROWS,
};
use ferrent_gui::theme;
use ferrent_gui::tracker;
use ferrent_gui::update;
use ferrent_protocol::client::AuthClient;
/// The import preview tuple: torrents, labels, warnings, present count.
type ImportPreviewData = (
    Vec<ferrent_protocol::v1::ImportTorrentEntry>,
    Vec<String>,
    Vec<String>,
    u32,
);

use ferrent_protocol::v1::{
    EventEntry as ProtoEvent, Label as ProtoLabel, PreviewRssFeedRequest, RssRule, SortField,
    Torrent, TorrentFile, TorrentPeer, TorrentState, TorrentTracker,
};
use iced::keyboard::key::Named;
use iced::keyboard::{Key, Modifiers};
use iced::widget::{
    Column as WidgetColumn, Row as WidgetRow, button, checkbox, column, container,
    horizontal_space, mouse_area, pick_list, row, scrollable, text, text_input, tooltip,
    vertical_space,
};
use iced::{Color, Element, Length, Point, Size, Subscription, Task, mouse};

#[derive(Debug, Clone)]
struct Fields {
    name: String,
    server: String,
    ca: String,
    token: String,
}

impl Default for Fields {
    fn default() -> Self {
        Self {
            name: "local".to_owned(),
            server: "https://127.0.0.1:50051".to_owned(),
            ca: "./ferrent-data/tls-cert.pem".to_owned(),
            token: String::new(),
        }
    }
}

impl Fields {
    /// The Add-server form starts empty: the active profile's values would
    /// read as a pre-filled suggestion and hide that a new name is needed.
    fn blank() -> Self {
        Self {
            name: String::new(),
            server: String::new(),
            ca: String::new(),
            token: String::new(),
        }
    }

    fn from_profile(profile: &ServerProfile) -> Self {
        Self {
            name: profile.name.clone(),
            server: profile.server.clone(),
            ca: profile.ca.display().to_string(),
            token: profile.token.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Field {
    Name,
    Server,
    Ca,
    Token,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectionState {
    Idle,
    Connecting,
    Connected,
    Reconnecting,
    /// No client; the status bar must not show the last poll's numbers.
    Offline,
}

/// One Users tab button; the form's name decides the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UserAction {
    Add,
    Password,
    Role,
    Token,
    Delete,
}

/// The main content area: the torrent table or the import page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum View {
    #[default]
    Torrents,
    Import,
}

struct PendingPin {
    config: ServerConfig,
    fingerprint: String,
    profile_name: String,
    expected: Option<String>,
}

/// The Add page's LAN search: one sweep at a time, results kept until the
/// next sweep so the user can compare them.
#[derive(Default)]
struct ScanState {
    running: bool,
    hits: Vec<scan::Hit>,
    message: String,
}

#[derive(Clone)]
struct ClientHandle(AuthClient);

impl fmt::Debug for ClientHandle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ClientHandle")
    }
}

#[derive(Debug, Clone)]
struct ActionUndo {
    page: Page,
    page_offset: Option<usize>,
    scroll: f32,
    selected: BTreeSet<u64>,
    selected_torrents: BTreeMap<u64, Torrent>,
    active: Option<u64>,
}

#[derive(Debug, Clone)]
struct ServerRow {
    name: String,
    server: String,
    status: Option<ServerStatus>,
    error: Option<String>,
}

#[derive(Debug, Clone)]
enum Message {
    Field(Field, String),
    TrustFingerprint,
    CancelFingerprint,
    Connected(u64, Result<ClientHandle, String>),
    Poll(u64),
    StatusPolled(Result<ServerStatus, String>),
    SelectCategory(Option<i32>),
    SelectTab(DetailsTab),
    Resized(f32, f32),
    /// The window moved; persisted after a short pause.
    WindowMoved(Point),
    /// Debounced window-geometry save.
    SaveWindow(u64),
    DetailsLoaded(Box<DetailsPayload>),
    DetailsFailed(String),
    CycleFilePriority(usize),
    RenameFilesLoaded(Result<Vec<TorrentFile>, String>),
    RenameFilePicked(usize),
    RenameValueChanged(String),
    RenameConfirmed,
    RenameTorrentValueChanged(String),
    RenameTorrentConfirmed,
    RenameTorrentFinished(Result<String, String>),
    RenameFinished(Result<Vec<TorrentFile>, String>),
    RecheckFinished(Result<(), String>),
    /// Fetch the stored .torrent of one torrent and save it via a dialog.
    SaveTorrent(u64),
    TorrentSaved(Result<Option<std::path::PathBuf>, String>),
    FlagFinished(Result<(), String>),
    TrackerDraftChanged(String),
    TrackerAdded,
    TrackerRemoved(String),
    WebSeedDraftChanged(String),
    WebSeedAdded,
    WebSeedRemoved(String),
    WebSeedsLoaded(Result<Vec<String>, String>),
    WebSeedsSaved(Result<Vec<String>, String>),
    TrackersEdited(Result<(), String>),
    /// Ask every tracker of the active torrent to announce now.
    TrackersAnnounce,
    TrackersAnnounced(Result<(), String>),
    /// Run the daemon's incoming-port self-test.
    SettingsTestPort,
    SettingsPortTested(Result<connection::PortTest, String>),
    StatsLoaded(Result<connection::StatsSnapshot, String>),
    EventsLoaded(Result<Vec<ProtoEvent>, String>),
    PageLoaded {
        request: u64,
        offset: usize,
        result: Result<Page, String>,
    },
    /// Ctrl+A only reaches the loaded page; select every matching torrent.
    SelectAllTorrents,
    AllTorrentsLoaded(Result<Page, String>),
    Reconnect(u64),
    FilterChanged(String),
    FilterSettled(u64),
    Table(TableMessage),
    /// The status bar's clock: open Settings on the scheduler grid.
    OpenScheduler,
    /// The status bar's port badge: open Settings on the connection tab.
    OpenConnection,
    /// One entry of the floating row menu was chosen.
    MenuPick(MenuAction),
    Refresh,
    Action(TorrentAction),
    ActionFinished {
        undo: Box<ActionUndo>,
        action: TorrentAction,
        errors: Vec<String>,
    },
    AddSavePathChanged(String),
    AddCreateFolder,
    AddCreateFolderPicked(Option<std::path::PathBuf>),
    AddCreated {
        name: String,
        result: Result<(Vec<u8>, String), String>,
    },
    AddNameChanged(String),
    /// The Add dialog's source field: a `.torrent` path or a magnet link.
    AddPathChanged(String),
    AddConfirmed,
    PickTorrent,
    TorrentPicked(Option<PathBuf>),
    OpenRemove,
    RemoveConfirmed,
    ToggleRemoveFiles(bool),
    QueueMove(bool),
    QueueMoved(Vec<String>),
    ToggleSearch,
    TorrentAdded(Result<u64, String>),
    FileDropped(PathBuf),
    /// Positional arguments another GUI process handed over (it exited).
    InstancePaths(Vec<PathBuf>),
    /// A piece map arrived for one torrent.
    PiecesLoaded(u64, Result<connection::Pieces, String>),
    /// The website's published release, when the check succeeded.
    VersionChecked(Option<update::Release>),
    /// Install the published release (AppImage in place, deb through polkit).
    InstallUpdate,
    UpdateInstalled(Result<update::Installed, String>),
    OpenServers,
    OpenSettings,
    OpenStorage,
    SettingsTab(Tab),
    ThemeChosen(String),
    AccentChosen(String),
    LanguageChosen(String),
    RssLoaded(Result<Vec<ferrent_protocol::v1::RssFeed>, String>),
    SettingsField(ConfigField, String),
    SettingsSeedMode(bool),
    SettingsAddPaused(bool),
    SettingsNetworkFlag(settings::NetworkFlag, bool),
    SettingsRefreshBlocklist,
    BlocklistRefreshed(Result<u32, String>),
    SettingsQueueEnabled(bool),
    SettingsReload,
    SettingsSave,
    SettingsLoaded {
        request: u64,
        config: Result<connection::ConfigSnapshot, String>,
        labels: Result<Vec<settings::LabelRow>, String>,
        auto_add: Result<Vec<settings::AutoAddStatusRow>, String>,
        hooks: Result<connection::HookStatus, String>,
        users: Result<Vec<settings::UserRow>, String>,
    },
    SettingsSaved {
        request: u64,
        toml: String,
        result: Result<u64, String>,
    },
    LabelSelected(String),
    /// Return from the label editor to the list.
    LabelEditorClose,
    LabelNew,
    LabelField(LabelField, String),
    LabelSave,
    LabelSaved {
        count: u32,
        result: Result<ProtoLabel, String>,
    },
    LabelDeleteRequested,
    LabelDeleteCancelled,
    LabelDeleteConfirmed,
    LabelDeleted {
        name: String,
        result: Result<u32, String>,
    },
    LabelsLoaded(Result<Vec<settings::LabelRow>, String>),
    UserPicked(String),
    UserField(settings::UserField, String),
    UserRole(String),
    UserAdd,
    UserSetPassword,
    UserSetRole,
    UserRotateToken,
    UserDelete,
    UsersLoaded(Result<Vec<settings::UserRow>, String>),
    AuditLoaded(Result<Vec<connection::AuditRow>, String>),
    UserActionDone(Result<Option<String>, String>),
    AutoAddSelected(usize),
    AutoAddEditorClose,
    AutoAddAdd,
    AutoAddRemove,
    AutoAddField(WatchField, String),
    AutoAddEnabled(bool),
    AutoAddPaused(bool),
    AutoAddAction(SuccessAction),
    AutoAddScanNow,
    AutoAddStatusLoaded(Result<Vec<settings::AutoAddStatusRow>, String>),
    AutoAddScanned(Result<connection::ScanTotals, String>),
    RssSelected(usize),
    /// Return from the feed editor to the list.
    RssEditorClose,
    RssAdd,
    RssRemove,
    RssField(RssField, String),
    RssFeedEnabled(bool),
    RssLinksAreTorrents(bool),
    RssPoll(String),
    RssWatcherEnabled(bool),
    RssRulesOpen,
    RssRulesClose,
    RssRuleAdd,
    RssRuleRemove(usize),
    RssRuleMove(usize, i32),
    RssRuleFilter(usize, String),
    RssRuleLabel(usize, String),
    RssPreview,
    RssPreviewed(Result<(u32, Vec<ferrent_protocol::v1::RssPreviewItem>), String>),
    ShowView(View),
    ImportStateDir(String),
    ImportConfigDir(String),
    ImportNameFilter(String),
    ImportTrackerFilter(String),
    ImportPathFilter(Option<String>),
    ImportLabelFilter(Option<String>),
    ImportOnlyMissing(bool),
    ImportToggle(String),
    ImportSelectFiltered,
    ImportClearSelection,
    ImportOffset(usize),
    ImportPreview,
    /// Create the source's declared labels without adding torrents.
    ImportLabels,
    ImportPreviewed(Result<ImportPreviewData, String>),
    ImportRun,
    Imported(Result<ferrent_protocol::v1::ImportStateResponse, String>),
    HooksSelected(usize),
    HooksEditorClose,
    HooksAdd,
    HooksRemove,
    HooksField(HookField, String),
    HooksEvent(HookEvent),
    HooksShell(bool),
    HooksEnabled(bool),
    HooksRefresh,
    HooksStatusLoaded(Result<connection::HookStatus, String>),
    SchedulerEnabled(bool),
    SchedulerPauseSeeding(bool),
    SchedulerField(SchedulerField, String),
    SchedulerCell(usize, usize),
    NotifySelected(usize),
    NotifyEditorClose,
    NotifyAdd,
    NotifyRemove,
    NotifyField(WebhookField, String),
    NotifyEnabled(bool),
    NotifySmtpEnabled(bool),
    NotifySmtpField(settings::SmtpField, String),
    NotifyDigest(settings::DigestChoice),
    NotifyTelegramFindChat,
    NotifyTelegramChatFound(Result<String, String>),
    NotifySmtpDigest(settings::DigestChoice),
    NotifyWebhookEnabled(bool),
    NotifyTest,
    NotifyTested(Result<u32, String>),
    NotifyStatusLoaded(Result<connection::NotifyStatus, String>),
    DisksLoaded(Result<connection::StorageReply, String>),
    AddLabelChanged(String),
    StorageEnabled(bool),
    StorageOnLow(bool),
    StorageRequireSpace(bool),
    StorageNumber(StorageField, String),
    ZonePath(usize, String),
    ZoneLabel(usize, String),
    ZoneStaging(usize, bool),
    ZoneEnabled(usize, bool),
    ZoneAdd,
    ZoneRemove(usize),
    NotifyTelegramSelected(usize),
    NotifyTelegramAdd,
    NotifyTelegramRemove,
    NotifyTelegramField(settings::TelegramField, String),
    NotifyTelegramEnabled(bool),
    DigestChanged(settings::DigestField, String),
    SelectLabelFilter(String),
    ChooseLabel(Option<String>),
    LabelsAssigned(Result<usize, String>),
    CloseModal,
    ModalDragStart,
    CursorMoved(Point),
    ModalDragEnd,
    ModalBackdrop,
    ServerStatus(String, Result<ServerStatus, String>),
    SelectServer(usize),
    ConnectServer(String),
    DeleteServer(String),
    ServerDeleteConfirmed,
    ServerDeleteCancel,
    OpenActiveServer,
    ServerEditorBack,
    NewServer,
    ServerSave,
    TestServer,
    ScanStart,
    ScanDone(Result<Vec<scan::Hit>, String>),
    ScanUse(usize),
    ServerTested {
        profile: ServerProfile,
        fingerprint: String,
        result: Result<ServerStatus, String>,
    },
    OpenIndexerSearch,
    ClearDeadDeliveries,
    DeadDeliveriesCleared(Result<u32, String>),
    SearchQuery(String),
    SearchSubmit,
    SearchDone(Result<(Vec<Hit>, Vec<String>), String>),
    SearchAdd(usize),
    SearchAdded {
        index: usize,
        result: Result<u64, String>,
    },
    KeyPressed(Key, Modifiers),
    KeyReleased(Key, Modifiers),
    ToggleSidebar,
    Frame(Instant),
}

#[derive(Debug, Clone)]
enum DetailsPayload {
    Files(Vec<TorrentFile>),
    Peers(Vec<TorrentPeer>),
    Trackers(Vec<TorrentTracker>),
    Pieces(connection::Pieces),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum DetailsTab {
    #[default]
    General,
    Files,
    Peers,
    Trackers,
    Stats,
    Pieces,
    Activity,
}

impl DetailsTab {
    fn label(self) -> &'static str {
        match self {
            Self::General => i18n::t("General"),
            Self::Files => i18n::t("Files"),
            Self::Peers => i18n::t("Peers"),
            Self::Trackers => i18n::t("Trackers"),
            Self::Stats => i18n::t("Stats"),
            Self::Pieces => i18n::t("Pieces"),
            Self::Activity => i18n::t("Activity"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flag {
    Sequential,
    SuperSeeding,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Modal {
    Servers,
    DeleteServer,
    Settings,
    AddTorrent,
    Remove,
    SetLabel,
    Rename,
    RenameTorrent,
    Search,
}

impl Modal {
    fn title(self) -> &'static str {
        match self {
            Self::Servers => i18n::t("Servers"),
            Self::DeleteServer => i18n::t("Delete server"),
            Self::Settings => i18n::t("Settings"),
            Self::AddTorrent => i18n::t("Add torrent"),
            Self::Remove => i18n::t("Remove torrents"),
            Self::SetLabel => i18n::t("Set label"),
            Self::Rename => i18n::t("Rename file"),
            Self::RenameTorrent => i18n::t("Rename torrent"),
            Self::Search => i18n::t("Search torrents"),
        }
    }

    fn size(self) -> (f32, f32) {
        match self {
            Self::Servers => (880.0, 620.0),
            Self::DeleteServer => (460.0, 230.0),
            Self::Settings => (settings::MODAL_WIDTH, settings::MODAL_HEIGHT),
            Self::AddTorrent => (620.0, 470.0),
            Self::Remove => (480.0, 260.0),
            Self::SetLabel => (420.0, 420.0),
            Self::Rename => (560.0, 480.0),
            Self::RenameTorrent => (460.0, 190.0),
            Self::Search => (760.0, 620.0),
        }
    }
}

struct App {
    config: GuiConfig,
    config_path: PathBuf,
    fields: Fields,
    client: Option<AuthClient>,
    status: String,
    /// Transient action feedback shown in the status bar ahead of the page
    /// counter, which every poll overwrites.
    notice: Option<(String, Instant)>,
    state: ConnectionState,
    view: View,
    import: import::ImportState,
    search: SearchState,
    pending: Option<PendingPin>,
    generation: u64,
    last_config: Option<ServerConfig>,
    retrying: bool,

    filter: String,
    filter_id: text_input::Id,
    filter_settle: u64,
    label_filter: String,
    sort: SortField,
    descending: bool,
    page: Page,
    page_offset: Option<usize>,
    page_request: u64,
    page_in_flight: bool,
    scroll: f32,
    hscroll: f32,
    selected: BTreeSet<u64>,
    selected_torrents: BTreeMap<u64, Torrent>,
    active: Option<u64>,
    context: Option<ContextMenu>,
    columns: table::ColumnLayout,
    column_menu: Option<Point>,
    /// (column, grab x, width when the drag started)
    column_resize: Option<(table::Column, f32, f32)>,
    pending_select: Option<usize>,

    add_path: String,
    add_save_path: String,
    add_name: String,
    add_label: String,
    disks: Vec<DiskRow>,
    /// Where an add lands without an explicit path or a label zone.
    daemon_download_dir: String,
    /// Placeholder of the add dialog's save path: the resolved target.
    add_hint: String,
    add_in_flight: bool,
    action_in_flight: bool,
    sidebar_collapsed: bool,
    search_visible: bool,
    remove_delete_files: bool,

    modal: Option<Modal>,
    modal_offset: (f32, f32),
    modal_drag: Option<(Point, (f32, f32))>,
    cursor: Point,
    settings: Settings,
    settings_request: u64,
    server_rows: Vec<ServerRow>,
    /// The Servers modal shows the profile editor instead of the list.
    server_editor: bool,
    /// The open editor creates a profile (Save inserts; no Delete).
    server_editor_new: bool,
    /// Profile awaiting the delete confirmation.
    server_delete: Option<String>,
    /// Server URL and fingerprint of the last successful Test, so Save can
    /// pin it without a second handshake.
    server_test_fingerprint: Option<(String, String)>,
    /// LAN search on the Add page.
    scan: ScanState,
    server_testing: bool,
    server_message: String,
    server_status: Option<ServerStatus>,
    poll_tick: u32,
    state_filter: Option<i32>,
    details_tab: DetailsTab,
    window_width: f32,
    /// Generation guard for the debounced geometry save.
    window_save: u64,
    window_height: f32,
    details_for: Option<u64>,
    details_payload: Option<DetailsPayload>,
    details_error: Option<String>,
    rename_for: Option<u64>,
    rename_files: Option<Vec<TorrentFile>>,
    rename_index: Option<usize>,
    rename_value: String,
    rename_error: Option<String>,
    rename_in_flight: bool,
    rename_torrent_for: Option<u64>,
    rename_torrent_value: String,
    rename_torrent_error: Option<String>,
    rename_torrent_in_flight: bool,
    tracker_draft: String,
    webseed_draft: String,
    web_seeds: Vec<String>,
    stats: Option<connection::StatsSnapshot>,
    /// Result of the last incoming-port self-test, shown on the connection tab.
    port_test: Option<connection::PortTest>,
    /// The website's published release when it is newer than this binary.
    update: Option<update::Release>,
    /// What the opt-in install is doing right now.
    update_state: UpdateState,
    /// Download/upload pairs from the last five minutes, one per poll.
    rate_history: std::collections::VecDeque<(f32, f32)>,
    /// Durable runtime events of the selected torrent (Activity tab).
    events: Vec<ProtoEvent>,

    modifiers: Modifiers,
    measure: bool,
    measure_started: Option<Instant>,
    measure_finished: bool,
    frames: u64,
}

impl Default for App {
    fn default() -> Self {
        let config_path = GuiConfig::default_path();
        let (config, mut status) = match GuiConfig::load(&config_path) {
            Ok(config) => (config, "Not connected".to_owned()),
            Err(error) => (GuiConfig::default(), format!("Config error: {error}")),
        };
        theme::install(config.palette());
        i18n::install(config.language());
        let selected = if config.profiles.is_empty() {
            None
        } else {
            Some(
                config
                    .profiles
                    .iter()
                    .position(|profile| config.active.as_deref() == Some(profile.name.as_str()))
                    .unwrap_or(0),
            )
        };
        let fields = selected
            .and_then(|index| config.profiles.get(index))
            .map(Fields::from_profile)
            .unwrap_or_default();
        if selected.is_none() && status == "Not connected" {
            status = "No profiles yet; add one in Servers".to_owned();
        }

        let mut columns = table::ColumnLayout::new();
        if let Some(prefs) = &config.table {
            columns.restore(&prefs.hidden, &prefs.widths);
        }

        let mut app = Self {
            config,
            config_path,
            fields,
            client: None,
            status,
            notice: None,
            state: ConnectionState::Idle,
            view: View::Torrents,
            import: import::ImportState::new(),
            search: SearchState::default(),
            pending: None,
            generation: 0,
            last_config: None,
            retrying: false,
            filter: String::new(),
            filter_id: text_input::Id::new("filter"),
            filter_settle: 0,
            label_filter: String::new(),
            sort: SortField::Queue,
            descending: false,
            page: Page::default(),
            page_offset: None,
            page_request: 0,
            page_in_flight: false,
            scroll: 0.0,
            hscroll: 0.0,
            selected: BTreeSet::new(),
            selected_torrents: BTreeMap::new(),
            active: None,
            context: None,
            columns,
            column_menu: None,
            column_resize: None,
            pending_select: None,
            add_path: String::new(),
            add_save_path: String::new(),
            add_name: String::new(),
            add_label: String::new(),
            disks: Vec::new(),
            daemon_download_dir: String::new(),
            add_hint: i18n::t("Save path (daemon default)").to_owned(),
            add_in_flight: false,
            action_in_flight: false,
            sidebar_collapsed: false,
            search_visible: false,
            remove_delete_files: false,
            modal: None,
            modal_offset: (0.0, 0.0),
            modal_drag: None,
            cursor: Point::ORIGIN,
            settings: Settings::default(),
            settings_request: 0,
            server_rows: Vec::new(),
            server_editor: false,
            server_editor_new: false,
            server_delete: None,
            server_test_fingerprint: None,
            scan: ScanState::default(),
            server_testing: false,
            server_message: String::new(),
            server_status: None,
            poll_tick: 0,
            state_filter: None,
            details_tab: DetailsTab::General,
            window_width: 1440.0,
            window_save: 0,
            window_height: 900.0,
            details_for: None,
            details_payload: None,
            details_error: None,
            rename_for: None,
            rename_files: None,
            rename_index: None,
            rename_value: String::new(),
            rename_error: None,
            rename_in_flight: false,
            rename_torrent_for: None,
            rename_torrent_value: String::new(),
            rename_torrent_error: None,
            rename_torrent_in_flight: false,
            tracker_draft: String::new(),
            webseed_draft: String::new(),
            web_seeds: Vec::new(),
            stats: None,
            port_test: None,
            update: None,
            update_state: UpdateState::Idle,
            rate_history: std::collections::VecDeque::new(),
            events: Vec::new(),
            modifiers: Modifiers::empty(),
            measure: std::env::args().any(|arg| arg == "--measure" || arg == "--auto"),
            measure_started: None,
            measure_finished: false,
            frames: 0,
        };
        // A .torrent or a magnet handed over by the desktop (double-click,
        // "Open with") arrives as the first positional argument: open the Add
        // modal with it. It only prepares the form; the daemon still needs to
        // be connected.
        if let Some(arg) = std::env::args_os()
            .skip(1)
            .find_map(|arg| torrent_arg(&arg.to_string_lossy()))
        {
            match arg {
                TorrentArg::Path(path) => app.prepare_add(path),
                TorrentArg::Magnet(uri) => app.prepare_add_magnet(uri),
            }
        }
        app
    }
}

impl App {
    fn subscription(&self) -> Subscription<Message> {
        let mut subscriptions = vec![
            iced::keyboard::on_key_press(|key, modifiers| {
                Some(Message::KeyPressed(key, modifiers))
            }),
            iced::keyboard::on_key_release(|key, modifiers| {
                Some(Message::KeyReleased(key, modifiers))
            }),
            iced::event::listen_with(|event, _status, _window| match event {
                iced::Event::Window(iced::window::Event::FileDropped(path)) => {
                    Some(Message::FileDropped(path))
                }
                _ => None,
            }),
        ];
        subscriptions.push(
            iced::window::resize_events()
                .map(|(_id, size)| Message::Resized(size.width, size.height)),
        );
        subscriptions.push(iced::event::listen_with(
            |event, _status, _window| match event {
                iced::Event::Window(iced::window::Event::Moved(point)) => {
                    Some(Message::WindowMoved(point))
                }
                _ => None,
            },
        ));
        subscriptions.push(Subscription::run(instance::stream).map(Message::InstancePaths));
        subscriptions.push(iced::event::listen_with(
            |event, _status, _window| match event {
                iced::Event::Mouse(mouse::Event::CursorMoved { position }) => {
                    Some(Message::CursorMoved(position))
                }
                iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                    Some(Message::ModalDragEnd)
                }
                _ => None,
            },
        ));
        if self.measure {
            subscriptions.push(iced::window::frames().map(Message::Frame));
        }
        Subscription::batch(subscriptions)
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Field(field, value) => {
                match field {
                    Field::Name => self.fields.name = value,
                    Field::Server => self.fields.server = value,
                    Field::Ca => self.fields.ca = value,
                    Field::Token => self.fields.token = value,
                }
                Task::none()
            }
            Message::TrustFingerprint => self.trust_fingerprint(),
            Message::CancelFingerprint => {
                self.pending = None;
                self.status = "Connection cancelled".to_owned();
                Task::none()
            }
            Message::Connected(generation, result) => self.connected(generation, result),
            Message::Poll(generation) => self.poll(generation),
            Message::StatusPolled(result) => {
                if let Ok(status) = result {
                    self.server_status = Some(status);
                }
                Task::none()
            }
            Message::SelectCategory(filter) => {
                self.view = View::Torrents;
                self.state_filter = filter;
                self.label_filter.clear();
                self.scroll = 0.0;
                self.refresh_page()
            }
            Message::SelectTab(tab) => {
                self.details_tab = tab;
                self.load_details()
            }
            Message::Resized(width, height) => {
                self.window_width = width;
                self.window_height = height;
                self.clamp_modal_offset();
                self.remember_window(None)
            }
            Message::WindowMoved(point) => self.remember_window(Some(point)),
            Message::SaveWindow(generation) => {
                if generation == self.window_save
                    && let Err(error) = self.config.save(&self.config_path)
                {
                    self.status = format!("Cannot save the window geometry: {error}");
                }
                Task::none()
            }
            Message::DetailsLoaded(payload) => {
                if self.details_for == self.selected_torrents.keys().next().copied() {
                    self.details_payload = Some(*payload);
                    self.details_error = None;
                }
                Task::none()
            }
            Message::DetailsFailed(error) => {
                self.details_error = Some(error);
                self.details_payload = None;
                Task::none()
            }
            Message::CycleFilePriority(index) => {
                let Some(id) = self.details_for else {
                    return Task::none();
                };
                let Some(DetailsPayload::Files(files)) = &self.details_payload else {
                    return Task::none();
                };
                let mut priorities: Vec<i32> = files.iter().map(|file| file.priority).collect();
                if let Some(slot) = priorities.get_mut(index) {
                    *slot = match *slot {
                        0 => 4,
                        5..=7 => 0,
                        _ => 7,
                    };
                } else {
                    return Task::none();
                }
                let Some(client) = self.client.clone() else {
                    return Task::none();
                };
                Task::perform(
                    async move { connection::set_file_priorities(&client, id, priorities).await },
                    |result| match result {
                        Ok(files) => Message::DetailsLoaded(Box::new(DetailsPayload::Files(files))),
                        Err(error) => Message::DetailsFailed(error),
                    },
                )
            }
            Message::RenameFilesLoaded(result) => {
                match result {
                    Ok(files) => {
                        self.rename_error = None;
                        self.rename_files = Some(files);
                        if self
                            .rename_files
                            .as_ref()
                            .is_some_and(|files| files.len() == 1)
                        {
                            self.pick_rename_file(0);
                        }
                    }
                    Err(error) => {
                        self.rename_error = Some(error);
                        self.rename_files = Some(Vec::new());
                    }
                }
                Task::none()
            }
            Message::RenameFilePicked(index) => {
                self.pick_rename_file(index);
                Task::none()
            }
            Message::RenameValueChanged(value) => {
                self.rename_value = value;
                Task::none()
            }
            Message::RenameTorrentValueChanged(value) => {
                self.rename_torrent_value = value;
                Task::none()
            }
            Message::RenameTorrentConfirmed => {
                if self.rename_torrent_in_flight {
                    return Task::none();
                }
                let Some(id) = self.rename_torrent_for else {
                    return Task::none();
                };
                let name = self.rename_torrent_value.trim().to_owned();
                if name.is_empty() || name.chars().count() > 512 {
                    self.rename_torrent_error = Some(
                        i18n::t("The name must be non-empty and at most 512 characters.")
                            .to_owned(),
                    );
                    return Task::none();
                }
                let Some(client) = self.client.clone() else {
                    return Task::none();
                };
                self.rename_torrent_in_flight = true;
                self.rename_torrent_error = None;
                Task::perform(
                    async move { connection::rename_torrent(&client, id, &name).await },
                    Message::RenameTorrentFinished,
                )
            }
            Message::RenameTorrentFinished(result) => {
                self.rename_torrent_in_flight = false;
                match result {
                    Ok(name) => {
                        if let Some(torrent) = self
                            .rename_torrent_for
                            .and_then(|id| self.selected_torrents.get_mut(&id))
                        {
                            torrent.name = name;
                        }
                        self.modal = None;
                    }
                    Err(error) => self.rename_torrent_error = Some(error),
                }
                Task::none()
            }
            Message::RenameConfirmed => {
                if self.rename_in_flight {
                    return Task::none();
                }
                let (Some(id), Some(index)) = (self.rename_for, self.rename_index) else {
                    return Task::none();
                };
                let name = self.rename_value.trim().to_owned();
                if name.is_empty() || name.contains('/') {
                    self.rename_error =
                        Some(i18n::t("The name must be non-empty and contain no '/'.").to_owned());
                    return Task::none();
                }
                let Some(client) = self.client.clone() else {
                    return Task::none();
                };
                self.rename_in_flight = true;
                self.rename_error = None;
                Task::perform(
                    async move {
                        connection::rename_torrent_file(&client, id, index as u32, &name).await
                    },
                    Message::RenameFinished,
                )
            }
            Message::RenameFinished(result) => {
                self.rename_in_flight = false;
                match result {
                    Ok(files) => {
                        if self.details_for == self.rename_for {
                            self.details_payload = Some(DetailsPayload::Files(files));
                        }
                        self.rename_files = None;
                        self.rename_index = None;
                        self.rename_value.clear();
                        self.rename_error = None;
                        self.set_notice(i18n::t("File renamed"));
                        self.modal = None;
                        self.refresh_page()
                    }
                    Err(error) => {
                        self.rename_error = Some(error);
                        Task::none()
                    }
                }
            }
            Message::RecheckFinished(result) => {
                match result {
                    Ok(()) => {
                        self.set_notice(i18n::t("Recheck requested"));
                        return self.refresh_page();
                    }
                    Err(error) => {
                        self.set_notice(format!("{}: {error}", i18n::t("Recheck failed")));
                    }
                }
                Task::none()
            }
            Message::SaveTorrent(id) => self.save_torrent_file(id),
            Message::TorrentSaved(result) => {
                match result {
                    Ok(Some(path)) => {
                        self.set_notice(i18n::t_fmt("Saved {}", &[&path.display().to_string()]));
                    }
                    Ok(None) => self.set_notice(i18n::t("Save cancelled")),
                    Err(error) => self.set_notice(error),
                }
                Task::none()
            }
            Message::FlagFinished(result) => {
                if let Err(error) = result {
                    self.set_notice(error);
                }
                self.refresh_page()
            }
            Message::TrackerDraftChanged(value) => {
                self.tracker_draft = value;
                Task::none()
            }
            Message::TrackerAdded => {
                let Some(id) = self.details_for else {
                    return Task::none();
                };
                let url = self.tracker_draft.trim().to_owned();
                if url.is_empty() {
                    return Task::none();
                }
                let Some(client) = self.client.clone() else {
                    return Task::none();
                };
                self.tracker_draft.clear();
                Task::perform(
                    async move { connection::add_tracker(&client, id, &url).await },
                    Message::TrackersEdited,
                )
            }
            Message::TrackerRemoved(url) => {
                let Some(id) = self.details_for else {
                    return Task::none();
                };
                let Some(client) = self.client.clone() else {
                    return Task::none();
                };
                Task::perform(
                    async move { connection::remove_tracker(&client, id, &url).await },
                    Message::TrackersEdited,
                )
            }
            Message::WebSeedDraftChanged(value) => {
                self.webseed_draft = value;
                Task::none()
            }
            Message::WebSeedAdded => {
                let url = self.webseed_draft.trim().to_owned();
                if url.is_empty() {
                    return Task::none();
                }
                self.webseed_draft.clear();
                if !self.web_seeds.contains(&url) {
                    self.web_seeds.push(url);
                }
                self.save_web_seeds()
            }
            Message::WebSeedRemoved(url) => {
                self.web_seeds.retain(|seed| *seed != url);
                self.save_web_seeds()
            }
            Message::WebSeedsLoaded(result) => {
                if let Ok(urls) = result {
                    self.web_seeds = urls;
                }
                Task::none()
            }
            Message::WebSeedsSaved(result) => {
                match result {
                    Ok(urls) => self.web_seeds = urls,
                    Err(error) => self.set_notice(error),
                }
                Task::none()
            }
            Message::TrackersEdited(result) => {
                if let Err(error) = result {
                    self.set_notice(error);
                }
                self.load_details()
            }
            Message::TrackersAnnounce => self.trackers_announce(),
            Message::TrackersAnnounced(result) => {
                match result {
                    Ok(()) => self.set_notice(i18n::t("Announce sent to every tracker")),
                    Err(error) => self.set_notice(error),
                }
                self.load_details()
            }
            Message::SettingsTestPort => self.test_listen_port(),
            Message::SettingsPortTested(result) => {
                match result {
                    Ok(test) => self.port_test = Some(test),
                    Err(error) => {
                        self.port_test = None;
                        self.set_notice(error);
                    }
                }
                Task::none()
            }
            Message::StatsLoaded(result) => {
                match result {
                    Ok(stats) => self.stats = Some(stats),
                    Err(error) => self.set_notice(error),
                }
                Task::none()
            }
            Message::EventsLoaded(result) => {
                match result {
                    Ok(events) => self.events = events,
                    Err(error) => {
                        self.events.clear();
                        self.set_notice(error);
                    }
                }
                Task::none()
            }
            Message::PageLoaded {
                request,
                offset,
                result,
            } => self.page_loaded(request, offset, result),
            Message::SelectAllTorrents => self.select_all_torrents(),
            Message::AllTorrentsLoaded(result) => self.all_torrents_loaded(result),
            Message::Reconnect(generation) => {
                if generation == self.generation && self.client.is_none() {
                    if let Some(config) = self.last_config.clone() {
                        return self.begin_connect(config, true);
                    }
                }
                Task::none()
            }
            Message::FilterChanged(value) => {
                self.filter = value;
                self.filter_settle += 1;
                let settle = self.filter_settle;
                Task::perform(
                    async move {
                        tokio::time::sleep(Duration::from_millis(150)).await;
                        settle
                    },
                    Message::FilterSettled,
                )
            }
            Message::FilterSettled(settle) => {
                if settle == self.filter_settle {
                    self.reset_page();
                    self.request_page(0)
                } else {
                    Task::none()
                }
            }
            Message::Table(TableMessage::Scroll(delta)) => {
                let max = table::max_scroll(self.page.total as usize);
                self.scroll = (self.scroll + delta).clamp(0.0, max);
                self.ensure_page()
            }
            Message::Table(TableMessage::Pressed(point)) => self.table_pressed(point),
            Message::Table(TableMessage::ToggleColumn(column)) => {
                self.columns.toggle(column);
                self.column_menu = None;
                self.persist_table();
                Task::none()
            }
            Message::Table(TableMessage::ColumnMenu(origin)) => {
                self.column_menu = origin;
                self.context = None;
                Task::none()
            }
            Message::Table(TableMessage::ResizeStart(column, x)) => {
                self.column_resize = Some((column, x, self.columns.width_of(column)));
                Task::none()
            }
            Message::Table(TableMessage::Resize(column, x)) => {
                if let Some((dragging, start_x, start_width)) = self.column_resize {
                    if dragging == column {
                        self.columns.set_width(column, start_width + (x - start_x));
                    }
                }
                Task::none()
            }
            Message::Table(TableMessage::ResizeEnd) => {
                self.column_resize = None;
                self.persist_table();
                Task::none()
            }
            Message::Table(TableMessage::HScroll(offset)) => {
                let max = self.columns.max_hscroll(self.window_width - 232.0 - 14.0);
                self.hscroll = offset.clamp(0.0, max);
                Task::none()
            }
            Message::Table(TableMessage::RightPressed(point)) => self.table_right_pressed(point),
            Message::MenuPick(action) => match self.context {
                Some(menu) => self.run_menu_action(menu, action),
                None => Task::none(),
            },
            Message::Refresh => self.refresh_page(),
            Message::Action(action) => self.start_action(action),
            Message::ActionFinished {
                undo,
                action,
                errors,
            } => self.action_finished(*undo, action, errors),
            Message::AddSavePathChanged(value) => {
                self.add_save_path = value;
                Task::none()
            }
            Message::AddCreateFolder => {
                if self.client.is_none() {
                    return Task::none();
                }
                Task::perform(
                    async {
                        rfd::AsyncFileDialog::new()
                            .pick_folder()
                            .await
                            .map(|handle| handle.path().to_path_buf())
                    },
                    Message::AddCreateFolderPicked,
                )
            }
            Message::AddCreateFolderPicked(Some(path)) => {
                let Some(client) = self.client.clone() else {
                    return Task::none();
                };
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("torrent")
                    .to_owned();
                let daemon_path = path.display().to_string();
                self.status = format!("creating {name} on the daemon…");
                Task::perform(
                    async move { connection::create_torrent(&client, daemon_path).await },
                    move |result| Message::AddCreated {
                        name: name.clone(),
                        result,
                    },
                )
            }
            Message::AddCreateFolderPicked(None) => Task::none(),
            Message::AddCreated { name, result } => {
                match result {
                    Ok((metainfo, infohash)) => {
                        let target = std::env::temp_dir().join(format!("{name}.torrent"));
                        match std::fs::write(&target, metainfo) {
                            Ok(()) => {
                                self.prepare_add(target);
                                self.status = format!("created {name} ({infohash})");
                            }
                            Err(error) => {
                                self.status = format!("cannot write {}: {error}", target.display());
                            }
                        }
                    }
                    Err(error) => self.status = format!("create failed: {error}"),
                }
                Task::none()
            }
            Message::AddNameChanged(value) => {
                self.add_name = value;
                Task::none()
            }
            Message::AddPathChanged(value) => {
                self.add_path = value;
                Task::none()
            }
            Message::AddConfirmed => self.confirm_add_torrent(),
            Message::PickTorrent => self.pick_torrent(),
            Message::TorrentPicked(path) => self.torrent_picked(path),
            Message::OpenRemove => self.open_remove_modal(false),
            Message::RemoveConfirmed => self.confirm_remove(),
            Message::ToggleRemoveFiles(value) => {
                self.remove_delete_files = value;
                Task::none()
            }
            Message::QueueMove(up) => self.queue_move(up),
            Message::QueueMoved(errors) => self.queue_moved(errors),
            Message::ToggleSearch => self.toggle_search(),
            Message::TorrentAdded(result) => self.torrent_added(result),
            Message::FileDropped(path) => self.file_dropped(path),
            Message::PiecesLoaded(id, result) => {
                // A poll may answer after the user switched tabs or rows.
                if self.details_tab == DetailsTab::Pieces && self.details_for == Some(id) {
                    match result {
                        Ok(pieces) => {
                            self.details_payload = Some(DetailsPayload::Pieces(pieces));
                            self.details_error = None;
                        }
                        Err(error) => self.details_error = Some(error),
                    }
                }
                Task::none()
            }
            Message::VersionChecked(release) => {
                self.update = release;
                Task::none()
            }
            Message::InstallUpdate => {
                let Some(release) = self.update.clone() else {
                    return Task::none();
                };
                if matches!(self.update_state, UpdateState::Installing) {
                    return Task::none();
                }
                self.update_state = UpdateState::Installing;
                Task::perform(
                    async move { update::install(&release).await },
                    Message::UpdateInstalled,
                )
            }
            Message::UpdateInstalled(result) => {
                self.update_state = match result {
                    Ok(installed) => UpdateState::Done(installed),
                    Err(error) => UpdateState::Failed(error),
                };
                Task::none()
            }
            Message::InstancePaths(paths) => {
                if let Some(arg) = paths
                    .iter()
                    .find_map(|path| torrent_arg(&path.to_string_lossy()))
                {
                    match arg {
                        TorrentArg::Path(path) => self.prepare_add(path),
                        TorrentArg::Magnet(uri) => self.prepare_add_magnet(uri),
                    }
                }
                iced::window::get_oldest().and_then(iced::window::gain_focus)
            }
            Message::OpenServers => self.open_servers_list(),
            Message::OpenSettings => self.open_settings(),
            Message::OpenScheduler => {
                self.settings.tab = Tab::Scheduler;
                self.open_settings()
            }
            Message::OpenConnection => {
                self.settings.tab = Tab::Connection;
                self.open_settings()
            }
            Message::OpenStorage => {
                self.settings.tab = Tab::Storage;
                Task::batch([self.open_settings(), self.load_disks()])
            }
            Message::ThemeChosen(name) => {
                let accent = self.config.accent.clone();
                self.config.set_appearance(&name, accent.as_deref());
                theme::install(self.config.palette());
                if let Err(error) = self.config.save(&self.config_path) {
                    self.status = format!("Cannot save appearance: {error}");
                }
                Task::none()
            }
            Message::AccentChosen(hex) => {
                let mode = self
                    .config
                    .theme
                    .clone()
                    .unwrap_or_else(|| "dark".to_owned());
                self.config.set_appearance(&mode, Some(&hex));
                theme::install(self.config.palette());
                if let Err(error) = self.config.save(&self.config_path) {
                    self.status = format!("Cannot save appearance: {error}");
                }
                Task::none()
            }
            Message::LanguageChosen(code) => {
                self.config.lang = Some(code.clone());
                i18n::install(i18n::Lang::parse(&code));
                if let Err(error) = self.config.save(&self.config_path) {
                    self.status = format!("Cannot save language: {error}");
                }
                Task::none()
            }
            Message::SettingsTab(tab) => {
                self.settings.rss_editor_open = false;
                self.settings.rss_rules_open = false;
                self.settings.labels_editor_open = false;
                self.settings.notify_editor_open = false;
                self.settings.autoadd_editor_open = false;
                self.settings.hooks_editor_open = false;
                self.settings.tab = tab;
                self.settings.message.clear();
                if tab == Tab::Notifications {
                    return self.load_notify_status();
                }
                if tab == Tab::Storage {
                    return self.load_disks();
                }
                if tab == Tab::Rss {
                    return self.load_rss();
                }
                Task::none()
            }
            Message::RssLoaded(result) => {
                match result {
                    Ok(feeds) => {
                        self.settings.rss_feeds = feeds;
                        self.settings.error = None;
                    }
                    Err(error) => self.settings.error = Some(format!("rss: {error}")),
                }
                Task::none()
            }
            Message::DisksLoaded(result) => {
                match result {
                    Ok(reply) => {
                        self.daemon_download_dir = reply.download_dir;
                        self.disks = reply.disks.clone();
                        self.settings.storage_disks = reply.disks;
                        self.refresh_add_hint();
                    }
                    Err(error) => {
                        if self.settings.error.is_none() {
                            self.settings.error = Some(format!("storage: {error}"));
                        }
                    }
                }
                Task::none()
            }
            Message::AddLabelChanged(label) => {
                self.add_label = label.clone();
                if let Some(staging) = self.staging_for(&label) {
                    self.add_save_path = staging;
                }
                self.refresh_add_hint();
                Task::none()
            }
            Message::StorageEnabled(value) => {
                self.settings.storage.enabled = value;
                Task::none()
            }
            Message::StorageOnLow(notify) => {
                self.settings.storage.on_low_notify = notify;
                Task::none()
            }
            Message::StorageRequireSpace(value) => {
                self.settings.storage.require_space = value;
                Task::none()
            }
            Message::StorageNumber(field, value) => {
                self.settings.storage.set_text(field, value);
                Task::none()
            }
            Message::ZonePath(index, value) => {
                if let Some(zone) = self.settings.storage.zones.get_mut(index) {
                    zone.path = value;
                }
                Task::none()
            }
            Message::ZoneLabel(index, value) => {
                if let Some(zone) = self.settings.storage.zones.get_mut(index) {
                    zone.label = value;
                }
                Task::none()
            }
            Message::ZoneStaging(index, value) => {
                if let Some(zone) = self.settings.storage.zones.get_mut(index) {
                    zone.staging = value;
                }
                Task::none()
            }
            Message::ZoneEnabled(index, value) => {
                if let Some(zone) = self.settings.storage.zones.get_mut(index) {
                    zone.enabled = value;
                }
                Task::none()
            }
            Message::ZoneAdd => {
                self.settings.zone_selected = Some(self.settings.storage.add_zone());
                Task::none()
            }
            Message::ZoneRemove(index) => {
                self.settings.storage.remove_zone(index);
                self.settings.zone_selected = None;
                Task::none()
            }
            Message::SettingsField(field, value) => {
                if !self.settings.locked(field) {
                    self.settings.form.set_text(field, value);
                }
                Task::none()
            }
            Message::SettingsSeedMode(value) => {
                self.settings.form.seed_mode = value;
                Task::none()
            }
            Message::SettingsAddPaused(value) => {
                self.settings.form.add_paused = value;
                Task::none()
            }
            Message::SettingsRefreshBlocklist => {
                let Some(client) = self.client.clone() else {
                    return Task::none();
                };
                Task::perform(
                    async move { connection::refresh_blocklist(&client).await },
                    Message::BlocklistRefreshed,
                )
            }
            Message::BlocklistRefreshed(result) => {
                match result {
                    Ok(ranges) => {
                        self.set_notice(i18n::t_fmt("Blocklist: {} ranges", &[&ranges.to_string()]))
                    }
                    Err(error) => self.set_notice(error),
                }
                let Some(client) = self.client.clone() else {
                    return Task::none();
                };
                Task::perform(
                    async move { connection::status(&client).await },
                    Message::StatusPolled,
                )
            }
            Message::SettingsNetworkFlag(flag, value) => {
                self.settings.form.set_network_flag(flag, value);
                Task::none()
            }
            Message::SettingsQueueEnabled(value) => {
                self.settings.form.queue_enabled = value;
                Task::none()
            }
            Message::SettingsReload => Task::batch([self.load_settings(), self.load_disks()]),
            Message::SettingsSave => self.save_settings(),
            Message::SettingsLoaded {
                request,
                config,
                labels,
                auto_add,
                hooks,
                users,
            } => self.settings_loaded(request, config, labels, auto_add, hooks, users),
            Message::SettingsSaved {
                request,
                toml,
                result,
            } => self.settings_saved(request, toml, result),
            Message::LabelSelected(name) => {
                self.settings.select_label(&name);
                self.settings.labels_editor_open = true;
                Task::none()
            }
            Message::LabelNew => {
                self.settings.new_label();
                self.settings.labels_editor_open = true;
                Task::none()
            }
            Message::LabelEditorClose => {
                self.settings.labels_editor_open = false;
                Task::none()
            }
            Message::LabelField(field, value) => {
                self.settings.label_form.set(field, value);
                Task::none()
            }
            Message::LabelSave => self.save_label(),
            Message::LabelSaved { count, result } => self.label_saved(count, result),
            Message::LabelDeleteRequested => {
                self.settings.confirming_delete = true;
                Task::none()
            }
            Message::LabelDeleteCancelled => {
                self.settings.confirming_delete = false;
                Task::none()
            }
            Message::LabelDeleteConfirmed => self.delete_label(),
            Message::LabelDeleted { name, result } => self.label_deleted(name, result),
            Message::UserPicked(name) => {
                self.settings.users.name = name;
                self.settings.users.error = None;
                Task::none()
            }
            Message::UserField(field, value) => {
                match field {
                    UserField::Name => self.settings.users.name = value,
                    UserField::Password => self.settings.users.password = value,
                }
                Task::none()
            }
            Message::UserRole(role) => {
                self.settings.users.role = role;
                Task::none()
            }
            Message::UserAdd => self.user_action(UserAction::Add),
            Message::UserSetPassword => self.user_action(UserAction::Password),
            Message::UserSetRole => self.user_action(UserAction::Role),
            Message::UserRotateToken => self.user_action(UserAction::Token),
            Message::UserDelete => self.user_action(UserAction::Delete),
            Message::UsersLoaded(result) => {
                match result {
                    Ok(rows) => self.settings.users.apply_rows(rows),
                    Err(error) => self.settings.users.error = Some(error),
                }
                Task::none()
            }
            Message::AuditLoaded(result) => {
                if let Ok(rows) = result {
                    self.settings.users.audit = rows;
                }
                Task::none()
            }
            Message::UserActionDone(result) => {
                match result {
                    Ok(token) => {
                        self.settings.users.message = i18n::t("Saved").to_owned();
                        self.settings.users.error = None;
                        if let Some(token) = token {
                            self.settings.users.issued = token;
                        }
                        self.settings.users.password.clear();
                    }
                    Err(error) => self.settings.users.error = Some(error),
                }
                self.reload_users()
            }
            Message::LabelsLoaded(result) => self.labels_loaded(result),
            Message::AutoAddSelected(index) => {
                if index < self.settings.autoadd.rows.len() {
                    self.settings.autoadd_selected = Some(index);
                    self.settings.autoadd_editor_open = true;
                }
                Task::none()
            }
            Message::AutoAddEditorClose => {
                self.settings.autoadd_editor_open = false;
                Task::none()
            }
            Message::AutoAddAdd => {
                self.settings.add_watch();
                self.settings.autoadd_editor_open = true;
                Task::none()
            }
            Message::AutoAddRemove => {
                self.settings.remove_watch();
                Task::none()
            }
            Message::AutoAddField(field, value) => {
                if let Some(row) = self.settings.selected_watch_mut() {
                    row.set(field, value);
                }
                Task::none()
            }
            Message::AutoAddEnabled(value) => {
                if let Some(row) = self.settings.selected_watch_mut() {
                    row.enabled = value;
                }
                Task::none()
            }
            Message::AutoAddPaused(value) => {
                if let Some(row) = self.settings.selected_watch_mut() {
                    row.add_paused = value;
                }
                Task::none()
            }
            Message::AutoAddAction(action) => {
                if let Some(row) = self.settings.selected_watch_mut() {
                    row.on_success = action;
                }
                Task::none()
            }
            Message::RssSelected(index) => {
                if index < self.settings.rss.rows.len() {
                    self.settings.rss_selected = Some(index);
                    self.settings.rss_editor_open = true;
                }
                self.settings.rss_preview = None;
                self.settings.rss_preview_error = None;
                Task::none()
            }
            Message::RssEditorClose => {
                self.settings.rss_editor_open = false;
                Task::none()
            }
            Message::RssAdd => {
                self.settings.add_rss();
                Task::none()
            }
            Message::RssRemove => {
                self.settings.remove_rss();
                Task::none()
            }
            Message::RssField(field, value) => {
                if let Some(row) = self.settings.selected_rss_mut() {
                    row.set(field, value);
                }
                // Keep the preview block on screen while typing; removing it
                // here rebuilds the tree and steals focus from the input.
                Task::none()
            }
            Message::RssLinksAreTorrents(value) => {
                if let Some(row) = self.settings.selected_rss_mut() {
                    row.links_are_torrents = value;
                }
                Task::none()
            }
            Message::RssRulesOpen => {
                if self.settings.selected_rss().is_some() {
                    self.settings.rss_rules_open = true;
                }
                Task::none()
            }
            Message::RssRulesClose => {
                self.settings.rss_rules_open = false;
                Task::none()
            }
            Message::RssRuleAdd => {
                if let Some(row) = self.settings.selected_rss_mut() {
                    row.add_rule();
                }
                Task::none()
            }
            Message::RssRuleRemove(index) => {
                if let Some(row) = self.settings.selected_rss_mut() {
                    row.remove_rule(index);
                }
                Task::none()
            }
            Message::RssRuleMove(index, delta) => {
                if let Some(row) = self.settings.selected_rss_mut() {
                    row.move_rule(index, delta);
                }
                Task::none()
            }
            Message::RssRuleFilter(index, value) => {
                if let Some(rule) = self
                    .settings
                    .selected_rss_mut()
                    .and_then(|row| row.rules.get_mut(index))
                {
                    rule.filter = value;
                }
                Task::none()
            }
            Message::RssRuleLabel(index, value) => {
                if let Some(rule) = self
                    .settings
                    .selected_rss_mut()
                    .and_then(|row| row.rules.get_mut(index))
                {
                    rule.label = value;
                }
                Task::none()
            }
            Message::RssPreview => {
                let Some(row) = self.settings.selected_rss() else {
                    return Task::none();
                };
                let Some(client) = self.client.clone() else {
                    self.settings.rss_preview_error = Some(i18n::t("Not connected").to_owned());
                    return Task::none();
                };
                let request = PreviewRssFeedRequest {
                    url: row.url.trim().to_owned(),
                    filter: row.filter.trim().to_owned(),
                    rule: row
                        .rules
                        .iter()
                        .map(|rule| RssRule {
                            filter: rule.filter.trim().to_owned(),
                            label: rule.label.trim().to_owned(),
                        })
                        .collect(),
                    links_are_torrents: row.links_are_torrents,
                    label: row.label.trim().to_owned(),
                };
                let signature = row.preview_signature();
                self.settings.rss_preview_loading = true;
                self.settings.rss_preview_error = None;
                self.settings.rss_preview_for = Some(signature);
                Task::perform(
                    async move { connection::rss_preview(&client, request).await },
                    Message::RssPreviewed,
                )
            }
            Message::RssPreviewed(result) => {
                self.settings.rss_preview_loading = false;
                match result {
                    Ok((total, items)) => {
                        self.settings.rss_preview = Some((total, items));
                        self.settings.rss_preview_error = None;
                    }
                    Err(error) => {
                        self.settings.rss_preview = None;
                        self.settings.rss_preview_for = None;
                        self.settings.rss_preview_error = Some(error);
                    }
                }
                Task::none()
            }
            Message::ShowView(view) => {
                if view == View::Import && !import_visible(self.server_status.as_ref()) {
                    return Task::none();
                }
                self.view = view;
                Task::none()
            }
            Message::ImportStateDir(value) => {
                self.import.state_dir = value;
                Task::none()
            }
            Message::ImportConfigDir(value) => {
                self.import.config_dir = value;
                Task::none()
            }
            Message::ImportNameFilter(value) => {
                self.import.filters.name = value;
                self.import.filter_error = self.import.filters.compile().err();
                self.import.offset = 0;
                Task::none()
            }
            Message::ImportTrackerFilter(value) => {
                self.import.filters.tracker = value;
                self.import.filter_error = self.import.filters.compile().err();
                self.import.offset = 0;
                Task::none()
            }
            Message::ImportPathFilter(value) => {
                self.import.filters.save_path = value;
                self.import.offset = 0;
                Task::none()
            }
            Message::ImportLabelFilter(value) => {
                self.import.filters.label = value;
                self.import.offset = 0;
                Task::none()
            }
            Message::ImportOnlyMissing(value) => {
                self.import.filters.only_missing = value;
                self.import.offset = 0;
                Task::none()
            }
            Message::ImportToggle(hash) => {
                self.import.toggle(&hash);
                Task::none()
            }
            Message::ImportSelectFiltered => {
                self.import.select_filtered();
                Task::none()
            }
            Message::ImportClearSelection => {
                self.import.selected.clear();
                Task::none()
            }
            Message::ImportOffset(offset) => {
                self.import.offset = offset;
                Task::none()
            }
            Message::ImportPreview => {
                let Some(client) = self.client.clone() else {
                    self.import.error = Some(i18n::t("Not connected").to_owned());
                    return Task::none();
                };
                self.import.loading = true;
                self.import.error = None;
                let source = self.import.source.clone();
                let state_dir = self.import.state_dir.trim().to_owned();
                let config_dir = self.import.config_dir.trim().to_owned();
                Task::perform(
                    async move {
                        connection::import_preview(&client, &source, &state_dir, &config_dir).await
                    },
                    Message::ImportPreviewed,
                )
            }
            Message::ImportPreviewed(result) => {
                self.import.loading = false;
                match result {
                    Ok((torrents, labels, warnings, present)) => {
                        self.import.set_preview(torrents, labels, warnings, present);
                        self.import.error = None;
                    }
                    Err(error) => {
                        self.import.entries.clear();
                        self.import.selected.clear();
                        self.import.error = Some(error);
                    }
                }
                Task::none()
            }
            Message::ImportRun => {
                let Some(client) = self.client.clone() else {
                    self.import.error = Some(i18n::t("Not connected").to_owned());
                    return Task::none();
                };
                let selection = self.import.selection();
                if selection.is_empty() {
                    self.import.error = Some(i18n::t("Select at least one torrent").to_owned());
                    return Task::none();
                }
                self.import.running = true;
                self.import.error = None;
                let source = self.import.source.clone();
                let state_dir = self.import.state_dir.trim().to_owned();
                let config_dir = self.import.config_dir.trim().to_owned();
                Task::perform(
                    async move {
                        connection::import_state(
                            &client,
                            &source,
                            &state_dir,
                            &config_dir,
                            true,
                            &selection,
                            false,
                        )
                        .await
                    },
                    Message::Imported,
                )
            }
            Message::ImportLabels => {
                let Some(client) = self.client.clone() else {
                    self.import.error = Some(i18n::t("Not connected").to_owned());
                    return Task::none();
                };
                self.import.running = true;
                self.import.error = None;
                let source = self.import.source.clone();
                let state_dir = self.import.state_dir.trim().to_owned();
                let config_dir = self.import.config_dir.trim().to_owned();
                Task::perform(
                    async move {
                        connection::import_state(
                            &client,
                            &source,
                            &state_dir,
                            &config_dir,
                            true,
                            &[],
                            true,
                        )
                        .await
                    },
                    Message::Imported,
                )
            }
            Message::Imported(result) => {
                self.import.running = false;
                match result {
                    Ok(response) => {
                        let errors: Vec<String> = response
                            .outcomes
                            .iter()
                            .filter(|outcome| outcome.status == "error")
                            .map(|outcome| format!("{}: {}", outcome.name, outcome.detail))
                            .collect();
                        let labels_only = response.outcomes.is_empty();
                        self.import.outcome = Some(import::Outcome {
                            added: response.added,
                            skipped: response.skipped,
                            failed: response.failed,
                            labels_created: response.labels_created,
                            warnings: response.warnings,
                            errors,
                        });
                        self.import.selected.clear();
                        self.import.error = None;
                        // Refresh the preview so the "already present" flags
                        // match what the daemon now holds. A labels-only run
                        // added no torrent, so there is nothing to refresh.
                        if let Some(client) = self.client.clone()
                            && !labels_only
                        {
                            let source = self.import.source.clone();
                            let state_dir = self.import.state_dir.trim().to_owned();
                            let config_dir = self.import.config_dir.trim().to_owned();
                            self.import.loading = true;
                            return Task::perform(
                                async move {
                                    connection::import_preview(
                                        &client,
                                        &source,
                                        &state_dir,
                                        &config_dir,
                                    )
                                    .await
                                },
                                Message::ImportPreviewed,
                            );
                        }
                    }
                    Err(error) => self.import.error = Some(error),
                }
                Task::none()
            }
            Message::RssFeedEnabled(value) => {
                if let Some(row) = self.settings.selected_rss_mut() {
                    row.enabled = value;
                }
                Task::none()
            }
            Message::RssWatcherEnabled(value) => {
                self.settings.rss.enabled = value;
                Task::none()
            }
            Message::RssPoll(value) => {
                self.settings.rss.poll_secs = value;
                Task::none()
            }
            Message::HooksSelected(index) => {
                if index < self.settings.hooks.rows.len() {
                    self.settings.hooks_selected = Some(index);
                    self.settings.hooks_editor_open = true;
                }
                Task::none()
            }
            Message::HooksEditorClose => {
                self.settings.hooks_editor_open = false;
                Task::none()
            }
            Message::HooksAdd => {
                self.settings.add_hook();
                self.settings.hooks_editor_open = true;
                Task::none()
            }
            Message::HooksRemove => {
                self.settings.remove_hook();
                Task::none()
            }
            Message::HooksField(field, value) => {
                if let Some(row) = self.settings.selected_hook_mut() {
                    row.set(field, value);
                }
                Task::none()
            }
            Message::HooksEvent(event) => {
                if let Some(row) = self.settings.selected_hook_mut() {
                    row.event = event;
                }
                Task::none()
            }
            Message::HooksShell(value) => {
                if let Some(row) = self.settings.selected_hook_mut() {
                    row.shell = value;
                }
                Task::none()
            }
            Message::HooksEnabled(value) => {
                if let Some(row) = self.settings.selected_hook_mut() {
                    row.enabled = value;
                }
                Task::none()
            }
            Message::SchedulerEnabled(value) => {
                self.settings.scheduler.enabled = value;
                Task::none()
            }
            Message::SchedulerPauseSeeding(value) => {
                self.settings.scheduler.pause_seeding = value;
                Task::none()
            }
            Message::SchedulerField(field, value) => {
                match field {
                    SchedulerField::DownloadLimit => {
                        self.settings.scheduler.download_rate_limit = value;
                    }
                    SchedulerField::UploadLimit => {
                        self.settings.scheduler.upload_rate_limit = value;
                    }
                    SchedulerField::ActiveDownloads => {
                        self.settings.scheduler.active_downloads = value;
                    }
                    SchedulerField::ActiveSeeds => {
                        self.settings.scheduler.active_seeds = value;
                    }
                }
                Task::none()
            }
            Message::SchedulerCell(day, hour) => {
                self.settings.scheduler.cycle(day, hour);
                Task::none()
            }
            Message::NotifySelected(index) => {
                if index < self.settings.notify.webhooks.len() {
                    self.settings.notify_selected = Some(index);
                    self.settings.notify_telegram = None;
                    self.settings.notify_editor_open = true;
                }
                Task::none()
            }
            Message::NotifyEditorClose => {
                self.settings.notify_editor_open = false;
                Task::none()
            }
            Message::NotifyTelegramSelected(index) => {
                if index < self.settings.notify.telegram.len() {
                    self.settings.notify_telegram = Some(index);
                    self.settings.notify_selected = None;
                    self.settings.notify_editor_open = true;
                }
                Task::none()
            }
            Message::NotifyTelegramAdd => {
                self.settings.notify_telegram = Some(self.settings.notify.add_telegram());
                self.settings.notify_selected = None;
                self.settings.notify_editor_open = true;
                Task::none()
            }
            Message::NotifyTelegramRemove => {
                if let Some(index) = self.settings.notify_telegram {
                    self.settings.notify.remove_telegram(index);
                    self.settings.notify_telegram = if self.settings.notify.telegram.is_empty() {
                        None
                    } else {
                        Some(index.min(self.settings.notify.telegram.len() - 1))
                    };
                }
                Task::none()
            }
            Message::NotifyTelegramField(field, value) => {
                if let Some(index) = self.settings.notify_telegram {
                    if let Some(row) = self.settings.notify.telegram.get_mut(index) {
                        row.set(field, value);
                    }
                }
                Task::none()
            }
            Message::NotifyTelegramEnabled(value) => {
                if let Some(index) = self.settings.notify_telegram {
                    if let Some(row) = self.settings.notify.telegram.get_mut(index) {
                        row.enabled = value;
                    }
                }
                Task::none()
            }
            Message::DigestChanged(field, value) => {
                self.settings.notify.set_digest(field, value);
                Task::none()
            }
            Message::NotifyAdd => {
                self.settings.notify_selected = Some(self.settings.notify.add());
                self.settings.notify_editor_open = true;
                Task::none()
            }
            Message::NotifyRemove => {
                if let Some(index) = self.settings.notify_selected {
                    self.settings.notify.remove(index);
                    self.settings.notify_selected = if self.settings.notify.webhooks.is_empty() {
                        None
                    } else {
                        Some(index.min(self.settings.notify.webhooks.len() - 1))
                    };
                }
                Task::none()
            }
            Message::NotifyField(field, value) => {
                if let Some(index) = self.settings.notify_selected {
                    if let Some(row) = self.settings.notify.webhooks.get_mut(index) {
                        row.set(field, value);
                    }
                }
                Task::none()
            }
            Message::NotifyEnabled(value) => {
                self.settings.notify.enabled = value;
                Task::none()
            }
            Message::NotifySmtpEnabled(value) => {
                self.settings.notify.smtp_enabled = value;
                Task::none()
            }
            Message::NotifySmtpField(field, value) => {
                self.settings.notify.set_smtp(field, value);
                Task::none()
            }
            Message::NotifyTelegramFindChat => {
                let Some(row) = self
                    .settings
                    .notify_telegram
                    .and_then(|index| self.settings.notify.telegram.get(index))
                else {
                    return Task::none();
                };
                let (base, token) = (row.api_base.clone(), row.bot_token.clone());
                Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || {
                            settings::find_telegram_chat(&base, &token)
                        })
                        .await
                        .unwrap_or_else(|error| Err(error.to_string()))
                    },
                    Message::NotifyTelegramChatFound,
                )
            }
            Message::NotifyTelegramChatFound(result) => {
                match result {
                    Ok(chat) => {
                        if let Some(index) = self.settings.notify_telegram {
                            if let Some(row) = self.settings.notify.telegram.get_mut(index) {
                                row.chat_id = chat.clone();
                            }
                        }
                        self.settings.message = format!("Chat id: {chat}");
                    }
                    Err(error) => self.settings.error = Some(error),
                }
                Task::none()
            }
            Message::NotifyDigest(choice) => {
                if let Some(index) = self.settings.notify_telegram {
                    if let Some(row) = self.settings.notify.telegram.get_mut(index) {
                        row.set_digest(choice.value().to_owned());
                    }
                }
                Task::none()
            }
            Message::NotifySmtpDigest(choice) => {
                self.settings.notify.smtp_digest = choice.value().to_owned();
                Task::none()
            }
            Message::NotifyWebhookEnabled(value) => {
                if let Some(index) = self.settings.notify_selected {
                    if let Some(row) = self.settings.notify.webhooks.get_mut(index) {
                        row.enabled = value;
                    }
                }
                Task::none()
            }
            Message::NotifyTest => self.send_notification_test(),
            Message::NotifyTested(result) => {
                match result {
                    Ok(queued) => {
                        self.settings.message =
                            format!("Queued {queued} test delivery(ies) with the saved settings")
                    }
                    Err(error) => self.settings.error = Some(format!("Notification test: {error}")),
                }
                Task::batch([self.load_notify_status()])
            }
            Message::NotifyStatusLoaded(result) => {
                match result {
                    Ok(status) => {
                        self.settings.notify_status = Some((
                            status.pending,
                            status.dead,
                            status.channels,
                            status.last_error,
                        ));
                    }
                    Err(error) => self.settings.error = Some(format!("Notifications: {error}")),
                }
                Task::none()
            }
            Message::HooksRefresh => self.load_hook_status(),
            Message::HooksStatusLoaded(result) => {
                match result {
                    Ok(status) => {
                        self.settings.hook_pending = status.pending;
                        self.settings.hook_runs = status.runs;
                    }
                    Err(error) => self.settings.error = Some(format!("Hooks: {error}")),
                }
                Task::none()
            }
            Message::AutoAddScanNow => self.run_auto_add_scan(),
            Message::AutoAddStatusLoaded(result) => {
                match result {
                    Ok(rows) => self.settings.autoadd_status = rows,
                    Err(error) => self.settings.error = Some(format!("AutoAdd: {error}")),
                }
                Task::none()
            }
            Message::AutoAddScanned(result) => match result {
                Ok(totals) => {
                    self.settings.loading = false;
                    self.settings.message = format!(
                        "Scan: {} added, {} duplicate, {} failed, {} invalid, {} deferred",
                        totals.added,
                        totals.duplicates,
                        totals.failed,
                        totals.invalid,
                        totals.deferred
                    );
                    Task::batch([
                        self.load_auto_add_status(),
                        self.refresh_page(),
                        self.load_labels(),
                    ])
                }
                Err(error) => {
                    self.settings.loading = false;
                    self.settings.error = Some(error);
                    Task::none()
                }
            },
            Message::SelectLabelFilter(name) => {
                self.label_filter = name;
                self.state_filter = None;
                self.reset_page();
                self.request_page(0)
            }
            Message::ChooseLabel(choice) => self.assign_label(choice),
            Message::LabelsAssigned(result) => self.labels_assigned(result),
            Message::CloseModal => {
                self.modal = None;
                self.modal_drag = None;
                self.settings.confirming_delete = false;
                Task::none()
            }
            Message::ModalDragStart => {
                if self.modal.is_some() {
                    self.modal_drag = Some((self.cursor, self.modal_offset));
                }
                Task::none()
            }
            Message::CursorMoved(point) => {
                self.cursor = point;
                if let Some((from, base)) = self.modal_drag {
                    self.modal_offset = (base.0 + point.x - from.x, base.1 + point.y - from.y);
                    self.clamp_modal_offset();
                }
                Task::none()
            }
            Message::ModalDragEnd => {
                self.modal_drag = None;
                Task::none()
            }
            Message::ModalBackdrop => Task::none(),
            Message::ServerStatus(name, result) => {
                if let Some(row) = self.server_rows.iter_mut().find(|row| row.name == name) {
                    match result {
                        Ok(status) => {
                            row.status = Some(status);
                            row.error = None;
                        }
                        Err(error) => {
                            row.status = None;
                            row.error = Some(error);
                        }
                    }
                }
                // The editor keeps its own verdict (saved, test result); the
                // list only drops the "checking" line once every row answered.
                if !self.server_editor
                    && self
                        .server_rows
                        .iter()
                        .all(|row| row.status.is_some() || row.error.is_some())
                {
                    self.server_message.clear();
                }
                Task::none()
            }
            Message::SelectServer(index) => {
                if let Some(profile) = self.config.profiles.get(index) {
                    self.fields = Fields::from_profile(profile);
                    self.server_editor = true;
                    self.server_editor_new = false;
                    self.server_message.clear();
                }
                Task::none()
            }
            Message::ConnectServer(name) => self.connect_server(&name),
            Message::DeleteServer(name) => {
                self.server_delete = Some(name);
                self.open_modal(Modal::DeleteServer);
                Task::none()
            }
            Message::ServerDeleteConfirmed => {
                let Some(name) = self.server_delete.take() else {
                    return Task::none();
                };
                let removed = self.delete_server(&name);
                // Back to the list; the remaining rows keep their last probe.
                self.server_editor = false;
                self.open_modal(Modal::Servers);
                removed
            }
            Message::ServerDeleteCancel => {
                self.server_delete = None;
                self.open_modal(Modal::Servers);
                Task::none()
            }
            Message::OpenActiveServer => {
                let active = self.config.active.clone();
                let index = self
                    .config
                    .profiles
                    .iter()
                    .position(|profile| active.as_deref() == Some(profile.name.as_str()));
                if let Some(index) = index {
                    self.fields = Fields::from_profile(&self.config.profiles[index]);
                    self.server_editor = true;
                    self.server_editor_new = false;
                }
                self.open_servers()
            }
            Message::ServerEditorBack => {
                self.server_editor = false;
                self.server_message.clear();
                Task::none()
            }
            Message::NewServer => {
                self.fields = Fields::blank();
                self.server_editor = true;
                self.server_editor_new = true;
                self.server_test_fingerprint = None;
                self.server_message.clear();
                Task::none()
            }
            Message::ServerSave => self.save_server(),
            Message::TestServer => self.test_server(),
            Message::ScanStart => self.start_scan(),
            Message::ScanDone(result) => self.scan_done(result),
            Message::ScanUse(index) => self.use_scan_hit(index),
            Message::ServerTested {
                profile,
                fingerprint,
                result,
            } => self.server_tested(profile, fingerprint, result),
            Message::OpenIndexerSearch => self.open_search(),
            Message::ClearDeadDeliveries => self.clear_dead_deliveries(),
            Message::DeadDeliveriesCleared(result) => self.dead_deliveries_cleared(result),
            Message::SearchQuery(value) => {
                self.search.query = value;
                Task::none()
            }
            Message::SearchSubmit => self.run_search(),
            Message::SearchDone(result) => self.search_done(result),
            Message::SearchAdd(index) => self.add_search_hit(index),
            Message::SearchAdded { index, result } => self.search_added(index, result),
            Message::KeyPressed(key, modifiers) => self.key_pressed(key, modifiers),
            Message::KeyReleased(key, modifiers) => {
                self.modifiers = modifiers;
                match key.as_ref() {
                    Key::Named(Named::Control) => self.modifiers.remove(Modifiers::CTRL),
                    Key::Named(Named::Shift) => self.modifiers.remove(Modifiers::SHIFT),
                    _ => {}
                }
                Task::none()
            }
            Message::ToggleSidebar => {
                self.sidebar_collapsed = !self.sidebar_collapsed;
                Task::none()
            }
            Message::Frame(now) => self.frame(now),
        }
    }

    fn current_profile(&self) -> ServerProfile {
        let name = if self.fields.name.trim().is_empty() {
            "local".to_owned()
        } else {
            self.fields.name.trim().to_owned()
        };
        let fingerprint = self
            .config
            .profile(&name)
            .and_then(|profile| profile.fingerprint.clone());
        ServerProfile {
            name,
            server: self.fields.server.trim().to_owned(),
            ca: ferrent_platform::expand_home(PathBuf::from(self.fields.ca.trim())),
            token: self.fields.token.clone(),
            fingerprint,
        }
    }

    fn connect_server(&mut self, name: &str) -> Task<Message> {
        let Some(profile) = self
            .config
            .profiles
            .iter()
            .find(|profile| profile.name == name)
            .cloned()
        else {
            self.server_message = format!("Unknown server {name}");
            return Task::none();
        };
        self.config.active = Some(profile.name.clone());
        if let Err(error) = self.config.save(&self.config_path) {
            self.server_message = format!("Cannot save config: {error}");
        }
        self.modal = None;
        self.fields = Fields::from_profile(&profile);
        self.start_profile_connection(profile)
    }

    fn start_profile_connection(&mut self, profile: ServerProfile) -> Task<Message> {
        let config = ServerConfig::from(&profile);
        let fingerprint = match connection::fingerprint(&config) {
            Ok(fingerprint) => fingerprint,
            Err(error) => {
                self.status = error;
                return Task::none();
            }
        };

        match self.config.pin_decision(&profile, &fingerprint) {
            PinDecision::Match => self.begin_connect(config, false),
            PinDecision::First => {
                self.pending = Some(PendingPin {
                    config,
                    fingerprint,
                    profile_name: profile.name,
                    expected: None,
                });
                self.status = "Confirm the server certificate".to_owned();
                Task::none()
            }
            PinDecision::Mismatch { expected } => {
                self.status = format!("Certificate changed (was {expected})");
                self.pending = Some(PendingPin {
                    config,
                    fingerprint,
                    profile_name: profile.name,
                    expected: Some(expected),
                });
                Task::none()
            }
        }
    }

    fn trust_fingerprint(&mut self) -> Task<Message> {
        let Some(pending) = self.pending.take() else {
            return Task::none();
        };
        if let Some(profile) = self
            .config
            .profiles
            .iter_mut()
            .find(|profile| profile.name == pending.profile_name)
        {
            profile.fingerprint = Some(pending.fingerprint.clone());
        }
        self.config.active = Some(pending.profile_name.clone());
        if let Err(error) = self.config.save(&self.config_path) {
            self.status = format!("Cannot save pin: {error}");
        }
        self.begin_connect(pending.config, false)
    }

    fn begin_connect(&mut self, config: ServerConfig, retrying: bool) -> Task<Message> {
        self.generation += 1;
        let generation = self.generation;
        self.client = None;
        self.reset_page();
        self.state = ConnectionState::Connecting;
        self.retrying = retrying;
        self.last_config = Some(config.clone());
        self.status = format!("Connecting to {}...", config.server);

        Task::perform(
            async move { (generation, connection::connect(&config).await) },
            |(generation, result)| Message::Connected(generation, result.map(ClientHandle)),
        )
    }

    fn connected(
        &mut self,
        generation: u64,
        result: Result<ClientHandle, String>,
    ) -> Task<Message> {
        if generation != self.generation {
            return Task::none();
        }
        match result {
            Ok(handle) => {
                self.client = Some(handle.0);
                self.state = ConnectionState::Connected;
                self.retrying = false;
                // The Servers modal opened from the connect screen must give
                // way to the torrent list once the connection is up.
                if matches!(self.modal, Some(Modal::Servers)) {
                    self.modal = None;
                }
                self.reset_page();
                self.status = "Connected; loading torrents...".to_owned();
                self.measure_started = self.measure.then(Instant::now);
                self.measure_finished = false;
                self.frames = 0;
                Task::batch([
                    self.request_page(0),
                    self.load_labels(),
                    self.schedule_poll(),
                    self.load_disks(),
                    Task::perform(
                        update::check(env!("CARGO_PKG_VERSION")),
                        Message::VersionChecked,
                    ),
                ])
            }
            Err(error) => {
                self.client = None;
                self.server_status = None;
                self.status = format!("Connection failed: {error}");
                if self.retrying {
                    self.state = ConnectionState::Reconnecting;
                    Task::perform(
                        async move {
                            tokio::time::sleep(Duration::from_secs(1)).await;
                            generation
                        },
                        Message::Reconnect,
                    )
                } else {
                    self.state = ConnectionState::Offline;
                    Task::none()
                }
            }
        }
    }

    fn schedule_poll(&mut self) -> Task<Message> {
        if self.client.is_none() {
            return Task::none();
        }
        let generation = self.generation;
        Task::perform(
            async move {
                tokio::time::sleep(Duration::from_secs(1)).await;
                generation
            },
            Message::Poll,
        )
    }

    fn poll(&mut self, generation: u64) -> Task<Message> {
        if generation != self.generation {
            return Task::none();
        }
        if self
            .notice
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() > Duration::from_secs(8))
        {
            self.notice = None;
        }
        let refresh = if self.action_in_flight || self.add_in_flight || self.page_in_flight {
            Task::none()
        } else {
            self.refresh_page()
        };
        self.poll_tick = self.poll_tick.wrapping_add(1);
        // One sample every five seconds keeps the sparkline at five minutes
        // without holding every poll.
        if self.poll_tick % 5 == 0 {
            if let Some(status) = &self.server_status {
                self.rate_history
                    .push_back((status.download_rate as f32, status.upload_rate as f32));
                while self.rate_history.len() > 60 {
                    self.rate_history.pop_front();
                }
            }
        }
        let status = match (&self.client, self.poll_tick % 5) {
            (Some(client), 0) => {
                let client = client.clone();
                Task::perform(
                    async move { connection::status(&client).await },
                    Message::StatusPolled,
                )
            }
            _ => Task::none(),
        };
        // The piece map is the one details view that keeps moving; it is one
        // packed bitfield (32 KB for 256 K pieces), so a one-second refresh
        // costs less than the page itself.
        let pieces = match (&self.client, self.details_tab, self.details_for) {
            (Some(client), DetailsTab::Pieces, Some(id)) => {
                let client = client.clone();
                Task::perform(
                    async move { connection::piece_map(&client, id).await },
                    move |result| Message::PiecesLoaded(id, result),
                )
            }
            _ => Task::none(),
        };
        Task::batch([refresh, status, pieces, self.schedule_poll()])
    }

    fn page_loaded(
        &mut self,
        request: u64,
        offset: usize,
        result: Result<Page, String>,
    ) -> Task<Message> {
        self.page_in_flight = false;
        if request != self.page_request {
            return self.ensure_page();
        }
        match result {
            Ok(page) => {
                self.page = page;
                self.page_offset = Some(offset);
                let max = table::max_scroll(self.page.total as usize);
                self.scroll = self.scroll.clamp(0.0, max);
                self.update_selected_from_page();
                if let Some(index) = self.pending_select.take() {
                    self.select_index(index);
                }
                self.state = ConnectionState::Connected;
                self.status = self.page_status();
                self.ensure_page()
            }
            Err(error) => self.fail_connection(error),
        }
    }

    fn page_status(&self) -> String {
        let total = self.page.total;
        let filtered = !self.filter.trim().is_empty();
        if total == 0 {
            return if filtered {
                i18n::t("0 matching torrents").to_owned()
            } else {
                i18n::t("0 torrents").to_owned()
            };
        }
        let offset = self.page_offset.unwrap_or(0);
        let end = offset + self.page.torrents.len();
        let total_text = total.to_string();
        let from_text = (offset + 1).to_string();
        let end_text = end.to_string();
        let args = [total_text.as_str(), from_text.as_str(), end_text.as_str()];
        if filtered {
            i18n::t_fmt("{} matching torrents ({}-{})", &args)
        } else {
            i18n::t_fmt("{} torrents ({}-{})", &args)
        }
    }

    fn fail_connection(&mut self, error: String) -> Task<Message> {
        self.client = None;
        self.server_status = None;
        self.page_in_flight = false;
        self.state = ConnectionState::Reconnecting;
        self.retrying = true;
        self.status = format!("Disconnected: {error}; reconnecting...");
        let generation = self.generation;
        Task::perform(
            async move {
                tokio::time::sleep(Duration::from_secs(1)).await;
                generation
            },
            Message::Reconnect,
        )
    }

    fn request_page(&mut self, offset: usize) -> Task<Message> {
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        self.page_request = self.page_request.wrapping_add(1);
        let request = self.page_request;
        self.page_in_flight = true;
        let query = ListQuery {
            filter: self.filter.clone(),
            state: self.state_filter,
            label: self.label_filter.clone(),
            sort: self.sort,
            descending: self.descending,
            offset: u32::try_from(offset).unwrap_or(u32::MAX),
            limit: connection::PAGE_SIZE,
        };
        Task::perform(
            async move { (request, offset, connection::list(&client, &query).await) },
            |(request, offset, result)| Message::PageLoaded {
                request,
                offset,
                result,
            },
        )
    }

    fn refresh_page(&mut self) -> Task<Message> {
        self.request_page(self.page_offset.unwrap_or(0))
    }

    fn ensure_page(&mut self) -> Task<Message> {
        if self.client.is_none()
            || self.page_in_flight
            || self.action_in_flight
            || self.add_in_flight
        {
            return Task::none();
        }
        let total = self.page.total as usize;
        let range = table::visible_range(self.scroll, total);
        let covered = self.page_offset.is_some_and(|offset| {
            let end = offset + self.page.torrents.len();
            offset <= range.start && end >= range.end
        });
        if covered {
            return Task::none();
        }
        self.request_page(range.start.saturating_sub(5))
    }

    fn reset_page(&mut self) {
        self.page = Page::default();
        self.page_offset = None;
        self.page_request = self.page_request.wrapping_add(1);
        self.page_in_flight = false;
        self.scroll = 0.0;
        self.clear_selection();
        self.pending_select = None;
        self.context = None;
        self.action_in_flight = false;
    }

    /// Remembers the window geometry and schedules a debounced save, so a
    /// drag does not write the config file on every frame.
    fn remember_window(&mut self, position: Option<Point>) -> Task<Message> {
        let state = self.config.window.get_or_insert_with(WindowState::default);
        state.width = self.window_width;
        state.height = self.window_height;
        if let Some(point) = position {
            state.x = Some(point.x);
            state.y = Some(point.y);
        }
        self.window_save += 1;
        let generation = self.window_save;
        Task::perform(
            async move {
                tokio::time::sleep(Duration::from_millis(600)).await;
                generation
            },
            Message::SaveWindow,
        )
    }

    /// Stores the visible columns and widths in the config file.
    fn persist_table(&mut self) {
        let (hidden, widths) = self.columns.snapshot();
        self.config.table = Some(TablePrefs { hidden, widths });
        if let Err(error) = self.config.save(&self.config_path) {
            self.status = format!("Cannot save the table layout: {error}");
        }
    }

    fn clear_selection(&mut self) {
        self.selected.clear();
        self.selected_torrents.clear();
        self.active = None;
    }

    fn update_selected_from_page(&mut self) {
        for torrent in &self.page.torrents {
            if self.selected.contains(&torrent.id) {
                self.selected_torrents.insert(torrent.id, torrent.clone());
            }
        }
    }

    fn select_index(&mut self, index: usize) -> bool {
        let Some(offset) = self.page_offset else {
            return false;
        };
        if index < offset || index >= offset + self.page.torrents.len() {
            return false;
        }
        let torrent = self.page.torrents[index - offset].clone();
        self.selected.clear();
        self.selected_torrents.clear();
        self.selected.insert(torrent.id);
        self.selected_torrents.insert(torrent.id, torrent);
        self.active = self.selected.iter().next().copied();
        true
    }

    fn sort_column(&mut self, column: Column) -> Task<Message> {
        let Some(field) = column.sort_field() else {
            return Task::none();
        };
        if self.sort == field {
            self.descending = !self.descending;
        } else {
            self.sort = field;
            self.descending = false;
        }
        self.reset_page();
        self.request_page(0)
    }

    /// Runs one entry of the open row menu. The menu is a widget layer above
    /// the table canvas, so its buttons arrive here directly; a click on the
    /// padding still reaches the canvas and takes the same path.
    fn run_menu_action(&mut self, menu: ContextMenu, action: MenuAction) -> Task<Message> {
        self.context = None;
        match action {
            MenuAction::Open => self.open_folder(menu.row),
            MenuAction::Pause => self.start_action(TorrentAction::Pause),
            MenuAction::Resume => self.start_action(TorrentAction::Resume),
            MenuAction::Label => self.open_set_label(),
            MenuAction::Recheck => self.recheck_selected(),
            MenuAction::Rename => self.open_rename(),
            MenuAction::RenameTorrent => {
                self.open_rename_torrent(menu.row);
                Task::none()
            }
            MenuAction::ToggleFirstPiece => {
                self.toggle_piece_boost(menu.row, !menu.first_piece, menu.last_piece)
            }
            MenuAction::ToggleLastPiece => {
                self.toggle_piece_boost(menu.row, menu.first_piece, !menu.last_piece)
            }
            MenuAction::ToggleSequential => {
                self.toggle_flag(menu.row, Flag::Sequential, !menu.sequential)
            }
            MenuAction::ToggleSuperSeeding => {
                self.toggle_flag(menu.row, Flag::SuperSeeding, !menu.super_seeding)
            }
            MenuAction::Remove => self.open_remove_modal(false),
        }
    }

    /// Opens the torrent's save path in the desktop's file manager. The path
    /// belongs to the daemon host: when the GUI runs elsewhere the notice
    /// tells the user where to look instead.
    fn open_folder(&mut self, id: u64) -> Task<Message> {
        let Some(torrent) = self
            .selected_torrents
            .get(&id)
            .or_else(|| self.page.torrents.iter().find(|torrent| torrent.id == id))
        else {
            return Task::none();
        };
        let path = torrent.save_path.clone();
        if path.is_empty() {
            self.set_notice(i18n::t("No save path for this torrent"));
            return Task::none();
        }
        if std::path::Path::new(&path).is_dir() {
            match open_in_file_manager(&path) {
                Ok(_) => self.set_notice(i18n::t_fmt("Opening {}", &[&path])),
                Err(error) => {
                    self.set_notice(i18n::t_fmt(
                        "Cannot open {}: {}",
                        &[&path, &error.to_string()],
                    ));
                }
            }
        } else {
            self.set_notice(i18n::t_fmt("{} (on the daemon host)", &[&path]));
        }
        Task::none()
    }

    fn table_pressed(&mut self, point: Point) -> Task<Message> {
        if let Some(menu) = self.context {
            if let Some(action) = table::menu_action_at(&menu, point) {
                return self.run_menu_action(menu, action);
            }
        }
        if point.y < table::HEADER_HEIGHT {
            if let Some(column) =
                self.columns
                    .column_at(point.x, self.window_width - 232.0 - 14.0, self.hscroll)
            {
                return self.sort_column(column);
            }
            self.context = None;
            return Task::none();
        }
        let Some(index) = table::row_at(point, self.scroll, self.page.total as usize) else {
            self.context = None;
            return Task::none();
        };
        let Some(offset) = self.page_offset else {
            return Task::none();
        };
        if index < offset || index >= offset + self.page.torrents.len() {
            return Task::none();
        }
        let torrent = self.page.torrents[index - offset].clone();
        self.context = None;
        self.select_torrent(torrent, index);
        self.load_details()
    }

    fn select_torrent(&mut self, torrent: Torrent, index: usize) {
        let id = torrent.id;
        let ctrl = self.modifiers.control();
        let shift = self.modifiers.shift();
        let clicked = index.saturating_sub(self.page_offset.unwrap_or(0));
        if shift {
            if let Some(active_index) = self.active.and_then(|active| {
                self.page
                    .torrents
                    .iter()
                    .position(|candidate| candidate.id == active)
            }) {
                let start = active_index.min(clicked);
                let end = active_index.max(clicked);
                self.selected.clear();
                self.selected_torrents.clear();
                for offset_index in start..=end {
                    if let Some(candidate) = self.page.torrents.get(offset_index) {
                        self.selected.insert(candidate.id);
                        self.selected_torrents
                            .insert(candidate.id, candidate.clone());
                    }
                }
                self.selected.insert(id);
                self.selected_torrents.insert(id, torrent);
                self.active = Some(id);
                self.status = i18n::t_fmt("{} selected", &[&self.selected.len().to_string()]);
                return;
            }
        }
        if ctrl {
            if self.selected.remove(&id) {
                self.selected_torrents.remove(&id);
                if self.active == Some(id) {
                    self.active = self.selected.iter().next().copied();
                }
            } else {
                self.selected.insert(id);
                self.selected_torrents.insert(id, torrent.clone());
                self.active = Some(id);
            }
        } else {
            self.selected.clear();
            self.selected_torrents.clear();
            self.selected.insert(id);
            self.selected_torrents.insert(id, torrent);
            self.active = Some(id);
        }
        self.status = i18n::t_fmt("{} selected", &[&self.selected.len().to_string()]);
    }

    fn table_right_pressed(&mut self, point: Point) -> Task<Message> {
        self.context = None;
        if point.y < table::HEADER_HEIGHT {
            return Task::none();
        }
        let Some(index) = table::row_at(point, self.scroll, self.page.total as usize) else {
            return Task::none();
        };
        let Some(offset) = self.page_offset else {
            return Task::none();
        };
        if index < offset || index >= offset + self.page.torrents.len() {
            return Task::none();
        }
        let torrent = self.page.torrents[index - offset].clone();
        if !self.selected.contains(&torrent.id) {
            self.selected.clear();
            self.selected_torrents.clear();
            self.selected.insert(torrent.id);
            self.selected_torrents.insert(torrent.id, torrent.clone());
        }
        self.active = Some(torrent.id);
        let paused = torrent.state == TorrentState::Paused as i32;
        let (x, y) = table::clamp_menu(point.x, point.y);
        self.context = Some(ContextMenu {
            row: torrent.id,
            x,
            y,
            paused,
            sequential: torrent.sequential,
            super_seeding: torrent.super_seeding,
            first_piece: torrent.first_piece,
            last_piece: torrent.last_piece,
        });
        self.status = i18n::t_fmt("{} selected", &[&self.selected.len().to_string()]);
        Task::none()
    }

    fn select_all_page(&mut self) -> Task<Message> {
        self.selected.clear();
        self.selected_torrents.clear();
        for torrent in &self.page.torrents {
            self.selected.insert(torrent.id);
            self.selected_torrents.insert(torrent.id, torrent.clone());
        }
        self.active = self.page.torrents.first().map(|torrent| torrent.id);
        self.status = i18n::t_fmt(
            "{} selected on this page",
            &[&self.selected.len().to_string()],
        );
        Task::none()
    }

    /// Selects every torrent matching the filter, not just the loaded page.
    ///
    /// The table keeps one page in memory, so Ctrl+A can only reach those
    /// rows; the full match set comes from one oversized `ListTorrents`.
    fn select_all_torrents(&mut self) -> Task<Message> {
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        let total = self.page.total;
        if total == 0 {
            return Task::none();
        }
        if total as usize <= self.page.torrents.len() {
            return self.select_all_page();
        }
        let query = connection::ListQuery {
            filter: self.filter.clone(),
            state: self.state_filter,
            label: self.label_filter.clone(),
            sort: self.sort,
            descending: self.descending,
            offset: 0,
            limit: total,
        };
        self.status = "Selecting every matching torrent...".to_owned();
        Task::perform(
            async move { connection::list(&client, &query).await },
            Message::AllTorrentsLoaded,
        )
    }

    fn all_torrents_loaded(&mut self, result: Result<Page, String>) -> Task<Message> {
        match result {
            Ok(page) => {
                let active = self.active;
                self.selected.clear();
                self.selected_torrents.clear();
                for torrent in page.torrents {
                    self.selected.insert(torrent.id);
                    self.selected_torrents.insert(torrent.id, torrent);
                }
                self.active = active
                    .filter(|id| self.selected.contains(id))
                    .or_else(|| self.selected.iter().next().copied());
                self.status = i18n::t_fmt("{} selected", &[&self.selected.len().to_string()]);
            }
            Err(error) => self.status = format!("Select all failed: {error}"),
        }
        Task::none()
    }

    fn toggle_pause(&mut self) -> Task<Message> {
        if self.selected.is_empty() {
            self.status = "Select a torrent first".to_owned();
            return Task::none();
        }
        let any_active = self
            .selected_torrents
            .values()
            .any(|torrent| torrent.state != TorrentState::Paused as i32);
        self.start_action(if any_active {
            TorrentAction::Pause
        } else {
            TorrentAction::Resume
        })
    }

    fn start_action(&mut self, action: TorrentAction) -> Task<Message> {
        if self.action_in_flight {
            self.status = "An action is already running".to_owned();
            return Task::none();
        }
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        let ids: Vec<u64> = self.selected.iter().copied().collect();
        if ids.is_empty() {
            self.status = "Select a torrent first".to_owned();
            return Task::none();
        }
        let undo = Box::new(ActionUndo {
            page: self.page.clone(),
            page_offset: self.page_offset,
            scroll: self.scroll,
            selected: self.selected.clone(),
            selected_torrents: self.selected_torrents.clone(),
            active: self.active,
        });
        self.page_request = self.page_request.wrapping_add(1);
        self.page_in_flight = false;
        self.apply_optimistic(action, &ids);
        self.action_in_flight = true;
        self.status = format!("{} {} torrent(s)...", action.label(), ids.len());
        Task::perform(
            async move {
                let errors = actions::apply(&client, action, &ids).await;
                (undo, action, errors)
            },
            |(undo, action, errors)| Message::ActionFinished {
                undo,
                action,
                errors,
            },
        )
    }

    fn apply_optimistic(&mut self, action: TorrentAction, ids: &[u64]) {
        match action {
            TorrentAction::Pause | TorrentAction::Resume => {
                let state = if action == TorrentAction::Pause {
                    TorrentState::Paused
                } else {
                    TorrentState::Downloading
                } as i32;
                for torrent in &mut self.page.torrents {
                    if self.selected.contains(&torrent.id) {
                        torrent.state = state;
                        torrent.download_rate = 0;
                        torrent.upload_rate = 0;
                    }
                }
                for torrent in self.selected_torrents.values_mut() {
                    torrent.state = state;
                    torrent.download_rate = 0;
                    torrent.upload_rate = 0;
                }
            }
            TorrentAction::Remove { .. } => {
                self.page
                    .torrents
                    .retain(|torrent| !self.selected.contains(&torrent.id));
                self.page.total = self.page.total.saturating_sub(ids.len() as u32);
                self.selected.clear();
                self.selected_torrents.clear();
                self.active = None;
                self.context = None;
            }
        }
    }

    fn action_finished(
        &mut self,
        undo: ActionUndo,
        action: TorrentAction,
        errors: Vec<String>,
    ) -> Task<Message> {
        self.action_in_flight = false;
        if errors.is_empty() {
            self.status = format!("{} ok ({} torrent(s))", action.label(), undo.selected.len());
            if matches!(action, TorrentAction::Remove { .. }) {
                Task::batch([self.refresh_page(), self.load_labels()])
            } else {
                Task::none()
            }
        } else {
            self.page = undo.page;
            self.page_offset = undo.page_offset;
            self.scroll = undo.scroll;
            self.selected = undo.selected;
            self.selected_torrents = undo.selected_torrents;
            self.active = undo.active;
            self.status = format!("{} failed: {}", action.label(), errors.join("; "));
            self.refresh_page()
        }
    }

    fn add_current_torrent(&mut self) -> Task<Message> {
        if self.add_in_flight {
            return Task::none();
        }
        let source = self.add_path.trim().to_owned();
        let save_path = self.add_save_path.trim().to_owned();
        if source.is_empty() {
            self.status = i18n::t("Choose a .torrent file or paste a magnet link first").to_owned();
            return Task::none();
        }
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        self.add_in_flight = true;
        let name = self.add_name.trim().to_owned();
        let label = self.add_label.trim().to_owned();
        if source.to_ascii_lowercase().starts_with("magnet:") {
            self.status = i18n::t_fmt("Adding {}", &[source.as_str()]);
            return Task::perform(
                async move { actions::add_magnet(&client, &source, &save_path, &name, &label).await },
                Message::TorrentAdded,
            );
        }
        self.status = i18n::t_fmt("Adding {}", &[source.as_str()]);
        let path = PathBuf::from(source);
        Task::perform(
            async move { actions::add(&client, &path, &save_path, &name, &label).await },
            Message::TorrentAdded,
        )
    }

    fn torrent_added(&mut self, result: Result<u64, String>) -> Task<Message> {
        self.add_in_flight = false;
        match result {
            Ok(id) => {
                self.status = format!("Added torrent {id}");
                self.add_path.clear();
                self.reset_page();
                // The sidebar shows the per-label torrent counts, so the new
                // torrent must move its label's number right away.
                Task::batch([self.request_page(0), self.load_labels()])
            }
            Err(error) => {
                self.status = format!("Add failed: {error}");
                Task::none()
            }
        }
    }

    fn file_dropped(&mut self, path: PathBuf) -> Task<Message> {
        if self.client.is_none() {
            return Task::none();
        }
        let is_torrent = path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("torrent"));
        if !is_torrent {
            self.status = "Only .torrent files can be dropped".to_owned();
            return Task::none();
        }
        self.prepare_add(path);
        Task::none()
    }

    /// Prefills the add form and opens the confirmation modal.
    /// The staging folder of the label's filesystem, from the label payload
    /// or, for an older daemon, from the disk zones.
    fn staging_for(&self, label: &str) -> Option<String> {
        let label = label.trim();
        if label.is_empty() {
            return None;
        }
        if let Some(row) = self
            .settings
            .labels
            .iter()
            .find(|row| row.label.name.eq_ignore_ascii_case(label))
        {
            if !row.download_path.trim().is_empty() {
                return Some(row.download_path.clone());
            }
            if let Some(staging) = self.staging_for_library(&row.label.move_completed_path) {
                return Some(staging);
            }
        }
        for disk in &self.disks {
            let library = disk.zones.iter().any(|zone| {
                !zone.staging && zone.enabled && zone.label.eq_ignore_ascii_case(label)
            });
            if !library {
                continue;
            }
            if let Some(staging) = disk.zones.iter().find(|zone| zone.staging && zone.enabled) {
                return Some(staging.path.clone());
            }
        }
        None
    }

    /// The staging zone of the filesystem that holds `library`.
    fn staging_for_library(&self, library: &str) -> Option<String> {
        let library = library.trim();
        if library.is_empty() {
            return None;
        }
        let library = std::path::Path::new(library);
        self.disks
            .iter()
            .filter(|disk| library.starts_with(&disk.mount))
            .max_by_key(|disk| disk.mount.len())
            .and_then(|disk| {
                disk.zones
                    .iter()
                    .find(|zone| zone.staging && zone.enabled)
                    .map(|zone| zone.path.clone())
            })
    }

    /// The library folder (final home) of `label`, when a zone defines one.
    fn library_for(&self, label: &str) -> Option<String> {
        for disk in &self.disks {
            for zone in &disk.zones {
                if !zone.staging && zone.enabled && zone.label.eq_ignore_ascii_case(label.trim()) {
                    return Some(zone.path.clone());
                }
            }
        }
        None
    }

    /// Where an add of `label` lands: the staging folder of the label's
    /// filesystem, or the daemon's download directory.
    fn add_target(&self, label: &str) -> Option<String> {
        if !label.trim().is_empty() {
            if let Some(staging) = self.staging_for(label) {
                return Some(staging);
            }
        }
        (!self.daemon_download_dir.is_empty()).then(|| self.daemon_download_dir.clone())
    }

    /// Keeps the add dialog's placeholder in step with the label and the
    /// storage payload (the view cannot borrow a freshly built String).
    fn refresh_add_hint(&mut self) {
        self.add_hint = self
            .add_target(&self.add_label)
            .unwrap_or_else(|| i18n::t("Save path (daemon default)").to_owned());
    }

    fn prepare_add(&mut self, path: PathBuf) {
        self.add_name = path
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned();
        self.add_path = path.display().to_string();
        if let Some(staging) = self.staging_for(&self.add_label) {
            self.add_save_path = staging;
        }
        self.refresh_add_hint();
        self.open_modal(Modal::AddTorrent);
    }

    /// The same dialog for a magnet link: the name comes from the link (the
    /// `dn` or the short info hash) and the daemon fetches the metadata.
    fn prepare_add_magnet(&mut self, uri: String) {
        self.add_name = magnet_name(&uri);
        self.add_path = uri;
        if let Some(staging) = self.staging_for(&self.add_label) {
            self.add_save_path = staging;
        }
        self.refresh_add_hint();
        self.open_modal(Modal::AddTorrent);
    }

    fn pick_torrent(&mut self) -> Task<Message> {
        if self.client.is_none() {
            return Task::none();
        }
        Task::perform(
            async {
                rfd::AsyncFileDialog::new()
                    .add_filter("BitTorrent", &["torrent"])
                    .pick_file()
                    .await
                    .map(|handle| handle.path().to_path_buf())
            },
            Message::TorrentPicked,
        )
    }

    fn torrent_picked(&mut self, path: Option<PathBuf>) -> Task<Message> {
        if let Some(path) = path {
            self.prepare_add(path);
        }
        Task::none()
    }

    fn confirm_add_torrent(&mut self) -> Task<Message> {
        self.modal = None;
        self.add_current_torrent()
    }

    fn open_remove_modal(&mut self, delete_files: bool) -> Task<Message> {
        if self.selected.is_empty() {
            self.status = "Select torrents to remove".to_owned();
            return Task::none();
        }
        // Shift+Delete is the "remove and delete the data" shortcut, so the
        // dialog opens with the checkbox already set; a plain Delete keeps
        // the safe default.
        self.remove_delete_files = delete_files;
        self.open_modal(Modal::Remove);
        Task::none()
    }

    fn open_set_label(&mut self) -> Task<Message> {
        if self.selected.is_empty() {
            self.status = "Select a torrent first".to_owned();
            return Task::none();
        }
        self.open_modal(Modal::SetLabel);
        Task::none()
    }

    fn set_notice(&mut self, message: impl Into<String>) {
        self.notice = Some((message.into(), Instant::now()));
    }

    /// Pushes the current web seed list to the daemon.
    fn save_web_seeds(&mut self) -> Task<Message> {
        let Some(id) = self.details_for else {
            return Task::none();
        };
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        let urls = self.web_seeds.clone();
        Task::perform(
            async move { connection::set_web_seeds(&client, id, urls).await },
            Message::WebSeedsSaved,
        )
    }

    /// Asks the daemon to announce for the details torrent right away.
    fn trackers_announce(&mut self) -> Task<Message> {
        let Some(id) = self.details_for else {
            return Task::none();
        };
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        Task::perform(
            async move { connection::force_announce(&client, id).await },
            Message::TrackersAnnounced,
        )
    }

    /// Runs the daemon's connection self-test.
    fn test_listen_port(&mut self) -> Task<Message> {
        let Some(client) = self.client.clone() else {
            self.set_notice(i18n::t("Not connected"));
            return Task::none();
        };
        Task::perform(
            async move { connection::test_listen_port(&client).await },
            Message::SettingsPortTested,
        )
    }

    /// Flips one per-torrent engine flag and refreshes the row.
    fn toggle_flag(&mut self, id: u64, flag: Flag, on: bool) -> Task<Message> {
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        self.set_notice(match (flag, on) {
            (Flag::Sequential, true) => i18n::t("Sequential download on"),
            (Flag::Sequential, false) => i18n::t("Sequential download off"),
            (Flag::SuperSeeding, true) => i18n::t("Super-seeding on"),
            (Flag::SuperSeeding, false) => i18n::t("Super-seeding off"),
        });
        Task::perform(
            async move {
                match flag {
                    Flag::Sequential => connection::set_sequential(&client, id, on).await,
                    Flag::SuperSeeding => connection::set_super_seeding(&client, id, on).await,
                }
            },
            Message::FlagFinished,
        )
    }

    /// Boosts or releases the first/last piece and refreshes the row.
    fn toggle_piece_boost(&mut self, id: u64, first: bool, last: bool) -> Task<Message> {
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        self.set_notice(i18n::t("Piece priority updated"));
        Task::perform(
            async move { connection::set_piece_boost(&client, id, first, last).await },
            Message::FlagFinished,
        )
    }

    fn recheck_selected(&mut self) -> Task<Message> {
        let Some(id) = self.selected.iter().next().copied() else {
            return Task::none();
        };
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        self.set_notice(i18n::t("Recheck requested"));
        Task::perform(
            async move { connection::recheck_torrent(&client, id).await },
            Message::RecheckFinished,
        )
    }

    /// Fetches the stored .torrent and writes it where the user picks.
    fn save_torrent_file(&mut self, id: u64) -> Task<Message> {
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        self.set_notice(i18n::t("Fetching the .torrent…"));
        Task::perform(
            async move {
                let (metainfo, name) = connection::torrent_metainfo(&client, id).await?;
                let suggested = if name.trim().is_empty() {
                    format!("torrent-{id}.torrent")
                } else {
                    format!("{}.torrent", name.trim())
                };
                let Some(handle) = rfd::AsyncFileDialog::new()
                    .set_file_name(&suggested)
                    .save_file()
                    .await
                else {
                    return Ok(None);
                };
                let path = handle.path().to_path_buf();
                std::fs::write(&path, &metainfo)
                    .map_err(|error| format!("{}: {error}", path.display()))?;
                Ok(Some(path))
            },
            Message::TorrentSaved,
        )
    }

    fn open_rename(&mut self) -> Task<Message> {
        let Some(id) = self.active.or_else(|| self.selected.iter().next().copied()) else {
            return Task::none();
        };
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        self.rename_for = Some(id);
        self.rename_files = None;
        self.rename_index = None;
        self.rename_value.clear();
        self.rename_error = None;
        self.rename_in_flight = false;
        self.open_modal(Modal::Rename);
        Task::perform(
            async move { connection::files(&client, id).await },
            Message::RenameFilesLoaded,
        )
    }

    fn open_rename_torrent(&mut self, id: u64) {
        let current = self
            .selected_torrents
            .get(&id)
            .map(|torrent| torrent.name.clone())
            .unwrap_or_default();
        self.rename_torrent_for = Some(id);
        self.rename_torrent_value = current;
        self.rename_torrent_error = None;
        self.rename_torrent_in_flight = false;
        self.open_modal(Modal::RenameTorrent);
    }

    fn pick_rename_file(&mut self, index: usize) {
        let Some(name) = self
            .rename_files
            .as_ref()
            .and_then(|files| files.get(index))
        else {
            return;
        };
        let name = name.path.rsplit('/').next().unwrap_or_default().to_owned();
        self.rename_index = Some(index);
        self.rename_value = name;
    }

    fn confirm_remove(&mut self) -> Task<Message> {
        self.modal = None;
        self.start_action(TorrentAction::Remove {
            delete_files: self.remove_delete_files,
        })
    }

    /// Moves the selected unfinished torrents as a block; completed torrents
    /// keep their place because the queue has no meaning for them.
    fn queue_move(&mut self, up: bool) -> Task<Message> {
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        let mut ids: Vec<(i32, u64)> = self
            .selected_torrents
            .values()
            .filter(|torrent| torrent.state != TorrentState::Seeding as i32)
            .map(|torrent| (torrent.queue_position, torrent.id))
            .collect();
        if ids.is_empty() {
            self.status = "Only unfinished torrents can be reordered".to_owned();
            return Task::none();
        }
        ids.sort_by_key(|(position, id)| (if *position < 0 { i32::MAX } else { *position }, *id));
        if !up {
            ids.reverse();
        }
        self.sort = SortField::Queue;
        self.descending = false;
        Task::perform(
            async move {
                let mut errors = Vec::new();
                for (_, id) in ids {
                    if let Err(error) = actions::move_in_queue(&client, id, up).await {
                        errors.push(error);
                    }
                }
                errors
            },
            Message::QueueMoved,
        )
    }

    fn queue_moved(&mut self, errors: Vec<String>) -> Task<Message> {
        if errors.is_empty() {
            self.status = "Queue order updated".to_owned();
        } else {
            self.status = format!("Queue move failed: {}", errors.join("; "));
        }
        self.reset_page();
        self.request_page(0)
    }

    fn toggle_search(&mut self) -> Task<Message> {
        self.search_visible = !self.search_visible;
        if self.search_visible {
            return text_input::focus(self.filter_id.clone());
        }
        if self.filter.is_empty() {
            return Task::none();
        }
        self.filter.clear();
        self.reset_page();
        self.request_page(0)
    }

    /// The Servers entry points and Refresh land on the list, not on an
    /// editor left open from an earlier visit.
    fn open_servers_list(&mut self) -> Task<Message> {
        self.server_editor = false;
        self.open_servers()
    }

    fn open_servers(&mut self) -> Task<Message> {
        self.open_modal(Modal::Servers);
        self.server_rows = self
            .config
            .profiles
            .iter()
            .map(|profile| ServerRow {
                name: profile.name.clone(),
                server: profile.server.clone(),
                status: None,
                error: None,
            })
            .collect();
        // The list says what it is doing; the editor keeps its own verdict
        // (saved, tested) instead of being overwritten by the probe.
        if !self.server_editor {
            self.server_message = i18n::t("Checking servers...").to_owned();
        }
        let profiles = self.config.profiles.clone();
        Task::batch(profiles.into_iter().map(|profile| {
            let name = profile.name.clone();
            let config = ServerConfig::from(&profile);
            Task::perform(
                async move { (name, connection::probe(&config).await) },
                |(name, result)| Message::ServerStatus(name, result),
            )
        }))
    }

    fn delete_server(&mut self, name: &str) -> Task<Message> {
        self.config.profiles.retain(|profile| profile.name != name);
        if self.config.active.as_deref() == Some(name) {
            self.config.active = None;
        }
        if let Err(error) = self.config.save(&self.config_path) {
            self.server_message = format!("Cannot save config: {error}");
        } else {
            self.server_message = i18n::t_fmt("Deleted {}", &[name]);
        }
        self.server_rows.retain(|row| row.name != name);
        Task::none()
    }

    fn test_server(&mut self) -> Task<Message> {
        if self.fields.token.trim().is_empty() {
            self.server_message = "API token is required".to_owned();
            return Task::none();
        }
        let profile = self.current_profile();
        if profile.server.is_empty() || profile.ca.as_os_str().is_empty() {
            self.server_message = "Server URL and CA path are required".to_owned();
            return Task::none();
        }
        let config = ServerConfig::from(&profile);
        let fingerprint = match connection::fingerprint(&config) {
            Ok(fingerprint) => fingerprint,
            Err(error) => {
                self.server_message = error;
                return Task::none();
            }
        };
        self.server_testing = true;
        self.server_test_fingerprint = None;
        self.server_message = format!("Testing {}...", profile.server);
        Task::perform(
            async move { (profile, fingerprint, connection::probe(&config).await) },
            |(profile, fingerprint, result)| Message::ServerTested {
                profile,
                fingerprint,
                result,
            },
        )
    }

    /// Test is read-only: one handshake, one GetStatus, no config write. The
    /// fingerprint is kept for Save, so a good test can still pin it.
    fn server_tested(
        &mut self,
        profile: ServerProfile,
        fingerprint: String,
        result: Result<ServerStatus, String>,
    ) -> Task<Message> {
        self.server_testing = false;
        match result {
            Ok(status) => {
                self.server_test_fingerprint = Some((profile.server.clone(), fingerprint));
                if let Some(row) = self
                    .server_rows
                    .iter_mut()
                    .find(|row| row.name == profile.name)
                {
                    row.status = Some(status);
                    row.error = None;
                }
                self.server_message = i18n::t_fmt("Test passed: {}", &[profile.server.as_str()]);
            }
            Err(error) => {
                self.server_message = i18n::t_fmt("Test failed: {}", &[error.as_str()]);
                if let Some(row) = self
                    .server_rows
                    .iter_mut()
                    .find(|row| row.name == profile.name)
                {
                    row.status = None;
                    row.error = Some(error);
                }
            }
        }
        Task::none()
    }

    fn save_server(&mut self) -> Task<Message> {
        if self.fields.name.trim().is_empty() {
            self.server_message = i18n::t("Profile name is required").to_owned();
            return Task::none();
        }
        if self.fields.token.trim().is_empty() {
            self.server_message = i18n::t("API token is required").to_owned();
            return Task::none();
        }
        let mut profile = self.current_profile();
        if profile.server.is_empty() || profile.ca.as_os_str().is_empty() {
            self.server_message = i18n::t("Server URL and CA path are required").to_owned();
            return Task::none();
        }
        // Only a test of this exact URL pins the new fingerprint; otherwise
        // keep the pin the profile already had.
        let tested = self
            .server_test_fingerprint
            .as_ref()
            .filter(|(url, _)| url == &profile.server)
            .map(|(_, fingerprint)| fingerprint.clone());
        profile.fingerprint = tested.or_else(|| {
            self.config
                .profile(&profile.name)
                .and_then(|saved| saved.fingerprint.clone())
        });
        self.config.upsert(profile.clone());
        if let Err(error) = self.config.save(&self.config_path) {
            self.server_message = format!("Cannot save config: {error}");
            return Task::none();
        }
        if let Some(row) = self
            .server_rows
            .iter_mut()
            .find(|row| row.name == profile.name)
        {
            row.server = profile.server.clone();
        } else {
            self.server_rows.push(ServerRow {
                name: profile.name.clone(),
                server: profile.server.clone(),
                status: None,
                error: None,
            });
        }
        self.server_message = i18n::t_fmt("Saved {}", &[profile.name.as_str()]);
        self.server_editor_new = false;
        let config = ServerConfig::from(&profile);
        let name = profile.name.clone();
        Task::perform(
            async move { (name, connection::probe(&config).await) },
            |(name, result)| Message::ServerStatus(name, result),
        )
    }

    fn start_scan(&mut self) -> Task<Message> {
        if self.scan.running {
            return Task::none();
        }
        self.scan.running = true;
        self.scan.hits.clear();
        self.scan.message = i18n::t("Scanning the local network…").to_owned();
        Task::perform(scan::scan(), Message::ScanDone)
    }

    fn scan_done(&mut self, result: Result<Vec<scan::Hit>, String>) -> Task<Message> {
        self.scan.running = false;
        match result {
            Ok(hits) => {
                // A daemon that already has a profile is not a discovery.
                self.scan.hits = hits
                    .into_iter()
                    .filter(|hit| {
                        !self.config.profiles.iter().any(|profile| {
                            profile.server.trim_end_matches('/') == hit.url().trim_end_matches('/')
                        })
                    })
                    .collect();
                self.scan.message = if self.scan.hits.is_empty() {
                    i18n::t("No new server answered on the local network.").to_owned()
                } else {
                    i18n::t_fmt("{} server(s) found", &[&self.scan.hits.len().to_string()])
                };
            }
            Err(error) => {
                self.scan.message = i18n::t_fmt("Scan failed: {}", &[error.as_str()]);
            }
        }
        Task::none()
    }

    fn use_scan_hit(&mut self, index: usize) -> Task<Message> {
        let Some(hit) = self.scan.hits.get(index).cloned() else {
            return Task::none();
        };
        let name = hit.profile_name();
        let path = scan::certificate_path(&name);
        match scan::save_certificate(&path, &hit.der) {
            Ok(()) => {
                self.fields.name = name;
                self.fields.server = hit.url();
                self.fields.ca = path.display().to_string();
                self.scan.message =
                    i18n::t_fmt("Certificate saved to {}", &[&path.display().to_string()]);
            }
            Err(error) => self.scan.message = error,
        }
        Task::none()
    }

    fn key_pressed(&mut self, key: Key, modifiers: Modifiers) -> Task<Message> {
        self.modifiers = modifiers;
        match key.as_ref() {
            Key::Named(Named::Control) => self.modifiers.insert(Modifiers::CTRL),
            Key::Named(Named::Shift) => self.modifiers.insert(Modifiers::SHIFT),
            _ => {}
        }
        if self.modal.is_some() {
            if matches!(key.as_ref(), Key::Named(Named::Escape)) {
                self.modal = None;
                self.modal_drag = None;
                self.settings.confirming_delete = false;
            }
            return Task::none();
        }
        if self.client.is_none() {
            return Task::none();
        }
        if modifiers.command() {
            match key.as_ref() {
                Key::Character("f") => return text_input::focus(self.filter_id.clone()),
                Key::Character("r") => return self.refresh_page(),
                Key::Character("a") => return self.select_all_page(),
                Key::Character("o") => return self.pick_torrent(),
                _ => {}
            }
        }
        match key.as_ref() {
            Key::Named(Named::Space) => self.toggle_pause(),
            Key::Named(Named::Delete) => self.open_remove_modal(modifiers.shift()),
            Key::Named(Named::Escape) => {
                self.context = None;
                self.clear_selection();
                self.status = i18n::t("Selection cleared").to_owned();
                Task::none()
            }
            Key::Named(Named::ArrowDown) => self.move_active(1),
            Key::Named(Named::ArrowUp) => self.move_active(-1),
            Key::Named(Named::PageDown) => self.move_active(VISIBLE_ROWS as isize),
            Key::Named(Named::PageUp) => self.move_active(-(VISIBLE_ROWS as isize)),
            Key::Named(Named::Home) => self.jump_to(0),
            Key::Named(Named::End) => {
                let last = self.page.total.saturating_sub(1) as usize;
                self.jump_to(last)
            }
            _ => Task::none(),
        }
    }

    fn move_active(&mut self, delta: isize) -> Task<Message> {
        let total = self.page.total as usize;
        if total == 0 {
            return Task::none();
        }
        let current = self
            .active
            .and_then(|id| {
                self.page
                    .torrents
                    .iter()
                    .position(|torrent| torrent.id == id)
            })
            .map_or_else(
                || table::first_visible(self.scroll),
                |position| self.page_offset.unwrap_or(0) + position,
            );
        let target = (current as isize + delta).clamp(0, total as isize - 1) as usize;
        self.jump_to(target)
    }

    fn jump_to(&mut self, target: usize) -> Task<Message> {
        let total = self.page.total as usize;
        if total == 0 {
            return Task::none();
        }
        let target = target.min(total - 1);
        let range = table::visible_range(self.scroll, total);
        if target < range.start || target >= range.end {
            self.scroll = (target as f32 * ROW_HEIGHT).clamp(0.0, table::max_scroll(total));
        }
        self.pending_select = Some(target);
        if self.select_index(target) {
            self.pending_select = None;
        }
        self.ensure_page()
    }

    fn frame(&mut self, now: Instant) -> Task<Message> {
        if !self.measure || self.measure_finished || self.client.is_none() {
            return Task::none();
        }
        let start = *self.measure_started.get_or_insert(now);
        self.frames += 1;
        let total = self.page.total as usize;
        let max = table::max_scroll(total);
        if max > 0.0 {
            self.scroll = if self.scroll >= max {
                0.0
            } else {
                (self.scroll + 18.0).min(max)
            };
        }
        let task = self.ensure_page();
        let elapsed = start.elapsed().as_secs_f64();
        if elapsed >= 5.0 {
            self.measure_finished = true;
            println!("fps={:.1}", self.frames as f64 / elapsed);
            println!("rss_kb={}", read_rss_kb());
            println!("rows={total}");
            println!("visible_rows={VISIBLE_ROWS}");
            let _ = std::io::stdout().flush();
            std::process::exit(0);
        }
        task
    }

    fn view(&self) -> Element<'_, Message> {
        let content = if self.pending.is_some() {
            self.fingerprint_view()
        } else {
            self.main_view()
        };
        let base: Element<Message> = column![content, self.status_bar()].into();
        let Some(modal) = self.modal else {
            return base;
        };
        let (panel, size) = match modal {
            Modal::Servers => (self.server_manager_view(), modal.size()),
            Modal::DeleteServer => (self.delete_server_view(), modal.size()),
            Modal::Settings => (self.settings_view(), modal.size()),
            Modal::AddTorrent => (self.add_torrent_view(), modal.size()),
            Modal::Remove => (self.remove_view(), modal.size()),
            Modal::SetLabel => (self.set_label_view(), modal.size()),
            Modal::Rename => (self.rename_view(), modal.size()),
            Modal::RenameTorrent => (self.rename_torrent_view(), modal.size()),
            Modal::Search => (self.search_view(), modal.size()),
        };
        let overlay = self.modal_overlay(panel, size);
        iced::widget::stack![base, overlay].into()
    }

    /// Startup: the full UI is already on screen; connect the active profile
    /// or ask for a server when there is none.
    fn boot(&mut self) -> Task<Message> {
        let Some(name) = self.config.active.clone() else {
            self.open_modal(Modal::Servers);
            return Task::none();
        };
        let Some(profile) = self
            .config
            .profiles
            .iter()
            .find(|profile| profile.name == name)
            .cloned()
        else {
            self.open_modal(Modal::Servers);
            return Task::none();
        };
        self.fields = Fields::from_profile(&profile);
        self.start_profile_connection(profile)
    }

    fn clear_dead_deliveries(&mut self) -> Task<Message> {
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        Task::perform(
            async move { connection::clear_dead_deliveries(&client).await },
            Message::DeadDeliveriesCleared,
        )
    }

    fn dead_deliveries_cleared(&mut self, result: Result<u32, String>) -> Task<Message> {
        match result {
            Ok(cleared) => {
                self.settings.message = format!("{} {cleared}", i18n::t("Dead letters removed:"));
            }
            Err(error) => self.settings.message = error,
        }
        self.load_notify_status()
    }

    fn open_search(&mut self) -> Task<Message> {
        self.open_modal(Modal::Search);
        Task::none()
    }

    fn run_search(&mut self) -> Task<Message> {
        let query = self.search.query.trim().to_owned();
        if query.is_empty() {
            self.search.message = i18n::t("Type something to search for").to_owned();
            return Task::none();
        }
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        self.search.reset();
        self.search.busy = true;
        Task::perform(
            async move { search::run(&client, query).await },
            Message::SearchDone,
        )
    }

    fn search_done(&mut self, result: Result<(Vec<Hit>, Vec<String>), String>) -> Task<Message> {
        self.search.busy = false;
        match result {
            Ok((hits, errors)) => {
                self.search.hits = hits;
                self.search.errors = errors;
            }
            Err(error) => self.search.message = error,
        }
        Task::none()
    }

    fn add_search_hit(&mut self, index: usize) -> Task<Message> {
        let Some(hit) = self.search.hits.get(index).cloned() else {
            return Task::none();
        };
        if !hit.addable() {
            self.search.message = i18n::t("This hit has no source to add").to_owned();
            return Task::none();
        }
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        self.search.busy = true;
        Task::perform(
            async move { search::add(&client, &hit).await },
            move |result| Message::SearchAdded { index, result },
        )
    }

    fn search_added(&mut self, index: usize, result: Result<u64, String>) -> Task<Message> {
        self.search.busy = false;
        match result {
            Ok(id) => {
                if !self.search.added.contains(&index) {
                    self.search.added.push(index);
                }
                self.search.message = format!("{} #{id}", i18n::t("Queued"));
                self.refresh_page()
            }
            Err(error) => {
                self.search.message = error;
                Task::none()
            }
        }
    }

    fn open_modal(&mut self, modal: Modal) {
        self.modal = Some(modal);
        self.modal_offset = (0.0, 0.0);
        self.modal_drag = None;
    }

    fn open_settings(&mut self) -> Task<Message> {
        self.open_modal(Modal::Settings);
        self.load_settings()
    }

    /// Fetches the configuration document and the label list.
    fn load_settings(&mut self) -> Task<Message> {
        self.settings.loading = true;
        self.settings.error = None;
        self.settings.message.clear();
        self.settings_request = self.settings_request.wrapping_add(1);
        let request = self.settings_request;
        let Some(client) = self.client.clone() else {
            self.settings.loading = false;
            self.settings.error = Some("Not connected".to_owned());
            return Task::none();
        };
        Task::perform(
            async move {
                // One round trip each, so the four calls run together; run
                // sequentially the modal sat on its placeholders for seconds.
                let (config, labels, auto_add, hooks, users) = tokio::join!(
                    connection::config(&client),
                    connection::labels(&client),
                    connection::auto_add_status(&client),
                    connection::hook_status(&client, 30),
                    connection::users(&client),
                );
                let labels = labels
                    .map(|entries| entries.into_iter().map(settings::LabelRow::from).collect());
                (request, config, labels, auto_add, hooks, users)
            },
            |(request, config, labels, auto_add, hooks, users)| Message::SettingsLoaded {
                request,
                config,
                labels,
                auto_add,
                hooks,
                users,
            },
        )
    }

    fn settings_loaded(
        &mut self,
        request: u64,
        config: Result<connection::ConfigSnapshot, String>,
        labels: Result<Vec<settings::LabelRow>, String>,
        auto_add: Result<Vec<settings::AutoAddStatusRow>, String>,
        hooks: Result<connection::HookStatus, String>,
        users: Result<Vec<settings::UserRow>, String>,
    ) -> Task<Message> {
        if request != self.settings_request {
            return Task::none();
        }
        self.settings.loading = false;
        match config {
            Ok(snapshot) => {
                match self.settings.apply_snapshot(
                    &snapshot.toml,
                    snapshot.revision,
                    snapshot.env_locked,
                ) {
                    Ok(()) => {
                        self.settings.message =
                            i18n::t_fmt("Loaded revision {}", &[&snapshot.revision.to_string()]);
                    }
                    Err(error) => self.settings.error = Some(error),
                }
            }
            Err(error) => self.settings.error = Some(error),
        }
        match labels {
            Ok(rows) => self.settings.set_rows(rows),
            Err(error) => {
                if self.settings.error.is_none() {
                    self.settings.error = Some(format!("labels: {error}"));
                }
            }
        }
        match auto_add {
            Ok(rows) => self.settings.autoadd_status = rows,
            Err(error) => {
                if self.settings.error.is_none() {
                    self.settings.error = Some(format!("autoadd: {error}"));
                }
            }
        }
        match hooks {
            Ok(status) => {
                self.settings.hook_pending = status.pending;
                self.settings.hook_runs = status.runs;
            }
            Err(error) => {
                if self.settings.error.is_none() {
                    self.settings.error = Some(format!("hooks: {error}"));
                }
            }
        }
        match users {
            Ok(rows) => self.settings.users.apply_rows(rows),
            Err(error) => {
                // A viewer cannot list users; that is not a modal-wide error.
                self.settings.users.error = Some(error);
            }
        }
        if let Some(client) = self.client.clone() {
            return Task::perform(
                async move { connection::audit(&client, 20).await },
                Message::AuditLoaded,
            );
        }
        Task::none()
    }

    /// Reloads the user list and the audit trail after an action.
    fn reload_users(&mut self) -> Task<Message> {
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        let audit_client = client.clone();
        Task::batch([
            Task::perform(
                async move { connection::users(&client).await },
                Message::UsersLoaded,
            ),
            Task::perform(
                async move { connection::audit(&audit_client, 20).await },
                Message::AuditLoaded,
            ),
        ])
    }

    /// Runs one user action against the name in the form.
    fn user_action(&mut self, action: UserAction) -> Task<Message> {
        let Some(client) = self.client.clone() else {
            self.settings.users.error = Some(i18n::t("Not connected").to_owned());
            return Task::none();
        };
        let name = self.settings.users.name.trim().to_owned();
        if name.is_empty() {
            self.settings.users.error = Some(i18n::t("Name required").to_owned());
            return Task::none();
        }
        let password = self.settings.users.password.clone();
        let role = if self.settings.users.role.is_empty() {
            "viewer".to_owned()
        } else {
            self.settings.users.role.clone()
        };
        self.settings.users.error = None;
        Task::perform(
            async move {
                match action {
                    UserAction::Add => connection::create_user(&client, &name, &role, &password)
                        .await
                        .map(Some),
                    UserAction::Password => {
                        connection::set_user_password(&client, &name, &password)
                            .await
                            .map(|()| None)
                    }
                    UserAction::Role => connection::set_user_role(&client, &name, &role)
                        .await
                        .map(|()| None),
                    UserAction::Token => connection::rotate_user_token(&client, &name)
                        .await
                        .map(Some),
                    UserAction::Delete => {
                        connection::delete_user(&client, &name).await.map(|()| None)
                    }
                }
            },
            Message::UserActionDone,
        )
    }

    fn load_disks(&mut self) -> Task<Message> {
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        Task::perform(
            async move { connection::storage(&client).await },
            Message::DisksLoaded,
        )
    }

    fn load_rss(&mut self) -> Task<Message> {
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        Task::perform(
            async move { connection::rss_status(&client).await },
            Message::RssLoaded,
        )
    }

    fn load_notify_status(&mut self) -> Task<Message> {
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        Task::perform(
            async move { connection::notification_status(&client).await },
            Message::NotifyStatusLoaded,
        )
    }

    fn send_notification_test(&mut self) -> Task<Message> {
        let Some(client) = self.client.clone() else {
            self.settings.error = Some("Not connected".to_owned());
            return Task::none();
        };
        self.settings.error = None;
        self.settings.message = "Queueing a test delivery...".to_owned();
        Task::perform(
            async move { connection::send_test_notification(&client).await },
            Message::NotifyTested,
        )
    }

    fn load_hook_status(&mut self) -> Task<Message> {
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        Task::perform(
            async move { connection::hook_status(&client, 30).await },
            Message::HooksStatusLoaded,
        )
    }

    fn load_auto_add_status(&mut self) -> Task<Message> {
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        Task::perform(
            async move { connection::auto_add_status(&client).await },
            Message::AutoAddStatusLoaded,
        )
    }

    fn run_auto_add_scan(&mut self) -> Task<Message> {
        if self.settings.loading {
            return Task::none();
        }
        let Some(client) = self.client.clone() else {
            self.settings.error = Some("Not connected".to_owned());
            return Task::none();
        };
        self.settings.loading = true;
        self.settings.error = None;
        self.settings.message = "Scanning watch directories...".to_owned();
        Task::perform(
            async move { connection::scan_auto_add(&client, "").await },
            Message::AutoAddScanned,
        )
    }

    fn save_settings(&mut self) -> Task<Message> {
        if self.settings.loading {
            return Task::none();
        }
        let Some(client) = self.client.clone() else {
            self.settings.error = Some("Not connected".to_owned());
            return Task::none();
        };
        let toml = match self.settings.render() {
            Ok(toml) => toml,
            Err(error) => {
                self.settings.error = Some(error);
                return Task::none();
            }
        };
        self.settings.loading = true;
        self.settings.error = None;
        let revision = self.settings.revision;
        let request = self.settings_request;
        Task::perform(
            async move {
                let sent = toml.clone();
                (
                    request,
                    sent,
                    connection::set_config(&client, &toml, revision).await,
                )
            },
            |(request, toml, result)| Message::SettingsSaved {
                request,
                toml,
                result,
            },
        )
    }

    fn settings_saved(
        &mut self,
        request: u64,
        toml: String,
        result: Result<u64, String>,
    ) -> Task<Message> {
        if request != self.settings_request {
            return Task::none();
        }
        self.settings.loading = false;
        match result {
            Ok(revision) => {
                self.settings.revision = revision;
                self.settings.raw = toml;
                self.settings.baseline = self.settings.form.clone();
                self.settings.autoadd_baseline = self.settings.autoadd.clone();
                self.settings.hooks_baseline = self.settings.hooks.clone();
                self.settings.scheduler_baseline = self.settings.scheduler.clone();
                self.settings.notify_baseline = self.settings.notify.clone();
                self.settings.error = None;
                self.settings.message = format!("Saved revision {revision}");
                Task::batch([self.refresh_page(), self.load_labels()])
            }
            Err(error) => {
                self.settings.error = Some(error);
                self.settings.message = "Save failed; Reload re-reads the live document".to_owned();
                Task::none()
            }
        }
    }

    fn load_labels(&mut self) -> Task<Message> {
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        Task::perform(
            async move {
                connection::labels(&client).await.map(|entries| {
                    entries
                        .into_iter()
                        .map(settings::LabelRow::from)
                        .collect::<Vec<_>>()
                })
            },
            Message::LabelsLoaded,
        )
    }

    fn labels_loaded(&mut self, result: Result<Vec<settings::LabelRow>, String>) -> Task<Message> {
        match result {
            Ok(rows) => self.settings.set_rows(rows),
            Err(error) => {
                self.status = format!("Cannot load labels: {error}");
            }
        }
        Task::none()
    }

    fn save_label(&mut self) -> Task<Message> {
        if self.settings.loading {
            return Task::none();
        }
        let label = match self.settings.label_form.to_label() {
            Ok(label) => label,
            Err(error) => {
                self.settings.error = Some(error);
                return Task::none();
            }
        };
        let create = self.settings.label_new || self.settings.label_selected.is_none();
        if create
            && self
                .settings
                .labels
                .iter()
                .any(|row| row.label.name == label.name)
        {
            self.settings.error = Some(format!("A label named {:?} already exists", label.name));
            return Task::none();
        }
        let Some(client) = self.client.clone() else {
            self.settings.error = Some("Not connected".to_owned());
            return Task::none();
        };
        let count = self
            .settings
            .current_label()
            .map_or(0, |row| row.torrent_count);
        // An existing label may be renamed; the daemon moves the assignments
        // over and drops the old definition.
        let old_name = if create {
            String::new()
        } else {
            self.settings.label_selected.clone().unwrap_or_default()
        };
        self.settings.loading = true;
        self.settings.error = None;
        Task::perform(
            async move { connection::save_label(&client, label, create, &old_name).await },
            move |result| Message::LabelSaved { count, result },
        )
    }

    fn label_saved(&mut self, count: u32, result: Result<ProtoLabel, String>) -> Task<Message> {
        self.settings.loading = false;
        match result {
            Ok(label) => {
                self.settings.message = format!("Saved label {}", label.name);
                self.settings.upsert_row(label, count);
                Task::batch([self.load_labels(), self.refresh_page()])
            }
            Err(error) => {
                self.settings.error = Some(error);
                Task::none()
            }
        }
    }

    fn delete_label(&mut self) -> Task<Message> {
        if self.settings.loading {
            return Task::none();
        }
        let Some(name) = self.settings.label_selected.clone() else {
            return Task::none();
        };
        let Some(client) = self.client.clone() else {
            self.settings.error = Some("Not connected".to_owned());
            return Task::none();
        };
        self.settings.loading = true;
        self.settings.error = None;
        let sent = name.clone();
        Task::perform(
            async move { connection::delete_label(&client, &name).await },
            move |result| Message::LabelDeleted {
                name: sent.clone(),
                result,
            },
        )
    }

    fn label_deleted(&mut self, name: String, result: Result<u32, String>) -> Task<Message> {
        self.settings.loading = false;
        match result {
            Ok(cleared) => {
                self.settings.remove_row(&name);
                if self.label_filter == name {
                    self.label_filter.clear();
                }
                self.settings.message =
                    format!("Deleted label {name}; cleared {cleared} assignment(s)");
                Task::batch([self.load_labels(), self.refresh_page()])
            }
            Err(error) => {
                self.settings.error = Some(error);
                Task::none()
            }
        }
    }

    fn assign_label(&mut self, choice: Option<String>) -> Task<Message> {
        self.modal = None;
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        let ids: Vec<u64> = self.selected.iter().copied().collect();
        if ids.is_empty() {
            return Task::none();
        }
        let label = choice.unwrap_or_default();
        self.status = format!("Assigning label to {} torrent(s)...", ids.len());
        Task::perform(
            async move {
                let mut applied = 0;
                let mut errors = Vec::new();
                for id in ids {
                    match connection::assign_label(&client, id, &label).await {
                        Ok(_) => applied += 1,
                        Err(error) => errors.push(error),
                    }
                }
                if errors.is_empty() {
                    Ok(applied)
                } else {
                    Err(errors.join("; "))
                }
            },
            Message::LabelsAssigned,
        )
    }

    fn labels_assigned(&mut self, result: Result<usize, String>) -> Task<Message> {
        match result {
            Ok(count) => self.status = format!("Label applied to {count} torrent(s)"),
            Err(error) => self.status = format!("Label update failed: {error}"),
        }
        Task::batch([self.refresh_page(), self.load_labels()])
    }

    fn clamp_modal_offset(&mut self) {
        let Some(modal) = self.modal else {
            return;
        };
        let (width, height) = modal.size();
        let margin = 8.0;
        let limit_x = ((self.window_width - width) / 2.0 - margin).max(0.0);
        let limit_y = ((self.window_height - height) / 2.0 - margin).max(0.0);
        self.modal_offset.0 = self.modal_offset.0.clamp(-limit_x, limit_x);
        self.modal_offset.1 = self.modal_offset.1.clamp(-limit_y, limit_y);
    }

    fn modal_overlay<'a>(
        &self,
        panel: Element<'a, Message>,
        size: (f32, f32),
    ) -> Element<'a, Message> {
        let (width, height) = size;
        let max_x = (self.window_width - width).max(0.0);
        let max_y = (self.window_height - height).max(0.0);
        let x = ((max_x / 2.0) + self.modal_offset.0).clamp(0.0, max_x);
        let y = ((max_y / 2.0) + self.modal_offset.1).clamp(0.0, max_y);
        let layer = container(
            column![
                vertical_space().height(y),
                row![horizontal_space().width(x), panel],
            ]
            .width(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_theme: &iced::Theme| container::Style {
            background: Some(Color::from_rgba(0.0, 0.0, 0.0, 0.45).into()),
            ..container::Style::default()
        });
        // `opaque` keeps the wheel from reaching the table behind the modal
        // once the panel's own scrollable is at its end.
        iced::widget::opaque(mouse_area(layer).on_press(Message::ModalBackdrop))
    }

    fn settings_view(&self) -> Element<'_, Message> {
        let settings = &self.settings;
        let rail = container(
            column![
                text(i18n::t("SETTINGS"))
                    .size(10)
                    .color(theme::text_muted())
                    .font(theme::semibold()),
                WidgetColumn::with_children(
                    Tab::ALL
                        .into_iter()
                        .map(|tab| settings_tab(tab, settings.tab == tab))
                        .collect::<Vec<Element<Message>>>(),
                )
                .spacing(2),
                vertical_space(),
                if settings.loading {
                    Element::from(
                        text(i18n::t("loading…"))
                            .size(11)
                            .color(theme::text_muted()),
                    )
                } else {
                    Element::from(text("").size(1))
                },
            ]
            .spacing(8),
        )
        .width(Length::Fixed(176.0))
        .height(Length::Fill);

        let body: Element<Message> = match settings.tab {
            Tab::Connection => self.settings_connection_view(),
            Tab::Session => self.settings_session_view(),
            Tab::AutoAdd => self.settings_auto_add_view(),
            Tab::Hooks => self.settings_hooks_view(),
            Tab::Scheduler => self.settings_scheduler_view(),
            Tab::Notifications => self.settings_notifications_view(),
            Tab::Storage => self.settings_storage_view(),
            Tab::Labels => self.settings_labels_view(),
            Tab::Rss => self.settings_rss_view(),
            Tab::Users => self.settings_users_view(),
            Tab::Appearance => self.settings_appearance_view(),
        };
        // These tabs are plain forms; without a scroll they overflow the
        // modal body and their labels fall outside the clipped viewport.
        let body: Element<Message> = if matches!(
            settings.tab,
            Tab::Connection | Tab::Session | Tab::Scheduler | Tab::Appearance
        ) {
            // Bottom padding keeps the last field off the scroll edge.
            scrollable(container(body).padding(iced::Padding {
                top: 0.0,
                right: 0.0,
                bottom: 12.0,
                left: 0.0,
            }))
            .height(Length::Fill)
            .into()
        } else {
            body
        };
        let dirty = settings.dirty_tab(settings.tab);

        let mut summary = text("")
            .size(11)
            .color(theme::text_muted())
            .width(Length::Fill);
        if let Some(error) = &settings.error {
            summary = text(error.clone())
                .size(11)
                .color(theme::error())
                .width(Length::Fill);
        } else if !settings.message.is_empty() {
            summary = text(settings.message.clone())
                .size(11)
                .color(theme::text_secondary())
                .width(Length::Fill);
        } else if dirty {
            summary = text(i18n::t("Unsaved changes; Reload discards them"))
                .size(11)
                .color(theme::queued())
                .width(Length::Fill);
        }

        let save = match settings.tab {
            Tab::Labels => Message::LabelSave,
            Tab::Connection
            | Tab::Session
            | Tab::AutoAdd
            | Tab::Hooks
            | Tab::Scheduler
            | Tab::Notifications
            | Tab::Storage => Message::SettingsSave,
            Tab::Rss | Tab::Users => Message::SettingsSave,
            Tab::Appearance => Message::SettingsSave,
        };
        let can_save = !settings.loading
            && match settings.tab {
                Tab::Labels => settings.label_new || settings.label_selected.is_some(),
                Tab::Connection
                | Tab::Session
                | Tab::AutoAdd
                | Tab::Hooks
                | Tab::Scheduler
                | Tab::Notifications
                | Tab::Storage => true,
                Tab::Rss => true,
                Tab::Users => false,
                Tab::Appearance => false,
            };
        let (reload_label, reload_message) = ("Reload", Message::SettingsReload);
        let reload_enabled = !settings.loading;
        let save_label = "Save";
        let footer = row![
            summary,
            danger_button(reload_label, reload_message, reload_enabled),
            action_button(save_label, save, can_save),
        ]
        .spacing(8)
        .align_y(iced::Alignment::Center);

        let content = column![
            text(settings.tab.label()).size(16).font(theme::semibold()),
            text(settings.tab.hint())
                .size(11)
                .color(theme::text_muted()),
            // Right inset: the body's scrollbar must not cover the last
            // control of a row (it hid the Remove button's padding).
            container(body).height(Length::Fill).padding(iced::Padding {
                top: 6.0,
                right: 10.0,
                bottom: 0.0,
                left: 0.0,
            }),
            footer,
        ]
        .spacing(6)
        .width(Length::Fill)
        .height(Length::Fill);

        let body = row![
            rail,
            container(content)
                .padding([0, 14])
                .width(Length::Fill)
                .height(Length::Fill),
        ]
        .height(Length::Fill);

        modal_panel(Modal::Settings, body.into())
    }

    fn settings_connection_view(&self) -> Element<'_, Message> {
        let form = &self.settings.form;
        let placeholder = |field| match field {
            ConfigField::Bind => i18n::t("127.0.0.1:50051 (default)"),
            ConfigField::ListenPort => i18n::t("0 = engine default"),
            _ => i18n::t("daemon default"),
        };
        let field = |field| {
            settings_field_sized(
                &self.settings,
                form,
                field,
                placeholder(field),
                Length::Fixed(220.0),
            )
        };
        let wide = |field| {
            settings_field_sized(
                &self.settings,
                form,
                field,
                placeholder(field),
                Length::Fixed(320.0),
            )
        };
        let narrow = |field| {
            settings_field_sized(
                &self.settings,
                form,
                field,
                placeholder(field),
                Length::Fixed(110.0),
            )
        };
        column![
            row![wide(ConfigField::DataDir), wide(ConfigField::DownloadDir)].spacing(10),
            row![field(ConfigField::Bind), narrow(ConfigField::ListenPort)].spacing(10),
            checkbox(
                settings::NetworkFlag::RandomPort.label(),
                form.network_flag(settings::NetworkFlag::RandomPort),
            )
            .on_toggle(|value| {
                Message::SettingsNetworkFlag(settings::NetworkFlag::RandomPort, value)
            })
            .size(12)
            .text_size(12),
            row![
                action_button(
                    i18n::t("Test port"),
                    Message::SettingsTestPort,
                    self.client.is_some(),
                ),
                port_test_line(self.port_test.as_ref()),
            ]
            .spacing(12)
            .align_y(iced::Alignment::Center),
            portmap_line(self.server_status.as_ref()),
            detail_row(
                i18n::t("Daemon RAM"),
                self.server_status.as_ref().map_or_else(
                    || "—".to_owned(),
                    |status| format_size(status.process_rss_bytes),
                ),
                theme::text_secondary(),
            ),
            detail_row(
                i18n::t("Daemon cache"),
                self.server_status.as_ref().map_or_else(
                    || "—".to_owned(),
                    |status| format_size(status.process_cache_bytes),
                ),
                theme::text_secondary(),
            ),
            text(i18n::t(
                "Seeding keeps the torrents' file cache resident. The daemon's RAM and its cgroup's file cache are shown here and in the status bar; watch them next to the other services on the host."
            ))
            .size(10)
            .color(theme::text_muted()),
            text(i18n::t("Network"))
                .size(12)
                .font(theme::semibold())
                .color(theme::text()),
            row![
                field(ConfigField::ProxyType),
                wide(ConfigField::ProxyHost),
                narrow(ConfigField::ProxyPort),
            ]
            .spacing(10),
            row![
                field(ConfigField::ProxyUsername),
                field(ConfigField::ProxyPassword),
            ]
            .spacing(10),
            row![field(ConfigField::Encryption)].spacing(10),
            checkbox(
                settings::NetworkFlag::ProxyPeerConnections.label(),
                form.network_flag(settings::NetworkFlag::ProxyPeerConnections),
            )
            .on_toggle(|value| Message::SettingsNetworkFlag(
                settings::NetworkFlag::ProxyPeerConnections,
                value
            ))
            .size(12)
            .text_size(12),
            checkbox(
                settings::NetworkFlag::Upnp.label(),
                form.network_flag(settings::NetworkFlag::Upnp),
            )
            .on_toggle(|value| Message::SettingsNetworkFlag(settings::NetworkFlag::Upnp, value))
            .size(12)
            .text_size(12),
            checkbox(
                settings::NetworkFlag::Natpmp.label(),
                form.network_flag(settings::NetworkFlag::Natpmp),
            )
            .on_toggle(|value| Message::SettingsNetworkFlag(settings::NetworkFlag::Natpmp, value))
            .size(12)
            .text_size(12),
            checkbox(
                settings::NetworkFlag::Dht.label(),
                form.network_flag(settings::NetworkFlag::Dht),
            )
            .on_toggle(|value| Message::SettingsNetworkFlag(settings::NetworkFlag::Dht, value))
            .size(12)
            .text_size(12),
            checkbox(
                settings::NetworkFlag::Pex.label(),
                form.network_flag(settings::NetworkFlag::Pex),
            )
            .on_toggle(|value| Message::SettingsNetworkFlag(settings::NetworkFlag::Pex, value))
            .size(12)
            .text_size(12),
            checkbox(
                settings::NetworkFlag::Lsd.label(),
                form.network_flag(settings::NetworkFlag::Lsd),
            )
            .on_toggle(|value| Message::SettingsNetworkFlag(settings::NetworkFlag::Lsd, value))
            .size(12)
            .text_size(12),
            row![
                text(i18n::t_fmt(
                    "Blocklist: {} ranges",
                    &[&self
                        .server_status
                        .as_ref()
                        .map_or(0, |status| status.blocklist_ranges)
                        .to_string()]
                ))
                .size(11)
                .color(theme::text_secondary()),
                action_button(
                    i18n::t("Refresh blocklist"),
                    Message::SettingsRefreshBlocklist,
                    true,
                ),
            ]
            .spacing(10)
            .align_y(iced::Alignment::Center),
            detail_row(
                i18n::t("Profile"),
                self.config.active.clone().unwrap_or_else(|| "—".to_owned()),
                theme::text_muted()
            ),
            detail_row(
                i18n::t("Client config"),
                self.config_path.display().to_string(),
                theme::text_muted()
            ),
        ]
        .spacing(8)
        .into()
    }

    fn settings_session_view(&self) -> Element<'_, Message> {
        let form = &self.settings.form;
        let field = |field| {
            settings_field_sized(
                &self.settings,
                form,
                field,
                "0 = unlimited",
                Length::Fixed(210.0),
            )
        };
        column![
            row![
                field(ConfigField::DownloadRateLimit),
                field(ConfigField::UploadRateLimit),
            ]
            .spacing(10),
            row![field(ConfigField::ActiveLimit)].spacing(10),
            checkbox(
                i18n::t("Treat newly added torrents as complete (seed mode)"),
                form.seed_mode
            )
            .on_toggle(Message::SettingsSeedMode)
            .size(14)
            .text_size(12),
            checkbox(i18n::t("Add new torrents paused"), form.add_paused)
                .on_toggle(Message::SettingsAddPaused)
                .size(14)
                .text_size(12),
            checkbox(
                i18n::t("Apply the configured active limits (queue)"),
                form.queue_enabled
            )
            .on_toggle(Message::SettingsQueueEnabled)
            .size(14)
            .text_size(12),
        ]
        .spacing(10)
        .max_width(560.0)
        .into()
    }

    fn settings_auto_add_view(&self) -> Element<'_, Message> {
        let settings = &self.settings;
        let rows: Vec<Element<Message>> = settings
            .autoadd
            .rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let selected = settings.autoadd_selected == Some(index);
                let status = settings
                    .autoadd_status
                    .iter()
                    .find(|status| status.path == row.path.trim());
                let detail: Element<Message> = match status {
                    Some(status) if !status.last_error.is_empty() => {
                        text(status.last_error.clone())
                            .size(10)
                            .color(theme::error())
                            .into()
                    }
                    Some(status) => text(status.summary())
                        .size(10)
                        .color(theme::text_muted())
                        .into(),
                    None if row.enabled => text(i18n::t("not scanned yet"))
                        .size(10)
                        .color(theme::text_muted())
                        .into(),
                    None => text(i18n::t("disabled"))
                        .size(10)
                        .color(theme::text_muted())
                        .into(),
                };
                let path = if row.path.trim().is_empty() {
                    "(no path)".to_owned()
                } else {
                    row.path.trim().to_owned()
                };
                let label = if row.label.trim().is_empty() {
                    String::new()
                } else {
                    format!("#{}", row.label.trim())
                };
                button(
                    column![
                        row![
                            text(glyph::TAG).font(icons::solid()).size(11.0).color(
                                if row.enabled {
                                    theme::primary()
                                } else {
                                    theme::text_muted()
                                }
                            ),
                            text(path).size(12),
                            horizontal_space(),
                            text(label).size(10).color(theme::text_muted()),
                        ]
                        .spacing(8)
                        .align_y(iced::Alignment::Center),
                        detail,
                    ]
                    .spacing(2),
                )
                .on_press(Message::AutoAddSelected(index))
                .width(Length::Fill)
                .padding([5, 8])
                .style(move |_theme: &iced::Theme, _status| button::Style {
                    background: Some(
                        if selected {
                            theme::surface()
                        } else {
                            theme::bg_secondary()
                        }
                        .into(),
                    ),
                    text_color: if selected {
                        theme::text()
                    } else {
                        theme::text_secondary()
                    },
                    border: iced::Border {
                        color: if selected {
                            theme::primary()
                        } else {
                            theme::bg_secondary()
                        },
                        width: 0.0,
                        radius: 4.0.into(),
                    },
                    ..button::Style::default()
                })
                .into()
            })
            .collect();

        let list = column![
            row![
                text(i18n::t("Watch directories"))
                    .size(12)
                    .font(theme::semibold()),
                horizontal_space(),
                action_button(i18n::t("Add"), Message::AutoAddAdd, !settings.loading),
                action_button(
                    i18n::t("Remove"),
                    Message::AutoAddRemove,
                    settings.autoadd_selected.is_some() && !settings.loading,
                ),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
            container(
                scrollable(WidgetColumn::with_children(rows).spacing(2)).height(Length::Fill)
            )
            .height(Length::Fill),
        ]
        .spacing(6)
        .width(Length::Fixed(330.0))
        .height(Length::Fill);

        let editor: Element<Message> = if settings.selected_watch().is_some() {
            self.auto_add_editor_view()
        } else {
            column![
                text(i18n::t("Select a watch directory, or add one."))
                    .size(12)
                    .color(theme::text_muted()),
            ]
            .into()
        };

        let added: u32 = settings
            .autoadd_status
            .iter()
            .map(|status| status.added)
            .sum();
        let pending: u32 = settings
            .autoadd_status
            .iter()
            .map(|status| status.pending)
            .sum();
        let invalid: u32 = settings
            .autoadd_status
            .iter()
            .map(|status| status.invalid)
            .sum();
        let deferred: u32 = settings
            .autoadd_status
            .iter()
            .map(|status| status.deferred)
            .sum();
        let totals = text(i18n::t_fmt(
            "{} added · {} pending · {} invalid · {} deferred",
            &[
                &added.to_string(),
                &pending.to_string(),
                &invalid.to_string(),
                &deferred.to_string(),
            ],
        ))
        .size(11)
        .color(theme::text_muted());

        let scan_row = row![
            totals,
            horizontal_space(),
            action_button(
                i18n::t("Scan now"),
                Message::AutoAddScanNow,
                !settings.loading,
            ),
        ]
        .spacing(8)
        .align_y(iced::Alignment::Center);

        // Drilled in: one watch directory owns the content area.
        if settings.autoadd_editor_open && settings.selected_watch().is_some() {
            let title = settings
                .selected_watch()
                .map(|row| {
                    if row.path.trim().is_empty() {
                        i18n::t("Watch directory").to_owned()
                    } else {
                        row.path.trim().to_owned()
                    }
                })
                .unwrap_or_else(|| i18n::t("Watch directory").to_owned());
            return column![
                settings_back_header(title, Message::AutoAddEditorClose),
                scrollable(editor).height(Length::Fill),
                scan_row,
            ]
            .spacing(6)
            .height(Length::Fill)
            .into();
        }

        column![scrollable(column![list, scan_row].spacing(12)).height(Length::Fill),]
            .height(Length::Fill)
            .into()
    }

    fn auto_add_editor_view(&self) -> Element<'_, Message> {
        let settings = &self.settings;
        let Some(row) = settings.selected_watch() else {
            return text("").size(1).into();
        };
        let mut editor = column![
            watch_field_view(row, WatchField::Path, "/data/watch"),
            row![
                watch_field_view(row, WatchField::Label, "movies"),
                watch_field_view(row, WatchField::SavePath, "session default"),
            ]
            .spacing(8),
            row![
                checkbox(i18n::t("Enabled"), row.enabled)
                    .on_toggle(Message::AutoAddEnabled)
                    .size(14)
                    .text_size(12),
                checkbox(i18n::t("Add paused"), row.add_paused)
                    .on_toggle(Message::AutoAddPaused)
                    .size(14)
                    .text_size(12),
            ]
            .spacing(16),
            column![
                text(i18n::t("After adding"))
                    .size(11)
                    .color(theme::text_muted()),
                row![
                    watch_action(SuccessAction::Delete, row.on_success),
                    watch_action(SuccessAction::Keep, row.on_success),
                    watch_action(SuccessAction::Move, row.on_success),
                ]
                .spacing(6),
            ]
            .spacing(3),
        ]
        .spacing(10);
        editor = editor.push(watch_field_view(row, WatchField::MinFree, "0 (disabled)"));
        if row.on_success == SuccessAction::Move {
            editor = editor.push(watch_field_view(
                row,
                WatchField::MoveTo,
                "/data/watch/done",
            ));
        }
        editor.max_width(560.0).into()
    }

    fn settings_hooks_view(&self) -> Element<'_, Message> {
        let settings = &self.settings;
        let rows: Vec<Element<Message>> = settings
            .hooks
            .rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let selected = settings.hooks_selected == Some(index);
                let command = row
                    .command
                    .rsplit('/')
                    .next()
                    .filter(|name| !name.is_empty())
                    .unwrap_or("(no command)")
                    .to_owned();
                let detail = if row.enabled {
                    format!("{} · {}s", row.event.label(), row.timeout_secs)
                } else {
                    format!("{} · disabled", row.event.label())
                };
                button(
                    column![
                        row![
                            text(glyph::PLAY).font(icons::solid()).size(10.0).color(
                                if row.enabled {
                                    theme::primary()
                                } else {
                                    theme::text_muted()
                                }
                            ),
                            text(command).size(12),
                        ]
                        .spacing(8)
                        .align_y(iced::Alignment::Center),
                        text(detail).size(10).color(theme::text_muted()),
                    ]
                    .spacing(2),
                )
                .on_press(Message::HooksSelected(index))
                .width(Length::Fill)
                .padding([5, 8])
                .style(move |_theme: &iced::Theme, _status| button::Style {
                    background: Some(
                        if selected {
                            theme::surface()
                        } else {
                            theme::bg_secondary()
                        }
                        .into(),
                    ),
                    text_color: if selected {
                        theme::text()
                    } else {
                        theme::text_secondary()
                    },
                    border: iced::Border {
                        color: if selected {
                            theme::primary()
                        } else {
                            theme::bg_secondary()
                        },
                        width: 0.0,
                        radius: 4.0.into(),
                    },
                    ..button::Style::default()
                })
                .into()
            })
            .collect();

        let list = column![
            row![
                text(i18n::t("Hooks")).size(12).font(theme::semibold()),
                horizontal_space(),
                action_button(i18n::t("Add"), Message::HooksAdd, !settings.loading),
                action_button(
                    i18n::t("Remove"),
                    Message::HooksRemove,
                    settings.hooks_selected.is_some() && !settings.loading,
                ),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
            container(
                scrollable(WidgetColumn::with_children(rows).spacing(2)).height(Length::Fill)
            )
            .height(Length::Fill),
        ]
        .spacing(6)
        .width(Length::Fixed(300.0))
        .height(Length::Fill);

        let editor: Element<Message> = if settings.selected_hook().is_some() {
            self.hook_editor_view()
        } else {
            column![
                text(i18n::t("Select a hook, or add one."))
                    .size(12)
                    .color(theme::text_muted()),
            ]
            .into()
        };

        let runs: Vec<Element<Message>> = settings
            .hook_runs
            .iter()
            .map(|run| {
                let color = if run.timed_out || !run.succeeded {
                    theme::error()
                } else {
                    theme::primary()
                };
                let mut entry = column![text(run.summary()).size(11).color(color)].spacing(1);
                if let Some(detail) = run.detail() {
                    entry = entry.push(
                        text(detail.lines().next().unwrap_or_default().to_owned())
                            .size(10)
                            .color(theme::text_muted()),
                    );
                }
                entry.into()
            })
            .collect();
        let runs_section = column![
            row![
                text(i18n::t("Recent runs"))
                    .size(12)
                    .font(theme::semibold()),
                horizontal_space(),
                text(format!("{} pending", settings.hook_pending))
                    .size(10)
                    .color(theme::text_muted()),
                container(action_button(
                    i18n::t("Refresh"),
                    Message::HooksRefresh,
                    !settings.loading,
                ))
                .width(Length::Fixed(96.0)),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
            container(
                scrollable(WidgetColumn::with_children(runs).spacing(3)).height(Length::Fill)
            )
            .height(Length::Fixed(170.0)),
        ]
        .spacing(4);

        // Drilled in: one hook owns the content area.
        if settings.hooks_editor_open && settings.selected_hook().is_some() {
            let title = settings
                .selected_hook()
                .map(|row| {
                    if row.command.trim().is_empty() {
                        i18n::t("Hook").to_owned()
                    } else {
                        row.command.trim().to_owned()
                    }
                })
                .unwrap_or_else(|| i18n::t("Hook").to_owned());
            return column![
                settings_back_header(title, Message::HooksEditorClose),
                scrollable(editor).height(Length::Fill),
                runs_section,
            ]
            .spacing(6)
            .height(Length::Fill)
            .into();
        }

        column![scrollable(column![list, runs_section].spacing(12)).height(Length::Fill),]
            .height(Length::Fill)
            .into()
    }

    fn hook_editor_view(&self) -> Element<'_, Message> {
        let settings = &self.settings;
        let Some(row) = settings.selected_hook() else {
            return text("").size(1).into();
        };
        column![
            hook_field_view(row, HookField::Command, "/usr/local/bin/notify"),
            hook_field_view(row, HookField::Args, "{id} {name} {path} {infohash} {label}"),
            column![
                text(i18n::t("Event")).size(11).color(theme::text_muted()),
                row![
                    hook_event_toggle(HookEvent::Added, row.event),
                    hook_event_toggle(HookEvent::Finished, row.event),
                    hook_event_toggle(HookEvent::Removed, row.event),
                    hook_event_toggle(HookEvent::Error, row.event),
                    hook_event_toggle(HookEvent::DiskLow, row.event),
                    hook_event_toggle(HookEvent::DiskOk, row.event),
                ]
                .spacing(6),
            ]
            .spacing(3),
            row![
                hook_field_view(row, HookField::Timeout, "60"),
                column![
                    text(i18n::t("Options")).size(11).color(theme::text_muted()),
                    row![
                        checkbox(i18n::t("Run through shell"), row.shell)
                            .on_toggle(Message::HooksShell)
                            .size(14)
                            .text_size(12),
                        checkbox(i18n::t("Enabled"), row.enabled)
                            .on_toggle(Message::HooksEnabled)
                            .size(14)
                            .text_size(12),
                    ]
                    .spacing(12),
                ]
                .spacing(3)
                .width(Length::Fill),
            ]
            .spacing(8),
            text(i18n::t("Hooks are at-least-once: a crash replays the event, so make the command idempotent. The event is acknowledged after every matching hook finished."))
                .size(10)
                .color(theme::text_muted()),
        ]
        .spacing(10)
        .max_width(560.0)
        .into()
    }

    fn settings_scheduler_view(&self) -> Element<'_, Message> {
        let form = &self.settings.scheduler;
        let days = [
            i18n::t("Mon"),
            i18n::t("Tue"),
            i18n::t("Wed"),
            i18n::t("Thu"),
            i18n::t("Fri"),
            i18n::t("Sat"),
            i18n::t("Sun"),
        ];
        let mut rows: Vec<Element<Message>> = Vec::with_capacity(7);
        for (day, label) in days.iter().enumerate() {
            let mut cells: Vec<Element<Message>> = Vec::with_capacity(24);
            for (hour, level) in form.grid[day].iter().enumerate() {
                cells.push(scheduler_cell(day, hour, *level));
            }
            rows.push(
                row![
                    text(*label)
                        .size(10)
                        .color(theme::text_muted())
                        .width(Length::Fixed(32.0)),
                    WidgetRow::with_children(cells).spacing(1),
                ]
                .spacing(4)
                .align_y(iced::Alignment::Center)
                .into(),
            );
        }
        // One header cell per grid column, so "06" sits exactly above the
        // sixth cell instead of drifting with spacer widths.
        let header_cells: Vec<Element<Message>> = (0..24)
            .map(|hour| {
                let label = match hour {
                    0 => "00",
                    6 => "06",
                    12 => "12",
                    18 => "18",
                    23 => "23",
                    _ => "",
                };
                container(text(label).size(9).color(theme::text_muted()))
                    .width(Length::Fixed(15.0))
                    .center_x(Length::Fixed(15.0))
                    .into()
            })
            .collect();
        let header = row![
            text("").width(Length::Fixed(32.0)),
            WidgetRow::with_children(header_cells).spacing(1),
        ]
        .spacing(4);

        let field = |field: SchedulerField, label: &'static str| {
            let value = match field {
                SchedulerField::DownloadLimit => form.download_rate_limit.clone(),
                SchedulerField::UploadLimit => form.upload_rate_limit.clone(),
                SchedulerField::ActiveDownloads => form.active_downloads.clone(),
                SchedulerField::ActiveSeeds => form.active_seeds.clone(),
            };
            column![
                text(label).size(11).color(theme::text_muted()),
                text_input("0", &value)
                    .style(muted_input_style)
                    .padding([4, 8])
                    .size(12)
                    .width(Length::Fixed(150.0))
                    .on_input(move |text| Message::SchedulerField(field, text)),
            ]
            .spacing(3)
        };

        column![
            row![
                checkbox(i18n::t("Enabled"), form.enabled)
                    .on_toggle(Message::SchedulerEnabled)
                    .size(14)
                    .text_size(12),
                checkbox(i18n::t("Red pauses seeding too"), form.pause_seeding)
                    .on_toggle(Message::SchedulerPauseSeeding)
                    .size(14)
                    .text_size(12),
            ]
            .spacing(16),
            row![
                field(
                    SchedulerField::DownloadLimit,
                    i18n::t("Yellow download limit (KiB/s)")
                ),
                field(
                    SchedulerField::UploadLimit,
                    i18n::t("Yellow upload limit (KiB/s)")
                ),
                field(SchedulerField::ActiveDownloads, "Max active downloads"),
                field(SchedulerField::ActiveSeeds, "Max seeding torrents"),
            ]
            .spacing(8),
            text(i18n::t(
                "Monday first. Click a cell to cycle green → yellow → red."
            ))
            .size(10)
            .color(theme::text_muted()),
            header,
            WidgetColumn::with_children(rows).spacing(1),
            text(i18n::t_fmt(
                "{} non-green hour(s) · green = session defaults, yellow = limits, red = scheduler pause",
                &[&form.marked_cells().to_string()],
            ))
            .size(10)
            .color(theme::text_muted()),
        ]
        .spacing(8)
        .into()
    }

    fn settings_notifications_view(&self) -> Element<'_, Message> {
        let settings = &self.settings;
        let notify = &settings.notify;

        let webhook_rows: Vec<Element<Message>> = notify
            .webhooks
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let selected = settings.notify_selected == Some(index);
                let host = row
                    .url
                    .split_once("://")
                    .map_or(row.url.as_str(), |(_, rest)| rest)
                    .split('/')
                    .next()
                    .unwrap_or("")
                    .to_owned();
                let display = if host.is_empty() {
                    "(no URL)".to_owned()
                } else {
                    host
                };
                let detail = if row.events.trim().is_empty() {
                    "all events".to_owned()
                } else {
                    row.events.clone()
                };
                notification_row(
                    display,
                    if row.enabled {
                        detail
                    } else {
                        format!("{detail} · disabled")
                    },
                    selected,
                    Message::NotifySelected(index),
                )
            })
            .collect();

        let telegram_rows: Vec<Element<Message>> = notify
            .telegram
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let selected = settings.notify_telegram == Some(index);
                let chat = if row.chat_id.trim().is_empty() {
                    "(no chat id)".to_owned()
                } else {
                    row.chat_id.trim().to_owned()
                };
                let detail = if row.events.trim().is_empty() {
                    "all events".to_owned()
                } else {
                    row.events.clone()
                };
                notification_row(
                    chat,
                    if row.enabled {
                        detail
                    } else {
                        format!("{detail} · disabled")
                    },
                    selected,
                    Message::NotifyTelegramSelected(index),
                )
            })
            .collect();

        let webhooks = column![
            row![
                text(i18n::t("Webhooks")).size(12).font(theme::semibold()),
                horizontal_space(),
                action_button(i18n::t("Add"), Message::NotifyAdd, !settings.loading),
                action_button(
                    i18n::t("Remove"),
                    Message::NotifyRemove,
                    settings.notify_selected.is_some() && !settings.loading,
                ),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
            WidgetColumn::with_children(webhook_rows).spacing(2),
        ]
        .spacing(6);

        let telegram = column![
            row![
                text("Telegram").size(12).font(theme::semibold()),
                horizontal_space(),
                action_button(
                    i18n::t("Add"),
                    Message::NotifyTelegramAdd,
                    !settings.loading
                ),
                action_button(
                    i18n::t("Remove"),
                    Message::NotifyTelegramRemove,
                    settings.notify_telegram.is_some() && !settings.loading,
                ),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
            WidgetColumn::with_children(telegram_rows).spacing(2),
        ]
        .spacing(6);

        let webhook_editor: Element<Message> =
            if let Some(row) = notify.selected(settings.notify_selected) {
                let field = |field: WebhookField, placeholder: &'static str| {
                    column![
                        text(field.label()).size(11).color(theme::text_muted()),
                        text_input(placeholder, row.text(field))
                            .style(muted_input_style)
                            .padding([4, 8])
                            .size(12)
                            .width(Length::Fill)
                            .on_input(move |value| Message::NotifyField(field, value)),
                    ]
                    .spacing(3)
                };
                column![
                    field(WebhookField::Url, "https://example.test/ferrent"),
                    field(WebhookField::Secret, "optional HMAC secret"),
                    row![
                        field(WebhookField::Events, "finished, error (empty = all)"),
                        field(WebhookField::Timeout, "5000"),
                    ]
                    .spacing(8),
                    checkbox(i18n::t("Channel enabled"), row.enabled)
                        .on_toggle(Message::NotifyWebhookEnabled)
                        .size(14)
                        .text_size(12),
                ]
                .spacing(8)
                .into()
            } else if let Some(row) = notify.selected_telegram(settings.notify_telegram) {
                let field = |field: settings::TelegramField, placeholder: &'static str| {
                    column![
                        text(field.label()).size(11).color(theme::text_muted()),
                        text_input(placeholder, row.text(field))
                            .style(muted_input_style)
                            .padding([4, 8])
                            .size(12)
                            .width(Length::Fill)
                            .on_input(move |value| Message::NotifyTelegramField(field, value)),
                    ]
                    .spacing(3)
                };
                column![
                    field(settings::TelegramField::Token, "123456:ABC-DEF"),
                    row![
                        field(settings::TelegramField::ChatId, "-1001234567890"),
                        field(settings::TelegramField::ThreadId, "optional topic id"),
                    ]
                    .spacing(8),
                    row![field(
                        settings::TelegramField::Events,
                        "finished, error (empty = all)"
                    ),],
                    action_button(
                        i18n::t("Find chat id"),
                        Message::NotifyTelegramFindChat,
                        !settings.loading,
                    ),
                    row![
                        field(settings::TelegramField::Label, "only this label"),
                        field(settings::TelegramField::Timeout, "5000"),
                    ]
                    .spacing(8),
                    field(settings::TelegramField::ApiBase, TELEGRAM_API_BASE),
                    column![
                        text(i18n::t("Delivery"))
                            .size(11)
                            .color(theme::text_muted()),
                        pick_list(
                            settings::DigestChoice::ALL,
                            Some(settings::DigestChoice::from_value(&row.digest)),
                            Message::NotifyDigest,
                        )
                        .text_size(12),
                    ]
                    .spacing(3),
                    checkbox(i18n::t("Channel enabled"), row.enabled)
                        .on_toggle(Message::NotifyTelegramEnabled)
                        .size(14)
                        .text_size(12),
                ]
                .spacing(8)
                .into()
            } else {
                column![
                    text(i18n::t("Select a webhook or a Telegram chat, or add one."))
                        .size(12)
                        .color(theme::text_muted())
                ]
                .into()
            };

        let digest = column![
            text(i18n::t("Digest and quiet hours (Telegram only)"))
                .size(11)
                .color(theme::text_muted()),
            row![].spacing(8),
            row![
                digest_field(DigestField::QuietStart, "23:00", notify),
                digest_field(DigestField::QuietEnd, "07:00", notify),
                digest_field(DigestField::Timezone, "Europe/Budapest", notify),
            ]
            .spacing(8),
            digest_field(DigestField::LabelFilter, "only this label", notify),
        ]
        .spacing(6);

        let smtp_field = |field: settings::SmtpField, placeholder: &'static str| {
            column![
                text(field.label()).size(11).color(theme::text_muted()),
                text_input(placeholder, notify.smtp_text(field))
                    .style(muted_input_style)
                    .padding([4, 8])
                    .size(12)
                    .width(Length::Fill)
                    .secure(field == settings::SmtpField::Password)
                    .on_input(move |value| Message::NotifySmtpField(field, value)),
            ]
            .spacing(3)
        };
        let smtp = column![
            checkbox(i18n::t("Send e-mail (SMTP)"), notify.smtp_enabled)
                .on_toggle(Message::NotifySmtpEnabled)
                .size(14)
                .text_size(12),
            row![
                smtp_field(settings::SmtpField::Host, "smtp.example.org"),
                smtp_field(settings::SmtpField::Port, "587"),
                smtp_field(settings::SmtpField::Tls, "starttls"),
            ]
            .spacing(8),
            row![
                smtp_field(settings::SmtpField::User, "user@example.org"),
                smtp_field(settings::SmtpField::Password, ""),
            ]
            .spacing(8),
            row![
                smtp_field(settings::SmtpField::From, "ferrent@example.org"),
                smtp_field(settings::SmtpField::To, "you@example.org, ops@example.org"),
            ]
            .spacing(8),
            smtp_field(settings::SmtpField::Events, "finished, error"),
            column![
                text(i18n::t("Delivery"))
                    .size(11)
                    .color(theme::text_muted()),
                pick_list(
                    settings::DigestChoice::ALL,
                    Some(settings::DigestChoice::from_value(&notify.smtp_digest)),
                    Message::NotifySmtpDigest,
                )
                .text_size(12),
            ]
            .spacing(3),
        ]
        .spacing(6)
        .max_width(560.0);

        let status = settings.notify_status.as_ref().map_or_else(
            || "outbox: -".to_owned(),
            |(pending, dead, channels, last_error)| {
                let mut text =
                    format!("outbox: {pending} pending · {dead} dead · {channels} channel(s)");
                if !last_error.is_empty() {
                    text.push_str(" · ");
                    text.push_str(last_error);
                }
                text
            },
        );

        let dead = settings
            .notify_status
            .as_ref()
            .map_or(0, |(_, dead, _, _)| *dead);

        let channel_open = settings.notify_editor_open
            && (notify.selected(settings.notify_selected).is_some()
                || notify.selected_telegram(settings.notify_telegram).is_some());
        if channel_open {
            let title = notify
                .selected(settings.notify_selected)
                .map(|row| {
                    let host = row
                        .url
                        .split_once("://")
                        .map_or(row.url.as_str(), |(_, rest)| rest)
                        .split('/')
                        .next()
                        .unwrap_or("");
                    if host.is_empty() {
                        i18n::t("Webhook").to_owned()
                    } else {
                        host.to_owned()
                    }
                })
                .or_else(|| {
                    notify
                        .selected_telegram(settings.notify_telegram)
                        .map(|row| {
                            let chat = row.chat_id.trim();
                            if chat.is_empty() {
                                "Telegram".to_owned()
                            } else {
                                chat.to_owned()
                            }
                        })
                })
                .unwrap_or_else(|| i18n::t("Channel").to_owned());
            return column![
                settings_back_header(title, Message::NotifyEditorClose),
                scrollable(
                    column![
                        webhook_editor,
                        text(i18n::t(
                            "Leave this page to reach the other channels and the global options."
                        ))
                        .size(10)
                        .color(theme::text_muted()),
                    ]
                    .spacing(10)
                )
                .height(Length::Fill),
            ]
            .spacing(6)
            .into();
        }

        // One scrolling page: the channel lists first, the global options
        // after them, instead of a second column squeezed beside the list.
        let page = column![
            checkbox(i18n::t("Notifications enabled"), notify.enabled)
                .on_toggle(Message::NotifyEnabled)
                .size(14)
                .text_size(12),
            webhooks,
            telegram,
            digest,
            smtp,
        ]
        .spacing(14);

        let status_row = row![
            text(status)
                .size(10)
                .color(theme::text_muted())
                .width(Length::Fill),
            container(danger_button(
                i18n::t("Clear dead"),
                Message::ClearDeadDeliveries,
                !settings.loading && dead > 0
            ))
            .width(Length::Fixed(110.0)),
            container(action_button(
                "Test",
                Message::NotifyTest,
                !settings.loading
            ))
            .width(Length::Fixed(80.0)),
        ]
        .spacing(8)
        .align_y(iced::Alignment::Center);

        column![scrollable(page).height(Length::Fill), status_row,]
            .spacing(8)
            .height(Length::Fill)
            .into()
    }

    fn settings_users_view(&self) -> Element<'_, Message> {
        let users = &self.settings.users;
        let dim = theme::text_muted();

        let mut list = column![].spacing(4);
        if users.rows.is_empty() {
            list = list.push(
                text(i18n::t("No users beyond the token file's admin"))
                    .size(11)
                    .color(dim),
            );
        }
        for user in &users.rows {
            let active = users.name == user.name;
            let mut marks = Vec::new();
            if user.has_token {
                marks.push(i18n::t("token"));
            }
            if user.has_password {
                marks.push(i18n::t("password"));
            }
            list = list.push(
                button(
                    row![
                        text(user.name.clone()).size(12),
                        text(user.role.clone()).size(11).color(dim),
                        horizontal_space(),
                        text(marks.join(" · ")).size(10).color(dim),
                    ]
                    .spacing(8)
                    .align_y(iced::Alignment::Center),
                )
                .on_press(Message::UserPicked(user.name.clone()))
                .width(Length::Fill)
                .padding([5, 8])
                .style(move |_theme: &iced::Theme, _status| button::Style {
                    background: Some(
                        if active {
                            theme::surface()
                        } else {
                            theme::bg_secondary()
                        }
                        .into(),
                    ),
                    text_color: if active {
                        theme::text()
                    } else {
                        theme::text_secondary()
                    },
                    border: iced::Border {
                        color: if active {
                            theme::primary()
                        } else {
                            theme::bg_secondary()
                        },
                        width: 0.0,
                        radius: 4.0.into(),
                    },
                    ..button::Style::default()
                }),
            );
        }

        let mut role_buttons: Vec<Element<Message>> =
            vec![text(i18n::t("Role")).size(11).color(dim).into()];
        role_buttons.extend(
            settings::UsersTab::ROLES
                .into_iter()
                .map(|role| {
                    let selected = users.role == role;
                    let label = if selected {
                        format!("● {role}")
                    } else {
                        role.to_owned()
                    };
                    button(text(label).size(11))
                        .on_press(Message::UserRole(role.to_owned()))
                        .padding([4, 8])
                        .style(move |_theme: &iced::Theme, _status| button::Style {
                            background: Some(
                                if selected {
                                    theme::primary()
                                } else {
                                    theme::bg_secondary()
                                }
                                .into(),
                            ),
                            text_color: if selected {
                                theme::bg()
                            } else {
                                theme::text_secondary()
                            },
                            border: iced::Border {
                                color: theme::border(),
                                width: 1.0,
                                radius: 4.0.into(),
                            },
                            ..button::Style::default()
                        })
                        .into()
                })
                .collect::<Vec<Element<Message>>>(),
        );
        let roles = WidgetRow::with_children(role_buttons)
            .spacing(6)
            .align_y(iced::Alignment::Center);

        let form = column![
            row![
                text_input(i18n::t("Name"), &users.name)
                    .on_input(|value| Message::UserField(UserField::Name, value))
                    .width(Length::Fixed(170.0)),
                text_input(i18n::t("Password"), &users.password)
                    .on_input(|value| Message::UserField(UserField::Password, value))
                    .secure(true)
                    .width(Length::Fixed(170.0)),
                roles,
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
            row![
                action_button(i18n::t("Add"), Message::UserAdd, users.has_name()),
                action_button(
                    i18n::t("Set password"),
                    Message::UserSetPassword,
                    users.has_name() && !users.password.is_empty()
                ),
                action_button(i18n::t("Set role"), Message::UserSetRole, users.has_name()),
                action_button(
                    i18n::t("New token"),
                    Message::UserRotateToken,
                    users.has_name()
                ),
                danger_button(i18n::t("Delete"), Message::UserDelete, users.has_name()),
                horizontal_space(),
            ]
            .spacing(8),
        ]
        .spacing(10);

        let issued: Element<Message> = if users.issued.is_empty() {
            text("").size(1).into()
        } else {
            row![
                text(i18n::t("Token (shown once)")).size(11).color(dim),
                text(users.issued.clone()).size(11),
            ]
            .spacing(8)
            .into()
        };
        let status: Element<Message> = if let Some(error) = &users.error {
            text(error.clone()).size(11).color(theme::error()).into()
        } else {
            text(users.message.clone())
                .size(11)
                .color(theme::text_secondary())
                .into()
        };

        let mut audit = column![].spacing(2);
        audit = audit.push(
            text(i18n::t("Recent actions"))
                .size(11)
                .color(dim)
                .font(theme::semibold()),
        );
        if users.audit.is_empty() {
            audit = audit.push(text(i18n::t("nothing recorded yet")).size(10).color(dim));
        }
        for entry in users.audit.iter().take(6) {
            audit = audit.push(
                text(format!(
                    "{}  {}  {}  {}",
                    audit_time(entry.at_unix),
                    entry.actor,
                    entry.action,
                    entry.target
                ))
                .size(10)
                .color(theme::text_secondary()),
            );
        }

        column![
            list,
            form,
            issued,
            status,
            audit,
            text(i18n::t(
                "A viewer reads, an operator controls torrents, an admin changes the config and the users."
            ))
            .size(10)
            .color(dim),
        ]
        .spacing(12)
        .into()
    }

    fn settings_rss_view(&self) -> Element<'_, Message> {
        let settings = &self.settings;
        let dim = theme::text_muted();

        let rows: Vec<Element<Message>> = settings
            .rss
            .rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let selected = settings.rss_selected == Some(index);
                let status = settings
                    .rss_feeds
                    .iter()
                    .find(|feed| feed.url == row.url.trim());
                let detail: Element<Message> = match status {
                    Some(feed) if !feed.error.is_empty() => text(feed.error.clone())
                        .size(10)
                        .color(theme::error())
                        .into(),
                    Some(feed) => text(i18n::t_fmt(
                        "{} added · {} seen · last poll {}",
                        &[
                            &feed.added.to_string(),
                            &feed.seen.to_string(),
                            &if feed.last_poll == 0 {
                                i18n::t("never").to_owned()
                            } else {
                                relative_epoch(feed.last_poll)
                            },
                        ],
                    ))
                    .size(10)
                    .color(dim)
                    .into(),
                    None if row.enabled => {
                        text(i18n::t("not polled yet")).size(10).color(dim).into()
                    }
                    None => text(i18n::t("disabled")).size(10).color(dim).into(),
                };
                let url = if row.url.trim().is_empty() {
                    i18n::t("(no URL)").to_owned()
                } else {
                    row.url.trim().to_owned()
                };
                let label = if row.label.trim().is_empty() {
                    String::new()
                } else {
                    format!("#{}", row.label.trim())
                };
                button(
                    column![
                        row![
                            text(glyph::RSS).font(icons::solid()).size(11.0).color(
                                if row.enabled {
                                    theme::primary()
                                } else {
                                    theme::text_muted()
                                }
                            ),
                            text(url).size(12),
                            horizontal_space(),
                            text(label).size(10).color(theme::text_muted()),
                        ]
                        .spacing(8)
                        .align_y(iced::Alignment::Center),
                        detail,
                    ]
                    .spacing(2),
                )
                .on_press(Message::RssSelected(index))
                .width(Length::Fill)
                .padding([5, 8])
                .style(move |_theme: &iced::Theme, _status| button::Style {
                    background: Some(
                        if selected {
                            theme::surface()
                        } else {
                            theme::bg_secondary()
                        }
                        .into(),
                    ),
                    text_color: if selected {
                        theme::text()
                    } else {
                        theme::text_secondary()
                    },
                    border: iced::Border {
                        color: if selected {
                            theme::primary()
                        } else {
                            theme::bg_secondary()
                        },
                        width: 0.0,
                        radius: 4.0.into(),
                    },
                    ..button::Style::default()
                })
                .into()
            })
            .collect();

        let list = column![
            row![
                text(i18n::t("RSS feeds")).size(12).font(theme::semibold()),
                horizontal_space(),
                row![
                    action_button(i18n::t("Add"), Message::RssAdd, !settings.loading),
                    danger_button(
                        i18n::t("Remove"),
                        Message::RssRemove,
                        settings.rss_selected.is_some() && !settings.loading,
                    ),
                ]
                .spacing(8),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
            WidgetColumn::with_children(rows).spacing(2),
        ]
        .spacing(6)
        .width(Length::Fill);

        // Drilled in: the editor owns the content area, like a settings panel.
        if settings.rss_editor_open && settings.selected_rss().is_some() {
            if settings.rss_rules_open {
                return column![
                    settings_back_header(i18n::t("RSS rules").to_owned(), Message::RssRulesClose,),
                    self.rss_rules_page(),
                ]
                .spacing(6)
                .height(Length::Fill)
                .into();
            }
            return column![
                settings_back_header(i18n::t("RSS feed").to_owned(), Message::RssEditorClose),
                scrollable(self.rss_editor_view()).height(Length::Fill),
            ]
            .spacing(6)
            .into();
        }

        let globals = column![
            text(i18n::t("General")).size(12).font(theme::semibold()),
            checkbox(i18n::t("Watcher enabled"), settings.rss.enabled)
                .on_toggle(Message::RssWatcherEnabled)
                .size(14)
                .text_size(12),
            column![
                text(i18n::t("Poll interval (s)")).size(11).color(dim),
                text_input(i18n::t("daemon default"), &settings.rss.poll_secs)
                    .style(muted_input_style)
                    .padding([4, 8])
                    .size(12)
                    .on_input(Message::RssPoll)
                    .width(Length::Fixed(160.0)),
            ]
            .spacing(2),
        ]
        .spacing(10);

        // One scrolling page: the list grows downward and the global options
        // follow it, instead of being pinned to the bottom of the panel.
        scrollable(column![list, globals].spacing(16))
            .height(Length::Fill)
            .into()
    }

    fn rss_editor_view(&self) -> Element<'_, Message> {
        let settings = &self.settings;
        let dim = theme::text_muted();
        let Some(row) = settings.selected_rss() else {
            return text("").size(1).into();
        };
        let mut editor = column![
            rss_field_view(row, RssField::Url, "https://example.org/feed.xml"),
            row![
                rss_field_view(row, RssField::Label, "movies"),
                rss_field_view(row, RssField::SavePath, "session default"),
            ]
            .spacing(8),
            rss_field_view(row, RssField::Filter, "2160p"),
            container(
                column![
                    row![
                        text(i18n::t_fmt("{} rules", &[&row.rules.len().to_string()]))
                            .size(11)
                            .color(theme::text_secondary()),
                        horizontal_space(),
                        action_button(i18n::t("Edit rules…"), Message::RssRulesOpen, true),
                    ]
                    .spacing(8)
                    .align_y(iced::Alignment::Center),
                    text(i18n::t(
                        "The first matching rule wins; an item matching none is skipped."
                    ))
                    .size(10)
                    .color(dim),
                ]
                .spacing(3),
            )
            .padding(8)
            .style(|_theme: &iced::Theme| container::Style {
                background: Some(theme::bg_secondary().into()),
                border: iced::Border {
                    color: theme::border(),
                    width: 1.0,
                    radius: 4.0.into(),
                },
                ..container::Style::default()
            }),
            checkbox(
                i18n::t("Links are torrents without a .torrent suffix"),
                row.links_are_torrents
            )
            .on_toggle(Message::RssLinksAreTorrents)
            .size(14)
            .text_size(12),
            row![
                checkbox(i18n::t("Enabled"), row.enabled)
                    .on_toggle(Message::RssFeedEnabled)
                    .size(14)
                    .text_size(12),
                action_button(
                    i18n::t("Preview"),
                    Message::RssPreview,
                    !settings.rss_preview_loading && !row.url.trim().is_empty(),
                ),
                horizontal_space(),
            ]
            .spacing(10)
            .align_y(iced::Alignment::Center),
        ]
        .spacing(10);

        if settings.rss_preview_loading {
            editor = editor.push(text(i18n::t("Downloading the feed…")).size(11).color(dim));
        }
        if let Some(error) = &settings.rss_preview_error {
            editor = editor.push(
                text(i18n::t_fmt("Preview failed: {}", &[error]))
                    .size(11)
                    .color(theme::error()),
            );
        }
        if let Some((total, items)) = &settings.rss_preview {
            let matched = items.iter().filter(|item| item.matched).count();
            editor = editor.push(
                text(i18n::t_fmt(
                    "{} items · {} would be added",
                    &[&total.to_string(), &matched.to_string()],
                ))
                .size(11)
                .color(theme::text_secondary()),
            );
            let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
            for item in items.iter().filter(|item| item.matched) {
                *counts.entry(item.rule_label.as_str()).or_default() += 1;
            }
            if !counts.is_empty() {
                let summary = counts
                    .iter()
                    .map(|(label, count)| {
                        if label.is_empty() {
                            format!("? {count}")
                        } else {
                            format!("{label} {count}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" · ");
                editor = editor.push(text(summary).size(10).color(theme::primary()));
            }
            let stale = settings
                .rss_preview_for
                .as_deref()
                .is_none_or(|signature| signature != row.preview_signature());
            editor = editor.push(
                text(if stale {
                    i18n::t("The feed changed; run the preview again.")
                } else {
                    " "
                })
                .size(10)
                .color(theme::queued()),
            );
            if items.is_empty() {
                editor = editor.push(text(i18n::t("No items in this feed.")).size(11).color(dim));
            } else {
                let rows: Vec<Element<Message>> = items
                    .iter()
                    .map(|item| {
                        let reason = if item.matched {
                            String::new()
                        } else if item.reason == "no rule" || item.reason == "filter" {
                            i18n::t("no rule matches").to_owned()
                        } else if row.links_are_torrents {
                            i18n::t("no download link").to_owned()
                        } else {
                            i18n::t("no .torrent link (turn on the link option above)").to_owned()
                        };
                        let rule = if !item.matched {
                            String::new()
                        } else if item.rule_index == 0 {
                            if item.rule_label.is_empty() {
                                String::new()
                            } else {
                                format!("→ {}", item.rule_label)
                            }
                        } else {
                            format!("#{} → {}", item.rule_index, item.rule_label)
                        };
                        let mut info = column![
                            text(&item.title).size(11).width(Length::Fill),
                            text(rule).size(10).color(theme::primary()),
                            text(&item.torrent_url)
                                .size(9)
                                .color(dim)
                                .width(Length::Fill),
                        ]
                        .spacing(1)
                        .width(Length::Fill);
                        if !reason.is_empty() {
                            info = info.push(text(reason).size(10).color(dim));
                        }
                        row![
                            text(if item.matched {
                                glyph::CHECK
                            } else {
                                glyph::CLOSE
                            })
                            .font(icons::solid())
                            .size(11.0)
                            .color(if item.matched {
                                theme::downloading()
                            } else {
                                dim
                            }),
                            info,
                        ]
                        .spacing(8)
                        .align_y(iced::Alignment::Center)
                        .into()
                    })
                    .collect();
                editor = editor.push(
                    container(
                        scrollable(WidgetColumn::with_children(rows).spacing(3))
                            .height(Length::Fixed(190.0)),
                    )
                    .padding([4, 0]),
                );
            }
        }

        // The editor page owns the full content width now; the preview list
        // no longer needs a narrow cap.
        editor.padding([0, 10]).into()
    }

    fn search_view(&self) -> Element<'_, Message> {
        let state = &self.search;
        let dim = theme::text_muted();
        let mut column = column![
            text(i18n::t("Search the indexers the daemon knows"))
                .size(12)
                .color(dim),
            row![
                text_input(i18n::t("Search text"), &state.query)
                    .on_input(Message::SearchQuery)
                    .on_submit(Message::SearchSubmit)
                    .padding(8)
                    .size(12)
                    .width(Length::Fill),
                button(text(i18n::t("Search")).size(12))
                    .on_press_maybe((!state.busy).then_some(Message::SearchSubmit))
                    .padding([6, 12]),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
        ]
        .spacing(10);

        if !state.message.is_empty() {
            column = column.push(text(&state.message).size(11).color(theme::error()));
        }
        for note in &state.errors {
            let line = format!("{}: {note}", i18n::t("Provider failed"));
            column = column.push(text(line).size(11).color(theme::queued()));
        }
        if state.busy {
            column = column.push(text(i18n::t("Searching...")).size(11).color(dim));
        }
        if state.hits.is_empty() {
            column = column.push(text(i18n::t("No hits yet")).size(11).color(dim));
            return column.into();
        }

        let mut list = column![].spacing(6);
        for (index, hit) in state.hits.iter().enumerate() {
            let added = state.added.contains(&index);
            let label = if added {
                i18n::t("Added")
            } else {
                i18n::t("Add")
            };
            let action = (!added && !state.busy).then_some(Message::SearchAdd(index));
            list = list.push(
                container(
                    row![
                        column![
                            text(&hit.title).size(12),
                            text(hit.meta()).size(10).color(dim),
                        ]
                        .spacing(2)
                        .width(Length::Fill),
                        button(text(label).size(11))
                            .on_press_maybe(action)
                            .padding([4, 10]),
                    ]
                    .spacing(8)
                    .align_y(iced::Alignment::Center),
                )
                .padding(8)
                .style(|_theme: &iced::Theme| container::Style {
                    background: Some(theme::surface().into()),
                    border: iced::Border {
                        color: theme::border(),
                        width: 1.0,
                        radius: 8.0.into(),
                    },
                    ..container::Style::default()
                }),
            );
        }
        column = column.push(scrollable(list).height(Length::Fill));
        column.into()
    }

    fn rss_rules_page(&self) -> Element<'_, Message> {
        let settings = &self.settings;
        let dim = theme::text_muted();
        let Some(row) = settings.selected_rss() else {
            return text(i18n::t("Select a feed first.")).size(12).into();
        };

        let mut choices = vec![settings::LabelChoice(String::new())];
        choices.extend(
            settings
                .labels
                .iter()
                .map(|entry| settings::LabelChoice(entry.label.name.clone())),
        );
        let fresh = settings
            .rss_preview_for
            .as_deref()
            .is_some_and(|signature| signature == row.preview_signature());
        let mut hits: BTreeMap<u32, usize> = BTreeMap::new();
        if fresh {
            if let Some((_, items)) = &settings.rss_preview {
                for item in items.iter().filter(|item| item.matched) {
                    *hits.entry(item.rule_index).or_default() += 1;
                }
            }
        }

        let rule_row = |index: usize, rule: &settings::RssRuleRow| -> Element<'_, Message> {
            let error = if rule.filter.trim().is_empty() {
                Some(i18n::t("needs a regex").to_owned())
            } else {
                rule.compile().err()
            };
            let hit = hits
                .get(&u32::try_from(index + 1).unwrap_or(u32::MAX))
                .copied()
                .unwrap_or(0);
            let up = (index > 0).then_some(Message::RssRuleMove(index, -1));
            let down = (index + 1 < row.rules.len()).then_some(Message::RssRuleMove(index, 1));
            let mut line = column![
                row![
                    text(format!("#{}", index + 1))
                        .size(10)
                        .color(dim)
                        .width(Length::Fixed(22.0)),
                    text_input(i18n::t("title regex, e.g. \\[Film"), &rule.filter)
                        .id(text_input::Id::new(format!(
                            "rss-rule-{index}-{}",
                            row.url.trim()
                        )))
                        .style(muted_input_style)
                        .padding([4, 8])
                        .size(12)
                        .on_input(move |value| Message::RssRuleFilter(index, value))
                        .width(Length::Fill),
                    pick_list(
                        choices.clone(),
                        Some(settings::LabelChoice(rule.label.clone())),
                        move |choice| Message::RssRuleLabel(index, choice.0),
                    )
                    .text_size(12)
                    .padding([4, 6])
                    .width(Length::Fixed(170.0)),
                    text(if fresh {
                        format!("{hit}")
                    } else {
                        "–".to_owned()
                    })
                    .size(10)
                    .color(if hit > 0 { theme::primary() } else { dim })
                    .width(Length::Fixed(28.0)),
                    icon_action(
                        glyph::ARROW_UP,
                        Message::RssRuleMove(index, -1),
                        up.is_some()
                    ),
                    icon_action(
                        glyph::ARROW_DOWN,
                        Message::RssRuleMove(index, 1),
                        down.is_some()
                    ),
                    icon_action(glyph::TRASH, Message::RssRuleRemove(index), true),
                ]
                .spacing(6)
                .align_y(iced::Alignment::Center)
            ];
            if let Some(error) = error {
                line = line.push(text(error).size(10).color(theme::error()));
            }
            line.into()
        };

        let rules: Vec<Element<Message>> = row
            .rules
            .iter()
            .enumerate()
            .map(|(index, rule)| rule_row(index, rule))
            .collect();

        let mut list = column![].spacing(6);
        if rules.is_empty() {
            list = list.push(
                text(i18n::t(
                    "No rules yet: every torrent of this feed gets the feed label.",
                ))
                .size(11)
                .color(dim),
            );
        } else {
            list = list.push(
                text(i18n::t("Hits come from the last preview of this feed."))
                    .size(10)
                    .color(dim),
            );
            for rule in rules {
                list = list.push(rule);
            }
        }

        let body = column![
            row![
                text(if row.url.trim().is_empty() {
                    i18n::t("(no URL)").to_owned()
                } else {
                    row.url.trim().to_owned()
                })
                .size(11)
                .color(theme::text_secondary()),
                horizontal_space(),
                text(i18n::t_fmt(
                    "{} rules · first match wins",
                    &[&row.rules.len().to_string()]
                ))
                .size(10)
                .color(dim),
            ]
            .align_y(iced::Alignment::Center),
            scrollable(list).height(Length::Fill),
            row![
                action_button(i18n::t("Add rule"), Message::RssRuleAdd, true),
                horizontal_space(),
            ]
            .spacing(8),
        ]
        .spacing(10)
        .height(Length::Fill);
        body.into()
    }

    fn settings_appearance_view(&self) -> Element<'_, Message> {
        let dim = theme::text_muted();
        let active = self.config.theme.as_deref().unwrap_or("dark");
        let swatches = [
            "#e5484d", "#f76b15", "#ffb224", "#46a758", "#12a594", "#0090ff", "#8e4ec6", "#6e7681",
        ];
        let mut picks: Vec<Element<Message>> = Vec::with_capacity(swatches.len());
        for hex in swatches {
            let color = parse_hex(hex).unwrap_or(theme::primary());
            let selected = self.config.accent.as_deref() == Some(hex);
            picks.push(
                button(text("").size(1))
                    .on_press(Message::AccentChosen(hex.to_owned()))
                    .width(Length::Fixed(30.0))
                    .height(Length::Fixed(30.0))
                    .padding(0)
                    .style(move |_theme: &iced::Theme, _status| button::Style {
                        background: Some(color.into()),
                        text_color: theme::text(),
                        border: iced::Border {
                            color: if selected {
                                theme::text()
                            } else {
                                theme::border()
                            },
                            width: if selected { 2.0 } else { 1.0 },
                            radius: 5.0.into(),
                        },
                        ..button::Style::default()
                    })
                    .into(),
            );
        }
        let pill =
            |label: &'static str, selected: bool, message: Message| -> Element<'_, Message> {
                button(text(label).size(12))
                    .on_press(message)
                    .padding([6, 14])
                    // A fixed height keeps "Dark" and "Magyar" the same size:
                    // the row otherwise grows with the text's descenders.
                    .height(Length::Fixed(28.0))
                    .style(move |_theme: &iced::Theme, _status| button::Style {
                        background: Some(
                            if selected {
                                theme::primary()
                            } else {
                                accent_soft()
                            }
                            .into(),
                        ),
                        text_color: if selected { theme::bg() } else { theme::text() },
                        border: iced::Border {
                            color: theme::primary(),
                            width: 1.0,
                            radius: 6.0.into(),
                        },
                        ..button::Style::default()
                    })
                    .into()
            };
        let choice = |label: &'static str, name: &'static str| {
            pill(label, active == name, Message::ThemeChosen(name.to_owned()))
        };
        let lang_choice = |label: &'static str, code: &'static str| {
            pill(
                label,
                i18n::lang().code() == code,
                Message::LanguageChosen(code.to_owned()),
            )
        };
        column![
            text(i18n::t("Theme")).size(11).color(dim),
            row![
                choice(i18n::t("Dark"), "dark"),
                choice(i18n::t("Light"), "light"),
            ]
            .spacing(8),
            text(i18n::t("Language")).size(11).color(dim),
            row![lang_choice("Magyar", "hu"), lang_choice("English", "en"),].spacing(8),
            text(i18n::t("Accent")).size(11).color(dim),
            row(picks).spacing(8),
            text(i18n::t(
                "Changes apply immediately and are saved to gui.toml."
            ))
            .size(10)
            .color(dim),
        ]
        .spacing(10)
        .max_width(520.0)
        .into()
    }

    fn settings_storage_view(&self) -> Element<'_, Message> {
        let settings = &self.settings;
        let storage = &settings.storage;

        let mut disks = column![row![
            text(i18n::t("MOUNT"))
                .size(10)
                .color(theme::text_muted())
                .width(Length::FillPortion(4)),
            text(i18n::t("FS"))
                .size(10)
                .color(theme::text_muted())
                .width(Length::FillPortion(2)),
            text(i18n::t("FREE / TOTAL"))
                .size(10)
                .color(theme::text_muted())
                .width(Length::FillPortion(3)),
            text(i18n::t("TORRENTS"))
                .size(10)
                .color(theme::text_muted())
                .width(Length::FillPortion(2)),
            text(i18n::t("STATUS"))
                .size(10)
                .color(theme::text_muted())
                .width(Length::FillPortion(2)),
            text(i18n::t("ZONES"))
                .size(10)
                .color(theme::text_muted())
                .width(Length::FillPortion(2)),
        ]]
        .spacing(4);
        if settings.storage_disks.is_empty() {
            disks = disks.push(
                text(i18n::t("Connect and open this tab to see the filesystems."))
                    .size(11)
                    .color(theme::text_muted()),
            );
        }
        for disk in &settings.storage_disks {
            disks = disks.push(
                row![
                    text(disk.mount.clone())
                        .size(11)
                        .width(Length::FillPortion(4)),
                    text(disk.fs.clone())
                        .size(11)
                        .color(theme::text_muted())
                        .width(Length::FillPortion(2)),
                    text(format!(
                        "{} / {}",
                        format_size(disk.free),
                        format_size(disk.total)
                    ))
                    .size(11)
                    .width(Length::FillPortion(3)),
                    text(disk.torrents.to_string())
                        .size(11)
                        .width(Length::FillPortion(2)),
                    text(if disk.low { "LOW" } else { "ok" })
                        .size(11)
                        .color(if disk.low {
                            theme::error()
                        } else {
                            theme::text_muted()
                        })
                        .width(Length::FillPortion(2)),
                    text(disk.zones.len().to_string())
                        .size(11)
                        .width(Length::FillPortion(2)),
                ]
                .spacing(4),
            );
        }

        let flags = row![
            checkbox(i18n::t("Guard enabled"), storage.enabled)
                .on_toggle(Message::StorageEnabled)
                .size(14)
                .text_size(12),
            checkbox(i18n::t("Allow low add"), storage.on_low_notify)
                .on_toggle(Message::StorageOnLow)
                .size(14)
                .text_size(12),
            checkbox(
                i18n::t("Require room for the payload"),
                storage.require_space
            )
            .on_toggle(Message::StorageRequireSpace)
            .size(14)
            .text_size(12),
        ]
        .spacing(14)
        .wrap();

        let number = |caption: &'static str, field: StorageField, width: f32| {
            column![
                text(i18n::t(caption)).size(10).color(theme::text_muted()),
                text_input("0", storage.text(field))
                    .style(muted_input_style)
                    .padding([4, 8])
                    .size(12)
                    .on_input(move |value| Message::StorageNumber(field, value))
                    .width(Length::Fixed(width)),
            ]
            .spacing(2)
        };
        let numbers = row![
            number("Minimum free (bytes)", StorageField::MinFree, 150.0),
            number("Recovery margin (bytes)", StorageField::Margin, 150.0),
            number("Poll (s)", StorageField::Poll, 80.0),
        ]
        .spacing(10);

        let mut zones = column![row![
            text(i18n::t("PATH"))
                .size(10)
                .color(theme::text_muted())
                .width(Length::FillPortion(6)),
            text(i18n::t("LABEL"))
                .size(10)
                .color(theme::text_muted())
                .width(Length::FillPortion(3)),
            text(i18n::t("STAGING"))
                .size(10)
                .color(theme::text_muted())
                .width(Length::FillPortion(2)),
            text(i18n::t("ON"))
                .size(10)
                .color(theme::text_muted())
                .width(Length::FillPortion(1)),
            text("").width(Length::FillPortion(1)),
        ]]
        .spacing(4);
        if storage.zones.is_empty() {
            zones = zones.push(
                text(i18n::t(
                    "No zones yet: add the label folders and one staging folder per disk.",
                ))
                .size(11)
                .color(theme::text_muted()),
            );
        }
        let label_names: Vec<String> = settings
            .labels
            .iter()
            .map(|row| row.label.name.clone())
            .collect();
        for (index, zone) in storage.zones.iter().enumerate() {
            let selected = settings.zone_selected == Some(index);
            let path = text_input("/mnt/usbhdd2/Filmek", &zone.path)
                .style(muted_input_style)
                .padding([4, 8])
                .size(12)
                .on_input(move |value| Message::ZonePath(index, value))
                .width(Length::FillPortion(6));
            let label: Element<Message> = if zone.staging {
                text(i18n::t("staging"))
                    .size(11)
                    .color(theme::text_muted())
                    .width(Length::FillPortion(3))
                    .into()
            } else {
                let mut options = label_names.clone();
                if !zone.label.is_empty() && !options.contains(&zone.label) {
                    options.push(zone.label.clone());
                }
                pick_list(
                    options,
                    (!zone.label.is_empty()).then(|| zone.label.clone()),
                    move |value| Message::ZoneLabel(index, value),
                )
                .text_size(12)
                .padding([4, 8])
                .width(Length::FillPortion(3))
                .into()
            };
            zones = zones.push(
                row![
                    path,
                    label,
                    checkbox("", zone.staging)
                        .on_toggle(move |value| Message::ZoneStaging(index, value))
                        .size(14)
                        .width(Length::FillPortion(2)),
                    checkbox("", zone.enabled)
                        .on_toggle(move |value| Message::ZoneEnabled(index, value))
                        .size(14)
                        .width(Length::FillPortion(1)),
                    button(
                        text(glyph::CLOSE.to_string())
                            .font(icons::solid())
                            .size(11.0),
                    )
                    .on_press(Message::ZoneRemove(index))
                    .padding([2, 8])
                    .style(if selected {
                        iced::widget::button::primary
                    } else {
                        iced::widget::button::text
                    }),
                ]
                .spacing(6)
                .align_y(iced::Alignment::Center),
            );
        }

        let body = column![
            text(i18n::t("Filesystems")).size(12).font(theme::medium()),
            disks,
            text(i18n::t("Guard")).size(12).font(theme::medium()),
            flags,
            numbers,
            row![
                text(i18n::t("Minimum free and margin apply per filesystem; the guard pauses writers only, never seeds."))
                    .size(10)
                    .color(theme::text_muted()),
            ],
            text(i18n::t("Zones")).size(12).font(theme::medium()),
            zones,
            row![action_button(i18n::t("Add zone"), Message::ZoneAdd, true)].spacing(8),
        ]
        .spacing(10);

        scrollable(body).height(Length::Fill).into()
    }

    /// The import page: source, filters, the candidate list and the
    /// selection. It is a full page because a library-sized preview does not
    /// fit in a settings form.
    fn import_view(&self) -> Element<'_, Message> {
        let state = &self.import;
        let dim = theme::text_muted();
        let connected = self.client.is_some();

        let labels_line: Element<Message> = if state.entries.is_empty() {
            text("").size(1).into()
        } else {
            text(i18n::t_fmt(
                "{} labels in the source",
                &[&state.labels.len().to_string()],
            ))
            .size(11)
            .color(dim)
            .into()
        };

        let source_card = container(
            column![
                row![
                    text(i18n::t("Source")).size(11).color(dim),
                    text("Deluge").size(12),
                    horizontal_space(),
                    text(i18n::t(
                        "More clients later: Transmission, uTorrent, qBittorrent."
                    ))
                    .size(10)
                    .color(dim),
                ]
                .spacing(8)
                .align_y(iced::Alignment::Center),
                row![
                    text_input("/var/lib/deluged/config/state", &state.state_dir)
                        .on_input(Message::ImportStateDir)
                        .padding([4, 8])
                        .size(12)
                        .width(Length::Fill),
                    text_input(
                        i18n::t("plugin config dir (empty: next to the state dir)"),
                        &state.config_dir
                    )
                    .on_input(Message::ImportConfigDir)
                    .padding([4, 8])
                    .size(12)
                    .width(Length::Fixed(220.0)),
                    action_button(
                        i18n::t("Preview"),
                        Message::ImportPreview,
                        connected && !state.loading,
                    ),
                ]
                .spacing(8)
                .align_y(iced::Alignment::Center),
                labels_line,
            ]
            .spacing(6),
        )
        .padding(10)
        .width(Length::Fill)
        .style(|_theme: &iced::Theme| container::Style {
            background: Some(theme::bg_secondary().into()),
            border: iced::Border {
                color: theme::border(),
                width: 1.0,
                radius: 5.0.into(),
            },
            ..container::Style::default()
        });

        let all = i18n::t("All").to_owned();
        let mut path_options: Vec<String> = vec![all.clone()];
        path_options.extend(state.save_paths().into_iter().map(|(path, _count)| path));
        let mut label_options: Vec<String> = vec![all.clone()];
        label_options.extend(state.used_labels().into_iter().map(|(label, _count)| label));
        let all_for_path = all.clone();
        let all_for_label = all.clone();

        let filters = column![
            row![
                text_input(i18n::t("name (regex)"), &state.filters.name)
                    .on_input(Message::ImportNameFilter)
                    .padding([4, 8])
                    .size(12)
                    .width(Length::Fill),
                text_input(i18n::t("tracker (regex)"), &state.filters.tracker)
                    .on_input(Message::ImportTrackerFilter)
                    .padding([4, 8])
                    .size(12)
                    .width(Length::Fill),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
            row![
                pick_list(
                    path_options,
                    Some(
                        state
                            .filters
                            .save_path
                            .clone()
                            .unwrap_or_else(|| all.clone())
                    ),
                    move |value| Message::ImportPathFilter(
                        (value != all_for_path).then_some(value)
                    ),
                )
                .text_size(12)
                .padding([4, 8])
                .width(Length::Fixed(260.0)),
                pick_list(
                    label_options,
                    Some(state.filters.label.clone().unwrap_or_else(|| all.clone())),
                    move |value| Message::ImportLabelFilter(
                        (value != all_for_label).then_some(value)
                    ),
                )
                .text_size(12)
                .padding([4, 8])
                .width(Length::Fixed(170.0)),
                checkbox(i18n::t("Only missing"), state.filters.only_missing)
                    .on_toggle(Message::ImportOnlyMissing)
                    .size(14.0)
                    .text_size(12),
                horizontal_space(),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
        ]
        .spacing(6);

        let error_line: Element<Message> = if let Some(error) = &state.error {
            text(error.clone()).size(11).color(theme::error()).into()
        } else if let Some(error) = &state.filter_error {
            text(error.clone()).size(11).color(theme::error()).into()
        } else if state.loading {
            text(i18n::t("Reading the source…"))
                .size(11)
                .color(dim)
                .into()
        } else if state.running {
            text(i18n::t("Importing…")).size(11).color(dim).into()
        } else {
            text("").size(1).into()
        };

        let header = row![
            text("").size(10).width(Length::Fixed(28.0)),
            text(i18n::t("Name"))
                .size(10)
                .color(dim)
                .width(Length::Fill),
            text(i18n::t("Size"))
                .size(10)
                .color(dim)
                .width(Length::Fixed(80.0)),
            text(i18n::t("Label"))
                .size(10)
                .color(dim)
                .width(Length::Fixed(110.0)),
            text(i18n::t("Save path"))
                .size(10)
                .color(dim)
                .width(Length::Fixed(210.0)),
            text(i18n::t("Tracker"))
                .size(10)
                .color(dim)
                .width(Length::Fixed(180.0)),
            text(i18n::t("Status"))
                .size(10)
                .color(dim)
                .width(Length::Fixed(70.0)),
        ]
        .spacing(8)
        .padding([4, 6]);

        let (start, rows) = state.window();
        let mut list = column![header].spacing(1);
        for entry in &rows {
            let checked = state.selected.contains(&entry.info_hash);
            let hash = entry.info_hash.clone();
            let tracker = entry
                .trackers
                .first()
                .map_or_else(String::new, |url| announce_host(url));
            let status: Element<Message> = if entry.already_present {
                text(i18n::t("present"))
                    .size(10)
                    .color(theme::downloading())
                    .into()
            } else {
                text("").size(10).into()
            };
            let row = row![
                checkbox("", checked)
                    .on_toggle(move |_| Message::ImportToggle(hash.clone()))
                    .size(14.0)
                    .width(Length::Fixed(28.0)),
                text(&entry.name).size(11).width(Length::Fill),
                text(import_size(entry.total_bytes))
                    .size(10)
                    .color(dim)
                    .width(Length::Fixed(80.0)),
                text(if entry.label.is_empty() {
                    "—".to_owned()
                } else {
                    entry.label.clone()
                })
                .size(10)
                .color(dim)
                .width(Length::Fixed(110.0)),
                text(if entry.save_path.is_empty() {
                    "—".to_owned()
                } else {
                    entry.save_path.clone()
                })
                .size(10)
                .color(dim)
                .width(Length::Fixed(210.0)),
                text(tracker)
                    .size(10)
                    .color(dim)
                    .width(Length::Fixed(180.0)),
                container(status).width(Length::Fixed(70.0)),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center)
            .padding([2, 6]);
            list = list.push(Element::from(row));
        }

        let filtered = state.filtered().len();
        let selected = state.selected.len();
        let end = (start + rows.len()).min(filtered);
        let summary = if state.entries.is_empty() {
            i18n::t("Run the preview to see what the import would add.").to_owned()
        } else {
            i18n::t_fmt(
                "{} torrents · {} matching · {} selected · {} already present",
                &[
                    &state.entries.len().to_string(),
                    &filtered.to_string(),
                    &selected.to_string(),
                    &state.present.to_string(),
                ],
            )
        };

        let pager: Element<Message> = if filtered > import::PAGE {
            row![
                action_button(
                    i18n::t("Previous"),
                    Message::ImportOffset(start.saturating_sub(import::PAGE)),
                    start > 0,
                ),
                text(format!("{}-{} / {filtered}", start + 1, end))
                    .size(10)
                    .color(dim),
                action_button(
                    i18n::t("Next"),
                    Message::ImportOffset(start + import::PAGE),
                    end < filtered,
                ),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center)
            .into()
        } else {
            text("").size(1).into()
        };

        let mut notes = column![].spacing(2);
        if let Some(outcome) = &state.outcome {
            let torrents = outcome.added + outcome.skipped + outcome.failed;
            if torrents == 0 {
                // A labels-only run: the label count is the whole outcome.
                notes = notes.push(
                    text(if outcome.labels_created > 0 {
                        i18n::t_fmt("{} labels created.", &[&outcome.labels_created.to_string()])
                    } else {
                        i18n::t("No new labels.").to_owned()
                    })
                    .size(11)
                    .color(theme::text_secondary()),
                );
            } else {
                if outcome.labels_created > 0 {
                    notes = notes.push(
                        text(i18n::t_fmt(
                            "{} labels created.",
                            &[&outcome.labels_created.to_string()],
                        ))
                        .size(11)
                        .color(theme::text_secondary()),
                    );
                }
                notes = notes.push(
                    text(i18n::t_fmt(
                        "Added {}, skipped {}, failed {}.",
                        &[
                            &outcome.added.to_string(),
                            &outcome.skipped.to_string(),
                            &outcome.failed.to_string(),
                        ],
                    ))
                    .size(11)
                    .color(theme::text_secondary()),
                );
            }
            for error in &outcome.errors {
                notes = notes.push(text(error).size(10).color(theme::error()));
            }
            // The outcome repeats the source warnings; only the new ones
            // (a selection outside the source) are worth a second line.
            for warning in &outcome.warnings {
                if !state.warnings.contains(warning) {
                    notes = notes.push(text(warning).size(10).color(theme::queued()));
                }
            }
        }
        for warning in &state.warnings {
            notes = notes.push(text(warning).size(10).color(theme::queued()));
        }

        column![
            source_card,
            filters,
            error_line,
            container(scrollable(list))
                .height(Length::Fill)
                .width(Length::Fill),
            pager,
            row![
                text(summary).size(10).color(dim),
                horizontal_space(),
                action_button(
                    i18n::t("Select all matching"),
                    Message::ImportSelectFiltered,
                    filtered > 0,
                ),
                action_button(
                    i18n::t("Clear selection"),
                    Message::ImportClearSelection,
                    selected > 0,
                ),
                action_button(
                    i18n::t("Import labels"),
                    Message::ImportLabels,
                    connected && !state.running,
                ),
                action_button(
                    i18n::t("Import paused"),
                    Message::ImportRun,
                    connected && !state.running && selected > 0,
                ),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
            container(scrollable(notes)).height(Length::Fixed(90.0)),
        ]
        .spacing(8)
        .padding([10, 14])
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    fn settings_labels_view(&self) -> Element<'_, Message> {
        let settings = &self.settings;
        let rows: Vec<Element<Message>> = settings
            .labels
            .iter()
            .map(|row| {
                let selected = settings.label_selected.as_deref() == Some(row.label.name.as_str());
                let dot = container(text("").size(1))
                    .width(Length::Fixed(8.0))
                    .height(Length::Fixed(8.0))
                    .style(move |_theme: &iced::Theme| container::Style {
                        background: Some(
                            settings::color_from_hex(&row.label.color)
                                .unwrap_or(theme::text_muted())
                                .into(),
                        ),
                        border: iced::Border {
                            color: theme::border(),
                            width: 0.0,
                            radius: 4.0.into(),
                        },
                        ..container::Style::default()
                    });
                button(
                    row![
                        dot,
                        text(row.label.name.clone()).size(12),
                        horizontal_space(),
                        text(row.torrent_count.to_string())
                            .size(11)
                            .color(theme::text_muted()),
                    ]
                    .spacing(8)
                    .align_y(iced::Alignment::Center),
                )
                .on_press(Message::LabelSelected(row.label.name.clone()))
                .width(Length::Fill)
                .padding([5, 8])
                .style(move |_theme: &iced::Theme, _status| button::Style {
                    background: Some(
                        if selected {
                            theme::surface()
                        } else {
                            theme::bg_secondary()
                        }
                        .into(),
                    ),
                    text_color: if selected {
                        theme::text()
                    } else {
                        theme::text_secondary()
                    },
                    border: iced::Border {
                        color: if selected {
                            theme::primary()
                        } else {
                            theme::bg_secondary()
                        },
                        width: 0.0,
                        radius: 4.0.into(),
                    },
                    ..button::Style::default()
                })
                .into()
            })
            .collect();

        let list = column![
            row![
                text(i18n::t("Labels")).size(12).font(theme::semibold()),
                horizontal_space(),
                action_button(i18n::t("New"), Message::LabelNew, !settings.loading),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
            container(
                scrollable(WidgetColumn::with_children(rows).spacing(2)).height(Length::Fill)
            )
            .height(Length::Fill),
        ]
        .spacing(6)
        .width(Length::Fixed(272.0))
        .height(Length::Fill);

        // Drilled in: the editor owns the content area.
        if settings.labels_editor_open && (settings.label_new || settings.label_selected.is_some())
        {
            let title = if settings.label_new {
                i18n::t("New label").to_owned()
            } else {
                settings
                    .label_selected
                    .clone()
                    .unwrap_or_else(|| i18n::t("Label").to_owned())
            };
            return column![
                settings_back_header(title, Message::LabelEditorClose),
                self.label_editor_view(),
            ]
            .spacing(6)
            .into();
        }

        column![list.width(Length::Fill)]
            .height(Length::Fill)
            .into()
    }

    fn label_editor_view(&self) -> Element<'_, Message> {
        let settings = &self.settings;
        let form = &settings.label_form;
        let name: Element<Message> = label_field_view(form, LabelField::Name, "movies", false);
        // Preset colours: the theme's accent family plus a few neutrals.
        let palette = [
            "#e5484d", "#f76b15", "#ffb224", "#46a758", "#12a594", "#0090ff", "#8e4ec6", "#6e7681",
        ];
        let mut swatches = row![].spacing(4);
        for hex in palette {
            let color = settings::color_from_hex(hex).unwrap_or(theme::text_muted());
            swatches = swatches.push(
                button("")
                    .on_press(Message::LabelField(LabelField::Color, hex.to_owned()))
                    .width(Length::Fixed(18.0))
                    .height(Length::Fixed(18.0))
                    .padding(0)
                    .style(move |_, _| iced::widget::button::Style {
                        background: Some(color.into()),
                        border: iced::border::rounded(4),
                        ..iced::widget::button::Style::default()
                    }),
            );
        }
        let editor = column![
            row![
                name,
                label_field_view(form, LabelField::Color, "#RRGGBB", false),
            ]
            .spacing(8),
            swatches,
            label_field_view(form, LabelField::MovePath, "/mnt/media/movies", false),
            row![
                label_field_view(form, LabelField::DownloadRateLimit, "0", false),
                label_field_view(form, LabelField::UploadRateLimit, "0", false),
            ]
            .spacing(8),
            row![
                label_field_view(form, LabelField::ConnectionsLimit, "0", false),
                label_field_view(form, LabelField::UploadSlotsLimit, "0", false),
            ]
            .spacing(8),
            label_field_view(
                form,
                LabelField::MatchTrackers,
                "tracker.example, other.example",
                false
            ),
            label_field_view(form, LabelField::MatchName, ".*\\.mkv", false),
        ]
        .spacing(8);

        let delete: Element<Message> = if settings.label_new {
            Element::from(text(""))
        } else if settings.confirming_delete {
            let count = settings.current_label().map_or(0, |row| row.torrent_count);
            row![
                text(i18n::t_fmt(
                    "Delete and clear {} assignment(s)?",
                    &[&count.to_string()]
                ))
                .size(11)
                .color(theme::queued())
                .width(Length::Fill),
                action_button(i18n::t("Cancel"), Message::LabelDeleteCancelled, true),
                danger_button(
                    i18n::t("Delete"),
                    Message::LabelDeleteConfirmed,
                    !settings.loading
                ),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center)
            .into()
        } else {
            row![
                horizontal_space(),
                danger_button(
                    i18n::t("Delete"),
                    Message::LabelDeleteRequested,
                    !settings.loading
                ),
            ]
            .into()
        };

        column![scrollable(column![editor, delete].spacing(12)).height(Length::Fill),]
            .spacing(10)
            .height(Length::Fill)
            .into()
    }

    fn set_label_view(&self) -> Element<'_, Message> {
        let current = self
            .selected_torrents
            .values()
            .next()
            .map(|torrent| torrent.label.clone())
            .unwrap_or_default();
        let mut rows: Vec<Element<Message>> = vec![label_choice(
            i18n::t("None").to_owned(),
            current.is_empty(),
            Message::ChooseLabel(None),
        )];
        rows.extend(self.settings.labels.iter().map(|row| {
            label_choice(
                row.label.name.clone(),
                current == row.label.name,
                Message::ChooseLabel(Some(row.label.name.clone())),
            )
        }));
        let body = column![
            text(i18n::t_fmt(
                "{} torrent(s) selected",
                &[&self.selected.len().to_string()]
            ))
            .size(12)
            .color(theme::text_secondary()),
            if self.settings.labels.is_empty() {
                Element::from(
                    text(i18n::t(
                        "No labels yet; create them under Settings → Labels.",
                    ))
                    .size(12),
                )
            } else {
                Element::from(
                    scrollable(WidgetColumn::with_children(rows).spacing(2)).height(Length::Fill),
                )
            },
            row![
                horizontal_space(),
                action_button(i18n::t("Cancel"), Message::CloseModal, true),
            ],
        ]
        .spacing(10)
        .height(Length::Fill);
        modal_panel(Modal::SetLabel, body.into())
    }

    fn rename_view(&self) -> Element<'_, Message> {
        let dim = theme::text_secondary();
        let mut rows: Vec<Element<Message>> = Vec::new();
        match &self.rename_files {
            None => rows.push(text(i18n::t("Loading files…")).size(12).color(dim).into()),
            Some(files) if files.is_empty() => rows.push(
                text(match &self.rename_error {
                    Some(error) => error.clone(),
                    None => i18n::t("No files reported.").to_owned(),
                })
                .size(12)
                .color(dim)
                .into(),
            ),
            Some(files) => {
                for (index, file) in files.iter().enumerate() {
                    let selected = self.rename_index == Some(index);
                    let label = if selected {
                        format!("▶ {}", file.path)
                    } else {
                        format!("   {}", file.path)
                    };
                    rows.push(
                        mouse_area(
                            text(label)
                                .size(11)
                                .color(if selected { theme::cyan() } else { dim })
                                .width(Length::Fill),
                        )
                        .on_press(Message::RenameFilePicked(index))
                        .into(),
                    );
                }
            }
        }
        let error: Element<Message> = match &self.rename_error {
            Some(error)
                if self
                    .rename_files
                    .as_ref()
                    .is_none_or(|files| !files.is_empty()) =>
            {
                text(error.clone()).size(10).color(theme::error()).into()
            }
            _ => text("").size(10).into(),
        };
        let body = column![
            text(i18n::t("Pick a file, then enter its new name."))
                .size(11)
                .color(dim),
            scrollable(WidgetColumn::with_children(rows).spacing(2)).height(Length::Fixed(190.0)),
            text(i18n::t("New name"))
                .size(11)
                .color(theme::text_muted()),
            text_input("new-name.ext", &self.rename_value)
                .on_input(Message::RenameValueChanged)
                .width(Length::Fill),
            error,
            row![
                horizontal_space(),
                action_button(i18n::t("Cancel"), Message::CloseModal, true),
                action_button(
                    i18n::t("Rename"),
                    Message::RenameConfirmed,
                    self.rename_index.is_some() && !self.rename_in_flight,
                ),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
        ]
        .spacing(8);
        modal_panel(Modal::Rename, body.into())
    }

    fn rename_torrent_view(&self) -> Element<'_, Message> {
        let dim = theme::text_secondary();
        let error: Element<Message> = match &self.rename_torrent_error {
            Some(error) => text(error.clone()).size(10).color(theme::error()).into(),
            None => text("").size(10).into(),
        };
        let body = column![
            text(i18n::t(
                "Renames the listing only: the payload and the file names stay as they are.",
            ))
            .size(11)
            .color(dim),
            text(i18n::t("New name"))
                .size(11)
                .color(theme::text_muted()),
            text_input("New name", &self.rename_torrent_value)
                .on_input(Message::RenameTorrentValueChanged)
                .width(Length::Fill),
            error,
            row![
                horizontal_space(),
                action_button(i18n::t("Cancel"), Message::CloseModal, true),
                action_button(
                    i18n::t("Rename"),
                    Message::RenameTorrentConfirmed,
                    !self.rename_torrent_in_flight,
                ),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
        ]
        .spacing(8);
        modal_panel(Modal::RenameTorrent, body.into())
    }

    fn add_torrent_view(&self) -> Element<'_, Message> {
        let mut labels: Vec<Element<Message>> = vec![label_choice(
            i18n::t("None").to_owned(),
            self.add_label.is_empty(),
            Message::AddLabelChanged(String::new()),
        )];
        labels.extend(self.settings.labels.iter().map(|row| {
            label_choice(
                row.label.name.clone(),
                self.add_label == row.label.name,
                Message::AddLabelChanged(row.label.name.clone()),
            )
        }));
        // "Zone" is the label-to-folder pair from Settings -> Storage; without
        // one the daemon falls back to its download directory, and the dialog
        // shows that path instead of a vague "daemon default".
        let target = self
            .add_target(&self.add_label)
            .unwrap_or_else(|| i18n::t("the daemon's download directory").to_owned());
        let warning: Element<Message> = if self.add_label.trim().is_empty() {
            text(i18n::t_fmt("No label: the payload goes to {}.", &[&target]))
                .size(10)
                .color(theme::queued())
                .into()
        } else if self.staging_for(&self.add_label).is_some() {
            // Both ends matter: the payload lands in the staging folder and the
            // completion move puts it into the label's library.
            let library = self
                .library_for(&self.add_label)
                .unwrap_or_else(|| i18n::t("no library zone").to_owned());
            text(i18n::t_fmt(
                "Staging: {} -> library on completion: {}",
                &[&target, &library],
            ))
            .size(10)
            .color(theme::text_muted())
            .into()
        } else {
            text(i18n::t_fmt(
                "No zone for this label yet: the payload lands in {}. Set one in Settings -> Storage.",
                &[&target],
            ))
            .size(10)
            .color(theme::queued())
            .into()
        };
        let body = column![
            text(i18n::t("Torrent file or magnet link"))
                .size(11)
                .color(theme::text_muted()),
            row![
                text_input("…/file.torrent or magnet:?xt=urn:btih:…", &self.add_path)
                    .on_input(Message::AddPathChanged)
                    .padding(6)
                    .size(12)
                    .width(Length::Fill),
                action_button("Create from folder…", Message::AddCreateFolder, false),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
            text("Name").size(11).color(theme::text_muted()),
            text_input("Torrent name", &self.add_name)
                .on_input(Message::AddNameChanged)
                .width(Length::Fill),
            text("Label").size(11).color(theme::text_muted()),
            scrollable(column(labels).spacing(2).width(Length::Fill))
                .width(Length::Fill)
                .height(Length::Fixed(120.0)),
            warning,
            text(i18n::t("Save path"))
                .size(11)
                .color(theme::text_muted()),
            text_input(self.add_hint.as_str(), &self.add_save_path)
                .on_input(Message::AddSavePathChanged)
                .width(Length::Fill),
            row![
                horizontal_space(),
                action_button(i18n::t("Cancel"), Message::CloseModal, true),
                action_button(
                    i18n::t("Add torrent"),
                    Message::AddConfirmed,
                    !self.add_in_flight,
                ),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
        ]
        .spacing(8);
        modal_panel(Modal::AddTorrent, body.into())
    }

    fn remove_view(&self) -> Element<'_, Message> {
        let count = self.selected.len();
        let bytes: u64 = self
            .selected_torrents
            .values()
            .map(|torrent| torrent.total_bytes)
            .sum();
        let body = column![
            text(format!(
                "Remove {count} torrent{}?",
                if count == 1 { "" } else { "s" }
            ))
            .size(13),
            text(format!(
                "{} of data on the daemon host.",
                format_size(bytes)
            ))
            .size(11)
            .color(theme::text_muted()),
            checkbox(
                i18n::t("Include downloaded files"),
                self.remove_delete_files,
            )
            .on_toggle(Message::ToggleRemoveFiles),
            row![
                horizontal_space(),
                action_button(i18n::t("Cancel"), Message::CloseModal, true),
                danger_button(i18n::t("Remove"), Message::RemoveConfirmed, true),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
        ]
        .spacing(10);
        modal_panel(Modal::Remove, body.into())
    }

    fn server_manager_view(&self) -> Element<'_, Message> {
        if self.server_editor {
            return self.server_editor_view();
        }
        let active = self.config.active.clone();
        let rows: Vec<Element<Message>> = self
            .server_rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let (icon, color, state, detail) = match (&row.status, &row.error) {
                    (Some(status), _) => (
                        glyph::CHECK,
                        theme::downloading(),
                        "available",
                        i18n::t_fmt(
                            "{} torrents · ↓ {} · ↑ {} · {} free",
                            &[
                                &status.torrent_count.to_string(),
                                &table::format_rate(status.download_rate),
                                &table::format_rate(status.upload_rate),
                                &format_size(status.free_space_bytes),
                            ],
                        ),
                    ),
                    (None, Some(error)) => (glyph::ERROR, theme::error(), "error", error.clone()),
                    (None, None) => (
                        glyph::HOURGLASS,
                        theme::queued(),
                        "checking",
                        i18n::t("querying the daemon…").to_owned(),
                    ),
                };
                let is_active = active.as_deref() == Some(row.name.as_str());
                let background = if is_active {
                    theme::surface()
                } else {
                    theme::bg_secondary()
                };
                let border = if is_active {
                    theme::primary()
                } else {
                    theme::border()
                };
                container(
                    row![
                        text(icon).font(icons::solid()).size(12.0).color(color),
                        column![
                            row![
                                text(row.name.clone()).size(13).font(theme::medium()),
                                text(row.server.clone()).size(11).color(theme::text_muted()),
                            ]
                            .spacing(8)
                            .align_y(iced::Alignment::Center),
                            row![
                                text(i18n::t(state)).size(11).color(color),
                                text(detail).size(11).color(theme::text_secondary()),
                            ]
                            .spacing(8),
                        ]
                        .width(Length::Fill)
                        .spacing(2),
                        small_action(
                            glyph::PLAY,
                            if is_active { "Reconnect" } else { "Connect" },
                            Message::ConnectServer(row.name.clone()),
                        ),
                        small_action(glyph::EDIT, "Edit", Message::SelectServer(index)),
                        small_danger(
                            glyph::TRASH,
                            "Delete",
                            Message::DeleteServer(row.name.clone()),
                        ),
                    ]
                    .spacing(8)
                    .align_y(iced::Alignment::Center),
                )
                .padding([7, 9])
                .width(Length::Fill)
                .style(move |_theme: &iced::Theme| container::Style {
                    background: Some(background.into()),
                    border: iced::Border {
                        color: border,
                        width: 1.0,
                        radius: 5.0.into(),
                    },
                    ..container::Style::default()
                })
                .into()
            })
            .collect();

        let footer = row![
            text(&self.server_message)
                .size(11)
                .color(theme::text_muted())
                .width(Length::Fill),
            small_action(glyph::REFRESH, "Refresh", Message::OpenServers),
            action_button(i18n::t("Add"), Message::NewServer, true),
            action_button(i18n::t("Close"), Message::CloseModal, true),
        ]
        .spacing(8)
        .align_y(iced::Alignment::Center);

        let mut list = WidgetColumn::with_children(rows).spacing(4);
        if self.server_rows.is_empty() {
            list = list.push(
                text(i18n::t("No saved servers yet; add one below."))
                    .size(11)
                    .color(theme::text_muted()),
            );
        }
        let body = column![scrollable(list).height(Length::Fill), footer,]
            .spacing(10)
            .height(Length::Fill);

        modal_panel(Modal::Servers, body.into())
    }

    /// The profile editor fills the modal body, like a drilled-in settings
    /// page; the list stays one back arrow away.
    fn server_editor_view(&self) -> Element<'_, Message> {
        let dim = theme::text_muted();
        let title = if self.server_editor_new {
            i18n::t("Add server")
        } else {
            i18n::t("Edit server")
        }
        .to_owned();
        let delete: Element<Message> = if self.server_editor_new {
            text("").size(1).into()
        } else {
            danger_button(
                i18n::t("Delete"),
                Message::DeleteServer(self.fields.name.clone()),
                !self.fields.name.trim().is_empty(),
            )
        };
        let test_label = if self.server_testing {
            "Testing…"
        } else {
            "Test"
        };
        let footer = row![
            delete,
            text(&self.server_message)
                .size(11)
                .color(dim)
                .width(Length::Fill),
            small_action(glyph::CHECK, test_label, Message::TestServer),
            action_button(i18n::t("Save"), Message::ServerSave, !self.server_testing),
        ]
        .spacing(8)
        .align_y(iced::Alignment::Center);

        let mut form = column![
            row![
                container(server_field(
                    "Name",
                    "name",
                    &self.fields.name,
                    false,
                    |value| Message::Field(Field::Name, value),
                ))
                .width(Length::Fixed(220.0)),
                server_field(
                    "Server URL",
                    "https://host:50051",
                    &self.fields.server,
                    false,
                    |value| Message::Field(Field::Server, value),
                ),
            ]
            .spacing(8),
            row![
                server_field(
                    "CA certificate (PEM path)",
                    "~/.config/ferrent/certs/host.pem",
                    &self.fields.ca,
                    false,
                    |value| Message::Field(Field::Ca, value),
                ),
                container(server_field(
                    "API token",
                    "",
                    &self.fields.token,
                    true,
                    |value| Message::Field(Field::Token, value),
                ))
                .width(Length::Fixed(220.0)),
            ]
            .spacing(8),
            text(i18n::t(
                "Test checks the handshake without writing the profile; Save stores the pinned certificate."
            ))
            .size(10)
            .color(dim),
        ]
        .spacing(10);
        // Discovery belongs to the Add page: an existing profile is edited,
        // not searched for.
        if self.server_editor_new {
            form = form.push(self.scan_view());
        }
        let body = column![
            settings_back_header(title, Message::ServerEditorBack),
            scrollable(form).height(Length::Fill),
            footer,
        ]
        .spacing(6)
        .height(Length::Fill);

        modal_panel(Modal::Servers, body.into())
    }

    /// The Add page's LAN search: one button, one result list, and a row that
    /// fills the form (including the downloaded certificate).
    fn scan_view(&self) -> Element<'_, Message> {
        let dim = theme::text_muted();
        let scan = &self.scan;
        let button_label = if scan.running {
            "Scanning…"
        } else {
            "Scan the network"
        };
        let mut block = column![
            row![
                small_action(glyph::GLOBE, button_label, Message::ScanStart),
                text(if scan.message.is_empty() {
                    " ".to_owned()
                } else {
                    scan.message.clone()
                })
                .size(10)
                .color(dim),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
        ]
        .spacing(4);
        let rows: Vec<Element<Message>> = scan
            .hits
            .iter()
            .enumerate()
            .map(|(index, hit)| {
                row![
                    text(hit.addr.to_string()).size(11),
                    text(short_fingerprint(&hit.fingerprint))
                        .size(10)
                        .color(dim),
                    horizontal_space(),
                    small_action(glyph::PLUS, "Use", Message::ScanUse(index)),
                ]
                .spacing(8)
                .align_y(iced::Alignment::Center)
                .into()
            })
            .collect();
        if !rows.is_empty() {
            block = block.push(WidgetColumn::with_children(rows).spacing(2));
        }
        container(block)
            .padding(8)
            .width(Length::Fill)
            .style(|_theme: &iced::Theme| container::Style {
                background: Some(theme::bg_secondary().into()),
                border: iced::Border {
                    color: theme::border(),
                    width: 1.0,
                    radius: 4.0.into(),
                },
                ..container::Style::default()
            })
            .into()
    }

    /// A second modal on top of the Servers one: the profile is cheap to
    /// recreate, but deleting the wrong row silently is still a surprise.
    fn delete_server_view(&self) -> Element<'_, Message> {
        let name = self.server_delete.clone().unwrap_or_default();
        let body = column![
            text(i18n::t_fmt("Delete {}?", &[&name])).size(13),
            text(i18n::t(
                "The torrents stay on the daemon; only this client profile is removed."
            ))
            .size(11)
            .color(theme::text_muted()),
            row![
                horizontal_space(),
                action_button(i18n::t("Cancel"), Message::ServerDeleteCancel, true),
                danger_button(i18n::t("Delete"), Message::ServerDeleteConfirmed, true,),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
        ]
        .spacing(10);
        modal_panel(Modal::DeleteServer, body.into())
    }

    fn fingerprint_view(&self) -> Element<'_, Message> {
        let Some(pending) = &self.pending else {
            return text("").into();
        };
        let (title, warning) = if pending.expected.is_some() {
            (
                "Server certificate changed",
                "The fingerprint differs from the pinned value. Only trust it if you rotated the daemon certificate.",
            )
        } else {
            (
                "New server certificate",
                "Verify this fingerprint out-of-band before trusting the daemon.",
            )
        };
        let pinned: Element<Message> = match &pending.expected {
            Some(expected) => column![
                text(i18n::t("Pinned fingerprint")).size(12),
                text(fingerprint_display(expected))
                    .size(12)
                    .font(iced::Font::MONOSPACE),
            ]
            .spacing(4)
            .into(),
            None => column![].into(),
        };

        container(
            column![
                text(title).size(22),
                text(warning),
                text(i18n::t("Server")).size(12),
                text(&pending.config.server),
                text(i18n::t("Presented SHA-256 fingerprint")).size(12),
                text(fingerprint_display(&pending.fingerprint))
                    .size(12)
                    .font(iced::Font::MONOSPACE),
                pinned,
                row![
                    button(i18n::t("Trust and connect")).on_press(Message::TrustFingerprint),
                    button(i18n::t("Cancel")).on_press(Message::CancelFingerprint),
                ]
                .spacing(8),
            ]
            .spacing(10),
        )
        .padding(24)
        .max_width(760)
        .into()
    }

    fn main_view(&self) -> Element<'_, Message> {
        let content: Element<Message> = match self.view {
            View::Torrents => {
                let mut stack = column![
                    self.toolbar_view(),
                    self.select_all_hint(),
                    // The table canvas paints every loaded row; without a clip
                    // the rows run under the details panel and show through it.
                    container(self.table_view()).height(Length::Fill).clip(true),
                ];
                // Nothing selected: the table keeps the full height.
                if !self.selected.is_empty() {
                    stack = stack.push(self.details_panel());
                }
                stack.width(Length::Fill).height(Length::Fill).into()
            }
            View::Import => self.import_view(),
        };
        row![self.sidebar_view(), content]
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn table_view(&self) -> Element<'_, Message> {
        // The label chip colour comes from the daemon's label definitions;
        // an unknown label falls back to the dim text colour.
        let label_colors: BTreeMap<String, iced::Color> = self
            .settings
            .labels
            .iter()
            .filter_map(|row| {
                settings::color_from_hex(&row.label.color)
                    .map(|color| (row.label.name.clone(), color))
            })
            .collect();
        let table: Element<TableMessage> = iced::widget::canvas::Canvas::new(Table {
            rows: &self.page.torrents,
            page_offset: self.page_offset.unwrap_or(0),
            total: self.page.total as usize,
            scroll: self.scroll,
            hscroll: self.hscroll,
            selected: &self.selected,
            sort: self.sort,
            descending: self.descending,
            context: self.context,
            layout: &self.columns,
            column_menu: self.column_menu,
            resizing: self.column_resize.map(|(column, _, _)| column),
            label_colors,
        })
        .width(Length::Fill)
        .height(Length::Fill)
        .into();
        let base: Element<Message> = table.map(Message::Table);
        let overlay: Option<Element<Message>> = if let Some(menu) = self.context {
            let items = table::menu_items(&menu)
                .into_iter()
                .map(|(icon, label, action)| (icon, label, Message::MenuPick(action)))
                .collect();
            Some(floating_menu(
                menu.x,
                menu.y,
                table::MENU_WIDTH,
                table::MENU_ITEM_HEIGHT,
                items,
            ))
        } else if let Some(origin) = self.column_menu {
            let rect = table::column_menu_rect(origin, self.window_width - 232.0 - 14.0);
            let items = table::column_menu_items(&self.columns)
                .into_iter()
                .map(|(label, column)| {
                    let icon = if self.columns.is_visible(column) {
                        glyph::CHECK
                    } else {
                        ' '
                    };
                    (
                        icon,
                        label,
                        Message::Table(TableMessage::ToggleColumn(column)),
                    )
                })
                .collect();
            Some(floating_menu(
                rect.x,
                rect.y,
                rect.width,
                table::COLUMN_MENU_ROW,
                items,
            ))
        } else {
            None
        };
        match overlay {
            Some(overlay) => iced::widget::stack![base, overlay].into(),
            None => base,
        }
    }

    /// Offers the full match set once the whole page is selected: Ctrl+A is
    /// bounded by the loaded page, which is easy to miss on a long list.
    fn select_all_hint(&self) -> Element<'_, Message> {
        let loaded = self.page.torrents.len();
        let total = self.page.total as usize;
        if !offers_select_all(total, loaded, self.selected.len()) {
            return iced::widget::Space::with_height(0).into();
        }
        container(
            row![
                text(i18n::t_fmt(
                    "All {} on this page are selected",
                    &[&loaded.to_string()]
                ))
                .size(11)
                .color(theme::text_secondary()),
                button(
                    text(i18n::t_fmt("Select all {} torrents", &[&total.to_string()]))
                        .size(11)
                        .color(theme::primary()),
                )
                .on_press(Message::SelectAllTorrents)
                .padding([2, 8])
                .style(|_theme: &iced::Theme, status| button::Style {
                    background: (status == button::Status::Hovered)
                        .then(|| iced::Color {
                            a: 0.12,
                            ..theme::primary()
                        })
                        .map(iced::Background::Color),
                    text_color: theme::primary(),
                    border: iced::Border {
                        color: theme::primary(),
                        width: 1.0,
                        radius: 4.0.into(),
                    },
                    ..button::Style::default()
                }),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
        )
        .padding([4, 12])
        .width(Length::Fill)
        .style(|_theme: &iced::Theme| container::Style {
            background: Some(theme::bg_secondary().into()),
            border: iced::Border {
                color: theme::border(),
                width: 1.0,
                radius: 0.0.into(),
            },
            ..container::Style::default()
        })
        .into()
    }

    fn sidebar_view(&self) -> Element<'_, Message> {
        let status = self.server_status.clone().unwrap_or_default();
        // A label filter replaces the state category; no state row stays
        // selected, including "All torrents".
        let active = if self.label_filter.is_empty() {
            self.state_filter
        } else {
            Some(i32::MIN)
        };
        let expanded = !self.sidebar_collapsed;

        let mark = iced::widget::image(iced::widget::image::Handle::from_bytes(theme::ICON_BYTES))
            .width(Length::Fixed(24.0))
            .height(Length::Fixed(24.0));
        let toggle = icon_button(
            if expanded {
                glyph::CHEVRON_LEFT
            } else {
                glyph::CHEVRON_RIGHT
            },
            Message::ToggleSidebar,
        );

        let header: Element<Message> = if expanded {
            // The icon carries its own colour, so the word is text in both
            // palettes instead of a bundled white-only lockup.
            let title: Element<Message> = row![
                mark,
                text("Ferrent")
                    .size(20)
                    .font(theme::semibold())
                    .color(theme::text())
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center)
            .into();
            row![title, horizontal_space(), toggle]
                .spacing(8)
                .align_y(iced::Alignment::Center)
                .into()
        } else {
            // Collapsed: the wordmark would not fit, so the expand chevron
            // stands alone as the way back out.
            container(toggle)
                .width(Length::Fill)
                .center_x(Length::Fill)
                .into()
        };

        let nav: Element<Message> = nav_button(
            expanded,
            glyph::LIST,
            theme::text_secondary(),
            i18n::t("All torrents"),
            status.torrent_count,
            None,
            active,
        );
        let downloading = TorrentState::Downloading as i32;
        let seeding = TorrentState::Seeding as i32;
        let queued = TorrentState::Queued as i32;
        let paused = TorrentState::Paused as i32;
        let error = TorrentState::Error as i32;
        let moving = TorrentState::Moving as i32;

        // Only the disks that carry zones matter to the guard, so the sidebar
        // counts those; the Storage tab still offers every filesystem.
        let (zoned_count, zoned_free, zoned_low) = zoned_disks(&self.disks);
        let disks_line: Element<Message> = if expanded && zoned_count > 0 {
            button(
                column![
                    text(if zoned_count == 1 {
                        i18n::t("1 disk").to_owned()
                    } else {
                        i18n::t_fmt("{} disks", &[&zoned_count.to_string()])
                    })
                    .size(10)
                    .color(theme::text_muted()),
                    text(i18n::t_fmt("{} free", &[&format_size(zoned_free)]))
                        .size(10)
                        .color(if zoned_low {
                            theme::error()
                        } else {
                            theme::text_muted()
                        }),
                ]
                .spacing(1),
            )
            .on_press(Message::OpenStorage)
            .width(Length::Fill)
            .padding([4, 12])
            .style(iced::widget::button::text)
            .into()
        } else {
            text("").size(1).into()
        };
        let mut utilities: Vec<Element<Message>> = vec![disks_line];
        if import_visible(self.server_status.as_ref()) {
            utilities.push(icon_nav(
                expanded,
                glyph::FOLDER_OPEN,
                if self.view == View::Import {
                    theme::primary()
                } else {
                    theme::text_secondary()
                },
                i18n::t("Import"),
                Message::ShowView(View::Import),
            ));
        }
        utilities.push(icon_nav(
            expanded,
            glyph::SETTINGS,
            theme::text_secondary(),
            i18n::t("Settings"),
            Message::OpenSettings,
        ));
        utilities.push(icon_nav(
            expanded,
            glyph::SERVER,
            theme::text_secondary(),
            i18n::t("Servers"),
            Message::OpenServers,
        ));
        let bottom: Element<Message> = WidgetColumn::with_children(utilities).spacing(2).into();

        let header = container(header).padding(if expanded {
            iced::Padding::from([16, 14])
        } else {
            iced::Padding::from([16, 8])
        });

        let middle = column![
            nav,
            nav_button(
                expanded,
                glyph::DOWNLOAD,
                table::state_color(downloading),
                i18n::t("Downloading"),
                status.downloading,
                Some(downloading),
                active,
            ),
            nav_button(
                expanded,
                glyph::DOWNLOAD,
                table::state_color(moving),
                i18n::t("Moving"),
                status.moving,
                Some(moving),
                active,
            ),
            nav_button(
                expanded,
                glyph::UPLOAD,
                table::state_color(seeding),
                i18n::t("Seeding"),
                status.seeding,
                Some(seeding),
                active,
            ),
            nav_button(
                expanded,
                glyph::QUEUED,
                table::state_color(queued),
                i18n::t("Queued"),
                status.queued,
                Some(queued),
                active,
            ),
            nav_button(
                expanded,
                glyph::PAUSED,
                table::state_color(paused),
                i18n::t("Paused"),
                status.paused,
                Some(paused),
                active,
            ),
            nav_stat(
                expanded,
                glyph::ACTIVE,
                theme::connecting(),
                i18n::t("Active"),
                status.active,
            ),
            nav_button(
                expanded,
                glyph::ERROR,
                table::state_color(error),
                i18n::t("Error"),
                status.error,
                Some(error),
                active,
            ),
            if expanded && !self.settings.labels.is_empty() {
                Element::from(
                    column![
                        container(
                            text(i18n::t("LABELS"))
                                .size(10)
                                .color(theme::text_muted())
                                .font(theme::semibold())
                        )
                        .padding([8, 12]),
                        container(
                            scrollable(
                                WidgetColumn::with_children(
                                    self.settings
                                        .labels
                                        .iter()
                                        .map(|row| {
                                            label_nav(row, self.label_filter == row.label.name)
                                        })
                                        .collect::<Vec<Element<Message>>>(),
                                )
                                .spacing(1),
                            )
                            .height(Length::Fill),
                        )
                        .height(Length::Fixed(168.0)),
                    ]
                    .spacing(0),
                )
            } else {
                Element::from(text("").size(1))
            },
        ]
        .spacing(2);

        // The middle scrolls, so a short window never pushes the bottom
        // navigation (Settings, Servers) out of the sidebar.
        column![
            header,
            scrollable(middle).height(Length::Fill),
            container(bottom).padding([10, 8]),
        ]
        .spacing(2)
        .width(Length::Fixed(if expanded { 216.0 } else { 56.0 }))
        .height(Length::Fill)
        .into()
    }

    fn toolbar_view(&self) -> Element<'_, Message> {
        let selected = self.selected.len();
        let unfinished = self
            .selected_torrents
            .values()
            .any(|torrent| torrent.state != TorrentState::Seeding as i32);
        let icons = row![
            toolbar_icon(
                glyph::PLUS,
                i18n::t("Add torrent"),
                Message::PickTorrent,
                true
            ),
            toolbar_icon(
                glyph::TRASH,
                i18n::t("Remove selected"),
                Message::OpenRemove,
                selected > 0
            ),
            toolbar_icon(
                glyph::SEARCH,
                i18n::t("Search"),
                Message::ToggleSearch,
                true
            ),
            toolbar_icon(
                glyph::GLOBE,
                i18n::t("Search indexers"),
                Message::OpenIndexerSearch,
                true
            ),
            toolbar_icon(
                glyph::PAUSE,
                i18n::t("Pause selected"),
                Message::Action(TorrentAction::Pause),
                selected > 0
            ),
            toolbar_icon(
                glyph::PLAY,
                i18n::t("Resume selected"),
                Message::Action(TorrentAction::Resume),
                selected > 0
            ),
            toolbar_icon(
                glyph::ARROW_UP,
                i18n::t("Move up in queue"),
                Message::QueueMove(true),
                unfinished
            ),
            toolbar_icon(
                glyph::ARROW_DOWN,
                i18n::t("Move down in queue"),
                Message::QueueMove(false),
                unfinished
            ),
            Element::<Message>::from(horizontal_space()),
            toolbar_icon(glyph::REFRESH, i18n::t("Refresh"), Message::Refresh, true),
        ]
        .spacing(6)
        .align_y(iced::Alignment::Center);

        let search: Element<'_, Message> = if self.search_visible {
            row![
                toolbar_icon(
                    glyph::CLOSE,
                    i18n::t("Close search"),
                    Message::ToggleSearch,
                    true
                ),
                text_input(i18n::t("Search torrents…"), &self.filter)
                    .id(self.filter_id.clone())
                    .on_input(Message::FilterChanged)
                    .width(Length::Fill),
            ]
            .spacing(6)
            .align_y(iced::Alignment::Center)
            .into()
        } else {
            iced::widget::Space::with_height(0).into()
        };

        container(column![icons, search].spacing(6))
            .padding([8, 12])
            .width(Length::Fill)
            .style(|_theme: &iced::Theme| container::Style {
                background: Some(theme::bg_secondary().into()),
                ..container::Style::default()
            })
            .into()
    }

    fn details_panel(&self) -> Element<'_, Message> {
        let current = self.details_tab;
        let tabs = [
            DetailsTab::General,
            DetailsTab::Files,
            DetailsTab::Peers,
            DetailsTab::Trackers,
            DetailsTab::Stats,
            DetailsTab::Pieces,
            DetailsTab::Activity,
        ]
        .into_iter()
        .map(|tab| {
            let active = tab == current;
            button(text(tab.label()).size(12).font(theme::medium()))
                .on_press(Message::SelectTab(tab))
                .padding([4, 10])
                .style(move |_theme: &iced::Theme, _status| button::Style {
                    background: Some(
                        if active {
                            theme::surface()
                        } else {
                            theme::bg()
                        }
                        .into(),
                    ),
                    text_color: if active {
                        theme::bright()
                    } else {
                        theme::text_secondary()
                    },
                    border: iced::Border {
                        color: if active {
                            theme::primary()
                        } else {
                            theme::bg()
                        },
                        width: 0.0,
                        radius: 4.0.into(),
                    },
                    ..button::Style::default()
                })
                .into()
        })
        .collect::<Vec<Element<Message>>>();

        container(column![row(tabs).spacing(4), self.details_body()].spacing(8))
            .padding(10)
            .width(Length::Fill)
            .height(Length::Fixed(220.0))
            .style(|_theme: &iced::Theme| container::Style {
                background: Some(theme::bg_secondary().into()),
                border: iced::Border {
                    color: theme::border(),
                    width: 1.0,
                    radius: 0.0.into(),
                },
                ..container::Style::default()
            })
            .into()
    }

    fn load_details(&mut self) -> Task<Message> {
        let Some(id) = self.selected_torrents.keys().next().copied() else {
            self.details_payload = None;
            return Task::none();
        };
        if self.selected.len() != 1 {
            self.details_payload = None;
            return Task::none();
        }
        let Some(client) = self.client.clone() else {
            return Task::none();
        };
        self.details_for = Some(id);
        self.details_payload = None;
        self.details_error = None;
        self.events.clear();
        match self.details_tab {
            DetailsTab::Pieces => Task::perform(
                async move { connection::piece_map(&client, id).await },
                move |result| Message::PiecesLoaded(id, result),
            ),
            DetailsTab::Files => Task::perform(
                async move {
                    connection::files(&client, id)
                        .await
                        .map(DetailsPayload::Files)
                },
                |result| match result {
                    Ok(payload) => Message::DetailsLoaded(Box::new(payload)),
                    Err(error) => Message::DetailsFailed(error),
                },
            ),
            DetailsTab::Peers => Task::perform(
                async move {
                    connection::peers(&client, id)
                        .await
                        .map(DetailsPayload::Peers)
                },
                |result| match result {
                    Ok(payload) => Message::DetailsLoaded(Box::new(payload)),
                    Err(error) => Message::DetailsFailed(error),
                },
            ),
            DetailsTab::Trackers => {
                let seeds_client = client.clone();
                Task::batch([
                    Task::perform(
                        async move {
                            connection::trackers(&client, id)
                                .await
                                .map(DetailsPayload::Trackers)
                        },
                        |result| match result {
                            Ok(payload) => Message::DetailsLoaded(Box::new(payload)),
                            Err(error) => Message::DetailsFailed(error),
                        },
                    ),
                    Task::perform(
                        async move { connection::web_seeds(&seeds_client, id).await },
                        Message::WebSeedsLoaded,
                    ),
                ])
            }
            DetailsTab::Stats => Task::perform(
                async move { connection::stats(&client).await },
                Message::StatsLoaded,
            ),
            DetailsTab::Activity => Task::perform(
                async move { connection::events(&client, id, 200).await },
                Message::EventsLoaded,
            ),
            DetailsTab::General => Task::none(),
        }
    }

    fn details_body(&self) -> Element<'_, Message> {
        let dim = theme::text_secondary();
        if self.selected.len() > 1 {
            let names = self
                .selected_torrents
                .values()
                .take(50)
                .map(|torrent| {
                    text(format!("{}  {}", torrent.id, torrent.name))
                        .size(12)
                        .into()
                })
                .collect::<Vec<Element<Message>>>();
            return column![
                text(format!("{} torrents selected", self.selected.len())).size(13),
                scrollable(WidgetColumn::with_children(names).spacing(3)).height(Length::Fill),
            ]
            .spacing(6)
            .into();
        }
        let Some(torrent) = self.selected_torrents.values().next() else {
            // The activity log is session-wide, so it is worth showing even
            // when no row is selected.
            if self.details_tab == DetailsTab::Activity {
                return self.activity_body();
            }
            return column![
                text(i18n::t("Nothing selected")).size(12).color(dim),
                text(i18n::t(
                    "Click a row to inspect it. Space pause/resume · Delete remove"
                ))
                .size(11)
                .color(theme::text_muted()),
            ]
            .spacing(4)
            .into();
        };
        match self.details_tab {
            DetailsTab::General => column![
                row![
                    text(&torrent.name)
                        .size(13)
                        .font(theme::medium())
                        .width(Length::Fill),
                    text(table::state_label(torrent.state))
                        .size(11)
                        .color(table::state_color(torrent.state)),
                ]
                .spacing(12),
                row![
                    detail_row(i18n::t("Size"), format_size(torrent.total_bytes), dim),
                    detail_row(
                        i18n::t("Progress"),
                        format!("{:.1}%", torrent.progress * 100.0),
                        dim
                    ),
                    detail_row(
                        i18n::t("Down"),
                        table::format_rate(torrent.download_rate),
                        dim
                    ),
                    detail_row(i18n::t("Up"), table::format_rate(torrent.upload_rate), dim),
                ]
                .spacing(24),
                row![
                    detail_row(i18n::t("Seeds"), torrent.seeds.to_string(), dim),
                    detail_row(i18n::t("Peers"), torrent.peers.to_string(), dim),
                    detail_row(i18n::t("Torrent ID"), torrent.id.to_string(), dim),
                    detail_row(
                        "Label",
                        if torrent.label.is_empty() {
                            "—".to_owned()
                        } else {
                            torrent.label.clone()
                        },
                        dim,
                    ),
                ]
                .spacing(24),
                row![detail_row(
                    "Save",
                    if torrent.save_path.is_empty() {
                        "-".to_owned()
                    } else {
                        torrent.save_path.clone()
                    },
                    dim,
                )],
                row![action_button(
                    i18n::t("Save .torrent"),
                    Message::SaveTorrent(torrent.id),
                    true,
                )]
                .spacing(8),
                // A storage failure is the difference between "the swarm is
                // slow" and "this disk cannot be written"; say it in red.
                if torrent.error.is_empty() {
                    Element::<Message>::from(text(""))
                } else {
                    Element::<Message>::from(
                        text(i18n::t_fmt("Error: {}", &[torrent.error.as_str()]))
                            .size(12)
                            .color(theme::error()),
                    )
                },
                if torrent.pause_reasons == 0 {
                    Element::<Message>::from(text(""))
                } else {
                    Element::<Message>::from(
                        text(format!(
                            "Paused by: {}",
                            pause_reason_label(torrent.pause_reasons)
                        ))
                        .size(11)
                        .color(theme::text_secondary()),
                    )
                },
            ]
            .spacing(8)
            .into(),
            DetailsTab::Files => self.files_body(),
            DetailsTab::Peers => self.peers_body(),
            DetailsTab::Trackers => self.trackers_body(),
            DetailsTab::Stats => self.stats_body(),
            DetailsTab::Pieces => self.pieces_body(),
            DetailsTab::Activity => self.activity_body(),
        }
    }

    fn pieces_body(&self) -> Element<'_, Message> {
        let dim = theme::text_secondary();
        let Some(DetailsPayload::Pieces(pieces)) = &self.details_payload else {
            return text(i18n::t("Loading the piece map…"))
                .size(11)
                .color(dim)
                .into();
        };
        let percent = if pieces.num_pieces == 0 {
            0.0
        } else {
            f64::from(pieces.have) * 100.0 / f64::from(pieces.num_pieces)
        };
        column![
            row![
                text(i18n::t_fmt(
                    "{} of {} pieces on disk",
                    &[&pieces.have.to_string(), &pieces.num_pieces.to_string()],
                ))
                .size(11)
                .color(dim),
                text(format!("{percent:.1}%"))
                    .size(11)
                    .color(theme::success()),
                text(format_size(u64::from(pieces.piece_size)))
                    .size(11)
                    .color(dim),
                text(i18n::t("Green: on disk · pale: partial"))
                    .size(10)
                    .color(theme::text_muted()),
            ]
            .spacing(14),
            iced::widget::canvas(PieceGrid {
                grid: pieces.grid.clone(),
            })
            .width(Length::Fill)
            .height(Length::Fill),
        ]
        .spacing(6)
        .into()
    }

    fn files_body(&self) -> Element<'_, Message> {
        let dim = theme::text_secondary();
        match &self.details_payload {
            Some(DetailsPayload::Files(files)) if !files.is_empty() => {
                let rows = files
                    .iter()
                    .enumerate()
                    .map(|(index, file)| {
                        let (label, color) = match file.priority {
                            0 => ("skipped", theme::text_muted()),
                            5..=7 => ("high", theme::success()),
                            _ => ("normal", dim),
                        };
                        mouse_area(
                            row![
                                text(&file.path).size(11).width(Length::Fill).color(color),
                                text(format_size(file.size)).size(11).color(dim),
                                text(format!("{:.0}%", file.progress * 100.0))
                                    .size(11)
                                    .color(dim),
                                text(label).size(11).color(color).width(Length::Fixed(64.0)),
                            ]
                            .spacing(16)
                            .padding([3, 0]),
                        )
                        .on_press(Message::CycleFilePriority(index))
                        .into()
                    })
                    .collect::<Vec<Element<Message>>>();
                let mut children: Vec<Element<Message>> = Vec::with_capacity(rows.len() + 1);
                children.push(
                    text(i18n::t("Click a file to cycle skipped / normal / high"))
                        .size(10)
                        .color(theme::text_muted())
                        .into(),
                );
                children.extend(rows);
                scrollable(WidgetColumn::with_children(children).spacing(2))
                    .height(Length::Fill)
                    .into()
            }
            Some(_) => text(i18n::t("No files reported."))
                .size(12)
                .color(dim)
                .into(),
            None => self.pending_details(dim),
        }
    }

    fn peers_body(&self) -> Element<'_, Message> {
        let dim = theme::text_secondary();
        match &self.details_payload {
            Some(DetailsPayload::Peers(peers)) if !peers.is_empty() => {
                let rows = peers
                    .iter()
                    .map(|peer| {
                        row![
                            text(&peer.endpoint).size(11).width(Length::Fixed(190.0)),
                            text(&peer.client).size(11).width(Length::Fill),
                            text(format!("{:.0}%", peer.progress * 100.0))
                                .size(11)
                                .color(dim),
                            text(format!("↓ {}", table::format_rate(peer.download_rate)))
                                .size(11)
                                .color(dim),
                            text(format!("↑ {}", table::format_rate(peer.upload_rate)))
                                .size(11)
                                .color(dim),
                        ]
                        .spacing(14)
                        .into()
                    })
                    .collect::<Vec<Element<Message>>>();
                scrollable(WidgetColumn::with_children(rows).spacing(2))
                    .height(Length::Fill)
                    .into()
            }
            Some(_) => text(i18n::t("No connected peers."))
                .size(12)
                .color(dim)
                .into(),
            None => self.pending_details(dim),
        }
    }

    fn trackers_body(&self) -> Element<'_, Message> {
        let dim = theme::text_secondary();
        let list: Element<'_, Message> = match &self.details_payload {
            Some(DetailsPayload::Trackers(trackers)) if !trackers.is_empty() => {
                let header = row![
                    text(i18n::t("TRACKER"))
                        .size(10)
                        .color(theme::text_muted())
                        .width(Length::Fill),
                    text(i18n::t("SEEDS / LEECHERS"))
                        .size(10)
                        .color(theme::text_muted())
                        .width(Length::Fixed(100.0)),
                    text(i18n::t("STATUS"))
                        .size(10)
                        .color(theme::text_muted())
                        .width(Length::Fixed(96.0)),
                ]
                .spacing(16);
                let rows = trackers
                    .iter()
                    .map(|tracker: &TorrentTracker| {
                        let counts = if tracker.seeds == 0 && tracker.leechers == 0 {
                            "-".to_owned()
                        } else {
                            format!("{} / {}", tracker.seeds, tracker.leechers)
                        };
                        let (label, detail) = tracker::status_text(
                            &tracker.status,
                            &tracker.message,
                            tracker.next_announce,
                            tracker.fails,
                        );
                        let status_color = if tracker.status == "error" {
                            theme::error()
                        } else if tracker.status == "working" {
                            theme::success()
                        } else {
                            dim
                        };
                        // The reason sits on its own line so a long error text
                        // reads without wrapping into the next tracker.
                        WidgetColumn::with_children(vec![
                            row![
                                text(&tracker.url).size(11).width(Length::Fill),
                                text(counts).size(11).color(dim).width(Length::Fixed(100.0)),
                                text(label)
                                    .size(11)
                                    .color(status_color)
                                    .width(Length::Fixed(96.0)),
                                icon_action(
                                    glyph::CLOSE,
                                    Message::TrackerRemoved(tracker.url.clone()),
                                    true,
                                ),
                            ]
                            .spacing(16)
                            .into(),
                            text(detail).size(10).color(theme::text_muted()).into(),
                        ])
                        .spacing(2)
                        .into()
                    })
                    .collect::<Vec<Element<Message>>>();
                let mut children: Vec<Element<Message>> = Vec::with_capacity(rows.len() + 1);
                children.push(header.into());
                children.extend(rows);
                scrollable(WidgetColumn::with_children(children).spacing(8))
                    .height(Length::Fixed(200.0))
                    .into()
            }
            Some(_) => text(i18n::t("No trackers reported."))
                .size(12)
                .color(dim)
                .into(),
            None => self.pending_details(dim),
        };

        let mut seed_rows: Vec<Element<Message>> = self
            .web_seeds
            .iter()
            .map(|url| {
                row![
                    text(url).size(11).width(Length::Fill),
                    icon_action(glyph::CLOSE, Message::WebSeedRemoved(url.clone()), true),
                ]
                .spacing(8)
                .align_y(iced::Alignment::Center)
                .into()
            })
            .collect();
        if seed_rows.is_empty() {
            seed_rows.push(
                text(i18n::t("No web seeds."))
                    .size(11)
                    .color(theme::text_muted())
                    .into(),
            );
        }

        column![
            row![
                action_button(
                    i18n::t("Announce now"),
                    Message::TrackersAnnounce,
                    self.details_for.is_some(),
                ),
                text(i18n::t(
                    "A stuck tracker retries only after its backoff; this asks all of them now."
                ))
                .size(10)
                .color(theme::text_muted())
                .width(Length::Fill),
            ]
            .spacing(10)
            .align_y(iced::Alignment::Center),
            list,
            row![
                text_input("https://tracker.example/announce", &self.tracker_draft)
                    .on_input(Message::TrackerDraftChanged)
                    .width(Length::Fill),
                action_button(
                    "Add tracker",
                    Message::TrackerAdded,
                    !self.tracker_draft.trim().is_empty(),
                ),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
            text(i18n::t("WEB SEEDS"))
                .size(10)
                .color(theme::text_muted()),
            WidgetColumn::with_children(seed_rows)
                .spacing(2)
                .height(Length::Fixed(96.0)),
            row![
                text_input("https://mirror.example/file", &self.webseed_draft)
                    .on_input(Message::WebSeedDraftChanged)
                    .width(Length::Fill),
                action_button(
                    "Add web seed",
                    Message::WebSeedAdded,
                    !self.webseed_draft.trim().is_empty(),
                ),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
        ]
        .spacing(8)
        .height(Length::Fill)
        .into()
    }

    fn stats_body(&self) -> Element<'_, Message> {
        let dim = theme::text_secondary();
        let Some(stats) = &self.stats else {
            return self.pending_details(dim);
        };
        let samples: Vec<(f32, f32)> = self.rate_history.iter().copied().collect();
        column![
            row![
                stat_cell(
                    i18n::t("Downloaded"),
                    table::format_size(stats.downloaded_bytes)
                ),
                stat_cell(
                    i18n::t("Uploaded"),
                    table::format_size(stats.uploaded_bytes)
                ),
                stat_cell(i18n::t("Ratio"), format!("{:.2}", stats.ratio)),
            ]
            .spacing(28),
            row![
                stat_cell(i18n::t("Torrents"), stats.torrent_count.to_string()),
                stat_cell(i18n::t("Peers"), stats.peers.to_string()),
                stat_cell(i18n::t("Uptime"), format_uptime(stats.uptime_secs)),
            ]
            .spacing(28),
            text(i18n::t("Last 5 minutes"))
                .size(10)
                .color(theme::text_muted()),
            iced::widget::canvas::Canvas::new(Sparkline { samples })
                .width(Length::Fill)
                .height(Length::Fixed(90.0)),
        ]
        .spacing(10)
        .into()
    }

    fn activity_body(&self) -> Element<'_, Message> {
        let dim = theme::text_secondary();
        if self.events.is_empty() {
            return text(i18n::t("No recorded events for this torrent yet."))
                .size(12)
                .color(dim)
                .into();
        }
        let rows = self
            .events
            .iter()
            .map(|event| self.activity_row(event))
            .collect::<Vec<Element<Message>>>();
        scrollable(WidgetColumn::with_children(rows).spacing(2))
            .height(Length::Fill)
            .into()
    }

    fn activity_row(&self, event: &ProtoEvent) -> Element<'_, Message> {
        let dim = theme::text_secondary();
        let color = if event.kind == "error" {
            theme::error()
        } else {
            dim
        };
        let change = if event.from.is_empty() {
            event.to.clone()
        } else {
            format!("{} → {}", event.from, event.to)
        };
        let when = chrono::DateTime::from_timestamp(event.at_unix, 0)
            .map(|time| {
                time.with_timezone(&chrono::Local)
                    .format("%m-%d %H:%M:%S")
                    .to_string()
            })
            .unwrap_or_else(|| event.at_unix.to_string());
        let label = if event.detail.is_empty() {
            event.name.clone()
        } else {
            format!("{}  {}", event.name, event.detail)
        };
        row![
            text(when).size(11).color(dim).width(Length::Fixed(96.0)),
            text(event.kind.clone())
                .size(11)
                .color(color)
                .width(Length::Fixed(64.0)),
            text(change)
                .size(11)
                .color(color)
                .width(Length::Fixed(180.0)),
            text(label).size(11).width(Length::Fill),
            text(format!("#{}", event.torrent_id))
                .size(11)
                .color(dim)
                .width(Length::Fixed(56.0)),
        ]
        .spacing(8)
        .into()
    }

    fn pending_details(&self, dim: Color) -> Element<'_, Message> {
        if let Some(error) = &self.details_error {
            text(format!("Load failed: {error}"))
                .size(12)
                .color(theme::error())
                .into()
        } else {
            text(i18n::t("Loading…")).size(12).color(dim).into()
        }
    }

    /// "as gabor (operator)": the daemon names the token's actor.
    fn actor_line(&self) -> String {
        match self.server_status.as_ref() {
            Some(status) if !status.actor.is_empty() => {
                i18n::t_fmt("as {} ({})", &[&status.actor, &status.role])
            }
            _ => String::new(),
        }
    }

    fn status_bar(&self) -> Element<'_, Message> {
        let (label, color) = state_style(self.state);
        let server = self
            .last_config
            .as_ref()
            .map_or("", |config| config.server.as_str());
        let (down, up, active, total) = status_numbers(
            self.client.is_some(),
            self.server_status.as_ref(),
            self.page.total,
        );
        let memory: Element<Message> = match self
            .server_status
            .as_ref()
            .filter(|_| self.client.is_some())
        {
            Some(status) => {
                let mut parts = Vec::new();
                if status.process_rss_bytes > 0 {
                    parts.push(i18n::t_fmt(
                        "RAM {}",
                        &[&format_size(status.process_rss_bytes)],
                    ));
                }
                if status.process_cache_bytes > 0 {
                    parts.push(i18n::t_fmt(
                        "cache {}",
                        &[&format_size(status.process_cache_bytes)],
                    ));
                }
                if parts.is_empty() {
                    iced::widget::Space::with_width(0).into()
                } else {
                    text(parts.join(" · "))
                        .size(11)
                        .color(theme::text_muted())
                        .into()
                }
            }
            None => iced::widget::Space::with_width(0).into(),
        };
        container(
            row![
                status_dot(
                    if self.client.is_some() {
                        theme::downloading()
                    } else {
                        theme::error()
                    },
                    8.0,
                ),
                text(label).size(11).color(color),
                mouse_area(text(server).size(11).color(theme::text_secondary()))
                    .on_press(Message::OpenActiveServer)
                    .interaction(mouse::Interaction::Pointer),
                memory,
                text(self.actor_line()).size(11).color(theme::text_muted()),
                text(
                    self.notice
                        .as_ref()
                        .map_or_else(|| self.status.clone(), |(message, _)| message.clone(),)
                )
                .size(11)
                .color(if self.notice.is_some() {
                    theme::text_secondary()
                } else {
                    theme::text_muted()
                })
                .width(Length::Fill),
                text(format!("↓ {}", table::format_rate(down))).size(11),
                text(format!("↑ {}", table::format_rate(up))).size(11),
                text(i18n::t_fmt("{} active", &[&active.to_string()]))
                    .size(11)
                    .color(theme::text_secondary()),
                text(i18n::t_fmt("{} torrents", &[&total.to_string()]))
                    .size(11)
                    .color(theme::text_secondary()),
                update_badge(
                    self.update.as_ref(),
                    &self.update_state,
                    env!("CARGO_PKG_VERSION"),
                ),
                port_badge(self.server_status.as_ref()),
                scheduler_icon(self.server_status.as_ref()),
            ]
            .spacing(14)
            .align_y(iced::Alignment::Center),
        )
        .padding([5, 12])
        .width(Length::Fill)
        .style(|_theme: &iced::Theme| container::Style {
            background: Some(theme::bg_secondary().into()),
            border: iced::Border {
                color: theme::border(),
                width: 1.0,
                radius: 0.0.into(),
            },
            ..container::Style::default()
        })
        .into()
    }
}

/// Whether the Import page belongs in the sidebar.
///
/// An unknown status (first connect) keeps the entry, so a supported daemon
/// does not flash it in and out; only a daemon that reports "not on this
/// platform" hides it. The decision is the daemon's, not the GUI build's: the
/// thin client may run on Linux against a Windows daemon.
fn import_visible(status: Option<&ServerStatus>) -> bool {
    status.is_none_or(|status| status.import_enabled)
}

/// The scheduler's state as a coloured clock; clicking it opens the grid.
/// One-line verdict of the incoming-port self-test on the connection tab.
fn port_test_line(test: Option<&connection::PortTest>) -> Element<'static, Message> {
    let (label, color) = match test {
        None => (
            i18n::t("The port has not been tested yet.").to_owned(),
            theme::text_muted(),
        ),
        Some(test) if !test.listening => (
            i18n::t("Not listening: the daemon could not bind the port.").to_owned(),
            theme::error(),
        ),
        Some(test) if test.incoming_seen => (
            i18n::t_fmt(
                "Listening on :{} and peers connect from outside.",
                &[&test.listen_port.to_string()],
            ),
            theme::success(),
        ),
        Some(test) => (
            i18n::t_fmt(
                "Listening on :{}, but no peer has dialled in yet; check the router forward.",
                &[&test.listen_port.to_string()],
            ),
            theme::paused(),
        ),
    };
    text(label).size(10).color(color).into()
}

/// The status bar's incoming-port badge: colour is the reachability verdict.
/// What the opt-in install is doing, shown in the badge.
enum UpdateState {
    Idle,
    Installing,
    Done(update::Installed),
    Failed(String),
}

/// Shown only when the website publishes a newer release than this binary.
/// Clicking it installs the update; the state follows the install.
fn update_badge(
    release: Option<&update::Release>,
    state: &UpdateState,
    current: &str,
) -> Element<'static, Message> {
    let (label, hint, color) = match state {
        UpdateState::Installing => (
            i18n::t("Updating…").to_owned(),
            i18n::t("The update is running; the app stays usable").to_owned(),
            theme::paused(),
        ),
        UpdateState::Done(installed) => (
            i18n::t("Updated — restart to use it").to_owned(),
            match installed.how {
                "appimage" => i18n::t_fmt("AppImage replaced: {}", &[&installed.detail]),
                "deb" => i18n::t("Packages upgraded with apt").to_owned(),
                _ => i18n::t_fmt("Download page opened: {}", &[&installed.detail]),
            },
            theme::success(),
        ),
        UpdateState::Failed(error) => (
            i18n::t("Update failed").to_owned(),
            error.clone(),
            theme::error(),
        ),
        UpdateState::Idle => {
            let Some(release) = release else {
                return iced::widget::Space::new(Length::Fixed(0.0), Length::Fixed(0.0)).into();
            };
            (
                i18n::t_fmt("{} available (running {})", &[&release.version, current]),
                i18n::t("Install it now (AppImage in place, .deb through polkit)").to_owned(),
                theme::success(),
            )
        }
    };
    let clickable = matches!(state, UpdateState::Idle) && release.is_some();
    let mut badge = button(
        tooltip(
            text(label).size(11).color(color),
            text(hint).size(11).color(theme::text()),
            iced::widget::tooltip::Position::Top,
        )
        .gap(6)
        .style(tooltip_style),
    )
    .padding([2, 8]);
    if clickable {
        badge = badge.on_press(Message::InstallUpdate);
    }
    badge.into()
}

/// The router's own answer: UPnP/NAT-PMP either opened the port or did not.
fn portmap_line(status: Option<&ServerStatus>) -> Element<'static, Message> {
    let (label, color) = match status {
        None => (
            i18n::t("Port mapping: unknown").to_owned(),
            theme::text_muted(),
        ),
        Some(status) if !status.portmap_enabled => (
            i18n::t("Port mapping: off in the config (upnp / natpmp)").to_owned(),
            theme::text_muted(),
        ),
        Some(status) if !status.portmap_error.is_empty() => (
            i18n::t_fmt(
                "Port mapping failed ({}): {}",
                &[&status.portmap_transport, &status.portmap_error],
            ),
            theme::error(),
        ),
        Some(status) if status.portmap_port > 0 => (
            i18n::t_fmt(
                "Port mapping: {} opened :{}",
                &[&status.portmap_transport, &status.portmap_port.to_string()],
            ),
            theme::success(),
        ),
        Some(_) => (
            i18n::t("Port mapping: no answer from the router yet").to_owned(),
            theme::paused(),
        ),
    };
    text(label).size(11).color(color).into()
}

/// A small filled circle; the font may lack the `●` glyph, so draw it.
fn status_dot<'a>(color: Color, size: f32) -> Element<'a, Message> {
    container(iced::widget::Space::new(
        Length::Fixed(size),
        Length::Fixed(size),
    ))
    .width(Length::Fixed(size))
    .height(Length::Fixed(size))
    .style(move |_theme: &iced::Theme| container::Style {
        background: Some(color.into()),
        border: iced::Border {
            radius: (size / 2.0).into(),
            ..iced::Border::default()
        },
        ..container::Style::default()
    })
    .into()
}

fn port_badge(status: Option<&ServerStatus>) -> Element<'static, Message> {
    let (color, hint) = match status {
        None => (theme::text_muted(), i18n::t("Incoming port: unknown")),
        Some(status) if status.listen_port == 0 => (
            theme::error(),
            i18n::t("Incoming port: the daemon is not listening"),
        ),
        Some(status) if status.has_incoming_connections => (
            theme::success(),
            i18n::t("Incoming port: peers connect from outside"),
        ),
        Some(_) => (
            theme::paused(),
            i18n::t("Incoming port: no inbound peer yet, check the router forward"),
        ),
    };
    let label = match status {
        Some(status) if status.listen_port > 0 => format!(":{}", status.listen_port),
        _ => ":—".to_owned(),
    };
    button(
        tooltip(
            row![
                status_dot(color, 7.0),
                text(label).size(11).color(theme::text_secondary()),
            ]
            .spacing(4)
            .align_y(iced::Alignment::Center),
            text(hint).size(11).color(theme::text()),
            iced::widget::tooltip::Position::Top,
        )
        .gap(6)
        .style(tooltip_style),
    )
    .on_press(Message::OpenConnection)
    .padding([2, 4])
    .style(|_theme: &iced::Theme, _status| button::Style {
        background: Some(Color::TRANSPARENT.into()),
        ..button::Style::default()
    })
    .into()
}

fn scheduler_icon(status: Option<&ServerStatus>) -> Element<'_, Message> {
    let level = status
        .map(|status| status.scheduler_level.to_lowercase())
        .unwrap_or_default();
    let (color, hint) = if level.starts_with("green") || level.starts_with("zöld") {
        (theme::downloading(), i18n::t("Scheduler: full speed"))
    } else if level.starts_with("yellow") || level.starts_with("sárga") {
        (theme::queued(), i18n::t("Scheduler: limited"))
    } else if level.starts_with("red") || level.starts_with("piros") {
        (theme::error(), i18n::t("Scheduler: paused"))
    } else if status.is_some_and(|status| !status.scheduler_enabled) {
        (theme::text_muted(), i18n::t("Scheduler: off"))
    } else {
        (theme::text_muted(), i18n::t("Scheduler"))
    };
    button(
        tooltip(
            text(glyph::QUEUED)
                .font(icons::solid())
                .size(12.0)
                .color(color),
            text(hint).size(11).color(theme::text()),
            iced::widget::tooltip::Position::Top,
        )
        .gap(6)
        .style(tooltip_style),
    )
    .on_press(Message::OpenScheduler)
    .padding([2, 4])
    .style(|_theme: &iced::Theme, _status| button::Style {
        background: Some(Color::TRANSPARENT.into()),
        ..button::Style::default()
    })
    .into()
}

fn stat_cell<'a>(label: &'a str, value: String) -> Element<'a, Message> {
    column![
        text(i18n::translate(label))
            .size(10)
            .color(theme::text_muted()),
        text(value).size(16).font(theme::medium()),
    ]
    .spacing(2)
    .into()
}

fn format_uptime(seconds: i64) -> String {
    let seconds = seconds.max(0);
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{minutes}m")
    }
}

/// The pre-aggregated piece grid, drawn as one rectangle per cell.
struct PieceGrid {
    grid: Vec<u8>,
}

impl iced::widget::canvas::Program<Message> for PieceGrid {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &iced::Renderer,
        _theme: &iced::Theme,
        bounds: iced::Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Vec<iced::widget::canvas::Geometry> {
        use iced::widget::canvas;
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let columns = f32::from(u16::try_from(connection::PIECE_GRID_COLUMNS).unwrap_or(u16::MAX));
        let rows = f32::from(u16::try_from(connection::PIECE_GRID_ROWS).unwrap_or(u16::MAX));
        let cell_width = bounds.width / columns;
        let cell_height = bounds.height / rows;
        let empty = theme::bg_secondary();
        for (index, level) in self.grid.iter().enumerate() {
            let column = (index as u32 % connection::PIECE_GRID_COLUMNS) as f32;
            let row = (index as u32 / connection::PIECE_GRID_COLUMNS) as f32;
            let color = match level {
                4 => theme::success(),
                3 => theme::cyan(),
                1..=2 => theme::mix(theme::success(), empty, 0.55),
                _ => empty,
            };
            frame.fill_rectangle(
                iced::Point::new(column * cell_width, row * cell_height),
                iced::Size::new((cell_width - 0.5).max(0.5), (cell_height - 0.5).max(0.5)),
                color,
            );
        }
        vec![frame.into_geometry()]
    }
}

/// Two-line sparkline of the session rates (download first, upload second).
struct Sparkline {
    samples: Vec<(f32, f32)>,
}

impl iced::widget::canvas::Program<Message> for Sparkline {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &iced::Renderer,
        _theme: &iced::Theme,
        bounds: iced::Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Vec<iced::widget::canvas::Geometry> {
        use iced::widget::canvas;
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        frame.fill_rectangle(iced::Point::ORIGIN, bounds.size(), theme::bg_secondary());
        if self.samples.len() < 2 {
            return vec![frame.into_geometry()];
        }
        let peak = self
            .samples
            .iter()
            .flat_map(|(down, up)| [*down, *up])
            .fold(1.0_f32, f32::max);
        let width = bounds.width.max(1.0);
        let height = bounds.height.max(1.0);
        let draw = |frame: &mut canvas::Frame, pick: fn(&(f32, f32)) -> f32, color: iced::Color| {
            let path = canvas::Path::new(|builder| {
                let last = self.samples.len() - 1;
                for (index, sample) in self.samples.iter().enumerate() {
                    let x = index as f32 / last as f32 * width;
                    let y = height - 2.0 - (pick(sample) / peak) * (height - 4.0);
                    if index == 0 {
                        builder.move_to(iced::Point::new(x, y));
                    } else {
                        builder.line_to(iced::Point::new(x, y));
                    }
                }
            });
            frame.stroke(
                &path,
                canvas::Stroke::default().with_color(color).with_width(1.5),
            );
        };
        draw(&mut frame, |(down, _)| *down, theme::success());
        draw(&mut frame, |(_, up)| *up, theme::cyan());
        vec![frame.into_geometry()]
    }
}

fn watch_field_view<'a>(
    row: &'a settings::WatchRow,
    field: WatchField,
    placeholder: &'a str,
) -> Element<'a, Message> {
    column![
        text(field.label()).size(11).color(theme::text_muted()),
        text_input(placeholder, row.text(field))
            .style(muted_input_style)
            .padding([4, 8])
            .size(12)
            .width(Length::Fill)
            .on_input(move |value| Message::AutoAddField(field, value)),
    ]
    .spacing(3)
    .into()
}

fn rss_field_view<'a>(
    row: &'a settings::RssRow,
    field: RssField,
    placeholder: &'a str,
) -> Element<'a, Message> {
    let id = match field {
        RssField::Url => "rss-url",
        RssField::Label => "rss-label",
        RssField::SavePath => "rss-save-path",
        RssField::Filter => "rss-filter",
    };
    column![
        text(field.label()).size(11).color(theme::text_muted()),
        text_input(placeholder, row.text(field))
            .id(iced::widget::text_input::Id::new(id))
            .style(muted_input_style)
            .padding([4, 8])
            .size(12)
            .width(Length::Fill)
            .on_input(move |value| Message::RssField(field, value)),
    ]
    .spacing(3)
    .into()
}

fn hook_field_view<'a>(
    row: &'a settings::HookRow,
    field: HookField,
    placeholder: &'a str,
) -> Element<'a, Message> {
    column![
        text(field.label()).size(11).color(theme::text_muted()),
        text_input(placeholder, row.text(field))
            .style(muted_input_style)
            .padding([4, 8])
            .size(12)
            .width(Length::Fill)
            .on_input(move |value| Message::HooksField(field, value)),
    ]
    .spacing(3)
    .into()
}

fn hook_event_toggle(event: HookEvent, current: HookEvent) -> Element<'static, Message> {
    toggle_button(event.label(), event == current, Message::HooksEvent(event))
}

fn toggle_button(
    label: &'static str,
    selected: bool,
    message: Message,
) -> Element<'static, Message> {
    button(text(label).size(11))
        .on_press(message)
        .padding([5, 12])
        .style(move |_theme: &iced::Theme, _status| button::Style {
            background: Some(
                if selected {
                    theme::primary()
                } else {
                    accent_soft()
                }
                .into(),
            ),
            text_color: if selected {
                theme::bg()
            } else {
                theme::text_secondary()
            },
            border: accent_border(4.0),
            ..button::Style::default()
        })
        .into()
}

fn watch_action(action: SuccessAction, current: SuccessAction) -> Element<'static, Message> {
    toggle_button(
        action.label(),
        action == current,
        Message::AutoAddAction(action),
    )
}

/// Placeholder for the Telegram API base field.
const TELEGRAM_API_BASE: &str = "https://api.telegram.org";

/// One selectable notification channel row.
fn notification_row(
    title: String,
    detail: String,
    selected: bool,
    message: Message,
) -> Element<'static, Message> {
    button(
        column![
            text(title).size(12),
            text(detail).size(10).color(theme::text_muted()),
        ]
        .spacing(2),
    )
    .on_press(message)
    .width(Length::Fill)
    .padding([5, 8])
    .style(move |_theme: &iced::Theme, _status| button::Style {
        background: Some(
            if selected {
                theme::primary()
            } else {
                accent_soft()
            }
            .into(),
        ),
        text_color: if selected {
            theme::bg()
        } else {
            theme::text_secondary()
        },
        border: accent_border(4.0),
        ..button::Style::default()
    })
    .into()
}

/// One digest/quiet-hours input.
fn digest_field<'a>(
    field: DigestField,
    placeholder: &'a str,
    notify: &'a settings::NotifyForm,
) -> Element<'a, Message> {
    column![
        text(field.label()).size(11).color(theme::text_muted()),
        text_input(placeholder, notify.digest_text(field))
            .style(muted_input_style)
            .padding([4, 8])
            .size(12)
            .width(Length::Fill)
            .on_input(move |value| Message::DigestChanged(field, value)),
    ]
    .spacing(3)
    .into()
}

fn settings_tab(tab: Tab, active: bool) -> Element<'static, Message> {
    button(text(tab.label()).size(12).font(theme::medium()))
        .on_press(Message::SettingsTab(tab))
        .width(Length::Fill)
        .padding([6, 10])
        .style(move |_theme: &iced::Theme, _status| button::Style {
            background: Some(
                if active {
                    theme::surface()
                } else {
                    theme::bg_secondary()
                }
                .into(),
            ),
            text_color: if active {
                theme::text()
            } else {
                theme::text_secondary()
            },
            border: iced::Border {
                color: if active {
                    theme::primary()
                } else {
                    theme::bg_secondary()
                },
                width: 0.0,
                radius: 4.0.into(),
            },
            ..button::Style::default()
        })
        .into()
}

fn settings_field_sized<'a>(
    settings: &'a Settings,
    form: &'a settings::ConfigForm,
    field: ConfigField,
    placeholder: &'static str,
    width: Length,
) -> Element<'a, Message> {
    let locked = settings.locked(field);
    let hint: Element<Message> = if locked {
        text(i18n::t("env-locked"))
            .size(10)
            .color(theme::queued())
            .into()
    } else {
        text("").size(1).into()
    };
    column![
        row![
            text(field.label()).size(11).color(theme::text_muted()),
            hint,
        ]
        .spacing(6),
        text_input(placeholder, form.text(field))
            .style(muted_input_style)
            .padding([4, 8])
            .size(12)
            .on_input(move |value| Message::SettingsField(field, value))
            .width(width),
    ]
    .spacing(3)
    .width(width)
    .into()
}

/// One scheduler grid cell.
fn scheduler_cell(day: usize, hour: usize, level: SchedulerLevel) -> Element<'static, Message> {
    let color = match level {
        SchedulerLevel::Green => Color::from_rgb8(0x21, 0xc5, 0x5d),
        SchedulerLevel::Yellow => Color::from_rgb8(0xf2, 0xcc, 0x15),
        SchedulerLevel::Red => Color::from_rgb8(0xef, 0x44, 0x44),
    };
    button(text("").size(1))
        .on_press(Message::SchedulerCell(day, hour))
        .width(Length::Fixed(15.0))
        .height(Length::Fixed(18.0))
        .padding(0)
        .style(move |_theme: &iced::Theme, status| button::Style {
            background: Some(
                match status {
                    button::Status::Hovered => color.scale_alpha(0.8),
                    _ => color,
                }
                .into(),
            ),
            text_color: theme::bg(),
            border: iced::Border {
                color: theme::border(),
                width: 0.0,
                radius: 2.0.into(),
            },
            ..button::Style::default()
        })
        .into()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SchedulerField {
    DownloadLimit,
    UploadLimit,
    ActiveDownloads,
    ActiveSeeds,
}

/// Splits a fingerprint into two lines so the last group is never wrapped
/// alone; a 32-group digest fits the dialog at 12 pt monospace.
fn fingerprint_display(fingerprint: &str) -> String {
    let groups: Vec<&str> = fingerprint.split(':').collect();
    if groups.len() % 2 == 0 && groups.len() >= 2 {
        let half = groups.len() / 2;
        format!("{}\n{}", groups[..half].join(":"), groups[half..].join(":"))
    } else {
        fingerprint.to_owned()
    }
}

/// `ED:19:1C:9D:…:3D:50`: the first four and last two groups are enough to
/// line a scan hit up with the pin dialog; the full value stays in the profile.
fn short_fingerprint(fingerprint: &str) -> String {
    let groups: Vec<&str> = fingerprint.split(':').collect();
    if groups.len() < 8 {
        return fingerprint.to_owned();
    }
    format!(
        "{}:…:{}:{}",
        groups[..4].join(":"),
        groups[groups.len() - 2],
        groups[groups.len() - 1]
    )
}

fn muted_input_style(theme_: &iced::Theme, status: text_input::Status) -> text_input::Style {
    let mut style = text_input::default(theme_, status);
    style.placeholder = theme::text_muted();
    style
}

fn label_field_view<'a>(
    form: &'a settings::LabelForm,
    field: LabelField,
    placeholder: &'a str,
    readonly: bool,
) -> Element<'a, Message> {
    let input = text_input(placeholder, form.text(field))
        .style(muted_input_style)
        .padding([4, 8])
        .size(12)
        .width(Length::Fill);
    let input = if readonly {
        input
    } else {
        input.on_input(move |value| Message::LabelField(field, value))
    };
    column![
        text(field.label()).size(11).color(theme::text_muted()),
        input,
    ]
    .spacing(3)
    .into()
}

fn label_choice(name: String, selected: bool, message: Message) -> Element<'static, Message> {
    button(
        row![
            text(if selected { glyph::CHECK } else { ' ' })
                .font(icons::solid())
                .size(10.0)
                .color(theme::primary())
                .width(Length::Fixed(14.0)),
            text(name).size(12),
            horizontal_space(),
        ]
        .spacing(6)
        .align_y(iced::Alignment::Center),
    )
    .on_press(message)
    .width(Length::Fill)
    .padding([5, 8])
    .style(move |_theme: &iced::Theme, _status| button::Style {
        background: Some(
            if selected {
                theme::primary()
            } else {
                accent_soft()
            }
            .into(),
        ),
        text_color: if selected {
            theme::bg()
        } else {
            theme::text_secondary()
        },
        border: accent_border(4.0),
        ..button::Style::default()
    })
    .into()
}

fn modal_panel<'a>(modal: Modal, body: Element<'a, Message>) -> Element<'a, Message> {
    let (width, height) = modal.size();
    let close = button(
        text(glyph::CLOSE)
            .font(icons::solid())
            .size(12.0)
            .color(theme::text_secondary()),
    )
    .on_press(Message::CloseModal)
    .padding([4, 7])
    .style(|_theme: &iced::Theme, _status| button::Style {
        background: Some(theme::bg().into()),
        border: iced::Border {
            color: theme::border(),
            width: 1.0,
            radius: 4.0.into(),
        },
        ..button::Style::default()
    });

    let title_bar = mouse_area(
        container(
            row![
                text(modal.title()).size(15).font(theme::semibold()),
                horizontal_space(),
                close,
            ]
            .align_y(iced::Alignment::Center),
        )
        .padding([8, 12])
        .width(Length::Fill)
        .style(|_theme: &iced::Theme| container::Style {
            background: Some(theme::bg_secondary().into()),
            border: iced::Border {
                color: theme::border(),
                width: 0.0,
                radius: iced::border::Radius {
                    top_left: 8.0,
                    top_right: 8.0,
                    bottom_right: 0.0,
                    bottom_left: 0.0,
                },
            },
            ..container::Style::default()
        }),
    )
    .on_press(Message::ModalDragStart)
    .interaction(mouse::Interaction::Grab);

    container(column![
        title_bar,
        container(body).padding(14).height(Length::Fill),
    ])
    .width(Length::Fixed(width))
    .height(Length::Fixed(height))
    .style(|_theme: &iced::Theme| container::Style {
        background: Some(theme::bg().into()),
        border: iced::Border {
            color: theme::border(),
            width: 1.0,
            radius: 8.0.into(),
        },
        ..container::Style::default()
    })
    .into()
}

/// One labelled field of the server profile editor, in the settings density.
fn server_field<'a>(
    label: &'a str,
    placeholder: &'a str,
    value: &'a str,
    secure: bool,
    message: impl Fn(String) -> Message + 'a,
) -> Element<'a, Message> {
    column![
        text(i18n::translate(label))
            .size(11)
            .color(theme::text_muted()),
        text_input(placeholder, value)
            .style(muted_input_style)
            .padding([4, 8])
            .size(12)
            .secure(secure)
            .on_input(message)
            .width(Length::Fill),
    ]
    .spacing(2)
    .into()
}

fn small_action(icon: char, label: &'static str, message: Message) -> Element<'static, Message> {
    button(
        row![
            text(icon)
                .font(icons::solid())
                .size(10.0)
                .color(theme::text_secondary()),
            text(i18n::t(label)).size(11).color(theme::text_secondary()),
        ]
        .spacing(5)
        .align_y(iced::Alignment::Center),
    )
    .on_press(message)
    .padding([4, 8])
    .style(|_theme: &iced::Theme, _status| button::Style {
        background: Some(theme::bg().into()),
        border: iced::Border {
            color: theme::border(),
            width: 1.0,
            radius: 4.0.into(),
        },
        ..button::Style::default()
    })
    .into()
}

/// The row-level delete: same compact footprint as `small_action`, but red so
/// it reads as destructive before the confirmation modal is opened.
fn small_danger(icon: char, label: &'static str, message: Message) -> Element<'static, Message> {
    let accent = iced::Color::from_rgb(0.95, 0.48, 0.48);
    button(
        row![
            text(icon).font(icons::solid()).size(10.0).color(accent),
            text(i18n::t(label)).size(11).color(accent),
        ]
        .spacing(5)
        .align_y(iced::Alignment::Center),
    )
    .on_press(message)
    .padding([4, 8])
    .style(|_theme: &iced::Theme, _status| button::Style {
        background: Some(iced::Color::from_rgb(0.20, 0.11, 0.12).into()),
        border: iced::Border {
            color: iced::Color::from_rgb(0.42, 0.20, 0.21),
            width: 1.0,
            radius: 4.0.into(),
        },
        ..button::Style::default()
    })
    .into()
}

fn label_nav(row: &settings::LabelRow, selected: bool) -> Element<'static, Message> {
    let color = settings::color_from_hex(&row.label.color).unwrap_or(theme::text_muted());
    let name = row.label.name.clone();
    button(
        row![
            text(glyph::TAG)
                .font(icons::solid())
                .size(11.0)
                .color(color),
            text(name.clone()).size(12),
            horizontal_space(),
            text(row.torrent_count.to_string())
                .size(11)
                .color(theme::text_muted()),
        ]
        .spacing(9)
        .align_y(iced::Alignment::Center),
    )
    .on_press(Message::SelectLabelFilter(name))
    .width(Length::Fill)
    .padding([6, 12])
    .style(move |_theme: &iced::Theme, _status| button::Style {
        background: Some(
            if selected {
                theme::surface()
            } else {
                theme::bg_secondary()
            }
            .into(),
        ),
        text_color: if selected {
            theme::text()
        } else {
            theme::text_secondary()
        },
        border: iced::Border {
            color: if selected {
                theme::primary()
            } else {
                theme::bg_secondary()
            },
            width: 0.0,
            radius: 3.0.into(),
        },
        ..button::Style::default()
    })
    .into()
}

fn nav_button(
    expanded: bool,
    icon: char,
    icon_color: Color,
    label: &'static str,
    count: u32,
    filter: Option<i32>,
    active: Option<i32>,
) -> Element<'static, Message> {
    let selected = active == filter;
    let content: Element<Message> = if expanded {
        row![
            text(icon).font(icons::solid()).size(13.0).color(icon_color),
            text(label).size(13),
            horizontal_space(),
            text(count.to_string()).size(11).color(theme::text_muted()),
        ]
        .spacing(10)
        .align_y(iced::Alignment::Center)
        .into()
    } else {
        container(text(icon).font(icons::solid()).size(14.0).color(icon_color))
            .width(Length::Fill)
            .center_x(Length::Fill)
            .into()
    };
    button(content)
        .on_press(Message::SelectCategory(filter))
        .width(Length::Fill)
        .padding(nav_padding(expanded))
        .style(move |_theme: &iced::Theme, _status| button::Style {
            background: Some(
                if selected {
                    theme::surface()
                } else {
                    theme::bg_secondary()
                }
                .into(),
            ),
            text_color: if selected {
                theme::text()
            } else {
                theme::text_secondary()
            },
            border: iced::Border {
                color: if selected {
                    theme::primary()
                } else {
                    theme::bg_secondary()
                },
                width: 0.0,
                radius: 3.0.into(),
            },
            ..button::Style::default()
        })
        .into()
}

fn nav_stat(
    expanded: bool,
    icon: char,
    icon_color: Color,
    label: &'static str,
    count: u32,
) -> Element<'static, Message> {
    let content: Element<Message> = if expanded {
        row![
            text(icon).font(icons::solid()).size(13.0).color(icon_color),
            text(label).size(13).color(theme::text_secondary()),
            horizontal_space(),
            text(count.to_string()).size(11).color(theme::text_muted()),
        ]
        .spacing(10)
        .align_y(iced::Alignment::Center)
        .into()
    } else {
        container(text(icon).font(icons::solid()).size(14.0).color(icon_color))
            .width(Length::Fill)
            .center_x(Length::Fill)
            .into()
    };
    container(content)
        .padding(nav_padding(expanded))
        .width(Length::Fill)
        .style(|_theme: &iced::Theme| container::Style {
            // The same row chrome as the clickable entries, so "Active" does
            // not look like an orphaned label.
            background: Some(theme::bg_secondary().into()),
            border: iced::Border {
                radius: 3.0.into(),
                ..Default::default()
            },
            ..container::Style::default()
        })
        .into()
}

fn nav_padding(expanded: bool) -> iced::Padding {
    if expanded {
        iced::Padding::from([7, 12])
    } else {
        iced::Padding::from([8, 0])
    }
}

fn toolbar_icon(
    icon: char,
    label: &'static str,
    message: Message,
    enabled: bool,
) -> Element<'static, Message> {
    let content = text(icon)
        .font(icons::solid())
        .size(13.0)
        .color(if enabled {
            theme::text_secondary()
        } else {
            theme::text_muted()
        });
    let labeled = tooltip(
        content,
        text(label).size(11).color(theme::text()),
        iced::widget::tooltip::Position::Top,
    )
    .gap(6)
    .style(tooltip_style);
    let mut control = button(labeled)
        .padding([7, 10])
        .style(move |_theme, _status| button::Style {
            background: Some(
                if enabled {
                    theme::bg_secondary()
                } else {
                    theme::bg()
                }
                .into(),
            ),
            border: iced::Border {
                color: theme::border(),
                width: 1.0,
                radius: 4.0.into(),
            },
            ..button::Style::default()
        });
    if enabled {
        control = control.on_press(message);
    }
    control.into()
}

/// A panel floating above the table canvas: widgets, not canvas. Inside one
/// canvas iced paints every fill before every text, so a menu drawn there has
/// the row text bleeding through its background.
fn floating_menu<'a>(
    x: f32,
    y: f32,
    width: f32,
    item_height: f32,
    items: Vec<(char, String, Message)>,
) -> Element<'a, Message> {
    let entries: Vec<Element<Message>> = items
        .into_iter()
        .map(|(icon, label, message)| {
            let content = row![
                text(icon)
                    .font(icons::solid())
                    .size(11.0)
                    .color(theme::text_muted())
                    .width(Length::Fixed(16.0)),
                text(label).size(12).font(theme::regular()),
            ]
            .spacing(6)
            .align_y(iced::Alignment::Center);
            button(content)
                .on_press(message)
                .padding([0, 8])
                .width(Length::Fill)
                .height(Length::Fixed(item_height))
                .style(menu_item_style)
                .into()
        })
        .collect();
    let panel = container(WidgetColumn::with_children(entries))
        .padding(table::MENU_PADDING as u16)
        .width(Length::Fixed(width))
        .style(|_theme: &iced::Theme| container::Style {
            background: Some(theme::surface().into()),
            border: iced::Border {
                color: theme::border(),
                width: 1.0,
                radius: 6.0.into(),
            },
            ..container::Style::default()
        });
    column![
        vertical_space().height(Length::Fixed(y)),
        row![horizontal_space().width(Length::Fixed(x)), panel].width(Length::Fill),
        vertical_space(),
    ]
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

/// Tooltips need their own panel: the default style has no background on the
/// light palette, which made the toolbar hints hard to read.
fn tooltip_style(_theme: &iced::Theme) -> container::Style {
    container::Style {
        background: Some(theme::bg_secondary().into()),
        border: iced::Border {
            color: theme::border(),
            width: 1.0,
            radius: 4.0.into(),
        },
        text_color: Some(theme::text()),
        ..container::Style::default()
    }
}

fn menu_item_style(_theme: &iced::Theme, status: button::Status) -> button::Style {
    let background = match status {
        button::Status::Hovered | button::Status::Pressed => {
            theme::mix(theme::surface(), theme::border(), 0.45)
        }
        _ => Color::TRANSPARENT,
    };
    button::Style {
        background: Some(background.into()),
        text_color: theme::text(),
        border: iced::Border {
            radius: 4.0.into(),
            ..Default::default()
        },
        ..button::Style::default()
    }
}

fn icon_button(icon: char, message: Message) -> Element<'static, Message> {
    button(
        text(icon)
            .font(icons::solid())
            .size(11.0)
            .color(theme::text_secondary()),
    )
    .on_press(message)
    .padding([4, 6])
    .style(|_theme: &iced::Theme, _status| button::Style {
        background: Some(theme::bg_secondary().into()),
        border: iced::Border {
            color: theme::border(),
            width: 1.0,
            radius: 4.0.into(),
        },
        ..button::Style::default()
    })
    .into()
}

fn icon_nav(
    expanded: bool,
    icon: char,
    icon_color: Color,
    label: &'static str,
    message: Message,
) -> Element<'static, Message> {
    let content: Element<Message> = if expanded {
        row![
            text(icon).font(icons::solid()).size(13.0).color(icon_color),
            text(label).size(13).color(theme::text_secondary()),
        ]
        .spacing(10)
        .align_y(iced::Alignment::Center)
        .into()
    } else {
        container(text(icon).font(icons::solid()).size(14.0).color(icon_color))
            .width(Length::Fill)
            .center_x(Length::Fill)
            .into()
    };
    button(content)
        .on_press(message)
        .width(Length::Fill)
        .padding(nav_padding(expanded))
        .style(|_theme: &iced::Theme, _status| button::Style {
            background: Some(theme::bg_secondary().into()),
            border: iced::Border {
                color: theme::bg_secondary(),
                width: 0.0,
                radius: 3.0.into(),
            },
            ..button::Style::default()
        })
        .into()
}

/// The status bar numbers; a missing client never shows a stale poll.
fn status_numbers(
    connected: bool,
    status: Option<&ServerStatus>,
    fallback_total: u32,
) -> (u64, u64, u32, u32) {
    match status.filter(|_| connected) {
        Some(status) => (
            status.download_rate,
            status.upload_rate,
            status.active,
            status.torrent_count,
        ),
        None => (0, 0, 0, fallback_total),
    }
}

/// Whether the "select all matching" offer belongs under the toolbar: the
/// whole loaded page is selected, but the filter matches more than that page.
fn offers_select_all(total: usize, loaded: usize, selected: usize) -> bool {
    loaded > 0 && total > loaded && selected == loaded
}

fn state_style(state: ConnectionState) -> (&'static str, Color) {
    match state {
        ConnectionState::Idle => (i18n::t("idle"), theme::text_muted()),
        ConnectionState::Connecting => (i18n::t("connecting"), theme::connecting()),
        ConnectionState::Connected => (i18n::t("connected"), theme::downloading()),
        ConnectionState::Reconnecting => (i18n::t("reconnecting"), theme::connecting()),
        ConnectionState::Offline => (i18n::t("offline"), theme::text_muted()),
    }
}

/// What the desktop handed over: a `.torrent` file or a magnet link.
///
/// The desktop entry uses `%U`, so a path arrives as a `file://` URI.
enum TorrentArg {
    Path(PathBuf),
    Magnet(String),
}

/// Classifies one positional argument from the desktop entry.
fn torrent_arg(arg: &str) -> Option<TorrentArg> {
    let arg = arg.trim();
    if arg.is_empty() || arg.starts_with('-') {
        return None;
    }
    if arg.to_ascii_lowercase().starts_with("magnet:") {
        return Some(TorrentArg::Magnet(arg.to_owned()));
    }
    if arg.len() > 7 && arg[..7].eq_ignore_ascii_case("file://") {
        let path = PathBuf::from(percent_decode(&arg[7..]));
        let torrent = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("torrent"));
        return torrent.then_some(TorrentArg::Path(path));
    }
    let path = PathBuf::from(arg);
    let torrent = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("torrent"));
    torrent.then_some(TorrentArg::Path(path))
}

/// A display name for a magnet: its `dn` parameter, else the short info hash,
/// so the new row is never nameless while the metadata is on its way.
fn magnet_name(uri: &str) -> String {
    if let Some((_, query)) = uri.split_once('?') {
        for pair in query.split('&') {
            if let Some(value) = pair.strip_prefix("dn=") {
                let decoded = percent_decode(value);
                if !decoded.trim().is_empty() {
                    return decoded.trim().to_owned();
                }
            }
        }
    }
    let lower = uri.to_ascii_lowercase();
    if let Some(index) = lower.find("urn:btih:") {
        return uri[index + 9..].chars().take(8).collect();
    }
    String::new()
}

/// `%20`-style escapes in a `file://` URI or a magnet's `dn`.
fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok();
            if let Some(byte) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                output.push(byte);
                index += 3;
                continue;
            }
        }
        output.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&output).into_owned()
}

fn detail_row<'a>(label: &'a str, value: String, dim: Color) -> Element<'a, Message> {
    row![
        text(i18n::translate(label))
            .size(11)
            .width(Length::Fixed(84.0))
            .color(dim),
        text(value).size(12),
    ]
    .spacing(8)
    .into()
}

/// A borderless icon button from the bundled solid set, so the small
/// controls share the sidebar's icon vocabulary.
fn icon_action<'a>(glyph_char: char, message: Message, enabled: bool) -> Element<'a, Message> {
    button(
        text(glyph_char.to_string())
            .font(icons::solid())
            .size(11.0)
            .color(if enabled {
                theme::text_secondary()
            } else {
                theme::text_muted()
            }),
    )
    .on_press_maybe(enabled.then_some(message))
    .padding([3, 6])
    .style(|_theme: &iced::Theme, status| button::Style {
        background: match status {
            iced::widget::button::Status::Hovered => Some(theme::surface().into()),
            _ => None,
        },
        text_color: theme::text_secondary(),
        ..button::Style::default()
    })
    .into()
}

/// A secondary control's fill: the surface with enough accent mixed in that a
/// palette change is visible without competing with the primary action.
fn accent_soft() -> Color {
    theme::mix(theme::surface(), theme::primary(), 0.20)
}

fn accent_border(radius: f32) -> iced::Border {
    iced::Border {
        color: theme::primary(),
        width: 1.0,
        radius: radius.into(),
    }
}

fn action_button<'a>(label: &'a str, message: Message, enabled: bool) -> Element<'a, Message> {
    let button = button(text(i18n::translate(label)).size(12))
        .padding([3, 10])
        .style(|_theme: &iced::Theme, status| {
            let (background, text_color) = match status {
                iced::widget::button::Status::Hovered => (
                    theme::mix(theme::primary(), iced::Color::WHITE, 0.18),
                    iced::Color::WHITE,
                ),
                iced::widget::button::Status::Pressed => (
                    theme::mix(theme::primary(), iced::Color::WHITE, 0.06),
                    iced::Color::WHITE,
                ),
                _ => (theme::primary(), iced::Color::WHITE),
            };
            button::Style {
                background: Some(background.into()),
                text_color,
                border: iced::Border {
                    radius: 4.0.into(),
                    ..iced::Border::default()
                },
                ..button::Style::default()
            }
        });
    if enabled {
        button.on_press(message).into()
    } else {
        // A disabled action must look disabled: without this it kept the
        // primary style and read as clickable (e.g. Save while loading).
        button
            .style(|_theme, _status| iced::widget::button::Style {
                background: Some(theme::bg().into()),
                text_color: theme::text_muted(),
                border: iced::Border {
                    color: theme::border(),
                    width: 1.0,
                    radius: 4.0.into(),
                },
                ..iced::widget::button::Style::default()
            })
            .into()
    }
}

/// A drilled-in settings page: a back arrow and the title, like the GNOME
/// settings panels.
fn settings_back_header(title: String, back: Message) -> Element<'static, Message> {
    row![
        button(
            text(glyph::CHEVRON_LEFT)
                .font(icons::solid())
                .size(12.0)
                .color(theme::text_secondary()),
        )
        .on_press(back)
        .padding([3, 7])
        .style(|_theme: &iced::Theme, status| button::Style {
            background: Some(
                if matches!(status, button::Status::Hovered) {
                    theme::surface()
                } else {
                    iced::Color::TRANSPARENT
                }
                .into(),
            ),
            border: iced::Border {
                radius: 4.0.into(),
                ..iced::Border::default()
            },
            ..button::Style::default()
        }),
        text(title).size(14).font(theme::semibold()),
        horizontal_space(),
    ]
    .spacing(6)
    .align_y(iced::Alignment::Center)
    .into()
}

/// A destructive action: muted red, compact, visibly different from Save.
fn danger_button<'a>(label: &'a str, message: Message, enabled: bool) -> Element<'a, Message> {
    let widget = button(text(label).size(12))
        .padding([3, 10])
        .style(|_, status| iced::widget::button::Style {
            background: Some(match status {
                iced::widget::button::Status::Hovered => {
                    iced::Color::from_rgb(0.30, 0.13, 0.14).into()
                }
                iced::widget::button::Status::Pressed => {
                    iced::Color::from_rgb(0.36, 0.15, 0.16).into()
                }
                _ => iced::Color::from_rgb(0.20, 0.11, 0.12).into(),
            }),
            text_color: iced::Color::from_rgb(0.95, 0.48, 0.48),
            border: iced::border::rounded(6),
            ..iced::widget::button::Style::default()
        });
    if enabled {
        widget.on_press(message).into()
    } else {
        widget.into()
    }
}

fn pause_reason_label(bits: u32) -> String {
    let mut names = Vec::new();
    if bits & 1 != 0 {
        names.push("user");
    }
    if bits & 2 != 0 {
        names.push("scheduler");
    }
    if bits & 4 != 0 {
        names.push("disk guard");
    }
    if bits & 8 != 0 {
        names.push("ratio");
    }
    if names.is_empty() {
        "-".to_owned()
    } else {
        names.join(", ")
    }
}

/// Count, free space and low state of the disks that carry zones.
fn zoned_disks(disks: &[DiskRow]) -> (usize, u64, bool) {
    let zoned: Vec<&DiskRow> = disks.iter().filter(|disk| !disk.zones.is_empty()).collect();
    let free = zoned.iter().map(|disk| disk.free).sum();
    let low = zoned.iter().any(|disk| disk.low);
    (zoned.len(), free, low)
}

fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.1} GiB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

/// A unix timestamp as a short age: `12 s`, `3 min`, `5 h`, `2 d`.
/// HH:MM for one audit entry (local time).
fn audit_time(at_unix: i64) -> String {
    chrono::DateTime::from_timestamp(at_unix, 0)
        .map(|utc| {
            utc.with_timezone(&chrono::Local)
                .format("%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

fn relative_epoch(epoch: u64) -> String {
    let now = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or(0);
    let secs = now.saturating_sub(epoch);
    if secs < 60 {
        format!("{secs} s")
    } else if secs < 3600 {
        format!("{} min", secs / 60)
    } else if secs < 86_400 {
        format!("{} h", secs / 3600)
    } else {
        format!("{} d", secs / 86_400)
    }
}

fn read_rss_kb() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    for line in status.lines() {
        if let Some(value) = line.strip_prefix("VmRSS:") {
            return value
                .split_whitespace()
                .next()
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
        }
    }
    0
}

/// Opens a directory in the desktop's file manager.
fn open_in_file_manager(path: &str) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer").arg(path).spawn()?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(path).spawn()?;
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        std::process::Command::new("xdg-open").arg(path).spawn()?;
    }
    Ok(())
}

/// Window class / taskbar identity, in the shape each platform accepts.
fn window_platform_specific() -> iced::window::settings::PlatformSpecific {
    #[cfg(target_os = "linux")]
    {
        // The WM class (the desktop entry's StartupWMClass) is what lets
        // GNOME group the window with its launcher and show its icon.
        iced::window::settings::PlatformSpecific {
            application_id: "ferrent".to_owned(),
            ..iced::window::settings::PlatformSpecific::default()
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        iced::window::settings::PlatformSpecific::default()
    }
}

fn main() -> iced::Result {
    // A `.torrent` opened from the desktop starts this binary again; hand the
    // argument to the running window instead of opening a second one.
    if !instance::forward_or_listen() {
        return Ok(());
    }
    let _telemetry = ferrent_telemetry::init("ferrent-gui");
    // The window opens at the last size and place; the config is read here
    // because the window is created before the app state exists.
    let startup = GuiConfig::load(&GuiConfig::default_path()).unwrap_or_default();
    let window_size = startup
        .window
        .as_ref()
        .map_or(Size::new(1440.0, 900.0), |w| {
            Size::new(w.width.max(640.0), w.height.max(480.0))
        });
    let window_position = startup
        .window
        .as_ref()
        .and_then(|w| match (w.x, w.y) {
            (Some(x), Some(y)) => Some(iced::window::Position::Specific(Point::new(x, y))),
            _ => None,
        })
        .unwrap_or_default();
    let app = iced::application("Ferrent", App::update, App::view)
        .theme(|_state| theme::iced_theme())
        .default_font(theme::regular())
        .font(theme::REGULAR_BYTES)
        .font(theme::MEDIUM_BYTES)
        .font(theme::SEMIBOLD_BYTES)
        .font(icons::SOLID_BYTES)
        .subscription(App::subscription)
        .window(iced::window::Settings {
            size: window_size,
            position: window_position,
            icon: iced::window::icon::from_file_data(theme::ICON_BYTES, None).ok(),
            platform_specific: window_platform_specific(),
            ..iced::window::Settings::default()
        });

    let result = app.run_with(|| {
        let mut state = App::default();
        let task = state.boot();
        (state, task)
    });
    if let Err(error) = &result {
        let error: &(dyn std::error::Error + 'static) = error;
        if !ferrent_telemetry::is_expected(error) {
            ferrent_telemetry::capture_error(error);
        }
    }
    result
}

/// The host of an announce URL, for the tracker column and filter preview.
fn announce_host(url: &str) -> String {
    url.split_once("://")
        .map_or(url, |(_scheme, rest)| rest)
        .split(['/', '?'])
        .next()
        .unwrap_or_default()
        .to_owned()
}

fn import_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod import_gate_tests {
    use super::*;

    #[test]
    fn only_a_daemon_that_reports_the_platform_hides_the_entry() {
        assert!(import_visible(None));
        assert!(import_visible(Some(&ServerStatus {
            import_enabled: true,
            ..ServerStatus::default()
        })));
        assert!(!import_visible(Some(&ServerStatus {
            import_enabled: false,
            ..ServerStatus::default()
        })));
    }
}

#[cfg(test)]
mod toolbar_i18n_tests {
    use super::*;

    #[test]
    fn every_toolbar_label_has_a_hungarian_translation() {
        i18n::install(i18n::Lang::Hu);
        for label in [
            "Add torrent",
            "Remove selected",
            "Search",
            "Pause selected",
            "Resume selected",
            "Move up in queue",
            "Move down in queue",
            "Refresh",
            "Close search",
            "Search torrents…",
        ] {
            assert_ne!(i18n::t(label), label, "missing translation for {label:?}");
        }
    }
}

#[cfg(test)]
mod status_bar_tests {
    use super::*;

    #[test]
    fn only_zoned_disks_reach_the_sidebar() {
        let disk = |zones: usize, free: u64, low: bool| DiskRow {
            mount: format!("/mnt/{zones}"),
            free,
            low,
            zones: vec![ferrent_gui::settings::ZoneView::default(); zones],
            ..DiskRow::default()
        };
        assert_eq!(
            zoned_disks(&[disk(0, 10, true), disk(0, 20, true)]),
            (0, 0, false),
            "system disks alone show nothing"
        );
        assert_eq!(
            zoned_disks(&[disk(0, 10, true), disk(2, 100, false)]),
            (1, 100, false)
        );
        assert_eq!(
            zoned_disks(&[disk(1, 50, true), disk(1, 60, false)]),
            (2, 110, true)
        );
    }

    fn status() -> ServerStatus {
        ServerStatus {
            torrent_count: 9,
            download_rate: 100,
            upload_rate: 50,
            active: 3,
            ..ServerStatus::default()
        }
    }

    #[test]
    fn the_full_selection_offer_needs_a_bigger_match_set() {
        assert!(
            offers_select_all(916, 100, 100),
            "a fully selected page of a longer list offers every match"
        );
        assert!(
            !offers_select_all(100, 100, 100),
            "nothing more to offer when the page is the whole list"
        );
        assert!(!offers_select_all(916, 100, 3), "partial selection");
        assert!(!offers_select_all(0, 0, 0), "empty list");
        assert!(
            !offers_select_all(916, 100, 916),
            "the offer retires once every match is selected"
        );
    }

    #[test]
    fn the_add_server_form_starts_empty() {
        // The editor used to open with the active profile's values, which read
        // as a prefilled suggestion and hid that a new name was needed.
        let fields = Fields::blank();
        assert!(fields.name.is_empty());
        assert!(fields.server.is_empty());
        assert!(fields.ca.is_empty());
        assert!(fields.token.is_empty());
    }

    #[test]
    fn the_desktop_hand_over_is_classified() {
        assert!(matches!(
            torrent_arg("magnet:?xt=urn:btih:0123456789abcdef"),
            Some(TorrentArg::Magnet(_))
        ));
        assert!(
            matches!(
                torrent_arg("MAGNET:?xt=urn:btih:0123"),
                Some(TorrentArg::Magnet(_))
            ),
            "the scheme is case insensitive"
        );
        let Some(TorrentArg::Path(path)) = torrent_arg("file:///tmp/a%20b.torrent") else {
            panic!("a file URI must become a path");
        };
        assert_eq!(path, PathBuf::from("/tmp/a b.torrent"));
        assert!(matches!(
            torrent_arg("/tmp/x.torrent"),
            Some(TorrentArg::Path(_))
        ));
        assert!(torrent_arg("/tmp/x.txt").is_none());
        assert!(torrent_arg("--measure").is_none());
    }

    #[test]
    fn a_magnet_names_itself_from_dn_or_the_hash() {
        assert_eq!(
            magnet_name("magnet:?xt=urn:btih:0123456789abcdef&dn=Some%20File"),
            "Some File"
        );
        assert_eq!(
            magnet_name("magnet:?xt=urn:btih:0123456789abcdef"),
            "01234567",
            "without dn the short hash keeps the row identifiable"
        );
    }

    #[test]
    fn a_disconnected_client_never_shows_a_stale_poll() {
        let status = status();
        assert_eq!(status_numbers(true, Some(&status), 0), (100, 50, 3, 9));
        assert_eq!(
            status_numbers(false, Some(&status), 7),
            (0, 0, 0, 7),
            "the last poll must not look live while offline"
        );
        assert_eq!(status_numbers(true, None, 7), (0, 0, 0, 7));
    }
}
