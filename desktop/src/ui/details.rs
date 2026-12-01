use super::*;

#[derive(Clone, PartialEq)]
pub(super) enum DetailSelection {
    Channel(String),
    User(String),
}

#[derive(Clone, PartialEq)]
pub(super) struct UserPlaybackTarget {
    pub(super) session: String,
    pub(super) user: String,
    pub(super) instance: String,
}

#[derive(Clone, Copy)]
pub(super) enum UserPlaybackAction {
    Mute(bool),
    Step(i16),
    Volume(u16),
}

impl UserPlaybackAction {
    fn apply(self, user: &User) -> (u16, bool) {
        match self {
            Self::Mute(muted) => (user.playback_volume.min(794), muted),
            Self::Step(step) => (
                step_playback_volume(user.playback_volume, step),
                user.playback_muted,
            ),
            Self::Volume(volume) => (volume.min(794), user.playback_muted),
        }
    }
}

#[derive(Debug, PartialEq)]
pub(super) enum DetailChange {
    Keep,
    Clear,
    Refresh,
}

impl ResonaApp {
    pub(super) fn clear_selected_details(&mut self) {
        if self
            .panel_drag
            .as_ref()
            .is_some_and(|drag| drag.panel == SidePanel::Details)
        {
            self.panel_drag = None;
        }
        self.detail_selection = None;
        self.detail_value = None;
        self.detail_error.clear();
    }

    pub(super) fn select_details(&mut self, selection: DetailSelection, cx: &mut Context<Self>) {
        if !self.workspace.connected() {
            return;
        }
        self.detail_selection = Some(selection.clone());
        self.detail_value = None;
        self.detail_error.clear();
        self.detail_value = native_detail_value(&self.workspace, &selection);
        if self.detail_value.is_none() {
            self.clear_selected_details();
        }
        cx.notify();
    }

    pub(super) fn moderate_user(
        &mut self,
        target: UserPlaybackTarget,
        action: Moderation,
        cx: &mut Context<Self>,
    ) {
        if self.closing
            || self.resources_blocked()
            || self.modal.is_some()
            || !can_moderate_user(&self.workspace, &target)
            || matches!(&action, Moderation::Move { channel } if !can_move_user(&self.workspace, &target, channel))
            || self
                .pending_actions()
                .any(|p| matches!(p, Pending::Moderation(_)))
        {
            return;
        }
        self.error.clear();
        self.request(
            Command::ModerateMember {
                session: target.session.clone(),
                user: target.user.clone(),
                instance: target.instance.clone(),
                action,
            },
            Pending::Moderation(target),
        );
        cx.notify();
    }

    pub(super) fn poke_user(&mut self, target: UserPlaybackTarget, cx: &mut Context<Self>) {
        if self.closing
            || !can_poke_user(&self.workspace, &target)
            || self
                .pending_actions()
                .any(|p| matches!(p, Pending::Poke(_)))
        {
            return;
        }
        self.request(
            Command::PokeUser {
                session: target.session.clone(),
                user: target.user.clone(),
                instance: target.instance.clone(),
            },
            Pending::Poke(target),
        );
        cx.notify();
    }

    pub(super) fn render_details(&self, view: &Entity<Self>) -> AnyElement {
        div()
            .relative()
            .w(px(self.details_width()))
            .h_full()
            .flex_shrink_0()
            .overflow_hidden()
            .bg(color(Color::Popover))
            .when(self.details_width() > 0., |panel| {
                panel
                    .border_l_1()
                    .border_color(color(Color::GlassBorder))
                    .child(
                        div()
                            .size_full()
                            .px_4()
                            .child(self.render_selected_details(view))
                            .overflow_y_scrollbar(),
                    )
                    .child(self.panel_handle(SidePanel::Details, view))
            })
            .into_any_element()
    }

    fn set_user_playback(
        &mut self,
        target: UserPlaybackTarget,
        volume: u16,
        muted: bool,
        cx: &mut Context<Self>,
    ) {
        if self.closing
            || !self.capabilities.voice
            || !self.workspace.session.switching_channel_id.is_empty()
        {
            self.user_playback_failed(target, "音频或频道正在切换，暂时无法调整".into());
            cx.notify();
            return;
        }
        if self
            .pending_actions()
            .any(|pending| matches!(pending, Pending::UserPlayback(_)))
        {
            self.user_playback_failed(target, "请等待上一项收听调整完成".into());
            cx.notify();
            return;
        }
        if target.session != self.workspace.session.id
            || !self.workspace.connected()
            || !self.workspace.users.iter().any(|user| {
                user.id == target.user
                    && user.instance == target.instance
                    && !user.is_self
                    && user.channel_id == self.workspace.session.channel_id
            })
        {
            self.user_playback_failed(target, "该成员已离开或会话/频道已改变，请重新选择".into());
            cx.notify();
            return;
        }
        self.playback_error = None;
        if self.workspace.users.iter().any(|user| {
            user.id == target.user
                && user.instance == target.instance
                && user.playback_volume == volume
                && user.playback_muted == muted
        }) {
            cx.notify();
            return;
        }
        self.request(
            Command::SetUserPlayback {
                session: target.session.clone(),
                user: target.user.clone(),
                instance: target.instance.clone(),
                volume,
                muted,
            },
            Pending::UserPlayback(target),
        );
        cx.notify();
    }

    pub(super) fn user_playback_failed(&mut self, target: UserPlaybackTarget, error: String) {
        if self.playback_input_target.as_ref() == Some(&target) {
            self.playback_input_target = None;
        }
        self.playback_error = Some((target, error));
    }

    pub(super) fn user_playback_action(
        &mut self,
        target: UserPlaybackTarget,
        action: UserPlaybackAction,
        cx: &mut Context<Self>,
    ) {
        let Some(user) = self
            .workspace
            .users
            .iter()
            .find(|u| u.id == target.user && u.instance == target.instance)
        else {
            self.user_playback_failed(target, "该成员已离开，请重新选择".into());
            cx.notify();
            return;
        };
        let (volume, muted) = action.apply(user);
        self.set_user_playback(target, volume, muted, cx);
    }

    fn render_user_playback(&self, user: &User, view: &Entity<Self>) -> AnyElement {
        let target = UserPlaybackTarget {
            session: self.workspace.session.id.clone(),
            user: user.id.clone(),
            instance: user.instance.clone(),
        };
        let pending = self
            .pending_actions()
            .any(|pending| matches!(pending, Pending::UserPlayback(_)));
        let unavailable = !self.capabilities.voice
            || user.instance.is_empty()
            || user.channel_id != self.workspace.session.channel_id
            || !self.workspace.session.switching_channel_id.is_empty();
        let disabled = pending || unavailable;
        let pending_current = self
            .pending_actions()
            .any(|pending| matches!(pending, Pending::UserPlayback(current) if current == &target));
        let mut controls = div()
            .py_3()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().text_xs().text_color(color(MUTED)).child("收听音量"));
        let mute = view.clone();
        let mute_target = target.clone();
        let volume = user.playback_volume.min(794);
        let muted = user.playback_muted;
        let mut row = div().flex().items_center().gap_1().child(
            Button::new("peer-mute")
                .icon(if muted {
                    VoiceIcon::HeadphonesOff
                } else {
                    VoiceIcon::Volume
                })
                .ghost()
                .selected(muted)
                .disabled(disabled)
                .tooltip(if muted {
                    "取消本机静音"
                } else {
                    "在本机静音"
                })
                .on_click(move |_, _, cx| {
                    mute.update(cx, |this, cx| {
                        this.set_user_playback(mute_target.clone(), volume, !muted, cx)
                    })
                }),
        );
        let minus = view.clone();
        let minus_target = target.clone();
        row = row
            .child(
                Button::new("peer-volume-down")
                    .icon(IconName::Minus)
                    .ghost()
                    .tooltip("降低收听音量")
                    .disabled(disabled || volume <= 10)
                    .on_click(move |_, _, cx| {
                        minus.update(cx, |this, cx| {
                            this.set_user_playback(
                                minus_target.clone(),
                                step_playback_volume(volume, -1),
                                muted,
                                cx,
                            )
                        })
                    }),
            )
            .child(
                div().w(px(88.)).flex_shrink_0().child(
                    Input::new(&self.playback_input)
                        .disabled(disabled)
                        .suffix(div().text_xs().child("dB")),
                ),
            );
        let plus = view.clone();
        let plus_target = target.clone();
        row = row.child(
            Button::new("peer-volume-up")
                .icon(IconName::Plus)
                .ghost()
                .tooltip("提高收听音量")
                .disabled(disabled || volume >= 794)
                .on_click(move |_, _, cx| {
                    plus.update(cx, |this, cx| {
                        this.set_user_playback(
                            plus_target.clone(),
                            step_playback_volume(volume, 1),
                            muted,
                            cx,
                        )
                    })
                }),
        );
        let reset = view.clone();
        let reset_target = target.clone();
        row = row.child(
            Button::new("peer-volume-reset")
                .icon(IconName::Undo2)
                .ghost()
                .tooltip("恢复原始增益 0 dB")
                .disabled(disabled || volume == 100)
                .on_click(move |_, _, cx| {
                    reset.update(cx, |this, cx| {
                        this.set_user_playback(reset_target.clone(), 100, muted, cx)
                    })
                }),
        );
        controls = controls.child(row);
        if !self.playback_input_error.is_empty() {
            controls = controls.child(
                div()
                    .text_xs()
                    .text_color(color(RED))
                    .child(self.playback_input_error.clone()),
            );
        }
        if let Some((failed, error)) = &self.playback_error
            && failed == &target
        {
            controls = controls.child(div().text_xs().text_color(color(RED)).child(error.clone()));
        }
        if pending || muted || unavailable {
            controls = controls.child(div().text_xs().text_color(color(MUTED)).child(
                if unavailable {
                    "仅当前频道成员可调节"
                } else if pending_current {
                    "正在应用"
                } else if pending {
                    "等待其他调整完成"
                } else {
                    "已在本机静音"
                },
            ));
        }
        controls.into_any_element()
    }

    fn render_selected_details(&self, view: &Entity<Self>) -> AnyElement {
        let Some(selection) = &self.detail_selection else {
            return div().into_any_element();
        };
        let title = match selection {
            DetailSelection::Channel(id) => self
                .workspace
                .channels
                .iter()
                .find(|c| &c.id == id)
                .map(|c| c.name.clone()),
            DetailSelection::User(id) => self
                .workspace
                .users
                .iter()
                .find(|u| &u.id == id)
                .map(|u| u.nickname.clone()),
        }
        .unwrap_or_else(|| match selection {
            DetailSelection::Channel(_) => "该频道已不存在".into(),
            DetailSelection::User(_) => "该成员已离开".into(),
        });
        let entity = view.clone();
        let mut section = div()
            .py_3()
            .border_b_1()
            .border_color(color(LINE))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().text_sm().child(title))
                    .child(
                        Button::new("close-details")
                            .icon(IconName::Close)
                            .ghost()
                            .tooltip("关闭资料")
                            .on_click(move |_, _, cx| {
                                entity.update(cx, |this, cx| {
                                    this.clear_selected_details();
                                    cx.notify();
                                });
                            }),
                    ),
            );
        if !self.workspace.connected() {
            return section
                .child(div().text_xs().text_color(color(MUTED)).child("已断开连接"))
                .into_any_element();
        }
        if let DetailSelection::User(id) = selection
            && let Some(user) = self.workspace.users.iter().find(|user| &user.id == id)
            && !user.is_self
        {
            section = section.child(self.render_user_playback(user, view));
        }
        if !self.detail_error.is_empty() {
            let selection = selection.clone();
            let entity = view.clone();
            return section
                .child(
                    div()
                        .text_xs()
                        .text_color(color(AMBER))
                        .child(self.detail_error.clone()),
                )
                .child(
                    Button::new("retry-details")
                        .label("重试")
                        .outline()
                        .on_click(move |_, _, cx| {
                            entity
                                .update(cx, |this, cx| this.select_details(selection.clone(), cx));
                        }),
                )
                .into_any_element();
        }
        let Some(value) = &self.detail_value else {
            return section
                .child(
                    div()
                        .h(px(30.))
                        .text_xs()
                        .text_color(color(MUTED))
                        .child("正在读取资料"),
                )
                .into_any_element();
        };
        let fields = detail_fields(selection);
        for (key, label) in fields {
            let text = if *key == "members"
                && value.get("memberSyncState").and_then(Value::as_str) != Some("ready")
            {
                "同步中".into()
            } else if *key == "maxClients"
                && value.get("maxClientsUnlimited").and_then(Value::as_bool) == Some(true)
            {
                "无限制".into()
            } else if *key == "maxFamilyClients"
                && value
                    .get("maxFamilyClientsInherited")
                    .and_then(Value::as_bool)
                    == Some(true)
            {
                "继承上级".into()
            } else if *key == "maxFamilyClients"
                && value
                    .get("maxFamilyClientsUnlimited")
                    .and_then(Value::as_bool)
                    == Some(true)
            {
                "无限制".into()
            } else {
                detail_text(value.get(*key), key, &self.workspace)
            };
            section = section.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(rems(10. / 14.))
                            .text_color(color(MUTED))
                            .child(*label),
                    )
                    .child(div().min_w_0().overflow_hidden().text_xs().child(text)),
            );
        }
        if let DetailSelection::Channel(id) = selection
            && id != &self.workspace.session.channel_id
        {
            let id = id.clone();
            let entity = view.clone();
            let locked = value
                .get("passwordRequired")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let restricted = self
                .workspace
                .channels
                .iter()
                .any(|ch| ch.id == id && ch.admin_only)
                && !matches!(
                    self.workspace.session.server_role.as_str(),
                    "owner" | "admin"
                );
            section = section.child(
                Button::new("join-detail-channel")
                    .label("加入频道")
                    .icon(IconName::ArrowRight)
                    .disabled(locked || restricted || self.speaking_transition_pending())
                    .on_click(move |_, _, cx| {
                        entity.update(cx, |this, cx| {
                            this.join_channel(&id, cx);
                            cx.notify();
                        });
                    }),
            );
        }
        section.into_any_element()
    }

    pub(super) fn setup_playback_input(
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<InputState>, Subscription) {
        let playback_input = cx.new(|cx| InputState::new(window, cx).default_value("100"));
        let playback_subscription = cx.subscribe_in(
            &playback_input,
            window,
            |this, input, event: &InputEvent, window, cx| {
                let pending = this
                    .pending_actions()
                    .any(|p| matches!(p, Pending::UserPlayback(_)));
                match event {
                    InputEvent::PressEnter {
                        secondary: false,
                        shift: false,
                    } if !pending => {
                        if input.update(cx, |input, cx| {
                            input.marked_text_range(window, cx).is_some()
                        }) {
                            return;
                        }
                        let Some(target) = this.playback_input_target.clone() else {
                            return;
                        };
                        match parse_playback_volume(input.read(cx).value().as_ref()) {
                            Ok(volume) => {
                                this.playback_input_error.clear();
                                input.update(cx, |input, cx| {
                                    input.set_value(playback_db(volume).to_string(), window, cx)
                                });
                                this.user_playback_action(
                                    target,
                                    UserPlaybackAction::Volume(volume),
                                    cx,
                                );
                            }
                            Err(error) => {
                                this.playback_input_error = error.into();
                                cx.notify();
                            }
                        }
                    }
                    InputEvent::Blur if !pending => {
                        this.playback_input_error.clear();
                        input.update(cx, |input, cx| {
                            input.set_value(
                                playback_db(this.playback_input_confirmed).to_string(),
                                window,
                                cx,
                            )
                        });
                        cx.notify();
                    }
                    _ => {}
                }
            },
        );
        (playback_input, playback_subscription)
    }

    pub(super) fn sync_playback_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = match &self.detail_selection {
            Some(DetailSelection::User(id)) if self.workspace.connected() => self
                .workspace
                .users
                .iter()
                .find(|u| &u.id == id && !u.is_self),
            _ => None,
        };
        let target = selected.map(|user| UserPlaybackTarget {
            session: self.workspace.session.id.clone(),
            user: user.id.clone(),
            instance: user.instance.clone(),
        });
        let confirmed = selected
            .map(|user| user.playback_volume.min(794))
            .unwrap_or(100);
        if target != self.playback_input_target || confirmed != self.playback_input_confirmed {
            self.playback_input_target = target;
            self.playback_input_confirmed = confirmed;
            self.playback_input_error.clear();
            self.playback_input.update(cx, |input, cx| {
                input.set_value(playback_db(confirmed).to_string(), window, cx)
            });
        }
    }

    pub(super) fn display_error(&self) -> String {
        self.playback_error
            .as_ref()
            .map(|(target, error)| {
                let name = self
                    .workspace
                    .users
                    .iter()
                    .find(|u| {
                        target.session == self.workspace.session.id
                            && u.id == target.user
                            && u.instance == target.instance
                    })
                    .map(|u| u.nickname.clone())
                    .unwrap_or_else(|| format!("成员 {}", target.user));
                format!("{name} 的收听设置未应用：{error}")
            })
            .unwrap_or_else(|| self.error.clone())
    }
}

pub(super) fn can_poke_user(workspace: &Workspace, target: &UserPlaybackTarget) -> bool {
    workspace.connected()
        && workspace.session.can_poke
        && workspace.session.id == target.session
        && !target.instance.is_empty()
        && workspace
            .users
            .iter()
            .any(|user| user.id == target.user && user.instance == target.instance && !user.is_self)
}

pub(super) fn can_moderate_user(workspace: &Workspace, target: &UserPlaybackTarget) -> bool {
    workspace.connected()
        && workspace.session.can_moderate_members
        && workspace.session.id == target.session
        && !target.instance.is_empty()
        && workspace.users.iter().any(|user| {
            user.id == target.user
                && user.instance == target.instance
                && !user.is_self
                && user.server_role != "owner"
                && (user.server_role != "admin" || workspace.session.can_kick_admins)
        })
}

pub(super) fn playback_from_db(db: i16) -> u16 {
    (100.0 * 10_f64.powf(f64::from(db.clamp(-20, 18)) / 20.0)).round() as u16
}

fn playback_db(volume: u16) -> i16 {
    (20.0 * (f64::from(volume.max(1)) / 100.0).log10()).round() as i16
}

pub(super) fn playback_label(volume: u16) -> String {
    if volume == 0 {
        return "静音".into();
    }
    format!("{:+} dB", playback_db(volume))
}

pub(super) fn step_playback_volume(volume: u16, step: i16) -> u16 {
    playback_from_db(playback_db(volume).saturating_add(step))
}

fn parse_playback_volume(value: &str) -> Result<u16, &'static str> {
    let value = value.trim();
    let (negative, digits) = if let Some(rest) = value.strip_prefix('-') {
        (true, rest)
    } else {
        (false, value.strip_prefix('+').unwrap_or(value))
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err("请输入整数增益（-20 到 +18 dB）");
    }
    let magnitude = digits
        .bytes()
        .fold(0i16, |n, b| (n * 10 + i16::from(b - b'0')).min(100));
    Ok(playback_from_db(if negative {
        -magnitude
    } else {
        magnitude
    }))
}

pub(super) fn detail_selection_change(
    selection: &DetailSelection,
    previous: &Workspace,
    next: &Workspace,
) -> DetailChange {
    if !next.connected() || previous.session.id != next.session.id {
        return DetailChange::Clear;
    }
    match selection {
        DetailSelection::User(id) => {
            let Some(user) = next.users.iter().find(|user| &user.id == id) else {
                return DetailChange::Clear;
            };
            let Some(old) = previous.users.iter().find(|user| &user.id == id) else {
                return DetailChange::Refresh;
            };
            if old.instance != user.instance {
                return DetailChange::Clear;
            }
            if old.nickname != user.nickname
                || old.channel_id != user.channel_id
                || old.is_self != user.is_self
            {
                DetailChange::Refresh
            } else {
                DetailChange::Keep
            }
        }
        DetailSelection::Channel(id) => {
            let Some(channel) = next
                .channels
                .iter()
                .find(|channel| &channel.id == id && channel.kind != "separator")
            else {
                return DetailChange::Clear;
            };
            let Some(old) = previous.channels.iter().find(|channel| &channel.id == id) else {
                return DetailChange::Refresh;
            };
            if old.name != channel.name
                || old.description != channel.description
                || old.bitrate != channel.bitrate
                || old.admin_only != channel.admin_only
                || old.parent_id != channel.parent_id
                || old.password_required != channel.password_required
                || old.kind != channel.kind
            {
                DetailChange::Refresh
            } else {
                DetailChange::Keep
            }
        }
    }
}

// Project incoming workspace notifications into the selected native detail cache.
pub(super) fn native_detail_value(
    workspace: &Workspace,
    selection: &DetailSelection,
) -> Option<Value> {
    if !workspace.connected() {
        return None;
    }
    match selection {
        DetailSelection::Channel(id) => {
            workspace.channels.iter().find(|ch| &ch.id == id).map(|ch| {
                let bitrate = if ch.bitrate == 0 { 48000 } else { ch.bitrate };
                json!({
                    "id": ch.id, "name": ch.name, "description": ch.description,
					"access": if ch.admin_only { "管理员频道" } else { "普通频道" },
                    "codec": format!("Opus mono / 48 kHz / 20 ms / {} kbps", bitrate / 1000),
                    "members": ch.members, "memberSyncState": if ch.id == workspace.session.channel_id && workspace.session.member_sync_state == "limited" { "ready" } else { &workspace.session.member_sync_state },
                    "default": ch.is_default
                })
            })
        }
        DetailSelection::User(id) => {
            workspace
                .users
                .iter()
                .find(|user| &user.id == id)
                .map(|user| {
                    json!({
                        "id": user.id, "nickname": user.nickname, "channelID": user.channel_id,
                        "inputMuted": user.voice_state_known.then_some(user.input_muted),
                        "outputMuted": user.voice_state_known.then_some(user.output_muted)
                    })
                })
        }
    }
}

fn detail_fields(selection: &DetailSelection) -> &'static [(&'static str, &'static str)] {
    match selection {
        DetailSelection::Channel(_) => &[
            ("description", "描述"),
            ("codec", "编码"),
            ("access", "访问权限"),
            ("members", "当前人数"),
            ("default", "默认频道"),
        ],
        DetailSelection::User(_) => &[
            ("channelID", "所在频道"),
            ("inputMuted", "麦克风静音"),
            ("outputMuted", "输出静音"),
        ],
    }
}

fn detail_text(value: Option<&Value>, key: &str, workspace: &Workspace) -> String {
    match value {
        None | Some(Value::Null) => "未提供".into(),
        Some(Value::Bool(value)) => if *value { "是" } else { "否" }.into(),
        Some(Value::String(value)) if value.is_empty() => "未设置".into(),
        Some(Value::String(value)) if key == "channelID" => workspace
            .channels
            .iter()
            .find(|c| &c.id == value)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| value.clone()),
        Some(Value::String(value)) => value.clone(),
        Some(value) => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detail_context() -> (Workspace, User) {
        let mut workspace = Workspace::default();
        workspace.session.mode = "connected".into();
        workspace.session.channel_id = "channel-1".into();
        let user = User {
            id: "remote-1".into(),
            nickname: "Remote".into(),
            channel_id: "channel-1".into(),
            ..User::default()
        };
        (workspace, user)
    }

    #[test]
    fn moderation_gates_protect_peers_and_scope_restricted_pulls() {
        let mut w = crate::model::Workspace::default();
        w.session.mode = "connected".into();
        w.session.id = "session".into();
        w.session.channel_id = "2".into();
        w.session.can_moderate_members = true;
        w.channels = vec![crate::model::Channel {
            id: "2".into(),
            admin_only: true,
            ..Default::default()
        }];
        w.users = vec![crate::model::User {
            id: "9".into(),
            instance: "live".into(),
            server_role: "member".into(),
            channel_id: "1".into(),
            ..Default::default()
        }];
        let target = super::UserPlaybackTarget {
            session: "session".into(),
            user: "9".into(),
            instance: "live".into(),
        };
        assert!(super::can_moderate_user(&w, &target));
        assert!(super::can_move_user(&w, &target, "2"));
        w.session.channel_id = "1".into();
        assert!(!super::can_move_user(&w, &target, "2"));
        w.users[0].server_role = "admin".into();
        assert!(!super::can_moderate_user(&w, &target));
        w.session.can_kick_admins = true;
        assert!(super::can_moderate_user(&w, &target));
        w.users[0].server_role = "owner".into();
        assert!(!super::can_moderate_user(&w, &target));
        w.users[0].server_role = "member".into();
        w.users[0].instance = "reused".into();
        assert!(!super::can_moderate_user(&w, &target));
    }

    #[test]
    fn poke_targets_are_session_scoped_and_never_self_or_reused_ids() {
        let mut workspace = super::Workspace::default();
        workspace.session.mode = "connected".into();
        workspace.session.id = "session".into();
        workspace.session.channel_id = "1".into();
        workspace.session.can_poke = true;
        workspace.users.push(super::User {
            id: "2".into(),
            instance: "member-instance".into(),
            channel_id: "2".into(),
            ..Default::default()
        });
        let target = super::UserPlaybackTarget {
            session: "session".into(),
            user: "2".into(),
            instance: "member-instance".into(),
        };
        assert!(super::can_poke_user(&workspace, &target));
        workspace.users[0].instance = "replacement".into();
        assert!(!super::can_poke_user(&workspace, &target));
        workspace.users[0].instance = target.instance.clone();
        workspace.users[0].is_self = true;
        assert!(!super::can_poke_user(&workspace, &target));
        workspace.users[0].is_self = false;
        workspace.session.can_poke = false;
        assert!(!super::can_poke_user(&workspace, &target));
        workspace.session.can_poke = true;
        workspace.session.id = "replacement".into();
        assert!(!super::can_poke_user(&workspace, &target));
    }

    #[test]
    fn native_detail_cache_projects_membership_and_metadata_notifications() {
        let mut workspace = Workspace::default();
        workspace.session.mode = "connected".into();
        workspace.session.member_sync_state = "ready".into();
        workspace.channels.push(crate::model::Channel {
            id: "1".into(),
            members: 1,
            ..Default::default()
        });
        let selection = DetailSelection::Channel("1".into());
        let cached = super::native_detail_value(&workspace, &selection).unwrap();
        assert_eq!(cached["members"], 1);
        assert_eq!(cached["access"], "普通频道");
        workspace.channels[0].members = 4;
        workspace.channels[0].description = "Updated".into();
        workspace.channels[0].bitrate = 32000;
        workspace.channels[0].admin_only = true;
        let updated = super::native_detail_value(&workspace, &selection).unwrap();
        assert_eq!(cached["members"], 1);
        assert_eq!(updated["members"], 4);
        assert_eq!(updated["description"], "Updated");
        assert_eq!(updated["access"], "管理员频道");
        assert_eq!(updated["codec"], "Opus mono / 48 kHz / 20 ms / 32 kbps");
        workspace.session.member_sync_state = "pending".into();
        assert_eq!(
            super::native_detail_value(&workspace, &selection).unwrap()["memberSyncState"],
            "pending"
        );
        workspace.session.mode = "offline".into();
        assert!(super::native_detail_value(&workspace, &selection).is_none());
    }

    #[test]
    fn native_user_detail_notifications_distinguish_unknown_and_unmuted() {
        let mut workspace = Workspace::default();
        workspace.session.mode = "connected".into();
        workspace.users.push(crate::model::User {
            id: "2".into(),
            ..Default::default()
        });
        let selection = DetailSelection::User("2".into());
        assert!(
            super::native_detail_value(&workspace, &selection).unwrap()["inputMuted"].is_null()
        );
        workspace.users[0].voice_state_known = true;
        assert_eq!(
            super::native_detail_value(&workspace, &selection).unwrap()["inputMuted"],
            false
        );
        workspace.users[0].input_muted = true;
        workspace.users[0].output_muted = true;
        let updated = super::native_detail_value(&workspace, &selection).unwrap();
        assert_eq!(updated["inputMuted"], true);
        assert_eq!(updated["outputMuted"], true);
        workspace.users.clear();
        assert!(super::native_detail_value(&workspace, &selection).is_none());
    }
    #[test]
    fn details_show_supported_fields() {
        let channel = DetailSelection::Channel("1".into());
        let fields = super::detail_fields(&channel);
        assert_eq!(
            fields.iter().map(|f| f.0).collect::<Vec<_>>(),
            vec!["description", "codec", "access", "members", "default"]
        );
        let user = DetailSelection::User("2".into());
        assert_eq!(super::detail_fields(&user).len(), 3);
    }

    #[test]
    fn manual_playback_volume_validates_before_clamping() {
        for db in -20..=18 {
            assert_eq!(super::playback_db(super::playback_from_db(db)), db);
        }
        for (value, expected) in [
            ("6", 200),
            ("  +18 ", 794),
            ("200", 794),
            ("-20", 10),
            ("-1", 89),
            ("0", 100),
            ("999999999999999999999999999", 794),
            ("-999999999999999999999999", 10),
        ] {
            assert_eq!(super::parse_playback_volume(value), Ok(expected));
        }
        for value in ["", " ", "+", "-", "1.5", "1e2", "100%", "999999999999abc"] {
            assert!(
                super::parse_playback_volume(value).is_err(),
                "accepted {value}"
            );
        }
    }

    #[test]
    fn playback_menu_actions_use_current_values_and_preserve_mute() {
        use super::UserPlaybackAction;
        let user = User {
            playback_volume: 150,
            playback_muted: true,
            ..User::default()
        };
        assert_eq!(UserPlaybackAction::Step(1).apply(&user), (178, true));
        assert_eq!(UserPlaybackAction::Mute(false).apply(&user), (150, false));
        assert_eq!(UserPlaybackAction::Volume(100).apply(&user), (100, true));
        assert_eq!(UserPlaybackAction::Volume(0).apply(&user), (0, true));
        let max = User {
            playback_volume: 794,
            ..user.clone()
        };
        assert_eq!(UserPlaybackAction::Step(1).apply(&max), (794, true));
        let zero = User {
            playback_volume: 0,
            ..user
        };
        assert_eq!(UserPlaybackAction::Step(-1).apply(&zero), (10, true));
    }

    #[test]
    fn replaced_member_closes_details_even_with_identical_name_and_id() {
        let (mut previous, mut user) = detail_context();
        user.instance = "first".into();
        previous.users = vec![user.clone()];
        let mut next = previous.clone();
        next.users[0].instance = "replacement".into();
        assert_eq!(
            detail_selection_change(&DetailSelection::User(user.id), &previous, &next),
            DetailChange::Clear
        );
    }

    #[test]
    fn reused_user_ids_refresh_details_and_departure_invalidates_selection() {
        let (mut previous, user) = detail_context();
        previous.session.id = "session-1".into();
        previous.users = vec![user.clone()];
        let selection = DetailSelection::User(user.id.clone());
        let mut next = previous.clone();
        assert_eq!(
            detail_selection_change(&selection, &previous, &next),
            DetailChange::Keep
        );
        next.users[0].nickname = "Different user".into();
        assert_eq!(
            detail_selection_change(&selection, &previous, &next),
            DetailChange::Refresh
        );
        next.users.clear();
        assert_eq!(
            detail_selection_change(&selection, &previous, &next),
            DetailChange::Clear
        );
        next = previous.clone();
        next.session.id = "session-2".into();
        assert_eq!(
            detail_selection_change(&selection, &previous, &next),
            DetailChange::Clear
        );
    }

    #[test]
    fn channel_removal_and_rename_invalidate_details_without_joining() {
        let (mut previous, _) = detail_context();
        previous.channels.push(crate::model::Channel {
            id: "other".into(),
            name: "Old".into(),
            ..Default::default()
        });
        let selection = DetailSelection::Channel("other".into());
        let mut next = previous.clone();
        next.channels[0].name = "New".into();
        assert_eq!(
            detail_selection_change(&selection, &previous, &next),
            DetailChange::Refresh
        );
        assert_eq!(next.session.channel_id, "channel-1");
        next.channels.clear();
        assert_eq!(
            detail_selection_change(&selection, &previous, &next),
            DetailChange::Clear
        );
    }

    #[test]
    fn details_distinguish_unknown_empty_false_and_zero() {
        let workspace = Workspace::default();
        assert_eq!(detail_text(None, "description", &workspace), "未提供");
        assert_eq!(
            detail_text(Some(&serde_json::json!("")), "description", &workspace),
            "未设置"
        );
        assert_eq!(
            detail_text(Some(&serde_json::json!(false)), "default", &workspace),
            "否"
        );
        assert_eq!(
            detail_text(Some(&serde_json::json!(0)), "members", &workspace),
            "0"
        );
        assert_eq!(
            detail_text(Some(&serde_json::json!("Opus mono")), "codec", &workspace),
            "Opus mono"
        );
    }
}
