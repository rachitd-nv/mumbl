//! Mutes or lowers the speakers, or pauses media players, while a take
//! records, then puts back only what Mumbl changed. Uses `pactl`, like
//! microphone discovery, and `dbus-send` for players; without them nothing
//! changes.

use mumbl_core::RecordingPlayback;
use mumbl_platform::SinkState;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

/// A take must record this long first, so a quick tap never touches the speakers.
pub(crate) const QUIET_AFTER: Duration = Duration::from_millis(300);

/// What Mumbl changed, so it can be undone.
#[derive(Debug)]
pub(crate) enum Quieted {
    /// The output before Mumbl changed it, and as it read right after.
    Output { before: SinkState, after: SinkState },
    /// The media players Mumbl paused.
    Paused(Vec<String>),
}

/// How the user asked for other sound to be quieted.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Quieting {
    pub mode: RecordingPlayback,
    /// Fraction of the volume Lower keeps.
    pub duck: f32,
    /// Checked by the caller before reading the volume, so a slow lookup
    /// can't leave a stale volume to restore.
    pub speakers_only: bool,
}

impl Quieting {
    pub(crate) fn from_config(config: &mumbl_core::UserConfig) -> Self {
        Self {
            mode: config.recording_playback,
            duck: config.recording_duck_volume,
            speakers_only: config.speakers_only,
        }
    }
}

/// The state to set, or `None` when the output is already that quiet.
fn quieter(before: &SinkState, mode: RecordingPlayback, duck: f32) -> Option<SinkState> {
    let mut after = before.clone();
    let duck = f64::from(duck.clamp(0., 1.));
    match mode {
        RecordingPlayback::Unchanged | RecordingPlayback::Pause => return None,
        RecordingPlayback::Mute => after.muted = true,
        RecordingPlayback::Lower => after
            .volumes
            .iter_mut()
            .for_each(|v| *v = (f64::from(*v) * duck) as u32),
    }
    (after != *before).then_some(after)
}

/// Quiets output `sink`, the default as the take started, or pauses players,
/// while `recording` holds. Pausing needs no output, so it works without `pactl`.
pub(crate) fn quiet(
    how: Quieting,
    sink: Option<String>,
    recording: impl Fn() -> bool,
) -> Option<Quieted> {
    if !recording() {
        return None;
    }
    if how.mode == RecordingPlayback::Pause {
        let paused = pause_playing(
            mumbl_platform::mpris_players(),
            recording,
            mumbl_platform::mpris_status,
            |player| mumbl_platform::mpris_call(player, "Pause"),
        );
        return (!paused.is_empty()).then_some(Quieted::Paused(paused));
    }
    let before = mumbl_platform::sink_state(sink?)?;
    let planned = quieter(&before, how.mode, how.duck)?;
    let applied = if planned.muted != before.muted {
        mumbl_platform::set_sink_mute(&before.name, true)
    } else {
        mumbl_platform::set_sink_volumes(&before.name, &planned.volumes)
    };
    // The server may round volumes, and a set can time out yet take effect,
    // so trust what it reports over what was asked.
    let now = mumbl_platform::sink_state(before.name.clone());
    let after = took_effect(
        &before,
        &planned,
        now.as_ref().or(applied.then_some(&planned)),
    )?;
    Some(Quieted::Output { before, after })
}

/// Pauses each player that is playing, until the take stops recording, and
/// returns those it paused. A pause that timed out still counts if the player
/// now reads as paused.
fn pause_playing(
    players: Vec<String>,
    recording: impl Fn() -> bool,
    status: impl Fn(&str) -> Option<String>,
    pause: impl Fn(&str) -> bool,
) -> Vec<String> {
    let mut paused = Vec::new();
    for player in players {
        let playing = status(&player).as_deref() == Some("Playing");
        // Checked after the status read, right before pausing: each D-Bus
        // call can take up to a second, and the take may end meanwhile.
        if !recording() {
            break;
        }
        if playing && (pause(&player) || status(&player).as_deref() == Some("Paused")) {
            paused.push(player);
        }
    }
    paused
}

/// Plays each player Mumbl paused that is still paused, so one the user
/// stopped, resumed or closed during the take is left alone. Each status is
/// read just before its play, so a player that resumed with another is skipped.
fn resume_paused(
    paused: &[String],
    status: impl Fn(&str) -> Option<String>,
    mut play: impl FnMut(&str),
) {
    for player in paused {
        if status(player).as_deref() == Some("Paused") {
            play(player);
        }
    }
}

/// `before` with only the part Mumbl changed taken from `now`, so a mixer
/// change the user makes meanwhile is never undone. `None` if it didn't change.
fn took_effect(
    before: &SinkState,
    planned: &SinkState,
    now: Option<&SinkState>,
) -> Option<SinkState> {
    let now = now?;
    let mut after = before.clone();
    if planned.muted != before.muted {
        after.muted = now.muted;
    } else {
        after.volumes = now.volumes.clone();
    }
    (after != *before).then_some(after)
}

/// What to put back: each part only while it still reads as Mumbl left it,
/// so a change the user made during the take is kept.
fn restoring(
    before: &SinkState,
    after: &SinkState,
    now: &SinkState,
) -> (Option<bool>, Option<Vec<u32>>) {
    let mute = (after.muted != before.muted && now.muted == after.muted).then_some(before.muted);
    let volumes = (after.volumes != before.volumes && now.volumes == after.volumes)
        .then(|| before.volumes.clone());
    (mute, volumes)
}

/// Where a take's change waits to be undone. Quieting and restoring each
/// hold it throughout, so they never interleave.
pub(crate) type Slot = Arc<Mutex<Option<(u64, Quieted)>>>;

/// Undoes take `id`'s change, or any with `None`. Returns once it is undone.
pub(crate) fn restore_slot(slot: &Mutex<Option<(u64, Quieted)>>, id: Option<u64>) {
    let mut slot = crate::session::lock(slot);
    if slot
        .as_ref()
        .is_some_and(|(owner, _)| id.is_none_or(|id| id == *owner))
        && let Some((_, quieted)) = slot.take()
    {
        restore(quieted);
    }
}

fn restore(quieted: Quieted) {
    let (before, after) = match quieted {
        Quieted::Output { before, after } => (before, after),
        Quieted::Paused(players) => {
            return resume_paused(&players, mumbl_platform::mpris_status, |player| {
                mumbl_platform::mpris_call(player, "Play");
            });
        }
    };
    // shortcut: an output unplugged mid-take is not restored and may come back
    // quiet; remember it per sink name if users hit that.
    let Some(now) = mumbl_platform::sink_state(after.name.clone()) else {
        return;
    };
    let (mute, volumes) = restoring(&before, &after, &now);
    if let Some(muted) = mute {
        mumbl_platform::set_sink_mute(&now.name, muted);
    }
    if let Some(volumes) = volumes {
        mumbl_platform::set_sink_volumes(&now.name, &volumes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restore_undoes_only_its_own_take() {
        let quieted = || Quieted::Output {
            before: sink(false, &[100]),
            after: sink(false, &[20]),
        };
        let slot = Slot::default();
        *slot.lock().unwrap() = Some((2, quieted()));
        // A late restore from take 1 leaves take 2's change alone.
        restore_slot(&slot, Some(1));
        assert!(slot.lock().unwrap().is_some());
        *slot.lock().unwrap() = None;
        restore_slot(&slot, None);
        assert!(slot.lock().unwrap().is_none());
    }

    #[test]
    fn pauses_only_playing_players_and_resumes_only_those_still_paused() {
        use std::{cell::RefCell, collections::HashMap};
        let status: RefCell<HashMap<String, &str>> = RefCell::new(
            [
                ("org.mpris.MediaPlayer2.spotify", "Playing"),
                ("org.mpris.MediaPlayer2.vlc", "Paused"),
                ("org.mpris.MediaPlayer2.firefox", "Playing"),
                ("org.mpris.MediaPlayer2.slow", "Playing"),
                ("org.mpris.MediaPlayer2.stuck", "Playing"),
            ]
            .map(|(p, s)| (p.to_owned(), s))
            .into(),
        );
        let read = |p: &str| status.borrow().get(p).map(|s| s.to_string());
        let names = [
            "org.mpris.MediaPlayer2.spotify",
            "org.mpris.MediaPlayer2.vlc",
            "org.mpris.MediaPlayer2.firefox",
            "org.mpris.MediaPlayer2.slow",
            "org.mpris.MediaPlayer2.stuck",
            "org.mpris.MediaPlayer2.gone",
        ]
        .map(String::from)
        .to_vec();
        let paused = pause_playing(
            names.clone(),
            || true,
            read,
            |p| {
                // "slow" times out but pauses; "stuck" times out and keeps playing.
                if p != "org.mpris.MediaPlayer2.stuck" {
                    status.borrow_mut().insert(p.to_owned(), "Paused");
                }
                !p.ends_with("slow") && !p.ends_with("stuck")
            },
        );
        assert_eq!(
            paused,
            [
                "org.mpris.MediaPlayer2.spotify",
                "org.mpris.MediaPlayer2.firefox",
                "org.mpris.MediaPlayer2.slow",
            ]
        );
        // During the take the user resumes Firefox themselves and closes "slow".
        status
            .borrow_mut()
            .insert("org.mpris.MediaPlayer2.firefox".into(), "Playing");
        status.borrow_mut().remove("org.mpris.MediaPlayer2.slow");
        let mut played = Vec::new();
        resume_paused(&paused, read, |p| played.push(p.to_owned()));
        // VLC was already paused, so Mumbl never touches it.
        assert_eq!(played, ["org.mpris.MediaPlayer2.spotify"]);

        // All playing; the take ends during the third status read, so the
        // third and later players are never paused.
        let reads = std::cell::Cell::new(0);
        let ended = pause_playing(
            names,
            || reads.get() < 3,
            |_| {
                reads.set(reads.get() + 1);
                Some("Playing".into())
            },
            |_| true,
        );
        assert_eq!(
            ended,
            [
                "org.mpris.MediaPlayer2.spotify",
                "org.mpris.MediaPlayer2.vlc"
            ]
        );
    }

    fn sink(muted: bool, volumes: &[u32]) -> SinkState {
        SinkState {
            name: "speakers".into(),
            muted,
            volumes: volumes.to_vec(),
        }
    }

    fn loud_copy() -> SinkState {
        sink(false, &[65536, 32768])
    }

    #[test]
    fn quiets_only_what_needs_it_and_restores_only_what_is_untouched() {
        let loud = sink(false, &[65536, 32768]);
        assert_eq!(quieter(&loud, RecordingPlayback::Unchanged, 0.2), None);
        assert_eq!(quieter(&loud, RecordingPlayback::Pause, 0.2), None);
        assert_eq!(
            quieter(&loud, RecordingPlayback::Mute, 0.2),
            Some(sink(true, &[65536, 32768]))
        );
        assert_eq!(
            quieter(&loud, RecordingPlayback::Lower, 0.2),
            Some(sink(false, &[13107, 6553]))
        );
        assert_eq!(
            quieter(&loud, RecordingPlayback::Lower, 0.5),
            Some(sink(false, &[32768, 16384]))
        );
        // A hand-edited level out of range stays between silent and unchanged.
        assert_eq!(
            quieter(&loud, RecordingPlayback::Lower, -1.),
            Some(sink(false, &[0, 0]))
        );
        assert_eq!(quieter(&loud, RecordingPlayback::Lower, 7.), None);
        // Already muted or silent: nothing to change, so nothing to undo.
        assert_eq!(
            quieter(&sink(true, &[100]), RecordingPlayback::Mute, 0.2),
            None
        );
        assert_eq!(
            quieter(&sink(false, &[0, 0]), RecordingPlayback::Lower, 0.2),
            None
        );

        let muted = (loud.clone(), sink(true, &[65536, 32768]));
        assert_eq!(
            restoring(&muted.0, &muted.1, &sink(true, &[65536, 32768])),
            (Some(false), None)
        );
        // The user unmuted during the take: leave it.
        assert_eq!(
            restoring(&muted.0, &muted.1, &sink(false, &[65536, 32768])),
            (None, None)
        );

        let lowered = (loud, sink(false, &[13107, 6554]));
        assert_eq!(
            restoring(&lowered.0, &lowered.1, &sink(false, &[13107, 6554])),
            (None, Some(vec![65536, 32768]))
        );
        // Mute mode: a volume change made while muting is the user's, not ours.
        let planned = sink(true, &[65536, 32768]);
        assert_eq!(
            took_effect(&loud_copy(), &planned, Some(&sink(true, &[30000, 30000]))),
            Some(sink(true, &[65536, 32768]))
        );
        // A set that timed out but took effect is still undone; one that
        // didn't take effect has nothing to undo.
        assert_eq!(
            took_effect(&loud_copy(), &planned, Some(&planned)),
            Some(planned.clone())
        );
        assert_eq!(
            took_effect(&loud_copy(), &planned, Some(&loud_copy())),
            None
        );
        assert_eq!(took_effect(&loud_copy(), &planned, None), None);

        // The user turned it up or muted meanwhile: their volume stays.
        assert_eq!(
            restoring(&lowered.0, &lowered.1, &sink(false, &[40000, 40000])),
            (None, None)
        );
        assert_eq!(
            restoring(&lowered.0, &lowered.1, &sink(true, &[13107, 6554])),
            (None, Some(vec![65536, 32768]))
        );
    }

    #[test]
    #[ignore = "briefly lowers and mutes the real default output with pactl"]
    fn lowers_mutes_and_restores_the_real_default_output() {
        let start = mumbl_platform::default_sink_state().expect("pactl and a default output");
        for mode in [RecordingPlayback::Lower, RecordingPlayback::Mute] {
            let quieted = quiet(
                Quieting {
                    mode,
                    duck: 0.2,
                    speakers_only: false,
                },
                Some(start.name.clone()),
                || true,
            );
            let during = mumbl_platform::sink_state(start.name.clone()).unwrap();
            if let Some(quieted) = quieted {
                assert_ne!(during, start);
                restore(quieted);
            }
            assert_eq!(
                mumbl_platform::sink_state(start.name.clone()).unwrap(),
                start
            );
        }
    }
}
