use crate::ui::*;
use gpui_kit::component::checkbox::Checkbox;

impl ResonaApp {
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

    pub(super) fn render_notification_settings(&self, entity: Entity<Self>) -> gpui_kit::Div {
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
                                    .w(px(
                                        self.editing_preferences().notification_volume as f32 * 2.
                                    ))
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
                            .child(self.editing_preferences().notification_volume.to_string()),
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
                                                p.notification_volume =
                                                    p.notification_volume.saturating_add(5).min(100)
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

    pub(super) fn render_appearance_settings(&self, entity: Entity<Self>) -> gpui_kit::Div {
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
                                entity.update(cx, |this, cx| this.change_theme(choice, window, cx));
                            })
                    })),
            )
    }

    pub(super) fn render_diagnostics_settings(&self, entity: Entity<Self>) -> gpui_kit::Div {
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

    pub(super) fn render_about_settings(&self, entity: Entity<Self>) -> gpui_kit::Div {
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
                                div()
                                    .text_sm()
                                    .child(resona_client::build_info::BuildInfo::default().version),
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
}
