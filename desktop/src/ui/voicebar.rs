use super::details::step_playback_volume;
use super::*;
use gpui_kit::App;

#[derive(Clone, Copy)]
pub(super) enum VoiceIcon {
    Smile,
    Volume,
    Mic,
    MicOff,
    Headphones,
    HeadphonesOff,
}

impl IconNamed for VoiceIcon {
    fn path(self) -> SharedString {
        match self {
            Self::Smile => "smile.svg",
            Self::Volume => "volume-2.svg",
            Self::Mic => "mic.svg",
            Self::MicOff => "mic-off.svg",
            Self::Headphones => "headphones.svg",
            Self::HeadphonesOff => "headphones-off.svg",
        }
        .into()
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum DeviceMenu {
    Input,
    Output,
}

pub(crate) fn network_indicator(
    id: &'static str,
    level: presentation::NetworkLevel,
    detail: impl Fn(&App) -> String + 'static,
) -> impl IntoElement {
    let (label, accent) = level.style();
    div()
        .id(id)
        .w(rems(54. / 14.))
        .flex_none()
        .flex()
        .items_center()
        .gap_1()
        .whitespace_nowrap()
        .text_xs()
        .text_color(color(Color::Text))
        .child(
            div()
                .size(px(6.))
                .flex_none()
                .rounded_full()
                .bg(color(accent)),
        )
        .child(label)
        .tooltip(move |window, cx| Tooltip::new(detail(cx)).build(window, cx))
}

impl ResonaApp {
    pub(super) fn current_network_quality(&self) -> Option<&resona_client::model::NetworkQuality> {
        self.network_quality.as_ref().filter(|q| {
            self.workspace.connected() && !self.closing && q.session_id == self.workspace.session.id
        })
    }
    pub(super) fn flush_queued_voice(&mut self, cx: &mut Context<Self>) {
        if self.closing
            || self.voice.busy
            || !self.workspace.session.switching_channel_id.is_empty()
            || self
                .pending_actions()
                .any(|p| matches!(p, Pending::Voice | Pending::OutputGain(_)))
        {
            return;
        }
        self.voice_target = None;
        if let Some(mut next) = self.queued_voice.take() {
            next.input_gain = self.preferences.input_gain.min(200);
            next.volume = self.preferences.playback_volume.min(794);
            if self.workspace.connected() {
                self.configure_voice(|v| *v = next, cx);
            }
        }
    }

    pub(super) fn apply_voice_reply(&mut self, reply: Reply) -> bool {
        match reply.into_voice() {
            Ok(voice) => self.apply_voice_snapshot(voice),
            Err(error) => {
                self.error = format!("核心语音状态格式无效：{error}");
                true
            }
        }
    }

    pub(super) fn apply_voice_snapshot(&mut self, voice: VoiceState) -> bool {
        if !voice_state_current(&voice, &self.voice) {
            return false;
        }
        let mut repaint = replace_voice_state(&mut self.voice, voice, false);
        let voice = &self.voice;
        if !voice.enabled || voice.muted || voice.activation_mode != "ptt" {
            repaint |= self.ptt_pressed;
            self.ptt_pressed = false;
        }
        if !voice.enabled {
            repaint |= self.device_menu.is_some();
            self.device_menu = None;
        }
        repaint
    }

    pub(super) fn apply_microphone_snapshot(&mut self, value: VoiceState, active: bool) -> bool {
        voice_state_current(&value, &self.microphone_test)
            && replace_voice_state(
                &mut self.microphone_test,
                value,
                microphone_level_visible(self.modal.as_ref(), active),
            )
    }

    pub(super) fn set_push_to_talk(&mut self, pressed: bool, cx: &mut Context<Self>) {
        let pressed = pressed
            && !self.microphone_test.enabled
            && !self.microphone_test.busy
            && ptt_can_send(&self.workspace, &self.voice, self.closing)
            && !self.speaking_transition_pending();
        if self.ptt_pressed == pressed {
            return;
        }
        self.ptt_pressed = pressed;
        self.request(Command::SetPushToTalk { pressed }, Pending::PushToTalk);
        cx.notify();
    }

    pub(super) fn handle_ptt_key(&mut self, pressed: bool, cx: &mut Context<Self>) {
        if self.ptt_key_down == pressed {
            return;
        }
        self.ptt_key_down = pressed;
        self.set_push_to_talk(pressed, cx);
    }

    pub(super) fn speaking_transition_pending(&self) -> bool {
        if self.settings_apply.is_some() {
            return true;
        }
        self.pending_actions()
            .filter(|pending| pending.blocks(self.connect_revision))
            .any(|pending| match pending {
                Pending::Voice
                | Pending::VoicePreferences { .. }
                | Pending::Credential(_, _)
                | Pending::Connect(_, _, _) => true,
                Pending::Workspace(method) => matches!(
                    *method,
                    WorkspaceAction::SelectChannel
                        | WorkspaceAction::DisconnectServer
                        | WorkspaceAction::Preview
                ),
                _ => false,
            })
    }

    pub(super) fn store_voice_preferences(&mut self, connect: Option<String>) {
        if !can_prepare_voice_preferences(&self.workspace.session.mode) || self.closing {
            return;
        }
        let mut config = VoiceState::default();
        self.apply_audio_preferences(&mut config);
        self.request(
            Command::SetVoicePreferences(voice_config(&config)),
            Pending::VoicePreferences {
                connect,
                session: self.workspace.session.id.clone(),
                revision: self.connect_revision,
            },
        );
    }

    pub(super) fn configure_voice(
        &mut self,
        change: impl FnOnce(&mut VoiceState),
        cx: &mut Context<Self>,
    ) {
        let mut next = self
            .queued_voice
            .as_ref()
            .or(self.voice_target.as_ref())
            .unwrap_or(&self.voice)
            .clone();
        self.apply_audio_preferences(&mut next);
        change(&mut next);
        if self.preferences.input_device_id != next.input_device_id
            || self.preferences.output_device_id != next.output_device_id
        {
            self.preferences.input_device_id = next.input_device_id.clone();
            self.preferences.output_device_id = next.output_device_id.clone();
            self.save_preferences(cx);
        }
        let stopping = !next.enabled;
        if stopping {
            self._audio_update = None;
            self.audio_settings_pending = false;
        }
        let request_pending = self
            .pending_actions()
            .any(|pending| matches!(pending, Pending::Voice | Pending::OutputGain(_)));
        if (self.voice.busy || request_pending) && !stopping {
            self.queued_voice = Some(next);
            cx.notify();
            return;
        }
        self.queued_voice = None;
        if !self.workspace.connected() {
            self.store_voice_preferences(None);
            cx.notify();
            return;
        }
        if next.muted || !next.enabled || next.activation_mode != self.voice.activation_mode {
            self.set_push_to_talk(false, cx);
        }
        if next.deafened && !self.voice.deafened {
            self.request(Command::StopNotifications, Pending::Notification);
        }
        self.voice_target = Some(next.clone());
        self.request(Command::ConfigureVoice(voice_config(&next)), Pending::Voice);
        cx.notify();
    }

    fn change_global_gain(&mut self, step: Option<i16>, cx: &mut Context<Self>) {
        if self.closing
            || self.voice.busy
            || self.microphone_test.enabled
            || self.microphone_test.busy
            || self.audio_settings_pending
            || self.queued_voice.is_some()
            || self.pending_actions().any(|p| {
                matches!(
                    p,
                    Pending::Voice | Pending::VoicePreferences { .. } | Pending::OutputGain(_)
                )
            })
        {
            return;
        }
        let current = if self.workspace.connected() {
            self.voice.volume
        } else {
            self.preferences.playback_volume
        };
        let volume = step.map_or(200, |step| step_playback_volume(current, step));
        self.request(
            Command::SetOutputGain {
                session: self.workspace.session.id.clone(),
                volume,
            },
            Pending::OutputGain(self.workspace.session.id.clone()),
        );
        cx.notify();
    }

    pub(super) fn global_gain_busy(&self) -> bool {
        self.settings_apply.is_some()
            || self.closing
            || self.voice.busy
            || self.microphone_test.enabled
            || self.microphone_test.busy
            || self.audio_settings_pending
            || self.queued_voice.is_some()
            || self.pending_actions().any(|p| {
                matches!(
                    p,
                    Pending::Voice | Pending::VoicePreferences { .. } | Pending::OutputGain(_)
                )
            })
    }

    pub(super) fn render_voicebar(&self, view: &Entity<Self>) -> AnyElement {
        let connected = self.workspace.connected();
        let disabled = !connected
            || self.voice.busy
            || self.closing
            || self.microphone_test.enabled
            || self.microphone_test.busy
            || self.speaking_transition_pending()
            || !self.capabilities.voice;
        let mic_muted = !self.voice.enabled || !self.voice.active || self.voice.muted;
        let output_muted = !self.voice.enabled || !self.voice.active || self.voice.deafened;
        let target = self
            .queued_voice
            .as_ref()
            .or(self.voice_target.as_ref())
            .unwrap_or(&self.voice);
        let label = if self.microphone_test.enabled || self.microphone_test.busy {
            "麦克风试听中"
        } else if !self.voice.error.is_empty() {
            &self.voice.error
        } else if !connected {
            &self.session_label()
        } else if self.voice.busy {
            "正在更新语音"
        } else if !self.voice.enabled {
            "语音未就绪"
        } else if self.voice.deafened && self.voice.muted {
            "麦克风与收听已关闭"
        } else if self.voice.deafened {
            "收听已关闭，麦克风仍可发言"
        } else if self.voice.muted {
            "麦克风已静音"
        } else if self.voice.activation_mode == "ptt" && !self.ptt_pressed {
            "等待按键发言"
        } else if self.voice.activation_mode == "vad" {
            "语音检测已开启"
        } else {
            "麦克风已开启"
        };
        let local_user = self.workspace.users.iter().find(|u| u.is_self);
        let local_speaking = local_user.is_some_and(|user| {
            user_is_speaking(
                &self.workspace,
                &self.voice,
                self.closing || self.speaking_transition_pending(),
                user,
            )
        });
        let nickname = local_user
            .map(|u| u.nickname.clone())
            .unwrap_or_else(|| "Resona".into());
        let mode = self.workspace.session.mode.as_str();
        let preview = mode == "preview";
        let method = if preview {
            WorkspaceAction::Preview
        } else {
            WorkspaceAction::DisconnectServer
        };
        div()
            .h(px(72.))
            .w_full()
            .flex_shrink_0()
            .px_5()
            .flex()
            .items_center()
            .gap_3()
            .bg(color(Color::Toolbar))
            .border_t_1()
            .border_color(color(Color::GlassBorder))
            .child(
                div()
                    .size(px(32.))
                    .rounded(px(6.))
                    .bg(color(Color::AvatarAccent))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .child(nickname.chars().next().unwrap_or('R').to_string()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .when_some(local_user, |row, user| {
                                row.child(speaking_indicator(
                                    user,
                                    &self.voice,
                                    local_speaking,
                                    "voicebar",
                                ))
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(color(if local_speaking { TEXT } else { MUTED }))
                                    .truncate()
                                    .child(nickname),
                            ),
                    )
                    .child(
                        div()
                            .text_size(rems(11. / 14.))
                            .text_color(color(if self.voice.error.is_empty() {
                                MUTED
                            } else {
                                RED
                            }))
                            .truncate()
                            .child(label.to_owned()),
                    ),
            )
            .child(
                Button::new("mute")
                    .icon(if mic_muted {
                        VoiceIcon::MicOff
                    } else {
                        VoiceIcon::Mic
                    })
                    .selected(mic_muted)
                    .tooltip(if mic_muted {
                        "开启麦克风"
                    } else {
                        "将麦克风静音"
                    })
                    .disabled(disabled)
                    .on_click({
                        let entity = view.clone();
                        move |_, _, cx| {
                            entity.update(cx, |this, cx| {
                                this.configure_voice(
                                    |v| {
                                        v.muted = v.enabled && v.active && !v.muted;
                                        v.enabled = true;
                                    },
                                    cx,
                                );
                            });
                        }
                    }),
            )
            .child(
                Button::new("deafen")
                    .icon(if output_muted {
                        VoiceIcon::HeadphonesOff
                    } else {
                        VoiceIcon::Headphones
                    })
                    .selected(output_muted)
                    .tooltip(if output_muted {
                        "恢复收听"
                    } else {
                        "停止收听"
                    })
                    .disabled(disabled)
                    .on_click({
                        let entity = view.clone();
                        move |_, _, cx| {
                            entity.update(cx, |this, cx| {
                                this.configure_voice(
                                    |v| {
                                        v.deafened = v.enabled && v.active && !v.deafened;
                                        v.enabled = true;
                                    },
                                    cx,
                                );
                            });
                        }
                    }),
            )
            .child(div().w(px(1.)).h(px(22.)).bg(color(LINE)))
            .child(
                Button::new("volume-down")
                    .icon(IconName::Minus)
                    .ghost()
                    .tooltip("全局收听增益降低 1 dB")
                    .disabled(!connected || !self.voice.enabled || self.global_gain_busy())
                    .on_click({
                        let entity = view.clone();
                        move |_, _, cx| {
                            entity.update(cx, |this, cx| this.change_global_gain(Some(-1), cx));
                        }
                    }),
            )
            .child(
                div()
                    .w(px(64.))
                    .text_center()
                    .text_xs()
                    .text_color(color(MUTED))
                    .child(playback_label(if connected {
                        target.volume
                    } else {
                        self.preferences.playback_volume
                    })),
            )
            .child(
                Button::new("volume-up")
                    .icon(IconName::Plus)
                    .ghost()
                    .tooltip("全局收听增益提高 1 dB")
                    .disabled(!connected || !self.voice.enabled || self.global_gain_busy())
                    .on_click({
                        let entity = view.clone();
                        move |_, _, cx| {
                            entity.update(cx, |this, cx| this.change_global_gain(Some(1), cx));
                        }
                    }),
            )
            .when(connected && !self.closing, |bar| {
                let view = view.downgrade();
                bar.child(network_indicator(
                    "voice-network",
                    presentation::network_level(self.current_network_quality()),
                    move |cx| {
                        let view = view.upgrade();
                        presentation::network_tooltip(
                            view.as_ref()
                                .and_then(|v| v.read(cx).current_network_quality()),
                        )
                    },
                ))
            })
            .child(
                Button::new("audio-settings")
                    .icon(IconName::Settings2)
                    .ghost()
                    .tooltip("设备与声音设置")
                    .on_click({
                        let entity = view.clone();
                        move |_, _, cx| {
                            entity.update(cx, |this, cx| {
                                this.device_menu = None;
                                this.modal = Some(Modal::Devices);
                                cx.notify();
                            });
                        }
                    }),
            )
            .when(
                matches!(
                    mode,
                    "connecting" | "reconnecting" | "connected" | "disconnecting" | "preview"
                ) && (self.selected_server != self.workspace.session.server_id
                    || self.server_page() == ServerPage::Channels),
                |bar| {
                    bar.child(
                        Button::new("disconnect")
                            .label(if mode == "connecting" {
                                "取消连接"
                            } else if mode == "reconnecting" {
                                "取消重连"
                            } else if mode == "preview" {
                                "退出预览"
                            } else {
                                "断开"
                            })
                            .ghost()
                            .on_click({
                                let entity = view.clone();
                                move |_, _, cx| {
                                    entity.update(cx, |this, cx| {
                                        this.request(
                                            if preview {
                                                Command::LeavePreview
                                            } else {
                                                Command::DisconnectServer
                                            },
                                            Pending::Workspace(method),
                                        );
                                        cx.notify();
                                    });
                                }
                            }),
                    )
                },
            )
            .into_any_element()
    }
    pub(super) fn render_device_picker(
        &self,
        label: &'static str,
        menu: DeviceMenu,
        view: &Entity<Self>,
    ) -> AnyElement {
        let id = if menu == DeviceMenu::Input {
            &self.editing_preferences().input_device_id
        } else {
            &self.editing_preferences().output_device_id
        };
        let kind = if menu == DeviceMenu::Input {
            "input"
        } else {
            "output"
        };
        let name = if id.is_empty() {
            "系统默认".into()
        } else {
            self.devices
                .iter()
                .find(|d| d.kind == kind && d.id == *id)
                .map(|d| d.name.clone())
                .unwrap_or_else(|| "设备不可用".into())
        };
        let entity = view.clone();
        let bounds_entity = view.clone();
        div()
            .relative()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_size(rems(9. / 14.))
                    .text_color(color(MUTED))
                    .child(label),
            )
            .child(
                gpui_kit::canvas(
                    move |bounds, _, cx| {
                        bounds_entity.update(cx, |this, _| {
                            this.device_trigger_bounds
                                [if menu == DeviceMenu::Input { 0 } else { 1 }] = Some(bounds);
                        });
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(
                Button::new(if menu == DeviceMenu::Input {
                    "input-device"
                } else {
                    "output-device"
                })
                .label(name)
                .dropdown_caret(true)
                .disabled(
                    !self.capabilities.voice
                        || self.settings_apply.is_some()
                        || self.voice.busy
                        || matches!(
                            self.workspace.session.mode.as_str(),
                            "connecting" | "reconnecting" | "disconnecting"
                        )
                        || self.microphone_test.enabled
                        || self.microphone_test.busy,
                )
                .on_click(move |_, _, cx| {
                    entity.update(cx, |this, cx| {
                        let opening = this.device_menu != Some(menu);
                        this.device_menu = if opening { Some(menu) } else { None };
                        if opening {
                            this.request(Command::GetAudioDevices, Pending::Devices);
                        }
                        cx.notify();
                    });
                }),
            )
            .into_any_element()
    }

    pub(super) fn dismiss_device_menu(
        &mut self,
        position: gpui_kit::Point<gpui_kit::Pixels>,
        cx: &mut Context<Self>,
    ) {
        if self
            .device_trigger_bounds
            .iter()
            .flatten()
            .any(|bounds| bounds.contains(&position))
        {
            return;
        }
        self.device_menu = None;
        cx.notify();
    }
}

pub(super) fn voice_config(voice: &VoiceState) -> audio::Config {
    voice.into()
}

pub(super) fn voice_state_current(next: &VoiceState, current: &VoiceState) -> bool {
    (next.generation, next.operation) >= (current.generation, current.operation)
}

fn microphone_level_visible(modal: Option<&Modal>, active: bool) -> bool {
    active && matches!(modal, Some(Modal::Devices))
}

fn replace_voice_state(current: &mut VoiceState, next: VoiceState, level_visible: bool) -> bool {
    let mut previous = std::mem::replace(current, next);
    let level_changed = previous.input_level_db != current.input_level_db;
    previous.input_level_db = current.input_level_db;
    previous != *current || (level_visible && level_changed)
}

pub(super) fn can_prepare_voice_preferences(mode: &str) -> bool {
    matches!(mode, "" | "offline" | "failed" | "preview")
}

fn ptt_can_send(workspace: &Workspace, voice: &VoiceState, closing: bool) -> bool {
    !closing
        && workspace.connected()
        && workspace.session.switching_channel_id.is_empty()
        && voice.enabled
        && voice.active
        && !voice.muted
        && !voice.busy
        && voice.activation_mode == "ptt"
}

pub(super) fn user_is_speaking(
    workspace: &Workspace,
    voice: &VoiceState,
    transition_pending: bool,
    user: &User,
) -> bool {
    if !workspace.connected()
        || workspace.session.channel_id.is_empty()
        || !workspace.session.switching_channel_id.is_empty()
        || user.channel_id != workspace.session.channel_id
        || transition_pending
        || voice.busy
        || !voice.enabled
        || !voice.active
    {
        return false;
    }

    if user.is_self {
        !voice.muted && voice.local_speaking
    } else {
        !voice.deafened
            && !user.id.is_empty()
            && !user.playback_muted
            && !(user.voice_state_known && user.input_muted)
            && voice
                .speaking_client_ids
                .iter()
                .any(|client_id| client_id == &user.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_meter_updates_are_stored_without_repainting() {
        use super::Modal;

        let mut current = VoiceState::default();
        let next = VoiceState {
            input_level_db: -12,
            ..current.clone()
        };
        assert!(!super::replace_voice_state(&mut current, next, false));
        assert_eq!(current.input_level_db, -12);
        assert!(!super::microphone_level_visible(None, true));
        assert!(!super::microphone_level_visible(Some(&Modal::Audio), true));
        assert!(!super::microphone_level_visible(
            Some(&Modal::Devices),
            false
        ));
        assert!(super::microphone_level_visible(Some(&Modal::Devices), true));
    }

    #[test]
    fn visible_meter_repaints_the_final_sample_without_waiting_for_another_event() {
        let mut current = VoiceState::default();
        for level in [-12, -30, -60] {
            let next = VoiceState {
                input_level_db: level,
                ..current.clone()
            };
            assert!(super::replace_voice_state(&mut current, next, true));
            assert_eq!(current.input_level_db, level);
        }
        let unchanged = current.clone();
        assert!(!super::replace_voice_state(&mut current, unchanged, true));
    }

    #[test]
    fn repaint_comparison_uses_accepted_model_fields() {
        use serde_json::json;
        let mut current = VoiceState::default();
        for (payload, changed) in [
            (json!({"muted": false}), true),
            (json!({"muted": false, "counters": {"sent": 2}}), false),
            (json!({"muted": false, "busy": true}), true),
            (
                json!({"muted": false, "busy": true, "error": "device failed"}),
                true,
            ),
            (json!({"muted": false, "speakingClientIDs": ["1"]}), true),
            (
                json!({"muted": false, "generation": 1, "operation": 2}),
                true,
            ),
        ] {
            let next: VoiceState = serde_json::from_value(payload).unwrap();
            assert_eq!(
                super::replace_voice_state(&mut current, next, false),
                changed
            );
            let repeated = current.clone();
            assert!(!super::replace_voice_state(&mut current, repeated, false));
        }
    }

    #[test]
    fn offline_preferences_cannot_race_a_live_session_transition() {
        for mode in ["", "offline", "failed", "preview"] {
            assert!(can_prepare_voice_preferences(mode));
        }
        for mode in ["connecting", "connected", "disconnecting"] {
            assert!(!can_prepare_voice_preferences(mode));
        }
    }

    #[test]
    fn push_to_talk_requires_explicit_active_unmuted_session() {
        let (mut workspace, mut voice, _, _) = speaking_context();
        voice.activation_mode = "ptt".into();
        assert!(ptt_can_send(&workspace, &voice, false));
        assert!(!ptt_can_send(&workspace, &voice, true));
        for unavailable in [
            VoiceState {
                muted: true,
                ..voice.clone()
            },
            VoiceState {
                enabled: false,
                ..voice.clone()
            },
            VoiceState {
                active: false,
                ..voice.clone()
            },
            VoiceState {
                busy: true,
                ..voice.clone()
            },
            VoiceState {
                activation_mode: "continuous".into(),
                ..voice.clone()
            },
        ] {
            assert!(!ptt_can_send(&workspace, &unavailable, false));
        }
        workspace.session.switching_channel_id = "new-channel".into();
        assert!(!ptt_can_send(&workspace, &voice, false));
        workspace.session.switching_channel_id.clear();
        workspace.session.mode = "offline".into();
        assert!(!ptt_can_send(&workspace, &voice, false));
    }

    #[test]
    fn audio_control_contract_keeps_privacy_and_processing_fields() {
        let voice = VoiceState {
            activation_mode: "vad".into(),
            vad_threshold_db: -32,
            processing: {
                let mut p = crate::model::ProcessingConfig::default();
                p.preprocess[0].backend = "speex".into();
                p.preprocess[0].params.residual = true;
                p.preprocess[1].backend = "speex".into();
                p.preprocess[1].params.level = 3;
                p.postprocess[0].backend = "speex".into();
                p
            },
            ducking: true,
            ..VoiceState::default()
        };
        let config = voice_config(&voice);
        let params = serde_json::to_value(config).unwrap();
        assert_eq!(params["muted"], true);
        assert_eq!(params["enabled"], false);
        assert_eq!(params["vadThresholdDB"], -32);
        assert_eq!(params["activationMode"], "vad");
        assert_eq!(params["processing"]["preprocess"][1]["params"]["level"], 3);
        assert_eq!(
            params["processing"]["preprocess"][0]["params"]["residual"],
            true
        );
        assert_eq!(params["ducking"], true);
        assert_eq!(params["processing"]["postprocess"][0]["backend"], "speex");
        let echoed: VoiceState = serde_json::from_value(params).unwrap();
        assert_eq!(echoed.processing.postprocess[0].backend, "speex");
    }

    fn speaking_context() -> (Workspace, VoiceState, User, User) {
        let mut workspace = Workspace::default();
        workspace.session.mode = "connected".into();
        workspace.session.channel_id = "channel-1".into();

        let voice = VoiceState {
            enabled: true,
            muted: false,
            active: true,
            speaking_client_ids: vec!["remote-1".into()],
            ..VoiceState::default()
        };
        let local = User {
            id: "self-1".into(),
            nickname: "Local".into(),
            channel_id: "channel-1".into(),
            is_self: true,
            ..User::default()
        };
        let remote = User {
            id: "remote-1".into(),
            nickname: "Remote".into(),
            channel_id: "channel-1".into(),
            is_self: false,
            ..User::default()
        };
        (workspace, voice, local, remote)
    }

    #[test]
    fn speaking_state_uses_local_and_remote_sources() {
        let (workspace, mut voice, local, remote) = speaking_context();

        assert!(user_is_speaking(&workspace, &voice, false, &remote));
        assert!(!user_is_speaking(&workspace, &voice, false, &local));

        voice.local_speaking = true;
        assert!(user_is_speaking(&workspace, &voice, false, &local));
        voice.muted = true;
        assert!(!user_is_speaking(&workspace, &voice, false, &local));
    }

    #[test]
    fn muted_members_do_not_keep_stale_activity_highlights() {
        let (workspace, voice, _, mut remote) = speaking_context();

        remote.playback_muted = true;
        assert!(!user_is_speaking(&workspace, &voice, false, &remote));
        remote.playback_muted = false;
        assert!(user_is_speaking(&workspace, &voice, false, &remote));

        // Remote flags are authoritative only after the server supplied them.
        remote.input_muted = true;
        assert!(user_is_speaking(&workspace, &voice, false, &remote));
        remote.voice_state_known = true;
        assert!(!user_is_speaking(&workspace, &voice, false, &remote));
        remote.input_muted = false;
        remote.output_muted = true;
        assert!(user_is_speaking(&workspace, &voice, false, &remote));
        remote.output_muted = false;
        assert!(user_is_speaking(&workspace, &voice, false, &remote));
    }

    #[test]
    fn paused_listening_preserves_local_speaking_and_push_to_talk() {
        let (workspace, mut voice, local, remote) = speaking_context();
        voice.local_speaking = true;
        voice.deafened = true;
        voice.activation_mode = "ptt".into();
        assert!(ptt_can_send(&workspace, &voice, false));
        assert!(user_is_speaking(&workspace, &voice, false, &local));
        assert!(!user_is_speaking(&workspace, &voice, false, &remote));
        voice.muted = true;
        assert!(!ptt_can_send(&workspace, &voice, false));
        assert!(!user_is_speaking(&workspace, &voice, false, &local));
    }

    #[test]
    fn speaking_state_dims_during_inactive_or_transitional_states() {
        let (mut workspace, mut voice, _local, mut remote) = speaking_context();

        assert!(user_is_speaking(&workspace, &voice, false, &remote));
        assert!(!user_is_speaking(&workspace, &voice, true, &remote));

        voice.busy = true;
        assert!(!user_is_speaking(&workspace, &voice, false, &remote));
        voice.busy = false;
        voice.deafened = true;
        assert!(!user_is_speaking(&workspace, &voice, false, &remote));
        voice.deafened = false;
        voice.enabled = false;
        assert!(!user_is_speaking(&workspace, &voice, false, &remote));
        voice.enabled = true;
        voice.active = false;
        assert!(!user_is_speaking(&workspace, &voice, false, &remote));
        voice.active = true;

        workspace.session.switching_channel_id = "channel-2".into();
        assert!(!user_is_speaking(&workspace, &voice, false, &remote));
        workspace.session.switching_channel_id.clear();
        remote.channel_id = "channel-2".into();
        assert!(!user_is_speaking(&workspace, &voice, false, &remote));
        remote.channel_id = "channel-1".into();
        workspace.session.mode = "offline".into();
        assert!(!user_is_speaking(&workspace, &voice, false, &remote));
    }
}
