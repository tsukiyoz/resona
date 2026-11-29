use super::*;

#[derive(Clone)]
pub(super) enum Modal {
    Kick {
        target: UserPlaybackTarget,
        nickname: String,
    },
    Channel {
        session: String,
        id: String,
        delete: bool,
    },
    Ownership {
        session: String,
    },
    Server {
        editing_id: String,
    },
    Password {
        server_id: String,
    },
    Delete {
        server_id: String,
    },
    Duplicate {
        message_id: String,
    },
    Settings,
    Devices,
    Audio,
    Appearance,
    Diagnostics,
    User,
    About,
}

impl ResonaApp {
    pub(super) fn open_server_form(
        &mut self,
        profile: Option<ServerProfile>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.server_form_revision = self.server_form_revision.wrapping_add(1);
        self.server_error.clear();
        let profile = profile.unwrap_or_else(|| ServerProfile {
            nickname: "Resona".into(),
            ..Default::default()
        });
        self.server_password_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.set_masked(true, window, cx);
            input.set_placeholder(
                if profile.id.is_empty() {
                    "服务器连接密码"
                } else {
                    "输入新密码；留空保留已保存密码"
                },
                window,
                cx,
            );
        });
        self.name_input
            .update(cx, |input, cx| input.set_value(profile.name, window, cx));
        self.address_input
            .update(cx, |input, cx| input.set_value(profile.address, window, cx));
        self.nickname_input.update(cx, |input, cx| {
            input.set_value(profile.nickname, window, cx)
        });
        self.modal = Some(Modal::Server {
            editing_id: profile.id,
        });
        self.name_input
            .update(cx, |input, cx| input.focus(window, cx));
    }

    pub(super) fn open_password(
        &mut self,
        server_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.server_password_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.password_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.modal = Some(Modal::Password { server_id });
        self.password_input
            .update(cx, |input, cx| input.focus(window, cx));
    }

    pub(super) fn ownership_matches(&self, session: &str, revision: u64) -> bool {
        ownership_response_current(
            &self.workspace,
            self.modal.as_ref(),
            self.closing,
            self.ownership_revision,
            session,
            revision,
        )
    }

    pub(super) fn channel_matches(&self, session: &str, revision: u64) -> bool {
        channel_response_current(
            &self.workspace,
            self.modal.as_ref(),
            self.closing,
            self.channel_revision,
            session,
            revision,
        )
    }

    pub(super) fn open_channel_form(
        &mut self,
        session: String,
        id: String,
        delete: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.closing
            || self.resources_blocked()
            || self.channel_pending()
            || !self.workspace.connected()
            || !self.workspace.session.can_manage_channels
            || session != self.workspace.session.id
        {
            return;
        }
        let channel = self
            .workspace
            .channels
            .iter()
            .find(|ch| ch.id == id)
            .cloned();
        if !id.is_empty() && channel.is_none() {
            self.error = "频道已不存在".into();
            cx.notify();
            return;
        }
        if delete
            && channel
                .as_ref()
                .is_none_or(|ch| ch.is_default || ch.members != 0)
        {
            self.error = "默认频道或有成员的频道不能删除".into();
            cx.notify();
            return;
        }
        self.close_modal(window, cx);
        if let Some(channel) = channel {
            self.channel_admin_only = channel.admin_only;
            let bitrate = if channel.bitrate == 0 {
                48000
            } else {
                channel.bitrate
            };
            self.channel_audio_preset = if [20000, 32000, 48000].contains(&bitrate) {
                bitrate
            } else {
                0
            };
            self.channel_bitrate_input.update(cx, |input, cx| {
                input.set_value((bitrate / 1000).to_string(), window, cx)
            });
            self.channel_name_input
                .update(cx, |input, cx| input.set_value(channel.name, window, cx));
            self.channel_description_input.update(cx, |input, cx| {
                input.set_value(channel.description, window, cx)
            });
        }
        self.modal = Some(Modal::Channel {
            session,
            id,
            delete,
        });
        if !delete {
            self.channel_name_input
                .update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    pub(super) fn submit_channel(&mut self, cx: &mut Context<Self>) {
        if self.resources_blocked() {
            return;
        }
        let Some(Modal::Channel {
            session,
            id,
            delete,
        }) = self.modal.clone()
        else {
            return;
        };
        if !self.channel_matches(&session, self.channel_revision) || self.channel_pending() {
            return;
        }
        if !id.is_empty() {
            let target = self.workspace.channels.iter().find(|ch| ch.id == id);
            if target.is_none()
                || (delete && target.is_some_and(|ch| ch.is_default || ch.members != 0))
            {
                self.channel_error = "频道已不存在，或当前不允许删除".into();
                cx.notify();
                return;
            }
        }
        let name = self.channel_name_input.read(cx).value().trim().to_owned();
        let description = self.channel_description_input.read(cx).value().to_string();
        if !delete
            && (name.is_empty()
                || name.chars().count() > 100
                || name.chars().any(char::is_control)
                || description.len() > 1024
                || description.contains('\0'))
        {
            self.channel_error = "名称须为 1–100 个字符，描述最多 1024 字节".into();
            cx.notify();
            return;
        }
        self.channel_error.clear();
        let bitrate = if !delete && self.workspace.session.can_configure_channel_audio {
            match channel_bitrate(
                self.channel_audio_preset,
                self.channel_bitrate_input.read(cx).value().as_ref(),
            ) {
                Some(value) => value,
                None => {
                    self.channel_error = "目标码率须为 16–64 kbps 的整数".into();
                    cx.notify();
                    return;
                }
            }
        } else {
            0
        };
        self.request(if delete { "DeleteChannel" } else if id.is_empty() { "CreateChannel" } else { "UpdateChannel" },
            json!({"sessionID": session, "channelID": id, "name": name, "description": description, "bitrate": bitrate, "adminOnly": self.channel_admin_only}),
            Pending::ChannelMutation { session, revision: self.channel_revision });
        cx.notify();
    }

    fn claim_owner_pending(&self) -> bool {
        ownership_pending(self.pending_actions(), &self.workspace.session.id)
    }

    pub(super) fn open_ownership(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.resources_blocked()
            || !self.workspace.connected()
            || (self.workspace.session.server_role.is_empty()
                && !self.workspace.session.can_claim_owner)
        {
            return;
        }
        self.close_modal(window, cx);
        if self.modal.is_some() {
            return;
        }
        self.modal = Some(Modal::Ownership {
            session: self.workspace.session.id.clone(),
        });
        if self.workspace.session.can_claim_owner {
            self.claim_input
                .update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    pub(super) fn claim_owner(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.resources_blocked() {
            return;
        }
        let Some(Modal::Ownership { session }) = self.modal.clone() else {
            return;
        };
        if !self.ownership_matches(&session, self.ownership_revision)
            || !self.workspace.session.can_claim_owner
            || self.claim_owner_pending()
        {
            return;
        }
        let token = self.claim_input.read(cx).unmask_value().to_string();
        if token.trim().is_empty() {
            self.ownership_error = "请输入所有者认领码".into();
            cx.notify();
            return;
        }
        self.claim_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.ownership_error.clear();
        self.request(
            "ClaimServerOwner",
            json!({"sessionID": session, "token": token}),
            Pending::ClaimOwner {
                session,
                revision: self.ownership_revision,
            },
        );
        cx.notify();
    }

    pub(super) fn close_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_reset_confirm = false;
        if matches!(
            self.modal,
            Some(
                Modal::Devices
                    | Modal::Audio
                    | Modal::Settings
                    | Modal::Appearance
                    | Modal::Diagnostics
                    | Modal::User
                    | Modal::About
            )
        ) {
            if self.settings_apply.is_some() {
                return;
            }
            if self.settings_dirty() {
                self.settings_discard = true;
                cx.notify();
                return;
            }
            self.settings_draft = None;
            self.settings_baseline = None;
            self.settings_discard = false;
        }
        self.channel_audio_preset = 32000;
        self.channel_admin_only = false;
        self.channel_bitrate_input
            .update(cx, |input, cx| input.set_value("32", window, cx));
        self.channel_revision = self.channel_revision.wrapping_add(1);
        self.channel_error.clear();
        self.channel_name_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.channel_description_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.claim_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.ownership_error.clear();
        self.ownership_revision = self.ownership_revision.wrapping_add(1);
        if matches!(
            self.modal,
            Some(
                Modal::Devices
                    | Modal::Audio
                    | Modal::Settings
                    | Modal::Appearance
                    | Modal::Diagnostics
                    | Modal::User
                    | Modal::About
            )
        ) && (self.microphone_test.enabled || self.microphone_test.busy)
        {
            self.configure_microphone_test(false, cx);
        }
        self.device_menu = None;
        let cancel_connect = matches!(&self.modal, Some(Modal::Password { .. }))
            && (self.workspace.session.mode == "connecting"
                || self
                    .pending_actions()
                    .any(|pending| matches!(pending, Pending::Connect(_, _, _))));
        if cancel_connect {
            let server_id = match &self.modal {
                Some(Modal::Password { server_id }) => server_id.clone(),
                _ => unreachable!(),
            };
            self.cancel_connection(&server_id, cx);
        }
        self.password_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.server_password_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.clear_account_secrets(window, cx);
        self.account_notice.clear();
        self.account_revision = self.account_revision.wrapping_add(1);
        self.modal = None;
        self.modal_visible = false;
        self.connect_error.clear();
        self.focus.focus(window, cx);
        cx.notify();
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
        let params = json!({"sessionID":self.workspace.session.id, "action":command.action,
            "username":command.username, "password":command.password.as_str(),
            "newPassword":command.new_password.as_str(), "token":command.token.as_str(),
            "nickname":command.nickname});
        self.clear_account_secrets(window, cx);
        self.account_notice.clear();
        self.request(
            "AccountCommand",
            params,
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

    pub(super) fn dismiss_modal(
        &mut self,
        _: &DismissModal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if cx.stop_active_drag(window) {
            self.channel_drag = None;
            cx.notify();
        } else if self.modal.is_some() {
            self.close_modal(window, cx);
        } else if self.device_menu.take().is_some() {
            self.focus.focus(window, cx);
            cx.notify();
        } else if self.pending_actions().any(|pending| {
            matches!(
                pending,
                Pending::VoicePreferences {
                    connect: Some(_),
                    ..
                } | Pending::Credential(_, _)
            )
        }) {
            self.connect_revision = self.connect_revision.wrapping_add(1);
            cx.notify();
        } else {
            cx.propagate();
        }
    }

    pub(super) fn save_server(&mut self, cx: &mut Context<Self>) {
        if self.closing || self.is_busy() {
            return;
        }
        let editing_id = match &self.modal {
            Some(Modal::Server { editing_id }) => editing_id.clone(),
            _ => return,
        };
        let skip_password_storage = self
            .workspace
            .servers
            .iter()
            .find(|server| server.id == editing_id)
            .is_some_and(|server| server.skip_password_storage);
        let profile = ServerProfile {
            certificate_fingerprint: None,
            protocol: "resona-noise".into(),
            server_public_key: self
                .workspace
                .servers
                .iter()
                .find(|server| server.id == editing_id)
                .map(|server| server.server_public_key.clone())
                .unwrap_or_default(),
            id: editing_id,
            name: self.name_input.read(cx).value().to_string(),
            address: self.address_input.read(cx).value().to_string(),
            nickname: self.nickname_input.read(cx).value().to_string(),
            skip_password_storage,
        };
        let password = self
            .server_password_input
            .read(cx)
            .unmask_value()
            .to_string();
        self.server_error.clear();
        self.request(
            "SaveServer",
            json!({"profile": profile, "password": password}),
            Pending::SaveServer(self.server_form_revision),
        );
        cx.notify();
    }

    pub(super) fn connect_with_password(&mut self, server_id: String, cx: &mut Context<Self>) {
        if self.closing
            || self.is_busy()
            || !matches!(&self.modal, Some(Modal::Password { server_id: current }) if current == &server_id)
        {
            return;
        }
        self.connect_error.clear();
        let password = self.password_input.read(cx).unmask_value().to_string();
        let remember = self.remember_password && self.capabilities.secure_password_storage;
        self.request(
            "ConnectServerWithPassword",
            json!({"id": server_id, "password": password, "remember": remember}),
            Pending::Connect(server_id, true, self.connect_revision),
        );
        cx.notify();
    }

    pub(super) fn sync_modal_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_some() && !self.modal_visible {
            let view = cx.entity().downgrade();
            // Wait for the modal's focus tree so an explicitly focused input is preserved.
            window.on_next_frame(move |window, cx| {
                if let Some(view) = view.upgrade() {
                    view.update(cx, |this, cx| {
                        if this.modal.is_some() && !this.modal_focus.contains_focused(window, cx) {
                            this.modal_focus.focus(window, cx);
                        }
                    });
                }
            });
        }
        self.modal_visible = self.modal.is_some();
    }

    pub(super) fn render_modal(&self, view: &Entity<Self>) -> Option<AnyElement> {
        let modal = self.modal.clone()?;
        let settings_page = matches!(
            modal,
            Modal::Devices
                | Modal::Audio
                | Modal::Settings
                | Modal::Appearance
                | Modal::Diagnostics
                | Modal::User
                | Modal::About
        );
        let audio_page = matches!(modal, Modal::Devices | Modal::Audio);
        let entity = view.clone();
        let card = match modal.clone() {
            Modal::Kick { target, nickname } => {
                let cancel = view.clone();
                let confirm = view.clone();
                div().child(
                    div()
                        .w(px(380.))
                        .p_5()
                        .rounded(px(7.))
                        .border_1()
                        .border_color(color(LINE))
                        .bg(color(PANEL_2))
                        .shadow_lg()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .child(modal_title("踢出服务器"))
                        .child(
                            div()
                                .text_sm()
                                .child(format!("将「{nickname}」踢出服务器？对方可手动重新连接。")),
                        )
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap_2()
                                .child(Button::new("cancel-kick").label("取消").ghost().on_click(
                                    move |_, window, cx| {
                                        cancel.update(cx, |this, cx| this.close_modal(window, cx));
                                    },
                                ))
                                .child(
                                    Button::new("confirm-kick")
                                        .label("踢出")
                                        .primary()
                                        .disabled(!can_moderate_user(&self.workspace, &target))
                                        .on_click(move |_, window, cx| {
                                            confirm.update(cx, |this, cx| {
                                                this.close_modal(window, cx);
                                                this.moderate_user(target.clone(), "kick", "", cx);
                                            });
                                        }),
                                ),
                        ),
                )
            }
            Modal::Channel { id, delete, .. } => {
                let pending = self.channel_pending();
                let audio_entity = entity.clone();
                let audio_session = self.workspace.session.id.clone();
                let audio_channel = id.clone();
                let audio_revision = self.channel_revision;
                let close = entity.clone();
                let target = self.workspace.channels.iter().find(|ch| ch.id == id);
                let unavailable = !id.is_empty()
                    && (target.is_none()
                        || (delete && target.is_some_and(|ch| ch.is_default || ch.members != 0)));
                div().child(
                    div()
                        .id("channel-management-panel")
                        .w(px(440.))
                        .max_h(px(480.))
                        .overflow_y_scrollbar()
                        .p_5()
                        .rounded(px(7.))
                        .border_1()
                        .border_color(color(LINE))
                        .bg(color(PANEL_2))
                        .shadow_lg()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .child(modal_title(if delete {
                            "删除频道"
                        } else if id.is_empty() {
                            "新建频道"
                        } else {
                            "编辑频道"
                        }))
                        .when(delete, |card| {
                            card.child(div().text_sm().child(format!(
                                "确认删除频道「{}」？",
                                target.map(|ch| ch.name.as_str()).unwrap_or("已删除")
                            )))
                        })
                        .when(!delete, |card| {
                            card.child(div().text_xs().text_color(color(MUTED)).child("名称"))
                                .child(
                                    Input::new(&self.channel_name_input)
                                        .disabled(pending || unavailable),
                                )
                                .child(div().text_xs().text_color(color(MUTED)).child("描述"))
                                .child(
                                    Textarea::new(&self.channel_description_input)
                                        .h(px(110.))
                                        .disabled(pending || unavailable),
                                )
                        })
						.when(!delete, |card| {
							let entity = view.clone();
							let session = self.workspace.session.id.clone();
							let channel = id.clone();
							let revision = self.channel_revision;
							card.child(Checkbox::new("channel-admin-only").label("仅管理员可主动进入").checked(self.channel_admin_only)
								.disabled(pending || unavailable || target.is_some_and(|ch| ch.is_default))
								.on_click(move |checked, _, cx| { entity.update(cx, |this,cx| {
									if this.channel_matches(&session, revision) && !this.channel_pending()
										&& matches!(&this.modal, Some(Modal::Channel { id, delete:false,.. }) if id == &channel)
										&& !this.workspace.channels.iter().any(|ch| ch.id == channel && ch.is_default) {
										this.channel_admin_only = *checked; cx.notify();
									}
								}); }))
						})
                        .when(
                            !delete && self.workspace.session.can_configure_channel_audio,
                            |card| {
                                card.child(field(
                                    "音质",
                                    Button::new("channel-audio-preset")
                                        .label(match self.channel_audio_preset {
                                            20000 => "省流 · 20 kbps",
                                            32000 => "游戏语音 · 32 kbps",
                                            48000 => "高清语音 · 48 kbps",
                                            _ => "自定义",
                                        })
                                        .icon(IconName::ChevronDown)
                                        .disabled(pending || unavailable || self.resources_blocked())
                                        .dropdown_menu(move |mut menu, _, _| {
                                            for (label, value) in [
                                                ("省流 · 20 kbps", 20000),
                                                ("游戏语音 · 32 kbps", 32000),
                                                ("高清语音 · 48 kbps", 48000),
                                                ("自定义", 0),
                                            ] {
                                                let entity = audio_entity.clone();
                                                let session = audio_session.clone();
                                                let channel = audio_channel.clone();
                                                menu =
                                                    menu.item(PopupMenuItem::new(label).on_click(
                                                        move |_, _, cx| {
                                                            entity.update(cx, |this, cx| {
                                                                if this.channel_pending()
                                                                    || !this.channel_matches(&session, audio_revision)
                                                                    || !this.workspace.session.can_configure_channel_audio
                                                                    || !matches!(&this.modal, Some(Modal::Channel { id, delete: false, .. }) if *id == channel)
                                                                    || (!channel.is_empty() && !this.workspace.channels.iter().any(|ch| ch.id == channel))
                                                                {
                                                                    return;
                                                                }
                                                                this.channel_audio_preset = value;
                                                                this.channel_error.clear();
                                                                cx.notify();
                                                            });
                                                        },
                                                    ));
                                            }
                                            menu
                                        }),
                                ))
                                .when(
                                    self.channel_audio_preset == 0,
                                    |card| {
                                        card.child(field(
                                            "目标码率 (kbps)",
                                            Input::new(&self.channel_bitrate_input)
                                                .disabled(pending || unavailable),
                                        ))
                                    },
                                )
                            },
                        )
                        .when(
                            !delete && !self.workspace.session.can_configure_channel_audio,
                            |card| {
                                card.child(
                                    div()
                                        .text_xs()
                                        .text_color(color(MUTED))
                                        .child("服务器不支持音质设置"),
                                )
                            },
                        )
                        .when(unavailable, |card| {
                            card.child(
                                div()
                                    .text_sm()
                                    .text_color(color(RED))
                                    .child("频道已不存在，或当前不允许删除"),
                            )
                        })
                        .when(!self.channel_error.is_empty(), |card| {
                            card.child(
                                div()
                                    .text_sm()
                                    .text_color(color(RED))
                                    .child(self.channel_error.clone()),
                            )
                        })
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("close-channel-form")
                                        .label(if pending { "关闭" } else { "取消" })
                                        .ghost()
                                        .on_click(move |_, window, cx| {
                                            close.update(cx, |this, cx| {
                                                this.close_modal(window, cx)
                                            });
                                        }),
                                )
                                .child(
                                    Button::new("submit-channel-form")
                                        .label(if pending {
                                            "处理中…"
                                        } else if delete {
                                            "删除"
                                        } else {
                                            "保存"
                                        })
                                        .primary()
                                        .disabled(pending || unavailable)
                                        .on_click(move |_, _, cx| {
                                            entity.update(cx, |this, cx| this.submit_channel(cx));
                                        }),
                                ),
                        ),
                )
            }
            Modal::Ownership { .. } => {
                let pending =
                    self.claim_owner_pending() && self.workspace.session.server_role != "owner";
                let role = server_role_label(&self.workspace.session.server_role);
                div().child(
                    div()
                        .id("server-ownership-panel")
                        .w(px(440.))
                        .max_h(px(500.))
                        .overflow_y_scrollbar()
                        .p_5()
                        .rounded(px(7.))
                        .border_1()
                        .border_color(color(LINE))
                        .bg(color(PANEL_2))
                        .shadow_lg()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .child(modal_title("服务器身份与权限"))
                        .child(
                            div()
                                .text_sm()
                                .truncate()
                                .child(self.workspace.session.server_name.clone()),
                        )
                        .child(div().text_sm().child(format!("当前角色：{role}")))
                        .child(div().text_xs().text_color(color(MUTED)).child("身份 ID"))
                        .child(
                            div()
                                .text_size(rems(10. / 14.))
                                .child(
                                    div().child(
                                        self.workspace
                                            .session
                                            .identity_uid
                                            .chars()
                                            .take(32)
                                            .collect::<String>(),
                                    ),
                                )
                                .child(
                                    div().child(
                                        self.workspace
                                            .session
                                            .identity_uid
                                            .chars()
                                            .skip(32)
                                            .collect::<String>(),
                                    ),
                                ),
                        )
                        .when(self.workspace.session.can_claim_owner, |card| {
                            card.child(Input::new(&self.claim_input).disabled(pending))
                        })
                        .when(pending, |card| {
                            card.child(
                                div()
                                    .text_sm()
                                    .text_color(color(MUTED))
                                    .child("正在确认所有权…"),
                            )
                        })
                        .when(!self.ownership_error.is_empty(), |card| {
                            card.child(
                                div()
                                    .text_sm()
                                    .text_color(color(RED))
                                    .child(self.ownership_error.clone()),
                            )
                        })
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("close-ownership")
                                        .label("关闭")
                                        .ghost()
                                        .on_click({
                                            let entity = entity.clone();
                                            move |_, window, cx| {
                                                entity.update(cx, |this, cx| {
                                                    this.close_modal(window, cx)
                                                });
                                            }
                                        }),
                                )
                                .when(self.workspace.session.can_claim_owner, |row| {
                                    row.child(
                                        Button::new("claim-owner")
                                            .label("认领所有者")
                                            .primary()
                                            .disabled(pending || self.resources_blocked())
                                            .on_click(move |_, window, cx| {
                                                entity.update(cx, |this, cx| {
                                                    this.claim_owner(window, cx)
                                                });
                                            }),
                                    )
                                }),
                        ),
                )
            }
            Modal::Devices => self.render_audio_settings(view, true),
            Modal::Audio => self.render_audio_settings(view, false),
            Modal::Server { editing_id } => {
                let editing = !editing_id.is_empty();
                div().child(
                    div()
                        .id("server-profile-form")
                        .w(px(440.))
                        .max_h(px(500.))
                        .overflow_y_scrollbar()
                        .p_5()
                        .rounded(px(7.))
                        .border_1()
                        .border_color(color(LINE))
                        .bg(color(PANEL_2))
                        .shadow_lg()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .child(modal_title(if editing {
                            "编辑服务器"
                        } else {
                            "添加服务器"
                        }))
                        .when(!self.server_error.is_empty(), |card| {
                            card.child(
                                div()
                                    .p_3()
                                    .rounded(px(5.))
                                    .bg(color(Color::DangerSurface))
                                    .text_xs()
                                    .text_color(color(RED))
                                    .child(self.server_error.clone()),
                            )
                        })
                        .child(field("名称", Input::new(&self.name_input)))
                        .child(field("地址", Input::new(&self.address_input)))
                        .child(field("昵称", Input::new(&self.nickname_input)))
                        .child(field(
                            "服务器密码",
                            Input::new(&self.server_password_input).mask_toggle(),
                        ))
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("cancel-server-form")
                                        .label("取消")
                                        .ghost()
                                        .on_click({
                                            let entity = entity.clone();
                                            move |_, window, cx| {
                                                entity.update(cx, |this, cx| {
                                                    this.close_modal(window, cx)
                                                })
                                            }
                                        }),
                                )
                                .child(
                                    Button::new("save-server")
                                        .label("保存")
                                        .primary()
                                        .disabled(self.is_busy())
                                        .on_click(move |_, _, cx| {
                                            entity.update(cx, |this, cx| this.save_server(cx))
                                        }),
                                ),
                        ),
                )
            }
            Modal::Password { server_id } => {
                let name = self
                    .workspace
                    .servers
                    .iter()
                    .find(|s| s.id == server_id)
                    .map(|s| s.name.clone())
                    .unwrap_or_else(|| "服务器".into());
                div()
                    .w(px(420.))
                    .p_5()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(color(LINE))
                    .bg(color(PANEL_2))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(modal_title(format!("连接 {name}")))
                    .when(!self.connect_error.is_empty(), |c| {
                        c.child(
                            div()
                                .p_3()
                                .rounded(px(5.))
                                .bg(color(Color::DangerSurface))
                                .text_xs()
                                .text_color(color(RED))
                                .child(self.connect_error.clone()),
                        )
                    })
                    .child(field(
                        "服务器密码",
                        Input::new(&self.password_input).mask_toggle(),
                    ))
                    .child(
                        Checkbox::new("remember-password")
                            .label("记住密码")
                            .checked(self.remember_password)
                            .disabled(!self.capabilities.secure_password_storage)
                            .on_click({
                                let entity = entity.clone();
                                move |remember, _, cx| {
                                    entity.update(cx, |this, cx| {
                                        this.remember_password = *remember;
                                        cx.notify();
                                    })
                                }
                            }),
                    )
                    .when(!self.capabilities.secure_password_storage, |c| {
                        c.child(
                            div()
                                .text_xs()
                                .text_color(color(AMBER))
                                .child("此平台暂不保存密码，本次连接仍可使用输入的密码。"),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .items_center()
                            .child(
                                Button::new("forget-password")
                                    .label("忘记密码")
                                    .danger()
                                    .outline()
                                    .on_click({
                                        let entity = entity.clone();
                                        let id = server_id.clone();
                                        move |_, _, cx| {
                                            entity.update(cx, |this, cx| {
                                                this.request(
                                                    "ForgetServerPassword",
                                                    json!({"id": id.clone()}),
                                                    Pending::Workspace("ForgetServerPassword"),
                                                );
                                                cx.notify();
                                            })
                                        }
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(
                                        Button::new("cancel-password")
                                            .label("取消")
                                            .ghost()
                                            .on_click({
                                                let entity = entity.clone();
                                                move |_, window, cx| {
                                                    entity.update(cx, |this, cx| {
                                                        this.close_modal(window, cx)
                                                    })
                                                }
                                            }),
                                    )
                                    .child(
                                        Button::new("connect-password")
                                            .label("连接")
                                            .primary()
                                            .disabled(self.is_busy())
                                            .on_click(move |_, _, cx| {
                                                entity.update(cx, |this, cx| {
                                                    this.connect_with_password(
                                                        server_id.clone(),
                                                        cx,
                                                    )
                                                })
                                            }),
                                    ),
                            ),
                    )
            }
            Modal::Delete { server_id } => {
                let deleting = self.pending_actions().any(
                    |pending| matches!(pending, Pending::DeleteServer(id) if id == &server_id),
                );
                let name = self
                    .workspace
                    .servers
                    .iter()
                    .find(|s| s.id == server_id)
                    .map(|s| s.name.clone())
                    .unwrap_or_else(|| "此服务器".into());
                div()
                    .w(px(390.))
                    .p_5()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(color(LINE))
                    .bg(color(PANEL_2))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(modal_title("删除服务器书签"))
                    .child(div().text_sm().text_color(color(MUTED)).child(format!(
                        "将删除“{name}”及其已保存密码、本地登录凭据。此操作无法撤销。"
                    )))
                    .when(deleting, |card| {
                        card.child(
                            div()
                                .text_xs()
                                .text_color(color(MUTED))
                                .child("正在清理本地凭据并删除书签。关闭此窗口不会取消操作。"),
                        )
                    })
                    .when(!self.server_error.is_empty(), |card| {
                        card.child(
                            div()
                                .text_xs()
                                .text_color(color(RED))
                                .child(format!("删除未完成，书签已保留。{}", self.server_error)),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                Button::new("cancel-delete")
                                    .label(if deleting { "关闭" } else { "取消" })
                                    .ghost()
                                    .on_click({
                                        let entity = entity.clone();
                                        move |_, window, cx| {
                                            entity
                                                .update(cx, |this, cx| this.close_modal(window, cx))
                                        }
                                    }),
                            )
                            .child(
                                Button::new("confirm-delete")
                                    .label(if deleting {
                                        "正在删除…"
                                    } else {
                                        "删除"
                                    })
                                    .danger()
                                    .disabled(self.is_busy() || self.core.is_none())
                                    .on_click(move |_, _, cx| {
                                        entity.update(cx, |this, cx| {
                                            this.server_error.clear();
                                            this.request(
                                                "DeleteServer",
                                                json!({"id": server_id.clone()}),
                                                Pending::DeleteServer(server_id.clone()),
                                            );
                                            cx.notify();
                                        })
                                    }),
                            ),
                    )
            }
            Modal::Duplicate { message_id } => {
                let cancel_entity = entity.clone();
                div()
                    .w(px(410.))
                    .p_5()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(color(LINE))
                    .bg(color(PANEL_2))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(modal_title("确认重复消息"))
                    .child(
                        div()
                            .text_sm()
                            .text_color(color(MUTED))
                            .child("上一条相同消息的发送结果未知，继续可能产生重复消息。"),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                Button::new("cancel-duplicate")
                                    .label("取消")
                                    .ghost()
                                    .on_click(move |_, window, cx| {
                                        cancel_entity
                                            .update(cx, |this, cx| this.close_modal(window, cx))
                                    }),
                            )
                            .child(
                                Button::new("confirm-duplicate")
                                    .label("仍然发送")
                                    .warning()
                                    .on_click(move |_, _, cx| {
                                        entity.update(cx, |this, cx| {
                                            this.retry_message(message_id.clone(), true, cx)
                                        })
                                    }),
                            ),
                    )
            }
            Modal::Settings => {
                let previews = [
                    ("connected", "已连接"),
                    ("disconnected", "已断开"),
                    ("member_joined", "成员加入"),
                    ("member_left", "成员离开"),
                    ("poke", "戳一下"),
                ].into_iter().map(|(kind, label)| {
                    let entity = entity.clone();
                    Button::new(SharedString::from(format!("preview-{kind}"))).label(label).outline().disabled(self.core.is_none() || self.voice.deafened).on_click(move |_, _, cx| {
                        entity.update(cx, |this, cx| {
                            this.request("PlayNotification", json!({"kind": kind, "volume": this.editing_preferences().notification_volume}), Pending::Notification);
                            cx.notify();
                        });
                    })
                }).collect::<Vec<_>>();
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
                                            "ExportDiagnostics",
                                            json!({}),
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
                let value = |key: &str| {
                    info.and_then(|v| v.get(key))
                        .and_then(Value::as_str)
                        .unwrap_or("--")
                        .to_string()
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
                                            value("commit").chars().take(12).collect::<String>(),
                                        ),
                                    ))
                                    .child(field(
                                        "构建时间",
                                        div().text_sm().child(value("buildTime")),
                                    ))
                                    .child(field(
                                        "Rust 运行时",
                                        div().text_sm().child(value("rustVersion")),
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
        };
        let card = if settings_page {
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
                                                "GetUpdateStatus",
                                                json!({}),
                                                Pending::Update("GetUpdateStatus"),
                                            );
                                            if this.core_info.is_none() && this.core.is_some() {
                                                this.request(
                                                    "GetCoreInfo",
                                                    json!({}),
                                                    Pending::CoreInfo,
                                                );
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
                                            div()
                                                .text_xs()
                                                .text_color(color(MUTED))
                                                .child("应用中"),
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
                .into_any_element()
        } else {
            card.into_any_element()
        };
        Some(components::modal_layer(card, &self.modal_focus).into_any_element())
    }
}

pub(super) fn delete_modal_matches(modal: Option<&Modal>, server_id: &str) -> bool {
    matches!(modal, Some(Modal::Delete { server_id: current }) if current == server_id)
}

fn channel_bitrate(preset: u32, custom: &str) -> Option<u32> {
    if [20000, 32000, 48000].contains(&preset) {
        return Some(preset);
    }
    if preset != 0 {
        return None;
    }
    let value = custom.trim();
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let kbps = value.parse::<u32>().ok()?;
    (16..=64).contains(&kbps).then(|| kbps * 1000)
}

fn ownership_response_current(
    workspace: &Workspace,
    modal: Option<&Modal>,
    closing: bool,
    current_revision: u64,
    session: &str,
    revision: u64,
) -> bool {
    !closing
        && workspace.connected()
        && workspace.session.id == session
        && current_revision == revision
        && matches!(modal, Some(Modal::Ownership { session: open }) if open == session)
}

fn channel_response_current(
    workspace: &Workspace,
    modal: Option<&Modal>,
    closing: bool,
    current_revision: u64,
    session: &str,
    revision: u64,
) -> bool {
    !closing
        && workspace.connected()
        && workspace.session.can_manage_channels
        && workspace.session.id == session
        && current_revision == revision
        && matches!(modal, Some(Modal::Channel { session: open, .. }) if open == session)
}

fn ownership_pending<'a>(pending: impl Iterator<Item = &'a Pending>, session_id: &str) -> bool {
    pending.into_iter().any(
        |pending| matches!(pending, Pending::ClaimOwner { session, .. } if session == session_id),
    )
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

fn modal_title(title: impl Into<SharedString>) -> AnyElement {
    div()
        .text_lg()
        .font_weight(gpui_kit::FontWeight::BOLD)
        .text_color(color(TEXT))
        .child(title.into())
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
    use crate::model::Workspace;

    #[test]
    fn late_bookmark_delete_reply_does_not_target_a_different_modal() {
        use super::{Modal, delete_modal_matches};
        let original = Modal::Delete {
            server_id: "original".into(),
        };
        let another = Modal::Delete {
            server_id: "another".into(),
        };
        assert!(delete_modal_matches(Some(&original), "original"));
        assert!(!delete_modal_matches(Some(&another), "original"));
        assert!(!delete_modal_matches(Some(&Modal::Settings), "original"));
        assert!(!delete_modal_matches(None, "original"));
    }

    #[test]
    fn channel_audio_presets_and_custom_bounds() {
        for value in [20000, 32000, 48000] {
            assert_eq!(super::channel_bitrate(value, "invalid"), Some(value));
        }
        for (input, want) in [("16", 16000), (" 37 ", 37000), ("64", 64000)] {
            assert_eq!(super::channel_bitrate(0, input), Some(want));
        }
        for input in [
            "",
            "15",
            "65",
            "-1",
            "16.5",
            "+32",
            "abc",
            "999999999999999999999999",
        ] {
            assert_eq!(super::channel_bitrate(0, input), None);
        }
        assert_eq!(super::channel_bitrate(1, "32"), None);
    }

    #[test]
    fn channel_management_replies_require_current_modal_session_and_permission() {
        let mut workspace = crate::model::Workspace::default();
        workspace.session.id = "a".into();
        workspace.session.mode = "connected".into();
        workspace.session.can_manage_channels = true;
        let modal = super::Modal::Channel {
            session: "a".into(),
            id: "2".into(),
            delete: false,
        };
        let check = |w: &crate::model::Workspace, m, closing, revision| {
            super::channel_response_current(w, m, closing, revision, "a", 4)
        };
        assert!(check(&workspace, Some(&modal), false, 4));
        assert!(!check(&workspace, None, false, 4));
        assert!(!check(&workspace, Some(&modal), false, 5));
        assert!(!check(&workspace, Some(&modal), true, 4));
        workspace.session.can_manage_channels = false;
        assert!(!check(&workspace, Some(&modal), false, 4));
        workspace.session.can_manage_channels = true;
        workspace.session.id = "b".into();
        assert!(!check(&workspace, Some(&modal), false, 4));
        workspace.session.id = "a".into();
        workspace.session.mode = "failed".into();
        assert!(!check(&workspace, Some(&modal), false, 4));
    }

    #[test]
    fn ownership_replies_cannot_cross_session_or_modal_lifetimes() {
        let mut workspace = Workspace::default();
        workspace.session.mode = "connected".into();
        workspace.session.id = "session-a".into();
        let modal = super::Modal::Ownership {
            session: "session-a".into(),
        };
        let accepts = |workspace: &Workspace, modal: Option<&super::Modal>, closing, revision| {
            super::ownership_response_current(workspace, modal, closing, revision, "session-a", 7)
        };
        assert!(accepts(&workspace, Some(&modal), false, 7));
        assert!(!accepts(&workspace, None, false, 7));
        assert!(!accepts(&workspace, Some(&modal), false, 8));
        assert!(!accepts(&workspace, Some(&modal), true, 7));
        workspace.session.id = "session-b".into();
        assert!(!accepts(&workspace, Some(&modal), false, 7));
        workspace.session.id = "session-a".into();
        workspace.session.mode = "offline".into();
        assert!(!accepts(&workspace, Some(&modal), false, 7));
    }

    #[test]
    fn pending_claim_blocks_repeat_even_after_panel_reopens() {
        let pending = [super::Pending::ClaimOwner {
            session: "session-a".into(),
            revision: 1,
        }];
        assert!(super::ownership_pending(pending.iter(), "session-a"));
        assert!(!super::ownership_pending(pending.iter(), "session-b"));
        assert!(!super::ownership_pending([].iter(), "session-a"));
    }
}
