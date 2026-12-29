use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum WorkspaceAction {
    GetWorkspace,
    SelectChannel,
    DisconnectServer,
    Preview,
    ForgetServerPassword,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum UpdateAction {
    GetUpdateStatus,
    CheckUpdate,
    CancelUpdate,
    GetUpdateRelease,
    DownloadUpdate,
    InstallUpdate,
}

impl From<UpdateAction> for Command {
    fn from(action: UpdateAction) -> Self {
        match action {
            UpdateAction::GetUpdateStatus => Self::GetUpdateStatus,
            UpdateAction::CheckUpdate => Self::CheckUpdate,
            UpdateAction::CancelUpdate => Self::CancelUpdate,
            UpdateAction::GetUpdateRelease => Self::GetUpdateRelease,
            UpdateAction::DownloadUpdate => Self::DownloadUpdate,
            UpdateAction::InstallUpdate => Self::InstallUpdate,
        }
    }
}

#[derive(Clone)]
pub(super) enum Pending {
    Moderation(UserPlaybackTarget),
    Poke(UserPlaybackTarget),
    Account(String, u64),
    ChatRetry(String, String, u32),
    ChatHistory(String, String, u32, u64),
    Update(UpdateAction),
    ExportDiagnostics,
    CoreInfo,
    ResourceInterest(u64),
    ChannelMutation {
        session: String,
        revision: u64,
    },
    ChannelOrder(String),
    ClaimOwner {
        session: String,
        revision: u64,
    },
    OutputGain(String),
    UserPlayback(UserPlaybackTarget),
    Workspace(WorkspaceAction),
    DeleteServer(String),
    SaveServer(u64),
    Credential(String, u64),
    Connect(String, bool, u64),
    Voice,
    VoiceSnapshot,
    SettingsApply(String, u64),
    SettingsStatus(String, u64),
    VoicePreferences {
        connect: Option<String>,
        session: String,
        revision: u64,
    },
    Devices,
    Send(SubmittedDraft),
    Capabilities,
    Notification,
    MicrophoneTest,
    MicrophoneSnapshot,
    PushToTalk,
}

impl Pending {
    pub(super) fn connection(&self) -> Option<(&str, u64)> {
        match self {
            Self::VoicePreferences {
                connect: Some(id),
                revision,
                ..
            }
            | Self::Credential(id, revision)
            | Self::Connect(id, _, revision) => Some((id, *revision)),
            _ => None,
        }
    }

    pub(super) fn blocks(&self, connect_revision: u64) -> bool {
        self.connection()
            .is_none_or(|(_, revision)| revision == connect_revision)
            && matches!(
                self,
                Self::Credential(..)
                    | Self::Connect(..)
                    | Self::VoicePreferences { .. }
                    | Self::SaveServer(_)
                    | Self::DeleteServer(_)
                    | Self::Voice
                    | Self::MicrophoneTest
                    | Self::OutputGain(_)
                    | Self::SettingsApply(..)
                    | Self::SettingsStatus(..)
                    | Self::Workspace(
                        WorkspaceAction::SelectChannel
                            | WorkspaceAction::DisconnectServer
                            | WorkspaceAction::Preview
                            | WorkspaceAction::ForgetServerPassword
                    )
            )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ReplyScope {
    Application,
    Session(String),
    Chat(String, String, u32),
    Microphone(String, u64),
}

impl ReplyScope {
    pub(super) fn accepts(&self, workspace: &Workspace, microphone_revision: u64) -> bool {
        match self {
            Self::Application => true,
            Self::Session(session) => session == &workspace.session.id,
            Self::Chat(session, channel, epoch) => {
                session == &workspace.session.id
                    && channel == &workspace.session.channel_id
                    && *epoch == workspace.session.chat_epoch
            }
            Self::Microphone(session, revision) => {
                session == &workspace.session.id && *revision == microphone_revision
            }
        }
    }
}

pub(super) struct PendingRequest {
    pub(super) action: Pending,
    pub(super) scope: ReplyScope,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LoadingScope(
    pub(super) String,
    pub(super) String,
    pub(super) u32,
    pub(super) u64,
);

#[derive(Default)]
pub(super) struct LoadingNotice {
    pub(super) pending: Option<(LoadingScope, Instant)>,
    pub(super) task: Option<gpui_kit::Task<()>>,
}

impl LoadingNotice {
    pub(super) fn update(&mut self, scope: Option<LoadingScope>, now: Instant) -> bool {
        if self.pending.as_ref().map(|(scope, _)| scope) == scope.as_ref() {
            return false;
        }
        self.task = None;
        self.pending = scope.map(|scope| (scope, now));
        true
    }

    pub(super) fn visible(&self, now: Instant) -> bool {
        self.pending.as_ref().is_some_and(|(_, started)| {
            now.saturating_duration_since(*started) >= LOADING_NOTICE_DELAY
        })
    }
}

pub(super) fn notification_applies(session: &Session, notification: &Notification) -> bool {
    match notification.kind.as_str() {
        "connected" | "poke" => session.connected(),
        "disconnected" => true,
        "member_joined" | "member_left" => {
            session.connected() && notification.channel_id == session.channel_id
        }
        _ => false,
    }
}

pub(super) fn resource_session_matches(workspace: &Workspace, session: &str) -> bool {
    if session.is_empty() {
        !workspace.connected()
    } else {
        workspace.connected() && workspace.session.id == session
    }
}

pub(super) fn next_resource_state(current: ResourceState, state: &str) -> ResourceState {
    match state {
        "syncing" => ResourceState::Syncing,
        "ready" => ResourceState::Ready,
        "failed" => ResourceState::Failed,
        "refreshing" if current == ResourceState::Syncing => current,
        "refreshing" => ResourceState::Refreshing,
        _ => ResourceState::Idle,
    }
}

pub(super) fn visible_text_channel<'a>(
    workspace: &'a Workspace,
    selected: &str,
) -> Option<&'a crate::model::Channel> {
    if !can_show_session_channels(workspace, selected) || workspace.session.channel_id.is_empty() {
        return None;
    }
    workspace
        .channels
        .iter()
        .find(|channel| channel.id == workspace.session.channel_id)
}

pub(super) fn resource_needs_full_list(
    workspace: &Workspace,
    viewed_server: &str,
    selection: Option<&DetailSelection>,
) -> bool {
    if viewed_server == workspace.session.server_id {
        return true;
    }
    match selection {
        Some(DetailSelection::Channel(id)) => *id != workspace.session.channel_id,
        Some(DetailSelection::User(id)) => workspace
            .users
            .iter()
            .find(|u| &u.id == id)
            .is_none_or(|u| u.channel_id != workspace.session.channel_id),
        None => false,
    }
}

pub(super) fn field(label: &'static str, input: impl IntoElement) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(div().text_xs().text_color(color(MUTED)).child(label))
        .child(input)
        .into_any_element()
}

pub(super) fn server_role_label(role: &str) -> &'static str {
    match role {
        "guest" => "游客",
        "member" => "成员",
        "admin" => "管理员",
        "owner" => "所有者",
        _ => "未知角色",
    }
}

pub(super) fn message_status_label(status: &str) -> &'static str {
    match status {
        "sending" => "发送中",
        "sent" => "已发送",
        "failed" => "发送失败",
        "unconfirmed" => "结果未知",
        _ => "",
    }
}
pub(super) fn message_status_color(status: &str) -> Color {
    match status {
        "sent" => MINT,
        "failed" => RED,
        "unconfirmed" => AMBER,
        _ => MUTED,
    }
}
