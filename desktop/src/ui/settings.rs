mod account;
mod audio;
mod general;

use super::{modals::modal_title, *};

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
            Modal::Settings => self.render_notification_settings(entity.clone()),
            Modal::Appearance => self.render_appearance_settings(entity.clone()),
            Modal::User => self.render_user_settings(entity.clone()),
            Modal::Diagnostics => self.render_diagnostics_settings(entity.clone()),
            Modal::About => self.render_about_settings(entity.clone()),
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
