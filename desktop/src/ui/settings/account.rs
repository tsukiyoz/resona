use crate::ui::*;

impl ResonaApp {
    pub(in crate::ui) fn clear_account_secrets(
        &mut self,
        window: &mut Window,
        cx: &mut gpui_kit::App,
    ) {
        for input in [&self.account_password, &self.account_new_password] {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }
    }

    pub(in crate::ui) fn submit_account(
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

    pub(super) fn render_user_settings(&self, entity: Entity<Self>) -> gpui_kit::Div {
        let connected = self.workspace.connected();
        let logged = !self.workspace.session.account_uid.is_empty();
        let busy = self
            .pending_actions()
            .any(|p| matches!(p, Pending::Account(..)));
        let session = &self.workspace.session;
        let mut page = div()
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
                    .child(
                        div()
                            .text_xs()
                            .text_color(color(MUTED))
                            .child(if !connected {
                                "连接服务器后可管理账号"
                            } else if logged {
                                "当前服务器账号"
                            } else {
                                "当前以游客身份连接"
                            }),
                    ),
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
                                entity_submit
                                    .update(cx, |this, cx| this.submit_account(None, window, cx));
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
                                        this.submit_account(Some("change_password"), window, cx)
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
}

fn account_form_action(logged: bool, mode: &str) -> &str {
    if logged && mode != "change_password" {
        "update_profile"
    } else {
        mode
    }
}
