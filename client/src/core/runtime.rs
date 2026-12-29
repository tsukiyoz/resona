use super::*;

impl App {
    pub(super) fn lock(&self) -> std::sync::MutexGuard<'_, Local> {
        self.local
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    pub(super) fn snapshot(&self) -> (lifecycle::State, Option<session::Snapshot>) {
        let life = self.life.state.borrow().clone();
        let snapshot = life.connection.as_ref().map(|c| c.state.borrow().clone());
        (life, snapshot)
    }
    pub(super) fn workspace(&self) -> Reply {
        Reply::Workspace(self.publish.borrow().workspace.clone())
    }
    pub(super) fn quality(
        life: &lifecycle::State,
        state: &audio::State,
    ) -> Option<model::NetworkQuality> {
        let conn = life
            .connection
            .as_ref()
            .filter(|_| life.mode == lifecycle::Mode::Connected)?;
        Some(model::NetworkQuality {
            session_id: life.session_id.clone(),
            rtt: (*conn.rtt.borrow()).filter(|rtt| rtt.fresh(tokio::time::Instant::now())),
            audio: if life.generation == state.generation {
                state.counters.clone()
            } else {
                Default::default()
            },
        })
    }
    pub(super) fn refresh(&self, workspace: bool) {
        let mut local = self.lock();
        let (life, snapshot) = self.snapshot();
        let state = self.audio.state.borrow().clone();
        let present = self.interest.borrow().active;
        let critical = local.projection.workspace.session.id != life.session_id
            || local.projection.workspace.session.mode != life.mode.as_str();
        if workspace {
            if present || critical {
                local.projection.apply(&life, snapshot.as_ref());
            } else if let Some(snapshot) = &snapshot {
                local.projection.observe_events(&life, snapshot);
            }
            let mut route = snapshot
                .as_ref()
                .filter(|_| life.mode == lifecycle::Mode::Connected)
                .map(|s| audio::Route::from_snapshot(life.generation, s))
                .unwrap_or_default();
            for (id, peer) in &mut route.peers {
                let _ = id;
                let (volume, muted) = local.projection.playback_values(&peer.instance);
                peer.volume = volume.into();
                peer.muted = muted;
            }
            let sender = if local.ready_generation == Some(life.generation)
                && local.monitor_restore.is_none()
            {
                life.voice.clone()
            } else {
                None
            };
            self.audio.route(route, sender).ok();
        }
        let mut voice = model::VoiceState::from(&state);
        voice.channel_codec = Some(4);
        let monitor = if local.monitor_restore.is_some() {
            voice.clone()
        } else {
            model::VoiceState {
                generation: state.generation,
                operation: state.operation,
                applied_operation: state.applied_operation,
                ..Default::default()
            }
        };
        if local.monitor_restore.is_some() {
            voice.muted = true;
            voice.active = false;
        }
        self.publish.send_modify(|v| {
            if life.mode != lifecycle::Mode::Connected || local.closing {
                v.network_quality = None;
            } else if present {
                let now = tokio::time::Instant::now();
                let rtt = life
                    .connection
                    .as_ref()
                    .and_then(|c| *c.rtt.borrow())
                    .filter(|rtt| rtt.fresh(now));
                if v.network_quality
                    .as_ref()
                    .is_none_or(|q| q.session_id != life.session_id || q.rtt != rtt)
                    || local
                        .quality_published_at
                        .is_none_or(|at| now - at >= Duration::from_secs(1))
                {
                    v.network_quality = Self::quality(&life, &state);
                    local.quality_published_at = Some(now);
                }
            }
            if workspace && (present || critical) {
                local.projection.workspace.revision =
                    local.projection.workspace.revision.wrapping_add(1);
                v.workspace = Arc::new(local.projection.workspace.clone());
            }
            v.voice = voice;
            v.microphone_test = monitor;
            v.notifications = NotificationView {
                session: local.projection.workspace.session.clone(),
                notifications: local.projection.workspace.notifications.clone(),
            };
        });
    }
    pub(super) async fn start_connected(self: &Arc<Self>, generation: u64) {
        let config = {
            let mut local = self.lock();
            if self.life.state.borrow().generation != generation {
                return;
            }
            local.monitor_restore = None;
            let mut config = local.preferences.clone();
            config.enabled = true;
            config.muted = !config.auto_unmute_on_connect || self.life.state.borrow().recovered;
            config
        };
        if let Err(error) = self
            .configure(config.clone(), false, Some(generation))
            .await
            && !config.muted
            && self.life.state.borrow().generation == generation
        {
            let mut fallback = config;
            fallback.muted = true;
            if self
                .configure(fallback, false, Some(generation))
                .await
                .is_ok()
            {
                self.publish.send_modify(|v| {
                    v.voice.error = format!("麦克风启动失败，已静音收听：{error}")
                });
            }
        }
    }
    pub(super) async fn configure(
        &self,
        config: audio::Config,
        monitor: bool,
        expected: Option<u64>,
    ) -> Result<model::VoiceState> {
        let _operation = self.voice_operation.lock().await;
        if self.lock().monitor_restore.is_some() {
            return Err("请先停止麦克风试听".into());
        }
        self.configure_locked(config, monitor, expected).await
    }
    pub(super) async fn configure_locked(
        &self,
        config: audio::Config,
        monitor: bool,
        expected: Option<u64>,
    ) -> Result<model::VoiceState> {
        config.validate()?;
        let (life, _) = self.snapshot();
        if expected.is_some_and(|g| g != life.generation) || self.lock().closing {
            return Err("语音操作已取消".into());
        }
        let connected = life.mode == lifecycle::Mode::Connected;
        let session = life.connection.clone();
        let previous_ready = self.lock().ready_generation.take();
        self.refresh(true);
        let previous = self.audio.state.borrow().config.clone();
        if let Some(session) = &session
            && let Err(error) = session
                .command(
                    session::Command::VoiceState {
                        muted: monitor || config.muted || !config.enabled,
                        deafened: config.deafened,
                    },
                    Instant::now() + Duration::from_secs(3),
                    &self.cancel,
                )
                .await
        {
            if self.life.state.borrow().generation == life.generation {
                if matches!(
                    error,
                    session::Error::Busy
                        | session::Error::Rejected(_)
                        | session::Error::InvalidInput
                ) {
                    self.lock().ready_generation = previous_ready;
                } else {
                    let mut safe = previous.clone();
                    safe.muted = true;
                    let _ = self.audio.configure(safe, false).await;
                }
                self.refresh(true);
                self.publish
                    .send_modify(|v| v.voice.error = error.message().into());
            }
            return Err(error.message().into());
        }
        if self.life.state.borrow().generation != life.generation {
            return Err("连接已改变，语音设置未应用".into());
        }
        let result = self.audio.configure(config.clone(), monitor).await;
        if self.life.state.borrow().generation != life.generation {
            return Err("连接已改变，语音设置未应用".into());
        }
        match result {
            Ok(state) => {
                self.recorder.record(
                    diagnostics::Kind::VoiceApplied,
                    &[
                        (diagnostics::Field::Operation, state.operation as i64),
                        (diagnostics::Field::Generation, state.generation as i64),
                        (diagnostics::Field::Muted, state.config.muted as i64),
                        (diagnostics::Field::Deafened, state.config.deafened as i64),
                    ],
                );
                let mut local = self.lock();
                if !monitor {
                    local.preferences = config;
                }
                local.ready_generation = connected.then_some(life.generation);
                drop(local);
                self.refresh(true);
                Ok(model::VoiceState::from(&state))
            }
            Err(error) => {
                self.recorder.record(
                    diagnostics::Kind::VoiceFailed,
                    &[(diagnostics::Field::Generation, life.generation as i64)],
                );
                if let Some(session) = session
                    && session
                        .command(
                            session::Command::VoiceState {
                                muted: previous.muted || !previous.enabled,
                                deafened: previous.deafened,
                            },
                            Instant::now() + Duration::from_secs(3),
                            &self.cancel,
                        )
                        .await
                        .is_ok()
                {
                    self.lock().ready_generation = connected.then_some(life.generation);
                }
                self.refresh(true);
                Err(error)
            }
        }
    }
    pub(super) async fn command(&self, id: &str, command: session::Command) -> Result<()> {
        let handle = self.life.session(id).map_err(|e| e.message())?;
        let ordering = matches!(command, session::Command::ReorderChannel { .. });
        handle
            .command(
                command,
                Instant::now() + Duration::from_secs(5),
                &self.cancel,
            )
            .await
            .map_err(|e| {
                if ordering
                    && !matches!(
                        e,
                        session::Error::Rejected(_)
                            | session::Error::InvalidInput
                            | session::Error::Busy
                    )
                {
                    format!("排序结果尚未确认：{}", e.message())
                } else {
                    e.message().into()
                }
            })
    }
    pub(super) async fn stop_monitor_after_move(&self, generation: u64) {
        let _operation = self.voice_operation.lock().await;
        let restore = self.lock().monitor_restore.clone();
        if let Some(config) = restore
            && self.life.state.borrow().generation == generation
            && self
                .configure_locked(config, false, Some(generation))
                .await
                .is_ok()
        {
            self.lock().monitor_restore = None;
            self.refresh(true);
        }
    }
    pub(super) async fn stop_voice_and_disconnect(&self) -> Result<()> {
        {
            let mut local = self.lock();
            local.ready_generation = None;
            local.monitor_restore = None;
        }
        self.audio.ptt(false)?;
        self.audio.route(audio::Route::default(), None)?;
        self.sounds.stop();
        let mut life = self.life.state.clone();
        let generation = life.borrow().generation;
        self.life.disconnect().await.map_err(str::to_owned)?;
        tokio::time::timeout(Duration::from_secs(2), async {
            while life.borrow().generation <= generation {
                life.changed().await.map_err(|_| "客户端已关闭")?;
            }
            Ok::<_, &str>(())
        })
        .await
        .map_err(|_| "断开请求未确认")?
        .map_err(str::to_owned)?;
        let _voice = self.voice_operation.lock().await;
        let mut config = self.audio.state.borrow().config.clone();
        config.enabled = false;
        config.muted = true;
        self.audio.configure(config, false).await?;
        self.refresh(true);
        Ok(())
    }
}
