//! Mutes or lowers the speakers while a take records, then puts back only
//! what Mumbl changed. Uses `pactl`, like microphone discovery; without it
//! nothing changes.

use mumbl_core::RecordingPlayback;
use mumbl_platform::SinkState;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

/// A take must record this long first, so a quick tap never touches the speakers.
pub(crate) const QUIET_AFTER: Duration = Duration::from_millis(300);

/// The output before Mumbl changed it, and as it read right after.
#[derive(Debug)]
pub(crate) struct Quieted {
    before: SinkState,
    after: SinkState,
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
        RecordingPlayback::Unchanged => return None,
        RecordingPlayback::Mute => after.muted = true,
        RecordingPlayback::Lower => after
            .volumes
            .iter_mut()
            .for_each(|v| *v = (f64::from(*v) * duck) as u32),
    }
    (after != *before).then_some(after)
}

/// Quiets output `sink`, the default as the take started.
pub(crate) fn quiet(how: Quieting, sink: String) -> Option<Quieted> {
    let before = mumbl_platform::sink_state(sink)?;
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
    Some(Quieted { before, after })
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
        *slot.lock().unwrap() = Some((2, quieted()));
        // A late restore from take 1 leaves take 2's change alone.
        restore_slot(&slot, Some(1));
        assert!(slot.lock().unwrap().is_some());
        *slot.lock().unwrap() = None;
        restore_slot(&slot, None);
        assert!(slot.lock().unwrap().is_none());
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
            let quieted = quiet(
                Quieting {
                    mode,
                    duck: 0.2,
                    speakers_only: false,
                },
                start.name.clone(),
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
