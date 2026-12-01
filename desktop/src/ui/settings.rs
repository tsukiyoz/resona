use super::{modals::modal_title, *};
use gpui_kit::component::checkbox::Checkbox;

impl ResonaApp {
    pub(super) fn init_settings_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.as_ref().is_some_and(Modal::is_settings) && self.settings_draft.is_none() {
            self.settings_draft = Some(self.preferences.clone());
            self.settings_baseline = self.settings_draft.clone();
            self.settings_notice.clear();
            let shortcut = self.preferences.push_to_talk_shortcut.clone();
            self.shortcut_input
                .update(cx, |input, cx| input.set_value(shortcut, window, cx));
        }
    }

    pub(super) fn apply_audio_preferences(&self, voice: &mut VoiceState) {
        apply_preferences(&self.preferences, voice);
    }

    pub(super) fn editing_preferences(&self) -> &Preferences {
        self.settings_draft.as_ref().unwrap_or(&self.preferences)
    }

    pub(super) fn settings_dirty(&self) -> bool {
        self.settings_draft != self.settings_baseline
    }

    pub(super) fn finish_settings_apply(&mut self, cx: &mut Context<Self>) {
        let Some((desired, session, ready)) = self.settings_apply.as_ref() else {
            return;
        };
        if *session != self.workspace.session.id
            || self.core.is_none()
            || matches!(
                self.workspace.session.mode.as_str(),
                "connecting" | "reconnecting" | "disconnecting"
            )
        {
            self.settings_apply = None;
            self.settings_notice = "连接已变化，请重新应用设置".into();
            return;
        }
        if !ready || self.voice.busy {
            return;
        }
        let Some((generation, operation)) = self.settings_operation else {
            return;
        };
        if self.voice.generation != generation || self.voice.operation != operation {
            self.settings_apply = None;
            self.settings_notice = "语音配置已被其他操作替代，请重新应用".into();
            return;
        }
        if !self.voice.error.is_empty() {
            self.settings_notice = format!("未应用：{}", self.voice.error);
            self.settings_apply = None;
            return;
        }
        if !voice_operation_applied(&self.voice, generation, operation) {
            self.settings_notice = "等待核心确认应用".into();
            return;
        }
        let mut expected = self.voice.clone();
        apply_preferences(desired, &mut expected);
        if voice_config(&expected) != voice_config(&self.voice) {
            self.settings_apply = None;
            self.settings_notice = "设备配置未完整应用，请检查设备后重试".into();
            return;
        }
        let mut next = desired.clone();
        next.server_sidebar_collapsed = self.preferences.server_sidebar_collapsed;
        self.commit_settings(next, cx);
    }

    pub(super) fn update_audio_preferences(
        &mut self,
        change: impl FnOnce(&mut Preferences),
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = &mut self.settings_draft {
            if self.settings_apply.is_none() {
                change(draft);
                self.settings_notice.clear();
                cx.notify();
            }
            return;
        }
        let previous = self.preferences.clone();
        change(&mut self.preferences);
        self.audio_settings_pending = true;
        if previous.activation_mode != self.preferences.activation_mode
            || previous.global_push_to_talk != self.preferences.global_push_to_talk
            || previous.push_to_talk_shortcut != self.preferences.push_to_talk_shortcut
        {
            self.clear_hotkey(cx);
        }
        let original_session = self.workspace.session.id.clone();
        self._audio_update = Some(cx.spawn(async move |view, cx| {
            let deadline = Instant::now() + Duration::from_secs(20);
            cx.background_executor()
                .timer(Duration::from_millis(120))
                .await;
            let _ = view.update(cx, |this, cx| this.save_preferences(cx));
            loop {
                let done = view
                    .update(cx, |this, cx| {
                        if this.closing {
                            this.audio_settings_pending = false;
                            return true;
                        }
                        if Instant::now() >= deadline {
                            this.audio_settings_pending = false;
                            this.error = "音频设置已保存，但尚未应用；请待语音就绪后重试".into();
                            cx.notify();
                            return true;
                        }
                        if this.workspace.session.id != original_session
                            && this.workspace.connected()
                            && !this.voice.enabled
                            && this.voice.error.is_empty()
                        {
                            return false;
                        }
                        if this.voice.busy
                            || matches!(
                                this.workspace.session.mode.as_str(),
                                "connecting" | "reconnecting" | "disconnecting"
                            )
                            || !this.workspace.session.switching_channel_id.is_empty()
                            || this.pending_actions().any(|p| {
                                matches!(
                                    p,
                                    Pending::Voice
                                        | Pending::OutputGain(_)
                                        | Pending::VoicePreferences { .. }
                                )
                            })
                        {
                            return false;
                        }
                        this.audio_settings_pending = false;
                        if this.workspace.connected() && this.voice.enabled {
                            this.configure_voice(|_| {}, cx);
                        } else {
                            this.store_voice_preferences(None);
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(true);
                if done {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
            }
        }));
        self.sync_hotkey(cx);
        cx.notify();
    }

    pub(super) fn configure_microphone_test(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if enabled && !self.can_start_microphone_test() {
            return;
        }
        if enabled {
            self.set_push_to_talk(false, cx);
            self._audio_update = None;
            self.queued_voice = None;
            self.voice_target = None;
        }
        let mut config = VoiceState::default();
        self.apply_audio_preferences(&mut config);
        config.enabled = enabled;
        config.muted = false;
        self.microphone_test.busy = true;
        self.microphone_revision = self.microphone_revision.wrapping_add(1);
        self.request(
            Command::ConfigureMicrophoneTest(voice_config(&config)),
            Pending::MicrophoneTest,
        );
        cx.notify();
    }

    fn settings_needs_voice_update(&self) -> bool {
        let (Some(baseline), Some(draft)) = (&self.settings_baseline, &self.settings_draft) else {
            return false;
        };
        let mut desired = self.preferences.clone();
        desired.merge_settings(baseline, draft);
        let mut before = VoiceState::default();
        let mut after = VoiceState::default();
        apply_preferences(&self.preferences, &mut before);
        apply_preferences(&desired, &mut after);
        voice_config(&before) != voice_config(&after)
    }

    fn apply_settings(&mut self, cx: &mut Context<Self>) {
        if !self.settings_dirty() || self.settings_apply.is_some() || self.closing {
            return;
        }
        self.device_menu = None;
        self.settings_reset_confirm = false;
        let mut desired = self.preferences.clone();
        desired.merge_settings(
            self.settings_baseline.as_ref().unwrap(),
            self.settings_draft.as_ref().unwrap(),
        );
        if desired.global_push_to_talk
            && (desired.global_push_to_talk != self.preferences.global_push_to_talk
                || desired.push_to_talk_shortcut != self.preferences.push_to_talk_shortcut)
            && desired.push_to_talk_shortcut.parse::<HotKey>().is_err()
        {
            self.settings_notice = "快捷键格式无效，请检查后再应用".into();
            cx.notify();
            return;
        }
        let mut next = self.voice.clone();
        apply_preferences(&desired, &mut next);
        let mut before = VoiceState::default();
        let mut after = VoiceState::default();
        apply_preferences(&self.preferences, &mut before);
        apply_preferences(&desired, &mut after);
        if voice_config(&before) == voice_config(&after) {
            self.commit_settings(desired, cx);
            cx.notify();
            return;
        }
        if self.global_gain_busy()
            || self.core.is_none()
            || self.is_busy()
            || !self.workspace.session.switching_channel_id.is_empty()
            || matches!(
                self.workspace.session.mode.as_str(),
                "connecting" | "reconnecting" | "disconnecting"
            )
        {
            return;
        }
        self.settings_notice = "应用中".into();
        self.settings_revision = self.settings_revision.wrapping_add(1);
        let revision = self.settings_revision;
        self.settings_operation = None;
        self.settings_apply = Some((desired, self.workspace.session.id.clone(), false));
        self.set_push_to_talk(false, cx);
        self.request(
            if self.workspace.connected() {
                Command::ConfigureVoice(voice_config(&next))
            } else {
                Command::SetVoicePreferences(voice_config(&next))
            },
            Pending::SettingsApply(self.workspace.session.id.clone(), revision),
        );
        let session = self.workspace.session.id.clone();
        self._settings_watch = Some(cx.spawn(async move |view, cx| {
            for _ in 0..20 {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let pending = view.update(cx, |this, _| {
                    if this.settings_revision != revision
                        || this.settings_apply.as_ref().is_none_or(|(_, current, _)| *current != session)
                        || this.core.is_none() || this.closing
                    {
                        return false;
                    }
                    if this.settings_operation.is_some()
                        && !this.pending_actions().any(|p| matches!(p, Pending::SettingsStatus(_, pending_revision) if *pending_revision == revision))
                    {
                        this.request(Command::GetVoiceState, Pending::SettingsStatus(session.clone(), revision));
                    }
                    true
                }).unwrap_or(false);
                if !pending { return; }
            }
            let _ = view.update(cx, |this, cx| {
                if this.settings_revision == revision && this.settings_apply.as_ref().is_some_and(|(_, current, _)| *current == session) {
                    this.settings_apply = None;
                    this.settings_notice = "应用结果尚未确认，请查看当前语音状态后重试".into();
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn commit_settings(&mut self, next: Preferences, cx: &mut Context<Self>) {
        let mut before = VoiceState::default();
        let mut after = VoiceState::default();
        apply_preferences(&self.preferences, &mut before);
        apply_preferences(&next, &mut after);
        let entry_changed = before.auto_unmute_on_connect != after.auto_unmute_on_connect;
        before.auto_unmute_on_connect = after.auto_unmute_on_connect;
        let audio_changed = voice_config(&before) != voice_config(&after);
        let hotkey_changed = self.preferences.activation_mode != next.activation_mode
            || self.preferences.global_push_to_talk != next.global_push_to_talk
            || self.preferences.push_to_talk_shortcut != next.push_to_talk_shortcut;
        let stop_notifications =
            self.preferences.notifications_enabled && !next.notifications_enabled;
        self.preferences = next;
        self.settings_apply = None;
        self.settings_operation = None;
        self.settings_draft = Some(self.preferences.clone());
        self.settings_baseline = self.settings_draft.clone();
        self.settings_notice = if !audio_changed && entry_changed {
            "已保存，下次主动连接生效"
        } else if !audio_changed {
            "已保存"
        } else if self.workspace.connected() && self.voice.active {
            "已应用到当前语音"
        } else if self.workspace.connected() {
            "已保存，恢复麦克风或收听后自动应用（无需重启应用）"
        } else {
            "已保存，连接后自动应用（无需重启应用）"
        }
        .into();
        if hotkey_changed {
            self.clear_hotkey(cx);
        }
        if stop_notifications && self.core.is_some() {
            self.request(Command::StopNotifications, Pending::Notification);
        }
        self.save_preferences_with_notice(Some(self.settings_notice.clone()), cx);
    }

    fn change_theme(
        &mut self,
        choice: ThemePreference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = &mut self.settings_draft {
            if self.settings_apply.is_some() {
                return;
            }
            draft.theme = choice;
            self.settings_notice.clear();
            theme::apply(choice, Some(window), cx);
            cx.notify();
        }
    }

    fn can_start_microphone_test(&self) -> bool {
        if self.settings_dirty() || self.settings_apply.is_some() {
            return false;
        }
        !self.closing
            && self.capabilities.voice
            && matches!(
                self.workspace.session.mode.as_str(),
                "" | "offline" | "failed" | "preview" | "connected"
            )
            && !self.voice.busy
            && !self.microphone_test.enabled
            && !self.microphone_test.busy
            && !self.audio_settings_pending
            && self.queued_voice.is_none()
            && self.workspace.session.switching_channel_id.is_empty()
            && !self.pending_actions().any(|pending| {
                matches!(
                    pending,
                    Pending::Voice
                        | Pending::OutputGain(_)
                        | Pending::VoicePreferences { .. }
                        | Pending::MicrophoneTest
                )
            })
    }

    fn render_updates(&self, view: &Entity<Self>) -> gpui_kit::Div {
        let state = self.update_status.state.as_str();
        let configured = self.update_status.configured;
        let pending = self
            .pending_actions()
            .any(|p| matches!(p, Pending::Update(_)));
        let busy =
            pending || matches!(state, "checking" | "downloading" | "installing") || self.updating;
        let status = if !self.update_notice.is_empty() {
            self.update_notice.clone()
        } else if !configured {
            if self.update_status.unavailable_reason.is_empty() {
                "更新检查不可用".into()
            } else {
                self.update_status.unavailable_reason.clone()
            }
        } else {
            match state {
                "checking" => "正在检查更新…".into(),
                "downloading" => {
                    let downloaded = self.update_status.downloaded;
                    let total = self.update_status.total.max(1);
                    format!(
                        "正在下载更新：{}%（{:.1} / {:.1} MiB）",
                        downloaded * 100 / total,
                        downloaded as f64 / 1048576.,
                        total as f64 / 1048576.
                    )
                }
                "ready" => "更新已下载并验证，重启后安装".into(),
                "installing" => "正在准备重启更新…".into(),
                "current" => "已是最新正式版本".into(),
                "available" => format!("可用版本：{}", self.update_status.version),
                "failed" => format!(
                    "更新失败：{}",
                    if self.update_status.error.is_empty() {
                        "请稍后重试"
                    } else {
                        &self.update_status.error
                    }
                ),
                "cancelled" => "已取消更新任务".into(),
                _ => "尚未检查更新".into(),
            }
        };
        let button = |id, label, method: UpdateAction| {
            let entity = view.clone();
            Button::new(id)
                .label(label)
                .compact()
                .ghost()
                .on_click(move |_, _, cx| {
                    entity.update(cx, |this, cx| {
                        this.update_notice.clear();
                        this.update_confirm = false;
                        if method == UpdateAction::InstallUpdate {
                            this.updating = true;
                        }
                        this.request(method.into(), Pending::Update(method));
                        cx.notify();
                    });
                })
        };
        let mut controls = div().flex().flex_wrap().gap_2().child(
            button("check-update", "检查更新", UpdateAction::CheckUpdate)
                .disabled(!configured || busy || self.core.is_none()),
        );
        if self.update_status.can_open_release {
            controls = controls.child(
                button(
                    "open-update-release",
                    "打开发布页",
                    UpdateAction::GetUpdateRelease,
                )
                .icon(IconName::ExternalLink)
                .disabled(busy || self.core.is_none()),
            );
        }
        if self.update_status.can_download {
            controls = controls.child(
                button("download-update", "下载更新", UpdateAction::DownloadUpdate).disabled(busy),
            );
        }
        if self.update_status.can_install {
            if self.update_confirm {
                controls = controls.child(
                    button("install-update", "确认重启", UpdateAction::InstallUpdate)
                        .disabled(busy),
                );
                let entity = view.clone();
                controls = controls.child(
                    Button::new("keep-update")
                        .label("稍后")
                        .compact()
                        .ghost()
                        .disabled(busy)
                        .on_click(move |_, _, cx| {
                            entity.update(cx, |this, cx| {
                                this.update_confirm = false;
                                cx.notify();
                            });
                        }),
                );
            } else {
                let entity = view.clone();
                controls = controls.child(
                    Button::new("confirm-update")
                        .label("重启并更新")
                        .compact()
                        .disabled(busy)
                        .on_click(move |_, _, cx| {
                            entity.update(cx, |this, cx| {
                                this.update_confirm = true;
                                cx.notify();
                            });
                        }),
                );
            }
        }
        if matches!(state, "checking" | "downloading") {
            controls = controls.child(
                button("cancel-update", "取消", UpdateAction::CancelUpdate).disabled(pending),
            );
        }
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().h(px(1.)).w_full().bg(color(LINE)))
            .child(div().text_xs().text_color(color(MUTED)).child(status))
            .when(self.update_confirm, |s| {
                s.child(
                    div()
                        .text_xs()
                        .text_color(color(MUTED))
                        .child("重启会结束当前通话；偏好与登录身份会保留。"),
                )
            })
            .child(controls)
    }

    fn render_audio_settings(&self, view: &Entity<Self>, devices_page: bool) -> gpui_kit::Div {
        let busy = self.settings_apply.is_some()
            || self.voice.busy
            || matches!(
                self.workspace.session.mode.as_str(),
                "connecting" | "reconnecting" | "disconnecting"
            )
            || self.microphone_test.enabled
            || self.microphone_test.busy
            || self.pending_actions().any(|p| {
                matches!(
                    p,
                    Pending::Voice
                        | Pending::OutputGain(_)
                        | Pending::VoicePreferences { .. }
                        | Pending::MicrophoneTest
                )
            });
        let disabled = busy || !self.capabilities.voice;
        let preferences_disabled = self.settings_apply.is_some()
            || self.closing
            || !self.capabilities.voice
            || matches!(
                self.workspace.session.mode.as_str(),
                "connecting" | "reconnecting" | "disconnecting"
            )
            || self.microphone_test.enabled
            || self.microphone_test.busy;
        let entity = view.clone();
        let mut content = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_6()
            .when(!self.capabilities.voice, |s| {
                s.child(
                    div()
                        .text_xs()
                        .text_color(color(AMBER))
                        .child("此构建不提供音频设备能力"),
                )
            })
            .when(devices_page, |s| {
                s.child(
                    div()
                        .flex()
                        .gap_3()
                        .child(div().flex_1().min_w_0().child(self.render_device_picker(
                            "输入设备",
                            DeviceMenu::Input,
                            view,
                        )))
                        .child(div().flex_1().min_w_0().child(self.render_device_picker(
                            "输出设备",
                            DeviceMenu::Output,
                            view,
                        ))),
                )
            });
        if let Some(menu) = self.device_menu.filter(|_| devices_page) {
            let kind = if menu == DeviceMenu::Input {
                "input"
            } else {
                "output"
            };
            let mut devices = vec![(String::new(), "系统默认".to_owned())];
            devices.extend(
                self.devices
                    .iter()
                    .filter(|d| d.kind == kind && !d.id.is_empty())
                    .map(|d| (d.id.clone(), d.name.clone())),
            );
            let entries = devices
                .into_iter()
                .map(|(id, name)| {
                    let entity = view.clone();
                    Button::new(SharedString::from(format!("audio-device-{kind}-{id}")))
                        .label(name)
                        .ghost()
                        .disabled(disabled)
                        .on_click(move |_, _, cx| {
                            entity.update(cx, |this, cx| {
                                this.device_menu = None;
                                this.update_audio_preferences(
                                    |v| {
                                        if menu == DeviceMenu::Input {
                                            v.input_device_id = id.clone();
                                        } else {
                                            v.output_device_id = id.clone();
                                        }
                                    },
                                    cx,
                                );
                            });
                        })
                })
                .collect::<Vec<_>>();
            let entity = view.clone();
            content = content.child(
                div()
                    .max_h(px(125.))
                    .border_1()
                    .border_color(color(LINE))
                    .p_2()
                    .flex()
                    .flex_col()
                    .on_mouse_down_out(move |event, _, cx| {
                        entity.update(cx, |this, cx| this.dismiss_device_menu(event.position, cx));
                    })
                    .children(entries)
                    .overflow_y_scrollbar(),
            );
        }
        if !devices_page {
            let mode_buttons = [
                ("continuous", "持续发送"),
                ("ptt", "按键发言"),
                ("vad", "语音检测"),
            ]
            .into_iter()
            .map(|(mode, label)| {
                let entity = view.clone();
                Button::new(SharedString::from(format!("activation-{mode}")))
                    .label(label)
                    .compact()
                    .outline()
                    .selected(self.editing_preferences().activation_mode == mode)
                    .disabled(preferences_disabled)
                    .on_click(move |_, _, cx| {
                        entity.update(cx, |this, cx| {
                            this.update_audio_preferences(|p| p.activation_mode = mode.into(), cx)
                        });
                    })
            })
            .collect::<Vec<_>>();
            content = content
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(div().text_xs().text_color(color(MUTED)).child("发言方式"))
                        .child(div().flex().flex_wrap().gap_2().children(mode_buttons)),
                )
                .when(self.editing_preferences().activation_mode == "ptt", |s| {
                    let status = if !self.hotkey_error.is_empty() {
                        self.hotkey_error.clone()
                    } else if self.hotkey.is_some() {
                        format!(
                            "{} · 全局快捷键已注册",
                            self.editing_preferences().push_to_talk_shortcut
                        )
                    } else if !self.editing_preferences().global_push_to_talk {
                        "F8 · 仅当前窗口".into()
                    } else {
                        "启用麦克风后注册全局快捷键".into()
                    };
                    s.child(self.audio_toggle(
                        "global-ptt",
                        "后台按键发言",
                        self.editing_preferences().global_push_to_talk,
                        disabled,
                        |p, v| p.global_push_to_talk = v,
                        view,
                    ))
                    .child(div().flex().items_center().gap_2().child(
                        div().flex_1().child(
                            Input::new(&self.shortcut_input).disabled(
                                disabled || !self.editing_preferences().global_push_to_talk,
                            ),
                        ),
                    ))
                    .child(
                        div()
                            .text_xs()
                            .text_color(color(if self.hotkey_error.is_empty() {
                                MUTED
                            } else {
                                AMBER
                            }))
                            .child(status),
                    )
                })
                .when(self.editing_preferences().activation_mode == "vad", |s| {
                    s.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().text_xs().child("检测阈值"))
                            .child(
                                Button::new("vad-threshold-down")
                                    .icon(IconName::Minus)
                                    .ghost()
                                    .disabled(preferences_disabled)
                                    .on_click({
                                        let entity = view.clone();
                                        move |_, _, cx| {
                                            entity.update(cx, |this, cx| {
                                                this.update_audio_preferences(
                                                    |p| {
                                                        p.vad_threshold_db =
                                                            (p.vad_threshold_db - 2).max(-60)
                                                    },
                                                    cx,
                                                )
                                            });
                                        }
                                    }),
                            )
                            .child(div().w(px(70.)).text_xs().text_center().child(format!(
                                "{} dB",
                                self.editing_preferences().vad_threshold_db
                            )))
                            .child(
                                Button::new("vad-threshold-up")
                                    .icon(IconName::Plus)
                                    .ghost()
                                    .disabled(preferences_disabled)
                                    .on_click({
                                        let entity = view.clone();
                                        move |_, _, cx| {
                                            entity.update(cx, |this, cx| {
                                                this.update_audio_preferences(
                                                    |p| {
                                                        p.vad_threshold_db =
                                                            (p.vad_threshold_db + 2).min(0)
                                                    },
                                                    cx,
                                                )
                                            });
                                        }
                                    }),
                            ),
                    )
                });
            content = content.child(self.audio_toggle(
                "auto-unmute-on-connect",
                "连接后自动开启麦克风",
                self.editing_preferences().auto_unmute_on_connect,
                preferences_disabled,
                |p, v| p.auto_unmute_on_connect = v,
                view,
            ));
            content = content.child(
                div()
                    .border_t_1()
                    .border_color(color(LINE))
                    .pt_4()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(div().text_sm().child("麦克风处理"))
                    .child(self.processor_selector(
                        "pre-aec",
                        "AEC（回声消除）",
                        false,
                        0,
                        preferences_disabled,
                        view,
                    ))
                    .child(
                        self.audio_toggle(
                            "pre-aec-residual",
                            "残余回声抑制",
                            self.editing_preferences().processing.preprocess[0]
                                .params
                                .residual,
                            preferences_disabled
                                || self.editing_preferences().processing.preprocess[0].backend
                                    != "speex",
                            |p, v| p.processing.preprocess[0].params.residual = v,
                            view,
                        ),
                    )
                    .child(self.processor_stepper(
                        "pre-aec-tail",
                        "AEC 尾长",
                        false,
                        0,
                        "tail",
                        200,
                        40,
                        500,
                        20,
                        "ms",
                        preferences_disabled,
                        view,
                    ))
                    .child(self.processor_selector(
                        "pre-ans",
                        "ANS（噪声抑制）",
                        false,
                        1,
                        preferences_disabled,
                        view,
                    ))
                    .child(self.ans_level_selector("pre-ans-level", preferences_disabled, view))
                    .child(
                        div()
                            .border_t_1()
                            .border_color(color(LINE))
                            .pt_4()
                            .text_sm()
                            .child("收听处理"),
                    )
                    .child(self.processor_selector(
                        "post-agc",
                        "AGC（自动增益控制）",
                        true,
                        0,
                        preferences_disabled,
                        view,
                    ))
                    .child(self.processor_stepper(
                        "post-agc-target",
                        "增益目标 · 每人",
                        true,
                        0,
                        "target",
                        8192,
                        2048,
                        16384,
                        1024,
                        "",
                        preferences_disabled,
                        view,
                    ))
                    .child(self.processor_stepper(
                        "post-agc-max",
                        "最大自动增益 · 每人",
                        true,
                        0,
                        "max",
                        18,
                        1,
                        24,
                        1,
                        "dB",
                        preferences_disabled,
                        view,
                    ))
                    .child(self.processor_stepper(
                        "post-agc-headroom",
                        "目标余量 · 每人",
                        true,
                        0,
                        "headroom",
                        5,
                        1,
                        20,
                        1,
                        "dB",
                        preferences_disabled,
                        view,
                    ))
                    .child(self.audio_toggle(
                        "voice-ducking",
                        "发言时降低频道音量",
                        self.editing_preferences().ducking,
                        preferences_disabled,
                        |p, v| p.ducking = v,
                        view,
                    )),
            );
        }
        if devices_page {
            let running = self.microphone_test.enabled || self.microphone_test.busy;
            let level = if self.microphone_test.active && !self.microphone_test.busy {
                self.microphone_test.input_level_db.clamp(-60, 0)
            } else {
                -60
            };
            content = content.child(
                div()
                    .border_t_1()
                    .border_color(color(LINE))
                    .pt_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().text_sm().child("本地麦克风测试"))
                            .child(
                                Button::new("toggle-microphone-test")
                                    .label(if running {
                                        "停止测试"
                                    } else {
                                        "开始测试"
                                    })
                                    .icon(if running {
                                        VoiceIcon::MicOff
                                    } else {
                                        VoiceIcon::Mic
                                    })
                                    .tooltip(if self.settings_dirty() {
                                        "先应用或取消修改，再测试麦克风"
                                    } else {
                                        "使用已应用的语音设置"
                                    })
                                    .disabled(!running && !self.can_start_microphone_test())
                                    .on_click(move |_, _, cx| {
                                        entity.update(cx, |this, cx| {
                                            this.configure_microphone_test(!running, cx)
                                        });
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div().flex_1().min_w_0().h(px(8.)).bg(color(LINE)).child(
                                    div()
                                        .w(gpui_kit::relative((level + 60) as f32 / 60.))
                                        .h_full()
                                        .bg(color(if level > -6 { AMBER } else { MINT })),
                                ),
                            )
                            .child(
                                div()
                                    .w(px(70.))
                                    .text_xs()
                                    .text_right()
                                    .child(format!("{level} dB")),
                            ),
                    )
                    .child(
                        div()
                            .min_h(px(18.))
                            .text_xs()
                            .text_color(color(if self.microphone_test.error.is_empty() {
                                MUTED
                            } else {
                                RED
                            }))
                            .child(if !self.microphone_test.error.is_empty() {
                                self.microphone_test.error.clone()
                            } else if self.microphone_test.busy {
                                "正在处理设备".into()
                            } else if self.microphone_test.active {
                                "本地回放中".into()
                            } else if matches!(
                                self.workspace.session.mode.as_str(),
                                "connecting" | "reconnecting" | "disconnecting"
                            ) {
                                "连接正在切换".into()
                            } else {
                                "已停止".into()
                            }),
                    ),
            );
        }
        if devices_page && !self.input_gain_error.is_empty() {
            content = content.child(
                div()
                    .text_xs()
                    .text_color(color(RED))
                    .child(self.input_gain_error.clone()),
            );
        }
        if !self.voice.error.is_empty() {
            content = content.child(
                div()
                    .text_xs()
                    .text_color(color(RED))
                    .child(self.voice.error.clone()),
            );
        }
        if !self.error.is_empty() {
            content = content.child(
                div()
                    .text_xs()
                    .text_color(color(RED))
                    .child(self.error.clone()),
            );
        }
        div()
            .w_full()
            .min_w_0()
            .h(px(420.))
            .flex()
            .flex_col()
            .child(
                div()
                    .id("audio-settings-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .child(content.p_5().pr_6()),
            )
    }

    fn audio_toggle(
        &self,
        id: &'static str,
        label: &'static str,
        checked: bool,
        disabled: bool,
        change: fn(&mut Preferences, bool),
        view: &Entity<Self>,
    ) -> AnyElement {
        let entity = view.clone();
        Checkbox::new(id)
            .label(label)
            .checked(checked)
            .disabled(disabled)
            .on_click(move |checked, _, cx| {
                entity.update(cx, |this, cx| {
                    this.update_audio_preferences(|p| change(p, *checked), cx)
                });
            })
            .into_any_element()
    }

    fn processor_selector(
        &self,
        id: &'static str,
        label: &'static str,
        receive: bool,
        index: usize,
        disabled: bool,
        view: &Entity<Self>,
    ) -> AnyElement {
        let selected = if receive {
            &self.editing_preferences().processing.postprocess[index]
        } else {
            &self.editing_preferences().processing.preprocess[index]
        };
        let phase = if receive { "postprocess" } else { "preprocess" };
        let name = if receive {
            "agc"
        } else if index == 0 {
            "aec"
        } else {
            "ans"
        };
        let presentation::ProcessorMenu {
            options,
            description,
            selected_label,
            selected_description,
        } = presentation::processor_menu(&self.capabilities, phase, name, &selected.backend);
        let selected_backend = selected.backend.clone();
        let entity = view.clone();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().text_xs().text_color(color(MUTED)).child(label))
                    .child(
                        div()
                            .id(SharedString::from(format!("{id}-help")))
                            .tab_index(0)
                            .size(px(16.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .tooltip(move |window, cx| {
                                Tooltip::new(description.clone()).build(window, cx)
                            })
                            .child(
                                svg()
                                    .path(IconName::Info.path())
                                    .size(px(12.))
                                    .text_color(color(MUTED)),
                            ),
                    ),
            )
            .child(
                Button::new(id)
                    .label(selected_label)
                    .tooltip(selected_description)
                    .icon(IconName::ChevronDown)
                    .disabled(disabled || options.is_empty())
                    .dropdown_menu(move |mut menu, _, _| {
                        for option in &options {
                            let entity = entity.clone();
                            let backend = option.id.clone();
                            let label = option.display_name.clone();
                            let description = option.description.clone();
                            let item_id = SharedString::from(format!("{id}-{}", option.id));
                            menu = menu.item(
                                PopupMenuItem::element(move |_, _| {
                                    div()
                                        .id(item_id.clone())
                                        .w_full()
                                        .tooltip({
                                            let description = description.clone();
                                            move |window, cx| {
                                                Tooltip::new(description.clone()).build(window, cx)
                                            }
                                        })
                                        .child(label.clone())
                                })
                                .checked(option.id == selected_backend)
                                .on_click(move |_, _, cx| {
                                    entity.update(cx, |this, cx| {
                                        if this.settings_apply.is_some()
                                            || this.settings_draft.is_none()
                                        {
                                            return;
                                        }
                                        this.update_audio_preferences(
                                            |p| {
                                                let spec = if receive {
                                                    &mut p.processing.postprocess[index]
                                                } else {
                                                    &mut p.processing.preprocess[index]
                                                };
                                                spec.backend = backend.clone();
                                                spec.params = Default::default();
                                            },
                                            cx,
                                        );
                                    });
                                }),
                            );
                        }
                        menu
                    }),
            )
            .into_any_element()
    }

    fn ans_level_selector(
        &self,
        id: &'static str,
        disabled: bool,
        view: &Entity<Self>,
    ) -> AnyElement {
        let spec = &self.editing_preferences().processing.preprocess[1];
        if spec.backend != "speex" && spec.backend != "webrtc" {
            return div().into_any_element();
        }
        let current = if spec.params.level == 0 {
            2
        } else {
            spec.params.level
        };
        let is_webrtc = spec.backend == "webrtc";
        let entity = view.clone();
        field(
            "降噪等级",
            Button::new(id)
                .label(match current {
                    1 => "低",
                    3 => "高",
                    4 => "极高",
                    _ => "中",
                })
                .icon(IconName::ChevronDown)
                .disabled(disabled)
                .dropdown_menu(move |mut menu, _, _| {
                    let mut levels = vec![("低", 1), ("中", 2), ("高", 3)];
                    if is_webrtc {
                        levels.push(("极高", 4));
                    }
                    for (label, level) in levels {
                        let entity = entity.clone();
                        menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                            entity.update(cx, |this, cx| {
                                if this.settings_apply.is_some() || this.settings_draft.is_none() {
                                    return;
                                }
                                this.update_audio_preferences(
                                    |p| {
                                        let spec = &mut p.processing.preprocess[1];
                                        spec.params.level = level;
                                    },
                                    cx,
                                );
                            });
                        }));
                    }
                    menu
                }),
        )
        .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn processor_stepper(
        &self,
        id: &'static str,
        label: &'static str,
        receive: bool,
        index: usize,
        parameter: &'static str,
        default: i32,
        minimum: i32,
        maximum: i32,
        step: i32,
        unit: &'static str,
        disabled: bool,
        view: &Entity<Self>,
    ) -> AnyElement {
        let spec = if receive {
            &self.editing_preferences().processing.postprocess[index]
        } else {
            &self.editing_preferences().processing.preprocess[index]
        };
        if !matches!(
            (spec.backend.as_str(), parameter),
            ("speex", "tail" | "target" | "max") | ("webrtc", "max" | "headroom")
        ) {
            return div().into_any_element();
        }
        let value = match parameter {
            "tail" => spec.params.tail_ms,
            "target" => spec.params.target,
            "headroom" => spec.params.headroom_db,
            _ => spec.params.max_gain_db,
        };
        let value = if value == 0 { default } else { value };
        let controls = div().flex().items_center().gap_2();
        let controls = [-1, 1].into_iter().fold(controls, |controls, direction| {
            let entity = view.clone();
            let button = Button::new(SharedString::from(format!("{id}-{direction}")))
                .icon(if direction < 0 {
                    IconName::Minus
                } else {
                    IconName::Plus
                })
                .ghost()
                .disabled(
                    disabled
                        || (direction < 0 && value <= minimum)
                        || (direction > 0 && value >= maximum),
                )
                .on_click(move |_, _, cx| {
                    entity.update(cx, |this, cx| {
                        if this.settings_apply.is_some() || this.settings_draft.is_none() {
                            return;
                        }
                        this.update_audio_preferences(
                            |p| {
                                let spec = if receive {
                                    &mut p.processing.postprocess[index]
                                } else {
                                    &mut p.processing.preprocess[index]
                                };
                                let field = match parameter {
                                    "tail" => &mut spec.params.tail_ms,
                                    "target" => &mut spec.params.target,
                                    "headroom" => &mut spec.params.headroom_db,
                                    _ => &mut spec.params.max_gain_db,
                                };
                                *field = (if *field == 0 { default } else { *field }
                                    + direction * step)
                                    .clamp(minimum, maximum);
                            },
                            cx,
                        );
                    });
                });
            if direction < 0 {
                controls.child(button).child(
                    div()
                        .w(px(80.))
                        .text_xs()
                        .text_center()
                        .child(format!("{value} {unit}")),
                )
            } else {
                controls.child(button)
            }
        });
        field(label, controls).into_any_element()
    }

    pub(super) fn clear_account_secrets(&mut self, window: &mut Window, cx: &mut gpui_kit::App) {
        for input in [&self.account_password, &self.account_new_password] {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }
    }

    pub(super) fn submit_account(
        &mut self,
        action: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.modal, Some(Modal::User))
            || !self.workspace.connected()
            || !self.workspace.session.switching_channel_id.is_empty()
            || self
                .pending_actions()
                .any(|p| matches!(p, Pending::Account(..)))
        {
            return;
        }
        let logged = !self.workspace.session.account_uid.is_empty();
        let action = action.unwrap_or(account_form_action(logged, self.account_mode));
        let command = resona_client::session::AccountRequest {
            action: action.into(),
            username: self.account_name.read(cx).value().to_string(),
            password: self
                .account_password
                .read(cx)
                .unmask_value()
                .to_string()
                .into(),
            new_password: self
                .account_new_password
                .read(cx)
                .unmask_value()
                .to_string()
                .into(),
            nickname: self.account_nickname.read(cx).value().to_string(),
            ..Default::default()
        };
        if let Err(error) = command.validate() {
            self.account_notice = error.into();
            cx.notify();
            return;
        }
        self.clear_account_secrets(window, cx);
        self.account_notice.clear();
        self.request(
            Command::Account {
                session: self.workspace.session.id.clone(),
                request: command,
            },
            Pending::Account(self.workspace.session.id.clone(), self.account_revision),
        );
        cx.notify();
    }

    fn set_account_mode(
        &mut self,
        mode: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear_account_secrets(window, cx);
        self.account_revision = self.account_revision.wrapping_add(1);
        self.account_mode = mode;
        self.account_notice.clear();
        let input = if !self.workspace.session.account_uid.is_empty() {
            &self.account_nickname
        } else {
            &self.account_name
        };
        input.update(cx, |input, cx| {
            input.focus(window, cx);
        });
        cx.notify();
    }

    pub(super) fn render_settings(
        &self,
        modal: &Modal,
        view: &Entity<Self>,
        entity: Entity<Self>,
    ) -> gpui_kit::Div {
        let audio_page = matches!(modal, Modal::Devices | Modal::Audio);
        let card = match modal {
            Modal::Devices => self.render_audio_settings(view, true),
            Modal::Audio => self.render_audio_settings(view, false),
            Modal::Settings => {
                let previews = [
                    ("connected", "已连接"),
                    ("disconnected", "已断开"),
                    ("member_joined", "成员加入"),
                    ("member_left", "成员离开"),
                    ("poke", "戳一下"),
                ]
                .into_iter()
                .map(|(kind, label)| {
                    let entity = entity.clone();
                    Button::new(SharedString::from(format!("preview-{kind}")))
                        .label(label)
                        .outline()
                        .disabled(self.core.is_none() || self.voice.deafened)
                        .on_click(move |_, _, cx| {
                            entity.update(cx, |this, cx| {
                                this.request(
                                    Command::PlayNotification {
                                        kind: kind.into(),
                                        volume: this.editing_preferences().notification_volume,
                                    },
                                    Pending::Notification,
                                );
                                cx.notify();
                            });
                        })
                })
                .collect::<Vec<_>>();
                div()
                    .w_full()
                    .min_w_0()
                    .h(px(420.))
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(
                        Checkbox::new("notifications-enabled")
                            .label("播放连接、成员与戳一下提示音")
                            .checked(self.editing_preferences().notifications_enabled)
                            .on_click({
                                let entity = entity.clone();
                                move |enabled, _, cx| {
                                    entity.update(cx, |this, cx| {
                                        this.update_audio_preferences(
                                            |p| p.notifications_enabled = *enabled,
                                            cx,
                                        );
                                    })
                                }
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().text_xs().text_color(color(MUTED)).child("提示音量"))
                            .child(
                                Button::new("notification-volume-down")
                                    .icon(IconName::Minus)
                                    .ghost()
                                    .on_click({
                                        let entity = entity.clone();
                                        move |_, _, cx| {
                                            entity.update(cx, |this, cx| {
                                                this.update_audio_preferences(
                                                    |p| {
                                                        p.notification_volume =
                                                            p.notification_volume.saturating_sub(5)
                                                    },
                                                    cx,
                                                );
                                            })
                                        }
                                    }),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .h(px(4.))
                                    .rounded_full()
                                    .bg(color(Color::Meter))
                                    .child(
                                        div()
                                            .h_full()
                                            .w(px(self.editing_preferences().notification_volume
                                                as f32
                                                * 2.))
                                            .rounded_full()
                                            .bg(color(ICE)),
                                    ),
                            )
                            .child(
                                div()
                                    .w(px(28.))
                                    .text_right()
                                    .text_xs()
                                    .text_color(color(TEXT))
                                    .child(
                                        self.editing_preferences().notification_volume.to_string(),
                                    ),
                            )
                            .child(
                                Button::new("notification-volume-up")
                                    .icon(IconName::Plus)
                                    .ghost()
                                    .on_click({
                                        let entity = entity.clone();
                                        move |_, _, cx| {
                                            entity.update(cx, |this, cx| {
                                                this.update_audio_preferences(
                                                    |p| {
                                                        p.notification_volume = p
                                                            .notification_volume
                                                            .saturating_add(5)
                                                            .min(100)
                                                    },
                                                    cx,
                                                );
                                            })
                                        }
                                    }),
                            ),
                    )
                    .child(div().flex().flex_wrap().gap_2().children(previews))
            }
            Modal::Appearance => {
                let choices = [
                    (ThemePreference::System, "跟随系统", "theme-system"),
                    (ThemePreference::Dark, "深色", "theme-dark"),
                    (ThemePreference::Light, "浅色", "theme-light"),
                ];
                div()
                    .w_full()
                    .min_w_0()
                    .h(px(420.))
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(div().text_sm().text_color(color(MUTED)).child("界面主题"))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .children(choices.into_iter().map(|(choice, label, id)| {
                                let entity = entity.clone();
                                Button::new(id)
                                    .label(label)
                                    .outline()
                                    .selected(self.editing_preferences().theme == choice)
                                    .disabled(self.settings_apply.is_some())
                                    .on_click(move |_, window, cx| {
                                        entity.update(cx, |this, cx| {
                                            this.change_theme(choice, window, cx)
                                        });
                                    })
                            })),
                    )
            }
            Modal::User => {
                let connected = self.workspace.connected();
                let logged = !self.workspace.session.account_uid.is_empty();
                let busy = self
                    .pending_actions()
                    .any(|p| matches!(p, Pending::Account(..)));
                let session = &self.workspace.session;
                let mut page =
                    div()
                        .w_full()
                        .max_w(px(400.))
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_5()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                                        .child(if connected {
                                            session.server_name.clone()
                                        } else {
                                            "未连接服务器".into()
                                        }),
                                )
                                .child(div().text_xs().text_color(color(MUTED)).child(
                                    if !connected {
                                        "连接服务器后可管理账号"
                                    } else if logged {
                                        "当前服务器账号"
                                    } else {
                                        "当前以游客身份连接"
                                    },
                                )),
                        );
                if connected && !logged {
                    page = page
                        .child(field(
                            "用户名",
                            Input::new(&self.account_name).disabled(busy),
                        ))
                        .when(self.account_mode == "register", |page| {
                            page.child(field(
                                "昵称",
                                Input::new(&self.account_nickname).disabled(busy),
                            ))
                        })
                        .child(field(
                            "密码",
                            Input::new(&self.account_password)
                                .disabled(busy)
                                .mask_toggle(),
                        ));
                    let switch_mode = if self.account_mode == "register" {
                        "password"
                    } else {
                        "register"
                    };
                    let switch_label = if self.account_mode == "register" {
                        "返回登录"
                    } else {
                        "注册"
                    };
                    let entity_switch = entity.clone();
                    let entity_submit = entity.clone();
                    page = page.child(
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .justify_end()
                            .gap_2()
                            .child(
                                Button::new("account-register-mode")
                                    .label(switch_label)
                                    .text_color(color(MUTED))
                                    .ghost()
                                    .compact()
                                    .disabled(busy)
                                    .on_click(move |_, window, cx| {
                                        entity_switch.update(cx, |this, cx| {
                                            this.set_account_mode(switch_mode, window, cx)
                                        });
                                    }),
                            )
                            .child(
                                Button::new("account-login")
                                    .label(if busy {
                                        "处理中…"
                                    } else if self.account_mode == "register" {
                                        "注册并登录"
                                    } else {
                                        "登录"
                                    })
                                    .primary()
                                    .min_w(px(96.))
                                    .disabled(busy)
                                    .on_click(move |_, window, cx| {
                                        entity_submit.update(cx, |this, cx| {
                                            this.submit_account(None, window, cx)
                                        });
                                    }),
                            ),
                    );
                } else if connected && logged {
                    page = page
                        .child(div().text_sm().child(format!(
                            "{} · {}",
                            session.account_name,
                            server_role_label(&session.server_role)
                        )))
                        .child(
                            div()
                                .id("account-uid")
                                .text_xs()
                                .text_color(color(MUTED))
                                .child(format!("UID {}", session.account_uid))
                                .overflow_hidden()
                                .text_ellipsis()
                                .tooltip({
                                    let uid = session.account_uid.clone();
                                    move |window, cx| Tooltip::new(uid.clone()).build(window, cx)
                                }),
                        )
                        .child(field(
                            "昵称",
                            Input::new(&self.account_nickname).disabled(busy),
                        ));
                    let entity_save = entity.clone();
                    page = page.child(
                        div().flex().child(
                            Button::new("account-profile")
                                .label("保存昵称")
                                .primary()
                                .disabled(busy)
                                .on_click(move |_, window, cx| {
                                    entity_save.update(cx, |this, cx| {
                                        this.submit_account(Some("update_profile"), window, cx)
                                    });
                                }),
                        ),
                    );
                    if self.account_mode == "change_password" {
                        page = page
                            .child(field(
                                "当前密码",
                                Input::new(&self.account_password)
                                    .disabled(busy)
                                    .mask_toggle(),
                            ))
                            .child(field(
                                "新密码",
                                Input::new(&self.account_new_password)
                                    .disabled(busy)
                                    .mask_toggle(),
                            ));
                        let entity_cancel = entity.clone();
                        let entity = entity.clone();
                        page = page.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Button::new("account-save-password")
                                        .label("确认修改密码")
                                        .primary()
                                        .disabled(busy)
                                        .on_click(move |_, window, cx| {
                                            entity.update(cx, |this, cx| {
                                                this.submit_account(
                                                    Some("change_password"),
                                                    window,
                                                    cx,
                                                )
                                            });
                                        }),
                                )
                                .child(
                                    Button::new("account-cancel-password")
                                        .label("取消")
                                        .ghost()
                                        .disabled(busy)
                                        .on_click({
                                            let entity = entity_cancel;
                                            move |_, window, cx| {
                                                entity.update(cx, |this, cx| {
                                                    this.clear_account_secrets(window, cx);
                                                    this.account_mode = "password";
                                                    cx.notify();
                                                });
                                            }
                                        }),
                                ),
                        );
                    }
                    let entity_password = entity.clone();
                    let entity_logout = entity.clone();
                    page = page.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .pt_4()
                            .border_t_1()
                            .border_color(color(LINE))
                            .child(
                                Button::new("account-change-password")
                                    .label("修改密码")
                                    .ghost()
                                    .disabled(busy)
                                    .on_click(move |_, window, cx| {
                                        entity_password.update(cx, |this, cx| {
                                            this.clear_account_secrets(window, cx);
                                            this.account_mode = "change_password";
                                            cx.notify();
                                        });
                                    }),
                            )
                            .child(
                                Button::new("account-logout")
                                    .label("退出账号并断开")
                                    .ghost()
                                    .disabled(busy)
                                    .on_click(move |_, window, cx| {
                                        entity_logout.update(cx, |this, cx| {
                                            this.submit_account(Some("logout"), window, cx)
                                        });
                                    }),
                            ),
                    );
                    if session.can_claim_owner {
                        let entity = entity.clone();
                        page = page.child(
                            Button::new("account-claim-owner")
                                .label("认领服务器所有者")
                                .disabled(busy)
                                .on_click(move |_, window, cx| {
                                    entity.update(cx, |this, cx| this.open_ownership(window, cx));
                                }),
                        );
                    }
                }
                div().w_full().flex_1().min_h_0().child(
                    div()
                        .id("user-settings-scroll")
                        .w_full()
                        .h_full()
                        .overflow_y_scrollbar()
                        .child(div().w_full().p_5().child(page.when(
                            !self.account_notice.is_empty(),
                            |page| {
                                page.child(
                                    div()
                                        .text_sm()
                                        .text_color(color(MUTED))
                                        .child(self.account_notice.clone()),
                                )
                            },
                        ))),
                )
            }
            Modal::Diagnostics => {
                let exporting = self
                    .pending_actions()
                    .any(|p| matches!(p, Pending::ExportDiagnostics));
                div()
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .child(div()
                    .id("diagnostics-scroll")
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .child(div()
                    .w_full()
                    .min_w_0()
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_5()
                    .child(div().text_sm().text_color(color(MUTED)).child("本地配置"))
                    .child(
                        div().text_xs().text_color(color(TEXT)).child(
                            self.preference_error.as_ref().map(|error| format!(
                                "偏好未加载或未保存：{error}。原文件保留，本次修改不保存；修复配置后重启应用。"
                            )).unwrap_or_else(|| format!("偏好格式 v{}", crate::preferences::SCHEMA_VERSION)),
                        ),
                    )
                    .child(
                        Button::new("open-config-directory")
                            .label("定位配置目录")
                            .icon(IconName::Folder)
                            .outline()
                            .tooltip("在文件管理器中显示配置目录；修复后重启应用")
                            .disabled(crate::preferences::directory().is_none_or(|directory| !directory.is_dir()))
                            .on_click(|_, _, cx| {
                                if let Some(directory) = crate::preferences::directory() {
                                    cx.reveal_path(&directory);
                                }
                            }),
                    )
                    .child(
                        div().flex().flex_col().gap_2()
                            .child(Button::new("reset-preferences")
                                .label("重置偏好设置")
                                .outline()
                                .disabled(self.settings_apply.is_some() || self.closing)
                                .on_click({
                                    let entity = entity.clone();
                                    move |_, _, cx| entity.update(cx, |this, cx| {
                                        this.settings_reset_confirm = true;
                                        cx.notify();
                                    })
                                }))
                            .when(self.settings_reset_confirm, |section| {
                                section.child(div().text_xs().text_color(color(MUTED))
                                    .child("恢复设备、声音、提示音、外观和快捷键的默认值；保留服务器、身份、登录和侧栏布局。恢复后点击“应用”生效。"))
                                    .child(div().flex().gap_2()
                                        .child(Button::new("cancel-reset-preferences").label("取消重置").ghost().on_click({
                                            let entity = entity.clone();
                                            move |_, _, cx| entity.update(cx, |this, cx| {
                                                this.settings_reset_confirm = false;
                                                cx.notify();
                                            })
                                        }))
                                        .child(Button::new("confirm-reset-preferences").label("恢复默认值").outline()
                                            .disabled(self.settings_apply.is_some() || self.closing)
                                            .on_click({
                                                let entity = entity.clone();
                                                move |_, window, cx| entity.update(cx, |this, cx| {
                                                    if this.settings_apply.is_some() || this.closing { return; }
                                                    if let Some(draft) = &mut this.settings_draft {
                                                        draft.reset_settings();
                                                        let shortcut = draft.push_to_talk_shortcut.clone();
                                                        theme::apply(draft.theme, Some(window), cx);
                                                        this.shortcut_input.update(cx, |input, cx| input.set_value(shortcut, window, cx));
                                                        this.settings_notice = "已恢复默认草稿，点击应用后生效".into();
                                                    }
                                                    this.settings_reset_confirm = false;
                                                    cx.notify();
                                                })
                                            })))
                            }),
                    )
                    .child(div().w_full().h(px(1.)).bg(color(LINE)))
                    .child(div().text_sm().text_color(color(MUTED)).child("本机诊断"))
                    .child(
                        Button::new("export-diagnostics")
                            .label(if exporting {
                                "正在导出"
                            } else {
                                "导出诊断"
                            })
                            .icon(IconName::ArrowDown)
                            .outline()
                            .disabled(self.core.is_none() || exporting || self.closing)
                            .on_click({
                                let entity = entity.clone();
                                move |_, _, cx| {
                                    entity.update(cx, |this, cx| {
                                        this.diagnostic_error.clear();
                                        this.request(
                                            Command::ExportDiagnostics,
                                            Pending::ExportDiagnostics,
                                        );
                                        cx.notify();
                                    });
                                }
                            }),
                    )
                    .child(div().text_xs().text_color(color(Color::Danger)).child(self.diagnostic_error.clone()))
                    )
                    )
            }
            Modal::About => {
                let info = self.core_info.as_ref();
                let value = |field: fn(&BuildInfo) -> &String| {
                    info.map_or_else(|| "--".into(), |info| field(info).clone())
                };
                div()
                    .w_full()
                    .min_w_0()
                    .h(px(420.))
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("Resona"),
                    )
                    .child(div().w_full().h(px(1.)).bg(color(LINE)))
                    .child(
                        div()
                            .flex()
                            .gap_6()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap_4()
                                    .child(field(
                                        "应用版本",
                                        div().text_sm().child(
                                            resona_client::build_info::BuildInfo::default().version,
                                        ),
                                    ))
                                    .child(field(
                                        "运行平台",
                                        div().text_sm().child(format!(
                                            "{}/{}",
                                            std::env::consts::OS,
                                            std::env::consts::ARCH
                                        )),
                                    )),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap_4()
                                    .child(field(
                                        "提交版本",
                                        div().text_sm().child(
                                            value(|info| &info.commit)
                                                .chars()
                                                .take(12)
                                                .collect::<String>(),
                                        ),
                                    ))
                                    .child(field(
                                        "构建时间",
                                        div().text_sm().child(value(|info| &info.build_time)),
                                    ))
                                    .child(field(
                                        "Rust 运行时",
                                        div().text_sm().child(value(|info| &info.rust_version)),
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(color(Color::Danger))
                            .child(self.build_info_error.clone()),
                    )
                    .child(self.render_updates(&entity))
            }
            _ => unreachable!("non-settings modal"),
        };
        let change_disabled = self.microphone_test.enabled || self.microphone_test.busy;
        div()
            .w(px(780.))
            .max_w_full()
            .h(px(540.))
            .flex()
            .rounded(px(8.))
            .overflow_hidden()
            .border_1()
            .border_color(color(Color::ModalBorder))
            .bg(color(Color::Modal))
            .shadow_lg()
            .child(
                div()
                    .w(rems(148. / 14.))
                    .h_full()
                    .flex_shrink_0()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .bg(color(Color::SidebarShade))
                    .border_r_1()
                    .border_color(color(Color::HighlightOverlay))
                    .child(
                        div()
                            .py_3()
                            .pl_3()
                            .text_lg()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("设置"),
                    )
                    .child(
                        Button::new("settings-nav-user")
                            .child(settings_nav_contents("身份", IconName::User))
                            .compact()
                            .justify_start()
                            .ghost()
                            .selected(matches!(modal, Modal::User))
                            .w_full()
                            .disabled(change_disabled)
                            .on_click({
                                let entity = view.clone();
                                move |_, window, cx| {
                                    entity.update(cx, |this, cx| {
                                        this.clear_account_secrets(window, cx);
                                        this.account_revision =
                                            this.account_revision.wrapping_add(1);
                                        this.account_nickname.update(cx, |input, cx| {
                                            input.set_value(
                                                this.workspace.session.nickname.clone(),
                                                window,
                                                cx,
                                            )
                                        });
                                        this.account_mode = "password";
                                        this.account_notice.clear();
                                        this.modal = Some(Modal::User);
                                        cx.notify();
                                    });
                                }
                            }),
                    )
                    .child(
                        Button::new("settings-nav-devices")
                            .child(settings_nav_contents("设备", IconName::Settings2))
                            .compact()
                            .justify_start()
                            .ghost()
                            .selected(matches!(modal, Modal::Devices))
                            .w_full()
                            .disabled(change_disabled)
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
                    .child(
                        Button::new("settings-nav-audio")
                            .child(settings_nav_contents("声音", VoiceIcon::Headphones))
                            .compact()
                            .justify_start()
                            .ghost()
                            .selected(matches!(modal, Modal::Audio))
                            .w_full()
                            .disabled(change_disabled)
                            .on_click({
                                let entity = view.clone();
                                move |_, _, cx| {
                                    entity.update(cx, |this, cx| {
                                        this.device_menu = None;
                                        this.modal = Some(Modal::Audio);
                                        cx.notify();
                                    });
                                }
                            }),
                    )
                    .child(
                        Button::new("settings-nav-notifications")
                            .child(settings_nav_contents("提示音", VoiceIcon::Volume))
                            .compact()
                            .justify_start()
                            .ghost()
                            .selected(matches!(modal, Modal::Settings))
                            .w_full()
                            .disabled(change_disabled)
                            .on_click({
                                let entity = view.clone();
                                move |_, _, cx| {
                                    entity.update(cx, |this, cx| {
                                        this.device_menu = None;
                                        this.modal = Some(Modal::Settings);
                                        cx.notify();
                                    });
                                }
                            }),
                    )
                    .child(
                        Button::new("settings-nav-appearance")
                            .child(settings_nav_contents("外观", IconName::Palette))
                            .compact()
                            .justify_start()
                            .ghost()
                            .selected(matches!(modal, Modal::Appearance))
                            .w_full()
                            .disabled(change_disabled)
                            .on_click({
                                let entity = view.clone();
                                move |_, _, cx| {
                                    entity.update(cx, |this, cx| {
                                        this.device_menu = None;
                                        this.modal = Some(Modal::Appearance);
                                        cx.notify();
                                    });
                                }
                            }),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("settings-nav-diagnostics")
                            .child(settings_nav_contents("诊断", IconName::CircleCheck))
                            .compact()
                            .justify_start()
                            .ghost()
                            .selected(matches!(modal, Modal::Diagnostics))
                            .w_full()
                            .disabled(change_disabled)
                            .on_click({
                                let entity = view.clone();
                                move |_, _, cx| {
                                    entity.update(cx, |this, cx| {
                                        this.device_menu = None;
                                        this.modal = Some(Modal::Diagnostics);
                                        cx.notify();
                                    });
                                }
                            }),
                    )
                    .child(
                        Button::new("settings-nav-about")
                            .child(settings_nav_contents("关于", IconName::Info))
                            .compact()
                            .justify_start()
                            .ghost()
                            .selected(matches!(modal, Modal::About))
                            .w_full()
                            .disabled(change_disabled)
                            .on_click({
                                let entity = view.clone();
                                move |_, _, cx| {
                                    entity.update(cx, |this, cx| {
                                        this.device_menu = None;
                                        this.modal = Some(Modal::About);
                                        this.request(
                                            Command::GetUpdateStatus,
                                            Pending::Update(UpdateAction::GetUpdateStatus),
                                        );
                                        if this.core_info.is_none() && this.core.is_some() {
                                            this.request(Command::GetCoreInfo, Pending::CoreInfo);
                                        }
                                        cx.notify();
                                    });
                                }
                            }),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .h(px(60.))
                            .flex_shrink_0()
                            .px_5()
                            .border_b_1()
                            .border_color(color(LINE))
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(div().flex_1().min_w_0().child(modal_title(match modal {
                                Modal::Devices => "设备",
                                Modal::Audio => "声音",
                                Modal::Settings => "提示音",
                                Modal::Appearance => "外观",
                                Modal::Diagnostics => "诊断",
                                Modal::User
                                    if self.workspace.connected()
                                        && self.workspace.session.account_uid.is_empty() =>
                                {
                                    if self.account_mode == "register" {
                                        "注册"
                                    } else {
                                        "登录"
                                    }
                                }
                                Modal::User => "身份",
                                _ => "关于",
                            })))
                            .when(
                                audio_page && (self.audio_settings_pending || self.voice.busy),
                                |s| {
                                    s.child(
                                        div().text_xs().text_color(color(MUTED)).child("应用中"),
                                    )
                                },
                            )
                            .child(
                                Button::new("close-settings")
                                    .icon(IconName::Close)
                                    .ghost()
                                    .tooltip("关闭设置")
                                    .on_click({
                                        let entity = view.clone();
                                        move |_, window, cx| {
                                            entity.update(cx, |this, cx| {
                                                this.close_modal(window, cx)
                                            });
                                        }
                                    }),
                            ),
                    )
                    .child(card)
                    .when(
                        !matches!(modal, Modal::User) || self.settings_discard,
                        |panel| {
                            panel.child(
                                div()
                                    .h(px(60.))
                                    .flex_shrink_0()
                                    .px_4()
                                    .border_t_1()
                                    .border_color(color(LINE))
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_xs()
                                            .text_color(color(AMBER))
                                            .child(if self.settings_discard {
                                                "放弃未应用的修改？".to_owned()
                                            } else {
                                                if self.settings_notice.is_empty()
                                                    && self.preference_error.is_some()
                                                {
                                                    "偏好处于保护状态，本次修改不保存；详情见诊断"
                                                        .into()
                                                } else {
                                                    self.settings_notice.clone()
                                                }
                                            }),
                                    )
                                    .child(
                                        Button::new("cancel-settings")
                                            .label(if self.settings_discard {
                                                "放弃修改"
                                            } else {
                                                "取消"
                                            })
                                            .ghost()
                                            .disabled(self.settings_apply.is_some())
                                            .on_click({
                                                let entity = view.clone();
                                                move |_, window, cx| {
                                                    entity.update(cx, |this, cx| {
                                                        this.settings_draft =
                                                            this.settings_baseline.clone();
                                                        theme::apply(
                                                            this.preferences.theme,
                                                            Some(window),
                                                            cx,
                                                        );
                                                        this.close_modal(window, cx);
                                                    });
                                                }
                                            }),
                                    )
                                    .child(
                                        Button::new("apply-settings")
                                            .label(if self.settings_discard {
                                                "继续编辑"
                                            } else {
                                                "应用"
                                            })
                                            .primary()
                                            .disabled(
                                                !self.settings_discard
                                                    && (!self.settings_dirty()
                                                        || self.settings_apply.is_some()
                                                        || (self.settings_needs_voice_update()
                                                            && (self.global_gain_busy()
                                                                || self.is_busy()
                                                                || matches!(
                                                                    self.workspace
                                                                        .session
                                                                        .mode
                                                                        .as_str(),
                                                                    "connecting"
                                                                        | "reconnecting"
                                                                        | "disconnecting"
                                                                )))),
                                            )
                                            .on_click({
                                                let entity = view.clone();
                                                move |_, _, cx| {
                                                    entity.update(cx, |this, cx| {
                                                        if this.settings_discard {
                                                            this.settings_discard = false;
                                                            cx.notify();
                                                        } else {
                                                            this.apply_settings(cx);
                                                        }
                                                    });
                                                }
                                            }),
                                    ),
                            )
                        },
                    ),
            )
    }
}

fn voice_operation_applied(voice: &VoiceState, generation: u64, operation: u64) -> bool {
    !voice.busy
        && voice.error.is_empty()
        && voice.generation == generation
        && voice.operation == operation
        && voice.applied_operation == operation
}

fn apply_preferences(preferences: &Preferences, voice: &mut VoiceState) {
    voice.auto_unmute_on_connect = preferences.auto_unmute_on_connect;
    voice.volume = preferences.playback_volume.min(794);
    voice.input_gain = preferences.input_gain.min(200);
    voice.activation_mode = preferences.activation_mode.clone();
    voice.vad_threshold_db = preferences.vad_threshold_db;
    voice.processing = preferences.processing.clone();
    voice.ducking = preferences.ducking;
    voice.input_device_id = preferences.input_device_id.clone();
    voice.output_device_id = preferences.output_device_id.clone();
}

fn settings_nav_contents(label: &'static str, icon: impl IconNamed) -> AnyElement {
    div()
        .w_full()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .w(rems(20. / 14.))
                .flex_shrink_0()
                .flex()
                .justify_center()
                .child(
                    svg()
                        .path(icon.path())
                        .size(rems(16. / 14.))
                        .text_color(color(MUTED)),
                ),
        )
        .child(div().text_sm().child(label))
        .into_any_element()
}

fn account_form_action(logged: bool, mode: &str) -> &str {
    if logged && mode != "change_password" {
        "update_profile"
    } else {
        mode
    }
}

#[cfg(test)]
mod tests {
    use super::{VoiceState, voice_operation_applied, voice_state_current};

    #[test]
    fn applying_reset_preferences_never_changes_current_voice_mutes() {
        let mut voice = super::VoiceState {
            muted: true,
            deafened: true,
            ..Default::default()
        };
        super::apply_preferences(&super::Preferences::default(), &mut voice);
        assert!(voice.muted);
        assert!(voice.deafened);
        assert!(voice.auto_unmute_on_connect);
    }

    #[test]
    fn settings_wait_for_matching_applied_operation_and_ignore_old_voice_events() {
        let current = VoiceState {
            generation: 4,
            operation: 12,
            applied_operation: 11,
            busy: true,
            ..VoiceState::default()
        };
        let stale = VoiceState {
            generation: 4,
            operation: 11,
            applied_operation: 11,
            ..VoiceState::default()
        };
        assert!(!voice_state_current(&stale, &current));
        assert!(!voice_operation_applied(&current, 4, 12));
        let querying_early = VoiceState {
            busy: false,
            ..current.clone()
        };
        assert!(!voice_operation_applied(&querying_early, 4, 12));
        let confirmed = VoiceState {
            applied_operation: 12,
            ..querying_early
        };
        assert!(voice_operation_applied(&confirmed, 4, 12));
        assert!(!voice_operation_applied(&confirmed, 3, 12));
        assert!(!voice_operation_applied(&confirmed, 4, 11));
        assert!(!voice_state_current(&stale, &current));
    }
}
