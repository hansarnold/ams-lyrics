use std::collections::HashSet;
use std::time::Instant;

use crate::ams::{
    parse_duration_secs, parse_playback_info, parse_volume, AmsPlaybackState, EntityId,
    PlayerAttribute, RemoteCommand, TrackAttribute,
};

/// Drift threshold (in microseconds) above which an explicit MPRIS `Seeked` signal is emitted.
pub const SEEK_THRESHOLD_US: i64 = 350_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MprisPlaybackStatus {
    Playing,
    Paused,
    Stopped,
}

impl MprisPlaybackStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Playing => "Playing",
            Self::Paused => "Paused",
            Self::Stopped => "Stopped",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct StateChange {
    pub metadata_changed: bool,
    pub playback_status_changed: bool,
    pub rate_changed: bool,
    pub volume_changed: bool,
    pub seeked_to_us: Option<i64>,
}

impl StateChange {
    pub fn any(&self) -> bool {
        self.metadata_changed
            || self.playback_status_changed
            || self.rate_changed
            || self.volume_changed
            || self.seeked_to_us.is_some()
    }
}

#[derive(Debug, Clone)]
pub struct MediaState {
    pub connected_device: Option<String>,
    pub player_name: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_us: i64,
    pub playback_status: MprisPlaybackStatus,
    /// MPRIS playback rate (strictly > 0.0 when valid, defaults to 1.0).
    pub rate: f64,
    pub volume: f64,
    pub anchor_position_us: i64,
    pub anchor_instant: Instant,
    pub track_generation: u64,
    pub supported_commands: HashSet<RemoteCommand>,
}

impl Default for MediaState {
    fn default() -> Self {
        Self {
            connected_device: None,
            player_name: String::from("Apple Music"),
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            duration_us: 0,
            playback_status: MprisPlaybackStatus::Stopped,
            rate: 1.0,
            volume: 1.0,
            anchor_position_us: 0,
            anchor_instant: Instant::now(),
            track_generation: 1,
            supported_commands: HashSet::new(),
        }
    }
}

impl MediaState {
    /// Compute the live interpolated playback position in microseconds at `now`.
    pub fn position_us_at(&self, now: Instant) -> i64 {
        let raw = match self.playback_status {
            MprisPlaybackStatus::Playing => {
                let dt = now
                    .saturating_duration_since(self.anchor_instant)
                    .as_secs_f64();
                let delta_us = (dt * self.rate.max(0.0) * 1_000_000.0).round() as i64;
                self.anchor_position_us.saturating_add(delta_us)
            }
            MprisPlaybackStatus::Paused | MprisPlaybackStatus::Stopped => self.anchor_position_us,
        };
        let clamped_low = raw.max(0);
        if self.duration_us > 0 {
            clamped_low.min(self.duration_us)
        } else {
            clamped_low
        }
    }

    pub fn current_position_us(&self) -> i64 {
        self.position_us_at(Instant::now())
    }

    pub fn track_object_path(&self) -> String {
        format!("/org/mpris/MediaPlayer2/Track/{}", self.track_generation)
    }

    pub fn format_position(&self) -> String {
        let pos_secs = (self.current_position_us() / 1_000_000).max(0);
        let dur_secs = (self.duration_us / 1_000_000).max(0);
        format!(
            "{:02}:{:02} / {:02}:{:02}",
            pos_secs / 60,
            pos_secs % 60,
            dur_secs / 60,
            dur_secs % 60
        )
    }

    /// Apply a parsed AMS attribute value into the state machine.
    pub fn apply_attribute(&mut self, entity_id: u8, attribute_id: u8, value: &str) -> StateChange {
        self.apply_attribute_at(entity_id, attribute_id, value, Instant::now())
    }

    pub fn apply_attribute_at(
        &mut self,
        entity_id: u8,
        attribute_id: u8,
        value: &str,
        now: Instant,
    ) -> StateChange {
        let mut change = StateChange::default();
        let Ok(entity) = EntityId::try_from(entity_id) else {
            return change;
        };

        match entity {
            EntityId::Player => {
                let Ok(attr) = PlayerAttribute::try_from(attribute_id) else {
                    return change;
                };
                match attr {
                    PlayerAttribute::Name => {
                        if !value.is_empty() && self.player_name != value {
                            self.player_name = value.to_string();
                        }
                    }
                    PlayerAttribute::PlaybackInfo => {
                        if let Some(info) = parse_playback_info(value) {
                            let predicted_us = self.position_us_at(now);
                            let new_status = match info.state {
                                AmsPlaybackState::Playing
                                | AmsPlaybackState::FastForwarding
                                | AmsPlaybackState::Rewinding => MprisPlaybackStatus::Playing,
                                AmsPlaybackState::Paused => MprisPlaybackStatus::Paused,
                            };

                            if self.playback_status != new_status {
                                self.playback_status = new_status;
                                change.playback_status_changed = true;
                            }

                            // Keep MPRIS Rate strictly positive even when iOS reports 0.0 on pause.
                            let effective_rate = if info.rate > 0.0 { info.rate } else { 1.0 };
                            if (self.rate - effective_rate).abs() > 1e-3 {
                                self.rate = effective_rate;
                                change.rate_changed = true;
                            }

                            let new_anchor_us = (info.elapsed_secs * 1_000_000.0).round() as i64;
                            let diff = (new_anchor_us - predicted_us).abs();
                            self.anchor_position_us = new_anchor_us;
                            self.anchor_instant = now;

                            if diff > SEEK_THRESHOLD_US {
                                change.seeked_to_us = Some(new_anchor_us);
                            }
                        } else if value.trim().is_empty()
                            && self.playback_status != MprisPlaybackStatus::Stopped
                        {
                            self.playback_status = MprisPlaybackStatus::Stopped;
                            self.anchor_position_us = 0;
                            self.anchor_instant = now;
                            change.playback_status_changed = true;
                        }
                    }
                    PlayerAttribute::Volume => {
                        if let Some(vol) = parse_volume(value) {
                            if (self.volume - vol).abs() > 1e-3 {
                                self.volume = vol;
                                change.volume_changed = true;
                            }
                        }
                    }
                }
            }
            EntityId::Track => {
                let Ok(attr) = TrackAttribute::try_from(attribute_id) else {
                    return change;
                };
                match attr {
                    TrackAttribute::Artist => {
                        if self.artist != value {
                            self.artist = value.to_string();
                            self.track_generation = self.track_generation.wrapping_add(1).max(1);
                            change.metadata_changed = true;
                        }
                    }
                    TrackAttribute::Album => {
                        if self.album != value {
                            self.album = value.to_string();
                            change.metadata_changed = true;
                        }
                    }
                    TrackAttribute::Title => {
                        if self.title != value {
                            self.title = value.to_string();
                            self.track_generation = self.track_generation.wrapping_add(1).max(1);
                            change.metadata_changed = true;
                        }
                    }
                    TrackAttribute::Duration => {
                        let new_dur_us = parse_duration_secs(value)
                            .map(|s| (s * 1_000_000.0).round() as i64)
                            .unwrap_or(0);
                        if self.duration_us != new_dur_us {
                            self.duration_us = new_dur_us;
                            change.metadata_changed = true;
                        }
                    }
                }
            }
            EntityId::Queue => {}
        }

        change
    }

    /// Reset playback status to Stopped when the iPhone disconnects.
    pub fn mark_disconnected(&mut self) -> StateChange {
        let mut change = StateChange::default();
        self.connected_device = None;
        self.supported_commands.clear();
        if self.playback_status != MprisPlaybackStatus::Stopped {
            self.anchor_position_us = self.current_position_us();
            self.anchor_instant = Instant::now();
            self.playback_status = MprisPlaybackStatus::Stopped;
            change.playback_status_changed = true;
        }
        change
    }

    /// Advance anchor slightly when testing without sleeping.
    #[cfg(test)]
    pub fn position_after(&self, delta: std::time::Duration) -> i64 {
        self.position_us_at(self.anchor_instant + delta)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn test_interpolation_and_pause_freeze() {
        let t0 = Instant::now();
        let mut st = MediaState::default();
        st.apply_attribute_at(
            EntityId::Track as u8,
            TrackAttribute::Duration as u8,
            "200.0",
            t0,
        );
        let ch = st.apply_attribute_at(
            EntityId::Player as u8,
            PlayerAttribute::PlaybackInfo as u8,
            "1,1.0,10.0",
            t0,
        );
        assert!(ch.playback_status_changed);
        assert_eq!(st.playback_status, MprisPlaybackStatus::Playing);
        assert_eq!(st.position_after(Duration::from_secs(5)), 15_000_000);

        // Pause at t0 + 5s with elapsed = 15.0s, rate = 0.0 (as iOS reports)
        let t1 = t0 + Duration::from_secs(5);
        let ch2 = st.apply_attribute_at(
            EntityId::Player as u8,
            PlayerAttribute::PlaybackInfo as u8,
            "0,0.0,15.0",
            t1,
        );
        assert!(ch2.playback_status_changed);
        assert!(ch2.seeked_to_us.is_none());
        // MPRIS Rate remains 1.0 even when paused
        assert!((st.rate - 1.0).abs() < 1e-6);
        assert_eq!(st.position_us_at(t1 + Duration::from_secs(30)), 15_000_000);
    }

    #[test]
    fn test_seek_detection() {
        let t0 = Instant::now();
        let mut st = MediaState::default();
        st.apply_attribute_at(
            EntityId::Track as u8,
            TrackAttribute::Duration as u8,
            "200.0",
            t0,
        );
        st.apply_attribute_at(
            EntityId::Player as u8,
            PlayerAttribute::PlaybackInfo as u8,
            "1,1.0,10.0",
            t0,
        );

        // User drags slider forward to 80s after 2 seconds
        let t1 = t0 + Duration::from_secs(2);
        let ch = st.apply_attribute_at(
            EntityId::Player as u8,
            PlayerAttribute::PlaybackInfo as u8,
            "1,1.0,80.0",
            t1,
        );
        assert_eq!(ch.seeked_to_us, Some(80_000_000));
        assert_eq!(st.position_us_at(t1 + Duration::from_secs(3)), 83_000_000);
    }
}
