use super::*;

impl App {
    pub(super) async fn dispatch(self: &Arc<Self>, command: Command) -> Result<Reply> {
        use Command::*;
        if self.lock().closing && !command.allowed_during_shutdown() {
            return Err("客户端正在退出".into());
        }
        let preview = match &command {
            OpenPreview => Some(Preview::Open),
            LeavePreview => Some(Preview::Leave),
            SendPreviewMessage { text } => Some(Preview::Send(text)),
            SelectChannel { id } if self.lock().projection.workspace.session.mode == "preview" => {
                Some(Preview::Select(id))
            }
            _ => None,
        };
        if let Some(action) = preview {
            if !cfg!(debug_assertions) {
                return Err("本地预览仅用于调试构建".into());
            }
            if !matches!(
                self.life.state.borrow().mode,
                lifecycle::Mode::Offline | lifecycle::Mode::Failed
            ) {
                return Err("请先断开服务器".into());
            }
            self.lock().projection.preview(action)?;
            self.refresh(true);
            return Ok(self.workspace());
        }
        match command {
            GetCapabilities => Ok(Reply::Capabilities(model::Capabilities {
                protocol_version: 1,
                platform: std::env::consts::OS.into(),
                secure_password_storage: self.secure_storage,
                voice: true,
                audio_processors: self
                    .processors
                    .iter()
                    .map(|p| model::ProcessorOption {
                        phase: p.phase.into(),
                        name: p.name.into(),
                        id: p.id.into(),
                        display_name: p.display_name.into(),
                        description: p.description.into(),
                    })
                    .collect(),
            })),
            GetCoreInfo => Ok(Reply::CoreInfo(self.options.info.clone())),
            GetWorkspace => Ok(self.workspace()),
            GetVoiceState => Ok(Reply::Voice(self.publish.borrow().voice.clone())),
            GetMicrophoneTestState => {
                Ok(Reply::Voice(self.publish.borrow().microphone_test.clone()))
            }
            GetAudioDevices => tokio::task::spawn_blocking(audio::Device::list)
                .await
                .map_err(|_| "无法枚举音频设备")?
                .map(|devices| {
                    Reply::Devices(
                        devices
                            .into_iter()
                            .map(|d| model::AudioDevice {
                                id: d.id,
                                name: d.name,
                                kind: d.kind.into(),
                                is_default: d.default,
                            })
                            .collect(),
                    )
                }),
            SetResourceInterest(interest) => {
                if interest.all_members && !interest.all_channels {
                    return Err("成员关注需要频道范围".into());
                }
                self.audio.visible(interest.active);
                self.interest.send_replace(interest);
                if interest.active {
                    self.refresh(true);
                }
                Ok(Reply::Done)
            }
            command @ (SaveServer { .. }
            | DeleteServer { .. }
            | ForgetServerPassword { .. }
            | GetServerCredentialStatus { .. }) => self.profile_command(command).await,
            ConnectSavedServer { id } => self.connect(id, Zeroizing::default(), false, true).await,
            ConnectServerWithPassword {
                id,
                password,
                remember,
            } => self.connect(id, password, remember, false).await,
            DisconnectServer => {
                self.connection_revision.fetch_add(1, Ordering::AcqRel);
                let _lock = self.connection_operation.lock().await;
                self.stop_voice_and_disconnect().await?;
                Ok(self.workspace())
            }
            RetryConnection { session } => {
                self.life.retry(session).await.map_err(str::to_owned)?;
                Ok(self.workspace())
            }
            Account {
                session: id,
                request: command,
            } => {
                let action = command.action.clone();
                if ![
                    "register",
                    "password",
                    "change_password",
                    "update_profile",
                    "logout",
                ]
                .contains(&action.as_str())
                {
                    return Err("未知用户操作".into());
                }
                command.validate().map_err(str::to_owned)?;
                self.command(&id, session::Command::Account(command))
                    .await?;
                if action == "logout" && self.life.session(&id).is_ok() {
                    let _lock = self.connection_operation.lock().await;
                    if self.life.session(&id).is_ok() {
                        self.stop_voice_and_disconnect().await?;
                    }
                }
                self.refresh(true);
                Ok(self.workspace())
            }
            SelectChannel { id } => {
                let id = channel(&id)?;
                let session = {
                    let mut local = self.lock();
                    if !local
                        .projection
                        .workspace
                        .session
                        .switching_channel_id
                        .is_empty()
                    {
                        return Err("频道切换中".into());
                    }
                    local.projection.workspace.session.switching_channel_id = id.to_string();
                    local.projection.workspace.session.id.clone()
                };
                self.refresh(true);
                let result = self.command(&session, session::Command::Move(id)).await;
                self.lock()
                    .projection
                    .workspace
                    .session
                    .switching_channel_id
                    .clear();
                self.refresh(true);
                result?;
                Ok(self.workspace())
            }
            ClaimServerOwner { session, token } => {
                self.command(&session, session::Command::ClaimOwner(token))
                    .await?;
                self.refresh(true);
                Ok(self.workspace())
            }
            PokeUser {
                session: id,
                user,
                instance,
            } => {
                let target = channel(&user)?;
                {
                    let local = self.lock();
                    let workspace = &local.projection.workspace;
                    if !workspace.connected()
                        || workspace.session.id != id
                        || !workspace.session.can_poke
                        || !workspace.users.iter().any(|u| {
                            u.id == target.to_string() && u.instance == instance && !u.is_self
                        })
                    {
                        return Err("该成员已离线或当前连接不支持戳一下".into());
                    }
                }
                self.command(&id, session::Command::Poke { target, instance })
                    .await?;
                Ok(Reply::Done)
            }
            ModerateMember {
                session: id,
                user,
                instance,
                action,
            } => {
                let target = channel(&user)?;
                let (action, destination) = match action {
                    Moderation::Kick => ("kick", 0),
                    Moderation::Move {
                        channel: destination,
                    } => ("move", channel(&destination)?),
                };
                {
                    let local = self.lock();
                    let workspace = &local.projection.workspace;
                    if !workspace.connected()
                        || workspace.session.id != id
                        || !workspace.session.can_moderate_members
                        || !workspace.users.iter().any(|u| {
                            u.id == target.to_string()
                                && u.instance == instance
                                && !u.is_self
                                && u.server_role != "owner"
                                && (u.server_role != "admin" || workspace.session.can_kick_admins)
                        })
                    {
                        return Err("该成员已离线或当前身份无权管理".into());
                    }
                }
                self.command(
                    &id,
                    session::Command::ModerateMember {
                        target,
                        instance,
                        action: action.into(),
                        channel: destination,
                    },
                )
                .await?;
                Ok(Reply::Done)
            }
            CreateChannel { session, settings } => {
                self.command(
                    &session,
                    session::Command::CreateChannel {
                        admin_only: settings.admin_only,
                        name: settings.name,
                        description: settings.description,
                        bitrate: settings.bitrate,
                    },
                )
                .await?;
                Ok(Reply::Done)
            }
            UpdateChannel {
                session,
                id,
                settings,
            } => {
                self.command(
                    &session,
                    session::Command::UpdateChannel {
                        id: channel(&id)?,
                        admin_only: settings.admin_only,
                        name: settings.name,
                        description: settings.description,
                        bitrate: settings.bitrate,
                    },
                )
                .await?;
                Ok(Reply::Done)
            }
            DeleteChannel { session, id } => {
                self.command(&session, session::Command::DeleteChannel(channel(&id)?))
                    .await?;
                Ok(Reply::Done)
            }
            ReorderChannel {
                session,
                id,
                before,
            } => {
                self.command(
                    &session,
                    session::Command::ReorderChannel {
                        id: channel(&id)?,
                        before: before.as_deref().map(channel).transpose()?.unwrap_or(0),
                    },
                )
                .await?;
                Ok(Reply::Done)
            }
            command @ (SendChannelMessage { .. } | RetryMessage { .. }) => {
                let message = {
                    let mut local = self.lock();
                    match command {
                        RetryMessage {
                            id,
                            allow_duplicate,
                        } => local.projection.retry(&id, allow_duplicate)?,
                        SendChannelMessage {
                            session,
                            channel,
                            text,
                        } => local.projection.enqueue(&session, &channel, text)?,
                        _ => unreachable!(),
                    }
                };
                let (life, snapshot) = self.snapshot();
                let scope = (
                    life.generation,
                    snapshot.as_ref().map_or(0, |s| s.state.epoch),
                );
                self.refresh(true);
                let result = match life.connection {
                    Some(handle) => {
                        handle
                            .command(
                                session::Command::Chat {
                                    channel: channel(&message.channel_id)?,
                                    text: message.text.clone(),
                                    id: message.id.clone(),
                                },
                                Instant::now() + Duration::from_secs(5),
                                &self.cancel,
                            )
                            .await
                    }
                    None => Err(session::Error::Cancelled),
                };
                self.lock().projection.delivered(scope, &message.id, result);
                self.refresh(true);
                Ok(self.workspace())
            }
            RetryChannelChat {
                session,
                channel: id,
            } => {
                self.command(&session, session::Command::ChatSync(channel(&id)?))
                    .await?;
                Ok(Reply::Done)
            }
            LoadChannelHistory {
                session,
                channel: id,
                epoch,
                generation,
                before,
            } => {
                self.command(
                    &session,
                    session::Command::ChatHistory {
                        channel: channel(&id)?,
                        epoch,
                        generation,
                        before,
                    },
                )
                .await?;
                self.refresh(true);
                Ok(Reply::Done)
            }
            SetUserPlayback {
                session,
                user,
                instance,
                volume,
                muted,
            } => {
                self.lock().projection.playback(
                    &session,
                    &user,
                    &instance,
                    i32::from(volume.min(794)),
                    muted,
                )?;
                self.refresh(true);
                Ok(self.workspace())
            }
            SetVoicePreferences(mut config) => {
                if self.life.state.borrow().mode == lifecycle::Mode::Connected {
                    return Err("连接期间请使用语音设置".into());
                }
                config.enabled = false;
                config.muted = true;
                self.configure(config, false, None).await.map(Reply::Voice)
            }
            ConfigureVoice(config) => self.configure(config, false, None).await.map(Reply::Voice),
            ConfigureMicrophoneTest(config) => {
                let _operation = self.voice_operation.lock().await;
                let generation = self.life.state.borrow().generation;
                if config.enabled {
                    let previous = self.lock().monitor_restore.clone();
                    if self.lock().monitor_restore.is_none() {
                        self.lock().monitor_restore =
                            Some(self.audio.state.borrow().config.clone());
                    }
                    let result = self.configure_locked(config, true, Some(generation)).await;
                    if result.is_err() && self.life.state.borrow().generation == generation {
                        self.lock().monitor_restore = previous;
                        self.refresh(true);
                    }
                    result.map(Reply::Voice)
                } else {
                    let restore = self.lock().monitor_restore.clone();
                    match restore {
                        Some(config) => {
                            let result =
                                self.configure_locked(config, false, Some(generation)).await;
                            if result.is_ok() {
                                self.lock().monitor_restore = None;
                                self.refresh(true);
                            }
                            result.map(|_| {
                                Reply::Voice(self.publish.borrow().microphone_test.clone())
                            })
                        }
                        None => Ok(Reply::Voice(self.publish.borrow().microphone_test.clone())),
                    }
                }
            }
            SetPushToTalk { pressed } => {
                self.audio.ptt(pressed)?;
                Ok(Reply::Voice(self.publish.borrow().voice.clone()))
            }
            command @ (SetInputGain { .. } | SetOutputGain { .. }) => {
                let _operation = self.voice_operation.lock().await;
                let mut config = self.audio.state.borrow().config.clone();
                let output = matches!(command, SetOutputGain { .. });
                let gain = match command {
                    SetOutputGain { session, volume } => {
                        if self.life.state.borrow().session_id != session {
                            return Err("连接已改变".into());
                        }
                        config.volume = i32::from(volume.min(794));
                        volume.min(794)
                    }
                    SetInputGain { gain } => {
                        config.input_gain = i32::from(gain.min(200));
                        gain.min(200)
                    }
                    _ => unreachable!(),
                };
                let monitor = self.lock().monitor_restore.is_some();
                self.configure_locked(config.clone(), monitor, None).await?;
                if monitor && let Some(restore) = &mut self.lock().monitor_restore {
                    if output {
                        restore.volume = config.volume;
                    } else {
                        restore.input_gain = config.input_gain;
                    }
                }
                Ok(Reply::Gain(gain))
            }
            GetChannelDetails { session, channel } => {
                let local = self.lock();
                let workspace = &local.projection.workspace;
                if workspace.session.id != session || !workspace.connected() {
                    return Err("连接已改变".into());
                }
                workspace
                    .channels
                    .iter()
                    .find(|c| c.id == channel)
                    .cloned()
                    .map(Reply::Channel)
                    .ok_or_else(|| "频道不存在".into())
            }
            PlayNotification { kind, volume } => {
                if !self.audio.state.borrow().config.deafened {
                    self.sounds.play(&kind, i32::from(volume.min(100)))?;
                }
                Ok(Reply::Done)
            }
            StopNotifications => {
                self.sounds.stop();
                Ok(Reply::Done)
            }
            ExportDiagnostics => {
                let life = self.life.state.borrow().clone();
                if let Some(quality) = Self::quality(&life, &self.audio.state.borrow()) {
                    self.recorder.record_quality(&quality);
                }
                let recorder = self.recorder.clone();
                let version = self.options.info.version.clone();
                tokio::task::spawn_blocking(move || {
                    recorder.export_default(&version).map(Reply::DiagnosticPath)
                })
                .await
                .map_err(|_| "导出诊断失败")?
            }
            GetUpdateStatus => Ok(Reply::UpdateStatus(self.publish.borrow().update.clone())),
            CheckUpdate => {
                self.updates.lock().await.start()?;
                Ok(Reply::Done)
            }
            CancelUpdate => {
                self.updates.lock().await.cancel();
                Ok(Reply::Done)
            }
            GetUpdateRelease => self
                .updates
                .lock()
                .await
                .release_page()
                .map(Reply::ReleasePage),
            DownloadUpdate => {
                self.updates.lock().await.download()?;
                Ok(Reply::Done)
            }
            PrepareShutdown {
                notification_enabled,
                notification_volume,
            } => {
                self.connection_revision.fetch_add(1, Ordering::AcqRel);
                {
                    let mut local = self.lock();
                    local.closing = true;
                    local.ready_generation = None;
                }
                let _lock = self.connection_operation.lock().await;
                self.stop_voice_and_disconnect().await?;
                if notification_enabled {
                    let _ = self
                        .sounds
                        .play_and_wait("disconnected", i32::from(notification_volume.min(100)))
                        .await;
                }
                Ok(Reply::Done)
            }
            Shutdown => {
                self.cancel.cancel();
                Ok(Reply::Done)
            }
            OpenPreview | LeavePreview | SendPreviewMessage { .. } | InstallUpdate => {
                unreachable!()
            }
        }
    }
}

fn channel(value: &str) -> Result<u16> {
    value
        .parse::<u16>()
        .ok()
        .filter(|v| *v != 0)
        .ok_or_else(|| "频道无效".into())
}
