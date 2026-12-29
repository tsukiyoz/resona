use super::*;

impl ResonaApp {
    pub fn begin_shutdown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.panel_drag = None;
        self.server_password_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self._audio_update = None;
        self.clear_account_secrets(window, cx);
        self.settings_apply = None;
        self.settings_draft = None;
        self.settings_baseline = None;
        self.flush_preferences();
        self.clear_hotkey(cx);
        self.closing = true;
        self.sync_loading_notices(false, cx);
        self.device_menu = None;
        self.modal = None;
        if self.core.is_none() {
            self.finish_exit(cx);
            return;
        }
        let core = self.core.clone().unwrap();
        let enabled = self.preferences.notifications_enabled && !self.voice.deafened;
        let volume = self.preferences.notification_volume;
        cx.spawn(async move |_, _| {
            let _ = core.prepare_shutdown(enabled, volume).await;
            let _ = core.request(Command::Shutdown);
            core.finish_shutdown();
        })
        .detach();
        cx.spawn(async |view, cx| {
            cx.background_executor().timer(Duration::from_secs(7)).await;
            let _ = view.update(cx, |this, cx| {
                if this.closing && !this.updating {
                    if let Some(core) = &this.core {
                        core.finish_shutdown();
                    }
                    this.finish_exit(cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn finish_exit(&mut self, cx: &mut Context<Self>) {
        if let Some(core) = &self.core {
            core.finish_shutdown();
        }
        self.core = None;
        cx.quit();
    }

    pub(super) fn clear_hotkey(&mut self, cx: &mut Context<Self>) {
        self.set_push_to_talk(false, cx);
        self.hotkey_epoch.fetch_add(1, Ordering::AcqRel);
        if let Some(hotkey) = self.hotkey.take()
            && let Some(manager) = &self.hotkey_manager
            && let Err(error) = manager.unregister(hotkey)
        {
            self.hotkey_error = format!("无法释放快捷键：{error}");
        }
        self.hotkey_attempt = None;
    }

    pub(super) fn sync_hotkey(&mut self, cx: &mut Context<Self>) {
        let available = !self.closing
            && self.preferences.global_push_to_talk
            && self.preferences.activation_mode == "ptt"
            && self.voice.activation_mode == "ptt"
            && self.workspace.connected()
            && (self.ptt_key_down
                || self.microphone_test.enabled
                || self.microphone_test.busy
                || (self.voice.enabled
                    && self.voice.active
                    && !self.voice.muted
                    && !self.voice.busy));
        if !available {
            if self.hotkey.is_some() {
                self.clear_hotkey(cx);
            }
            return;
        }
        if self.hotkey.is_some()
            || self.hotkey_attempt.as_ref() == Some(&self.preferences.push_to_talk_shortcut)
        {
            return;
        }
        self.hotkey_attempt = Some(self.preferences.push_to_talk_shortcut.clone());
        let result = self
            .preferences
            .push_to_talk_shortcut
            .parse::<HotKey>()
            .map_err(|error| error.to_string())
            .and_then(|hotkey| {
                self.hotkey_manager
                    .as_ref()
                    .ok_or_else(|| "当前平台的全局快捷键管理器不可用".to_owned())?
                    .register(hotkey)
                    .map_err(|error| error.to_string())?;
                Ok(hotkey)
            });
        match result {
            Ok(hotkey) => {
                self.hotkey_epoch.fetch_add(1, Ordering::AcqRel);
                self.hotkey = Some(hotkey);
                self.hotkey_error.clear();
            }
            Err(error) => {
                self.hotkey_error = format!("全局快捷键未生效：{error}；当前窗口仍可使用 F8")
            }
        }
    }

    pub(super) fn is_busy(&self) -> bool {
        self.pending_actions()
            .any(|pending| pending.blocks(self.connect_revision))
    }

    pub(super) fn pending_actions(&self) -> impl Iterator<Item = &Pending> {
        self.pending
            .values()
            .filter(|request| {
                request
                    .scope
                    .accepts(&self.workspace, self.microphone_revision)
            })
            .map(|request| &request.action)
    }

    pub(super) fn flush_preferences(&mut self) {
        if self.preference_error.is_some() {
            return;
        }
        self.preference_revision += 1;
        if let Err(error) = self
            .preferences
            .save_ordered(self.preference_revision, &self.preference_save_order)
        {
            self.preference_error = Some(error.to_string());
        }
    }

    pub(super) fn save_preferences(&mut self, cx: &mut Context<Self>) {
        self.save_preferences_with_notice(None, cx);
    }

    pub(super) fn save_preferences_with_notice(
        &mut self,
        notice: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.preference_error.is_some() {
            if notice.is_some() {
                self.settings_notice = "已应用到本次运行，偏好处于保护状态，未保存".into();
            }
            return;
        }
        if notice.is_some() {
            self.settings_notice = "已应用，正在保存偏好".into();
        }
        self.preference_revision += 1;
        let revision = self.preference_revision;
        let preferences = self.preferences.clone();
        let order = self.preference_save_order.clone();
        let save = cx
            .background_executor()
            .spawn(async move { preferences.save_ordered(revision, &order) });
        cx.spawn(async move |view, cx| {
            let result = save.await;
            let _ = view.update(cx, |this, cx| {
                match result {
                    Err(error) if this.preference_revision == revision => {
                        this.preference_error = Some(error.to_string());
                        this.settings_notice = "已应用到本次运行，但偏好未保存；请查看诊断".into();
                    }
                    Ok(())
                        if this.preference_revision == revision
                            && this.preference_error.is_none()
                            && this.settings_notice == "已应用，正在保存偏好" =>
                    {
                        this.settings_notice = notice.unwrap_or_else(|| "偏好已保存".into());
                    }
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn session_label(&self) -> String {
        presentation::session_status(&self.workspace).label.into()
    }
}
