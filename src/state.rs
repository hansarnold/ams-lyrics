use std::collections::HashSet;
use std::time::Instant;

use crate::ams::{
    parse_duration_secs, parse_playback_info, parse_volume, AmsPlaybackState, EntityId,
    PlayerAttribute, RemoteCommand, TrackAttribute,
};

/// Drift threshold (in microseconds) above which an explicit MPRIS `Seeked` signal is emitted.
pub const SEEK_THRESHOLD_US: i64 = 350_000;

/// Duration threshold (20 minutes in microseconds) above which unknown non-music apps are filtered.
pub const LONG_NON_MUSIC_DURATION_US: i64 = 20 * 60 * 1_000_000;

const KNOWN_VIDEO_APPS: &[&str] = &[
    "bilibili",
    "哔哩哔哩",
    "youtube",
    "safari",
    "chrome",
    "firefox",
    "edge",
    "tiktok",
    "抖音",
    "douyin",
    "netflix",
    "prime video",
    "disney",
    "twitch",
    "iqiyi",
    "爱奇艺",
    "youku",
    "优酷",
    "腾讯视频",
    "芒果",
    "vlc",
    "infuse",
    "plex",
    "nplayer",
    "夸克",
    "百度网盘",
];

const KNOWN_MUSIC_APPS: &[&str] = &[
    "music",
    "音乐",
    "spotify",
    "qq",
    "netease",
    "网易云",
    "tidal",
    "qobuz",
    "deezer",
    "soundcloud",
    "bandcamp",
    "foobar",
    "plexamp",
    "foobar2000",
    "汽水",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IgnoreReason {
    VideoApp,
    LongNonMusic,
}

fn ignore_reason(player_name: &str, duration_us: i64) -> Option<IgnoreReason> {
    let lower = player_name.to_lowercase();
    if KNOWN_MUSIC_APPS.iter().any(|k| lower.contains(k)) {
        return None;
    }
    if KNOWN_VIDEO_APPS.iter().any(|k| lower.contains(k)) {
        return Some(IgnoreReason::VideoApp);
    }
    if !player_name.trim().is_empty() && duration_us > LONG_NON_MUSIC_DURATION_US {
        return Some(IgnoreReason::LongNonMusic);
    }
    None
}

/// Returns `true` if the iPhone media app/content should be filtered out as video/browser content.
pub fn is_ignored_video_content(player_name: &str, duration_us: i64) -> bool {
    ignore_reason(player_name, duration_us).is_some()
}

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
    pub adapter_name: String,
    pub advertising: bool,
    pub connected_device: Option<String>,
    pub connected_address: Option<String>,
    pub last_ams_event: Option<Instant>,
    pub last_error: String,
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
    pub ignore_video_apps: bool,
}

impl Default for MediaState {
    fn default() -> Self {
        Self {
            adapter_name: String::new(),
            advertising: false,
            connected_device: None,
            connected_address: None,
            last_ams_event: None,
            last_error: String::new(),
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
            ignore_video_apps: true,
        }
    }
}

impl MediaState {
    pub fn with_ignore_video_apps(ignore_video_apps: bool) -> Self {
        Self {
            ignore_video_apps,
            ..Self::default()
        }
    }

    pub fn is_content_ignored(&self) -> bool {
        self.ignore_video_apps && is_ignored_video_content(&self.player_name, self.duration_us)
    }

    /// Returns a human-readable reason when content is filtered out, or `""` when not filtered.
    pub fn filtered_reason(&self) -> String {
        if !self.ignore_video_apps {
            return String::new();
        }
        match ignore_reason(&self.player_name, self.duration_us) {
            Some(IgnoreReason::VideoApp) => format!("Video app filtered: {}", self.player_name),
            Some(IgnoreReason::LongNonMusic) => {
                String::from("Long non-music content (>20m) filtered")
            }
            None => String::new(),
        }
    }

    /// Elapsed seconds since the last AMS event at `now`, or `-1` if no event has been received.
    pub fn last_event_age_secs_at(&self, now: Instant) -> i64 {
        match self.last_ams_event {
            Some(ts) => now.saturating_duration_since(ts).as_secs() as i64,
            None => -1,
        }
    }

    /// Elapsed seconds since the last AMS event, or `-1` if no event has been received.
    pub fn last_event_age_secs(&self) -> i64 {
        self.last_event_age_secs_at(Instant::now())
    }

    pub fn effective_playback_status(&self) -> MprisPlaybackStatus {
        if self.is_content_ignored() {
            MprisPlaybackStatus::Stopped
        } else {
            self.playback_status
        }
    }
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
        let was_ignored = self.is_content_ignored();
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

        let is_ignored = self.is_content_ignored();
        if was_ignored != is_ignored {
            change.playback_status_changed = true;
            change.metadata_changed = true;
            if is_ignored {
                change.seeked_to_us = None;
            }
        } else if is_ignored {
            return StateChange::default();
        }

        change
    }

    /// Reset playback status and track metadata when the iPhone disconnects.
    pub fn mark_disconnected(&mut self) -> StateChange {
        let mut change = StateChange::default();
        self.connected_device = None;
        self.connected_address = None;
        self.player_name.clear();
        self.supported_commands.clear();

        let had_metadata = !self.title.is_empty()
            || !self.artist.is_empty()
            || !self.album.is_empty()
            || self.duration_us != 0;
        if had_metadata {
            self.title.clear();
            self.artist.clear();
            self.album.clear();
            self.duration_us = 0;
            self.track_generation = self.track_generation.wrapping_add(1).max(1);
            change.metadata_changed = true;
        }

        self.anchor_position_us = 0;
        self.anchor_instant = Instant::now();
        if self.playback_status != MprisPlaybackStatus::Stopped {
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

    #[test]
    fn test_is_ignored_video_content() {
        let short_us = 3 * 60 * 1_000_000;
        let long_us = 45 * 60 * 1_000_000;

        // Known video and browser apps are always ignored regardless of duration.
        for app in [
            "Bilibili",
            "哔哩哔哩",
            "YouTube",
            "Safari",
            "Google Chrome",
            "Firefox",
            "Microsoft Edge",
            "TikTok",
            "抖音",
            "Netflix",
            "Prime Video",
            "Disney+",
            "Twitch",
            "爱奇艺",
            "优酷",
            "腾讯视频",
            "芒果TV",
            "VLC",
            "Infuse",
            "Plex",
            "nPlayer",
            "夸克",
            "百度网盘",
        ] {
            assert!(
                is_ignored_video_content(app, short_us),
                "expected video/browser app '{app}' to be ignored"
            );
        }

        // Known music apps are never ignored, even for long classical tracks (>20 min).
        for app in [
            "Music",
            "Apple Music",
            "Spotify",
            "QQ音乐",
            "NetEase Cloud Music",
            "网易云音乐",
            "Tidal",
            "Qobuz",
            "Deezer",
            "SoundCloud",
            "Bandcamp",
            "foobar2000",
            "Plexamp",
            "YouTube Music",
            "汽水音乐",
        ] {
            assert!(
                !is_ignored_video_content(app, short_us),
                "expected music app '{app}' not to be ignored (short)"
            );
            assert!(
                !is_ignored_video_content(app, long_us),
                "expected music app '{app}' not to be ignored (long)"
            );
        }

        // Unknown non-music apps are ignored only when duration exceeds 20 minutes.
        assert!(!is_ignored_video_content("Podcasts", short_us));
        assert!(!is_ignored_video_content(
            "Podcasts",
            LONG_NON_MUSIC_DURATION_US
        ));
        assert!(is_ignored_video_content(
            "Podcasts",
            LONG_NON_MUSIC_DURATION_US + 1
        ));
        assert!(is_ignored_video_content("UnknownVideoApp", long_us));

        // Empty player name is not treated as an ignored long video.
        assert!(!is_ignored_video_content("", long_us));
    }

    #[test]
    fn test_video_app_transition_hides_and_resumes_cleanly() {
        let t0 = Instant::now();
        let mut st = MediaState::default();
        assert!(st.ignore_video_apps);

        // Playing a real song in Apple Music.
        st.apply_attribute_at(
            EntityId::Player as u8,
            PlayerAttribute::Name as u8,
            "Music",
            t0,
        );
        st.apply_attribute_at(
            EntityId::Track as u8,
            TrackAttribute::Title as u8,
            "Bohemian Rhapsody",
            t0,
        );
        st.apply_attribute_at(
            EntityId::Track as u8,
            TrackAttribute::Artist as u8,
            "Queen",
            t0,
        );
        st.apply_attribute_at(
            EntityId::Player as u8,
            PlayerAttribute::PlaybackInfo as u8,
            "1,1.0,12.0",
            t0,
        );
        assert!(!st.is_content_ignored());
        assert_eq!(st.effective_playback_status(), MprisPlaybackStatus::Playing);

        // Switch to Bilibili on iPhone -> transitions into ignored state and emits both signals.
        let ch_enter = st.apply_attribute_at(
            EntityId::Player as u8,
            PlayerAttribute::Name as u8,
            "Bilibili",
            t0 + Duration::from_secs(1),
        );
        assert!(st.is_content_ignored());
        assert_eq!(st.effective_playback_status(), MprisPlaybackStatus::Stopped);
        assert!(ch_enter.playback_status_changed);
        assert!(ch_enter.metadata_changed);

        // Updates while staying in Bilibili keep raw state updated but suppress MPRIS churn.
        let ch_mid = st.apply_attribute_at(
            EntityId::Track as u8,
            TrackAttribute::Title as u8,
            "Some Bilibili Video",
            t0 + Duration::from_secs(2),
        );
        assert!(!ch_mid.any());
        assert_eq!(st.title, "Some Bilibili Video");

        // Switch back to Music -> transitions out of ignored state and resumes immediately.
        st.apply_attribute_at(
            EntityId::Track as u8,
            TrackAttribute::Title as u8,
            "Killer Queen",
            t0 + Duration::from_secs(3),
        );
        let ch_exit = st.apply_attribute_at(
            EntityId::Player as u8,
            PlayerAttribute::Name as u8,
            "Music",
            t0 + Duration::from_secs(3),
        );
        assert!(!st.is_content_ignored());
        assert_eq!(st.effective_playback_status(), MprisPlaybackStatus::Playing);
        assert_eq!(st.title, "Killer Queen");
        assert!(ch_exit.playback_status_changed);
        assert!(ch_exit.metadata_changed);
    }

    #[test]
    fn test_all_apps_disables_video_filtering() {
        let t0 = Instant::now();
        let mut st = MediaState::with_ignore_video_apps(false);
        st.apply_attribute_at(
            EntityId::Player as u8,
            PlayerAttribute::Name as u8,
            "Bilibili",
            t0,
        );
        st.apply_attribute_at(
            EntityId::Player as u8,
            PlayerAttribute::PlaybackInfo as u8,
            "1,1.0,5.0",
            t0,
        );
        assert!(!st.is_content_ignored());
        assert_eq!(st.effective_playback_status(), MprisPlaybackStatus::Playing);
    }

    #[test]
    fn test_mark_disconnected_clears_metadata_and_status() {
        let t0 = Instant::now();
        let mut st = MediaState {
            connected_device: Some("iPhone".to_string()),
            connected_address: Some("AA:BB:CC:DD:EE:FF".to_string()),
            ..Default::default()
        };
        st.apply_attribute_at(
            EntityId::Track as u8,
            TrackAttribute::Title as u8,
            "Track A",
            t0,
        );
        st.apply_attribute_at(
            EntityId::Track as u8,
            TrackAttribute::Artist as u8,
            "Artist A",
            t0,
        );
        st.apply_attribute_at(
            EntityId::Track as u8,
            TrackAttribute::Album as u8,
            "Album A",
            t0,
        );
        st.apply_attribute_at(
            EntityId::Track as u8,
            TrackAttribute::Duration as u8,
            "210.0",
            t0,
        );
        st.apply_attribute_at(
            EntityId::Player as u8,
            PlayerAttribute::PlaybackInfo as u8,
            "1,1.0,30.0",
            t0,
        );

        let ch = st.mark_disconnected();
        assert!(ch.metadata_changed);
        assert!(ch.playback_status_changed);
        assert!(st.connected_device.is_none());
        assert!(st.connected_address.is_none());
        assert!(st.title.is_empty());
        assert!(st.artist.is_empty());
        assert!(st.album.is_empty());
        assert_eq!(st.duration_us, 0);
        assert_eq!(st.anchor_position_us, 0);
        assert_eq!(st.playback_status, MprisPlaybackStatus::Stopped);

        // Calling mark_disconnected again when already empty/stopped produces no change.
        let ch_again = st.mark_disconnected();
        assert!(!ch_again.any());
    }

    #[test]
    fn test_filtered_reason() {
        let mut st = MediaState {
            player_name: "Music".to_string(),
            duration_us: 45 * 60 * 1_000_000,
            ..Default::default()
        };
        assert_eq!(st.filtered_reason(), "");

        st.player_name = "Bilibili".to_string();
        st.duration_us = 3 * 60 * 1_000_000;
        assert_eq!(st.filtered_reason(), "Video app filtered: Bilibili");

        st.player_name = "Podcasts".to_string();
        st.duration_us = LONG_NON_MUSIC_DURATION_US;
        assert_eq!(st.filtered_reason(), "");

        st.duration_us = LONG_NON_MUSIC_DURATION_US + 1;
        assert_eq!(
            st.filtered_reason(),
            "Long non-music content (>20m) filtered"
        );

        // Disabling video filtering clears the reason.
        st.ignore_video_apps = false;
        assert_eq!(st.filtered_reason(), "");
        st.player_name = "YouTube".to_string();
        assert_eq!(st.filtered_reason(), "");
    }

    #[test]
    fn test_last_event_age_secs() {
        let t0 = Instant::now();
        let mut st = MediaState::default();
        assert_eq!(st.last_event_age_secs(), -1);
        assert_eq!(st.last_event_age_secs_at(t0), -1);

        st.last_ams_event = Some(t0);
        assert_eq!(st.last_event_age_secs_at(t0), 0);
        assert_eq!(st.last_event_age_secs_at(t0 + Duration::from_secs(42)), 42);
    }
}
