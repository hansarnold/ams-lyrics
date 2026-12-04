use uuid::Uuid;

/// Apple Media Service (AMS) primary GATT service UUID.
pub const AMS_SERVICE_UUID: Uuid = Uuid::from_u128(0x89d3502b_0f36_433a_8ef4_c502ad55f8dc);

/// Remote Command characteristic (Write / Notify).
pub const AMS_REMOTE_COMMAND_UUID: Uuid = Uuid::from_u128(0x9b3c81d8_57b1_4a8a_b8df_0e56f7ca51c2);

/// Entity Update characteristic (Write / Notify).
pub const AMS_ENTITY_UPDATE_UUID: Uuid = Uuid::from_u128(0x2f7cabce_808d_411f_9a0c_bb92ba96c102);

/// Entity Attribute characteristic (Read / Write) for fetching truncated values.
pub const AMS_ENTITY_ATTRIBUTE_UUID: Uuid = Uuid::from_u128(0xc6b2f38c_23ab_46d8_a6ab_a3a870bbd5d7);

/// Entity Update flag indicating the value was truncated to fit ATT MTU.
pub const ENTITY_UPDATE_FLAG_TRUNCATED: u8 = 0x01;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum EntityId {
    Player = 0x00,
    Queue = 0x01,
    Track = 0x02,
}

impl TryFrom<u8> for EntityId {
    type Error = u8;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0x00 => Ok(Self::Player),
            0x01 => Ok(Self::Queue),
            0x02 => Ok(Self::Track),
            other => Err(other),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PlayerAttribute {
    Name = 0x00,
    PlaybackInfo = 0x01,
    Volume = 0x02,
}

impl TryFrom<u8> for PlayerAttribute {
    type Error = u8;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0x00 => Ok(Self::Name),
            0x01 => Ok(Self::PlaybackInfo),
            0x02 => Ok(Self::Volume),
            other => Err(other),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TrackAttribute {
    Artist = 0x00,
    Album = 0x01,
    Title = 0x02,
    Duration = 0x03,
}

impl TryFrom<u8> for TrackAttribute {
    type Error = u8;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0x00 => Ok(Self::Artist),
            0x01 => Ok(Self::Album),
            0x02 => Ok(Self::Title),
            0x03 => Ok(Self::Duration),
            other => Err(other),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum RemoteCommand {
    Play = 0x00,
    Pause = 0x01,
    TogglePlayPause = 0x02,
    NextTrack = 0x03,
    PreviousTrack = 0x04,
    VolumeUp = 0x05,
    VolumeDown = 0x06,
    AdvanceRepeatMode = 0x07,
    AdvanceShuffleMode = 0x08,
    SkipForward = 0x09,
    SkipBackward = 0x0A,
    LikeTrack = 0x0B,
    DislikeTrack = 0x0C,
    BookmarkTrack = 0x0D,
}

impl TryFrom<u8> for RemoteCommand {
    type Error = u8;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0x00 => Ok(Self::Play),
            0x01 => Ok(Self::Pause),
            0x02 => Ok(Self::TogglePlayPause),
            0x03 => Ok(Self::NextTrack),
            0x04 => Ok(Self::PreviousTrack),
            0x05 => Ok(Self::VolumeUp),
            0x06 => Ok(Self::VolumeDown),
            0x07 => Ok(Self::AdvanceRepeatMode),
            0x08 => Ok(Self::AdvanceShuffleMode),
            0x09 => Ok(Self::SkipForward),
            0x0A => Ok(Self::SkipBackward),
            0x0B => Ok(Self::LikeTrack),
            0x0C => Ok(Self::DislikeTrack),
            0x0D => Ok(Self::BookmarkTrack),
            other => Err(other),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmsPlaybackState {
    Paused,
    Playing,
    Rewinding,
    FastForwarding,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlaybackInfo {
    pub state: AmsPlaybackState,
    pub rate: f64,
    pub elapsed_secs: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityUpdatePacket {
    pub entity_id: u8,
    pub attribute_id: u8,
    pub truncated: bool,
    pub value: String,
}

/// Subscription command for Player entity: Name, PlaybackInfo, Volume.
pub const SUBSCRIBE_PLAYER_CMD: &[u8] = &[
    EntityId::Player as u8,
    PlayerAttribute::Name as u8,
    PlayerAttribute::PlaybackInfo as u8,
    PlayerAttribute::Volume as u8,
];

/// Subscription command for Track entity: Artist, Album, Title, Duration.
pub const SUBSCRIBE_TRACK_CMD: &[u8] = &[
    EntityId::Track as u8,
    TrackAttribute::Artist as u8,
    TrackAttribute::Album as u8,
    TrackAttribute::Title as u8,
    TrackAttribute::Duration as u8,
];

/// Parse a raw GATT notification from the Entity Update characteristic.
pub fn parse_entity_update(data: &[u8]) -> Option<EntityUpdatePacket> {
    if data.len() < 3 {
        return None;
    }
    let entity_id = data[0];
    let attribute_id = data[1];
    let flags = data[2];
    let truncated = (flags & ENTITY_UPDATE_FLAG_TRUNCATED) != 0;
    let value = String::from_utf8_lossy(&data[3..]).into_owned();
    Some(EntityUpdatePacket {
        entity_id,
        attribute_id,
        truncated,
        value,
    })
}

/// Parse PlayerAttributeIDPlaybackInfo ("PlaybackState,PlaybackRate,ElapsedTime").
pub fn parse_playback_info(raw: &str) -> Option<PlaybackInfo> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut parts = trimmed.split(',');
    let state_str = parts.next()?.trim();
    let rate_str = parts.next()?.trim();
    let elapsed_str = parts.next()?.trim();

    let state = match state_str {
        "0" => AmsPlaybackState::Paused,
        "1" => AmsPlaybackState::Playing,
        "2" => AmsPlaybackState::Rewinding,
        "3" => AmsPlaybackState::FastForwarding,
        _ => return None,
    };

    let rate = rate_str.parse::<f64>().ok()?;
    let elapsed_secs = if elapsed_str.is_empty() {
        0.0
    } else {
        elapsed_str.parse::<f64>().ok()?
    };

    if !rate.is_finite() || !elapsed_secs.is_finite() {
        return None;
    }

    Some(PlaybackInfo {
        state,
        rate,
        elapsed_secs: elapsed_secs.max(0.0),
    })
}

/// Parse TrackAttributeIDDuration (seconds as UTF-8 float string).
pub fn parse_duration_secs(raw: &str) -> Option<f64> {
    let v = raw.trim().parse::<f64>().ok()?;
    if v.is_finite() && v >= 0.0 {
        Some(v)
    } else {
        None
    }
}

/// Parse PlayerAttributeIDVolume ("0.0" .. "1.0").
pub fn parse_volume(raw: &str) -> Option<f64> {
    let v = raw.trim().parse::<f64>().ok()?;
    if v.is_finite() {
        Some(v.clamp(0.0, 1.0))
    } else {
        None
    }
}

/// Parse supported Remote Commands notification payload.
pub fn parse_supported_commands(data: &[u8]) -> Vec<RemoteCommand> {
    data.iter()
        .filter_map(|&b| RemoteCommand::try_from(b).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_entity_update_full_and_truncated() {
        let mut raw = vec![0x02, 0x02, 0x00];
        raw.extend_from_slice("晴天".as_bytes());
        let pkt = parse_entity_update(&raw).unwrap();
        assert_eq!(pkt.entity_id, 0x02);
        assert_eq!(pkt.attribute_id, 0x02);
        assert!(!pkt.truncated);
        assert_eq!(pkt.value, "晴天");

        let mut raw_trunc = vec![0x02, 0x02, 0x01];
        raw_trunc.extend_from_slice(b"Very Long Song Title");
        let pkt_trunc = parse_entity_update(&raw_trunc).unwrap();
        assert!(pkt_trunc.truncated);
        assert_eq!(pkt_trunc.value, "Very Long Song Title");

        assert!(parse_entity_update(&[0x02, 0x02]).is_none());
    }

    #[test]
    fn test_parse_playback_info() {
        let playing = parse_playback_info("1,1.0,42.531").unwrap();
        assert_eq!(playing.state, AmsPlaybackState::Playing);
        assert!((playing.rate - 1.0).abs() < 1e-6);
        assert!((playing.elapsed_secs - 42.531).abs() < 1e-6);

        let paused = parse_playback_info("0,0.0,12.5").unwrap();
        assert_eq!(paused.state, AmsPlaybackState::Paused);
        assert!((paused.elapsed_secs - 12.5).abs() < 1e-6);

        let neg_elapsed = parse_playback_info("1,1.0,-0.5").unwrap();
        assert_eq!(neg_elapsed.elapsed_secs, 0.0);

        assert!(parse_playback_info("").is_none());
        assert!(parse_playback_info("9,1.0,1.0").is_none());
    }

    #[test]
    fn test_parse_duration_and_volume() {
        assert_eq!(parse_duration_secs("269.42"), Some(269.42));
        assert_eq!(parse_duration_secs(""), None);
        assert_eq!(parse_volume("0.75"), Some(0.75));
        assert_eq!(parse_volume("1.5"), Some(1.0));
        assert_eq!(parse_volume("-0.2"), Some(0.0));
    }

    #[test]
    fn test_parse_supported_commands() {
        let cmds = parse_supported_commands(&[0x00, 0x01, 0x02, 0x03, 0x04, 0xFF]);
        assert_eq!(
            cmds,
            vec![
                RemoteCommand::Play,
                RemoteCommand::Pause,
                RemoteCommand::TogglePlayPause,
                RemoteCommand::NextTrack,
                RemoteCommand::PreviousTrack,
            ]
        );
    }
}
