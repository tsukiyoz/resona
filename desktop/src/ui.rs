mod chat;
mod details;
mod modals;
mod settings;
mod sidebar;
mod voicebar;

use self::chat::{SubmittedDraft, chat_retry_is_current, composer_height};
#[cfg(test)]
use self::chat::{chat_starts_day, message_datetime, same_chat_list_item, update_chat_list};
use self::details::{
    DetailChange, DetailSelection, UserPlaybackAction, UserPlaybackTarget, can_moderate_user,
    can_poke_user, detail_selection_change, native_detail_value, playback_from_db, playback_label,
};
use self::modals::{Modal, delete_modal_matches};
use self::sidebar::{ChannelDrag, PanelDrag, SidePanel, can_move_user};
use self::voicebar::{
    DeviceMenu, VoiceIcon, can_prepare_voice_preferences, user_is_speaking, voice_params,
    voice_state_current,
};
use crate::{
    components::{self, speaking_indicator},
    core::{CoreClient, Incoming},
    model::{
        AudioDevice, Capabilities, CredentialStatus, ServerProfile, User, VoiceState, Workspace,
    },
    preferences::{Preferences, ThemePreference},
    presentation::{self, ResourceState, ServerPage, can_show_session_channels},
    theme::{self, Color, color},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};
use gpui_kit::component::{
    Disableable, Icon, IconName, IconNamed, Selectable,
    button::{Button, ButtonVariants},
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
    menu::{ContextMenuExt, DropdownMenu, PopupMenuItem},
    scroll::ScrollableElement,
    tooltip::Tooltip,
};
use gpui_kit::{
    AnyElement, Context, Entity, EntityInputHandler, FocusHandle, Image, ImageFormat,
    InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, div, img, prelude::*, px, rems, svg,
};
use resona_client::{
    model::{Notification, Session},
    updates,
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

const BG: Color = Color::Canvas;
const PANEL: Color = Color::Panel;
const PANEL_2: Color = Color::Raised;
const HOVER: Color = Color::Hover;
const LINE: Color = Color::Border;
const TEXT: Color = Color::Text;
const MUTED: Color = Color::Muted;
const ICE: Color = Color::Speaking;
const MINT: Color = Color::Success;
const AMBER: Color = Color::Warning;
const RED: Color = Color::Danger;

const INCOMING_BATCH: usize = 64;
const LOADING_NOTICE_DELAY: Duration = Duration::from_millis(300);

gpui_kit::actions!(resona, [DismissModal, DismissEmoji, Quit]);

// Enable per-frame/event stderr tracing with RESONA_FRAME_TRACE.
fn frame_trace() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("RESONA_FRAME_TRACE").is_some())
}

fn incoming_kind(incoming: &Incoming) -> &'static str {
    match incoming {
        Incoming::Response { .. } => "response",
        Incoming::Workspace(_) => "workspace",
        Incoming::ResourceSync(_) => "resource",
        Incoming::Update(_) => "update",
        Incoming::UpdateFailed(_) => "update-failed",
        Incoming::Notifications(_) => "notifications",
        Incoming::Voice(_) => "voice",
        Incoming::MicrophoneTest(_) => "microphone",
        Incoming::Exited(_) => "exited",
    }
}

#[derive(Clone)]
enum Pending {
    Moderation(UserPlaybackTarget),
    Poke(UserPlaybackTarget),
    Account(String, u64),
    ChatRetry(String, String, u32),
    ChatHistory(String, String, u32, u64),
    Update(&'static str),
    ExportDiagnostics,
    CoreInfo,
    ResourceInterest(u64),
    ChannelMutation {
        session: String,
        revision: u64,
    },
    ChannelOrder(String),
    ClaimOwner {
        session: String,
        revision: u64,
    },
    OutputGain(String),
    UserPlayback(UserPlaybackTarget),
    Workspace(&'static str),
    DeleteServer(String),
    SaveServer(u64),
    Credential(String, u64),
    Connect(String, bool, u64),
    Voice,
    VoiceSnapshot,
    SettingsApply(String, u64),
    SettingsStatus(String, u64),
    VoicePreferences {
        connect: Option<String>,
        session: String,
        revision: u64,
    },
    Devices,
    Send(SubmittedDraft),
    Capabilities,
    Notification,
    MicrophoneTest,
    MicrophoneSnapshot,
    PushToTalk,
    Icon {
        session: String,
        reference: String,
    },
}

impl Pending {
    fn connection(&self) -> Option<(&str, u64)> {
        match self {
            Self::VoicePreferences {
                connect: Some(id),
                revision,
                ..
            }
            | Self::Credential(id, revision)
            | Self::Connect(id, _, revision) => Some((id, *revision)),
            _ => None,
        }
    }

    fn blocks(&self, connect_revision: u64) -> bool {
        self.connection()
            .is_none_or(|(_, revision)| revision == connect_revision)
            && matches!(
                self,
                Self::Credential(..)
                    | Self::Connect(..)
                    | Self::VoicePreferences { .. }
                    | Self::SaveServer(_)
                    | Self::DeleteServer(_)
                    | Self::Voice
                    | Self::MicrophoneTest
                    | Self::OutputGain(_)
                    | Self::SettingsApply(..)
                    | Self::SettingsStatus(..)
                    | Self::Workspace(
                        "SelectChannel"
                            | "DisconnectServer"
                            | "OpenPreview"
                            | "LeavePreview"
                            | "ForgetServerPassword"
                    )
            )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ReplyScope {
    Application,
    Session(String),
    Chat(String, String, u32),
    Microphone(String, u64),
}

impl ReplyScope {
    fn accepts(&self, workspace: &Workspace, microphone_revision: u64) -> bool {
        match self {
            Self::Application => true,
            Self::Session(session) => session == &workspace.session.id,
            Self::Chat(session, channel, epoch) => {
                session == &workspace.session.id
                    && channel == &workspace.session.channel_id
                    && *epoch == workspace.session.chat_epoch
            }
            Self::Microphone(session, revision) => {
                session == &workspace.session.id && *revision == microphone_revision
            }
        }
    }
}

struct PendingRequest {
    action: Pending,
    scope: ReplyScope,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LoadingScope(String, String, u32, u64);

#[derive(Default)]
struct LoadingNotice {
    pending: Option<(LoadingScope, Instant)>,
    task: Option<gpui_kit::Task<()>>,
}

impl LoadingNotice {
    fn update(&mut self, scope: Option<LoadingScope>, now: Instant) -> bool {
        if self.pending.as_ref().map(|(scope, _)| scope) == scope.as_ref() {
            return false;
        }
        self.task = None;
        self.pending = scope.map(|scope| (scope, now));
        true
    }

    fn visible(&self, now: Instant) -> bool {
        self.pending.as_ref().is_some_and(|(_, started)| {
            now.saturating_duration_since(*started) >= LOADING_NOTICE_DELAY
        })
    }
}

pub struct ResonaApp {
    chat: chat::ChatPanel,
    resource_interest: Option<(bool, bool)>,
    resource_generation: u64,
    resource_state: ResourceState,
    resource_error: String,
    loading_notice: LoadingNotice,
    panel_drag: Option<PanelDrag>,
    logos: [Arc<Image>; 2],
    core: Option<CoreClient>,
    workspace: Arc<Workspace>,
    voice: VoiceState,
    microphone_test: VoiceState,
    microphone_revision: u64,
    capabilities: Capabilities,
    devices: Vec<AudioDevice>,
    icon_cache: HashMap<String, Arc<Image>>,
    icon_sizes: HashMap<String, usize>,
    icon_requested: HashSet<String>,
    icon_failures: HashMap<String, String>,
    detail_selection: Option<DetailSelection>,
    detail_value: Option<Value>,
    detail_error: String,
    playback_error: Option<(UserPlaybackTarget, String)>,
    input_gain_error: String,
    ptt_pressed: bool,
    ptt_key_down: bool,
    hotkey_manager: Option<GlobalHotKeyManager>,
    hotkey: Option<HotKey>,
    hotkey_attempt: Option<String>,
    hotkey_error: String,
    hotkey_epoch: Arc<AtomicU64>,
    closing: bool,
    updating: bool,
    update_confirm: bool,
    connect_revision: u64,
    preferences: Preferences,
    preference_error: Option<String>,
    settings_draft: Option<Preferences>,
    settings_baseline: Option<Preferences>,
    settings_apply: Option<(Preferences, String, bool)>,
    settings_operation: Option<(u64, u64)>,
    settings_revision: u64,
    _settings_watch: Option<gpui_kit::Task<()>>,
    settings_notice: String,
    settings_discard: bool,
    settings_reset_confirm: bool,
    core_info: Option<Value>,
    diagnostic_error: String,
    build_info_error: String,
    update_status: updates::Status,
    update_notice: String,
    preference_revision: u64,
    preference_save_order: Arc<Mutex<u64>>,
    audio_settings_pending: bool,
    queued_voice: Option<VoiceState>,
    voice_target: Option<VoiceState>,
    _audio_update: Option<gpui_kit::Task<()>>,
    seen_notifications: HashSet<String>,
    notification_order: VecDeque<String>,
    last_member_notification: Option<Instant>,
    poke_notices: VecDeque<String>,
    pending: HashMap<u64, PendingRequest>,
    selected_server: String,
    modal: Option<Modal>,
    modal_visible: bool,
    modal_focus: FocusHandle,
    ownership_revision: u64,
    channel_revision: u64,
    channel_error: String,
    channel_drag: Option<ChannelDrag>,
    channel_name_input: Entity<InputState>,
    channel_description_input: Entity<TextareaState>,
    channel_bitrate_input: Entity<InputState>,
    channel_audio_preset: u32,
    channel_admin_only: bool,
    ownership_error: String,
    claim_input: Entity<InputState>,
    account_name: Entity<InputState>,
    account_password: Entity<InputState>,
    account_new_password: Entity<InputState>,
    account_nickname: Entity<InputState>,
    account_mode: &'static str,
    account_notice: String,
    account_revision: u64,
    device_menu: Option<DeviceMenu>,
    device_trigger_bounds: [Option<gpui_kit::Bounds<gpui_kit::Pixels>>; 2],
    remember_password: bool,
    error: String,
    server_error: String,
    server_form_revision: u64,
    connect_error: String,
    focus: FocusHandle,
    name_input: Entity<InputState>,
    address_input: Entity<InputState>,
    nickname_input: Entity<InputState>,
    server_password_input: Entity<InputState>,
    password_input: Entity<InputState>,
    shortcut_input: Entity<InputState>,
    playback_input: Entity<InputState>,
    playback_input_target: Option<UserPlaybackTarget>,
    playback_input_confirmed: u16,
    playback_input_error: String,
    _subscriptions: Vec<Subscription>,
}

impl ResonaApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name_input = cx.new(|cx| InputState::new(window, cx).placeholder("服务器名称"));
        let channel_name_input = cx.new(|cx| InputState::new(window, cx).placeholder("频道名称"));
        let channel_bitrate_input = cx.new(|cx| InputState::new(window, cx).placeholder("16–64"));
        let channel_description_input =
            cx.new(|cx| TextareaState::new(window, cx).placeholder("频道描述"));
        let address_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("voice.example.com"));
        let nickname_input = cx.new(|cx| InputState::new(window, cx).placeholder("昵称"));
        let server_password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("输入新密码；留空保留已保存密码")
                .masked(true)
        });
        let password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("服务器密码，可留空")
                .masked(true)
        });
        let claim_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("一次性所有者认领码")
                .masked(true)
        });
        let account_name =
            cx.new(|cx| InputState::new(window, cx).placeholder("3–32 位字母、数字、_ . -"));
        let account_password = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("密码，至少 8 字节")
                .masked(true)
        });
        let account_new_password = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("新密码，至少 8 字节")
                .masked(true)
        });
        let account_nickname =
            cx.new(|cx| InputState::new(window, cx).placeholder("昵称，最多 30 字"));
        let chat_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .submit_on_enter(true)
                .placeholder("发送到当前频道")
        });
        let (preferences, preference_error) = match Preferences::load() {
            Ok(preferences) => (preferences, None),
            Err(error) => (Preferences::recovery(), Some(error.to_string())),
        };
        theme::apply(preferences.theme, Some(window), cx);
        let (playback_input, playback_subscription) = Self::setup_playback_input(window, cx);
        let shortcut_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(preferences.push_to_talk_shortcut.clone())
                .placeholder("F8")
        });
        cx.subscribe(&shortcut_input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) && this.settings_draft.is_some() {
                let value = input.read(cx).value().trim().to_owned();
                this.update_audio_preferences(|p| p.push_to_talk_shortcut = value, cx);
            }
        })
        .detach();
        let chat_subscription = cx.subscribe_in(
            &chat_input,
            window,
            |this, input, event: &InputEvent, window, cx| {
                if matches!(
                    event,
                    InputEvent::PressEnter {
                        secondary: false,
                        shift: false
                    }
                ) {
                    if input.update(cx, |input, cx| {
                        input.marked_text_range(window, cx).is_some()
                    }) {
                        return;
                    }
                    this.send_message(window, cx);
                }
            },
        );
        let form_subscriptions = [
            name_input.clone(),
            address_input.clone(),
            nickname_input.clone(),
            server_password_input.clone(),
            password_input.clone(),
            claim_input.clone(),
            channel_name_input.clone(),
            channel_bitrate_input.clone(),
            account_name.clone(),
            account_password.clone(),
            account_new_password.clone(),
            account_nickname.clone(),
        ]
        .into_iter()
        .map(|input| {
            cx.subscribe_in(
                &input,
                window,
                |this, input, event: &InputEvent, window, cx| {
                    if !matches!(
                        event,
                        InputEvent::PressEnter {
                            secondary: false,
                            shift: false
                        }
                    ) || input.update(cx, |input, cx| {
                        input.marked_text_range(window, cx).is_some()
                    }) {
                        return;
                    }
                    match this.modal.clone() {
                        Some(Modal::User) => this.submit_account(
                            (*input == this.account_nickname
                                && !this.workspace.session.account_uid.is_empty())
                            .then_some("update_profile"),
                            window,
                            cx,
                        ),
                        Some(Modal::Channel { delete: false, .. })
                            if *input == this.channel_name_input
                                || *input == this.channel_bitrate_input =>
                        {
                            this.submit_channel(cx)
                        }
                        Some(Modal::Ownership { .. }) if *input == this.claim_input => {
                            this.claim_owner(window, cx)
                        }
                        Some(Modal::Password { server_id }) if *input == this.password_input => {
                            this.connect_with_password(server_id, cx)
                        }
                        Some(Modal::Server { .. }) if *input != this.password_input => {
                            this.save_server(cx)
                        }
                        _ => {}
                    }
                },
            )
        })
        .collect::<Vec<_>>();
        let activation_subscription = cx.observe_window_activation(window, |this, window, cx| {
            this.sync_resource_interest(window.is_window_active());
            this.sync_loading_notices(window.is_window_active(), cx);
            if !window.is_window_active() {
                this.chat.resize_drag = None;
                this.panel_drag = None;
                if this.hotkey.is_none() {
                    this.ptt_key_down = false;
                    this.set_push_to_talk(false, cx);
                }
                this.device_menu = None;
            }
            cx.notify();
        });
        let quit_window = window.window_handle();
        let quit_subscription = cx.on_app_quit(move |this, cx| {
            this.panel_drag = None;
            let _ = quit_window.update(cx, |_, window, cx| {
                this.server_password_input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                this.clear_account_secrets(window, cx);
            });
            this.flush_preferences();
            let updating = this.updating;
            let exiting = this.core.clone();
            if let Some(core) = exiting.as_ref() {
                this.clear_hotkey(cx);
                this.closing = true;
                this.sync_loading_notices(false, cx);
                if !updating {
                    let _ = cx.foreground_executor().block_with_timeout(
                        Duration::from_secs(7),
                        core.prepare_shutdown(
                            this.preferences.notifications_enabled && !this.voice.deafened,
                            this.preferences.notification_volume,
                        ),
                    );
                }
                let _ = core.request("Shutdown", json!({}));
                core.finish_shutdown();
                if updating {
                    // GPUI only awaits returned quit futures for 200ms. Finish
                    // the explicit update handoff before that deadline starts.
                    let _ = cx
                        .foreground_executor()
                        .block_with_timeout(Duration::from_secs(60), core.wait_closed());
                }
            }
            async {}
        });
        let mut this = Self {
            chat: chat::ChatPanel::new(chat_input, cx),
            resource_interest: None,
            resource_generation: 0,
            resource_state: ResourceState::Idle,
            resource_error: String::new(),
            loading_notice: Default::default(),
            panel_drag: None,
            logos: [crate::app_icon::DARK, crate::app_icon::LIGHT]
                .map(|bytes| Arc::new(Image::from_bytes(ImageFormat::Svg, bytes.to_vec()))),
            core: None,
            workspace: Arc::default(),
            voice: VoiceState::default(),
            microphone_test: VoiceState::default(),
            microphone_revision: 0,
            capabilities: Capabilities::default(),
            devices: Vec::new(),
            icon_cache: HashMap::new(),
            icon_sizes: HashMap::new(),
            icon_requested: HashSet::new(),
            icon_failures: HashMap::new(),
            detail_selection: None,
            detail_value: None,
            detail_error: String::new(),
            playback_error: None,
            input_gain_error: String::new(),
            ptt_pressed: false,
            ptt_key_down: false,
            hotkey_manager: GlobalHotKeyManager::new().ok(),
            hotkey: None,
            hotkey_attempt: None,
            hotkey_error: String::new(),
            hotkey_epoch: Arc::new(AtomicU64::new(0)),
            closing: false,
            updating: false,
            update_confirm: false,
            connect_revision: 0,
            preferences,
            preference_error,
            settings_draft: None,
            settings_baseline: None,
            settings_apply: None,
            settings_operation: None,
            settings_revision: 0,
            _settings_watch: None,
            settings_notice: String::new(),
            settings_discard: false,
            settings_reset_confirm: false,
            core_info: None,
            diagnostic_error: String::new(),
            build_info_error: String::new(),
            update_status: updates::Status {
                state: "idle".into(),
                ..Default::default()
            },
            update_notice: String::new(),
            preference_revision: 0,
            preference_save_order: Arc::new(Mutex::new(0)),
            audio_settings_pending: false,
            queued_voice: None,
            voice_target: None,
            _audio_update: None,
            seen_notifications: HashSet::new(),
            notification_order: VecDeque::new(),
            last_member_notification: None,
            poke_notices: VecDeque::new(),
            pending: HashMap::new(),
            selected_server: String::new(),
            modal: None,
            modal_visible: false,
            modal_focus: cx.focus_handle(),
            ownership_revision: 0,
            channel_revision: 0,
            channel_error: String::new(),
            channel_drag: None,
            channel_name_input,
            channel_description_input,
            channel_bitrate_input,
            channel_audio_preset: 32000,
            channel_admin_only: false,
            ownership_error: String::new(),
            claim_input,
            account_name,
            account_password,
            account_new_password,
            account_nickname,
            account_mode: "password",
            account_notice: String::new(),
            account_revision: 0,
            device_menu: None,
            device_trigger_bounds: [None, None],
            remember_password: false,
            error: String::new(),
            server_error: String::new(),
            server_form_revision: 0,
            connect_error: String::new(),
            focus: cx.focus_handle(),
            name_input,
            address_input,
            nickname_input,
            server_password_input,
            password_input,
            shortcut_input,
            playback_input,
            playback_input_target: None,
            playback_input_confirmed: 100,
            playback_input_error: String::new(),
            _subscriptions: form_subscriptions
                .into_iter()
                .chain(vec![
                    chat_subscription,
                    playback_subscription,
                    activation_subscription,
                    quit_subscription,
                    cx.observe_window_appearance(window, |this, window, cx| {
                        let preferences = this.editing_preferences();
                        theme::apply(preferences.theme, Some(window), cx);
                        cx.notify();
                    }),
                    cx.observe_window_bounds(window, |_, window, cx| {
                        if theme::update_scale(window, cx) {
                            cx.notify();
                        }
                    }),
                    cx.observe_window_display(window, |_, window, cx| {
                        if theme::update_scale(window, cx) {
                            cx.notify();
                        }
                    }),
                ])
                .collect(),
        };
        this.focus.focus(window, cx);
        let (hotkey_tx, hotkey_rx) = async_channel::bounded(16);
        let hotkey_epoch = this.hotkey_epoch.clone();
        let overflow = Arc::new(AtomicBool::new(false));
        let event_overflow = overflow.clone();
        GlobalHotKeyEvent::set_event_handler(Some(move |event| {
            if hotkey_tx
                .try_send((hotkey_epoch.load(Ordering::Acquire), event))
                .is_err()
            {
                event_overflow.store(true, Ordering::Release);
            }
        }));
        cx.spawn_in(window, async move |view, cx| {
            while let Ok((epoch, event)) = hotkey_rx.recv().await {
                let lost = overflow.swap(false, Ordering::AcqRel);
                if cx
                    .update(|_, cx| {
                        view.update(cx, |this, cx| {
                            if lost {
                                this.clear_hotkey(cx);
                                this.hotkey_error =
                                    "快捷键事件积压，已停止按键发言；请重新应用快捷键".into();
                                this.hotkey_attempt =
                                    Some(this.preferences.push_to_talk_shortcut.clone());
                            } else if epoch == this.hotkey_epoch.load(Ordering::Acquire)
                                && this.hotkey.is_some_and(|key| key.id() == event.id)
                            {
                                this.handle_ptt_key(event.state == HotKeyState::Pressed, cx);
                            }
                            cx.notify();
                        })
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        this.start_core(window, cx);
        this
    }

    fn start_core(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match CoreClient::spawn() {
            Ok((core, rx)) => {
                self.core = Some(core);
                self.request(
                    "GetWorkspace",
                    json!({}),
                    Pending::Workspace("GetWorkspace"),
                );
                self.request("GetVoiceState", json!({}), Pending::VoiceSnapshot);
                self.request(
                    "GetMicrophoneTestState",
                    json!({}),
                    Pending::MicrophoneSnapshot,
                );
                self.request("GetAudioDevices", json!({}), Pending::Devices);
                self.request("GetCapabilities", json!({}), Pending::Capabilities);
                self.request(
                    "GetUpdateStatus",
                    json!({}),
                    Pending::Update("GetUpdateStatus"),
                );
                self.store_voice_preferences(None);
                cx.spawn_in(window, async move |view, cx| {
                    while let Ok(incoming) = rx.recv().await {
                        // Bound each batch so queued audio updates leave room for input.
                        let mut batch = vec![incoming];
                        while batch.len() < INCOMING_BATCH {
                            match rx.try_recv() {
                                Ok(next) => batch.push(next),
                                Err(_) => break,
                            }
                        }
                        if cx
                            .update(|window, cx| {
                                view.update(cx, |this, cx| {
                                    for incoming in batch {
                                        this.handle_incoming(incoming, window, cx);
                                    }
                                })
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(error) => self.error = error.to_string(),
        }
    }

    fn request(&mut self, method: &'static str, params: Value, pending: Pending) {
        if self.closing && !matches!(method, "PrepareShutdown" | "Shutdown" | "SetPushToTalk") {
            return;
        }
        let result = self
            .core
            .as_ref()
            .ok_or_else(|| "应用尚未就绪，请重启应用".to_owned())
            .and_then(|core| {
                core.request(method, params)
                    .map_err(|error| error.to_string())
            });
        match result {
            Ok(id) => {
                let scope = match &pending {
                    Pending::Poke(target) | Pending::Moderation(target) => {
                        ReplyScope::Session(target.session.clone())
                    }
                    Pending::Voice | Pending::VoiceSnapshot | Pending::PushToTalk => {
                        ReplyScope::Session(self.workspace.session.id.clone())
                    }
                    Pending::Workspace(method) if *method != "GetWorkspace" => {
                        ReplyScope::Session(self.workspace.session.id.clone())
                    }
                    Pending::MicrophoneTest | Pending::MicrophoneSnapshot => {
                        ReplyScope::Microphone(
                            self.workspace.session.id.clone(),
                            self.microphone_revision,
                        )
                    }
                    Pending::Send(_) => ReplyScope::Chat(
                        self.workspace.session.id.clone(),
                        self.workspace.session.channel_id.clone(),
                        self.workspace.session.chat_epoch,
                    ),
                    _ => ReplyScope::Application,
                };
                self.pending.insert(
                    id,
                    PendingRequest {
                        action: pending,
                        scope,
                    },
                );
            }
            Err(error) => self.request_failed(pending, error),
        }
    }

    fn request_failed(&mut self, pending: Pending, error: String) {
        match pending {
            Pending::Moderation(target) => {
                if target.session == self.workspace.session.id && self.workspace.connected() {
                    self.error = format!("成员操作失败：{error}");
                }
            }
            Pending::Poke(target) => {
                if target.session == self.workspace.session.id && self.workspace.connected() {
                    self.push_poke_notice(format!("戳一下失败：{error}"));
                }
            }
            Pending::DeleteServer(server_id) => {
                if delete_modal_matches(self.modal.as_ref(), &server_id) {
                    self.server_error = error;
                } else {
                    self.error = error;
                }
            }
            Pending::Account(session, _) => {
                if session == self.workspace.session.id && matches!(self.modal, Some(Modal::User)) {
                    self.account_notice = error;
                }
            }
            Pending::ChatRetry(session, channel, epoch) => {
                if chat_retry_is_current(&self.workspace, &session, &channel, epoch) {
                    Arc::make_mut(&mut self.workspace).session.chat_state = "failed".into();
                    self.error = error;
                }
            }
            Pending::ChatHistory(session, channel, epoch, generation) => {
                if self.history_scope_matches(&session, &channel, epoch, generation) {
                    self.chat.history_error = format!("更早消息加载失败：{error}");
                }
            }
            Pending::Update(method) => {
                if method == "InstallUpdate" {
                    self.updating = false;
                }
                self.update_notice = error;
            }
            Pending::ExportDiagnostics => self.diagnostic_error = format!("导出诊断失败：{error}"),
            Pending::CoreInfo => self.build_info_error = format!("无法读取应用构建信息：{error}"),
            Pending::Capabilities => {
                self.diagnostic_error = format!("无法读取音频能力：{error}，请重启应用")
            }
            Pending::ResourceInterest(generation) => {
                if generation == self.resource_generation {
                    self.resource_state = ResourceState::Failed;
                    self.resource_error = error;
                }
            }
            Pending::SettingsApply(session, revision)
            | Pending::SettingsStatus(session, revision) => {
                if revision == self.settings_revision
                    && self
                        .settings_apply
                        .as_ref()
                        .is_some_and(|(_, current, _)| *current == session)
                {
                    self.settings_apply = None;
                    self.settings_notice = format!("尚未确认：{error}");
                }
            }
            Pending::ChannelMutation { session, revision } => {
                if self.channel_matches(&session, revision) {
                    self.channel_error = error;
                }
            }
            Pending::ChannelOrder(session) => {
                if !self.closing && self.workspace.session.id == session {
                    self.error = format!("频道排序：{error}");
                }
            }
            Pending::ClaimOwner { session, revision } => {
                if self.ownership_matches(&session, revision)
                    && self.workspace.session.server_role != "owner"
                {
                    self.ownership_error = error;
                }
            }
            Pending::UserPlayback(target) => self.user_playback_failed(target, error),
            Pending::Icon { reference, .. } => {
                self.icon_requested.remove(&reference);
                self.icon_failures.insert(reference, error);
            }
            Pending::MicrophoneTest | Pending::MicrophoneSnapshot => {
                self.microphone_test.busy = false;
                self.microphone_test.error = error;
            }
            _ => self.error = error,
        }
    }

    fn handle_incoming(&mut self, incoming: Incoming, window: &mut Window, cx: &mut Context<Self>) {
        if frame_trace() {
            eprintln!("RESONA_TRACE event {}", incoming_kind(&incoming));
        }
        let mut repaint = true;
        match incoming {
            Incoming::Update(status) => {
                if self.core.is_some() {
                    if status.state != "idle" {
                        self.update_notice.clear();
                    }
                    self.update_status = status;
                }
            }
            Incoming::UpdateFailed(error) => {
                self.core = None;
                self.closing = false;
                self.updating = false;
                self.pending.clear();
                self.workspace = Arc::default();
                self.voice = VoiceState::default();
                self.microphone_test = VoiceState::default();
                self.resource_interest = None;
                self.resource_state = ResourceState::Idle;
                self.clear_selected_details();
                self.update_notice =
                    format!("更新未安装：{error}。可重新检查更新或继续使用当前版本。");
                self.modal = Some(Modal::About);
                self.start_core(window, cx);
            }
            Incoming::Notifications(view) => {
                if view.session.id == self.workspace.session.id && self.workspace.connected() {
                    let same_epoch = view.session.chat_epoch == self.workspace.session.chat_epoch;
                    self.process_notifications(
                        &view.session,
                        view.notifications
                            .iter()
                            .filter(|notification| same_epoch || notification.kind == "poke"),
                    );
                }
            }
            Incoming::ResourceSync(view) => {
                let status = view.status;
                if self.core.is_some()
                    && status.generation == self.resource_generation
                    && resource_session_matches(&self.workspace, &status.session_id)
                {
                    if let Some(workspace) = view.workspace {
                        self.apply_workspace(workspace, window, cx);
                    }
                    self.resource_state = next_resource_state(self.resource_state, &status.state);
                    self.resource_error = status.error;
                    if self.resource_state == ResourceState::Failed {
                        self.channel_error = "资源同步失败，请关闭此窗口后重试".into();
                        self.ownership_error = self.channel_error.clone();
                    } else if self.resource_state == ResourceState::Ready {
                        for error in [&mut self.channel_error, &mut self.ownership_error] {
                            if error == "资源同步失败，请关闭此窗口后重试" {
                                error.clear();
                            }
                        }
                    }
                }
            }
            Incoming::Workspace(workspace) => self.apply_workspace(workspace, window, cx),
            Incoming::Voice(value) => {
                if self.core.is_some() {
                    repaint = self.apply_voice_snapshot(value);
                } else {
                    repaint = false;
                }
            }
            Incoming::MicrophoneTest(value) => {
                repaint = self.apply_microphone_snapshot(value, window.is_window_active());
            }
            Incoming::Exited(error) => {
                if self.closing {
                    self.finish_exit(cx);
                    return;
                }
                self.error = error.clone();
                if matches!(self.modal, Some(Modal::Delete { .. })) {
                    self.server_error = error.clone();
                }
                if let Some(core) = &self.core {
                    core.finish_shutdown();
                }
                self.core = None;
                self.pending.clear();
                let workspace = Arc::make_mut(&mut self.workspace);
                workspace.session.mode = "failed".into();
                workspace.session.error = error;
                workspace.session.switching_channel_id.clear();
                workspace.session.sending_message_id.clear();
                for channel in &mut workspace.channels {
                    channel.members = 0;
                }
                for message in &mut workspace.messages {
                    if message.status == "sending" {
                        message.status = "unconfirmed".into();
                        message.error = "核心退出，无法确认消息是否送达".into();
                    }
                }
                workspace.users.clear();
                self.clear_selected_details();
                self.voice.enabled = false;
                self.voice.active = false;
                self.voice.busy = false;
                self.voice.operation = 0;
                self.voice.applied_operation = 0;
                self.voice.generation = 0;
                self.voice.speaking_client_ids.clear();
                self.voice.local_speaking = false;
                self.microphone_test = VoiceState::default();
                self.ptt_pressed = false;
                self.device_menu = None;
                if matches!(
                    self.modal,
                    Some(Modal::Ownership { .. } | Modal::Channel { .. } | Modal::Kick { .. })
                ) {
                    self.close_modal(window, cx);
                }
            }
            Incoming::Response { id, result } => {
                let Some(request) = self.pending.remove(&id) else {
                    return;
                };
                if self.closing
                    || !request
                        .scope
                        .accepts(&self.workspace, self.microphone_revision)
                {
                    self.flush_queued_voice(cx);
                    self.sync_hotkey(cx);
                    self.sync_loading_notices(window.is_window_active(), cx);
                    if window.is_window_active() {
                        cx.notify();
                    }
                    return;
                }
                let pending = Some(request.action);
                match (pending, result) {
                    (Some(Pending::Moderation(target)), result) => {
                        if let Err(error) = result {
                            self.request_failed(Pending::Moderation(target), error);
                        }
                    }
                    (Some(Pending::Poke(_)), result) => {
                        self.push_poke_notice(match result {
                            Ok(_) => "已发送戳一下".into(),
                            Err(error) => format!("戳一下失败：{error}"),
                        });
                    }
                    (Some(Pending::Account(session, revision)), result) => {
                        if session == self.workspace.session.id {
                            let current = revision == self.account_revision
                                && matches!(self.modal, Some(Modal::User))
                                && !self.closing;
                            match result {
                                Ok(value) => {
                                    self.apply_workspace_reply(value, window, cx);
                                    if current {
                                        self.account_notice = "操作已完成".into();
                                        self.account_mode = "password";
                                        self.modal_focus.focus(window, cx);
                                    }
                                }
                                Err(error) if current => self.account_notice = error,
                                Err(_) => {}
                            }
                        }
                    }
                    (Some(Pending::ChatRetry(session, channel, epoch)), result) => {
                        if self.workspace.session.id == session
                            && self.workspace.session.channel_id == channel
                            && let Err(error) = result
                        {
                            self.request_failed(Pending::ChatRetry(session, channel, epoch), error);
                        }
                    }
                    (Some(pending @ Pending::ChatHistory(..)), result) => {
                        if let Err(error) = result {
                            self.request_failed(pending, error);
                        }
                    }
                    (Some(Pending::ResourceInterest(generation)), result) => {
                        if generation == self.resource_generation
                            && let Err(error) = result
                        {
                            self.resource_state = ResourceState::Failed;
                            self.resource_error = error;
                        }
                    }
                    (Some(Pending::ChannelMutation { session, revision }), result) => {
                        if self.channel_matches(&session, revision) {
                            match result {
                                Ok(_) => self.close_modal(window, cx),
                                Err(error) => self.channel_error = error,
                            }
                        }
                    }
                    (Some(Pending::ChannelOrder(session)), result) => {
                        if !self.closing
                            && self.workspace.session.id == session
                            && let Err(error) = result
                        {
                            self.error = format!("频道排序：{error}");
                        }
                    }
                    (Some(Pending::ClaimOwner { session, revision }), result) => {
                        if self.ownership_matches(&session, revision) {
                            match result.and_then(|value| {
                                serde_json::from_value::<Workspace>(value)
                                    .map_err(|error| error.to_string())
                            }) {
                                Ok(workspace) if workspace.session.id == session => {
                                    // Events can be newer than this reply; merge only ownership metadata.
                                    if workspace.session.server_role == "owner" {
                                        let session =
                                            &mut Arc::make_mut(&mut self.workspace).session;
                                        session.server_role = workspace.session.server_role;
                                        session.can_claim_owner = false;
                                        self.ownership_error.clear();
                                        self.modal_focus.focus(window, cx);
                                    }
                                }
                                Ok(_) => {}
                                Err(error) if self.workspace.session.server_role != "owner" => {
                                    self.ownership_error = error
                                }
                                Err(_) => {}
                            }
                        }
                    }
                    (Some(Pending::UserPlayback(target)), result) => {
                        if target.session == self.workspace.session.id {
                            match result.and_then(|value| {
                                serde_json::from_value::<Workspace>(value)
                                    .map_err(|error| error.to_string())
                            }) {
                                Ok(workspace) => {
                                    if workspace.session.id == target.session
                                        && let Some(updated) = workspace.users.iter().find(|u| {
                                            u.id == target.user && u.instance == target.instance
                                        })
                                        && let Some(user) = Arc::make_mut(&mut self.workspace)
                                            .users
                                            .iter_mut()
                                            .find(|u| {
                                                u.id == target.user && u.instance == target.instance
                                            })
                                    {
                                        user.playback_volume = updated.playback_volume;
                                        user.playback_muted = updated.playback_muted;
                                    }
                                }
                                Err(error) => self.user_playback_failed(target, error),
                            }
                        }
                    }
                    (Some(Pending::DeleteServer(server_id)), Ok(value)) => {
                        self.apply_workspace_reply(value, window, cx);
                        if delete_modal_matches(self.modal.as_ref(), &server_id) {
                            self.close_modal(window, cx);
                            self.server_error.clear();
                        }
                    }
                    (Some(Pending::Workspace(_)), Ok(value)) => {
                        self.apply_workspace_reply(value, window, cx);
                    }
                    (Some(pending @ Pending::DeleteServer(_)), Err(error)) => {
                        self.request_failed(pending, error);
                    }
                    (Some(Pending::SaveServer(revision)), Ok(value)) => {
                        self.apply_workspace_reply(value, window, cx);
                        if revision == self.server_form_revision
                            && matches!(self.modal, Some(Modal::Server { .. }))
                        {
                            self.close_modal(window, cx);
                            self.server_error.clear();
                        }
                    }
                    (Some(Pending::Credential(server_id, revision)), Ok(value)) => {
                        if revision != self.connect_revision || self.closing {
                            self.sync_hotkey(cx);
                            cx.notify();
                            return;
                        }
                        match serde_json::from_value::<CredentialStatus>(value) {
                            Ok(status)
                                if status.saved && self.capabilities.secure_password_storage =>
                            {
                                self.remember_password =
                                    status.remember && self.capabilities.secure_password_storage;
                                self.request(
                                    "ConnectSavedServer",
                                    json!({"id": server_id}),
                                    Pending::Connect(server_id, false, revision),
                                );
                            }
                            Ok(status) => {
                                self.remember_password =
                                    status.remember && self.capabilities.secure_password_storage;
                                self.open_password(server_id, window, cx);
                            }
                            Err(error) => self.error = format!("无法读取密码状态：{error}"),
                        }
                    }
                    (Some(Pending::Connect(_, _, revision)), _)
                        if revision != self.connect_revision || self.closing => {}
                    (Some(Pending::Connect(_server_id, keep_modal, _)), Ok(value)) => {
                        self.apply_workspace_reply(value, window, cx);
                        if !keep_modal || self.workspace.connected() {
                            self.close_modal(window, cx);
                        } else {
                            // The core now owns setup and retries; closing the password form
                            // directly avoids treating its dismissal as cancellation.
                            self.modal = None;
                            self.password_input
                                .update(cx, |input, cx| input.set_value("", window, cx));
                        }
                        self.connect_error.clear();
                    }
                    (Some(Pending::Voice | Pending::VoiceSnapshot), Ok(value)) => {
                        self.apply_voice(value);
                    }
                    (Some(Pending::SettingsApply(session, revision)), result)
                        if self.settings_apply.as_ref().is_some_and(|(_, current, _)| {
                            *current == session
                                && session == self.workspace.session.id
                                && revision == self.settings_revision
                        }) =>
                    {
                        match result {
                            Ok(value) => match serde_json::from_value::<VoiceState>(value) {
                                Ok(voice) => {
                                    self.settings_operation =
                                        Some((voice.generation, voice.operation));
                                    self.request(
                                        "GetVoiceState",
                                        json!({}),
                                        Pending::SettingsStatus(session, revision),
                                    );
                                }
                                Err(error) => {
                                    self.settings_apply = None;
                                    self.settings_notice = format!("无法读取操作编号：{error}");
                                }
                            },
                            Err(error) => {
                                self.settings_apply = None;
                                self.settings_notice = format!("未应用：{error}");
                            }
                        }
                    }
                    (Some(Pending::SettingsStatus(session, revision)), result)
                        if self.settings_apply.as_ref().is_some_and(|(_, current, _)| {
                            *current == session
                                && session == self.workspace.session.id
                                && revision == self.settings_revision
                        }) =>
                    {
                        match result.and_then(|value| {
                            serde_json::from_value::<VoiceState>(value).map_err(|e| e.to_string())
                        }) {
                            Ok(voice) => {
                                if voice_state_current(&voice, &self.voice) {
                                    self.voice = voice;
                                }
                                if let Some((_, _, ready)) = &mut self.settings_apply {
                                    *ready = true;
                                }
                            }
                            Err(error) => {
                                self.settings_apply = None;
                                self.settings_notice = format!("无法确认应用结果：{error}");
                            }
                        }
                    }
                    (Some(Pending::SettingsApply(_, _) | Pending::SettingsStatus(_, _)), _) => {}
                    (Some(Pending::OutputGain(session)), result) => {
                        if session == self.workspace.session.id {
                            match result.and_then(|v| {
                                serde_json::from_value::<u16>(v).map_err(|e| e.to_string())
                            }) {
                                Ok(volume) if volume <= 794 => {
                                    self.preferences.playback_volume = volume;
                                    self.voice.volume = volume;
                                    self.save_preferences(cx);
                                }
                                Ok(_) => self.error = "收听增益响应无效".into(),
                                Err(error) => self.error = format!("收听增益未应用：{error}"),
                            }
                        }
                    }
                    (
                        Some(Pending::VoicePreferences {
                            connect: Some(_),
                            revision,
                            ..
                        }),
                        _,
                    ) if revision != self.connect_revision || self.closing => {}
                    (
                        Some(Pending::VoicePreferences {
                            connect,
                            session,
                            revision,
                        }),
                        result,
                    ) => {
                        if session == self.workspace.session.id
                            && can_prepare_voice_preferences(&self.workspace.session.mode)
                        {
                            match result {
                                Ok(value) => {
                                    self.apply_voice(value);
                                    if let Some(server_id) = connect
                                        && revision == self.connect_revision
                                        && !self.closing
                                    {
                                        self.request_connection_credentials(server_id);
                                    }
                                }
                                Err(error) => {
                                    self.error = format!("无法应用音频偏好：{error}");
                                    if connect.is_some() && revision == self.connect_revision {
                                        self.connect_error = self.error.clone();
                                    }
                                }
                            }
                        }
                    }
                    (Some(Pending::PushToTalk), Ok(value)) => {
                        self.apply_voice(value);
                    }
                    (Some(Pending::MicrophoneTest | Pending::MicrophoneSnapshot), Ok(value)) => {
                        self.apply_microphone_test(value, window.is_window_active());
                    }
                    (Some(Pending::Icon { session, reference }), Ok(value)) => {
                        let mut accepted = false;
                        if session == self.workspace.session.id
                            && value.get("ref").and_then(Value::as_str) == Some(&reference)
                            && let Some(encoded) = value
                                .get("dataURL")
                                .and_then(Value::as_str)
                                .and_then(|url| url.strip_prefix("data:image/png;base64,"))
                            && encoded.len() <= 350_000
                            && let Ok(bytes) = STANDARD.decode(encoded)
                        {
                            while self.icon_cache.len() >= 128
                                || self.icon_sizes.values().sum::<usize>() + bytes.len()
                                    > 8 * 1024 * 1024
                            {
                                if let Some(key) = self.icon_cache.keys().next().cloned() {
                                    self.icon_cache.remove(&key);
                                    self.icon_sizes.remove(&key);
                                } else {
                                    break;
                                }
                            }
                            self.icon_sizes.insert(reference.clone(), bytes.len());
                            self.icon_cache.insert(
                                reference.clone(),
                                Arc::new(Image::from_bytes(ImageFormat::Png, bytes)),
                            );
                            accepted = true;
                        }
                        if !accepted && session == self.workspace.session.id {
                            self.request_failed(
                                Pending::Icon { session, reference },
                                "图标资源格式无效".into(),
                            );
                        }
                        let workspace = self.workspace.clone();
                        self.update_icon_cache(&workspace);
                    }
                    (Some(Pending::Icon { session, reference }), Err(error)) => {
                        if session == self.workspace.session.id {
                            self.request_failed(Pending::Icon { session, reference }, error);
                        }
                        let workspace = self.workspace.clone();
                        self.update_icon_cache(&workspace);
                    }
                    (Some(Pending::MicrophoneTest | Pending::MicrophoneSnapshot), Err(error)) => {
                        self.microphone_test.busy = false;
                        self.microphone_test.error = error;
                    }
                    (Some(Pending::ExportDiagnostics), Ok(value)) => {
                        if !self.closing {
                            if let Some(path) = value.as_str() {
                                cx.reveal_path(std::path::Path::new(path));
                            } else {
                                self.diagnostic_error = "诊断导出结果无效，请重试".into();
                            }
                        }
                    }
                    (Some(Pending::Update(method)), Ok(value)) => {
                        if method == "GetUpdateStatus" {
                            match serde_json::from_value(value) {
                                Ok(status) => self.update_status = status,
                                Err(error) => self.update_notice = format!("更新状态无效：{error}"),
                            }
                        } else if method == "InstallUpdate" && !self.closing {
                            self.updating = true;
                            self.begin_shutdown(window, cx);
                        } else if method == "GetUpdateRelease" && !self.closing {
                            if let Some(url) = value["url"].as_str() {
                                cx.open_url(url);
                            } else {
                                self.update_notice = "发布页地址不可用，请重新检查更新".into();
                            }
                        }
                    }
                    (Some(Pending::Update(method)), Err(error)) => {
                        if method == "InstallUpdate" {
                            self.updating = false;
                        }
                        self.update_notice = error;
                    }
                    (Some(Pending::CoreInfo), Ok(value)) => {
                        self.core_info = Some(value);
                        self.build_info_error.clear();
                    }
                    (Some(Pending::CoreInfo), Err(error)) => {
                        self.core_info = None;
                        self.build_info_error = format!("无法读取应用构建信息：{error}");
                    }
                    (Some(Pending::Devices), Ok(value)) => match serde_json::from_value(value) {
                        Ok(devices) => self.devices = devices,
                        Err(error) => self.error = format!("无法读取音频设备：{error}"),
                    },
                    (Some(Pending::Capabilities), Ok(value)) => {
                        if let Err(error) = self.update_capabilities(value) {
                            self.diagnostic_error = error;
                        }
                    }
                    (Some(Pending::Capabilities), Err(error)) => {
                        self.request_failed(Pending::Capabilities, error)
                    }
                    (Some(Pending::ExportDiagnostics), Err(error)) => {
                        self.request_failed(Pending::ExportDiagnostics, error)
                    }
                    (Some(Pending::Notification), Ok(_)) => {}
                    (Some(Pending::Send(submitted)), Ok(value)) => {
                        self.register_submitted_draft(&value, submitted);
                        self.apply_workspace_reply(value, window, cx);
                    }
                    (Some(Pending::Connect(server_id, _, _)), Err(error)) => {
                        self.connect_error = error;
                        if !matches!(&self.modal, Some(Modal::Password { server_id: open }) if open == &server_id)
                        {
                            self.open_password(server_id, window, cx);
                        } else {
                            self.password_input
                                .update(cx, |input, cx| input.focus(window, cx));
                        }
                    }
                    (Some(Pending::Credential(server_id, revision)), Err(error)) => {
                        if revision != self.connect_revision || self.closing {
                            self.sync_hotkey(cx);
                            cx.notify();
                            return;
                        }
                        if self.check_connection_profile(&server_id) {
                            self.connect_error = error;
                            self.open_password(server_id, window, cx);
                        }
                    }
                    (Some(Pending::SaveServer(revision)), Err(error)) => {
                        if revision == self.server_form_revision
                            && matches!(self.modal, Some(Modal::Server { .. }))
                        {
                            self.server_error = error;
                        }
                    }
                    (Some(pending), Err(error)) => self.request_failed(pending, error),
                    (None, _) => {}
                }
            }
        }
        self.finish_settings_apply(cx);
        self.flush_queued_voice(cx);
        self.sync_hotkey(cx);
        self.sync_loading_notices(window.is_window_active(), cx);
        if repaint {
            cx.notify();
        }
    }

    fn sync_resource_interest(&mut self, active: bool) {
        if self.closing || self.core.is_none() {
            return;
        }
        let all = active
            && resource_needs_full_list(
                &self.workspace,
                &self.selected_server,
                self.detail_selection.as_ref(),
            );
        let next = (active, all);
        if self.resource_interest == Some(next) {
            return;
        }
        self.resource_interest = Some(next);
        self.resource_generation = self.resource_generation.wrapping_add(1);
        self.request("SetResourceInterest", json!({"active":active, "allChannels":all, "allMembers":all, "generation":self.resource_generation}), Pending::ResourceInterest(self.resource_generation));
    }

    fn resources_blocked(&self) -> bool {
        self.workspace.connected() && self.resource_state.blocks()
    }

    fn sync_loading_notices(&mut self, active: bool, cx: &mut Context<Self>) {
        let mut scope = None;
        if active
            && !self.closing
            && self.workspace.connected()
            && self.selected_server == self.workspace.session.server_id
        {
            let session = &self.workspace.session;
            if !self.resources_blocked()
                && !self.chat.collapsed
                && session.chat_state == "loading"
                && visible_text_channel(&self.workspace, &self.selected_server).is_some()
            {
                scope = Some(LoadingScope(
                    session.id.clone(),
                    session.channel_id.clone(),
                    session.chat_epoch,
                    session.chat_generation,
                ));
            }
        }
        if !self.loading_notice.update(scope, Instant::now()) {
            return;
        }
        let expected = self.loading_notice.pending.clone();
        if expected.is_none() {
            return;
        }
        self.loading_notice.task = Some(cx.spawn(async move |view, cx| {
            cx.background_executor().timer(LOADING_NOTICE_DELAY).await;
            let _ = view.update(cx, |this, cx| {
                if !this.closing && this.loading_notice.pending == expected {
                    cx.notify();
                }
            });
        }));
    }

    fn retry_resources(&mut self, cx: &mut Context<Self>) {
        if self.closing
            || !self.workspace.connected()
            || self.resource_state != ResourceState::Failed
        {
            return;
        }
        let (active, all) = self.resource_interest.unwrap_or((true, true));
        self.resource_generation = self.resource_generation.wrapping_add(1);
        self.resource_state = ResourceState::Syncing;
        self.resource_error.clear();
        self.request("SetResourceInterest", json!({"active":active,"allChannels":all,"allMembers":all,"generation":self.resource_generation,"retry":true}), Pending::ResourceInterest(self.resource_generation));
        cx.notify();
    }

    fn apply_workspace_reply(&mut self, value: Value, window: &mut Window, cx: &mut Context<Self>) {
        match serde_json::from_value(value) {
            Ok(workspace) => self.apply_workspace(Arc::new(workspace), window, cx),
            Err(error) => self.error = format!("核心工作区格式无效：{error}"),
        }
    }

    fn apply_workspace(
        &mut self,
        workspace: Arc<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if workspace.revision < self.workspace.revision {
            return;
        }
        if workspace.session.id != self.workspace.session.id
            || workspace.session.account_uid != self.workspace.session.account_uid
        {
            self.clear_account_secrets(window, cx);
            self.account_mode = "password";
            self.account_revision = self.account_revision.wrapping_add(1);
            self.account_notice.clear();
            self.account_nickname.update(cx, |input, cx| {
                input.set_value(workspace.session.nickname.clone(), window, cx)
            });
        }
        self.chat.update_messages(&self.workspace, &workspace);
        if let Some(Modal::Channel { session, .. }) = &self.modal
            && (!workspace.connected()
                || workspace.session.id != *session
                || !workspace.session.can_manage_channels)
        {
            self.close_modal(window, cx);
        }
        if let Some(Modal::Ownership { session }) = &self.modal {
            if !workspace.connected() || workspace.session.id != *session {
                self.close_modal(window, cx);
            } else if workspace.session.server_role == "owner" || !workspace.session.can_claim_owner
            {
                if self.workspace.session.can_claim_owner {
                    self.modal_focus.focus(window, cx);
                }
                self.claim_input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.ownership_error.clear();
            }
        }
        if let Some(Modal::Kick { target, .. }) = &self.modal
            && (!workspace.connected() || workspace.session.id != target.session)
        {
            self.close_modal(window, cx);
        }
        let detail_update = self
            .detail_selection
            .as_ref()
            .map(|selection| detail_selection_change(selection, &self.workspace, &workspace))
            .unwrap_or(DetailChange::Keep);
        let refresh_details = if detail_update == DetailChange::Refresh {
            self.detail_selection.clone()
        } else {
            None
        };
        if detail_update == DetailChange::Clear {
            self.clear_selected_details();
        }
        if workspace.session.id != self.workspace.session.id
            || workspace.connected() != self.workspace.connected()
        {
            self.resource_interest = None;
            self.resource_state = if workspace.connected() {
                ResourceState::Syncing
            } else {
                ResourceState::Idle
            };
            self.resource_error.clear();
        }
        if workspace.session.id != self.workspace.session.id {
            self.poke_notices.clear();
            self.queued_voice = None;
            self.voice_target = None;
            self.voice = VoiceState::default();
            self.icon_requested.clear();
            self.icon_failures.clear();
            self.icon_cache.clear();
            self.icon_sizes.clear();
            self.set_push_to_talk(false, cx);
        }
        if !workspace.connected() {
            self.poke_notices.clear();
            self.device_menu = None;
            self.detail_value = None;
        }
        self.chat
            .switch_draft(&self.workspace, &workspace, window, cx);
        if self.selected_server != "__preview__"
            && !workspace
                .servers
                .iter()
                .any(|server| server.id == self.selected_server)
        {
            self.selected_server = if workspace.session.server_id.is_empty() {
                workspace
                    .servers
                    .first()
                    .map(|s| s.id.clone())
                    .unwrap_or_default()
            } else {
                workspace.session.server_id.clone()
            };
        }
        self.update_icon_cache(&workspace);
        self.process_notifications(&workspace.session, &workspace.notifications);
        self.reconcile_submitted_drafts(&workspace, window, cx);
        if let Some(Modal::Password { server_id }) = &self.modal
            && workspace.session.server_id == *server_id
        {
            if workspace.connected() {
                self.password_input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.modal = None;
                self.connect_error.clear();
                if window.is_window_active() {
                    self.focus.focus(window, cx);
                }
            } else if workspace.session.mode == "failed" {
                self.connect_error = if workspace.session.credential_error.is_empty() {
                    workspace.session.error.clone()
                } else {
                    workspace.session.credential_error.clone()
                };
            }
        }
        self.workspace = workspace;
        if visible_text_channel(&self.workspace, &self.selected_server).is_none() {
            self.chat.resize_drag = None;
        }
        if let Some(selection) = refresh_details {
            self.select_details(selection, cx);
        } else {
            if let Some(selection) = &self.detail_selection {
                let next = native_detail_value(&self.workspace, selection);
                if next != self.detail_value {
                    self.detail_value = next;
                    self.detail_error.clear();
                }
            }
        }
    }

    pub fn begin_shutdown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.panel_drag = None;
        self.server_password_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self._audio_update = None;
        self.clear_account_secrets(window, cx);
        self.settings_apply = None;
        self.settings_draft = None;
        self.settings_baseline = None;
        self.flush_preferences();
        self.clear_hotkey(cx);
        self.closing = true;
        self.sync_loading_notices(false, cx);
        self.device_menu = None;
        self.modal = None;
        if self.core.is_none() {
            self.finish_exit(cx);
            return;
        }
        let core = self.core.clone().unwrap();
        let enabled = self.preferences.notifications_enabled && !self.voice.deafened;
        let volume = self.preferences.notification_volume;
        cx.spawn(async move |_, _| {
            let _ = core.prepare_shutdown(enabled, volume).await;
            let _ = core.request("Shutdown", json!({}));
            core.finish_shutdown();
        })
        .detach();
        cx.spawn(async |view, cx| {
            cx.background_executor().timer(Duration::from_secs(7)).await;
            let _ = view.update(cx, |this, cx| {
                if this.closing && !this.updating {
                    if let Some(core) = &this.core {
                        core.finish_shutdown();
                    }
                    this.finish_exit(cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn finish_exit(&mut self, cx: &mut Context<Self>) {
        if let Some(core) = &self.core {
            core.finish_shutdown();
        }
        self.core = None;
        cx.quit();
    }

    fn clear_hotkey(&mut self, cx: &mut Context<Self>) {
        self.set_push_to_talk(false, cx);
        self.hotkey_epoch.fetch_add(1, Ordering::AcqRel);
        if let Some(hotkey) = self.hotkey.take()
            && let Some(manager) = &self.hotkey_manager
            && let Err(error) = manager.unregister(hotkey)
        {
            self.hotkey_error = format!("无法释放快捷键：{error}");
        }
        self.hotkey_attempt = None;
    }

    fn sync_hotkey(&mut self, cx: &mut Context<Self>) {
        let available = !self.closing
            && self.preferences.global_push_to_talk
            && self.preferences.activation_mode == "ptt"
            && self.voice.activation_mode == "ptt"
            && self.workspace.connected()
            && (self.ptt_key_down
                || self.microphone_test.enabled
                || self.microphone_test.busy
                || (self.voice.enabled
                    && self.voice.active
                    && !self.voice.muted
                    && !self.voice.busy));
        if !available {
            if self.hotkey.is_some() {
                self.clear_hotkey(cx);
            }
            return;
        }
        if self.hotkey.is_some()
            || self.hotkey_attempt.as_ref() == Some(&self.preferences.push_to_talk_shortcut)
        {
            return;
        }
        self.hotkey_attempt = Some(self.preferences.push_to_talk_shortcut.clone());
        let result = self
            .preferences
            .push_to_talk_shortcut
            .parse::<HotKey>()
            .map_err(|error| error.to_string())
            .and_then(|hotkey| {
                self.hotkey_manager
                    .as_ref()
                    .ok_or_else(|| "当前平台的全局快捷键管理器不可用".to_owned())?
                    .register(hotkey)
                    .map_err(|error| error.to_string())?;
                Ok(hotkey)
            });
        match result {
            Ok(hotkey) => {
                self.hotkey_epoch.fetch_add(1, Ordering::AcqRel);
                self.hotkey = Some(hotkey);
                self.hotkey_error.clear();
            }
            Err(error) => {
                self.hotkey_error = format!("全局快捷键未生效：{error}；当前窗口仍可使用 F8")
            }
        }
    }

    fn is_busy(&self) -> bool {
        self.pending_actions()
            .any(|pending| pending.blocks(self.connect_revision))
    }

    fn pending_actions(&self) -> impl Iterator<Item = &Pending> {
        self.pending
            .values()
            .filter(|request| {
                request
                    .scope
                    .accepts(&self.workspace, self.microphone_revision)
            })
            .map(|request| &request.action)
    }

    fn update_icon_cache(&mut self, workspace: &Workspace) {
        let live = workspace
            .channels
            .iter()
            .map(|c| c.icon_ref.clone())
            .collect::<HashSet<_>>();
        self.icon_cache
            .retain(|reference, _| live.contains(reference));
        self.icon_sizes
            .retain(|reference, _| self.icon_cache.contains_key(reference));
        self.icon_requested
            .retain(|reference| live.contains(reference));
        self.icon_failures
            .retain(|reference, _| live.contains(reference));
        let mut pending = self
            .pending_actions()
            .filter(|p| matches!(p, Pending::Icon { .. }))
            .count();
        for reference in workspace
            .channels
            .iter()
            .map(|c| &c.icon_ref)
            .filter(|r| !r.is_empty())
        {
            if pending >= 2 || self.icon_requested.len() + self.icon_failures.len() >= 128 {
                break;
            }
            if self.icon_requested.contains(reference) || self.icon_failures.contains_key(reference)
            {
                continue;
            }
            self.icon_requested.insert(reference.clone());
            let session = workspace.session.id.clone();
            self.request(
                "GetIconResource",
                json!({"sessionID": session, "ref": reference}),
                Pending::Icon {
                    session,
                    reference: reference.clone(),
                },
            );
            pending += 1;
        }
    }

    fn push_poke_notice(&mut self, text: String) {
        if self.poke_notices.len() == 8 {
            self.poke_notices.pop_front();
        }
        self.poke_notices.push_back(text);
    }

    fn process_notifications<'a>(
        &mut self,
        session: &Session,
        notifications: impl IntoIterator<Item = &'a Notification>,
    ) {
        if self.closing {
            return;
        }
        for notification in notifications {
            if self.seen_notifications.contains(&notification.id) {
                continue;
            }
            self.seen_notifications.insert(notification.id.clone());
            self.notification_order.push_back(notification.id.clone());
            while self.notification_order.len() > 256 {
                if let Some(id) = self.notification_order.pop_front() {
                    self.seen_notifications.remove(&id);
                }
            }
            if notification.kind == "poke" && session.connected() {
                self.push_poke_notice(format!("{} 戳了你一下", notification.nickname));
            }
            let fresh = DateTime::parse_from_rfc3339(&notification.created_at)
                .ok()
                .is_some_and(|created| {
                    let age = Utc::now()
                        .signed_duration_since(created.with_timezone(&Utc))
                        .num_milliseconds();
                    (-1_000..=5_000).contains(&age)
                });
            if !fresh || !self.preferences.notifications_enabled || self.voice.deafened {
                continue;
            }
            if !notification_applies(session, notification) {
                continue;
            }
            if notification.kind.starts_with("member_") {
                if self
                    .last_member_notification
                    .is_some_and(|last| last.elapsed() < Duration::from_millis(400))
                {
                    continue;
                }
                self.last_member_notification = Some(Instant::now());
            }
            self.request(
                "PlayNotification",
                json!({"kind": notification.kind, "volume": self.preferences.notification_volume}),
                Pending::Notification,
            );
        }
    }

    fn flush_preferences(&mut self) {
        if self.preference_error.is_some() {
            return;
        }
        self.preference_revision += 1;
        if let Err(error) = self
            .preferences
            .save_ordered(self.preference_revision, &self.preference_save_order)
        {
            self.preference_error = Some(error.to_string());
        }
    }

    fn save_preferences(&mut self, cx: &mut Context<Self>) {
        self.save_preferences_with_notice(None, cx);
    }

    fn save_preferences_with_notice(&mut self, notice: Option<String>, cx: &mut Context<Self>) {
        if self.preference_error.is_some() {
            if notice.is_some() {
                self.settings_notice = "已应用到本次运行，偏好处于保护状态，未保存".into();
            }
            return;
        }
        if notice.is_some() {
            self.settings_notice = "已应用，正在保存偏好".into();
        }
        self.preference_revision += 1;
        let revision = self.preference_revision;
        let preferences = self.preferences.clone();
        let order = self.preference_save_order.clone();
        let save = cx
            .background_executor()
            .spawn(async move { preferences.save_ordered(revision, &order) });
        cx.spawn(async move |view, cx| {
            let result = save.await;
            let _ = view.update(cx, |this, cx| {
                match result {
                    Err(error) if this.preference_revision == revision => {
                        this.preference_error = Some(error.to_string());
                        this.settings_notice = "已应用到本次运行，但偏好未保存；请查看诊断".into();
                    }
                    Ok(())
                        if this.preference_revision == revision
                            && this.preference_error.is_none()
                            && this.settings_notice == "已应用，正在保存偏好" =>
                    {
                        this.settings_notice = notice.unwrap_or_else(|| "偏好已保存".into());
                    }
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn update_capabilities(&mut self, value: Value) -> Result<(), String> {
        let capabilities: Capabilities = serde_json::from_value(value)
            .map_err(|error| format!("无法读取音频能力：{error}，请重启应用"))?;
        if capabilities.protocol_version != 1 {
            return Err(format!(
                "不支持的应用接口版本：{}，请重启或重新安装应用",
                capabilities.protocol_version
            ));
        }
        self.remember_password &= capabilities.secure_password_storage;
        self.capabilities = capabilities;
        Ok(())
    }

    fn session_label(&self) -> String {
        presentation::session_status(&self.workspace).label.into()
    }
}

impl Render for ResonaApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.closing || self.modal.is_some() || !window.is_window_active() {
            self.panel_drag = None;
            self.chat.resize_drag = None;
            self.chat.scroll_drag = None;
        }
        self.sync_modal_focus(window, cx);
        if self.chat.emoji_scope.is_some() && self.chat.emoji_scope != self.emoji_context() {
            self.chat.emoji_scope = None;
        }
        if frame_trace() {
            eprintln!("RESONA_TRACE frame");
        }
        if self
            .channel_drag
            .as_ref()
            .is_some_and(|drag| self.modal.is_some() || !self.channel_drag_current(drag))
        {
            cx.stop_active_drag(window);
            self.channel_drag = None;
        } else if !cx.has_active_drag() {
            self.channel_drag = None;
        }
        self.init_settings_draft(window, cx);
        self.sync_resource_interest(window.is_window_active());
        self.sync_loading_notices(window.is_window_active(), cx);
        self.chat.height =
            composer_height(self.chat.height, f32::from(window.viewport_size().height));
        self.sync_playback_input(window, cx);
        let view = cx.entity().clone();
        let page = self.server_page();
        let display_error = self.display_error();
        let content = div()
            .id("resona-root")
            .relative()
            .w_full()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .track_focus(&self.focus)
            .on_mouse_move(
                cx.listener(|this, event: &gpui_kit::MouseMoveEvent, window, cx| {
                    if this.modal.is_some() {
                        return;
                    }
                    if let Some(drag) = &mut this.panel_drag {
                        if event.pressed_button != Some(gpui_kit::MouseButton::Left) {
                            this.finish_panel_drag(cx);
                        } else {
                            let previous = drag.width;
                            drag.move_to(f32::from(event.position.x));
                            if drag.width != previous {
                                cx.notify();
                            }
                        }
                        return;
                    }
                    if let Some((start_y, start_height)) = this.chat.resize_drag {
                        if event.pressed_button != Some(gpui_kit::MouseButton::Left)
                            || visible_text_channel(&this.workspace, &this.selected_server)
                                .is_none()
                        {
                            this.chat.resize_drag = None;
                            return;
                        }
                        this.chat.height = composer_height(
                            start_height + start_y - f32::from(event.position.y),
                            f32::from(window.viewport_size().height),
                        );
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up(
                gpui_kit::MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.modal.is_some() {
                        return;
                    }
                    this.finish_panel_drag(cx);
                    this.chat.resize_drag = None;
                    this.chat.follow_bottom =
                        f32::from(this.chat.scroll.max_offset_for_scrollbar().y)
                            + f32::from(this.chat.scroll.scroll_px_offset_for_scrollbar().y)
                            <= 4.;
                    if this
                        .chat
                        .scroll_drag
                        .take()
                        .is_some_and(|scope| this.chat_history_context().as_ref() == Some(&scope))
                        && this.chat.scroll.logical_scroll_top().item_ix <= 1
                        && this.chat.history_error.is_empty()
                    {
                        this.load_chat_history(cx);
                    }
                }),
            )
            .capture_any_mouse_down(cx.listener(|this, event: &gpui_kit::MouseDownEvent, _, _| {
                if this.modal.is_some() {
                    return;
                }
                let bounds = this.chat.scroll.viewport_bounds();
                this.chat.scroll_drag = (event.button == gpui_kit::MouseButton::Left
                    && bounds.contains(&event.position)
                    && event.position.x >= bounds.right() - px(14.))
                .then(|| this.chat_history_context())
                .flatten();
            }))
            .on_mouse_up_out(
                gpui_kit::MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.modal.is_some() {
                        return;
                    }
                    this.finish_panel_drag(cx);
                    this.chat.resize_drag = None;
                    if this
                        .chat
                        .scroll_drag
                        .take()
                        .is_some_and(|scope| this.chat_history_context().as_ref() == Some(&scope))
                        && this.chat.scroll.logical_scroll_top().item_ix <= 1
                        && this.chat.history_error.is_empty()
                    {
                        this.load_chat_history(cx);
                    }
                }),
            )
            .on_action(cx.listener(Self::dismiss_modal))
            .on_action(cx.listener(|this, _: &Quit, window, cx| this.begin_shutdown(window, cx)))
            .capture_key_down(cx.listener(|this, event: &gpui_kit::KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" && this.panel_drag.take().is_some() {
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                if event.keystroke.key == "escape" && this.chat.resize_drag.take().is_some() {
                    cx.stop_propagation();
                    return;
                }
                if event.keystroke.key == "f8" && this.hotkey.is_none() {
                    if !event.is_held {
                        this.handle_ptt_key(true, cx);
                    }
                    cx.stop_propagation();
                }
            }))
            .capture_key_up(cx.listener(|this, event: &gpui_kit::KeyUpEvent, _, cx| {
                if event.keystroke.key == "f8" && this.hotkey.is_none() {
                    this.handle_ptt_key(false, cx);
                    cx.stop_propagation();
                }
            }))
            .font_family(if cfg!(target_os = "windows") {
                "Segoe UI"
            } else {
                ".SystemUIFont"
            })
            .text_color(color(TEXT))
            .bg(color(BG))
            .flex()
            .flex_col()
            .when(self.preference_error.is_some(), |root| {
                root.child(
                    div()
                        .w_full()
                        .flex_shrink_0()
                        .px_3()
                        .py_2()
                        .border_b_1()
                        .border_color(color(LINE))
                        .text_xs()
                        .text_color(color(AMBER))
                        .child(
                            "偏好未加载或未保存，本次修改不保存；请在设置 → 诊断查看并修复后重启。",
                        ),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .child(self.render_rail(&view))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .relative()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .w_full()
                                    .flex()
                                    .child(self.render_sidebar(&view, self.channel_drag.is_some()))
                                    .when(
                                        self.detail_selection.is_some()
                                            && page == ServerPage::Channels,
                                        |body| body.child(self.render_details(&view)),
                                    ),
                            )
                            .when_some(
                                visible_text_channel(&self.workspace, &self.selected_server)
                                    .filter(|_| page == ServerPage::Channels),
                                |body, channel| body.child(self.render_chat(channel, &view)),
                            ),
                    ),
            )
            .child(self.render_voicebar(&view))
            .when(!display_error.is_empty() && self.modal.is_none(), |root| {
                let entity = view.clone();
                root.child(
                    div()
                        .absolute()
                        .left(px(self.navigation_width() + 16.))
                        .right(px(16.))
                        .top(px(64.))
                        .flex()
                        .justify_center()
                        .child(components::error_notice(
                            display_error.clone(),
                            move |_, _, cx| {
                                entity.update(cx, |this, cx| {
                                    this.error.clear();
                                    this.playback_error = None;
                                    cx.notify();
                                })
                            },
                        )),
                )
            })
            .children(self.render_modal(&view))
            .when(
                !self.poke_notices.is_empty()
                    && self.workspace.connected()
                    && !self.closing
                    && self.modal.is_none(),
                |root| {
                    let entity = view.clone();
                    root.child(
                        div()
                            .absolute()
                            .top_3()
                            .left_0()
                            .w_full()
                            .flex()
                            .justify_center()
                            .child(crate::components::attention_notice(
                                self.poke_notices.front().cloned().unwrap_or_default(),
                                self.poke_notices.len() - 1,
                                move |_, _, cx| {
                                    entity.update(cx, |this, cx| {
                                        this.poke_notices.pop_front();
                                        cx.notify();
                                    })
                                },
                            )),
                    )
                },
            )
            .when(self.closing, |root| {
                root.child(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(color(Color::Toast))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(div().text_sm().child(if self.updating {
                            "正在结束通话并重启更新"
                        } else {
                            "正在断开并退出"
                        })),
                )
            });
        div()
            .w(window.viewport_size().width)
            .h(window.viewport_size().height)
            .flex()
            .flex_col()
            .bg(color(PANEL))
            .when(cfg!(target_os = "macos"), |root| {
                root.child(
                    gpui_kit::component::TitleBar::new()
                        .bg(color(PANEL))
                        .border_b_0(),
                )
            })
            .child(content)
    }
}

fn notification_applies(session: &Session, notification: &Notification) -> bool {
    match notification.kind.as_str() {
        "connected" | "poke" => session.connected(),
        "disconnected" => true,
        "member_joined" | "member_left" => {
            session.connected() && notification.channel_id == session.channel_id
        }
        _ => false,
    }
}

fn resource_session_matches(workspace: &Workspace, session: &str) -> bool {
    if session.is_empty() {
        !workspace.connected()
    } else {
        workspace.connected() && workspace.session.id == session
    }
}

fn next_resource_state(current: ResourceState, state: &str) -> ResourceState {
    match state {
        "syncing" => ResourceState::Syncing,
        "ready" => ResourceState::Ready,
        "failed" => ResourceState::Failed,
        "refreshing" if current == ResourceState::Syncing => current,
        "refreshing" => ResourceState::Refreshing,
        _ => ResourceState::Idle,
    }
}

fn visible_text_channel<'a>(
    workspace: &'a Workspace,
    selected: &str,
) -> Option<&'a crate::model::Channel> {
    if !can_show_session_channels(workspace, selected) || workspace.session.channel_id.is_empty() {
        return None;
    }
    workspace
        .channels
        .iter()
        .find(|channel| channel.id == workspace.session.channel_id && channel.kind != "separator")
}

fn resource_needs_full_list(
    workspace: &Workspace,
    viewed_server: &str,
    selection: Option<&DetailSelection>,
) -> bool {
    if viewed_server == workspace.session.server_id {
        return true;
    }
    match selection {
        Some(DetailSelection::Channel(id)) => *id != workspace.session.channel_id,
        Some(DetailSelection::User(id)) => workspace
            .users
            .iter()
            .find(|u| &u.id == id)
            .is_none_or(|u| u.channel_id != workspace.session.channel_id),
        None => false,
    }
}

fn field(label: &'static str, input: impl IntoElement) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(div().text_xs().text_color(color(MUTED)).child(label))
        .child(input)
        .into_any_element()
}

fn server_role_label(role: &str) -> &'static str {
    match role {
        "guest" => "游客",
        "member" => "成员",
        "admin" => "管理员",
        "owner" => "所有者",
        _ => "未知角色",
    }
}

fn message_status_label(status: &str) -> &'static str {
    match status {
        "sending" => "发送中",
        "sent" => "已发送",
        "failed" => "发送失败",
        "unconfirmed" => "结果未知",
        _ => "",
    }
}
fn message_status_color(status: &str) -> Color {
    match status {
        "sent" => MINT,
        "failed" => RED,
        "unconfirmed" => AMBER,
        _ => MUTED,
    }
}

#[cfg(test)]
mod tests {
    use super::{DetailSelection, Workspace, visible_text_channel};

    #[test]
    fn read_only_requests_do_not_block_unrelated_actions() {
        use super::Pending;
        for request in [
            Pending::VoiceSnapshot,
            Pending::MicrophoneSnapshot,
            Pending::Devices,
            Pending::Capabilities,
            Pending::CoreInfo,
            Pending::Workspace("GetWorkspace"),
            Pending::Update("GetUpdateStatus"),
            Pending::ChatHistory("session".into(), "channel".into(), 1, 1),
        ] {
            assert!(!request.blocks(1));
        }
        for request in [
            Pending::Voice,
            Pending::MicrophoneTest,
            Pending::Workspace("SelectChannel"),
            Pending::SaveServer(1),
        ] {
            assert!(request.blocks(1));
        }
    }

    #[test]
    fn replies_cannot_cross_session_channel_or_monitor_lifetimes() {
        use super::{ReplyScope, Workspace};
        let mut workspace = Workspace::default();
        workspace.session.id = "session".into();
        workspace.session.channel_id = "channel".into();
        workspace.session.chat_epoch = 2;
        let session = ReplyScope::Session("session".into());
        let chat = ReplyScope::Chat("session".into(), "channel".into(), 2);
        assert!(session.accepts(&workspace, 0));
        assert!(chat.accepts(&workspace, 0));
        workspace.session.chat_epoch = 3;
        assert!(!chat.accepts(&workspace, 0));
        workspace.session.id = "new-session".into();
        assert!(!session.accepts(&workspace, 0));
        assert!(ReplyScope::Microphone("new-session".into(), 2).accepts(&workspace, 2));
        assert!(!ReplyScope::Microphone("new-session".into(), 1).accepts(&workspace, 2));
        assert!(!ReplyScope::Microphone("session".into(), 2).accepts(&workspace, 2));
    }
    #[test]
    fn message_datetime_includes_local_date_and_seconds() {
        let timezone = chrono::FixedOffset::east_opt(8 * 3600).unwrap();
        for (source, expected) in [
            ("2026-10-30T06:25:59Z", "2026-10-30 14:25:59"),
            ("2026-10-30T23:30:00-04:00", "2026-10-31 11:30:00"),
            ("2026-12-31T23:59:00Z", "2027-01-01 07:59:00"),
            ("2026-10-30T14:25:00.123456+08:00", "2026-10-30 14:25:00"),
        ] {
            assert_eq!(
                super::message_datetime(source, &timezone)
                    .map(|time| time.format("%Y-%m-%d %H:%M:%S").to_string()),
                Some(expected.to_string())
            );
        }
        let timezone = chrono::FixedOffset::west_opt(8 * 3600).unwrap();
        assert_eq!(
            super::message_datetime("2027-01-01T01:00:00Z", &timezone)
                .map(|time| time.format("%Y-%m-%d %H:%M:%S").to_string()),
            Some("2026-12-31 17:00:00".to_string())
        );
    }

    #[test]
    fn message_datetime_rejects_missing_or_invalid_timestamps() {
        for value in [
            "",
            "not a timestamp",
            "2026-99-30T14:25:00Z",
            "2026-10-30",
            "14:25",
        ] {
            assert!(super::message_datetime(value, &chrono::Utc).is_none());
        }
    }

    #[test]
    fn chat_dates_group_by_local_day_and_separate_unknown_timestamps() {
        let timezone = chrono::FixedOffset::east_opt(8 * 3600).unwrap();
        let messages: Vec<_> = [
            "2026-12-31T15:59:59Z",
            "2026-12-31T16:00:00Z",
            "2027-01-01T07:59:59+08:00",
            "invalid",
            "",
            "2027-01-01T08:00:00+08:00",
        ]
        .into_iter()
        .map(|created_at| crate::model::Message {
            created_at: created_at.into(),
            ..Default::default()
        })
        .collect();
        let boundaries: Vec<_> = (0..messages.len())
            .map(|index| super::chat_starts_day(&messages, index, &timezone))
            .collect();
        assert_eq!(boundaries, [true, true, false, true, false, true]);
    }

    #[test]
    fn history_date_heading_changes_preserve_the_visible_message_offset() {
        let message = |id: &str, created_at: &str| crate::model::Message {
            id: id.into(),
            created_at: created_at.into(),
            ..Default::default()
        };
        let old = vec![message("a", "2026-10-29T12:40:13Z")];
        let mut new = vec![message("earlier", "2026-10-29T12:00:00Z")];
        new.extend(old.clone());
        assert!(!super::same_chat_list_item(&old, 0, &new, 1));
        let list = gpui_kit::ListState::new(
            old.len(),
            gpui_kit::ListAlignment::Bottom,
            gpui_kit::px(80.),
        );
        list.scroll_to(gpui_kit::ListOffset {
            item_ix: 0,
            offset_in_item: gpui_kit::px(35.),
        });
        super::update_chat_list(&list, &old, &new, false);
        assert_eq!(list.logical_scroll_top().item_ix, 1);
        assert_eq!(list.logical_scroll_top().offset_in_item, gpui_kit::px(7.));

        // Removing the preceding message adds a heading to the anchor again.
        super::update_chat_list(&list, &new, &old, false);
        assert_eq!(list.logical_scroll_top().item_ix, 0);
        assert_eq!(list.logical_scroll_top().offset_in_item, gpui_kit::px(35.));

        list.scroll_to(gpui_kit::ListOffset {
            item_ix: 0,
            offset_in_item: gpui_kit::px(7.),
        });
        super::update_chat_list(&list, &old, &new, false);
        assert_eq!(list.logical_scroll_top().offset_in_item, gpui_kit::px(0.));

        // A preceding timestamp correction must invalidate the anchor's cached height.
        let mut corrected = new.clone();
        corrected[0].created_at = "2026-10-28T12:00:00Z".into();
        assert!(!super::same_chat_list_item(&new, 1, &corrected, 1));
        super::update_chat_list(&list, &new, &corrected, false);
        assert_eq!(list.logical_scroll_top().item_ix, 1);
        assert_eq!(
            list.logical_scroll_top().offset_in_item,
            gpui_kit::px(super::chat::CHAT_DATE_SEPARATOR_HEIGHT)
        );

        let mut earlier_day = vec![message("yesterday", "2026-10-28T12:00:00Z")];
        earlier_day.extend(old.clone());
        assert!(super::same_chat_list_item(&old, 0, &earlier_day, 1));
    }

    #[test]
    fn loading_notices_are_delayed_and_end_with_their_scope() {
        use super::{LOADING_NOTICE_DELAY, LoadingNotice, LoadingScope};
        let now = std::time::Instant::now();
        let scope = LoadingScope("session".into(), "A".into(), 1, 1);
        let mut notice = LoadingNotice::default();
        assert!(notice.update(Some(scope.clone()), now));
        assert!(!notice.visible(now + std::time::Duration::from_millis(299)));
        assert!(notice.visible(now + LOADING_NOTICE_DELAY));
        assert!(!notice.update(Some(scope.clone()), now + LOADING_NOTICE_DELAY));

        // Ready, failure, collapsing, deactivation and exit all remove the scope.
        assert!(notice.update(None, now + LOADING_NOTICE_DELAY));
        assert!(!notice.visible(now + std::time::Duration::from_secs(1)));
        assert!(notice.update(Some(scope), now + std::time::Duration::from_secs(1)));
        assert!(!notice.visible(now + std::time::Duration::from_secs(1)));
        let original = notice.pending.clone();
        let later = now + std::time::Duration::from_secs(2);
        for scope in [
            LoadingScope("session".into(), "B".into(), 2, 1),
            LoadingScope("session".into(), "A".into(), 3, 1),
            LoadingScope("session".into(), "A".into(), 3, 2),
            LoadingScope("new-session".into(), "A".into(), 3, 2),
        ] {
            assert!(notice.update(Some(scope), later));
            assert_ne!(notice.pending, original);
            assert!(!notice.visible(later));
        }
    }

    #[test]
    fn history_prepend_and_live_append_keep_the_visible_message_and_pixel_offset() {
        let message = |id: usize| crate::model::Message {
            id: format!("message-{id}"),
            ..Default::default()
        };
        let old: Vec<_> = (20..40).map(message).collect();
        let list = gpui_kit::ListState::new(
            old.len(),
            gpui_kit::ListAlignment::Bottom,
            gpui_kit::px(80.),
        );
        list.scroll_to(gpui_kit::ListOffset {
            item_ix: 3,
            offset_in_item: gpui_kit::px(7.),
        });
        let mut new: Vec<_> = (0..41).map(message).collect();
        super::update_chat_list(&list, &old, &new, false);
        assert_eq!(list.item_count(), 41);
        assert_eq!(list.logical_scroll_top().item_ix, 23);
        assert_eq!(list.logical_scroll_top().offset_in_item, gpui_kit::px(7.));
        let before = new.clone();
        new[23].status = "failed".into();
        new[23].error = "server rejected".into();
        super::update_chat_list(&list, &before, &new, false);
        assert_eq!(list.logical_scroll_top().item_ix, 23);
        assert_eq!(list.logical_scroll_top().offset_in_item, gpui_kit::px(7.));
        super::update_chat_list(&list, &new, &[], false);
        assert_eq!(list.item_count(), 0);
    }
    #[test]
    fn late_chat_failure_cannot_replace_reentered_channel_or_ready_state() {
        let mut workspace = Workspace::default();
        workspace.session.mode = "connected".into();
        workspace.session.id = "session".into();
        workspace.session.channel_id = "A".into();
        workspace.session.chat_state = "loading".into();
        workspace.session.chat_epoch = 1;
        assert!(super::chat_retry_is_current(&workspace, "session", "A", 1));
        workspace.session.channel_id = "B".into();
        workspace.session.chat_epoch = 2;
        assert!(!super::chat_retry_is_current(&workspace, "session", "A", 1));
        workspace.session.channel_id = "A".into();
        workspace.session.chat_epoch = 3;
        assert!(!super::chat_retry_is_current(&workspace, "session", "A", 1));
        assert!(super::chat_retry_is_current(&workspace, "session", "A", 3));
        workspace.session.chat_state = "ready".into();
        assert!(!super::chat_retry_is_current(&workspace, "session", "A", 3));
    }

    #[test]
    fn resource_refresh_is_silent_until_failure_and_scoped_to_session() {
        use super::{ResourceState, next_resource_state, resource_session_matches};
        assert!(!ResourceState::Ready.blocks());
        assert!(!next_resource_state(ResourceState::Ready, "refreshing").blocks());
        assert!(next_resource_state(ResourceState::Syncing, "refreshing").blocks());
        assert!(next_resource_state(ResourceState::Refreshing, "failed").blocks());
        assert!(next_resource_state(ResourceState::Failed, "syncing").blocks());
        assert!(!next_resource_state(ResourceState::Syncing, "ready").blocks());
        let mut workspace = Workspace::default();
        workspace.session.mode = "connected".into();
        workspace.session.id = "new".into();
        assert!(resource_session_matches(&workspace, "new"));
        assert!(!resource_session_matches(&workspace, "old"));
        assert!(!resource_session_matches(&workspace, ""));
        workspace.session.mode = "reconnecting".into();
        assert!(!resource_session_matches(&workspace, "new"));
    }
    #[test]
    fn silent_refresh_preserves_real_member_notifications_from_core() {
        let mut workspace = Workspace::default();
        workspace.session.mode = "connected".into();
        workspace.session.channel_id = "current".into();
        let mut notification = crate::model::Notification {
            kind: "connected".into(),
            channel_id: "current".into(),
            ..Default::default()
        };
        assert!(super::notification_applies(
            &workspace.session,
            &notification
        ));
        for kind in ["member_joined", "member_left"] {
            notification.kind = kind.into();
            assert!(super::notification_applies(
                &workspace.session,
                &notification
            ));
            notification.channel_id = "other".into();
            assert!(!super::notification_applies(
                &workspace.session,
                &notification
            ));
            notification.channel_id = "current".into();
        }
        workspace.session.mode = "offline".into();
        notification.kind = "connected".into();
        assert!(!super::notification_applies(
            &workspace.session,
            &notification
        ));
        notification.kind = "disconnected".into();
        assert!(super::notification_applies(
            &workspace.session,
            &notification
        ));
    }

    #[test]
    fn viewed_server_and_details_determine_resource_scope() {
        let mut workspace = Workspace::default();
        workspace.session.server_id = "live".into();
        workspace.session.channel_id = "1".into();
        assert!(super::resource_needs_full_list(&workspace, "live", None));
        assert!(!super::resource_needs_full_list(&workspace, "other", None));
        assert!(!super::resource_needs_full_list(
            &workspace,
            "other",
            Some(&DetailSelection::Channel("1".into()))
        ));
        assert!(super::resource_needs_full_list(
            &workspace,
            "other",
            Some(&DetailSelection::Channel("2".into()))
        ));
    }
    #[test]
    fn composer_resize_preserves_space_for_chat_and_voicebar() {
        assert_eq!(super::composer_height(20., 600.), 160.);
        assert_eq!(super::composer_height(800., 600.), 330.);
        assert_eq!(super::composer_height(800., 1200.), 480.);
        assert_eq!(super::composer_height(210., 600.), 210.);
    }

    #[test]
    fn channel_text_requires_joined_channel_in_viewed_server() {
        let mut workspace = Workspace::default();
        workspace.session.server_id = "a".into();
        workspace.session.channel_id = "room".into();
        workspace.channels.push(crate::model::Channel {
            id: "room".into(),
            ..Default::default()
        });
        for mode in ["offline", "connecting", "failed", "reconnecting"] {
            workspace.session.mode = mode.into();
            assert!(visible_text_channel(&workspace, "a").is_none());
        }
        workspace.session.mode = "connected".into();
        assert!(visible_text_channel(&workspace, "a").is_some());
        assert!(visible_text_channel(&workspace, "b").is_none());
        workspace.session.switching_channel_id = "next".into();
        assert!(visible_text_channel(&workspace, "a").is_some());
        workspace.session.channel_id = "missing".into();
        assert!(visible_text_channel(&workspace, "a").is_none());
        workspace.session.channel_id.clear();
        assert!(visible_text_channel(&workspace, "a").is_none());
        workspace.session.channel_id = "room".into();
        workspace.channels[0].kind = "separator".into();
        assert!(visible_text_channel(&workspace, "a").is_none());
        workspace.channels[0].kind.clear();
        workspace.session.mode = "preview".into();
        assert!(visible_text_channel(&workspace, "__preview__").is_some());
    }
}
