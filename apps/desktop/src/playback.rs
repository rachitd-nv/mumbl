//! Mutes or lowers the speakers, or pauses media players, while a take
//! records, then puts back only what Mumbl changed. Uses `pactl`, like
//! microphone discovery, and MPRIS over `dbus-send`; without them nothing
//! changes.

use mumbl_core::RecordingPlayback;
use mumbl_platform::SinkState;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

/// A take must record this long first, so a quick tap never touches the speakers.
pub(crate) const QUIET_AFTER: Duration = Duration::from_millis(300);

/// What a take changed, to undo when it ends.
#[derive(Debug)]
pub(crate) enum Change {
    Sink(Quieted),
    /// MPRIS players Mumbl paused.
    Paused(Vec<String>),
}

/// The output before Mumbl changed it, and as it read right after.
#[derive(Debug)]
pub(crate) struct Quieted {
    before: SinkState,
    after: SinkState,
}

/// The state to set, or `None` when the output is already that quiet.
fn quieter(before: &SinkState, mode: RecordingPlayback) -> Option<SinkState> {
    let mut after = before.clone();
    match mode {
        RecordingPlayback::Unchanged | RecordingPlayback::Pause => return None,
        RecordingPlayback::Mute => after.muted = true,
        RecordingPlayback::Lower => after.volumes.iter_mut().for_each(|v| *v /= 5),
    }
    (after != *before).then_some(after)
}

/// Quiets the output or pauses players while `recording` holds.
pub(crate) fn quiet(mode: RecordingPlayback, recording: impl Fn() -> bool) -> Option<Change> {
    if !recording() {
        return None;
    }
    if mode == RecordingPlayback::Pause {
        let paused = pause_players(
            mumbl_platform::media_players(),
            recording,
            mumbl_platform::media_player_status,
            |p| mumbl_platform::set_media_player_playing(p, false),
        );
        return (!paused.is_empty()).then_some(Change::Paused(paused));
    }
    let before = mumbl_platform::default_sink_state()?;
    let planned = quieter(&before, mode)?;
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
    Some(Change::Sink(Quieted { before, after }))
}

/// Pauses each player that is playing right then, until the take stops
/// recording, and returns those Mumbl paused. A pause that timed out but
/// took effect still counts, so it is resumed.
fn pause_players(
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

/// Resumes each player Mumbl paused that is still paused, so one the user
/// stopped or started again during the take is left alone. One whose status
/// can't be read is resumed too: a status query can time out, and a player
/// that closed has lost its unique name, so `Play` reaches nothing.
fn resume_players(
    paused: &[String],
    status: impl Fn(&str) -> Option<String>,
    play: impl Fn(&str) -> bool,
) {
    for player in paused {
        if status(player).is_none_or(|s| s == "Paused") {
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
fn restoring(quieted: &Quieted, now: &SinkState) -> (Option<bool>, Option<Vec<u32>>) {
    let Quieted { before, after } = quieted;
    let mute = (after.muted != before.muted && now.muted == after.muted).then_some(before.muted);
    let volumes = (after.volumes != before.volumes && now.volumes == after.volumes)
        .then(|| before.volumes.clone());
    (mute, volumes)
}

/// Where a take's change waits to be undone. Quieting and restoring each
/// hold it throughout, so they never interleave.
pub(crate) type Slot = Arc<Mutex<Option<(u64, Change)>>>;

/// Undoes take `id`'s change, or any with `None`. Returns once it is undone.
pub(crate) fn restore_slot(slot: &Mutex<Option<(u64, Change)>>, id: Option<u64>) {
    let mut slot = crate::session::lock(slot);
    if slot
        .as_ref()
        .is_some_and(|(owner, _)| id.is_none_or(|id| id == *owner))
        && let Some((_, change)) = slot.take()
    {
        match change {
            Change::Sink(quieted) => restore(quieted),
            Change::Paused(players) => {
                resume_players(&players, mumbl_platform::media_player_status, |p| {
                    mumbl_platform::set_media_player_playing(p, true)
                })
            }
        }
    }
}

fn restore(quieted: Quieted) {
    // shortcut: an output unplugged mid-take is not restored and may come back
    // quiet; remember it per sink name if users hit that.
    let Some(now) = mumbl_platform::sink_state(quieted.after.name.clone()) else {
        return;
    };
    let (mute, volumes) = restoring(&quieted, &now);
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
        let quieted = || Quieted {
            before: sink(false, &[100]),
            after: sink(false, &[20]),
        };
        let slot = Slot::default();
        *slot.lock().unwrap() = Some((2, Change::Sink(quieted())));
        // A late restore from take 1 leaves take 2's change alone.
        restore_slot(&slot, Some(1));
        assert!(slot.lock().unwrap().is_some());
        *slot.lock().unwrap() = None;
        restore_slot(&slot, None);
        assert!(slot.lock().unwrap().is_none());
    }

    #[test]
    fn pauses_and_resumes_only_players_mumbl_paused() {
        use std::cell::RefCell;
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // "slow" timed out on Pause but did pause; "stuck" refused and kept
        // playing; "idle" was already paused by the user, so it is left alone.
        let paused_now = RefCell::new(Vec::<String>::new());
        let status = |p: &str| {
            Some(
                if p == "idle" || (p != "stuck" && paused_now.borrow().iter().any(|q| q == p)) {
                    "Paused"
                } else {
                    "Playing"
                }
                .into(),
            )
        };
        let pause = |p: &str| {
            paused_now.borrow_mut().push(p.to_owned());
            p == "music"
        };
        let paused = pause_players(
            names(&["music", "idle", "slow", "stuck"]),
            || true,
            status,
            pause,
        );
        assert_eq!(paused, names(&["music", "slow"]));
        assert!(!paused_now.borrow().contains(&"idle".to_owned()));

        // The take ended after the first player: nothing more is paused.
        let calls = RefCell::new(0);
        let paused = pause_players(
            names(&["music", "slow"]),
            || {
                *calls.borrow_mut() += 1;
                *calls.borrow() == 1
            },
            |_| Some("Playing".into()),
            |_| true,
        );
        assert_eq!(paused, names(&["music"]));

        // The take ended during the status read: that player is not paused.
        let ended = std::cell::Cell::new(false);
        let paused = pause_players(
            names(&["music"]),
            || !ended.get(),
            |_| {
                ended.set(true);
                Some("Playing".into())
            },
            |_| panic!("paused after the take ended"),
        );
        assert!(paused.is_empty());

        // The user pressed play on "slow" during the take; "gone" was closed
        // or didn't answer, so Play is tried and fails harmlessly if closed.
        let played = RefCell::new(Vec::new());
        resume_players(
            &names(&["music", "slow", "gone"]),
            |p| match p {
                "music" => Some("Paused".into()),
                "slow" => Some("Playing".into()),
                _ => None,
            },
            |p| {
                played.borrow_mut().push(p.to_owned());
                true
            },
        );
        assert_eq!(played.into_inner(), names(&["music", "gone"]));
    }

    #[test]
    #[ignore = "pauses and resumes the real MPRIS players that are playing"]
    fn pauses_and_resumes_real_media_players() {
        let playing = || {
            mumbl_platform::media_players()
                .into_iter()
                .filter(|p| mumbl_platform::media_player_status(p).as_deref() == Some("Playing"))
                .collect::<Vec<_>>()
        };
        let before = playing();
        assert!(!before.is_empty(), "start a media player first");
        let slot = Slot::default();
        *slot.lock().unwrap() = quiet(RecordingPlayback::Pause, || true).map(|c| (1, c));
        std::thread::sleep(Duration::from_millis(300));
        let during = playing();
        // Restore before asserting, so a failure never leaves players paused.
        restore_slot(&slot, Some(1));
        std::thread::sleep(Duration::from_millis(300));
        assert!(during.is_empty());
        assert_eq!(playing(), before);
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
        assert_eq!(quieter(&loud, RecordingPlayback::Unchanged), None);
        assert_eq!(
            quieter(&loud, RecordingPlayback::Mute),
            Some(sink(true, &[65536, 32768]))
        );
        assert_eq!(
            quieter(&loud, RecordingPlayback::Lower),
            Some(sink(false, &[13107, 6553]))
        );
        // Already muted or silent: nothing to change, so nothing to undo.
        assert_eq!(quieter(&sink(true, &[100]), RecordingPlayback::Mute), None);
        assert_eq!(
            quieter(&sink(false, &[0, 0]), RecordingPlayback::Lower),
            None
        );

        let muted = Quieted {
            before: loud.clone(),
            after: sink(true, &[65536, 32768]),
        };
        assert_eq!(
            restoring(&muted, &sink(true, &[65536, 32768])),
            (Some(false), None)
        );
        // The user unmuted during the take: leave it.
        assert_eq!(
            restoring(&muted, &sink(false, &[65536, 32768])),
            (None, None)
        );

        let lowered = Quieted {
            before: loud,
            after: sink(false, &[13107, 6554]),
        };
        assert_eq!(
            restoring(&lowered, &sink(false, &[13107, 6554])),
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
            restoring(&lowered, &sink(false, &[40000, 40000])),
            (None, None)
        );
        assert_eq!(
            restoring(&lowered, &sink(true, &[13107, 6554])),
            (None, Some(vec![65536, 32768]))
        );
    }

    #[test]
    #[ignore = "briefly lowers and mutes the real default output with pactl"]
    fn lowers_mutes_and_restores_the_real_default_output() {
        let start = mumbl_platform::default_sink_state().expect("pactl and a default output");
        for mode in [RecordingPlayback::Lower, RecordingPlayback::Mute] {
            let quieted = quiet(mode, || true);
            let during = mumbl_platform::sink_state(start.name.clone()).unwrap();
            if let Some(Change::Sink(quieted)) = quieted {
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
