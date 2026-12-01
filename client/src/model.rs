use serde::{Deserialize, Deserializer, Serialize};

pub use crate::config::ServerProfile;

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Session {
    pub can_moderate_members: bool,
    pub can_kick_admins: bool,
    pub can_poke: bool,
    pub chat_state: String,
    pub chat_epoch: u32,
    pub chat_generation: u64,
    pub chat_before: u64,
    pub chat_has_more: bool,
    pub chat_history_limited: bool,
    pub protocol: String,
    pub id: String,
    #[serde(rename = "sendingMessageID")]
    pub sending_message_id: String,
    pub mode: String,
    pub connection_attempt: usize,
    pub connection_waiting: bool,
    pub connection_retry_slow: bool,
    #[serde(rename = "channelID")]
    pub channel_id: String,
    #[serde(rename = "switchingChannelID")]
    pub switching_channel_id: String,
    pub nickname: String,
    #[serde(rename = "serverID")]
    pub server_id: String,
    pub server_name: String,
    #[serde(rename = "identityUID")]
    pub identity_uid: String,
    pub server_role: String,
    pub account_uid: String,
    pub account_name: String,
    pub can_claim_owner: bool,
    pub can_manage_channels: bool,
    pub can_reorder_channels: bool,
    pub can_configure_channel_audio: bool,
    #[serde(rename = "selfID")]
    pub self_id: String,
    pub error: String,
    pub credential_error: String,
    pub member_sync_state: String,
    pub member_sync_error: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Channel {
    pub admin_only: bool,
    pub bitrate: u32,
    pub is_default: bool,
    pub id: String,
    pub name: String,
    pub description: String,
    pub members: usize,
    #[serde(rename = "parentID")]
    pub parent_id: String,
    pub order: String,
    pub password_required: bool,
    pub kind: String,
    pub align: String,
    pub repeat: bool,
    #[serde(rename = "iconID")]
    pub icon_id: String,
    pub icon_ref: String,
    #[serde(rename = "iconDataURL")]
    pub icon_data_url: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct User {
    pub account_uid: String,
    pub server_role: String,
    pub voice_state_known: bool,
    pub input_muted: bool,
    pub output_muted: bool,
    pub instance: String,
    #[serde(default = "default_playback_volume")]
    pub playback_volume: u16,
    pub playback_muted: bool,
    pub id: String,
    pub nickname: String,
    #[serde(rename = "channelID")]
    pub channel_id: String,
    #[serde(rename = "self")]
    pub is_self: bool,
}

fn default_playback_volume() -> u16 {
    100
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Message {
    pub sequence: u64,
    pub history: bool,
    pub id: String,
    #[serde(rename = "channelID")]
    pub channel_id: String,
    pub author: String,
    pub text: String,
    pub created_at: String,
    #[serde(rename = "authorID")]
    pub author_id: String,
    pub status: String,
    pub error: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Notification {
    pub nickname: String,
    pub id: String,
    pub kind: String,
    #[serde(rename = "channelID")]
    pub channel_id: String,
    pub created_at: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Workspace {
    pub revision: u64,
    pub servers: Vec<ServerProfile>,
    pub session: Session,
    pub channels: Vec<Channel>,
    pub users: Vec<User>,
    pub messages: Vec<Message>,
    pub notifications: Vec<Notification>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProcessorParams {
    pub level: i32,
    pub tail_ms: i32,
    pub residual: bool,
    pub target: i32,
    pub max_gain_db: i32,
    pub headroom_db: i32,
}

#[derive(Clone, Debug, PartialEq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ProcessorSpec {
    pub name: String,
    pub backend: String,
    pub params: ProcessorParams,
}

impl ProcessorSpec {
    pub fn disabled(name: &str) -> Self {
        Self {
            name: name.into(),
            backend: "none".into(),
            params: ProcessorParams::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ProcessingConfig {
    pub preprocess: [ProcessorSpec; 2],
    pub postprocess: [ProcessorSpec; 1],
}

impl Default for ProcessingConfig {
    fn default() -> Self {
        Self {
            preprocess: [
                ProcessorSpec::disabled("aec"),
                ProcessorSpec::disabled("ans"),
            ],
            postprocess: [ProcessorSpec::disabled("agc")],
        }
    }
}

impl<'de> Deserialize<'de> for ProcessingConfig {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize, Serialize)]
        #[serde(untagged)]
        enum Wire {
            Current {
                preprocess: [ProcessorSpec; 2],
                postprocess: [ProcessorSpec; 1],
            },
            Previous {
                preprocess: [ProcessorSpec; 3],
                postprocess: [ProcessorSpec; 2],
            },
        }
        Ok(match Wire::deserialize(deserializer)? {
            Wire::Current {
                preprocess,
                postprocess,
            } => Self {
                preprocess,
                postprocess,
            },
            Wire::Previous {
                preprocess,
                postprocess,
            } => Self {
                preprocess: [preprocess[0].clone(), preprocess[1].clone()],
                postprocess: [postprocess[1].clone()],
            },
        })
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VoiceState {
    pub operation: u64,
    pub applied_operation: u64,
    pub generation: u64,
    pub enabled: bool,
    pub muted: bool,
    pub auto_unmute_on_connect: bool,
    pub deafened: bool,
    #[serde(rename = "inputDeviceID")]
    pub input_device_id: String,
    #[serde(rename = "outputDeviceID")]
    pub output_device_id: String,
    pub volume: u16,
    pub input_gain: u16,
    pub active: bool,
    pub channel_codec: Option<u8>,
    pub error: String,
    pub busy: bool,
    #[serde(rename = "speakingClientIDs")]
    pub speaking_client_ids: Vec<String>,
    pub local_speaking: bool,
    pub activation_mode: String,
    #[serde(rename = "vadThresholdDB")]
    pub vad_threshold_db: i32,
    pub processing: ProcessingConfig,
    pub ducking: bool,
    pub push_to_talk_pressed: bool,
    #[serde(rename = "inputLevelDB")]
    pub input_level_db: i32,
}

impl Default for VoiceState {
    fn default() -> Self {
        Self {
            operation: 0,
            applied_operation: 0,
            generation: 0,
            enabled: false,
            muted: true,
            auto_unmute_on_connect: false,
            deafened: false,
            input_device_id: String::new(),
            output_device_id: String::new(),
            volume: 100,
            input_gain: 100,
            active: false,
            channel_codec: None,
            error: String::new(),
            busy: false,
            speaking_client_ids: Vec::new(),
            local_speaking: false,
            activation_mode: "continuous".into(),
            vad_threshold_db: -40,
            processing: ProcessingConfig::default(),
            ducking: false,
            push_to_talk_pressed: false,
            input_level_db: -60,
        }
    }
}

#[cfg(feature = "audio")]
impl From<&crate::audio::State> for VoiceState {
    fn from(state: &crate::audio::State) -> Self {
        let config = &state.config;
        let processor = |spec: &crate::audio::Spec| ProcessorSpec {
            name: spec.name.clone(),
            backend: spec.backend.clone(),
            params: ProcessorParams {
                level: spec.params.level,
                tail_ms: spec.params.tail_ms,
                residual: spec.params.residual,
                target: spec.params.target,
                max_gain_db: spec.params.max_gain_db,
                headroom_db: spec.params.headroom_db,
            },
        };
        Self {
            operation: state.operation,
            applied_operation: state.applied_operation,
            generation: state.generation,
            enabled: config.enabled,
            muted: config.muted,
            auto_unmute_on_connect: config.auto_unmute_on_connect,
            deafened: config.deafened,
            input_device_id: config.input_device_id.clone(),
            output_device_id: config.output_device_id.clone(),
            volume: config.volume as u16,
            input_gain: config.input_gain as u16,
            active: state.active,
            channel_codec: None,
            error: state.error.clone(),
            busy: state.busy,
            speaking_client_ids: state.speaking_client_ids.clone(),
            local_speaking: state.local_speaking,
            activation_mode: config.activation_mode.clone(),
            vad_threshold_db: config.vad_threshold_db,
            processing: ProcessingConfig {
                preprocess: config.processing.preprocess.each_ref().map(processor),
                postprocess: config.processing.postprocess.each_ref().map(processor),
            },
            ducking: config.ducking,
            push_to_talk_pressed: state.push_to_talk_pressed,
            input_level_db: state.input_level_db,
        }
    }
}

#[cfg(feature = "audio")]
impl From<&VoiceState> for crate::audio::Config {
    fn from(voice: &VoiceState) -> Self {
        use crate::audio::{Params, Processing, Spec};
        let processor = |spec: &ProcessorSpec| Spec {
            name: spec.name.clone(),
            backend: spec.backend.clone(),
            params: Params {
                level: spec.params.level,
                tail_ms: spec.params.tail_ms,
                residual: spec.params.residual,
                target: spec.params.target,
                max_gain_db: spec.params.max_gain_db,
                headroom_db: spec.params.headroom_db,
            },
        };
        Self {
            auto_unmute_on_connect: voice.auto_unmute_on_connect,
            enabled: voice.enabled,
            muted: voice.muted,
            deafened: voice.deafened,
            input_device_id: voice.input_device_id.clone(),
            output_device_id: voice.output_device_id.clone(),
            volume: i32::from(voice.volume),
            input_gain: i32::from(voice.input_gain),
            activation_mode: voice.activation_mode.clone(),
            vad_threshold_db: voice.vad_threshold_db,
            processing: Processing {
                preprocess: voice.processing.preprocess.each_ref().map(processor),
                postprocess: voice.processing.postprocess.each_ref().map(processor),
            },
            ducking: voice.ducking,
        }
    }
}

#[cfg(all(test, feature = "audio"))]
#[test]
fn typed_voice_snapshot_matches_existing_deserialization() {
    use crate::audio::{Config, Params, Processing, Spec, State};

    let state = State {
        config: Config {
            enabled: true,
            muted: false,
            auto_unmute_on_connect: true,
            deafened: true,
            input_device_id: "mic-1".into(),
            output_device_id: "out-2".into(),
            volume: 185,
            input_gain: 125,
            activation_mode: "ptt".into(),
            vad_threshold_db: -32,
            processing: Processing {
                preprocess: [
                    Spec {
                        name: "aec".into(),
                        backend: "speex".into(),
                        params: Params {
                            tail_ms: 120,
                            residual: true,
                            ..Default::default()
                        },
                    },
                    Spec {
                        name: "ans".into(),
                        backend: "speex".into(),
                        params: Params {
                            level: -24,
                            ..Default::default()
                        },
                    },
                ],
                postprocess: [Spec {
                    name: "agc".into(),
                    backend: "webrtc".into(),
                    params: Params {
                        target: -12,
                        max_gain_db: 16,
                        headroom_db: 4,
                        ..Default::default()
                    },
                }],
            },
            ducking: true,
        },
        operation: 13,
        applied_operation: 12,
        generation: 4,
        active: true,
        busy: true,
        error: "device changed".into(),
        local_speaking: true,
        speaking_client_ids: vec!["2".into()],
        push_to_talk_pressed: true,
        input_level_db: -22,
        ..Default::default()
    };
    let previous: VoiceState = serde_json::from_value(serde_json::json!(state)).unwrap();
    assert_eq!(VoiceState::from(&state), previous);
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AudioDevice {
    pub id: String,
    pub name: String,
    pub kind: String,
    #[serde(rename = "default")]
    pub is_default: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct CredentialStatus {
    pub saved: bool,
    pub remember: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Capabilities {
    pub protocol_version: u32,
    pub platform: String,
    pub secure_password_storage: bool,
    pub voice: bool,
    pub audio_processors: Vec<ProcessorOption>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessorOption {
    pub phase: String,
    pub name: String,
    pub id: String,
    pub display_name: String,
    pub description: String,
}

impl Workspace {
    pub fn connected(&self) -> bool {
        self.session.connected()
    }
}

impl Session {
    pub fn connected(&self) -> bool {
        self.mode == "connected"
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Counters {
    pub received: u64,
    pub dropped: u64,
    pub decoded: u64,
    pub decode_errors: u64,
    pub sent: u64,
    pub send_errors: u64,
    pub capture_drops: u64,
    pub missing: u64,
    pub late: u64,
    pub plc_frames: u64,
    pub underruns: u64,
}

/// Read-only measurements scoped to one authenticated connection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetworkQuality {
    pub session_id: String,
    pub rtt: Option<crate::noise::Rtt>,
    pub audio: Counters,
}
