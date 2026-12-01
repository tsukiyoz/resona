use super::*;
use crate::presentation::server_page;

#[derive(Clone)]
pub(super) struct ChannelDrag {
    session: String,
    server: String,
    channel: String,
    name: String,
}

#[derive(Clone)]
struct MemberDrag {
    target: UserPlaybackTarget,
    name: String,
}

struct ChannelDragPreview {
    name: String,
    offset: gpui_kit::Point<gpui_kit::Pixels>,
}

impl Render for ChannelDragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .pl(self.offset.x + px(12.))
            .pt(self.offset.y + px(12.))
            .child(
                div()
                    .w(px(200.))
                    .h(px(34.))
                    .px_3()
                    .flex()
                    .items_center()
                    .rounded(px(5.))
                    .bg(color(PANEL_2))
                    .border_1()
                    .border_color(color(LINE))
                    .text_sm()
                    .text_color(color(TEXT))
                    .overflow_hidden()
                    .child(div().truncate().child(self.name.clone())),
            )
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum SidePanel {
    Servers,
    Details,
}

pub(super) struct PanelDrag {
    pub(super) panel: SidePanel,
    start_x: f32,
    start_width: f32,
    pub(super) width: f32,
}

impl PanelDrag {
    pub(super) fn move_to(&mut self, x: f32) {
        let direction = if self.panel == SidePanel::Servers {
            1.
        } else {
            -1.
        };
        let raw = self.start_width + (x - self.start_x) * direction;
        // Separate close/reopen thresholds prevent flicker at the snap boundary.
        let (closed, close_at, reopen_at, min, max) = match self.panel {
            SidePanel::Servers => (52., 92., 116., 144., 172.),
            SidePanel::Details => (0., 132., 156., 220., 280.),
        };
        self.width = if raw <= close_at || (self.width == closed && raw < reopen_at) {
            closed
        } else {
            raw.clamp(min, max)
        };
    }
}

impl ResonaApp {
    pub(super) fn join_channel(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.closing
            || self.resources_blocked()
            || !self.workspace.session.switching_channel_id.is_empty()
            || !self.workspace.session.sending_message_id.is_empty()
            || self.workspace.session.channel_id == id
            || self.pending_actions().any(|p| {
                matches!(
                    p,
                    Pending::Workspace(WorkspaceAction::SelectChannel) | Pending::Send(_)
                )
            })
        {
            return;
        }
        if self
            .workspace
            .channels
            .iter()
            .any(|ch| ch.id == id && ch.admin_only)
            && !matches!(
                self.workspace.session.server_role.as_str(),
                "owner" | "admin"
            )
        {
            self.error = "仅管理员可进入".into();
            cx.notify();
            return;
        }
        self.set_push_to_talk(false, cx);
        self.error.clear();
        self.request(
            Command::SelectChannel { id: id.into() },
            Pending::Workspace(WorkspaceAction::SelectChannel),
        );
    }

    fn selected_profile(&self) -> Option<&ServerProfile> {
        self.workspace
            .servers
            .iter()
            .find(|s| s.id == self.selected_server)
    }

    pub(super) fn server_page(&self) -> ServerPage {
        server_page(
            &self.workspace,
            &self.selected_server,
            self.resource_state,
            self.pending_actions().any(|pending| {
                connection_request_matches(pending, &self.selected_server, self.connect_revision)
            }),
            self.pending_actions().any(|pending| {
                matches!(
                    pending,
                    Pending::Workspace(WorkspaceAction::DisconnectServer)
                )
            }),
        )
    }

    pub(super) fn cancel_connection(&mut self, server_id: &str, cx: &mut Context<Self>) {
        let started = (self.workspace.session.server_id == server_id
            && matches!(
                self.workspace.session.mode.as_str(),
                "connecting" | "reconnecting" | "connected"
            ))
            || self.pending_actions().any(|pending| {
                matches!(pending, Pending::Connect(id, _, revision)
                    if id == server_id && *revision == self.connect_revision)
            });
        self.connect_revision = self.connect_revision.wrapping_add(1);
        self.connect_error.clear();
        if started {
            self.request(
                Command::DisconnectServer,
                Pending::Workspace(WorkspaceAction::DisconnectServer),
            );
        }
        cx.notify();
    }

    pub(super) fn channel_pending(&self) -> bool {
        self.pending_actions().any(|p| matches!(p, Pending::ChannelMutation { session, .. } | Pending::ChannelOrder(session) if *session == self.workspace.session.id))
    }

    fn channel_order_allowed(&self) -> bool {
        self.workspace.connected()
            && self.selected_server == self.workspace.session.server_id
            && self.workspace.session.can_reorder_channels
            && self.resource_state == ResourceState::Ready
            && self.resource_interest == Some((true, true))
            && !navigation_blocked(self.modal.as_ref(), self.closing)
            && !self.channel_pending()
            && !self.speaking_transition_pending()
    }

    pub(super) fn channel_drag_current(&self, drag: &ChannelDrag) -> bool {
        self.channel_order_allowed()
            && channel_drag_matches(&self.workspace, &self.selected_server, drag)
    }

    fn reorder_channel(
        &mut self,
        drag: &ChannelDrag,
        target: &str,
        after: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.channel_drag_current(drag) {
            return;
        }
        let Some(before) =
            channel_drop_before(&self.workspace.channels, &drag.channel, target, after)
        else {
            return;
        };
        self.error.clear();
        self.request(
            Command::ReorderChannel {
                session: drag.session.clone(),
                id: drag.channel.clone(),
                before: (!before.is_empty()).then_some(before),
            },
            Pending::ChannelOrder(drag.session.clone()),
        );
        cx.notify();
    }

    fn channel_drop_zone(&self, target: &str, after: bool, view: &Entity<Self>) -> AnyElement {
        let check = view.clone();
        let check_target = target.to_owned();
        let entity = view.clone();
        let target = target.to_owned();
        div()
            .id(SharedString::from(format!("channel-drop-{target}-{after}")))
            .absolute()
            .left_0()
            .right_0()
            .h(px(17.))
            .cursor_move()
            .map(|zone| {
                if after {
                    zone.bottom_0().border_b_2()
                } else {
                    zone.top_0().border_t_2()
                }
            })
            .border_color(color(Color::Transparent))
            .can_drop(move |value, _, cx| {
                let Some(drag) = value.downcast_ref::<ChannelDrag>() else {
                    return false;
                };
                let this = check.read(cx);
                this.channel_drag_current(drag)
                    && channel_drop_before(
                        &this.workspace.channels,
                        &drag.channel,
                        &check_target,
                        after,
                    )
                    .is_some()
            })
            .drag_over::<ChannelDrag>(|style, _, _, _| style.border_color(color(ICE)))
            .on_drop(move |drag: &ChannelDrag, _, cx| {
                entity.update(cx, |this, cx| {
                    this.reorder_channel(drag, &target, after, cx)
                });
            })
            .into_any_element()
    }

    fn begin_connect(&mut self, server_id: String, cx: &mut Context<Self>) {
        if navigation_blocked(self.modal.as_ref(), self.closing) || self.is_busy() {
            return;
        }
        if !self.check_connection_profile(&server_id) {
            cx.notify();
            return;
        }
        if self.microphone_test.enabled || self.microphone_test.busy {
            self.configure_microphone_test(false, cx);
        }
        self.connect_error.clear();
        self.connect_revision = self.connect_revision.wrapping_add(1);
        if can_prepare_voice_preferences(&self.workspace.session.mode) {
            self.store_voice_preferences(Some(server_id));
        } else {
            self.request_connection_credentials(server_id);
        }
        cx.notify();
    }

    pub(super) fn request_connection_credentials(&mut self, server_id: String) {
        if !self.check_connection_profile(&server_id) {
            return;
        }
        self.request(
            Command::GetServerCredentialStatus {
                id: server_id.clone(),
            },
            Pending::Credential(server_id, self.connect_revision),
        );
    }

    pub(super) fn check_connection_profile(&mut self, server_id: &str) -> bool {
        match self
            .workspace
            .servers
            .iter()
            .find(|server| server.id == server_id)
        {
            Some(server) if server.supports_connection() => true,
            Some(_) => {
                self.error = "此书签版本已停止支持，请重新添加服务器连接信息".into();
                false
            }
            None => {
                self.error = "服务器书签不存在".into();
                false
            }
        }
    }

    pub(super) fn navigation_width(&self) -> f32 {
        if let Some(drag) = &self.panel_drag
            && drag.panel == SidePanel::Servers
        {
            return drag.width;
        }
        if self.preferences.server_sidebar_collapsed {
            52.
        } else {
            172.
        }
    }

    pub(super) fn details_width(&self) -> f32 {
        self.panel_drag
            .as_ref()
            .filter(|drag| drag.panel == SidePanel::Details)
            .map_or(280., |drag| drag.width)
    }

    pub(super) fn finish_panel_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.panel_drag.take() else {
            return;
        };
        match drag.panel {
            SidePanel::Servers => {
                let collapsed = drag.width == 52.;
                if self.preferences.server_sidebar_collapsed != collapsed {
                    self.preferences.server_sidebar_collapsed = collapsed;
                    self.save_preferences(cx);
                }
            }
            SidePanel::Details if drag.width == 0. => self.clear_selected_details(),
            SidePanel::Details => {}
        }
        cx.notify();
    }

    pub(super) fn panel_handle(&self, panel: SidePanel, view: &Entity<Self>) -> AnyElement {
        let entity = view.clone();
        div()
            .id(if panel == SidePanel::Servers {
                "server-panel-drag"
            } else {
                "detail-panel-drag"
            })
            .absolute()
            .top_0()
            .bottom_0()
            .w(px(6.))
            .when(panel == SidePanel::Servers, |handle| handle.right_0())
            .when(panel == SidePanel::Details, |handle| handle.left_0())
            .cursor_col_resize()
            .hover(|style| style.bg(color(Color::HoverOverlay)))
            .on_mouse_down(gpui_kit::MouseButton::Left, move |event, _, cx| {
                entity.update(cx, |this, cx| {
                    if this.closing || this.modal.is_some() {
                        return;
                    }
                    let width = match panel {
                        SidePanel::Servers => this.navigation_width(),
                        SidePanel::Details => this.details_width(),
                    };
                    this.chat.resize_drag = None;
                    this.panel_drag = Some(PanelDrag {
                        panel,
                        start_x: f32::from(event.position.x),
                        start_width: width,
                        width,
                    });
                    cx.notify();
                });
                cx.stop_propagation();
            })
            .into_any_element()
    }

    pub(super) fn render_rail(&self, view: &Entity<Self>) -> AnyElement {
        let collapsed = self.navigation_width() == 52.;
        let mut servers = div().flex().flex_col().gap_1().p_1().w_full();
        for server in &self.workspace.servers {
            let id = server.id.clone();
            let entity = view.clone();
            let menu_entity = view.clone();
            let menu_id = id.clone();
            let keyboard_entity = view.clone();
            let keyboard_id = id.clone();
            let online = self.workspace.connected() && self.workspace.session.server_id == id;
            let tooltip = format!("{}{}", server.name, if online { " · 在线" } else { "" });
            servers = servers.child(
                div()
                    .id(SharedString::from(format!("server-menu-{id}")))
                    .flex_shrink_0()
                    .child(
                        div()
                            .id(SharedString::from(format!("server-{id}")))
                            .tab_index(0)
                            .h(px(42.))
                            .w_full()
                            .flex_shrink_0()
                            .px_2()
                            .flex()
                            .items_center()
                            .gap_2()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .bg(color(if self.selected_server == id {
                                Color::HighlightOverlay
                            } else {
                                Color::Transparent
                            }))
                            .hover(|s| s.bg(color(HOVER)))
                            .tooltip(move |window, cx| {
                                Tooltip::new(tooltip.clone()).build(window, cx)
                            })
                            .on_key_down(move |event, window, cx| {
                                if event.keystroke.key == "f2" {
                                    keyboard_entity.update(cx, |this, cx| {
                                        if navigation_blocked(this.modal.as_ref(), this.closing) {
                                            return;
                                        }
                                        let profile = this
                                            .workspace
                                            .servers
                                            .iter()
                                            .find(|p| p.id == keyboard_id)
                                            .cloned();
                                        if let Some(profile) = profile {
                                            this.open_server_form(Some(profile), window, cx);
                                        }
                                    });
                                    cx.stop_propagation();
                                }
                            })
                            .on_click(move |event, _, cx| {
                                entity.update(cx, |this, cx| {
                                    if navigation_blocked(this.modal.as_ref(), this.closing) {
                                        return;
                                    }
                                    this.selected_server = id.clone();
                                    if (event.is_keyboard() || event.click_count() >= 2)
                                        && !this.is_busy()
                                    {
                                        this.begin_connect(id.clone(), cx);
                                    }
                                    cx.notify();
                                });
                            })
                            .child(
                                div()
                                    .size(px(24.))
                                    .flex_shrink_0()
                                    .rounded(px(5.))
                                    .bg(color(Color::Avatar))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_xs()
                                    .text_color(color(if online { MINT } else { TEXT }))
                                    .child(server.name.chars().next().unwrap_or('?').to_string()),
                            )
                            .when(!collapsed, |row| {
                                row.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .truncate()
                                        .child(server.name.clone()),
                                )
                                .when(online, |row| {
                                    row.child(div().size(px(5.)).rounded_full().bg(color(MINT)))
                                })
                            })
                            .context_menu(move |menu, _, _| {
                                let editing = menu_id.clone();
                                let deleting = menu_id.clone();
                                let edit = menu_entity.clone();
                                let delete = menu_entity.clone();
                                menu.item(
                                    PopupMenuItem::new("编辑服务器")
                                        .icon(IconName::Settings2)
                                        .on_click(move |_, window, cx| {
                                            edit.update(cx, |this, cx| {
                                                let profile = this
                                                    .workspace
                                                    .servers
                                                    .iter()
                                                    .find(|p| p.id == editing)
                                                    .cloned();
                                                if let Some(profile) = profile {
                                                    this.open_server_form(
                                                        Some(profile),
                                                        window,
                                                        cx,
                                                    );
                                                }
                                            });
                                        }),
                                )
                                .separator()
                                .item(
                                    PopupMenuItem::new("删除服务器")
                                        .icon(IconName::Delete)
                                        .on_click(move |_, _, cx| {
                                            delete.update(cx, |this, cx| {
                                                this.server_error.clear();
                                                this.modal = Some(Modal::Delete {
                                                    server_id: deleting.clone(),
                                                });
                                                cx.notify();
                                            });
                                        }),
                                )
                            }),
                    ),
            );
        }
        let toggle = view.clone();
        let add = view.clone();
        let mut footer = div().p_1().flex_shrink_0().flex().flex_col().gap_1();
        #[cfg(debug_assertions)]
        {
            let preview = view.clone();
            footer = footer.child(
                Button::new("preview-navigation")
                    .icon(IconName::Eye)
                    .ghost()
                    .when(!collapsed, |button| button.label("本地预览"))
                    .tooltip("本地预览")
                    .disabled(self.is_busy())
                    .on_click(move |_, _, cx| {
                        preview.update(cx, |this, cx| {
                            this.selected_server = "__preview__".into();
                            if this.workspace.session.mode != "preview"
                                && !this.workspace.connected()
                            {
                                this.request(
                                    Command::OpenPreview,
                                    Pending::Workspace(WorkspaceAction::Preview),
                                );
                            }
                            cx.notify();
                        });
                    }),
            );
        }
        footer = footer.child(
            Button::new("add-server")
                .icon(IconName::Plus)
                .ghost()
                .when(!collapsed, |button| button.label("添加服务器"))
                .tooltip("添加服务器")
                .on_click(move |_, window, cx| {
                    add.update(cx, |this, cx| this.open_server_form(None, window, cx));
                }),
        );
        div()
            .relative()
            .w(px(self.navigation_width()))
            .h_full()
            .flex_shrink_0()
            .bg(color(Color::Sidebar))
            .border_r_1()
            .border_color(color(LINE))
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(62.))
                    .flex_shrink_0()
                    .px_1()
                    .flex()
                    .items_center()
                    .justify_between()
                    .when(!collapsed, |header| {
                        header.child(
                            div()
                                .pl_2()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    img(self.logos[usize::from(theme::is_light())].clone())
                                        .size(px(24.)),
                                )
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .child("Resona"),
                                ),
                        )
                    })
                    .child(
                        Button::new("toggle-server-sidebar")
                            .icon(if collapsed {
                                IconName::PanelLeftOpen
                            } else {
                                IconName::PanelLeftClose
                            })
                            .ghost()
                            .tooltip(if collapsed {
                                "展开服务器栏"
                            } else {
                                "收起服务器栏"
                            })
                            .on_click(move |_, _, cx| {
                                toggle.update(cx, |this, cx| {
                                    this.preferences.server_sidebar_collapsed =
                                        !this.preferences.server_sidebar_collapsed;
                                    this.save_preferences(cx);
                                    cx.notify();
                                });
                            }),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(servers.overflow_y_scrollbar()),
            )
            .child(footer)
            .child(self.panel_handle(SidePanel::Servers, view))
            .into_any_element()
    }

    pub(super) fn render_sidebar(&self, view: &Entity<Self>, dragging: bool) -> AnyElement {
        let page = self.server_page();
        let preview_selected = self.selected_server == "__preview__";
        let profile = self.selected_profile().cloned();
        let showing_session = if self.workspace.session.mode == "preview" {
            preview_selected || profile.is_none()
        } else {
            !preview_selected && self.selected_server == self.workspace.session.server_id
        };
        let title = if preview_selected
            || (profile.is_none() && self.workspace.session.mode == "preview")
        {
            "本地预览".to_string()
        } else {
            profile
                .as_ref()
                .map(|p| p.name.clone())
                .unwrap_or_else(|| "频道".into())
        };
        let header = div()
            .h(px(62.))
            .flex_shrink_0()
            .px_1()
            .flex()
            .items_center()
            .gap_1()
            .when(
                showing_session
                    && page == ServerPage::Channels
                    && self.workspace.connected()
                    && !self.resources_blocked()
                    && self.workspace.session.can_manage_channels,
                |header| {
                    let view = view.clone();
                    header.child(
                        Button::new("create-channel")
                            .icon(IconName::Plus)
                            .ghost()
                            .disabled(self.channel_pending() || self.resources_blocked())
                            .tooltip("新建频道")
                            .on_click(move |_, window, cx| {
                                view.update(cx, |this, cx| {
                                    this.open_channel_form(
                                        this.workspace.session.id.clone(),
                                        String::new(),
                                        false,
                                        window,
                                        cx,
                                    );
                                });
                            }),
                    )
                },
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .pl_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .truncate()
                            .child(title),
                    )
                    .when(page == ServerPage::Channels, |name| name.child(
                        div()
                            .text_size(rems(10. / 14.))
                            .text_color(color(MUTED))
                            .truncate()
                            .child(if showing_session {
                                if self.pending_actions().any(|p| matches!(p, Pending::ChannelOrder(session) if *session == self.workspace.session.id)) {
                                    "正在保存频道顺序…".into()
                                } else {
                                    self.session_label()
                                }
                            } else {
                                "未连接".into()
                            }),
                    )),
            )
            .when(
                showing_session
                    && page == ServerPage::Channels
                    && self.workspace.connected()
                    && !self.resources_blocked()
                    && (!self.workspace.session.server_role.is_empty()
                        || self.workspace.session.can_claim_owner),
                |header| {
                    let view = view.clone();
                    header.child(
                        Button::new("server-ownership")
                            .icon(IconName::Settings2)
                            .ghost()
                            .tooltip("服务器身份与权限")
                            .on_click(move |_, window, cx| {
                                view.update(cx, |this, cx| this.open_ownership(window, cx));
                            }),
                    )
                },
            );
        let mut sidebar = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex_shrink_0()
            .bg(color(PANEL))
            .border_r_1()
            .border_color(color(LINE))
            .flex()
            .flex_col()
            .child(header);
        if page == ServerPage::Channels {
            sidebar = sidebar.child(self.render_channels(view, dragging));
        } else {
            sidebar = sidebar.child(self.render_server_entry(page, view));
        }
        if showing_session && page == ServerPage::Channels {
            let status = presentation::session_status(&self.workspace);
            let show_detail = !status.detail.is_empty()
                && !(self.workspace.connected()
                    && self.workspace.session.error.is_empty()
                    && self.workspace.session.credential_error.is_empty()
                    && !matches!(
                        self.workspace.session.member_sync_state.as_str(),
                        "limited" | "pending"
                    ));
            if show_detail {
                sidebar = sidebar.child(
                    div()
                        .px_3()
                        .py_2()
                        .flex_shrink_0()
                        .text_size(rems(10. / 14.))
                        .text_color(color(status.tone))
                        .child(status.detail),
                );
            }
        }
        sidebar.into_any_element()
    }

    fn render_channels(&self, view: &Entity<Self>, dragging: bool) -> AnyElement {
        let native_session = self.workspace.connected();
        let current = self.workspace.session.channel_id.clone();
        let switching = self.workspace.session.switching_channel_id.clone();
        let users = self.workspace.users.clone();
        let transition_pending = self.closing || self.speaking_transition_pending();
        let rows = ordered_channels(&self.workspace.channels)
            .into_iter()
            .map(|(channel, depth)| {
                if channel.kind == "separator" {
                    if channel.name.trim().is_empty() {
                        return div().h(px(18.)).into_any_element();
                    }
                    if channel.repeat {
                        let repeated = channel.name.chars().cycle().take(96).collect::<String>();
                        return div()
                            .h(px(28.))
                            .px_3()
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .text_size(rems(10. / 14.))
                            .text_color(color(MUTED))
                            .child(repeated)
                            .into_any_element();
                    }
                    let label = channel.name;
                    let text = || {
                        div()
                            .text_size(rems(10. / 14.))
                            .text_color(color(MUTED))
                            .child(label.clone())
                    };
                    let line = || div().flex_1().h(px(1.)).bg(color(LINE));
                    return match channel.align.as_str() {
                        "left" => div()
                            .h(px(28.))
                            .px_3()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(text())
                            .child(line()),
                        "right" => div()
                            .h(px(28.))
                            .px_3()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(line())
                            .child(text()),
                        _ => div()
                            .h(px(28.))
                            .px_3()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(line())
                            .child(text())
                            .child(line()),
                    }
                    .into_any_element();
                }
                let id = channel.id.clone();
                let selected = id == current;
                let inspecting =
                    self.detail_selection.as_ref() == Some(&DetailSelection::Channel(id.clone()));
                let is_switching = id == switching;
                let locked = channel.password_required;
                let channel_image = self.icon_cache.get(&channel.icon_ref).cloned();
                let menu_entity = view.clone();
                let menu_session = self.workspace.session.id.clone();
                let menu_id = channel.id.clone();
                let entity = view.clone();
                let drag = ChannelDrag {
                    session: self.workspace.session.id.clone(),
                    server: self.workspace.session.server_id.clone(),
                    channel: channel.id.clone(),
                    name: channel.name.clone(),
                };
                let drag_entity = view.clone();
                let drop_id = channel.id.clone();
                let member_rows = users
                    .iter()
                    .filter(|u| u.channel_id == id)
                    .cloned()
                    .map(|user| {
                        let user_id = user.id.clone();
                        let inspecting_user = self.detail_selection.as_ref()
                            == Some(&DetailSelection::User(user_id.clone()));
                        let user_entity = view.clone();
                        let menu_entity = view.clone();
                        let menu_target = UserPlaybackTarget {
                            session: self.workspace.session.id.clone(),
                            user: user.id.clone(),
                            instance: user.instance.clone(),
                        };
                        let member_drag = MemberDrag {
                            target: menu_target.clone(),
                            name: user.nickname.clone(),
                        };
                        let speaking = user_is_speaking(
                            &self.workspace,
                            &self.voice,
                            transition_pending,
                            &user,
                        );
                        div()
                            .id(SharedString::from(format!(
                                "user-menu-{}-{}-{}",
                                menu_target.session, menu_target.user, menu_target.instance
                            )))
                            .child(
                                div()
                                    .id(SharedString::from(format!("tree-user-{user_id}")))
                                    .tab_index(0)
                                    .cursor_pointer()
                                    .when(
                                        can_moderate_user(&self.workspace, &member_drag.target)
                                            && !self.resources_blocked()
                                            && !self.closing,
                                        |row| {
                                            row.on_drag(member_drag, |drag, offset, _, cx| {
                                                cx.new(|_| ChannelDragPreview {
                                                    name: drag.name.clone(),
                                                    offset,
                                                })
                                            })
                                        },
                                    )
                                    .border_l_2()
                                    .border_color(color(if inspecting_user {
                                        Color::SelectionBorder
                                    } else {
                                        Color::Transparent
                                    }))
                                    .hover(|s| s.bg(color(HOVER)))
                                    .on_click(move |_, _, cx| {
                                        user_entity.update(cx, |this, cx| {
                                            this.select_details(
                                                DetailSelection::User(user_id.clone()),
                                                cx,
                                            )
                                        });
                                    })
                                    .h(px(25.))
                                    .pl(px(42.))
                                    .pr_2()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .text_size(rems(11. / 14.))
                                    .text_color(color(if speaking {
                                        TEXT
                                    } else if user.is_self {
                                        MINT
                                    } else {
                                        MUTED
                                    }))
                                    .child(speaking_indicator(&user, &self.voice, speaking, "tree"))
                                    .child(div().flex_1().min_w_0().truncate().child(
                                        if user.is_self {
                                            format!("{} · 我", user.nickname)
                                        } else {
                                            user.nickname
                                        },
                                    ))
                                    .map(|row| {
                                        if user.is_self {
                                            return row.into_any_element();
                                        }
                                        row.context_menu(move |menu, window, cx| {
                                            let this = menu_entity.read(cx);
                                            let current = this.workspace.users.iter().find(|u| {
                                                u.id == menu_target.user
                                                    && u.instance == menu_target.instance
                                            });
                                            let enabled = current.is_some_and(|u| {
                                                !u.is_self
                                                    && u.channel_id
                                                        == this.workspace.session.channel_id
                                            }) && this.workspace.connected()
                                                && this.workspace.session.id == menu_target.session
                                                && !menu_target.instance.is_empty()
                                                && this.capabilities.voice
                                                && !this.closing
                                                && this
                                                    .workspace
                                                    .session
                                                    .switching_channel_id
                                                    .is_empty()
                                                && !this
                                                    .pending_actions()
                                                    .any(|p| matches!(p, Pending::UserPlayback(_)));
                                            let volume = current
                                                .map(|u| u.playback_volume.min(794))
                                                .unwrap_or(100);
                                            let muted = current.is_some_and(|u| u.playback_muted);
                                            let mut menu = menu;
                                            if this.workspace.session.can_moderate_members {
                                                let entity = menu_entity.clone();
                                                let target = menu_target.clone();
                                                let allowed =
                                                    can_moderate_user(&this.workspace, &target)
                                                        && !this.closing
                                                        && !this.resources_blocked();
                                                menu = menu
                                                    .item(
                                                        PopupMenuItem::new("踢出服务器")
                                                            .disabled(!allowed)
                                                            .on_click(move |_, window, cx| {
                                                                entity.update(cx, |this, cx| {
                                                                    if !can_moderate_user(
                                                                        &this.workspace,
                                                                        &target,
                                                                    ) || this.closing
                                                                        || this.resources_blocked()
                                                                    {
                                                                        return;
                                                                    }
                                                                    let nickname = this
                                                                        .workspace
                                                                        .users
                                                                        .iter()
                                                                        .find(|u| {
                                                                            u.id == target.user
                                                                                && u.instance
                                                                                    == target
                                                                                        .instance
                                                                        })
                                                                        .map(|u| u.nickname.clone())
                                                                        .unwrap_or_default();
                                                                    this.close_modal(window, cx);
                                                                    this.modal =
                                                                        Some(Modal::Kick {
                                                                            target: target.clone(),
                                                                            nickname,
                                                                        });
                                                                    cx.notify();
                                                                });
                                                            }),
                                                    )
                                                    .separator();
                                            }
                                            if this.workspace.session.can_poke {
                                                let entity = menu_entity.clone();
                                                let target = menu_target.clone();
                                                let can_poke = !this.closing
                                                    && can_poke_user(&this.workspace, &target)
                                                    && !this
                                                        .pending_actions()
                                                        .any(|p| matches!(p, Pending::Poke(_)));
                                                menu = menu
                                                    .item(
                                                        PopupMenuItem::new("戳一下")
                                                            .disabled(!can_poke)
                                                            .on_click(move |_, _, cx| {
                                                                entity.update(cx, |this, cx| {
                                                                    this.poke_user(
                                                                        target.clone(),
                                                                        cx,
                                                                    )
                                                                });
                                                            }),
                                                    )
                                                    .separator();
                                            }
                                            menu = menu.label(format!(
                                                "本机收听 · {}",
                                                playback_label(volume)
                                            ));
                                            for (label, action, disabled) in [
                                                (
                                                    if muted {
                                                        "取消本机静音"
                                                    } else {
                                                        "在本机静音"
                                                    },
                                                    UserPlaybackAction::Mute(!muted),
                                                    false,
                                                ),
                                                (
                                                    "降低 1 dB",
                                                    UserPlaybackAction::Step(-1),
                                                    volume <= 10,
                                                ),
                                                (
                                                    "提高 1 dB",
                                                    UserPlaybackAction::Step(1),
                                                    volume >= 794,
                                                ),
                                                (
                                                    "恢复原始增益 0 dB",
                                                    UserPlaybackAction::Volume(100),
                                                    volume == 100,
                                                ),
                                            ] {
                                                let entity = menu_entity.clone();
                                                let target = menu_target.clone();
                                                menu = menu.item(
                                                    PopupMenuItem::new(label)
                                                        .disabled(!enabled || disabled)
                                                        .on_click(move |_, _, cx| {
                                                            entity.update(cx, |this, cx| {
                                                                this.user_playback_action(
                                                                    target.clone(),
                                                                    action,
                                                                    cx,
                                                                )
                                                            });
                                                        }),
                                                );
                                            }
                                            let entity = menu_entity.clone();
                                            let target = menu_target.clone();
                                            menu.separator().submenu(
                                                "音量档位",
                                                window,
                                                cx,
                                                move |mut menu, _, _| {
                                                    for db in [-20, -12, -6, 0, 6, 12, 18] {
                                                        let value = playback_from_db(db);
                                                        let entity = entity.clone();
                                                        let target = target.clone();
                                                        menu =
                                                            menu.item(
                                                                PopupMenuItem::new(playback_label(
                                                                    value,
                                                                ))
                                                                .checked(value == volume)
                                                                .disabled(!enabled)
                                                                .on_click(move |_, _, cx| {
                                                                    entity.update(cx, |this, cx| {
                                                            this.user_playback_action(
                                                                target.clone(),
                                                                UserPlaybackAction::Volume(value),
                                                                cx,
                                                            )
                                                        });
                                                                }),
                                                            );
                                                    }
                                                    menu
                                                },
                                            )
                                        })
                                        .into_any_element()
                                    }),
                            )
                            .into_any_element()
                    })
                    .collect::<Vec<_>>();
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id(SharedString::from(format!("channel-{id}")))
                            .relative()
                            .tab_index(0)
                            .h(px(34.))
                            .pl(px(12. + depth as f32 * 14.))
                            .pr_3()
                            .rounded(px(5.))
                            .cursor_pointer()
                            .border_l_2()
                            .border_color(color(if inspecting {
                                Color::SelectionBorder
                            } else {
                                Color::Transparent
                            }))
                            .bg(color(if selected { Color::Selected } else { PANEL }))
                            .hover(|s| s.bg(color(HOVER)))
                            .flex()
                            .items_center()
                            .gap_2()
                            .map(|row| {
                                let check = view.clone();
                                let dest = drop_id.clone();
                                let entity = view.clone();
                                let target = drop_id.clone();
                                row.can_drop(move |value, _, cx| {
                                    value.downcast_ref::<MemberDrag>().is_some_and(|drag| {
                                        let this = check.read(cx);
                                        !this.closing
                                            && this.modal.is_none()
                                            && !this.resources_blocked()
                                            && can_move_user(&this.workspace, &drag.target, &dest)
                                    })
                                })
                                .drag_over::<MemberDrag>(|style, _, _, _| {
                                    style.bg(color(HOVER)).border_color(color(ICE))
                                })
                                .on_drop(
                                    move |drag: &MemberDrag, _, cx| {
                                        entity.update(cx, |this, cx| {
                                            this.moderate_user(
                                                drag.target.clone(),
                                                Moderation::Move {
                                                    channel: target.clone(),
                                                },
                                                cx,
                                            )
                                        });
                                    },
                                )
                            })
                            .when(self.channel_order_allowed(), |row| {
                                row.on_drag(drag, move |drag, offset, _, cx| {
                                    drag_entity.update(cx, |this, _| {
                                        this.channel_drag = Some(drag.clone())
                                    });
                                    cx.new(|_| ChannelDragPreview {
                                        name: drag.name.clone(),
                                        offset,
                                    })
                                })
                            })
                            .on_click(move |event, _, cx| {
                                entity.update(cx, |this, cx| {
                                    if navigation_blocked(this.modal.as_ref(), this.closing) {
                                        return;
                                    }
                                    this.select_details(DetailSelection::Channel(id.clone()), cx);
                                    if !locked && (event.is_keyboard() || event.click_count() >= 2)
                                    {
                                        this.join_channel(&id, cx);
                                    }
                                    cx.notify();
                                });
                            })
                            .child(if let Some(image) = channel_image {
                                img(image).size(rems(16. / 14.)).into_any_element()
                            } else {
                                div()
                                    .w(rems(17. / 14.))
                                    .h(px(20.))
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_color(color(if selected { ICE } else { MUTED }))
                                    .child(if channel.admin_only {
                                        Icon::new(gpui_kit::assets::IconName::Shield)
                                            .size(rems(1.))
                                            .text_color(color(if selected { ICE } else { MUTED }))
                                            .into_any_element()
                                    } else {
                                        div().child("#").into_any_element()
                                    })
                                    .into_any_element()
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .text_color(color(if selected {
                                        TEXT
                                    } else {
                                        Color::SecondaryText
                                    }))
                                    .child(channel.name),
                            )
                            .child(
                                div()
                                    .text_size(rems(10. / 14.))
                                    .text_color(color(if is_switching { AMBER } else { MUTED }))
                                    .child(if is_switching {
                                        "…".into()
                                    } else {
                                        channel.members.to_string()
                                    }),
                            )
                            .when(dragging && self.channel_order_allowed(), |row| {
                                row.child(self.channel_drop_zone(&drop_id, false, view))
                                    .child(self.channel_drop_zone(&drop_id, true, view))
                            })
                            .map(|row| {
                                if !native_session {
                                    return row.into_any_element();
                                }
                                row.context_menu(move |mut menu, _, cx| {
                                    let current = menu_entity.read(cx);
                                    let enabled = current.workspace.connected()
                                        && current.workspace.session.id == menu_session
                                        && current.workspace.session.can_manage_channels
                                        && !current.channel_pending();
                                    let channel = current
                                        .workspace
                                        .channels
                                        .iter()
                                        .find(|ch| ch.id == menu_id);
                                    let deletable =
                                        channel.is_some_and(|ch| !ch.is_default && ch.members == 0);
                                    let delete_label = if channel.is_some_and(|ch| ch.is_default) {
                                        "删除频道（默认频道不可删除）"
                                    } else if channel.is_some_and(|ch| ch.members != 0) {
                                        "删除频道（频道内有成员）"
                                    } else {
                                        "删除频道"
                                    };
                                    let edit = menu_entity.clone();
                                    let create = menu_entity.clone();
                                    let create_session = menu_session.clone();
                                    let edit_session = menu_session.clone();
                                    let edit_id = menu_id.clone();
                                    let delete = menu_entity.clone();
                                    let delete_session = menu_session.clone();
                                    let delete_id = menu_id.clone();
                                    if !current.workspace.session.can_manage_channels {
                                        menu = menu.label("服务器未授权频道管理");
                                    } else if current.channel_pending() {
                                        menu = menu.label("频道操作正在进行");
                                    }
                                    let index = current
                                        .workspace
                                        .channels
                                        .iter()
                                        .position(|ch| ch.id == menu_id);
                                    let mut order_menu = menu;
                                    if current.workspace.session.can_reorder_channels {
                                        for (label, after) in
                                            [("上移频道", false), ("下移频道", true)]
                                        {
                                            let target = index
                                                .and_then(|i| {
                                                    if after {
                                                        current.workspace.channels.get(i + 1)
                                                    } else {
                                                        i.checked_sub(1).and_then(|i| {
                                                            current.workspace.channels.get(i)
                                                        })
                                                    }
                                                })
                                                .map(|ch| ch.id.clone());
                                            let entity = menu_entity.clone();
                                            let drag = ChannelDrag {
                                                session: menu_session.clone(),
                                                server: current.selected_server.clone(),
                                                channel: menu_id.clone(),
                                                name: String::new(),
                                            };
                                            order_menu = order_menu.item(
                                                PopupMenuItem::new(label)
                                                    .disabled(
                                                        !enabled
                                                            || !current.channel_order_allowed()
                                                            || target.is_none(),
                                                    )
                                                    .on_click(move |_, _, cx| {
                                                        if let Some(target) = &target {
                                                            entity.update(cx, |this, cx| {
                                                                this.reorder_channel(
                                                                    &drag, target, after, cx,
                                                                )
                                                            });
                                                        }
                                                    }),
                                            );
                                        }
                                        order_menu = order_menu.separator();
                                    }
                                    order_menu
                                        .item(
                                            PopupMenuItem::new("新建频道")
                                                .disabled(!enabled)
                                                .on_click(move |_, window, cx| {
                                                    create.update(cx, |this, cx| {
                                                        this.open_channel_form(
                                                            create_session.clone(),
                                                            String::new(),
                                                            false,
                                                            window,
                                                            cx,
                                                        )
                                                    });
                                                }),
                                        )
                                        .item(
                                            PopupMenuItem::new("编辑频道")
                                                .disabled(!enabled || channel.is_none())
                                                .on_click(move |_, window, cx| {
                                                    edit.update(cx, |this, cx| {
                                                        this.open_channel_form(
                                                            edit_session.clone(),
                                                            edit_id.clone(),
                                                            false,
                                                            window,
                                                            cx,
                                                        )
                                                    });
                                                }),
                                        )
                                        .item(
                                            PopupMenuItem::new(delete_label)
                                                .disabled(!enabled || !deletable)
                                                .on_click(move |_, window, cx| {
                                                    delete.update(cx, |this, cx| {
                                                        this.open_channel_form(
                                                            delete_session.clone(),
                                                            delete_id.clone(),
                                                            true,
                                                            window,
                                                            cx,
                                                        )
                                                    });
                                                }),
                                        )
                                })
                                .into_any_element()
                            }),
                    )
                    .children(member_rows)
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        let menu_entity = view.clone();
        let menu_session = self.workspace.session.id.clone();
        let empty_space = div()
            .id("channel-list-empty-space")
            .flex_1()
            .min_h(px(40.))
            .map(|space| {
                if !native_session {
                    return space.into_any_element();
                }
                space
                    .context_menu(move |mut menu, _, cx| {
                        let current = menu_entity.read(cx);
                        let enabled = current.workspace.connected()
                            && current.workspace.session.id == menu_session
                            && current.selected_server == current.workspace.session.server_id
                            && current.workspace.session.can_manage_channels
                            && !current.resources_blocked()
                            && !current.channel_pending()
                            && !current.closing;
                        if !current.workspace.session.can_manage_channels {
                            menu = menu.label("服务器未授权频道管理");
                        } else if current.channel_pending() {
                            menu = menu.label("频道操作正在进行");
                        }
                        let create = menu_entity.clone();
                        let session = menu_session.clone();
                        menu.item(PopupMenuItem::new("新建频道").disabled(!enabled).on_click(
                            move |_, window, cx| {
                                create.update(cx, |this, cx| {
                                    if this.selected_server == this.workspace.session.server_id {
                                        this.open_channel_form(
                                            session.clone(),
                                            String::new(),
                                            false,
                                            window,
                                            cx,
                                        );
                                    }
                                });
                            },
                        ))
                    })
                    .into_any_element()
            });
        div()
            .flex_1()
            .min_h_0()
            .p_2()
            .child(
                div()
                    .min_h_full()
                    .flex()
                    .flex_col()
                    .child(div().flex_shrink_0().children(rows))
                    .child(empty_space),
            )
            .overflow_y_scrollbar()
            .into_any_element()
    }

    fn render_server_entry(&self, page: ServerPage, view: &Entity<Self>) -> AnyElement {
        let profile = self.selected_profile().cloned();
        let entry = presentation::server_entry(
            &self.workspace,
            &self.selected_server,
            page,
            &self.resource_error,
            profile.is_some(),
        );
        let waiting = entry.waiting;
        let mut body = components::server_entry_contents(&entry);
        if let Some(profile) = profile {
            let entity = view.clone();
            let resource_failed = page == ServerPage::ResourceFailed;
            body = body.child(
                Button::new("connect-selected-server")
                    .w(px(148.))
                    .h(px(32.))
                    .label(entry.action)
                    .primary()
                    .disabled(waiting || self.is_busy() || self.closing)
                    .on_click(move |_, _, cx| {
                        entity.update(cx, |this, cx| {
                            if resource_failed {
                                this.retry_resources(cx);
                            } else {
                                this.begin_connect(profile.id.clone(), cx);
                            }
                        });
                    }),
            );
        }
        if page == ServerPage::ConnectionFailed {
            let mut actions = div().flex().flex_wrap().justify_center().gap_2();
            if let Some(profile) = self.selected_profile().cloned() {
                let entity = view.clone();
                actions = actions.child(
                    Button::new("edit-failed-server")
                        .label("编辑服务器")
                        .ghost()
                        .h(px(24.))
                        .text_xs()
                        .on_click(move |_, window, cx| {
                            entity.update(cx, |this, cx| {
                                this.open_server_form(Some(profile.clone()), window, cx);
                                cx.notify();
                            });
                        }),
                );
            }
            let entity = view.clone();
            let id = self.selected_server.clone();
            actions = actions.child(
                Button::new("retry-server-password")
                    .label("重新输入密码")
                    .ghost()
                    .h(px(24.))
                    .text_xs()
                    .disabled(self.is_busy())
                    .on_click(move |_, window, cx| {
                        entity.update(cx, |this, cx| {
                            this.open_password(id.clone(), window, cx);
                            cx.notify();
                        });
                    }),
            );
            body = body.child(actions);
        }
        if matches!(page, ServerPage::Connecting | ServerPage::ResourceFailed)
            || (page == ServerPage::ConnectionFailed
                && self.workspace.session.mode == "reconnecting")
        {
            let entity = view.clone();
            let id = self.selected_server.clone();
            body = body.child(
                Button::new("cancel-server-connection")
                    .label(if page == ServerPage::ResourceFailed {
                        "退出服务器"
                    } else {
                        "取消连接"
                    })
                    .ghost()
                    .h(px(24.))
                    .text_xs()
                    .on_click(move |_, _, cx| {
                        entity.update(cx, |this, cx| this.cancel_connection(&id, cx));
                    }),
            );
        }
        if matches!(page, ServerPage::Offline | ServerPage::Disconnecting) {
            body = body.child(div().h(px(24.)));
        }
        div()
            .id("server-entry")
            .flex_1()
            .min_h_0()
            .px_3()
            .py_3()
            .flex()
            .items_center()
            .justify_center()
            .text_center()
            .child(body)
            .into_any_element()
    }
}

pub(super) fn can_move_user(
    workspace: &Workspace,
    target: &UserPlaybackTarget,
    channel: &str,
) -> bool {
    can_moderate_user(workspace, target)
        && workspace
            .users
            .iter()
            .find(|u| u.id == target.user && u.instance == target.instance)
            .is_some_and(|u| u.channel_id != channel)
        && workspace.channels.iter().any(|ch| {
            ch.id == channel && (!ch.admin_only || workspace.session.channel_id == channel)
        })
}

fn connection_request_matches(pending: &Pending, server: &str, revision: u64) -> bool {
    pending.connection() == Some((server, revision))
}

fn navigation_blocked(modal: Option<&Modal>, closing: bool) -> bool {
    modal.is_some() || closing
}

fn channel_drag_matches(workspace: &Workspace, selected: &str, drag: &ChannelDrag) -> bool {
    workspace.connected()
        && workspace.session.can_reorder_channels
        && workspace.session.id == drag.session
        && workspace.session.server_id == drag.server
        && selected == drag.server
        && workspace.channels.iter().any(|c| c.id == drag.channel)
}

// Resolve against the latest authoritative order, using IDs rather than stale
// indices. None means an invalid target or an already-satisfied position.
fn channel_drop_before(
    channels: &[crate::model::Channel],
    source: &str,
    target: &str,
    after: bool,
) -> Option<String> {
    let from = channels.iter().position(|c| c.id == source)?;
    let target_index = channels.iter().position(|c| c.id == target)?;
    if from == target_index {
        return None;
    }
    let mut order = channels.iter().map(|c| c.id.as_str()).collect::<Vec<_>>();
    order.remove(from);
    let position = order.iter().position(|id| *id == target)? + usize::from(after);
    let before = order.get(position).copied().unwrap_or("").to_owned();
    order.insert(position, source);
    (order
        .iter()
        .copied()
        .ne(channels.iter().map(|c| c.id.as_str())))
    .then_some(before)
}

fn ordered_channels(channels: &[crate::model::Channel]) -> Vec<(crate::model::Channel, usize)> {
    let ids = channels
        .iter()
        .map(|channel| channel.id.clone())
        .collect::<HashSet<_>>();
    let mut groups: HashMap<String, Vec<crate::model::Channel>> = HashMap::new();
    for channel in channels {
        let parent = if ids.contains(&channel.parent_id) {
            channel.parent_id.clone()
        } else {
            String::new()
        };
        groups.entry(parent).or_default().push(channel.clone());
    }
    fn siblings_in_order(mut siblings: Vec<crate::model::Channel>) -> Vec<crate::model::Channel> {
        let mut result = Vec::with_capacity(siblings.len());
        let mut predecessor = "0".to_string();
        while let Some(index) = siblings.iter().position(|channel| {
            channel.order.is_empty() && predecessor == "0" || channel.order == predecessor
        }) {
            let channel = siblings.remove(index);
            predecessor = channel.id.clone();
            result.push(channel);
        }
        result.extend(siblings);
        result
    }
    fn visit(
        parent: &str,
        depth: usize,
        groups: &mut HashMap<String, Vec<crate::model::Channel>>,
        seen: &mut HashSet<String>,
        output: &mut Vec<(crate::model::Channel, usize)>,
    ) {
        for channel in siblings_in_order(groups.remove(parent).unwrap_or_default()) {
            if !seen.insert(channel.id.clone()) {
                continue;
            }
            let id = channel.id.clone();
            output.push((channel, depth));
            visit(&id, depth + 1, groups, seen, output);
        }
    }
    let mut output = Vec::with_capacity(channels.len());
    let mut seen = HashSet::new();
    visit("", 0, &mut groups, &mut seen, &mut output);
    for channel in channels {
        if seen.insert(channel.id.clone()) {
            output.push((channel.clone(), 0));
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::{Workspace, can_show_session_channels};

    #[test]
    fn server_entry_only_opens_channels_after_connection_and_resources_are_ready() {
        use super::{ResourceState as R, ServerPage as P, server_page};
        let mut workspace = Workspace::default();
        workspace.session.server_id = "server".into();
        workspace.channels.push(crate::model::Channel {
            id: "1".into(),
            ..Default::default()
        });
        assert_eq!(
            server_page(&workspace, "server", R::Idle, false, false),
            P::Offline
        );
        // Audio preferences and credential reads precede the core's connecting state.
        assert_eq!(
            server_page(&workspace, "server", R::Idle, true, false),
            P::Connecting
        );
        for mode in ["connecting", "reconnecting"] {
            workspace.session.mode = mode.into();
            assert_eq!(
                server_page(&workspace, "server", R::Ready, false, false),
                P::Connecting
            );
            assert_eq!(
                server_page(&workspace, "other", R::Ready, false, false),
                P::Offline
            );
        }
        workspace.session.connection_retry_slow = true;
        assert_eq!(
            server_page(&workspace, "server", R::Ready, false, false),
            P::ConnectionFailed
        );
        workspace.session.mode = "connected".into();
        for state in [R::Idle, R::Syncing] {
            assert_eq!(
                server_page(&workspace, "server", state, false, false),
                P::Connecting
            );
        }
        assert_eq!(
            server_page(&workspace, "server", R::Failed, false, false),
            P::ResourceFailed
        );
        for state in [R::Ready, R::Refreshing] {
            assert_eq!(
                server_page(&workspace, "server", state, false, false),
                P::Channels
            );
        }
        // A late connected update cannot expose channels while cancellation is pending.
        assert_eq!(
            server_page(&workspace, "server", R::Ready, false, true),
            P::Disconnecting
        );
        assert_eq!(
            server_page(&workspace, "other", R::Ready, true, false),
            P::Connecting
        );
        workspace.session.mode = "failed".into();
        assert_eq!(
            server_page(&workspace, "server", R::Ready, false, false),
            P::ConnectionFailed
        );
        workspace.session.mode = "offline".into();
        assert_eq!(
            server_page(&workspace, "server", R::Idle, false, false),
            P::Offline
        );
    }

    #[test]
    fn pending_connection_is_scoped_to_its_server_and_uncancelled_revision() {
        use super::{Pending, connection_request_matches};
        let requests = [
            Pending::VoicePreferences {
                connect: Some("server".into()),
                session: "old".into(),
                revision: 7,
            },
            Pending::Credential("server".into(), 7),
            Pending::Connect("server".into(), false, 7),
        ];
        for request in requests {
            assert!(connection_request_matches(&request, "server", 7));
            assert!(request.blocks(7));
            assert!(!connection_request_matches(&request, "other", 7));
            assert!(!connection_request_matches(&request, "server", 8));
            assert!(!request.blocks(8));
        }
        assert!(!connection_request_matches(&Pending::Voice, "server", 7));
        assert!(Pending::Voice.blocks(8));
        assert!(!Pending::Notification.blocks(8));
    }

    #[test]
    fn side_panels_snap_with_hysteresis_and_bounded_readable_widths() {
        use super::{PanelDrag, SidePanel};
        let mut rail = PanelDrag {
            panel: SidePanel::Servers,
            start_x: 172.,
            start_width: 172.,
            width: 172.,
        };
        rail.move_to(150.);
        assert_eq!(rail.width, 150.);
        rail.move_to(100.);
        assert_eq!(rail.width, 144.);
        rail.move_to(92.);
        assert_eq!(rail.width, 52.);
        rail.move_to(110.);
        assert_eq!(rail.width, 52.);
        rail.move_to(116.);
        assert_eq!(rail.width, 144.);
        rail.move_to(2000.);
        assert_eq!(rail.width, 172.);
        rail.move_to(-2000.);
        assert_eq!(rail.width, 52.);
        let mut collapsed = PanelDrag {
            panel: SidePanel::Servers,
            start_x: 52.,
            start_width: 52.,
            width: 52.,
        };
        collapsed.move_to(120.);
        assert_eq!(collapsed.width, 144.);

        let mut details = PanelDrag {
            panel: SidePanel::Details,
            start_x: 500.,
            start_width: 280.,
            width: 280.,
        };
        details.move_to(540.);
        assert_eq!(details.width, 240.);
        details.move_to(620.);
        assert_eq!(details.width, 220.);
        details.move_to(648.);
        assert_eq!(details.width, 0.);
        details.move_to(630.);
        assert_eq!(details.width, 0.);
        details.move_to(624.);
        assert_eq!(details.width, 220.);
        details.move_to(-2000.);
        assert_eq!(details.width, 280.);
        details.move_to(2000.);
        assert_eq!(details.width, 0.);
    }
    #[test]
    fn channel_drag_cannot_cross_server_session_permission_or_source_lifetimes() {
        let mut workspace = Workspace::default();
        workspace.session.mode = "connected".into();
        workspace.session.id = "a".into();
        workspace.session.server_id = "server".into();
        workspace.session.can_reorder_channels = true;
        workspace.channels.push(crate::model::Channel {
            id: "1".into(),
            ..Default::default()
        });
        let drag = super::ChannelDrag {
            session: "a".into(),
            server: "server".into(),
            channel: "1".into(),
            name: String::new(),
        };
        let valid = |w: &Workspace, server| super::channel_drag_matches(w, server, &drag);
        assert!(valid(&workspace, "server"));
        assert!(!valid(&workspace, "other"));
        workspace.session.id = "reconnected".into();
        assert!(!valid(&workspace, "server"));
        workspace.session.id = "a".into();
        workspace.session.server_id = "other".into();
        assert!(!valid(&workspace, "server"));
        workspace.session.server_id = "server".into();
        workspace.session.mode = "reconnecting".into();
        assert!(!valid(&workspace, "server"));
        workspace.session.mode = "connected".into();
        workspace.session.can_reorder_channels = false;
        assert!(!valid(&workspace, "server"));
        workspace.session.can_reorder_channels = true;
        workspace.channels.clear();
        assert!(!valid(&workspace, "server"));
    }

    #[test]
    fn channel_drop_uses_latest_id_order_and_skips_unchanged_positions() {
        let channels = ["1", "2", "3", "4"].map(|id| crate::model::Channel {
            id: id.into(),
            ..Default::default()
        });
        let before =
            |source, target, after| super::channel_drop_before(&channels, source, target, after);
        assert_eq!(before("1", "3", true), Some("4".into()));
        assert_eq!(before("4", "1", false), Some("1".into()));
        assert_eq!(before("1", "4", true), Some(String::new()));
        assert_eq!(before("2", "1", false), Some("1".into()));
        assert_eq!(before("2", "3", true), Some("4".into()));
        for (source, target, after) in [
            ("2", "2", false),
            ("2", "3", false),
            ("2", "1", true),
            ("missing", "1", true),
            ("1", "missing", false),
        ] {
            assert_eq!(before(source, target, after), None);
        }
        let mut reordered = channels.to_vec();
        reordered.swap(1, 3);
        assert_eq!(
            super::channel_drop_before(&reordered, "1", "4", true),
            Some("3".into())
        );
        assert_eq!(
            super::ordered_channels(&reordered)
                .iter()
                .map(|(c, _)| c.id.as_str())
                .collect::<Vec<_>>(),
            ["1", "4", "3", "2"]
        );
    }

    #[test]
    fn viewed_bookmark_never_borrows_another_servers_channels() {
        let mut workspace = Workspace {
            servers: vec![
                crate::model::ServerProfile {
                    id: "a".into(),
                    ..Default::default()
                },
                crate::model::ServerProfile {
                    id: "b".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        workspace.channels.push(crate::model::Channel::default());
        workspace.session.server_id = "a".into();
        workspace.session.mode = "connected".into();
        assert!(can_show_session_channels(&workspace, "a"));
        assert!(!can_show_session_channels(&workspace, "b"));
        assert!(!can_show_session_channels(&workspace, "__preview__"));
        // Cached channels after a disconnect must not hide the reconnect action.
        workspace.session.mode = "offline".into();
        assert!(!can_show_session_channels(&workspace, "a"));
        workspace.session.mode = "preview".into();
        assert!(!can_show_session_channels(&workspace, "a"));
        assert!(can_show_session_channels(&workspace, "__preview__"));
    }
}
