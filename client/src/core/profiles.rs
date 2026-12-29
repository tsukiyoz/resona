use super::*;

impl App {
    pub(super) async fn profile_command(self: &Arc<Self>, command: Command) -> Result<Reply> {
        let _operation = self.credential_operation.lock().await;
        let current = self.lock().projection.workspace.servers.clone();
        let mut next = current.clone();
        let command = match command {
            Command::GetServerCredentialStatus { id } => {
                let profile = current
                    .iter()
                    .find(|s| s.id == id)
                    .ok_or("服务器书签不存在")?
                    .clone();
                let store = self.credentials.clone();
                return tokio::task::spawn_blocking(move || {
                    let saved = store
                        .lock()
                        .map_err(|_| "密码存储不可用")?
                        .has(&profile.credential_key())
                        .map_err(|_| "无法读取已保存密码状态")?;
                    Ok(Reply::CredentialStatus(model::CredentialStatus {
                        saved,
                        remember: !profile.skip_password_storage,
                    }))
                })
                .await
                .map_err(|_| "密码存储不可用")?;
            }
            command => command,
        };
        let connection = self.connection_operation.lock().await;
        let active_profile = {
            let state = self.life.state.borrow();
            match state.mode {
                lifecycle::Mode::Connecting
                | lifecycle::Mode::Connected
                | lifecycle::Mode::Reconnecting => state.profile.as_ref().map(|p| p.id.clone()),
                lifecycle::Mode::Offline | lifecycle::Mode::Failed => None,
            }
        };
        let mut changed_profile = None;
        let mut delete = None;
        let mut save_password = None;
        match command {
            Command::SaveServer {
                mut profile,
                password,
            } => {
                profile = profile.normalized();
                profile.validate().map_err(str::to_owned)?;
                if profile.id.is_empty() {
                    profile.id = config::random_id().map_err(str::to_owned)?;
                }
                if active_profile.as_deref() == Some(profile.id.as_str()) {
                    return Err("请退出服务器后编辑".into());
                }
                if !password.is_empty() {
                    if password.len() < 8
                        || password.len() > 1024
                        || password.contains(['\0', '\r', '\n'])
                    {
                        return Err("服务器密码须为 8–1024 字节，不能包含换行或空字符".into());
                    }
                    if !self.secure_storage {
                        return Err("系统密码存储不可用，请在连接时输入密码".into());
                    }
                    let key = profile.credential_key();
                    let new_key = !current.iter().any(|old| old.credential_key() == key);
                    save_password = Some((key, password, new_key));
                }
                changed_profile = Some(profile.id.clone());
                if let Some(old) = next.iter_mut().find(|s| s.id == profile.id) {
                    if old.destination() != profile.destination() {
                        delete = Some((old.credential_key(), Some(old.account_credential_key())));
                    }
                    profile.skip_password_storage = old.skip_password_storage;
                    if save_password.is_some() {
                        profile.skip_password_storage = false;
                    }
                    *old = profile;
                } else {
                    if next.len() >= 256 {
                        return Err("服务器书签数量已达上限".into());
                    }
                    if save_password.is_some() {
                        profile.skip_password_storage = false;
                    }
                    next.push(profile);
                }
            }
            Command::DeleteServer { id } => {
                if active_profile.as_deref() == Some(id.as_str()) {
                    return Err("请退出服务器后删除".into());
                }
                let profile = next.iter().find(|s| s.id == id).ok_or("服务器书签不存在")?;
                delete = Some((
                    profile.credential_key(),
                    Some(profile.account_credential_key()),
                ));
                next.retain(|s| s.id != id);
                changed_profile = Some(id);
            }
            Command::ForgetServerPassword { id } => {
                let profile = next
                    .iter_mut()
                    .find(|s| s.id == id)
                    .ok_or("服务器书签不存在")?;
                delete = Some((profile.credential_key(), None));
                profile.skip_password_storage = true;
            }
            _ => unreachable!(),
        }
        let directory = self.options.directory.clone();
        let persisted = next.clone();
        drop(connection);
        let store = self.credentials.clone();
        let path = directory.join("servers.json");
        let replacement = save_password
            .as_ref()
            .map(|(key, password, _)| (key.clone(), password.clone()));
        tokio::task::spawn_blocking(move || {
            config::ProfileStore::new(path)
                .load()
                .map_err(str::to_owned)?;
            // A denied replacement must not erase the original destination's credentials.
            if let Some((key, password)) = replacement {
                store
                    .lock()
                    .map_err(|_| "凭据存储不可用")?
                    .set(&key, &password)
                    .map_err(|error| format!("无法保存服务器密码：{error}"))?;
            }
            Ok::<_, String>(())
        })
        .await
        .map_err(|_| "无法保存服务器")??;
        let result: Result<()> = async {
            if let Some((_, Some(key))) = &delete
                && let Some(accounts) = &self.accounts
            {
                let receipt = accounts
                    .account(key.clone())
                    .save(Zeroizing::new(String::new()))
                    .map_err(|_| "无法清除已保存登录")?;
                credentials::saved(receipt)
                    .await
                    .map_err(|error| format!("无法清除已保存登录：{error}"))?;
            }
            let store = self.credentials.clone();
            tokio::task::spawn_blocking(move || {
                if let Some((password, _)) = delete {
                    store
                        .lock()
                        .map_err(|_| "凭据存储不可用")?
                        .delete(&password)
                        .map_err(|error| format!("无法清除已保存密码：{error}"))?;
                }
                config::ProfileStore::new(directory.join("servers.json"))
                    .save(&persisted)
                    .map_err(str::to_owned)
            })
            .await
            .map_err(|_| "无法保存服务器")?
        }
        .await;
        if let Err(error) = result {
            if let Some((key, _, new_key)) = save_password {
                if new_key {
                    let store = self.credentials.clone();
                    tokio::task::spawn_blocking(move || {
                        store
                            .lock()
                            .map_err(|_| "书签保存失败，且无法清理新密码")?
                            .delete(&key)
                            .map_err(|_| "书签保存失败，且无法清理新密码")
                    })
                    .await
                    .map_err(|_| "书签保存失败，且无法清理新密码")??;
                } else {
                    return Err(format!("密码已更新，但服务器书签保存失败：{error}"));
                }
            }
            return Err(error);
        }
        let _connection = self.connection_operation.lock().await;
        let retire_failed = {
            let state = self.life.state.borrow();
            state.mode == lifecycle::Mode::Failed
                && state
                    .profile
                    .as_ref()
                    .is_some_and(|p| changed_profile.as_deref() == Some(p.id.as_str()))
        };
        if retire_failed {
            // A failed profile is error-page context, not an active connection.
            self.life.disconnect().await.map_err(str::to_owned)?;
        }
        self.lock().projection.workspace.servers = next;
        self.refresh(true);
        Ok(self.workspace())
    }
    pub(super) async fn connect(
        self: &Arc<Self>,
        id: String,
        password: Zeroizing<String>,
        remember: bool,
        saved: bool,
    ) -> Result<Reply> {
        let already_connecting = {
            let state = self.life.state.borrow();
            state.profile.as_ref().is_some_and(|p| p.id == id)
                && matches!(
                    state.mode,
                    lifecycle::Mode::Connected | lifecycle::Mode::Connecting
                )
        };
        if already_connecting {
            return Ok(self.workspace());
        }
        let revision = self.connection_revision.fetch_add(1, Ordering::AcqRel) + 1;
        let _credentials = self.credential_operation.lock().await;
        let mut profile = self
            .lock()
            .projection
            .workspace
            .servers
            .iter()
            .find(|s| s.id == id)
            .cloned()
            .ok_or("服务器书签不存在")?;
        profile.validate().map_err(str::to_owned)?;
        if self.lock().closing {
            return Err("客户端正在退出".into());
        }
        let store = self.credentials.clone();
        let key = profile.credential_key();
        let secure_storage = self.secure_storage;
        let password = tokio::task::spawn_blocking(move || {
            let mut store = store.lock().map_err(|_| "密码存储不可用")?;
            if saved {
                store
                    .get(&key)
                    .map_err(|_| "无法读取已保存密码，请重新输入")
            } else {
                if remember && !secure_storage {
                    return Err("密码存储不可用，请取消记住密码后连接");
                }
                if !remember && secure_storage {
                    store.delete(&key).map_err(|_| "无法清除已保存密码")?;
                }
                Ok(password)
            }
        })
        .await
        .map_err(|_| "密码存储不可用")?
        .map_err(str::to_owned)?;
        if revision != self.connection_revision.load(Ordering::Acquire) || self.lock().closing {
            return Err("连接已取消".into());
        }
        if !saved {
            profile.skip_password_storage = !remember;
            let mut profiles = self.lock().projection.workspace.servers.clone();
            if let Some(p) = profiles.iter_mut().find(|p| p.id == id) {
                *p = profile.clone();
            }
            let directory = self.options.directory.clone();
            let persisted = profiles.clone();
            tokio::task::spawn_blocking(move || {
                config::ProfileStore::new(directory.join("servers.json")).save(&persisted)
            })
            .await
            .map_err(|_| "无法保存密码偏好")?
            .map_err(str::to_owned)?;
            self.lock().projection.workspace.servers = profiles;
        }
        let _connection = self.connection_operation.lock().await;
        if revision != self.connection_revision.load(Ordering::Acquire) || self.lock().closing {
            return Err("连接已取消".into());
        }
        let remember_password = if remember && !saved {
            Some(password.clone())
        } else {
            None
        };
        let mut accepted = self.life.state.clone();
        let previous_generation = accepted.borrow().generation;
        self.life
            .connect(profile.clone(), password)
            .await
            .map_err(str::to_owned)?;
        let accepted_generation = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let state = accepted.borrow_and_update().clone();
                if state.generation > previous_generation
                    && state.profile.as_ref().is_some_and(|p| p.id == id)
                {
                    return Ok(state.generation);
                }
                accepted.changed().await.map_err(|_| "客户端已关闭")?;
            }
        })
        .await
        .map_err(|_| "连接请求未被核心确认")?
        .map_err(str::to_owned)?;
        self.refresh(true);
        if let Some(password) = remember_password {
            let app = self.clone();
            tokio::spawn(async move {
                app.remember(revision, accepted_generation, profile, password)
                    .await;
            });
        }
        Ok(self.workspace())
    }
    pub(super) async fn remember(
        self: Arc<Self>,
        revision: u64,
        accepted_generation: u64,
        profile: config::ServerProfile,
        password: Zeroizing<String>,
    ) {
        let mut life = self.life.state.clone();
        loop {
            if self.cancel.is_cancelled()
                || revision != self.connection_revision.load(Ordering::Acquire)
            {
                return;
            }
            let state = life.borrow_and_update().clone();
            if state.generation != accepted_generation {
                return;
            }
            if state.generation == accepted_generation
                && state.profile.as_ref().is_some_and(|s| s.id == profile.id)
                && state.mode == lifecycle::Mode::Connected
            {
                break;
            }
            if state.mode == lifecycle::Mode::Failed {
                return;
            }
            tokio::select! {_=self.cancel.cancelled()=>return,r=life.changed()=>if r.is_err(){return;}}
        }
        let _operation = self.credential_operation.lock().await;
        if self.lock().closing
            || revision != self.connection_revision.load(Ordering::Acquire)
            || self.life.state.borrow().generation != accepted_generation
            || self.life.state.borrow().mode != lifecycle::Mode::Connected
        {
            return;
        }
        let store = self.credentials.clone();
        let result = tokio::task::spawn_blocking(move || {
            store
                .lock()
                .map_err(|_| credentials::Error::Unavailable)?
                .set(&profile.credential_key(), &password)
        })
        .await;
        if !matches!(result, Ok(Ok(())))
            && revision == self.connection_revision.load(Ordering::Acquire)
        {
            self.lock().projection.workspace.session.credential_error =
                "已连接，但密码未保存，请检查系统凭据存储".into();
            self.refresh(true);
        }
    }
}
