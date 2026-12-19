//! Mutes or lowers the speakers while a take records, then puts back only
//! what Mumbl changed. Uses `pactl`, like microphone discovery; without it
//! nothing changes.

use mumbl_core::RecordingPlayback;
use mumbl_platform::SinkState;
use std::time::Duration;

/// A take must record this long first, so a quick tap never touches the speakers.
pub(crate) const QUIET_AFTER: Duration = Duration::from_millis(300);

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
        RecordingPlayback::Unchanged => return None,
        RecordingPlayback::Mute => after.muted = true,
        RecordingPlayback::Lower => after.volumes.iter_mut().for_each(|v| *v /= 5),
    }
    (after != *before).then_some(after)
}

pub(crate) fn quiet(mode: RecordingPlayback) -> Option<Quieted> {
    let before = mumbl_platform::default_sink_state()?;
    let planned = quieter(&before, mode)?;
    let applied = if planned.muted != before.muted {
        mumbl_platform::set_sink_mute(&before.name, true)
    } else {
        mumbl_platform::set_sink_volumes(&before.name, &planned.volumes)
    };
    // The server may round volumes, so compare later against what it reports.
    let after = mumbl_platform::sink_state(before.name.clone()).unwrap_or(planned);
    applied.then_some(Quieted { before, after })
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

pub(crate) fn restore(quieted: Quieted) {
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

    fn sink(muted: bool, volumes: &[u32]) -> SinkState {
        SinkState {
            name: "speakers".into(),
            muted,
            volumes: volumes.to_vec(),
        }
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
            let quieted = quiet(mode);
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
