use super::*;
use chrono::Local;
use gpui_kit::component::popover::Popover;

pub(super) const CHAT_DATE_SEPARATOR_HEIGHT: f32 = 28.;

pub(super) struct ChatPanel {
    pub(super) height: f32,
    pub(super) resize_drag: Option<(f32, f32)>,
    pub(super) collapsed: bool,
    pub(super) emoji_scope: Option<(String, u32)>,
    emoji_focus: FocusHandle,
    unread: bool,
    pub(super) follow_bottom: bool,
    pub(super) scroll: gpui_kit::ListState,
    pub(super) history_error: String,
    pub(super) scroll_drag: Option<(String, String, u32, u64)>,
    input: Entity<TextareaState>,
    submitted_drafts: HashMap<String, (String, String)>,
    drafts: HashMap<String, String>,
}

impl ChatPanel {
    pub(super) fn new(chat_input: Entity<TextareaState>, cx: &mut Context<ResonaApp>) -> Self {
        Self {
            height: 210.,
            resize_drag: None,
            collapsed: false,
            emoji_scope: None,
            emoji_focus: cx.focus_handle(),
            unread: false,
            follow_bottom: true,
            scroll: gpui_kit::ListState::new(0, gpui_kit::ListAlignment::Bottom, px(80.)),
            history_error: String::new(),
            scroll_drag: None,
            input: chat_input,
            submitted_drafts: HashMap::new(),
            drafts: HashMap::new(),
        }
    }

    pub(super) fn update_messages(&mut self, previous: &Workspace, next: &Workspace) {
        let changed_channel = next.session.id != previous.session.id
            || next.session.channel_id != previous.session.channel_id
            || (next.session.mode == "offline" && previous.session.mode != "offline");
        let new_message =
            next.messages.last().map(|m| &m.id) != previous.messages.last().map(|m| &m.id);
        if changed_channel {
            self.emoji_scope = None;
            self.unread = false;
            self.follow_bottom = true;
            self.scroll.reset(next.messages.len());
            self.history_error.clear();
            self.submitted_drafts.clear();
        } else {
            update_chat_list(
                &self.scroll,
                &previous.messages,
                &next.messages,
                self.follow_bottom,
            );
            if next.session.chat_generation != previous.session.chat_generation {
                self.history_error.clear();
            }
        }
        let initial_page_ready = !changed_channel
            && next.session.chat_state == "ready"
            && previous.session.chat_state == "loading"
            && self.follow_bottom;
        if initial_page_ready {
            self.scroll_to_bottom();
        } else if new_message && next.messages.last().is_some_and(|m| !m.history) {
            if !self.collapsed && self.follow_bottom {
                self.scroll_to_bottom();
            } else {
                self.unread = true;
            }
        }
    }

    fn scroll_to_bottom(&self) {
        self.scroll.scroll_to(gpui_kit::ListOffset {
            item_ix: self.scroll.item_count(),
            offset_in_item: px(0.),
        });
    }

    pub(super) fn switch_draft(
        &mut self,
        previous: &Workspace,
        next: &Workspace,
        window: &mut Window,
        cx: &mut Context<ResonaApp>,
    ) {
        let previous_key = draft_key(previous);
        let next_key = draft_key(next);
        if previous_key != next_key {
            self.drafts
                .insert(previous_key, self.input.read(cx).value().to_string());
            let draft = self.drafts.get(&next_key).cloned().unwrap_or_default();
            self.input
                .update(cx, |input, cx| input.set_value(draft, window, cx));
        }
    }
}

#[derive(Clone)]
pub(super) struct SubmittedDraft {
    key: String,
    text: String,
    before_ids: HashSet<String>,
    retry_id: Option<String>,
}

impl ResonaApp {
    pub(super) fn register_submitted_draft(
        &mut self,
        workspace: &Workspace,
        submitted: SubmittedDraft,
    ) {
        let message = submitted
            .retry_id
            .as_ref()
            .and_then(|id| workspace.messages.iter().find(|message| message.id == *id))
            .or_else(|| {
                workspace
                    .messages
                    .iter()
                    .find(|message| message.id == workspace.session.sending_message_id)
            })
            .or_else(|| {
                workspace.messages.iter().find(|message| {
                    !submitted.before_ids.contains(&message.id)
                        && (workspace.session.mode == "preview" || message.is_self)
                        && message.channel_id == workspace.session.channel_id
                        && message.text == submitted.text
                })
            });
        if let Some(message) = message {
            self.chat.submitted_drafts.insert(
                message.id.clone(),
                (submitted.key.clone(), submitted.text.clone()),
            );
        }
    }

    pub(super) fn reconcile_submitted_drafts(
        &mut self,
        workspace: &Workspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current_key = draft_key(workspace);
        let submitted = self
            .chat
            .submitted_drafts
            .iter()
            .map(|(id, draft)| (id.clone(), draft.clone()))
            .collect::<Vec<_>>();
        for (id, (key, text)) in submitted {
            let Some(message) = workspace.messages.iter().find(|message| message.id == id) else {
                continue;
            };
            match message.status.as_str() {
                "sent" => {
                    if self
                        .chat
                        .drafts
                        .get(&key)
                        .is_some_and(|draft| draft == &text)
                    {
                        self.chat.drafts.remove(&key);
                    }
                    if current_key == key && self.chat.input.read(cx).value().as_ref() == text {
                        self.chat
                            .input
                            .update(cx, |input, cx| input.set_value("", window, cx));
                    }
                    self.chat.submitted_drafts.remove(&id);
                }
                "failed" | "unconfirmed" => {
                    self.chat.drafts.entry(key).or_insert(text);
                    self.chat.submitted_drafts.remove(&id);
                }
                _ => {}
            }
        }
    }

    pub(super) fn send_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.resources_blocked()
            || matches!(
                self.workspace.session.chat_state.as_str(),
                "loading" | "failed"
            )
            || visible_text_channel(&self.workspace, &self.selected_server).is_none()
            || !self.workspace.session.switching_channel_id.is_empty()
            || !self.workspace.session.sending_message_id.is_empty()
        {
            return;
        }
        if self
            .pending_actions()
            .any(|p| matches!(p, Pending::Send(_)))
        {
            return;
        }
        let text = self.chat.input.read(cx).value().to_string();
        if text.trim().is_empty() {
            return;
        }
        if self.workspace.connected()
            && let Some(message) = self.workspace.messages.iter().find(|message| {
                message.status == "unconfirmed"
                    && message.is_self
                    && message.channel_id == self.workspace.session.channel_id
                    && message.text == text
            })
        {
            self.modal = Some(Modal::Duplicate {
                message_id: message.id.clone(),
            });
            cx.notify();
            return;
        }
        let submitted = SubmittedDraft {
            key: draft_key(&self.workspace),
            text: text.clone(),
            before_ids: self
                .workspace
                .messages
                .iter()
                .map(|message| message.id.clone())
                .collect(),
            retry_id: None,
        };
        if self.workspace.session.mode == "preview" {
            self.request(
                Command::SendPreviewMessage { text },
                Pending::Send(submitted),
            );
        } else {
            self.request(
                Command::SendChannelMessage {
                    session: self.workspace.session.id.clone(),
                    channel: self.workspace.session.channel_id.clone(),
                    text,
                },
                Pending::Send(submitted),
            );
        }
        self.chat
            .input
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    pub(super) fn retry_message(
        &mut self,
        message_id: String,
        allow_duplicate: bool,
        cx: &mut Context<Self>,
    ) {
        if self.resources_blocked() {
            return;
        }
        let Some(message) = self
            .workspace
            .messages
            .iter()
            .find(|message| message.id == message_id)
            .cloned()
        else {
            self.error = "待重试消息已不存在".into();
            cx.notify();
            return;
        };
        if message.status == "unconfirmed" && !allow_duplicate {
            self.modal = Some(Modal::Duplicate { message_id });
            cx.notify();
            return;
        }
        let submitted = SubmittedDraft {
            key: draft_key(&self.workspace),
            text: message.text,
            before_ids: self
                .workspace
                .messages
                .iter()
                .map(|message| message.id.clone())
                .collect(),
            retry_id: Some(message_id.clone()),
        };
        self.modal = None;
        self.request(
            Command::RetryMessage {
                id: message_id,
                allow_duplicate,
            },
            Pending::Send(submitted),
        );
        cx.notify();
    }

    fn chat_input_available(&self) -> bool {
        (self.workspace.session.mode == "preview" || self.workspace.connected())
            && !self.resources_blocked()
            && self.workspace.session.switching_channel_id.is_empty()
            && self.workspace.session.sending_message_id.is_empty()
            && !matches!(
                self.workspace.session.chat_state.as_str(),
                "loading" | "failed"
            )
            && !self
                .pending_actions()
                .any(|p| matches!(p, Pending::Send(_)))
    }

    pub(super) fn emoji_context(&self) -> Option<(String, u32)> {
        (!self.closing
            && self.modal.is_none()
            && !self.chat.collapsed
            && self.chat_input_available()
            && visible_text_channel(&self.workspace, &self.selected_server).is_some())
        .then(|| {
            (
                format!(
                    "{}\0{}",
                    self.workspace.session.id,
                    draft_key(&self.workspace)
                ),
                self.workspace.session.chat_epoch,
            )
        })
    }

    fn render_emoji_picker(&self, view: &Entity<Self>) -> AnyElement {
        let owner = view.clone();
        let keyboard_owner = view.clone();
        let content_owner = view.clone();
        let content_focus = self.chat.emoji_focus.clone();
        Popover::new("chat-emoji-picker")
            .anchor(gpui_kit::Anchor::BottomRight)
            .track_focus(&self.chat.emoji_focus)
            .open(self.chat.emoji_scope.is_some())
            .on_open_change(move |open, window, cx| {
                owner.update(cx, |this, cx| {
                    let composing = this.chat.input.update(cx, |input, cx| {
                        input.marked_text_range(window, cx).is_some()
                    });
                    this.chat.emoji_scope = if *open && !composing {
                        this.emoji_context()
                    } else {
                        None
                    };
                    cx.notify();
                });
            })
            .trigger(
                Button::new("choose-emoji")
                    .icon(VoiceIcon::Smile)
                    .text()
                    .size(px(28.))
                    .tooltip("表情")
                    .disabled(!self.chat_input_available())
                    .on_click(move |event, window, cx| {
                        if matches!(event, gpui_kit::ClickEvent::Keyboard(_)) {
                            keyboard_owner.update(cx, |this, cx| {
                                let composing = this.chat.input.update(cx, |input, cx| {
                                    input.marked_text_range(window, cx).is_some()
                                });
                                if !composing {
                                    this.chat.emoji_scope = this.emoji_context();
                                    if this.chat.emoji_scope.is_some() {
                                        this.chat.emoji_focus.focus(window, cx);
                                    }
                                }
                                cx.notify();
                            });
                        }
                    }),
            )
            .content(move |_, _, cx| {
                let scope = content_owner.read(cx).chat.emoji_scope.clone();
                let groups: &[(&str, &[&str])] = &[
                    (
                        "表情",
                        &[
                            "😀", "😄", "😁", "😂", "🤣", "😊", "🥰", "😎", "🤔", "🫡", "😅", "😭",
                            "🥺", "😤", "😱", "😴", "🤯", "🥳", "🤩", "😏", "🙃", "😇", "🤐", "🤗",
                        ],
                    ),
                    (
                        "手势",
                        &[
                            "👍", "👎", "👏", "🙌", "🤝", "🙏", "💪", "✌️", "👋", "👌", "🤞", "🤟",
                            "🫶", "👀", "💯", "❤️",
                        ],
                    ),
                    (
                        "游戏与日常",
                        &[
                            "🎮", "🎯", "🏆", "🥇", "🔥", "⚡", "💥", "✨", "✅", "❌", "❓", "💤",
                            "🎉", "🎵", "🎧", "🎤", "🚀", "🍻", "☕", "🍕", "🐱", "🐶", "🌙", "☀️",
                        ],
                    ),
                ];
                let escape_owner = content_owner.clone();
                let contents = div().w(px(252.)).flex().flex_col().gap_3().children(
                    groups.iter().enumerate().map(|(group, (name, emojis))| {
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_xs().text_color(color(MUTED)).child(*name))
                            .children(emojis.chunks(8).enumerate().map(|(row, emojis)| {
                                div().flex().gap_1().children(emojis.iter().enumerate().map(
                                    |(col, emoji)| {
                                        let emoji = *emoji;
                                        let owner = content_owner.clone();
                                        let scope = scope.clone();
                                        Button::new(("emoji", group * 32 + row * 8 + col))
                                            .label(emoji)
                                            .ghost()
                                            .w(px(28.))
                                            .h(px(28.))
                                            .p_0()
                                            .text_size(px(20.))
                                            .on_click(move |_, window, cx| {
                                                owner.update(cx, |this, cx| {
                                                    if scope.is_some()
                                                        && scope == this.chat.emoji_scope
                                                        && scope == this.emoji_context()
                                                    {
                                                        this.chat.input.update(cx, |input, cx| {
                                                            if input
                                                                .marked_text_range(window, cx)
                                                                .is_none()
                                                            {
                                                                input.replace(emoji, window, cx);
                                                                input.focus(window, cx);
                                                            }
                                                        });
                                                    }
                                                    this.chat.emoji_scope = None;
                                                    cx.notify();
                                                });
                                            })
                                    },
                                ))
                            }))
                    }),
                );
                div()
                    .id("emoji-scroll")
                    .key_context("ResonaEmoji")
                    .track_focus(&content_focus)
                    .on_action(move |_: &DismissEmoji, window, cx| {
                        escape_owner.update(cx, |this, cx| {
                            if this.chat.emoji_scope.is_some()
                                && this.chat.emoji_scope == this.emoji_context()
                            {
                                this.chat
                                    .input
                                    .update(cx, |input, cx| input.focus(window, cx));
                            }
                            this.chat.emoji_scope = None;
                            cx.notify();
                        });
                        cx.stop_propagation();
                    })
                    .w(px(252.))
                    .max_h(px(280.))
                    .overflow_y_scrollbar()
                    .child(contents)
            })
            .into_any_element()
    }

    pub(super) fn history_scope_matches(
        &self,
        session: &str,
        channel: &str,
        epoch: u32,
        generation: u64,
    ) -> bool {
        self.workspace.connected()
            && self.workspace.session.id == session
            && self.workspace.session.channel_id == channel
            && self.workspace.session.chat_epoch == epoch
            && self.workspace.session.chat_generation == generation
    }
    pub(super) fn chat_history_context(&self) -> Option<(String, String, u32, u64)> {
        (!self.closing
            && self.modal.is_none()
            && self.device_menu.is_none()
            && !self.chat.collapsed
            && !self.resources_blocked()
            && self.workspace.connected()
            && self.workspace.session.switching_channel_id.is_empty()
            && visible_text_channel(&self.workspace, &self.selected_server).is_some())
        .then(|| {
            let session = &self.workspace.session;
            (
                session.id.clone(),
                session.channel_id.clone(),
                session.chat_epoch,
                session.chat_generation,
            )
        })
    }
    pub(super) fn load_chat_history(&mut self, cx: &mut Context<Self>) {
        let session = &self.workspace.session;
        if self.chat_history_context().is_none()
            || session.chat_state != "ready"
            || !session.chat_has_more
            || session.chat_before == 0
            || session.chat_history_limited
            || self.pending_actions().any(|p| {
                matches!(p, Pending::ChatHistory(id,ch,epoch,generation)
                if self.history_scope_matches(id,ch,*epoch,*generation))
            })
        {
            return;
        }
        let pending = Pending::ChatHistory(
            session.id.clone(),
            session.channel_id.clone(),
            session.chat_epoch,
            session.chat_generation,
        );
        let command = Command::LoadChannelHistory {
            session: session.id.clone(),
            channel: session.channel_id.clone(),
            epoch: session.chat_epoch,
            generation: session.chat_generation,
            before: session.chat_before,
        };
        self.chat.history_error.clear();
        self.chat.follow_bottom = false;
        self.request(command, pending);
        cx.notify();
    }
    pub(super) fn render_chat(
        &self,
        channel: &crate::model::Channel,
        view: &Entity<Self>,
    ) -> AnyElement {
        let can_send = self.chat_input_available();
        let toggle = view.clone();
        let latest = view.clone();
        let send = view.clone();
        let drag = view.clone();
        let scrolled = view.downgrade();
        let history = view.clone();
        let items = view.clone();
        let history_pending = self.pending_actions().any(|p| {
            matches!(p, Pending::ChatHistory(id,ch,epoch,generation)
            if self.history_scope_matches(id,ch,*epoch,*generation))
        });
        let scroll_scope = self.chat_history_context();
        self.chat.scroll.set_scroll_handler(move |_, window, _| {
            let view = scrolled.clone();
            let scope = scroll_scope.clone();
            window.on_next_frame(move |_, cx| {
                let _ = view.update(cx, |this, cx| {
                    if scope.is_none() || this.chat_history_context() != scope {
                        return;
                    }
                    this.chat.follow_bottom =
                        f32::from(this.chat.scroll.max_offset_for_scrollbar().y)
                            + f32::from(this.chat.scroll.scroll_px_offset_for_scrollbar().y)
                            <= 4.;
                    if this.chat.follow_bottom && this.chat.unread {
                        this.chat.unread = false;
                        cx.notify();
                    }
                    if this.chat.scroll.logical_scroll_top().item_ix <= 1
                        && this.chat.history_error.is_empty()
                    {
                        this.load_chat_history(cx);
                    }
                });
            });
        });
        let retry_chat = view.clone();
        div()
            .w_full()
            .flex_shrink_0()
            .bg(color(BG))
            .flex()
            .flex_col()
            .h(px(if self.chat.collapsed {
                36.
            } else {
                self.chat.height
            }))
            .child(
                div()
                    .id("text-panel-resize")
                    .h(px(5.))
                    .w_full()
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(color(LINE))
                    .cursor_row_resize()
                    .hover(|s| s.bg(color(Color::HoverOverlay)))
                    .on_mouse_down(gpui_kit::MouseButton::Left, move |event, _, cx| {
                        drag.update(cx, |this, cx| {
                            this.chat.collapsed = false;
                            this.chat.resize_drag =
                                Some((f32::from(event.position.y), this.chat.height));
                            cx.notify();
                        });
                        cx.stop_propagation();
                    }),
            )
            .child(
                div()
                    .h(px(30.))
                    .px_3()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("toggle-channel-text")
                            .icon(if self.chat.collapsed {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            })
                            .ghost()
                            .tooltip(if self.chat.collapsed {
                                "展开频道文字"
                            } else {
                                "收起频道文字"
                            })
                            .on_click(move |_, _, cx| {
                                toggle.update(cx, |this, cx| {
                                    this.chat.collapsed = !this.chat.collapsed;
                                    cx.notify();
                                });
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(color(MUTED))
                            .child(format!("频道文字 · {}", channel.name)),
                    )
                    .when(self.chat.unread, |header| {
                        header.child(
                            Button::new("latest-channel-text")
                                .label("新消息")
                                .icon(IconName::ArrowDown)
                                .ghost()
                                .on_click(move |_, _, cx| {
                                    latest.update(cx, |this, cx| {
                                        this.chat.collapsed = false;
                                        this.chat.unread = false;
                                        this.chat.follow_bottom = true;
                                        this.chat.scroll_to_bottom();
                                        cx.notify();
                                    });
                                }),
                        )
                    }),
            )
            .when(!self.chat.collapsed, |panel| {
                panel
                    .child(
                        div()
                            .id("channel-transcript")
                            .flex_1()
                            .min_h_0()
                            .px_3()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .relative()
                            .when(self.workspace.session.chat_state == "ready", |panel| panel.child(
                                div().h(px(28.)).flex_shrink_0().flex().items_center().gap_2().overflow_hidden().text_xs().text_color(color(MUTED))
                                    .when(history_pending, |row| row.child("正在加载更早消息…"))
                                    .when(!history_pending && self.workspace.session.chat_history_limited, |row| row.child("已达本地浏览上限，重新进入频道可查看最新消息"))
                                    .when(!history_pending && !self.workspace.session.chat_history_limited && !self.chat.history_error.is_empty(), |row|
                                        row.child(div().flex_1().min_w_0().truncate().child(self.chat.history_error.clone())).child(Button::new("retry-chat-history").label("重试").ghost().h(px(22.)).text_xs()
                                            .on_click({ let history=history.clone(); move |_,_,cx| history.update(cx,|this,cx|this.load_chat_history(cx)) })))
                                    .when(!history_pending && !self.workspace.session.chat_history_limited && self.chat.history_error.is_empty() && self.workspace.session.chat_has_more, |row|
                                        row.child(Button::new("load-chat-history").label("加载更早消息").ghost().h(px(22.)).text_xs()
                                            .on_click(move |_,_,cx| history.update(cx,|this,cx|this.load_chat_history(cx)))))
                            ))
                            .when(self.workspace.session.chat_state == "loading"
                                && self.loading_notice.visible(Instant::now()), |list| {
                                list.child(
                                    div()
                                        .py_2()
                                        .text_xs()
                                        .text_color(color(MUTED))
                                        .child("正在加载频道消息…"),
                                )
                            })
                            .when(self.workspace.session.chat_state == "failed", |list| {
                                list.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .py_2()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(color(RED))
                                                .child("频道消息加载失败"),
                                        )
                                        .child(
                                            Button::new("retry-channel-chat")
                                                .label("重试")
                                                .on_click(move |_, _, cx| {
                                                    retry_chat.update(cx, |this, cx| {
                                                        if this.workspace.session.chat_state != "failed"
                                                            || !this.workspace.connected()
                                                        {
                                                            return;
                                                        }
                                                        let session = this.workspace.session.id.clone();
                                                        let channel = this.workspace.session.channel_id.clone();
                                                        let epoch = this.workspace.session.chat_epoch;
                                                    Arc::make_mut(&mut this.workspace).session.chat_state = "loading".into();
                                                        this.pending.retain(|_, pending| !matches!(pending.action, Pending::ChatRetry(..)));
                                                        this.request(
                                                            Command::RetryChannelChat { session: session.clone(), channel: channel.clone() },
                                                            Pending::ChatRetry(session, channel, epoch),
                                                        );
                                                        cx.notify();
                                                    });
                                                }),
                                        ),
                                )
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .relative()
                                    .when(
                                        self.workspace.messages.is_empty()
                                            && !matches!(
                                                self.workspace.session.chat_state.as_str(),
                                                "loading" | "failed"
                                            ),
                                        |body| {
                                            body.child(
                                                div()
                                                    .absolute()
                                                    .inset_0()
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .text_xs()
                                                    .text_color(color(MUTED))
                                                    .child("暂无频道消息"),
                                            )
                                        },
                                    )
                                    .child(
                                gpui_kit::list(self.chat.scroll.clone(), move |index, _, cx| {
                                        let this = items.read(cx);
                                        let Some(message) = this.workspace.messages.get(index) else { return div().into_any_element(); };
                                        let view = items.clone();
                                        let retry = view.clone();
                                        let retry_id = message.id.clone();
                                        let copy_text = message.text.clone();
                                        let local_time = message_datetime(&message.created_at, &Local);
                                        let row = div()
                                            .hover(|s| s.bg(color(Color::HighlightOverlay)))
                                            .context_menu(move |menu, _, _| {
                                                let text = copy_text.clone();
                                                menu.item(
                                                    PopupMenuItem::new("复制")
                                                        .icon(IconName::Copy)
                                                        .on_click(move |_, _, cx| {
                                                            cx.write_to_clipboard(
                                                                gpui_kit::ClipboardItem::new_string(text.clone()),
                                                            );
                                                        }),
                                                )
                                            })
                                            .py_1()
                                            .px_1()
                                            .rounded(px(4.))
                                            .flex()
                                            .items_start()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .w(rems(52. / 14.))
                                                    .flex_shrink_0()
                                                    .whitespace_nowrap()
                                                    .text_xs()
                                                    .text_color(color(MUTED))
                                                    .child(local_time.map(|time| time.format("%H:%M:%S").to_string())
                                                        .unwrap_or_else(|| "时间未知".into())),
                                            )
                                            .child(
                                                div()
                                                    .max_w(rems(100. / 14.))
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_start()
                                                    .text_xs()
                                                    .text_color(color(message_author_color(
                                                        message,
                                                    )))
                                                    .child(
                                                        div()
                                                            .min_w_0()
                                                            .truncate()
                                                            .child(message.author.clone()),
                                                    )
                                                    .child(div().flex_shrink_0().child(":")),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_sm()
                                                    .text_color(color(TEXT))
                                                    .child(message.text.clone())
                                                    .when(!message.error.is_empty(), |body| {
                                                        body.child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(color(RED))
                                                                .child(message.error.clone()),
                                                        )
                                                    })
                                                    .when(
                                                        matches!(
                                                            message.status.as_str(),
                                                            "sending" | "failed" | "unconfirmed"
                                                        ),
                                                        |body| {
                                                            body.child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(color(
                                                                        message_status_color(
                                                                            &message.status,
                                                                        ),
                                                                    ))
                                                                    .child(message_status_label(
                                                                        &message.status,
                                                                    )),
                                                            )
                                                        },
                                                    ),
                                            )
                                            .children(
                                                message
                                                    .text
                                                    .split_whitespace()
                                                    .filter(|word| {
                                                        word.starts_with("https://")
                                                            || word.starts_with("http://")
                                                    })
                                                    .take(8)
                                                    .enumerate()
                                                    .map(|(i, url)| {
                                                        let url = url.to_owned();
                                                        Button::new(SharedString::from(format!(
                                                            "link-{}-{i}",
                                                            message.id
                                                        )))
                                                        .icon(IconName::ExternalLink)
                                                        .ghost()
                                                        .tooltip(url.clone())
                                                        .on_click(move |_, _, cx| cx.open_url(&url))
                                                    }),
                                            )
                                            .when(
                                                matches!(
                                                    message.status.as_str(),
                                                    "failed" | "unconfirmed"
                                                ),
                                                |row| {
                                                    row.child(
                                                        Button::new(SharedString::from(format!(
                                                            "retry-{}",
                                                            message.id
                                                        )))
                                                        .icon(IconName::Undo2)
                                                        .ghost()
                                                        .tooltip("重试发送")
                                                        .on_click(move |_, _, cx| {
                                                            retry.update(cx, |this, cx| {
                                                                this.retry_message(
                                                                    retry_id.clone(),
                                                                    false,
                                                                    cx,
                                                                )
                                                            });
                                                        }),
                                                    )
                                                },
                                            );
                                        div()
                                            .id(SharedString::from(format!("text-{}", message.id)))
                                            .pr(px(20.))
                                            .when(chat_starts_day(&this.workspace.messages, index, &Local), |item| {
                                                item.child(
                                                    div()
                                                        .h(px(CHAT_DATE_SEPARATOR_HEIGHT))
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .gap_2()
                                                        .text_xs()
                                                        .text_color(color(MUTED))
                                                        .child(div().w(px(32.)).h(px(1.)).bg(color(LINE)))
                                                        .child(local_time.map(|time| time.format("%Y-%m-%d").to_string())
                                                            .unwrap_or_else(|| "日期未知".into()))
                                                        .child(div().w(px(32.)).h(px(1.)).bg(color(LINE))),
                                                )
                                            })
                                            .child(row)
                                            .into_any_element()
                                    }).size_full()
                                ).vertical_scrollbar(&self.chat.scroll),
                            ),
                    )
                    .child(
                        div()
                            .mx_3()
                            .my_2()
                            .min_w_0()
                            .h(px(64.))
                            .flex_shrink_0()
                            .relative()
                            .rounded(px(6.))
                            .border_1()
                            .border_color(color(LINE))
                            .bg(color(Color::SubtleOverlay))
                            .child(
                                Textarea::new(&self.chat.input)
                                    .appearance(false)
                                    .w_full()
                                    .h_full()
                                    .pr(px(80.))
                                    .disabled(!can_send),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .right(px(5.))
                                    .bottom(px(5.))
                                    .occlude()
                                    .flex()
                                    .gap_1()
                                    .child(self.render_emoji_picker(view))
                                    .child(div()
                                    .size(px(28.))
                                    .rounded(px(5.))
                                    .border_1()
                                    .border_color(color(Color::Transparent))
                                    .hover(|s| s.border_color(color(Color::ControlBorder)))
                                    .child(
                                        Button::new("send-message")
                                            .icon(IconName::ArrowUp)
                                            .text()
                                            .size_full()
                                            .tooltip("发送消息")
                                            .disabled(!can_send)
                                            .on_click(move |_, window, cx| {
                                                send.update(cx, |this, cx| {
                                                    this.send_message(window, cx)
                                                });
                                            }),
                                    )),
                            ),
                    )
            })
            .into_any_element()
    }
}

pub(super) fn update_chat_list(
    list: &gpui_kit::ListState,
    old: &[crate::model::Message],
    new: &[crate::model::Message],
    follow_bottom: bool,
) {
    let top = list.logical_scroll_top();
    let anchor = old.get(top.item_ix).map(|m| &m.id);
    let prefix = (0..old.len().min(new.len()))
        .take_while(|index| same_chat_list_item(old, *index, new, *index))
        .count();
    let suffix = (0..(old.len() - prefix).min(new.len() - prefix))
        .take_while(|offset| {
            same_chat_list_item(old, old.len() - 1 - offset, new, new.len() - 1 - offset)
        })
        .count();
    if prefix != old.len() || prefix != new.len() {
        list.splice(prefix..old.len() - suffix, new.len() - prefix - suffix);
        if !follow_bottom
            && let Some(index) = anchor.and_then(|id| new.iter().position(|m| &m.id == id))
        {
            // A prepended page can move the date heading off the visible message.
            let heading_delta = i32::from(chat_starts_day(new, index, &Local))
                - i32::from(chat_starts_day(old, top.item_ix, &Local));
            list.scroll_to(gpui_kit::ListOffset {
                item_ix: index,
                offset_in_item: (top.offset_in_item
                    + px(heading_delta as f32 * CHAT_DATE_SEPARATOR_HEIGHT))
                .max(px(0.)),
            });
        }
    }
}

pub(super) fn same_chat_list_item(
    old: &[crate::model::Message],
    old_index: usize,
    new: &[crate::model::Message],
    new_index: usize,
) -> bool {
    if !same_chat_row(&old[old_index], &new[new_index]) {
        return false;
    }
    let old_previous = old_index.checked_sub(1).map(|index| &old[index].created_at);
    let new_previous = new_index.checked_sub(1).map(|index| &new[index].created_at);
    old_previous == new_previous
        || chat_starts_day(old, old_index, &Local) == chat_starts_day(new, new_index, &Local)
}

fn same_chat_row(a: &crate::model::Message, b: &crate::model::Message) -> bool {
    a.id == b.id
        && a.text == b.text
        && a.author == b.author
        && a.is_self == b.is_self
        && a.created_at == b.created_at
        && a.status == b.status
        && a.error == b.error
}

pub(super) fn message_author_color(message: &crate::model::Message) -> crate::theme::Color {
    if message.is_self { MINT } else { ICE }
}

pub(super) fn chat_retry_is_current(
    workspace: &Workspace,
    session: &str,
    channel: &str,
    epoch: u32,
) -> bool {
    workspace.connected()
        && workspace.session.id == session
        && workspace.session.channel_id == channel
        && workspace.session.chat_epoch == epoch
        && workspace.session.chat_state == "loading"
}

pub(super) fn message_datetime(
    value: &str,
    timezone: &impl chrono::TimeZone,
) -> Option<chrono::NaiveDateTime> {
    Some(
        DateTime::parse_from_rfc3339(value)
            .ok()?
            .with_timezone(timezone)
            .naive_local(),
    )
}

pub(super) fn chat_starts_day(
    messages: &[crate::model::Message],
    index: usize,
    timezone: &impl chrono::TimeZone,
) -> bool {
    index == 0 || {
        let date = |value: &str| message_datetime(value, timezone).map(|time| time.date());
        date(&messages[index].created_at) != date(&messages[index - 1].created_at)
    }
}

pub(super) fn draft_key(workspace: &Workspace) -> String {
    let owner = if workspace.session.mode == "preview" {
        "preview".to_string()
    } else if workspace.session.server_id.is_empty() {
        "offline".to_string()
    } else {
        workspace.session.server_id.clone()
    };
    format!("{owner}\u{0}{}", workspace.session.channel_id)
}

pub(super) fn composer_height(requested: f32, viewport_height: f32) -> f32 {
    requested.clamp(160., (viewport_height * 0.55).clamp(160., 480.))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Message;

    #[test]
    fn author_color_uses_server_self_flag_instead_of_reused_member_id() {
        let reused_slot_peer_history = Message {
            id: "chat-1".into(),
            author_id: "1".into(),
            is_self: false,
            text: "from earlier holder of slot 1".into(),
            ..Default::default()
        };
        let own_earlier_session_history = Message {
            id: "chat-2".into(),
            author_id: "42".into(),
            is_self: true,
            text: "from my previous connection".into(),
            ..Default::default()
        };
        assert_eq!(message_author_color(&reused_slot_peer_history), ICE);
        assert_eq!(message_author_color(&own_earlier_session_history), MINT);
        let mut flipped = reused_slot_peer_history.clone();
        flipped.is_self = true;
        assert!(!same_chat_row(&reused_slot_peer_history, &flipped));
    }
}
