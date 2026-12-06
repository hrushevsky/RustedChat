//! egui front-end: top bar (provider/model), sidebar, chat view and input.

mod changes;
mod chats;
mod commands_dialog;
mod conversation;
mod edit;
mod files;
mod icons;
mod input;
mod markdown;
mod models;
mod models_ctl;
mod palette;
mod search;
mod sessions;
mod settings;
mod shot;
mod side;
mod theme;
mod top;

use chats::export_menu;
use commands_dialog::CommandsDialog;
use conversation::{approval_key, fit_to_width};
use models::{InfoState, ModelsAction, ModelsDialog, PullState};
use settings::{Action as SettingsAction, Found, SettingsDialog};

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use egui::{Color32, Key, Modifiers, RichText};
use egui_commonmark::CommonMarkCache;
use futures::StreamExt;
use tokio::runtime::Handle;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::agent::compact::{self, CompactionOutcome};
use crate::agent::stats;
use crate::agent::{
    AgentEvent, Approver, DEFAULT_SYSTEM_PROMPT, Decision, GenStats, PLAIN_SYSTEM_PROMPT,
    PLAN_PROMPT, TurnOutcome, TurnParams, prompt_setup, run_turn,
};
use crate::attach::{self, Attachment};
use crate::backend::{BackendStatus, Launcher};
use crate::commands::{self, Expansion, SlashCommand};
use crate::config::{Config, ModelInfo, ProviderConfig, Settings};
use crate::context::{
    ContextUsage, HeuristicEstimator, Level, MESSAGE_OVERHEAD, TokenEstimator, message_tokens,
};
use crate::export;
use crate::fonts::{self, FontEntry};
use crate::links;
use crate::prefs::{self, Prefs, Theme};
use crate::project::{self, Instructions};
use crate::providers::ollama::{LoadedModel, OllamaClient, OllamaInfo, PullEvent};
use crate::providers::{self, Message, Provider, ProviderError, Role, ToolCall, Usage};
use crate::storage::{self, SessionInfo, Store};
use crate::tools::journal::ChangeJournal;
use crate::tools::{self, ApprovalRequest, ToolContext};
use crate::voice::{self, Backend, Recording, VoiceConfig};

const INPUT_ID: &str = "chat_input";

/// One row of the transcript. Only `Message` rows are sent to the model.
enum Entry {
    Message(Message),
    Notice(String),
    Error(String),
    /// Speed of the reply shown just above (not sent to the model, not saved).
    Stats(GenStats),
    /// What the model thought before the reply below (not sent back, not saved).
    Thinking(String),
}

impl Entry {
    fn message(&self) -> Option<&Message> {
        match self {
            Entry::Message(m) => Some(m),
            _ => None,
        }
    }
}

enum Discovery {
    Idle,
    Loading,
    Failed(String),
}

/// A configured provider plus its runtime state.
struct ProviderSlot {
    config: ProviderConfig,
    provider: Result<Arc<dyn Provider>, String>,
    models: Vec<ModelInfo>,
    selected_model: Option<String>,
    discovery: Discovery,
    /// State of the autostarted server; `None` when it was not (yet) managed by us.
    backend: Option<BackendStatus>,
    /// Models the server reported (before merging with config overrides).
    discovered: Vec<String>,
    /// Real context windows reported by the server, per model.
    detected: HashMap<String, usize>,
    /// Models the server refused native tool calls for (learned while chatting).
    text_only: std::collections::HashSet<String>,
    /// What the server holds in memory, when it is Ollama (polled every few seconds).
    memory: Option<Vec<LoadedModel>>,
    /// The server answered but is not Ollama: no memory information exists.
    not_ollama: bool,
}

impl ProviderSlot {
    fn new(config: ProviderConfig) -> Self {
        let provider = providers::build(&config).map_err(|e| e.to_string());
        let models = config.resolve_models(&[]);
        let selected_model = models.first().map(|m| m.id.clone());
        Self {
            config,
            provider,
            models,
            selected_model,
            discovery: Discovery::Idle,
            backend: None,
            discovered: Vec::new(),
            detected: HashMap::new(),
            text_only: std::collections::HashSet::new(),
            memory: None,
            not_ollama: false,
        }
    }

    /// Recomputes the model list from the config, the discovered names and the
    /// detected windows. A window set explicitly in the config wins; otherwise the
    /// server's own number beats the provider default.
    fn rebuild_models(&mut self) {
        let mut models = self.config.resolve_models(&self.discovered);
        for m in &mut models {
            if !self.context_is_explicit(&m.id)
                && let Some(&n) = self.detected.get(&m.id)
            {
                m.context_tokens = n;
            }
        }
        for m in &mut models {
            if self.text_only.contains(&m.id) {
                m.supports_native_tools = false;
                m.text_tool_calls = true;
            }
        }
        self.models = models;
        let valid = self
            .selected_model
            .as_ref()
            .is_some_and(|id| self.models.iter().any(|m| &m.id == id));
        if !valid {
            self.selected_model = self.models.first().map(|m| m.id.clone());
        }
    }

    fn context_is_explicit(&self, model_id: &str) -> bool {
        self.config
            .models
            .iter()
            .any(|m| m.id == model_id && m.context_tokens.is_some())
    }

    /// A short note for the top bar about where the window size comes from;
    /// the flag marks a mismatch worth a warning color.
    fn context_note(&self, model_id: &str) -> Option<(String, bool)> {
        let detected = *self.detected.get(model_id)?;
        let configured = self
            .config
            .models
            .iter()
            .find(|m| m.id == model_id)
            .and_then(|m| m.context_tokens);
        match configured {
            Some(c) if c != detected => {
                Some((format!("server reports {detected}; config says {c}"), true))
            }
            Some(_) => Some(("matches the server".to_string(), false)),
            None => Some(("detected from the server".to_string(), false)),
        }
    }

    fn model(&self) -> Option<&ModelInfo> {
        let wanted = self.selected_model.as_deref()?;
        self.models.iter().find(|m| m.id == wanted)
    }
}

/// What a chat is for. Chat: a plain conversation (no files, no commands; web
/// only if allowed). Code: work on a project folder with the file and command tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Chat,
    Code,
}

impl Mode {
    const ALL: [Mode; 2] = [Mode::Chat, Mode::Code];

    fn label(self) -> &'static str {
        match self {
            Mode::Chat => "Chat",
            Mode::Code => "Code",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Mode::Chat => {
                "Plain conversations. The model cannot see your files or run commands; \
                 it can search the web if you allow that."
            }
            Mode::Code => {
                "Work on a project folder: the model reads and edits its files and can run \
                 commands (every change and command asks first)."
            }
        }
    }
}

/// Voice input: idle, recording, or waiting for the text.
enum VoiceState {
    Idle,
    Recording(Recording),
    Transcribing,
}

/// The installed fonts offered in Settings.
enum FontList {
    NotLoaded,
    Loading,
    Ready(Vec<FontEntry>),
}

/// What the user decided about a proposed plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlanChoice {
    Execute,
    Revise,
    Dismiss,
}

/// Where "Export" sends a chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExportFormat {
    Markdown,
    Html,
    /// Markdown on the clipboard instead of a file.
    Clipboard,
}

enum UiEvent {
    Agent {
        turn: u64,
        event: AgentEvent,
    },
    Models {
        provider: usize,
        result: Result<Vec<String>, String>,
    },
    Backend {
        provider: usize,
        status: BackendStatus,
    },
    Folder(PathBuf),
    /// Files chosen in the "Attach" dialog.
    Files(Vec<PathBuf>),
    /// A chat export finished: the file written, or why it failed.
    Exported(Result<PathBuf, String>),
    /// The system fonts that can show Ukrainian.
    Fonts(Vec<FontEntry>),
    /// The text of a dictation, or why it failed.
    Voice(Result<String, String>),
    /// The pages behind the links of a message (url, text or why not).
    Links(Vec<(String, Result<String, String>)>),
    /// Result of a manual "Compact" run (`None` = nothing to compact).
    Compaction(Result<Option<CompactionOutcome>, String>),
    /// The server told us the real context window of a model.
    ContextDetected {
        provider: usize,
        model: String,
        tokens: usize,
    },
    /// Result of looking for running local servers.
    ServersFound(Vec<Found>),
    /// Installed models of an Ollama provider (`None` = the server is not Ollama).
    OllamaInfo {
        provider: usize,
        result: Result<Option<OllamaInfo>, String>,
    },
    /// Progress of the running model download.
    Pull {
        id: u64,
        update: PullUpdate,
    },
    /// Result of unloading a model from memory.
    ModelUnloaded {
        provider: usize,
        name: String,
        result: Result<(), String>,
    },
    /// Result of deleting an installed model.
    ModelDeleted {
        provider: usize,
        name: String,
        result: Result<(), String>,
    },
    /// The agent needs a decision; dropping `respond` counts as a rejection.
    Approval {
        turn: u64,
        request: ApprovalRequest,
        respond: oneshot::Sender<Decision>,
    },
}

/// Forwards approval requests of the agent to the UI and waits for the answer.
struct UiApprover {
    tx: UnboundedSender<UiEvent>,
    ctx: egui::Context,
    turn: u64,
}

#[async_trait]
impl Approver for UiApprover {
    async fn approve(&self, request: &ApprovalRequest) -> Decision {
        let (respond, answer) = oneshot::channel();
        let event = UiEvent::Approval {
            turn: self.turn,
            request: request.clone(),
            respond,
        };
        if self.tx.send(event).is_err() {
            return Decision::Reject;
        }
        self.ctx.request_repaint();
        answer.await.unwrap_or(Decision::Reject)
    }
}

struct PendingApproval {
    request: ApprovalRequest,
    respond: Option<oneshot::Sender<Decision>>,
    shown_at: std::time::Instant,
}

/// Keyboard shortcuts ignore the first moments after an approval card appears,
/// so keys typed ahead for something else cannot approve it by accident.
const SHORTCUT_ARM_DELAY: std::time::Duration = std::time::Duration::from_millis(500);

/// What the download task reports.
enum PullUpdate {
    Event(PullEvent),
    Failed(String),
    Cancelled,
}

/// A chat title being edited in the sidebar.
struct Renaming {
    id: i64,
    text: String,
    /// The edit box still has to grab keyboard focus (first frame).
    needs_focus: bool,
}

/// Longest chat title, in characters.
const MAX_TITLE_CHARS: usize = 80;

/// Server-reported token count, valid for the first `count` messages.
struct Calibration {
    count: usize,
    tokens: usize,
    model_key: String,
}

struct ActiveTurn {
    id: u64,
    cancel: CancellationToken,
    /// Whether the turn already produced an assistant message.
    produced_message: bool,
    /// When the request being waited for was sent.
    waiting_since: std::time::Instant,
    /// When the first token of the current reply arrived.
    first_token_at: Option<std::time::Instant>,
}

pub struct ChatApp {
    rt: Handle,
    settings: Settings,
    config_path: PathBuf,
    slots: Vec<ProviderSlot>,
    selected_provider: usize,
    /// Starts local servers on demand; stops the ones it started when dropped.
    launcher: Arc<Launcher>,

    entries: Vec<Entry>,
    /// Assistant text of the turn in progress.
    streaming: Option<String>,
    /// The model's reasoning of the reply being waited for (display only).
    thinking: Option<String>,
    input: String,
    project_dir: String,
    /// Off = a plain conversation: no tools, no AGENTS.md, no file access.
    use_project: bool,
    /// The chat list on the left can be hidden to give the conversation more room.
    show_chats: bool,
    /// Look: theme, fonts (file paths) and the widest the chat column may get.
    theme: Theme,
    font: Option<String>,
    code_font: Option<String>,
    chat_width: u32,
    saved_chat_width: u32,
    /// Code mode: "Plan first" is on (remembered in prefs.toml).
    plan_first: bool,
    /// The approved plan is being carried out (tools are fully on for this turn).
    executing_plan: bool,
    /// The last turn was a plan turn and its plan waits for the user's decision.
    plan_ready: bool,
    /// The running turn was started in plan mode.
    plan_turn: bool,
    /// System fonts that can show Ukrainian; found in the background when first needed.
    font_list: FontList,
    /// Developer aid: take a picture of the window and quit (see `shot.rs`).
    shot: Option<shot::Plan>,
    /// Links in the message are being read: cancelled by Stop.
    link_fetch: Option<CancellationToken>,
    /// The links of the message being sent are already read (send continues).
    links_done: bool,
    /// Only tests turn this on: lets link reading reach a local test server.
    web_allow_private: bool,
    /// The project's file tree (right panel, Code mode) and what the model touched.
    file_tree: files::FileTree,
    touch_cache: (usize, PathBuf, HashMap<PathBuf, files::Touch>),
    voice: VoiceState,
    /// Where to look for the recorder program (`None` = the real PATH; tests use another).
    recorder_path: Option<std::ffi::OsString>,
    /// When the Models window last asked the server what is in memory.
    models_polled: std::time::Instant,
    /// When the memory shown in the top bar was last refreshed.
    memory_polled: std::time::Instant,
    /// Files waiting to go out with the next message.
    attachments: Vec<Attachment>,
    /// Why the last attempt to attach something failed.
    attach_error: Option<String>,
    last_usage: Option<Usage>,

    turn: Option<ActiveTurn>,
    next_turn_id: u64,
    events_tx: UnboundedSender<UiEvent>,
    events_rx: UnboundedReceiver<UiEvent>,
    markdown: CommonMarkCache,
    focus_input: bool,
    /// Set by the "latest message" button: jump to the end of the chat next frame.
    scroll_to_latest: bool,
    /// Last zoom factor written to the preferences file.
    saved_zoom: f32,
    /// Value shown by the zoom slider while it is being dragged.

    /// Every approved file change, for undo.
    journal: Arc<ChangeJournal>,
    /// `run_command` switch (starts from the config, changeable in the sidebar).
    allow_commands: bool,
    /// Web tools in Code mode.
    allow_web: bool,
    /// Web tools in Chat mode (on by default: the web is all a plain chat can reach).
    allow_web_chat: bool,
    pending_approval: Option<PendingApproval>,
    /// Told to the model with the next message (e.g. "the user undid a change").
    undo_notes: Vec<String>,
    calibration: Option<Calibration>,
    /// Cached tokens of system prompt + tool schemas, with the key they were computed for.
    overhead: (String, usize),

    /// Saved chats (`None` when the database could not be opened).
    store: Option<Store>,
    store_error: Option<String>,
    sessions: Vec<SessionInfo>,
    /// The saved chat that is open; created with the first message.
    current_session: Option<i64>,

    /// Summary of the first `summarized_count` messages (what the model sees
    /// instead of them); the chat on screen stays complete.
    summary: Option<String>,
    summarized_count: usize,
    auto_compact: bool,
    /// A manual compaction is running.
    compacting: bool,
    compact_cancel: Option<CancellationToken>,
    /// Show the "Compact now" offer after a context overflow.
    compact_offer: bool,

    egui_ctx: egui::Context,
    settings_dialog: Option<SettingsDialog>,
    renaming: Option<Renaming>,
    /// Slash commands (`/review ...`), loaded from commands.toml.
    commands: Vec<SlashCommand>,
    commands_dialog: Option<CommandsDialog>,
    /// Highlighted row of the slash-command popup.
    slash_sel: usize,
    /// The input text for which the popup was dismissed with Esc.
    slash_dismissed: Option<String>,
    /// The Changes window (files the model changed, with Revert) is open.
    changes: Option<changes::ChangesView>,
    /// One of your messages is being edited in the message box.
    editing: Option<edit::Editing>,
    /// Tags of a chat being edited in the sidebar (same box as renaming).
    tag_edit: Option<Renaming>,
    /// Only chats with this tag are listed.
    tag_filter: Option<String>,
    /// The search box above the chat list and its results.
    search: search::ChatSearch,
    /// A message found by the search, shown after its chat was opened.
    jump: Option<search::Jump>,
    /// The command palette (Ctrl+K) is open.
    palette: Option<palette::Palette>,

    models_dialog: Option<ModelsDialog>,
    /// The running download (kept here so closing the window does not stop it).
    pull: Option<PullState>,
    next_pull_id: u64,
    /// A freshly downloaded model to select as soon as it shows up in the list.
    pending_select: Option<String>,

    /// The project's AGENTS.md as it will be sent, and the key it was loaded for.
    instructions: Option<Instructions>,
    instructions_key: String,
}

/// Ids of the two icon buttons beside the message box (fixed so tests can find them).
const ATTACH_BUTTON: &str = "attach_button";
const MIC_BUTTON: &str = "mic_button";

/// The chat column is never laid out narrower than this (points). In a narrower
/// panel it keeps this width and gets a horizontal scroll bar instead.
const MIN_CHAT_WIDTH: f32 = 360.0;

impl ChatApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        rt: Handle,
        config: Config,
        config_path: PathBuf,
    ) -> Self {
        let store = Store::open_default();
        Self::with_store(cc.egui_ctx.clone(), rt, config, config_path, store)
    }

    /// Like [`new`](Self::new) but with an explicit chat database (used by tests).
    fn with_store(
        egui_ctx: egui::Context,
        rt: Handle,
        config: Config,
        config_path: PathBuf,
        store: Result<Store, crate::storage::StoreError>,
    ) -> Self {
        let initial_prefs = Prefs::load();
        let initial_zoom = initial_prefs.zoom;
        egui_ctx.set_zoom_factor(initial_zoom);
        egui_ctx.set_theme(initial_prefs.theme.preference());
        theme::apply(&egui_ctx);
        if initial_prefs.font.is_some() || initial_prefs.code_font.is_some() {
            let (defs, problems) = fonts::definitions(
                initial_prefs.font.as_deref().map(Path::new),
                initial_prefs.code_font.as_deref().map(Path::new),
            );
            for p in problems {
                tracing::warn!("font: {p}");
            }
            egui_ctx.set_fonts(defs);
        }
        let (events_tx, events_rx) = unbounded_channel();
        let slots: Vec<ProviderSlot> = config
            .providers
            .into_iter()
            .map(ProviderSlot::new)
            .collect();
        let slash_commands = commands::load(&commands::path_beside(&config_path));
        let mut app = Self {
            rt,
            settings: config.settings,
            config_path,
            slots,
            selected_provider: 0,
            launcher: Arc::new(Launcher::new()),
            entries: Vec::new(),
            streaming: None,
            thinking: None,
            input: String::new(),
            use_project: Prefs::load().use_project,
            show_chats: Prefs::load().show_chats,
            theme: Prefs::load().theme,
            font: Prefs::load().font,
            code_font: Prefs::load().code_font,
            chat_width: Prefs::load().chat_width,
            saved_chat_width: Prefs::load().chat_width,
            plan_first: Prefs::load().plan_first,
            executing_plan: false,
            plan_ready: false,
            plan_turn: false,
            font_list: FontList::NotLoaded,
            shot: shot::Plan::from_env(),
            link_fetch: None,
            links_done: false,
            web_allow_private: false,
            file_tree: files::FileTree::default(),
            touch_cache: (usize::MAX, PathBuf::new(), HashMap::new()),
            voice: VoiceState::Idle,
            recorder_path: None,
            models_polled: std::time::Instant::now(),
            memory_polled: std::time::Instant::now()
                .checked_sub(Self::MEMORY_POLL)
                .unwrap_or_else(std::time::Instant::now),
            attachments: Vec::new(),
            attach_error: None,
            project_dir: load_last_project()
                .or_else(|| std::env::current_dir().ok())
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            last_usage: None,
            turn: None,
            next_turn_id: 1,
            events_tx,
            events_rx,
            markdown: CommonMarkCache::default(),
            focus_input: true,
            scroll_to_latest: false,
            saved_zoom: initial_zoom,
            journal: Arc::new(ChangeJournal::new(backup_dir())),
            allow_commands: false,
            allow_web: false,
            allow_web_chat: true,
            pending_approval: None,
            undo_notes: Vec::new(),
            editing: None,
            changes: None,
            calibration: None,
            overhead: (String::new(), 0),
            store: None,
            store_error: None,
            sessions: Vec::new(),
            current_session: None,
            summary: None,
            summarized_count: 0,
            auto_compact: false,
            compacting: false,
            compact_cancel: None,
            compact_offer: false,
            egui_ctx: egui_ctx.clone(),
            settings_dialog: None,
            renaming: None,
            commands: slash_commands,
            commands_dialog: None,
            slash_sel: 0,
            slash_dismissed: None,
            tag_edit: None,
            tag_filter: None,
            search: search::ChatSearch::default(),
            jump: None,
            palette: None,
            models_dialog: None,
            pull: None,
            next_pull_id: 1,
            pending_select: None,
            instructions: None,
            instructions_key: String::new(),
        };
        app.auto_compact = app.settings.auto_compact;
        match store {
            Ok(store) => app.store = Some(store),
            Err(e) => app.store_error = Some(e.to_string()),
        }
        app.refresh_sessions();
        // Continue where the user left off: reopen the most recent chat.
        if let Some(latest) = app.sessions.first().map(|s| s.id) {
            app.open_session(latest);
        }
        if app.shot.is_some()
            && let Some(code) = shot::Plan::mode_from_env()
        {
            app.use_project = code; // for the picture only: nothing is saved
        }
        if let Some(theme) = app.shot.as_ref().and_then(|p| p.theme()) {
            app.theme = theme; // the Appearance switch shows it too; nothing is saved
        }
        if app.shot.is_some() {
            match shot::Plan::open_from_env().as_deref() {
                Some("changes") => changes::demo_changes(&mut app),
                Some(open) if open.starts_with("search:") => {
                    app.search.query = open["search:".len()..].to_string();
                }
                Some(open) if open == "palette" || open.starts_with("palette:") => {
                    let mut open_palette = palette::Palette::default();
                    open_palette.query = open.strip_prefix("palette:").unwrap_or("").to_string();
                    app.palette = Some(open_palette);
                }
                _ => {}
            }
        }
        app.allow_commands = app.settings.allow_run_command;
        app.allow_web = app.settings.allow_web_tools;
        app.allow_web_chat = app.settings.chat_web_tools;
        for idx in 0..app.slots.len() {
            app.start_provider(idx, &egui_ctx);
        }
        app
    }

    // ----- backend glue -------------------------------------------------

    /// Brings a provider up: launches its server when `autostart` is configured
    /// and nothing answers, then discovers its models. Safe to call repeatedly.
    fn start_provider(&mut self, idx: usize, ctx: &egui::Context) {
        let slot = &mut self.slots[idx];
        let Ok(provider) = &slot.provider else { return };
        let config = slot.config.clone();
        if config.autostart.is_none() && !config.discover_models {
            return;
        }
        let provider = Arc::clone(provider);
        if config.discover_models {
            slot.discovery = Discovery::Loading;
        }
        let launcher = Arc::clone(&self.launcher);
        let tx = self.events_tx.clone();
        let ctx = ctx.clone();
        self.rt.spawn(async move {
            let report = |status| {
                let _ = tx.send(UiEvent::Backend {
                    provider: idx,
                    status,
                });
                ctx.request_repaint();
            };
            let status = launcher.ensure_running(&config, report).await;
            if matches!(status, BackendStatus::Failed(_)) || !config.discover_models {
                return;
            }
            let result = provider.list_models().await.map_err(|e| e.to_string());
            let _ = tx.send(UiEvent::Models {
                provider: idx,
                result,
            });
            ctx.request_repaint();
        });
    }

    fn drain_events(&mut self) {
        while let Ok(event) = self.events_rx.try_recv() {
            match event {
                UiEvent::Models { provider, result } => self.on_models(provider, result),
                UiEvent::Approval {
                    turn,
                    request,
                    respond,
                } => {
                    if self.turn.as_ref().is_some_and(|t| t.id == turn) {
                        self.pending_approval = Some(PendingApproval {
                            request,
                            respond: Some(respond),
                            shown_at: std::time::Instant::now(),
                        });
                        // Typing must not go into the message box while a decision is due.
                        self.egui_ctx
                            .memory_mut(|m| m.surrender_focus(egui::Id::unique(INPUT_ID)));
                        self.focus_input = false;
                        self.egui_ctx.request_repaint_after(SHORTCUT_ARM_DELAY);
                    } // otherwise `respond` is dropped: a stale request is rejected
                }
                UiEvent::ContextDetected {
                    provider,
                    model,
                    tokens,
                } => {
                    if let Some(slot) = self.slots.get_mut(provider)
                        && slot.detected.get(&model) != Some(&tokens)
                    {
                        slot.detected.insert(model, tokens);
                        slot.rebuild_models();
                        self.overhead.0.clear();
                    }
                }
                UiEvent::OllamaInfo { provider, result } => {
                    if let Some(slot) = self.slots.get_mut(provider) {
                        match &result {
                            Ok(Some(info)) => slot.memory = Some(info.loaded.clone()),
                            Ok(None) => {
                                slot.not_ollama = true;
                                slot.memory = None;
                            }
                            Err(_) => {}
                        }
                    }
                    if let Some(dialog) = &mut self.models_dialog
                        && dialog.provider == provider
                    {
                        dialog.info = match result {
                            Ok(Some(info)) => InfoState::Ready(info),
                            Ok(None) => InfoState::NotOllama,
                            Err(e) => InfoState::Failed(e),
                        };
                    }
                }
                UiEvent::Pull { id, update } => self.on_pull_update(id, update),
                UiEvent::ModelUnloaded {
                    provider,
                    name,
                    result,
                } => self.on_model_unloaded(provider, name, result),
                UiEvent::ModelDeleted {
                    provider,
                    name,
                    result,
                } => self.on_model_deleted(provider, name, result),
                UiEvent::ServersFound(found) => {
                    if let Some(dialog) = &mut self.settings_dialog {
                        dialog.set_found(found);
                    }
                }
                UiEvent::Compaction(result) => {
                    self.compacting = false;
                    self.compact_cancel = None;
                    match result {
                        Ok(Some(o)) => self.apply_compaction(
                            o.summary,
                            o.covered,
                            o.before_tokens,
                            o.after_tokens,
                        ),
                        Ok(None) => self.entries.push(Entry::Notice(
                            "Nothing to compact yet: the latest exchange is always kept as it is."
                                .into(),
                        )),
                        Err(e) => self
                            .entries
                            .push(Entry::Error(format!("Compaction failed: {e}"))),
                    }
                }
                UiEvent::Files(paths) => self.add_attachments(&paths),
                UiEvent::Fonts(list) => self.font_list = FontList::Ready(list),
                UiEvent::Links(pages) => {
                    let ctx = self.egui_ctx.clone();
                    self.on_links(pages, &ctx);
                }
                UiEvent::Voice(result) => {
                    self.voice = VoiceState::Idle;
                    match result {
                        Ok(text) => {
                            self.input = voice::append_to(&self.input, &text);
                            self.focus_input = true;
                        }
                        Err(e) => self.entries.push(Entry::Error(e)),
                    }
                }
                UiEvent::Exported(result) => self.entries.push(match result {
                    Ok(path) => Entry::Notice(format!("Chat exported to {}", path.display())),
                    Err(e) => Entry::Error(format!("Export failed: {e}")),
                }),
                UiEvent::Folder(path) => {
                    self.project_dir = path.display().to_string();
                    save_last_project(&path);
                }
                UiEvent::Backend { provider, status } => {
                    if let Some(slot) = self.slots.get_mut(provider) {
                        if matches!(status, BackendStatus::Failed(_)) {
                            slot.discovery = Discovery::Idle;
                        }
                        slot.backend = Some(status);
                    }
                }
                UiEvent::Agent { turn, event } => {
                    if self.turn.as_ref().is_some_and(|t| t.id == turn) {
                        self.on_agent_event(event);
                    }
                }
            }
        }
    }

    fn on_models(&mut self, idx: usize, result: Result<Vec<String>, String>) {
        let locked = self.chat_started();
        let Some(slot) = self.slots.get_mut(idx) else {
            return;
        };
        match result {
            Ok(ids) => {
                slot.discovered = ids;
                slot.rebuild_models();
                slot.discovery = Discovery::Idle;
                // A started chat keeps its model; the wish waits for a new chat.
                if let Some(wanted) = self.pending_select.clone()
                    && !locked
                    && slot.models.iter().any(|m| m.id == wanted)
                {
                    slot.selected_model = Some(wanted);
                    self.pending_select = None;
                }
                self.detect_context(idx);
            }
            Err(e) => slot.discovery = Discovery::Failed(e),
        }
    }

    /// Asks the server for the real context window of the selected model.
    fn detect_context(&self, idx: usize) {
        let Some(slot) = self.slots.get(idx) else {
            return;
        };
        let (Ok(provider), Some(model)) = (&slot.provider, slot.selected_model.clone()) else {
            return;
        };
        let provider = Arc::clone(provider);
        let tx = self.events_tx.clone();
        let ctx = self.egui_ctx.clone();
        self.rt.spawn(async move {
            if let Some(tokens) = provider.detect_context(&model).await {
                let _ = tx.send(UiEvent::ContextDetected {
                    provider: idx,
                    model,
                    tokens,
                });
                ctx.request_repaint();
            }
        });
    }

    fn on_agent_event(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::Delta(text) => {
                if let Some(turn) = &mut self.turn {
                    turn.first_token_at
                        .get_or_insert_with(std::time::Instant::now);
                }
                self.streaming
                    .get_or_insert_with(String::new)
                    .push_str(&text);
            }
            AgentEvent::Thinking(text) => {
                if let Some(turn) = &mut self.turn {
                    turn.first_token_at
                        .get_or_insert_with(std::time::Instant::now);
                }
                self.thinking
                    .get_or_insert_with(String::new)
                    .push_str(&text);
            }
            AgentEvent::Reasoning(text) => {
                self.thinking = None;
                self.entries.push(Entry::Thinking(text));
            }
            AgentEvent::Stats(stats) => self.entries.push(Entry::Stats(stats)),
            AgentEvent::Usage(u) => self.last_usage = Some(u),
            AgentEvent::Compacted {
                summary,
                covered,
                before_tokens,
                after_tokens,
            } => self.apply_compaction(summary, covered, before_tokens, after_tokens),
            AgentEvent::Notice(text) => self.entries.push(Entry::Notice(text)),
            AgentEvent::NativeToolsUnsupported(model) => {
                if let Some(slot) = self.slots.get_mut(self.selected_provider) {
                    slot.text_only.insert(model);
                    slot.rebuild_models();
                    self.overhead.0.clear();
                }
            }
            AgentEvent::Message(m) => {
                self.streaming = None;
                self.thinking = None;
                if let Some(turn) = &mut self.turn {
                    turn.produced_message = true;
                    // The next request (after tools ran) starts waiting afresh.
                    turn.waiting_since = std::time::Instant::now();
                    turn.first_token_at = None;
                }
                self.persist_message(&m, None);
                self.entries.push(Entry::Message(m));
            }
            AgentEvent::Done(outcome) => {
                let produced = self.turn.as_ref().is_some_and(|t| t.produced_message);
                self.turn = None;
                self.streaming = None;
                self.thinking = None;
                self.pending_approval = None;
                self.file_tree.clear(); // the model may have created or removed files
                let was_plan = std::mem::take(&mut self.plan_turn);
                if was_plan && produced && matches!(outcome, TurnOutcome::Completed) {
                    self.plan_ready = true;
                }
                self.executing_plan = false;
                self.refresh_sessions();
                self.detect_context(self.selected_provider);
                if matches!(outcome, TurnOutcome::Completed)
                    && let Some(u) = self.last_usage
                    && u.prompt_tokens > 0
                {
                    self.calibration = Some(Calibration {
                        count: self.entries.iter().filter_map(Entry::message).count(),
                        tokens: (u.prompt_tokens + u.completion_tokens) as usize,
                        model_key: self.model_key(),
                    });
                }
                if !matches!(outcome, TurnOutcome::Completed) && !produced {
                    self.restore_unanswered_prompt();
                }
                match outcome {
                    TurnOutcome::Completed => {}
                    TurnOutcome::Cancelled => self.entries.push(Entry::Notice("Stopped.".into())),
                    TurnOutcome::IterationLimit(n) => self.entries.push(Entry::Notice(format!(
                        "Stopped after {n} tool rounds (max_iterations in the config). \
                         Send a message such as \"continue\" to go on."
                    ))),
                    TurnOutcome::Failed(e) => {
                        self.compact_offer = matches!(e, ProviderError::ContextExceeded(_));
                        self.entries.push(Entry::Error(describe_error(&e)))
                    }
                }
                self.focus_input = true;
            }
        }
    }

    /// A failed turn leaves a dangling user message; move it back to the input
    /// box so the history keeps alternating roles and the user can just resend.
    fn restore_unanswered_prompt(&mut self) {
        if let Some(Entry::Message(m)) = self.entries.last()
            && m.role == Role::User
        {
            let text = m.content.clone();
            self.entries.pop();
            if self.input.trim().is_empty() {
                self.input = text;
            }
            self.forget_last_persisted_message();
        }
    }

    fn current_model(&self) -> Option<(&ProviderSlot, &ModelInfo)> {
        let slot = self.slots.get(self.selected_provider)?;
        Some((slot, slot.model()?))
    }

    /// The messages the model sees: everything after the summarized part.
    fn history(&self) -> Vec<Message> {
        self.entries
            .iter()
            .filter_map(Entry::message)
            .skip(self.summarized_count)
            .cloned()
            .collect()
    }

    fn send(&mut self, ctx: &egui::Context) {
        let text = self.input.trim().to_string();
        if (text.is_empty() && self.attachments.is_empty())
            || self.turn.is_some()
            || self.compacting
            || self.link_fetch.is_some()
        {
            return;
        }
        // `/review src/main.rs` becomes the full prompt; `/help` lists the commands.
        let text = match commands::expand(&self.commands, &text) {
            Expansion::NotACommand => text,
            Expansion::Prompt(prompt) => prompt,
            Expansion::Help => {
                self.entries
                    .push(Entry::Notice(commands::help_text(&self.commands)));
                self.input.clear();
                return;
            }
        };
        // Links in the message are read first (the send continues when they are in).
        if !std::mem::take(&mut self.links_done) && self.start_link_fetch(ctx, &text) {
            return;
        }
        let (provider, model) = match self.turn_target() {
            Ok(target) => target,
            Err(msg) => {
                self.entries.push(Entry::Error(msg));
                return;
            }
        };

        let title_source = attach::title_source(&text, &self.attachments).to_string();
        let text = if self.attachments.is_empty() {
            text
        } else {
            let window = model.context_tokens;
            let files = std::mem::take(&mut self.attachments);
            let (composed, cut) =
                attach::compose(&files, attach::total_budget_chars(window), &text);
            if cut > 0 {
                self.entries.push(Entry::Notice(format!(
                    "{cut} attached file(s) were cut to fit the model's context window."
                )));
            }
            composed
        };
        self.attach_error = None;
        let text = if self.undo_notes.is_empty() {
            text
        } else {
            let notes = std::mem::take(&mut self.undo_notes).join("\n");
            format!("{notes}\n\n{text}")
        };
        self.input.clear();
        // An edited message replaces the old one and everything after it.
        self.apply_edit();
        let user_message = Message::user(text);
        self.entries.push(Entry::Message(user_message.clone()));
        self.persist_message(&user_message, Some(&title_source));
        self.refresh_sessions();
        self.launch_turn(ctx, provider, model);
    }

    /// The provider and model a turn would go to, or why there is none.
    fn turn_target(&self) -> Result<(Arc<dyn Provider>, ModelInfo), String> {
        let Some((slot, model)) = self.current_model() else {
            return Err("No model selected.".into());
        };
        if matches!(slot.backend, Some(BackendStatus::Starting)) {
            return Err(format!(
                "The server of provider '{}' is still starting; try again in a moment.",
                slot.config.name
            ));
        }
        match &slot.provider {
            Ok(p) => Ok((Arc::clone(p), model.clone())),
            Err(e) => Err(format!(
                "Provider '{}' is unavailable: {e}",
                slot.config.name
            )),
        }
    }

    /// Starts the model on the chat as it stands (its last message is the user's).
    fn launch_turn(&mut self, ctx: &egui::Context, provider: Arc<dyn Provider>, model: ModelInfo) {
        let tools = self.tool_context();
        self.refresh_instructions();
        let instructions = if tools.is_some() {
            self.instructions.clone()
        } else {
            None
        };
        if tools.is_some() {
            save_last_project(Path::new(self.project_dir.trim()));
        }
        self.plan_ready = false;
        self.plan_turn = self.planning();
        let id = self.next_turn_id;
        self.next_turn_id += 1;
        let approver = Arc::new(UiApprover {
            tx: self.events_tx.clone(),
            ctx: ctx.clone(),
            turn: id,
        });
        let params = TurnParams {
            provider,
            model,
            system_prompt: self.base_prompt(),
            history: self.history(),
            tools,
            max_iterations: self.settings.max_iterations,
            approver,
            summary: self.summary.clone(),
            auto_compact: self.auto_compact.then_some(self.settings.compact_threshold),
            instructions,
        };
        self.compact_offer = false;

        let cancel = CancellationToken::new();
        self.turn = Some(ActiveTurn {
            id,
            cancel: cancel.clone(),
            produced_message: false,
            waiting_since: std::time::Instant::now(),
            first_token_at: None,
        });
        self.streaming = None;
        self.thinking = None;

        let tx = self.events_tx.clone();
        let ctx = ctx.clone();
        self.rt.spawn(async move {
            run_turn(params, cancel, move |event| {
                let _ = tx.send(UiEvent::Agent { turn: id, event });
                ctx.request_repaint();
            })
            .await;
        });
    }

    /// Sandboxed tools for the current project folder, or `None` when the
    /// folder is not a usable directory.
    fn build_tools(&self) -> Option<Arc<ToolContext>> {
        self.tool_context()
    }

    /// Plan mode is in force: Code mode, "Plan first" on, and not carrying out an approved plan.
    fn planning(&self) -> bool {
        self.use_project && self.plan_first && !self.executing_plan
    }

    /// The configured system prompt, or the default for the chat's kind
    /// (plus the plan-mode rules while planning).
    fn base_prompt(&self) -> String {
        let mut prompt = self.settings.system_prompt.clone().unwrap_or_else(|| {
            if self.use_project {
                DEFAULT_SYSTEM_PROMPT
            } else {
                PLAIN_SYSTEM_PROMPT
            }
            .to_string()
        });
        if self.planning() {
            prompt.push_str("\n\n");
            prompt.push_str(PLAN_PROMPT);
        }
        prompt
    }

    /// The sandbox settings of the commands tool, with `~` expanded.
    fn jail_config(&self) -> tools::jail::JailConfig {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let expand = |p: &String| match (p.strip_prefix("~/"), &home) {
            (Some(rest), Some(h)) => h.join(rest),
            _ => PathBuf::from(p),
        };
        tools::jail::JailConfig {
            mode: self.settings.command_sandbox,
            network: self.settings.command_network,
            extra_read: self
                .settings
                .command_read_paths
                .iter()
                .map(expand)
                .collect(),
        }
    }

    fn web_config(&self) -> tools::web::WebConfig {
        tools::web::WebConfig {
            search_url: Some(self.settings.web_search_url.trim())
                .filter(|u| !u.is_empty())
                .map_or_else(
                    || tools::web::DEFAULT_SEARCH_URL.to_string(),
                    str::to_string,
                ),
            allow_private: self.web_allow_private,
            ..tools::web::WebConfig::default()
        }
    }

    /// An empty folder that only anchors the tools of a chat without a project.
    fn scratch_dir() -> PathBuf {
        let dir = crate::paths::data_dir().join("web-scratch");
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    fn tool_context(&self) -> Option<Arc<ToolContext>> {
        if !self.use_project {
            // No project: no files, no commands. Only the web tools, if on.
            if !self.allow_web_chat {
                return None;
            }
            let ctx = ToolContext::web_only(
                &Self::scratch_dir(),
                self.settings.tool_result_budget_tokens,
                self.web_config(),
            )
            .ok()?;
            return Some(Arc::new(ctx));
        }
        let dir = Path::new(self.project_dir.trim());
        let ctx = ToolContext::new(dir, self.settings.tool_result_budget_tokens)
            .ok()?
            .with_journal(Arc::clone(&self.journal))
            .with_commands(self.allow_commands, self.settings.command_timeout_secs)
            .with_read_only(self.planning())
            .with_jail(self.jail_config())
            .with_web(self.allow_web, self.web_config());
        Some(Arc::new(ctx))
    }

    /// Adds files (from the dialog or dropped on the window) to the next message.
    fn add_attachments(&mut self, paths: &[PathBuf]) {
        let mut problems = Vec::new();
        for path in paths {
            if self.attachments.len() >= attach::MAX_FILES {
                problems.push(format!(
                    "at most {} files fit in one message",
                    attach::MAX_FILES
                ));
                break;
            }
            match attach::load(path) {
                Ok(file) => {
                    // The same file twice would only waste context.
                    match self.attachments.iter_mut().find(|f| f.name == file.name) {
                        Some(existing) => *existing = file,
                        None => self.attachments.push(file),
                    }
                }
                Err(e) => problems.push(e),
            }
        }
        self.attach_error = (!problems.is_empty()).then(|| problems.join("; "));
    }

    /// Exports a saved chat: to the clipboard, or to a file chosen in a dialog.
    fn export_chat(&mut self, ctx: &egui::Context, id: i64, format: ExportFormat) {
        let Some(store) = &self.store else { return };
        let Some(info) = self.sessions.iter().find(|s| s.id == id).cloned() else {
            return;
        };
        let messages = match store.load_messages(id) {
            Ok(m) => m,
            Err(e) => {
                self.entries
                    .push(Entry::Error(format!("Cannot export this chat: {e}")));
                return;
            }
        };
        let header = export::Header {
            title: &info.title,
            provider: &info.provider,
            model: &info.model,
        };
        let (text, extension) = match format {
            ExportFormat::Html => (export::to_html(header, &messages), "html"),
            _ => (export::to_markdown(header, &messages), "md"),
        };
        if format == ExportFormat::Clipboard {
            ctx.copy_text(text);
            self.entries.push(Entry::Notice(
                "Chat copied to the clipboard as Markdown.".into(),
            ));
            return;
        }
        let name = format!("{}.{extension}", export::file_stem(&info.title));
        let tx = self.events_tx.clone();
        let ctx = ctx.clone();
        self.rt.spawn(async move {
            let picked = rfd::AsyncFileDialog::new()
                .set_title("Export chat")
                .set_file_name(name)
                .add_filter(extension, &[extension])
                .save_file()
                .await;
            if let Some(file) = picked {
                let path = file.path().to_path_buf();
                let result = std::fs::write(&path, text)
                    .map(|_| path)
                    .map_err(|e| e.to_string());
                let _ = tx.send(UiEvent::Exported(result));
                ctx.request_repaint();
            }
        });
    }

    fn pick_files(&self, ctx: &egui::Context) {
        let tx = self.events_tx.clone();
        let ctx = ctx.clone();
        self.rt.spawn(async move {
            let picked = rfd::AsyncFileDialog::new()
                .set_title("Attach files to the message")
                .pick_files()
                .await;
            if let Some(files) = picked {
                let paths = files.iter().map(|f| f.path().to_path_buf()).collect();
                let _ = tx.send(UiEvent::Files(paths));
                ctx.request_repaint();
            }
        });
    }

    /// Files dropped on the window become attachments.
    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        if !dropped.is_empty() {
            self.add_attachments(&dropped);
        }
    }

    /// Tokens the attached files will use, and whether they have to be cut.
    fn attachment_cost(&self) -> (usize, bool) {
        let window = self
            .current_model()
            .map(|(_, m)| m.context_tokens)
            .unwrap_or(8192);
        let total = attach::total_budget_chars(window);
        let (message, cut) = attach::compose(&self.attachments, total, "");
        (HeuristicEstimator.count(&message), cut > 0)
    }

    /// Shows the slash-command editor while it is open; saves or drops the edits.
    fn handle_commands_dialog(&mut self, ctx: &egui::Context) {
        let Some(dialog) = &mut self.commands_dialog else {
            return;
        };
        match dialog.show(ctx) {
            commands_dialog::Action::None => {}
            commands_dialog::Action::Cancel => self.commands_dialog = None,
            commands_dialog::Action::Save => {
                let list: Vec<SlashCommand> = dialog
                    .list
                    .iter()
                    .map(|c| SlashCommand {
                        name: c.name.trim().to_string(),
                        prompt: c.prompt.clone(),
                    })
                    .collect();
                self.commands_dialog = None;
                match commands::save(&commands::path_beside(&self.config_path), &list) {
                    Ok(()) => {
                        self.commands = list;
                        self.slash_sel = 0;
                    }
                    Err(e) => self
                        .entries
                        .push(Entry::Error(format!("Cannot save the commands: {e}"))),
                }
            }
        }
    }

    fn browse_folder(&self, ctx: &egui::Context) {
        let tx = self.events_tx.clone();
        let ctx = ctx.clone();
        let start = PathBuf::from(self.project_dir.trim());
        self.rt.spawn(async move {
            let mut dialog = rfd::AsyncFileDialog::new().set_title("Choose the project folder");
            if start.is_dir() {
                dialog = dialog.set_directory(&start);
            }
            if let Some(folder) = dialog.pick_folder().await {
                let _ = tx.send(UiEvent::Folder(folder.path().to_path_buf()));
                ctx.request_repaint();
            }
        });
    }

    /// Files the model read or changed in this chat (cached until the chat grows).
    fn touch_marks(&mut self, root: &Path) -> HashMap<PathBuf, files::Touch> {
        let len = self.entries.len();
        if self.touch_cache.0 != len || self.touch_cache.1 != root {
            let messages: Vec<&Message> = self.entries.iter().filter_map(Entry::message).collect();
            let marks = files::touched(&messages, root);
            self.touch_cache = (len, root.to_path_buf(), marks);
        }
        self.touch_cache.2.clone()
    }

    fn set_plan_first(&mut self, on: bool) {
        if self.plan_first != on {
            self.plan_first = on;
            Prefs::update(|p| p.plan_first = on);
        }
    }

    /// "Execute plan": the model gets the go-ahead and the full tools for this turn.
    /// What was typed in the box is kept for later.
    fn execute_plan(&mut self, ctx: &egui::Context) {
        if self.turn.is_some() || self.compacting {
            return;
        }
        let draft = std::mem::take(&mut self.input);
        self.plan_ready = false;
        self.executing_plan = true;
        self.input = "Plan approved. Carry it out now, step by step.".into();
        self.send(ctx);
        self.input = draft;
        if self.turn.is_none() {
            // Nothing started (no model, say): the plan is still waiting.
            self.executing_plan = false;
            self.plan_ready = true;
        }
    }

    /// Whether the links in a message are read: the setting is on and the web is
    /// on for the current mode (reading a page is a web request).
    fn reads_links(&self) -> bool {
        self.settings.read_links
            && if self.use_project {
                self.allow_web
            } else {
                self.allow_web_chat
            }
    }

    /// Starts reading the links in `text`; returns false when there is nothing to read.
    fn start_link_fetch(&mut self, ctx: &egui::Context, text: &str) -> bool {
        if !self.reads_links() {
            return false;
        }
        let urls = links::extract_urls(text);
        if urls.is_empty() {
            return false;
        }
        let cancel = CancellationToken::new();
        self.link_fetch = Some(cancel.clone());
        let cfg = self.web_config();
        let tx = self.events_tx.clone();
        let ctx = ctx.clone();
        self.rt.spawn(async move {
            let mut pages = Vec::new();
            for url in urls {
                let page = tokio::select! {
                    _ = cancel.cancelled() => return,
                    page = tools::web::read_page(&cfg, &url, 40_000) => page,
                };
                pages.push((url, page));
            }
            let _ = tx.send(UiEvent::Links(pages));
            ctx.request_repaint();
        });
        true
    }

    /// The pages arrived: they join the message as attachments, then it is sent.
    fn on_links(&mut self, pages: Vec<(String, Result<String, String>)>, ctx: &egui::Context) {
        if self.link_fetch.take().is_none() {
            return; // stopped meanwhile
        }
        for (url, page) in pages {
            match page {
                Ok(text) => {
                    // A message sent again (edited) still has the page attached.
                    let name = links::short_name(&url);
                    self.attachments.retain(|a| a.name != name);
                    if self.attachments.len() >= attach::MAX_FILES {
                        continue;
                    }
                    self.entries.push(Entry::Notice(format!(
                        "Read the link {url} ({} characters).",
                        text.chars().count()
                    )));
                    self.attachments.push(Attachment { name, text });
                }
                Err(e) => self
                    .entries
                    .push(Entry::Notice(format!("Could not read the link {url}: {e}"))),
            }
        }
        self.links_done = true;
        self.send(ctx);
        self.links_done = false;
    }

    fn voice_config(&self) -> VoiceConfig {
        let s = &self.settings;
        VoiceConfig {
            command: s.voice_command.clone(),
            url: s.voice_url.clone(),
            model: s.voice_model.clone(),
            language: s.voice_language.clone(),
            api_key_env: s.voice_api_key_env.clone(),
        }
    }

    /// The Mic button: starts recording; pressed again, stops and starts the
    /// transcription. The text lands in the message box (it is never sent by itself).
    fn toggle_voice(&mut self, ctx: &egui::Context) {
        match std::mem::replace(&mut self.voice, VoiceState::Idle) {
            VoiceState::Transcribing => self.voice = VoiceState::Transcribing,
            VoiceState::Idle => {
                let backend = match Backend::from_config(&self.voice_config()) {
                    Ok(b) => b,
                    Err(e) => {
                        self.entries.push(Entry::Error(e));
                        return;
                    }
                };
                drop(backend); // only checked: it is read again when the recording stops
                let path = self
                    .recorder_path
                    .clone()
                    .or_else(|| std::env::var_os("PATH"))
                    .unwrap_or_default();
                match Recording::start_with(&path) {
                    Ok(rec) => {
                        self.voice = VoiceState::Recording(rec);
                        ctx.request_repaint();
                    }
                    Err(e) => self.entries.push(Entry::Error(e)),
                }
            }
            VoiceState::Recording(rec) => {
                let backend = match Backend::from_config(&self.voice_config()) {
                    Ok(b) => b,
                    Err(e) => {
                        self.entries.push(Entry::Error(e));
                        return; // dropping `rec` stops the recorder
                    }
                };
                match rec.stop() {
                    Ok(file) => {
                        self.voice = VoiceState::Transcribing;
                        let tx = self.events_tx.clone();
                        let ctx = ctx.clone();
                        self.rt.spawn(async move {
                            let result = voice::transcribe(backend, file).await;
                            let _ = tx.send(UiEvent::Voice(result));
                            ctx.request_repaint();
                        });
                    }
                    Err(e) => self.entries.push(Entry::Error(e)),
                }
            }
        }
    }

    /// How long the current recording has been going, if there is one.
    fn recording_time(&self) -> Option<String> {
        match &self.voice {
            VoiceState::Recording(rec) => Some(voice::format_elapsed(rec.elapsed())),
            _ => None,
        }
    }

    fn set_theme(&mut self, ctx: &egui::Context, theme: Theme) {
        self.theme = theme;
        ctx.set_theme(theme.preference());
        Prefs::update(|p| p.theme = theme);
    }

    /// Switches the fonts (paths; `None` = built-in) and remembers the choice.
    /// A file that cannot be used is reported and the built-in font stays.
    fn set_fonts(&mut self, ctx: &egui::Context, text: Option<String>, code: Option<String>) {
        let (defs, problems) = fonts::definitions(
            text.as_deref().map(Path::new),
            code.as_deref().map(Path::new),
        );
        for p in problems {
            self.entries.push(Entry::Error(format!("Font: {p}")));
        }
        ctx.set_fonts(defs);
        self.font = text.clone();
        self.code_font = code.clone();
        Prefs::update(|p| {
            p.font = text;
            p.code_font = code;
        });
    }

    fn set_chat_width(&mut self, width: u32) {
        let width = if width == 0 {
            0
        } else {
            width.clamp(prefs::MIN_CHAT_WIDTH_SETTING, prefs::MAX_CHAT_WIDTH_SETTING)
        };
        self.chat_width = width;
        self.saved_chat_width = width;
        Prefs::update(|p| p.chat_width = width);
    }

    /// Looks for installed fonts once, in the background.
    fn request_fonts(&mut self, ctx: &egui::Context) {
        if !matches!(self.font_list, FontList::NotLoaded) {
            return;
        }
        self.font_list = FontList::Loading;
        let tx = self.events_tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let list = fonts::scan(&fonts::system_font_dirs());
            let _ = tx.send(UiEvent::Fonts(list));
            ctx.request_repaint();
        });
    }

    fn set_zoom(&mut self, ctx: &egui::Context, zoom: f32) {
        let zoom = (prefs::clamp_zoom(zoom) * 100.0).round() / 100.0;
        ctx.set_zoom_factor(zoom);
    }

    /// Persists zoom changes (A-/A+, Ctrl +/-/0), but not while a mouse button is
    /// held, to avoid writing on every frame.
    fn sync_zoom(&mut self, ctx: &egui::Context) {
        let current = ctx.zoom_factor();
        if (current - self.saved_zoom).abs() > 0.001 && !ctx.input(|i| i.pointer.any_down()) {
            Prefs::update(|p| p.zoom = current);
            self.saved_zoom = current;
        }
    }

    fn stop(&mut self) {
        if let Some(turn) = &self.turn {
            turn.cancel.cancel();
        }
        if let Some(fetch) = self.link_fetch.take() {
            fetch.cancel();
            self.entries
                .push(Entry::Notice("Stopped reading the links.".into()));
        }
        self.pending_approval = None; // dropping the sender rejects the request
    }

    /// The chat already has messages, so its kind (project or plain) is fixed:
    /// the earlier answers were given with or without file access.
    fn chat_started(&self) -> bool {
        self.turn.is_some()
            || self
                .entries
                .iter()
                .any(|e| e.message().is_some_and(|m| m.role == Role::User))
    }

    /// Ctrl+B shows or hides the chat list.
    fn handle_chats_shortcut(&mut self, ctx: &egui::Context) {
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::B)) {
            self.set_show_chats(!self.show_chats);
        }
    }

    fn set_show_chats(&mut self, on: bool) {
        if self.show_chats != on {
            self.show_chats = on;
            Prefs::update(|p| p.show_chats = on);
        }
    }

    fn mode(&self) -> Mode {
        if self.use_project {
            Mode::Code
        } else {
            Mode::Chat
        }
    }

    /// The Chat | Code switch. A chat keeps the mode it began in, so switching
    /// from a chat that has messages opens a fresh one in the other mode (the old
    /// one stays in its own list).
    fn switch_mode(&mut self, mode: Mode) {
        if self.mode() == mode || self.turn.is_some() || self.compacting {
            return;
        }
        if self.chat_started() {
            self.new_chat();
        }
        self.set_use_project(mode == Mode::Code);
        self.focus_input = true;
    }

    /// Switches between project chats and plain conversations.
    fn set_use_project(&mut self, on: bool) {
        if self.use_project != on {
            self.use_project = on;
            self.overhead.0.clear();
            Prefs::update(|p| p.use_project = on);
        }
    }

    /// The configuration as it is right now (what the Settings window edits).
    fn current_config(&self) -> Config {
        let mut settings = self.settings.clone();
        settings.auto_compact = self.auto_compact;
        settings.allow_run_command = self.allow_commands;
        settings.allow_web_tools = self.allow_web;
        settings.chat_web_tools = self.allow_web_chat;
        Config {
            settings,
            providers: self.slots.iter().map(|s| s.config.clone()).collect(),
        }
    }

    // ----- model downloads (Ollama) -------------------------------------------

    /// How often the top bar asks an Ollama server what is in memory.
    const MEMORY_POLL: std::time::Duration = std::time::Duration::from_secs(10);

    /// How often the open Models window refreshes what is in memory.
    const MODELS_POLL: std::time::Duration = std::time::Duration::from_secs(5);

    /// Keeps `self.instructions` in step with the project's AGENTS.md: loaded
    /// again when the folder, the model's window or the file itself changes.
    fn refresh_instructions(&mut self) {
        if !self.use_project {
            if self.instructions.take().is_some() {
                self.overhead.0.clear();
            }
            self.instructions_key.clear();
            return;
        }
        let root = PathBuf::from(self.project_dir.trim());
        let window = self
            .current_model()
            .map(|(_, m)| m.context_tokens)
            .unwrap_or(8192);
        let budget = project::budget_chars(window);
        let key = format!("{}|{budget}|{:?}", root.display(), project::stamp(&root));
        if key != self.instructions_key {
            self.instructions = project::load(&root, budget);
            self.instructions_key = key;
            self.overhead.0.clear();
        }
    }

    fn create_instructions_file(&mut self) {
        let root = PathBuf::from(self.project_dir.trim());
        match project::create_template(&root) {
            Ok(path) => {
                self.entries.push(Entry::Notice(format!(
                    "Created {}. Fill it in; it is sent with every message.",
                    path.display()
                )));
                self.refresh_instructions();
            }
            Err(e) => self
                .entries
                .push(Entry::Error(format!("Cannot create AGENTS.md: {e}"))),
        }
    }

    /// Speed of the reply that is streaming right now, e.g. `~38 tok/s`.
    fn live_speed(&self) -> Option<String> {
        let first = self.turn.as_ref()?.first_token_at?;
        let text = self.streaming.as_deref()?;
        let secs = first.elapsed().as_secs_f64();
        let tokens = HeuristicEstimator.count(text);
        (secs >= 0.8 && tokens >= 8).then(|| format!("~{:.0} tok/s", tokens as f64 / secs))
    }

    fn open_settings(&mut self) {
        let discovered = self
            .slots
            .iter()
            .map(|s| (s.config.name.clone(), s.discovered.clone()))
            .collect();
        self.settings_dialog = Some(SettingsDialog::new(&self.current_config(), discovered));
    }

    fn handle_settings(&mut self, ctx: &egui::Context) {
        let Some(dialog) = &mut self.settings_dialog else {
            return;
        };
        match dialog.show(ctx) {
            SettingsAction::None => {}
            SettingsAction::Cancel => self.settings_dialog = None,
            SettingsAction::DetectServers => self.detect_servers(ctx),
            SettingsAction::Save => match dialog.build_config() {
                Err(message) => dialog.error = Some(message),
                Ok(config) => match config.save(&self.config_path) {
                    Err(e) => dialog.error = Some(e.to_string()),
                    Ok(()) => {
                        self.settings_dialog = None;
                        self.apply_config(config, ctx);
                        self.entries
                            .push(Entry::Notice("Settings saved and applied.".to_string()));
                    }
                },
            },
        }
    }

    /// Probes the usual local server addresses in the background.
    fn detect_servers(&self, ctx: &egui::Context) {
        let tx = self.events_tx.clone();
        let ctx = ctx.clone();
        self.rt.spawn(async move {
            let candidates = settings::candidate_servers();
            let probes = candidates
                .iter()
                .map(|c| crate::backend::is_up(&c.base_url));
            let up = futures::future::join_all(probes).await;
            let found = candidates
                .into_iter()
                .zip(up)
                .filter_map(|(c, up)| up.then_some(c))
                .collect();
            let _ = tx.send(UiEvent::ServersFound(found));
            ctx.request_repaint();
        });
    }

    /// Makes a saved config take effect without restarting: providers whose
    /// connection did not change keep their state, new or changed ones are
    /// (re)started.
    fn apply_config(&mut self, new: Config, ctx: &egui::Context) {
        self.settings = new.settings;
        self.auto_compact = self.settings.auto_compact;
        self.allow_commands = self.settings.allow_run_command;
        self.allow_web = self.settings.allow_web_tools;
        self.allow_web_chat = self.settings.chat_web_tools;
        let previous = self
            .slots
            .get(self.selected_provider)
            .map(|s| s.config.name.clone());

        let mut old = std::mem::take(&mut self.slots);
        let mut slots: Vec<ProviderSlot> = Vec::new();
        let mut restart = Vec::new();
        for config in new.providers {
            match old.iter().position(|s| s.config.name == config.name) {
                Some(pos) => {
                    let mut slot = old.remove(pos);
                    if connection_changed(&slot.config, &config) {
                        let selected = slot.selected_model.take();
                        slot = ProviderSlot::new(config);
                        slot.selected_model = selected.or(slot.selected_model.take());
                        slot.rebuild_models();
                        restart.push(slots.len());
                    } else {
                        slot.config = config;
                        slot.rebuild_models();
                    }
                    slots.push(slot);
                }
                None => {
                    restart.push(slots.len());
                    slots.push(ProviderSlot::new(config));
                }
            }
        }
        self.slots = slots;
        self.models_dialog = None;
        self.selected_provider = previous
            .and_then(|name| self.slots.iter().position(|s| s.config.name == name))
            .unwrap_or(0);
        self.overhead.0.clear();
        for idx in restart {
            self.start_provider(idx, ctx);
        }
        self.detect_context(self.selected_provider);
    }

    fn reset_summary(&mut self) {
        self.summary = None;
        self.summarized_count = 0;
        self.compact_offer = false;
        if let Some(cancel) = self.compact_cancel.take() {
            cancel.cancel();
        }
        self.compacting = false;
    }

    /// Records a finished compaction (automatic or manual) and tells the user.
    fn apply_compaction(&mut self, summary: String, covered: usize, before: usize, after: usize) {
        self.summarized_count += covered;
        self.calibration = None;
        self.compact_offer = false;
        if let (Some(store), Some(id)) = (&self.store, self.current_session)
            && let Err(e) = store.set_summary(id, &summary, self.summarized_count)
        {
            self.store_error = Some(e.to_string());
        }
        self.summary = Some(summary);
        self.entries.push(Entry::Notice(format!(
            "Earlier messages were summarized to free context (about {} -> {} tokens). \
             The whole chat stays visible here; the model sees the summary instead.",
            group_digits(before),
            group_digits(after)
        )));
    }

    /// Manual "Compact": summarizes older messages now.
    fn start_compaction(&mut self, ctx: &egui::Context) {
        if self.turn.is_some() || self.compacting {
            return;
        }
        let Some((slot, model)) = self.current_model() else {
            return;
        };
        let Ok(provider) = &slot.provider else {
            return;
        };
        let (provider, model) = (Arc::clone(provider), model.clone());
        let history = self.history();
        let summary = self.summary.clone();
        let tools = self.build_tools();
        let base = self.base_prompt();
        let overhead = prompt_setup(
            &base,
            tools.as_deref(),
            &model,
            summary.as_deref(),
            self.instructions.as_ref(),
        )
        .tokens(&HeuristicEstimator);

        let cancel = CancellationToken::new();
        self.compact_cancel = Some(cancel.clone());
        self.compacting = true;
        self.compact_offer = false;
        let tx = self.events_tx.clone();
        let ctx = ctx.clone();
        self.rt.spawn(async move {
            let result = compact::compact(
                &*provider,
                &model,
                summary.as_deref(),
                &history,
                &HeuristicEstimator,
                overhead,
                &cancel,
            )
            .await
            .map_err(|e| e.to_string());
            let _ = tx.send(UiEvent::Compaction(result));
            ctx.request_repaint();
        });
    }

    fn resolve_approval(&mut self, decision: Decision) {
        if let Some(mut pending) = self.pending_approval.take()
            && let Some(respond) = pending.respond.take()
        {
            let _ = respond.send(decision);
        }
        self.focus_input = true;
    }

    /// Keys 1 (approve) and 2 (reject) answer the open approval card, but only
    /// when the message box is empty, so typing a message never triggers them.
    fn handle_approval_keys(&mut self, ctx: &egui::Context) {
        let armed = self
            .pending_approval
            .as_ref()
            .is_some_and(|p| p.shown_at.elapsed() >= SHORTCUT_ARM_DELAY);
        if armed
            && self.renaming.is_none()
            && self.input.trim().is_empty()
            && let Some(decision) = approval_key(ctx)
        {
            self.resolve_approval(decision);
            ctx.request_repaint();
        }
    }

    fn undo_last_change(&mut self) {
        match self.journal.undo_last() {
            Ok(label) => {
                self.entries.push(Entry::Notice(format!("Undone: {label}")));
                self.undo_notes.push(format!(
                    "{}your last change: {label}.)",
                    edit::UNDO_NOTE_START
                ));
            }
            Err(e) => self.entries.push(Entry::Error(format!("Cannot undo: {e}"))),
        }
    }

    fn model_key(&self) -> String {
        let model = self
            .current_model()
            .map(|(_, m)| m.id.as_str())
            .unwrap_or("");
        format!("{}|{model}", self.selected_provider)
    }

    /// Tokens of the system prompt and tool schemas for the current setup (cached).
    fn prompt_overhead(&mut self, model: &ModelInfo) -> usize {
        let key = format!(
            "{}|{}|{}|{}|{}|{}|{}",
            self.model_key(),
            self.project_dir,
            self.allow_commands,
            self.use_project,
            self.allow_web,
            self.allow_web_chat,
            self.planning()
        );
        if self.overhead.0 != key {
            let tools = self.tool_context();
            let base = self.base_prompt();
            let tokens = prompt_setup(
                &base,
                tools.as_deref(),
                model,
                None,
                self.instructions.as_ref(),
            )
            .tokens(&HeuristicEstimator);
            self.overhead = (key, tokens);
        }
        self.overhead.1
    }

    /// Current context use: the server's own count when known, else an estimate.
    /// The flag says whether the number is exact.
    fn context_usage(&mut self) -> Option<(ContextUsage, bool)> {
        let model = self.current_model().map(|(_, m)| m.clone())?;
        let overhead = self.prompt_overhead(&model);
        let est = HeuristicEstimator;
        let messages: Vec<&Message> = self.entries.iter().filter_map(Entry::message).collect();
        let tokens_of =
            |ms: &[&Message]| -> usize { ms.iter().map(|m| message_tokens(&est, m)).sum() };
        let draft = match self.input.trim() {
            "" => 0,
            text => MESSAGE_OVERHEAD + est.count(text),
        };
        let streaming = self.streaming.as_deref().map_or(0, |t| est.count(t));

        let key = self.model_key();
        let (base, calibrated) = match &self.calibration {
            Some(c) if c.model_key == key && c.count <= messages.len() => (
                c.tokens + tokens_of(&messages[c.count..]),
                c.count == messages.len(),
            ),
            _ => (
                overhead
                    + self.summary.as_deref().map_or(0, |t| est.count(t))
                    + tokens_of(&messages[self.summarized_count.min(messages.len())..]),
                false,
            ),
        };
        let exact = calibrated && draft == 0 && streaming == 0;
        Some((
            ContextUsage::new(base + draft + streaming, model.context_tokens),
            exact,
        ))
    }

    // ----- panels ----------------------------------------------------------
}

impl eframe::App for ChatApp {
    fn logic(&mut self, _ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_events();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.handle_palette_shortcut(&ui.ctx().clone());
        self.sync_zoom(&ui.ctx().clone());
        self.refresh_instructions();
        self.handle_approval_keys(&ui.ctx().clone());
        let top = egui::Panel::top("top_bar").show(ui, |ui| {
            ui.add_space(4.0);
            self.top_bar(ui);
            self.context_bar(ui);
            ui.add_space(4.0);
        });
        theme::paint_drop_shadow(&ui.ctx().clone(), top.response.rect);
        self.handle_chats_shortcut(&ui.ctx().clone());
        self.handle_search_shortcut(&ui.ctx().clone());
        self.handle_dropped_files(&ui.ctx().clone());
        self.poll_memory(&ui.ctx().clone());
        // The side panels may not squeeze the chat below its minimum width.
        let screen = ui.ctx().content_rect().width();
        let side_max = ((screen - MIN_CHAT_WIDTH) / 2.0).clamp(160.0, 420.0);
        if self.show_chats {
            egui::Panel::left("side_panel")
                .default_size(230.0)
                .min_size(160.0)
                .max_size(side_max)
                .resizable(true)
                .show(ui, |ui| self.side_panel(ui));
        }
        egui::Panel::right("settings_panel")
            .default_size(230.0)
            .min_size(160.0)
            .max_size(side_max)
            .resizable(true)
            .show(ui, |ui| self.settings_panel(ui));
        egui::Panel::bottom("input_panel").show(ui, |ui| self.input_panel(ui));
        egui::CentralPanel::default().show(ui, |ui| self.chat_view(ui));
        self.handle_settings(&ui.ctx().clone());
        self.handle_models(&ui.ctx().clone());
        self.handle_commands_dialog(&ui.ctx().clone());
        self.handle_changes(&ui.ctx().clone());
        self.handle_palette(&ui.ctx().clone());
        if let Some(plan) = &mut self.shot {
            plan.tick(&ui.ctx().clone());
        }
    }
}

// ----- rendering helpers ------------------------------------------------------

// ----- remembering the last project folder ------------------------------------

fn load_last_project() -> Option<PathBuf> {
    Prefs::load().project_dir()
}

fn save_last_project(path: &Path) {
    Prefs::update(|p| p.last_project = Some(path.display().to_string()));
}

/// `1234567` -> `1 234 567`
fn group_digits(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

fn backup_dir() -> Option<PathBuf> {
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(
        crate::paths::data_dir()
            .join("backups")
            .join(started.to_string()),
    )
}

fn describe_error(e: &ProviderError) -> String {
    match e {
        ProviderError::ContextExceeded(_) => format!(
            "{e}\nThe conversation no longer fits the model's context window. \
             Use \"Compact now\" to summarize the older messages, or start a new chat."
        ),
        _ => e.to_string(),
    }
}

/// Whether a provider must be reconnected (new client, discovery, autostart)
/// after its settings changed; model overrides alone do not need that.
fn connection_changed(old: &ProviderConfig, new: &ProviderConfig) -> bool {
    old.base_url != new.base_url
        || old.kind != new.kind
        || old.api_key_env != new.api_key_env
        || old.request_timeout_secs != new.request_timeout_secs
        || old.discover_models != new.discover_models
        || old.autostart != new.autostart
}

#[cfg(test)]
mod tests;
