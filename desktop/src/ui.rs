mod chat;
mod details;
mod events;
mod lifecycle;
mod modals;
mod settings;
mod sidebar;
mod state;
pub(crate) mod voicebar;

use self::chat::{SubmittedDraft, chat_retry_is_current, composer_height};
#[cfg(test)]
use self::chat::{chat_starts_day, message_datetime, same_chat_list_item, update_chat_list};
use self::details::{
    DetailChange, DetailSelection, UserPlaybackAction, UserPlaybackTarget, can_moderate_user,
    can_poke_user, detail_selection_change, native_detail_value, playback_from_db, playback_label,
};
use self::events::frame_trace;
use self::modals::{Modal, delete_modal_matches};
use self::sidebar::{ChannelDrag, PanelDrag, SidePanel, can_move_user};
use self::state::*;
use self::voicebar::{
    DeviceMenu, VoiceIcon, can_prepare_voice_preferences, user_is_speaking, voice_config,
    voice_state_current,
};
use crate::{
    components::{self, speaking_indicator},
    core::{CoreClient, Incoming},
    model::{AudioDevice, Capabilities, ServerProfile, User, VoiceState, Workspace},
    preferences::{Preferences, ThemePreference},
    presentation::{self, ResourceState, ServerPage, can_show_session_channels},
    theme::{self, Color, color},
};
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
    audio,
    build_info::BuildInfo,
    core::{ChannelSettings, Command, Moderation, Reply},
    resources::Interest,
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
    network_quality: Option<resona_client::model::NetworkQuality>,
    microphone_test: VoiceState,
    microphone_revision: u64,
    capabilities: Capabilities,
    devices: Vec<AudioDevice>,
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
    core_info: Option<BuildInfo>,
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
                let _ = core.request(Command::Shutdown);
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
            network_quality: None,
            microphone_test: VoiceState::default(),
            microphone_revision: 0,
            capabilities: Capabilities::default(),
            devices: Vec::new(),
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

#[cfg(test)]
mod tests {
    use super::{DetailSelection, Workspace, visible_text_channel};
    use super::{UpdateAction, WorkspaceAction};

    #[test]
    fn read_only_requests_do_not_block_unrelated_actions() {
        use super::Pending;
        for request in [
            Pending::VoiceSnapshot,
            Pending::MicrophoneSnapshot,
            Pending::Devices,
            Pending::Capabilities,
            Pending::CoreInfo,
            Pending::Workspace(WorkspaceAction::GetWorkspace),
            Pending::Update(UpdateAction::GetUpdateStatus),
            Pending::ChatHistory("session".into(), "channel".into(), 1, 1),
        ] {
            assert!(!request.blocks(1));
        }
        for request in [
            Pending::Voice,
            Pending::MicrophoneTest,
            Pending::Workspace(WorkspaceAction::SelectChannel),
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
        workspace.session.mode = "preview".into();
        assert!(visible_text_channel(&workspace, "__preview__").is_some());
    }
}
