use super::*;

// Enable per-frame/event stderr tracing with RESONA_FRAME_TRACE.
pub(super) fn frame_trace() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("RESONA_FRAME_TRACE").is_some())
}

fn incoming_kind(incoming: &Incoming) -> &'static str {
    match incoming {
        Incoming::Response { .. } => "response",
        Incoming::Workspace(_) => "workspace",
        Incoming::ResourceSync(_) => "resource",
        Incoming::Update(_) => "update",
        Incoming::UpdateFailed(_) => "update-failed",
        Incoming::Notifications(_) => "notifications",
        Incoming::Voice(_) => "voice",
        Incoming::MicrophoneTest(_) => "microphone",
        Incoming::NetworkQuality(_) => "network",
        Incoming::Exited(_) => "exited",
    }
}

impl ResonaApp {
    pub(super) fn start_core(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match CoreClient::spawn() {
            Ok((core, rx)) => {
                self.core = Some(core);
                self.request(
                    Command::GetWorkspace,
                    Pending::Workspace(WorkspaceAction::GetWorkspace),
                );
                self.request(Command::GetVoiceState, Pending::VoiceSnapshot);
                self.request(Command::GetMicrophoneTestState, Pending::MicrophoneSnapshot);
                self.request(Command::GetAudioDevices, Pending::Devices);
                self.request(Command::GetCapabilities, Pending::Capabilities);
                self.request(
                    Command::GetUpdateStatus,
                    Pending::Update(UpdateAction::GetUpdateStatus),
                );
                self.store_voice_preferences(None);
                cx.spawn_in(window, async move |view, cx| {
                    while let Ok(incoming) = rx.recv().await {
                        // Bound each batch so queued audio updates leave room for input.
                        let mut batch = vec![incoming];
                        while batch.len() < INCOMING_BATCH {
                            match rx.try_recv() {
                                Ok(next) => batch.push(next),
                                Err(_) => break,
                            }
                        }
                        if cx
                            .update(|window, cx| {
                                view.update(cx, |this, cx| {
                                    for incoming in batch {
                                        this.handle_incoming(incoming, window, cx);
                                    }
                                })
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(error) => self.error = error.to_string(),
        }
    }

    pub(super) fn request(&mut self, command: Command, pending: Pending) {
        if self.closing
            && !matches!(
                command,
                Command::PrepareShutdown { .. } | Command::Shutdown | Command::SetPushToTalk { .. }
            )
        {
            return;
        }
        let result = self
            .core
            .as_ref()
            .ok_or_else(|| "应用尚未就绪，请重启应用".to_owned())
            .and_then(|core| core.request(command).map_err(|error| error.to_string()));
        match result {
            Ok(id) => {
                let scope = match &pending {
                    Pending::Poke(target) | Pending::Moderation(target) => {
                        ReplyScope::Session(target.session.clone())
                    }
                    Pending::Voice | Pending::VoiceSnapshot | Pending::PushToTalk => {
                        ReplyScope::Session(self.workspace.session.id.clone())
                    }
                    Pending::Workspace(method) if *method != WorkspaceAction::GetWorkspace => {
                        ReplyScope::Session(self.workspace.session.id.clone())
                    }
                    Pending::MicrophoneTest | Pending::MicrophoneSnapshot => {
                        ReplyScope::Microphone(
                            self.workspace.session.id.clone(),
                            self.microphone_revision,
                        )
                    }
                    Pending::Send(_) => ReplyScope::Chat(
                        self.workspace.session.id.clone(),
                        self.workspace.session.channel_id.clone(),
                        self.workspace.session.chat_epoch,
                    ),
                    _ => ReplyScope::Application,
                };
                self.pending.insert(
                    id,
                    PendingRequest {
                        action: pending,
                        scope,
                    },
                );
            }
            Err(error) => self.request_failed(pending, error),
        }
    }

    pub(super) fn request_failed(&mut self, pending: Pending, error: String) {
        match pending {
            Pending::Moderation(target) => {
                if target.session == self.workspace.session.id && self.workspace.connected() {
                    self.error = format!("成员操作失败：{error}");
                }
            }
            Pending::Poke(target) => {
                if target.session == self.workspace.session.id && self.workspace.connected() {
                    self.push_poke_notice(format!("戳一下失败：{error}"));
                }
            }
            Pending::DeleteServer(server_id) => {
                if delete_modal_matches(self.modal.as_ref(), &server_id) {
                    self.server_error = error;
                } else {
                    self.error = error;
                }
            }
            Pending::Account(session, _) => {
                if session == self.workspace.session.id && matches!(self.modal, Some(Modal::User)) {
                    self.account_notice = error;
                }
            }
            Pending::ChatRetry(session, channel, epoch) => {
                if chat_retry_is_current(&self.workspace, &session, &channel, epoch) {
                    Arc::make_mut(&mut self.workspace).session.chat_state = "failed".into();
                    self.error = error;
                }
            }
            Pending::ChatHistory(session, channel, epoch, generation) => {
                if self.history_scope_matches(&session, &channel, epoch, generation) {
                    self.chat.history_error = format!("更早消息加载失败：{error}");
                }
            }
            Pending::Update(method) => {
                if method == UpdateAction::InstallUpdate {
                    self.updating = false;
                }
                self.update_notice = error;
            }
            Pending::ExportDiagnostics => self.diagnostic_error = format!("导出诊断失败：{error}"),
            Pending::CoreInfo => self.build_info_error = format!("无法读取应用构建信息：{error}"),
            Pending::Capabilities => {
                self.diagnostic_error = format!("无法读取音频能力：{error}，请重启应用")
            }
            Pending::ResourceInterest(generation) => {
                if generation == self.resource_generation {
                    self.resource_state = ResourceState::Failed;
                    self.resource_error = error;
                }
            }
            Pending::SettingsApply(session, revision)
            | Pending::SettingsStatus(session, revision) => {
                if revision == self.settings_revision
                    && self
                        .settings_apply
                        .as_ref()
                        .is_some_and(|(_, current, _)| *current == session)
                {
                    self.settings_apply = None;
                    self.settings_notice = format!("尚未确认：{error}");
                }
            }
            Pending::ChannelMutation { session, revision } => {
                if self.channel_matches(&session, revision) {
                    self.channel_error = error;
                }
            }
            Pending::ChannelOrder(session) => {
                if !self.closing && self.workspace.session.id == session {
                    self.error = format!("频道排序：{error}");
                }
            }
            Pending::ClaimOwner { session, revision } => {
                if self.ownership_matches(&session, revision)
                    && self.workspace.session.server_role != "owner"
                {
                    self.ownership_error = error;
                }
            }
            Pending::UserPlayback(target) => self.user_playback_failed(target, error),
            Pending::MicrophoneTest | Pending::MicrophoneSnapshot => {
                self.microphone_test.busy = false;
                self.microphone_test.error = error;
            }
            _ => self.error = error,
        }
    }

    pub(super) fn handle_incoming(
        &mut self,
        incoming: Incoming,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if frame_trace() {
            eprintln!("RESONA_TRACE event {}", incoming_kind(&incoming));
        }
        let mut repaint = true;
        match incoming {
            Incoming::Update(status) => {
                if self.core.is_some() {
                    if status.state != "idle" {
                        self.update_notice.clear();
                    }
                    self.update_status = status;
                }
            }
            Incoming::UpdateFailed(error) => {
                self.core = None;
                self.closing = false;
                self.updating = false;
                self.pending.clear();
                self.workspace = Arc::default();
                self.voice = VoiceState::default();
                self.microphone_test = VoiceState::default();
                self.resource_interest = None;
                self.resource_state = ResourceState::Idle;
                self.clear_selected_details();
                self.update_notice =
                    format!("更新未安装：{error}。可重新检查更新或继续使用当前版本。");
                self.modal = Some(Modal::About);
                self.start_core(window, cx);
            }
            Incoming::Notifications(view) => {
                if view.session.id == self.workspace.session.id && self.workspace.connected() {
                    let same_epoch = view.session.chat_epoch == self.workspace.session.chat_epoch;
                    self.process_notifications(
                        &view.session,
                        view.notifications
                            .iter()
                            .filter(|notification| same_epoch || notification.kind == "poke"),
                    );
                }
            }
            Incoming::ResourceSync(view) => {
                let status = view.status;
                if self.core.is_some()
                    && status.generation == self.resource_generation
                    && resource_session_matches(&self.workspace, &status.session_id)
                {
                    if let Some(workspace) = view.workspace {
                        self.apply_workspace(workspace, window, cx);
                    }
                    self.resource_state = next_resource_state(self.resource_state, &status.state);
                    self.resource_error = status.error;
                    if self.resource_state == ResourceState::Failed {
                        self.channel_error = "资源同步失败，请关闭此窗口后重试".into();
                        self.ownership_error = self.channel_error.clone();
                    } else if self.resource_state == ResourceState::Ready {
                        for error in [&mut self.channel_error, &mut self.ownership_error] {
                            if error == "资源同步失败，请关闭此窗口后重试" {
                                error.clear();
                            }
                        }
                    }
                }
            }
            Incoming::Workspace(workspace) => self.apply_workspace(workspace, window, cx),
            Incoming::Voice(value) => {
                if self.core.is_some() {
                    repaint = self.apply_voice_snapshot(value);
                } else {
                    repaint = false;
                }
            }
            Incoming::MicrophoneTest(value) => {
                repaint = self.apply_microphone_snapshot(value, window.is_window_active());
            }
            Incoming::NetworkQuality(value) => {
                let before = presentation::network_level(self.current_network_quality());
                self.network_quality = value;
                repaint = window.is_window_active()
                    && before != presentation::network_level(self.current_network_quality());
            }
            Incoming::Exited(error) => {
                if self.closing {
                    self.finish_exit(cx);
                    return;
                }
                self.error = error.clone();
                if matches!(self.modal, Some(Modal::Delete { .. })) {
                    self.server_error = error.clone();
                }
                if let Some(core) = &self.core {
                    core.finish_shutdown();
                }
                self.core = None;
                self.pending.clear();
                let workspace = Arc::make_mut(&mut self.workspace);
                workspace.session.mode = "failed".into();
                workspace.session.error = error;
                workspace.session.switching_channel_id.clear();
                workspace.session.sending_message_id.clear();
                for channel in &mut workspace.channels {
                    channel.members = 0;
                }
                for message in &mut workspace.messages {
                    if message.status == "sending" {
                        message.status = "unconfirmed".into();
                        message.error = "核心退出，无法确认消息是否送达".into();
                    }
                }
                workspace.users.clear();
                self.clear_selected_details();
                self.voice.enabled = false;
                self.voice.active = false;
                self.voice.busy = false;
                self.voice.operation = 0;
                self.voice.applied_operation = 0;
                self.voice.generation = 0;
                self.voice.speaking_client_ids.clear();
                self.voice.local_speaking = false;
                self.microphone_test = VoiceState::default();
                self.ptt_pressed = false;
                self.device_menu = None;
                if matches!(
                    self.modal,
                    Some(Modal::Ownership { .. } | Modal::Channel { .. } | Modal::Kick { .. })
                ) {
                    self.close_modal(window, cx);
                }
            }
            Incoming::Response { id, result } => {
                let Some(request) = self.pending.remove(&id) else {
                    return;
                };
                if self.closing
                    || !request
                        .scope
                        .accepts(&self.workspace, self.microphone_revision)
                {
                    self.flush_queued_voice(cx);
                    self.sync_hotkey(cx);
                    self.sync_loading_notices(window.is_window_active(), cx);
                    if window.is_window_active() {
                        cx.notify();
                    }
                    return;
                }
                let pending = Some(request.action);
                match (pending, result) {
                    (Some(Pending::Moderation(target)), result) => {
                        if let Err(error) = result {
                            self.request_failed(Pending::Moderation(target), error);
                        }
                    }
                    (Some(Pending::Poke(_)), result) => {
                        self.push_poke_notice(match result {
                            Ok(_) => "已发送戳一下".into(),
                            Err(error) => format!("戳一下失败：{error}"),
                        });
                    }
                    (Some(Pending::Account(session, revision)), result) => {
                        if session == self.workspace.session.id {
                            let current = revision == self.account_revision
                                && matches!(self.modal, Some(Modal::User))
                                && !self.closing;
                            match result {
                                Ok(value) => {
                                    self.apply_workspace_reply(value, window, cx);
                                    if current {
                                        self.account_notice = "操作已完成".into();
                                        self.account_mode = "password";
                                        self.modal_focus.focus(window, cx);
                                    }
                                }
                                Err(error) if current => self.account_notice = error,
                                Err(_) => {}
                            }
                        }
                    }
                    (Some(Pending::ChatRetry(session, channel, epoch)), result) => {
                        if self.workspace.session.id == session
                            && self.workspace.session.channel_id == channel
                            && let Err(error) = result
                        {
                            self.request_failed(Pending::ChatRetry(session, channel, epoch), error);
                        }
                    }
                    (Some(pending @ Pending::ChatHistory(..)), result) => {
                        if let Err(error) = result {
                            self.request_failed(pending, error);
                        }
                    }
                    (Some(Pending::ResourceInterest(generation)), result) => {
                        if generation == self.resource_generation
                            && let Err(error) = result
                        {
                            self.resource_state = ResourceState::Failed;
                            self.resource_error = error;
                        }
                    }
                    (Some(Pending::ChannelMutation { session, revision }), result) => {
                        if self.channel_matches(&session, revision) {
                            match result {
                                Ok(_) => self.close_modal(window, cx),
                                Err(error) => self.channel_error = error,
                            }
                        }
                    }
                    (Some(Pending::ChannelOrder(session)), result) => {
                        if !self.closing
                            && self.workspace.session.id == session
                            && let Err(error) = result
                        {
                            self.error = format!("频道排序：{error}");
                        }
                    }
                    (Some(Pending::ClaimOwner { session, revision }), result) => {
                        if self.ownership_matches(&session, revision) {
                            match result.and_then(Reply::into_workspace) {
                                Ok(workspace) if workspace.session.id == session => {
                                    // Events can be newer than this reply; merge only ownership metadata.
                                    if workspace.session.server_role == "owner" {
                                        let session =
                                            &mut Arc::make_mut(&mut self.workspace).session;
                                        session.server_role = workspace.session.server_role.clone();
                                        session.can_claim_owner = false;
                                        self.ownership_error.clear();
                                        self.modal_focus.focus(window, cx);
                                    }
                                }
                                Ok(_) => {}
                                Err(error) if self.workspace.session.server_role != "owner" => {
                                    self.ownership_error = error
                                }
                                Err(_) => {}
                            }
                        }
                    }
                    (Some(Pending::UserPlayback(target)), result) => {
                        if target.session == self.workspace.session.id {
                            match result.and_then(Reply::into_workspace) {
                                Ok(workspace) => {
                                    if workspace.session.id == target.session
                                        && let Some(updated) = workspace.users.iter().find(|u| {
                                            u.id == target.user && u.instance == target.instance
                                        })
                                        && let Some(user) = Arc::make_mut(&mut self.workspace)
                                            .users
                                            .iter_mut()
                                            .find(|u| {
                                                u.id == target.user && u.instance == target.instance
                                            })
                                    {
                                        user.playback_volume = updated.playback_volume;
                                        user.playback_muted = updated.playback_muted;
                                    }
                                }
                                Err(error) => self.user_playback_failed(target, error),
                            }
                        }
                    }
                    (Some(Pending::DeleteServer(server_id)), Ok(value)) => {
                        self.apply_workspace_reply(value, window, cx);
                        if delete_modal_matches(self.modal.as_ref(), &server_id) {
                            self.close_modal(window, cx);
                            self.server_error.clear();
                        }
                    }
                    (Some(Pending::Workspace(_)), Ok(value)) => {
                        self.apply_workspace_reply(value, window, cx);
                    }
                    (Some(pending @ Pending::DeleteServer(_)), Err(error)) => {
                        self.request_failed(pending, error);
                    }
                    (Some(Pending::SaveServer(revision)), Ok(value)) => {
                        self.apply_workspace_reply(value, window, cx);
                        if revision == self.server_form_revision
                            && matches!(self.modal, Some(Modal::Server { .. }))
                        {
                            self.close_modal(window, cx);
                            self.server_error.clear();
                        }
                    }
                    (Some(Pending::Credential(server_id, revision)), Ok(reply)) => {
                        if revision != self.connect_revision || self.closing {
                            self.sync_hotkey(cx);
                            cx.notify();
                            return;
                        }
                        match reply.into_credential_status() {
                            Ok(status)
                                if status.saved && self.capabilities.secure_password_storage =>
                            {
                                self.remember_password =
                                    status.remember && self.capabilities.secure_password_storage;
                                self.request(
                                    Command::ConnectSavedServer {
                                        id: server_id.clone(),
                                    },
                                    Pending::Connect(server_id, false, revision),
                                );
                            }
                            Ok(status) => {
                                self.remember_password =
                                    status.remember && self.capabilities.secure_password_storage;
                                self.open_password(server_id, window, cx);
                            }
                            Err(error) => self.error = format!("无法读取密码状态：{error}"),
                        }
                    }
                    (Some(Pending::Connect(_, _, revision)), _)
                        if revision != self.connect_revision || self.closing => {}
                    (Some(Pending::Connect(_server_id, keep_modal, _)), Ok(value)) => {
                        self.apply_workspace_reply(value, window, cx);
                        if !keep_modal || self.workspace.connected() {
                            self.close_modal(window, cx);
                        } else {
                            // The core now owns setup and retries; closing the password form
                            // directly avoids treating its dismissal as cancellation.
                            self.modal = None;
                            self.password_input
                                .update(cx, |input, cx| input.set_value("", window, cx));
                        }
                        self.connect_error.clear();
                    }
                    (Some(Pending::Voice | Pending::VoiceSnapshot), Ok(value)) => {
                        self.apply_voice_reply(value);
                    }
                    (Some(Pending::SettingsApply(session, revision)), result)
                        if self.settings_apply.as_ref().is_some_and(|(_, current, _)| {
                            *current == session
                                && session == self.workspace.session.id
                                && revision == self.settings_revision
                        }) =>
                    {
                        match result {
                            Ok(value) => match value.into_voice() {
                                Ok(voice) => {
                                    self.settings_operation =
                                        Some((voice.generation, voice.operation));
                                    self.request(
                                        Command::GetVoiceState,
                                        Pending::SettingsStatus(session, revision),
                                    );
                                }
                                Err(error) => {
                                    self.settings_apply = None;
                                    self.settings_notice = format!("无法读取操作编号：{error}");
                                }
                            },
                            Err(error) => {
                                self.settings_apply = None;
                                self.settings_notice = format!("未应用：{error}");
                            }
                        }
                    }
                    (Some(Pending::SettingsStatus(session, revision)), result)
                        if self.settings_apply.as_ref().is_some_and(|(_, current, _)| {
                            *current == session
                                && session == self.workspace.session.id
                                && revision == self.settings_revision
                        }) =>
                    {
                        match result.and_then(Reply::into_voice) {
                            Ok(voice) => {
                                if voice_state_current(&voice, &self.voice) {
                                    self.voice = voice;
                                }
                                if let Some((_, _, ready)) = &mut self.settings_apply {
                                    *ready = true;
                                }
                            }
                            Err(error) => {
                                self.settings_apply = None;
                                self.settings_notice = format!("无法确认应用结果：{error}");
                            }
                        }
                    }
                    (Some(Pending::SettingsApply(_, _) | Pending::SettingsStatus(_, _)), _) => {}
                    (Some(Pending::OutputGain(session)), result) => {
                        if session == self.workspace.session.id {
                            match result.and_then(Reply::into_gain) {
                                Ok(volume) if volume <= 794 => {
                                    self.preferences.playback_volume = volume;
                                    self.voice.volume = volume;
                                    self.save_preferences(cx);
                                }
                                Ok(_) => self.error = "收听增益响应无效".into(),
                                Err(error) => self.error = format!("收听增益未应用：{error}"),
                            }
                        }
                    }
                    (
                        Some(Pending::VoicePreferences {
                            connect: Some(_),
                            revision,
                            ..
                        }),
                        _,
                    ) if revision != self.connect_revision || self.closing => {}
                    (
                        Some(Pending::VoicePreferences {
                            connect,
                            session,
                            revision,
                        }),
                        result,
                    ) => {
                        if session == self.workspace.session.id
                            && can_prepare_voice_preferences(&self.workspace.session.mode)
                        {
                            match result {
                                Ok(value) => {
                                    self.apply_voice_reply(value);
                                    if let Some(server_id) = connect
                                        && revision == self.connect_revision
                                        && !self.closing
                                    {
                                        self.request_connection_credentials(server_id);
                                    }
                                }
                                Err(error) => {
                                    self.error = format!("无法应用音频偏好：{error}");
                                    if connect.is_some() && revision == self.connect_revision {
                                        self.connect_error = self.error.clone();
                                    }
                                }
                            }
                        }
                    }
                    (Some(Pending::PushToTalk), Ok(value)) => {
                        self.apply_voice_reply(value);
                    }
                    (Some(Pending::MicrophoneTest | Pending::MicrophoneSnapshot), Ok(reply)) => {
                        match reply.into_voice() {
                            Ok(voice) => {
                                self.apply_microphone_snapshot(voice, window.is_window_active());
                            }
                            Err(error) => self.error = format!("无法读取麦克风测试状态：{error}"),
                        }
                    }
                    (Some(Pending::MicrophoneTest | Pending::MicrophoneSnapshot), Err(error)) => {
                        self.microphone_test.busy = false;
                        self.microphone_test.error = error;
                    }
                    (Some(Pending::ExportDiagnostics), Ok(value)) => {
                        if !self.closing {
                            if let Reply::DiagnosticPath(path) = value {
                                cx.reveal_path(&path);
                            } else {
                                self.diagnostic_error = "诊断导出结果无效，请重试".into();
                            }
                        }
                    }
                    (Some(Pending::Update(method)), Ok(value)) => {
                        if method == UpdateAction::GetUpdateStatus {
                            if let Reply::UpdateStatus(status) = value {
                                self.update_status = status;
                            } else {
                                self.update_notice = "更新状态无效".into();
                            }
                        } else if method == UpdateAction::InstallUpdate && !self.closing {
                            self.updating = true;
                            self.begin_shutdown(window, cx);
                        } else if method == UpdateAction::GetUpdateRelease && !self.closing {
                            if let Reply::ReleasePage(url) = value {
                                cx.open_url(&url);
                            } else {
                                self.update_notice = "发布页地址不可用，请重新检查更新".into();
                            }
                        }
                    }
                    (Some(Pending::Update(method)), Err(error)) => {
                        if method == UpdateAction::InstallUpdate {
                            self.updating = false;
                        }
                        self.update_notice = error;
                    }
                    (Some(Pending::CoreInfo), Ok(Reply::CoreInfo(value))) => {
                        self.core_info = Some(value);
                        self.build_info_error.clear();
                    }
                    (Some(Pending::CoreInfo), Err(error)) => {
                        self.core_info = None;
                        self.build_info_error = format!("无法读取应用构建信息：{error}");
                    }
                    (Some(Pending::Devices), Ok(Reply::Devices(devices))) => self.devices = devices,
                    (Some(Pending::Capabilities), Ok(Reply::Capabilities(value))) => {
                        if let Err(error) = self.update_capabilities(value) {
                            self.diagnostic_error = error;
                        }
                    }
                    (Some(Pending::Capabilities), Err(error)) => {
                        self.request_failed(Pending::Capabilities, error)
                    }
                    (Some(Pending::ExportDiagnostics), Err(error)) => {
                        self.request_failed(Pending::ExportDiagnostics, error)
                    }
                    (Some(Pending::Notification), Ok(_)) => {}
                    (Some(Pending::Send(submitted)), Ok(Reply::Workspace(workspace))) => {
                        self.register_submitted_draft(&workspace, submitted);
                        self.apply_workspace(workspace, window, cx);
                    }
                    (Some(Pending::Connect(server_id, _, _)), Err(error)) => {
                        self.connect_error = error;
                        if !matches!(&self.modal, Some(Modal::Password { server_id: open }) if open == &server_id)
                        {
                            self.open_password(server_id, window, cx);
                        } else {
                            self.password_input
                                .update(cx, |input, cx| input.focus(window, cx));
                        }
                    }
                    (Some(Pending::Credential(server_id, revision)), Err(error)) => {
                        if revision != self.connect_revision || self.closing {
                            self.sync_hotkey(cx);
                            cx.notify();
                            return;
                        }
                        if self.check_connection_profile(&server_id) {
                            self.connect_error = error;
                            self.open_password(server_id, window, cx);
                        }
                    }
                    (Some(Pending::SaveServer(revision)), Err(error)) => {
                        if revision == self.server_form_revision
                            && matches!(self.modal, Some(Modal::Server { .. }))
                        {
                            self.server_error = error;
                        }
                    }
                    (Some(pending), Err(error)) => self.request_failed(pending, error),
                    (Some(pending), Ok(_)) => {
                        self.request_failed(pending, "客户端回执类型不匹配".into())
                    }
                    (None, _) => {}
                }
            }
        }
        self.finish_settings_apply(cx);
        self.flush_queued_voice(cx);
        self.sync_hotkey(cx);
        self.sync_loading_notices(window.is_window_active(), cx);
        if repaint {
            cx.notify();
        }
    }

    pub(super) fn sync_resource_interest(&mut self, active: bool) {
        if self.closing || self.core.is_none() {
            return;
        }
        let all = active
            && resource_needs_full_list(
                &self.workspace,
                &self.selected_server,
                self.detail_selection.as_ref(),
            );
        let next = (active, all);
        if self.resource_interest == Some(next) {
            return;
        }
        self.resource_interest = Some(next);
        self.resource_generation = self.resource_generation.wrapping_add(1);
        self.request(
            Command::SetResourceInterest(Interest {
                active,
                all_channels: all,
                all_members: all,
                generation: self.resource_generation,
                retry: false,
            }),
            Pending::ResourceInterest(self.resource_generation),
        );
    }

    pub(super) fn resources_blocked(&self) -> bool {
        self.workspace.connected() && self.resource_state.blocks()
    }

    pub(super) fn sync_loading_notices(&mut self, active: bool, cx: &mut Context<Self>) {
        let mut scope = None;
        if active
            && !self.closing
            && self.workspace.connected()
            && self.selected_server == self.workspace.session.server_id
        {
            let session = &self.workspace.session;
            if !self.resources_blocked()
                && !self.chat.collapsed
                && session.chat_state == "loading"
                && visible_text_channel(&self.workspace, &self.selected_server).is_some()
            {
                scope = Some(LoadingScope(
                    session.id.clone(),
                    session.channel_id.clone(),
                    session.chat_epoch,
                    session.chat_generation,
                ));
            }
        }
        if !self.loading_notice.update(scope, Instant::now()) {
            return;
        }
        let expected = self.loading_notice.pending.clone();
        if expected.is_none() {
            return;
        }
        self.loading_notice.task = Some(cx.spawn(async move |view, cx| {
            cx.background_executor().timer(LOADING_NOTICE_DELAY).await;
            let _ = view.update(cx, |this, cx| {
                if !this.closing && this.loading_notice.pending == expected {
                    cx.notify();
                }
            });
        }));
    }

    pub(super) fn retry_resources(&mut self, cx: &mut Context<Self>) {
        if self.closing
            || !self.workspace.connected()
            || self.resource_state != ResourceState::Failed
        {
            return;
        }
        let (active, all) = self.resource_interest.unwrap_or((true, true));
        self.resource_generation = self.resource_generation.wrapping_add(1);
        self.resource_state = ResourceState::Syncing;
        self.resource_error.clear();
        self.request(
            Command::SetResourceInterest(Interest {
                active,
                all_channels: all,
                all_members: all,
                generation: self.resource_generation,
                retry: true,
            }),
            Pending::ResourceInterest(self.resource_generation),
        );
        cx.notify();
    }

    pub(super) fn apply_workspace_reply(
        &mut self,
        value: Reply,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match value.into_workspace() {
            Ok(workspace) => self.apply_workspace(workspace, window, cx),
            Err(error) => self.error = format!("核心工作区格式无效：{error}"),
        }
    }

    pub(super) fn apply_workspace(
        &mut self,
        workspace: Arc<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if workspace.revision < self.workspace.revision {
            return;
        }
        if workspace.session.id != self.workspace.session.id
            || workspace.session.account_uid != self.workspace.session.account_uid
        {
            self.clear_account_secrets(window, cx);
            self.account_mode = "password";
            self.account_revision = self.account_revision.wrapping_add(1);
            self.account_notice.clear();
            self.account_nickname.update(cx, |input, cx| {
                input.set_value(workspace.session.nickname.clone(), window, cx)
            });
        }
        self.chat.update_messages(&self.workspace, &workspace);
        if let Some(Modal::Channel { session, .. }) = &self.modal
            && (!workspace.connected()
                || workspace.session.id != *session
                || !workspace.session.can_manage_channels)
        {
            self.close_modal(window, cx);
        }
        if let Some(Modal::Ownership { session }) = &self.modal {
            if !workspace.connected() || workspace.session.id != *session {
                self.close_modal(window, cx);
            } else if workspace.session.server_role == "owner" || !workspace.session.can_claim_owner
            {
                if self.workspace.session.can_claim_owner {
                    self.modal_focus.focus(window, cx);
                }
                self.claim_input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.ownership_error.clear();
            }
        }
        if let Some(Modal::Kick { target, .. }) = &self.modal
            && (!workspace.connected() || workspace.session.id != target.session)
        {
            self.close_modal(window, cx);
        }
        let detail_update = self
            .detail_selection
            .as_ref()
            .map(|selection| detail_selection_change(selection, &self.workspace, &workspace))
            .unwrap_or(DetailChange::Keep);
        let refresh_details = if detail_update == DetailChange::Refresh {
            self.detail_selection.clone()
        } else {
            None
        };
        if detail_update == DetailChange::Clear {
            self.clear_selected_details();
        }
        if workspace.session.id != self.workspace.session.id
            || workspace.connected() != self.workspace.connected()
        {
            self.resource_interest = None;
            self.resource_state = if workspace.connected() {
                ResourceState::Syncing
            } else {
                ResourceState::Idle
            };
            self.resource_error.clear();
        }
        if workspace.session.id != self.workspace.session.id {
            self.poke_notices.clear();
            self.queued_voice = None;
            self.voice_target = None;
            self.voice = VoiceState::default();
            self.set_push_to_talk(false, cx);
        }
        if !workspace.connected() {
            self.poke_notices.clear();
            self.device_menu = None;
            self.detail_value = None;
        }
        self.chat
            .switch_draft(&self.workspace, &workspace, window, cx);
        if self.selected_server != "__preview__"
            && !workspace
                .servers
                .iter()
                .any(|server| server.id == self.selected_server)
        {
            self.selected_server = if workspace.session.server_id.is_empty() {
                workspace
                    .servers
                    .first()
                    .map(|s| s.id.clone())
                    .unwrap_or_default()
            } else {
                workspace.session.server_id.clone()
            };
        }
        self.process_notifications(&workspace.session, &workspace.notifications);
        self.reconcile_submitted_drafts(&workspace, window, cx);
        if let Some(Modal::Password { server_id }) = &self.modal
            && workspace.session.server_id == *server_id
        {
            if workspace.connected() {
                self.password_input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.modal = None;
                self.connect_error.clear();
                if window.is_window_active() {
                    self.focus.focus(window, cx);
                }
            } else if workspace.session.mode == "failed" {
                self.connect_error = if workspace.session.credential_error.is_empty() {
                    workspace.session.error.clone()
                } else {
                    workspace.session.credential_error.clone()
                };
            }
        }
        self.workspace = workspace;
        if visible_text_channel(&self.workspace, &self.selected_server).is_none() {
            self.chat.resize_drag = None;
        }
        if let Some(selection) = refresh_details {
            self.select_details(selection, cx);
        } else {
            if let Some(selection) = &self.detail_selection {
                let next = native_detail_value(&self.workspace, selection);
                if next != self.detail_value {
                    self.detail_value = next;
                    self.detail_error.clear();
                }
            }
        }
    }

    pub(super) fn push_poke_notice(&mut self, text: String) {
        if self.poke_notices.len() == 8 {
            self.poke_notices.pop_front();
        }
        self.poke_notices.push_back(text);
    }

    pub(super) fn process_notifications<'a>(
        &mut self,
        session: &Session,
        notifications: impl IntoIterator<Item = &'a Notification>,
    ) {
        if self.closing {
            return;
        }
        for notification in notifications {
            if self.seen_notifications.contains(&notification.id) {
                continue;
            }
            self.seen_notifications.insert(notification.id.clone());
            self.notification_order.push_back(notification.id.clone());
            while self.notification_order.len() > 256 {
                if let Some(id) = self.notification_order.pop_front() {
                    self.seen_notifications.remove(&id);
                }
            }
            if notification.kind == "poke" && session.connected() {
                self.push_poke_notice(format!("{} 戳了你一下", notification.nickname));
            }
            let fresh = DateTime::parse_from_rfc3339(&notification.created_at)
                .ok()
                .is_some_and(|created| {
                    let age = Utc::now()
                        .signed_duration_since(created.with_timezone(&Utc))
                        .num_milliseconds();
                    (-1_000..=5_000).contains(&age)
                });
            if !fresh || !self.preferences.notifications_enabled || self.voice.deafened {
                continue;
            }
            if !notification_applies(session, notification) {
                continue;
            }
            if notification.kind.starts_with("member_") {
                if self
                    .last_member_notification
                    .is_some_and(|last| last.elapsed() < Duration::from_millis(400))
                {
                    continue;
                }
                self.last_member_notification = Some(Instant::now());
            }
            self.request(
                Command::PlayNotification {
                    kind: notification.kind.clone(),
                    volume: self.preferences.notification_volume,
                },
                Pending::Notification,
            );
        }
    }

    pub(super) fn update_capabilities(&mut self, capabilities: Capabilities) -> Result<(), String> {
        if capabilities.protocol_version != 1 {
            return Err(format!(
                "不支持的应用接口版本：{}，请重启或重新安装应用",
                capabilities.protocol_version
            ));
        }
        self.remember_password &= capabilities.secure_password_storage;
        self.capabilities = capabilities;
        Ok(())
    }
}
