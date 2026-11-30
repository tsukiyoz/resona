use crate::{
    audio, build_info::BuildInfo, config::ServerProfile, model, resources, session, updates,
};
use std::{path::PathBuf, sync::Arc};
use zeroize::Zeroizing;

// Keep this type free of Debug/Serialize: queued commands can contain credentials.
pub enum Command {
    GetCapabilities,
    GetCoreInfo,
    GetWorkspace,
    GetVoiceState,
    GetMicrophoneTestState,
    GetAudioDevices,
    SetResourceInterest(resources::Interest),
    SaveServer {
        profile: ServerProfile,
        password: Zeroizing<String>,
    },
    DeleteServer {
        id: String,
    },
    ForgetServerPassword {
        id: String,
    },
    GetServerCredentialStatus {
        id: String,
    },
    ConnectSavedServer {
        id: String,
    },
    ConnectServerWithPassword {
        id: String,
        password: Zeroizing<String>,
        remember: bool,
    },
    DisconnectServer,
    RetryConnection {
        session: String,
    },
    Account {
        session: String,
        request: session::AccountRequest,
    },
    SelectChannel {
        id: String,
    },
    ClaimServerOwner {
        session: String,
        token: Zeroizing<String>,
    },
    PokeUser {
        session: String,
        user: String,
        instance: String,
    },
    ModerateMember {
        session: String,
        user: String,
        instance: String,
        action: Moderation,
    },
    CreateChannel {
        session: String,
        settings: ChannelSettings,
    },
    UpdateChannel {
        session: String,
        id: String,
        settings: ChannelSettings,
    },
    DeleteChannel {
        session: String,
        id: String,
    },
    ReorderChannel {
        session: String,
        id: String,
        before: Option<String>,
    },
    OpenPreview,
    LeavePreview,
    SendPreviewMessage {
        text: String,
    },
    SendChannelMessage {
        session: String,
        channel: String,
        text: String,
    },
    RetryMessage {
        id: String,
        allow_duplicate: bool,
    },
    RetryChannelChat {
        session: String,
        channel: String,
    },
    LoadChannelHistory {
        session: String,
        channel: String,
        epoch: u32,
        generation: u64,
        before: u64,
    },
    SetUserPlayback {
        session: String,
        user: String,
        instance: String,
        volume: u16,
        muted: bool,
    },
    ConfigureVoice(audio::Config),
    SetVoicePreferences(audio::Config),
    ConfigureMicrophoneTest(audio::Config),
    SetPushToTalk {
        pressed: bool,
    },
    SetInputGain {
        gain: u16,
    },
    SetOutputGain {
        session: String,
        volume: u16,
    },
    GetChannelDetails {
        session: String,
        channel: String,
    },
    GetIconResource,
    PlayNotification {
        kind: String,
        volume: u8,
    },
    StopNotifications,
    ExportDiagnostics,
    GetUpdateStatus,
    CheckUpdate,
    CancelUpdate,
    GetUpdateRelease,
    DownloadUpdate,
    InstallUpdate,
    PrepareShutdown {
        notification_enabled: bool,
        notification_volume: u8,
    },
    Shutdown,
}

pub struct ChannelSettings {
    pub name: String,
    pub description: String,
    pub bitrate: u32,
    pub admin_only: bool,
}

pub enum Moderation {
    Kick,
    Move { channel: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    None,
    Connection,
    PushToTalk,
    Shutdown,
}

impl Command {
    pub fn urgent(&self) -> bool {
        matches!(
            self,
            Self::DisconnectServer
                | Self::PrepareShutdown { .. }
                | Self::Shutdown
                | Self::StopNotifications
                | Self::SetPushToTalk { pressed: false }
        )
    }

    pub fn intent(&self) -> Intent {
        match self {
            Self::ConnectSavedServer { .. }
            | Self::ConnectServerWithPassword { .. }
            | Self::RetryConnection { .. }
            | Self::DisconnectServer => Intent::Connection,
            Self::SetPushToTalk { .. } => Intent::PushToTalk,
            Self::PrepareShutdown { .. } | Self::Shutdown => Intent::Shutdown,
            _ => Intent::None,
        }
    }

    pub(super) fn allowed_during_shutdown(&self) -> bool {
        matches!(
            self,
            Self::PrepareShutdown { .. }
                | Self::Shutdown
                | Self::StopNotifications
                | Self::GetVoiceState
                | Self::GetWorkspace
                | Self::GetCapabilities
                | Self::GetCoreInfo
                | Self::GetMicrophoneTestState
        )
    }
}

pub enum Reply {
    Done,
    Workspace(Arc<model::Workspace>),
    Voice(model::VoiceState),
    Capabilities(model::Capabilities),
    CoreInfo(BuildInfo),
    Devices(Vec<model::AudioDevice>),
    CredentialStatus(model::CredentialStatus),
    Gain(u16),
    Channel(model::Channel),
    DiagnosticPath(PathBuf),
    UpdateStatus(updates::Status),
    ReleasePage(String),
    PreparedUpdate(updates::PreparedUpdate),
}

impl Reply {
    pub fn into_workspace(self) -> super::Result<Arc<model::Workspace>> {
        match self {
            Self::Workspace(workspace) => Ok(workspace),
            _ => Err("客户端未返回工作区".into()),
        }
    }

    pub fn into_voice(self) -> super::Result<model::VoiceState> {
        match self {
            Self::Voice(voice) => Ok(voice),
            _ => Err("客户端未返回语音状态".into()),
        }
    }

    pub fn into_credential_status(self) -> super::Result<model::CredentialStatus> {
        match self {
            Self::CredentialStatus(status) => Ok(status),
            _ => Err("客户端未返回密码状态".into()),
        }
    }

    pub fn into_gain(self) -> super::Result<u16> {
        match self {
            Self::Gain(gain) => Ok(gain),
            _ => Err("客户端未返回收听增益".into()),
        }
    }
}

impl std::fmt::Debug for Reply {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Replies include chat, user names and local paths; keep them out of diagnostics.
        formatter.debug_struct("Reply").finish_non_exhaustive()
    }
}
