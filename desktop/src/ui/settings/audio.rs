use crate::ui::*;
use gpui_kit::component::checkbox::Checkbox;

impl ResonaApp {
    pub(in crate::ui) fn update_audio_preferences(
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

    pub(in crate::ui) fn configure_microphone_test(
        &mut self,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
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

    pub(super) fn render_audio_settings(
        &self,
        view: &Entity<Self>,
        devices_page: bool,
    ) -> gpui_kit::Div {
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
}
