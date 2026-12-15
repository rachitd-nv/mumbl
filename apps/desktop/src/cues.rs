//! Short tones that confirm recording state without looking at the dash.
//! Played through `paplay`, from the same package as `parec`. A missing or
//! failing player is ignored: a cue never delays or fails a dictation.

use mumbl_core::SoundTheme;
use std::{
    io::Write,
    process::{Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};

const RATE: u32 = 48_000;
/// Start and stop can overlap on a quick tap; anything beyond that is dropped.
const MAX_PLAYING: usize = 2;
static PLAYING: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cue {
    Start,
    Stop,
    Cancel,
    Error,
}

/// (frequency in Hz, milliseconds); 0 Hz is a pause. Start tones are kept
/// short so most of each lands in the recorder's 150 ms meter warm-up.
fn notes(cue: Cue, theme: SoundTheme) -> &'static [(f32, u32)] {
    match (theme, cue) {
        (SoundTheme::Classic, Cue::Start) => &[(660., 35), (880., 45)],
        (SoundTheme::Classic, Cue::Stop) => &[(880., 60), (660., 80)],
        (SoundTheme::Classic, Cue::Cancel) => &[(520., 110)],
        (SoundTheme::Classic, Cue::Error) => &[(330., 90), (0., 40), (330., 90)],
        (SoundTheme::Soft, Cue::Start) => &[(440., 40), (587., 50)],
        (SoundTheme::Soft, Cue::Stop) => &[(587., 90), (440., 110)],
        (SoundTheme::Soft, Cue::Cancel) => &[(392., 140)],
        (SoundTheme::Soft, Cue::Error) => &[(262., 120), (0., 50), (262., 120)],
        (SoundTheme::Click, Cue::Start) => &[(2400., 12)],
        (SoundTheme::Click, Cue::Stop) => &[(1600., 12)],
        (SoundTheme::Click, Cue::Cancel) => &[(1600., 10), (0., 50), (1600., 10)],
        (SoundTheme::Click, Cue::Error) => &[(900., 14), (0., 50), (900., 14)],
    }
}

/// Mono signed 16-bit samples at 48 kHz, scaled by `volume` (0.0 to 1.0).
pub(crate) fn pcm(cue: Cue, theme: SoundTheme, volume: f32) -> Vec<i16> {
    let gain = volume.clamp(0., 1.)
        * if theme == SoundTheme::Soft {
            0.25
        } else {
            0.35
        };
    let mut samples = Vec::new();
    for &(frequency, ms) in notes(cue, theme) {
        let count = (RATE * ms / 1000) as usize;
        // Ramps avoid clicks at note edges; the Click theme is mostly ramp.
        let ramp = (count / 4).clamp(1, (RATE / 100) as usize);
        samples.extend((0..count).map(|i| {
            let envelope = (i.min(count - 1 - i) as f32 / ramp as f32).min(1.);
            let phase = std::f32::consts::TAU * frequency * i as f32 / RATE as f32;
            (phase.sin() * envelope * gain * f32::from(i16::MAX)) as i16
        }));
    }
    samples
}

/// Play a cue in the background, never blocking the caller.
pub(crate) fn play(cue: Cue, theme: SoundTheme, volume: f32) {
    if volume <= 0. {
        return;
    }
    if PLAYING.fetch_add(1, Ordering::SeqCst) >= MAX_PLAYING {
        PLAYING.fetch_sub(1, Ordering::SeqCst);
        return;
    }
    let spawned = thread::Builder::new()
        .name("mumbl-cue".into())
        .spawn(move || {
            let _ = play_with("paplay", &pcm(cue, theme, volume));
            PLAYING.fetch_sub(1, Ordering::SeqCst);
        });
    if spawned.is_err() {
        PLAYING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Feed raw PCM to `player`. A player stuck on a busy sound server, or one
/// that never reads its input, is killed at the deadline.
fn play_with(player: &str, samples: &[i16]) -> std::io::Result<bool> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut child = Command::new(player)
        .args(["--raw", "--format=s16le", "--channels=1"])
        .arg(format!("--rate={RATE}"))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    // A cue is larger than a pipe buffer, so write on a detached thread; killing
    // the player ends the write, and nothing here waits on it.
    if let Some(mut stdin) = child.stdin.take()
        && thread::Builder::new()
            .name("mumbl-cue-writer".into())
            .spawn(move || stdin.write_all(&bytes))
            .is_err()
    {
        let _ = child.kill();
        let _ = child.wait();
        return Ok(false);
    }
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status.success());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(false);
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_cue_is_short_audible_and_within_range() {
        for theme in SoundTheme::ALL {
            for cue in [Cue::Start, Cue::Stop, Cue::Cancel, Cue::Error] {
                let samples = pcm(cue, theme, 1.);
                assert!(!samples.is_empty(), "{theme:?} {cue:?}");
                // Under a third of a second, so it barely overlaps speech.
                assert!(samples.len() < RATE as usize / 3, "{theme:?} {cue:?}");
                let peak = samples.iter().map(|s| s.unsigned_abs()).max().unwrap();
                assert!(peak > 1000, "{theme:?} {cue:?} is inaudible");
                // Ramped edges: no click from a jump at the start or end.
                assert!(samples[0].unsigned_abs() < 100);
                assert!(samples.last().unwrap().unsigned_abs() < 2000);
            }
        }
    }

    #[test]
    fn volume_scales_and_zero_is_silent() {
        let loud = pcm(Cue::Start, SoundTheme::Classic, 1.);
        let half = pcm(Cue::Start, SoundTheme::Classic, 0.5);
        let peak = |s: &[i16]| u32::from(s.iter().map(|s| s.unsigned_abs()).max().unwrap());
        assert!(peak(&half) < peak(&loud) * 6 / 10);
        assert!(
            pcm(Cue::Start, SoundTheme::Classic, 0.)
                .iter()
                .all(|&s| s == 0)
        );
        // Out-of-range volumes from a hand-edited config are clamped.
        assert_eq!(
            pcm(Cue::Stop, SoundTheme::Soft, 7.),
            pcm(Cue::Stop, SoundTheme::Soft, 1.)
        );
        // Silent cues do not start a player at all.
        play(Cue::Start, SoundTheme::Classic, 0.);
        assert_eq!(PLAYING.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_missing_player_is_an_error_not_a_panic() {
        let samples = pcm(Cue::Error, SoundTheme::Click, 0.5);
        assert!(play_with("mumbl-no-such-player", &samples).is_err());
        // A player that exits without reading still finishes promptly.
        assert!(!play_with("false", &samples).unwrap());
    }

    #[test]
    fn a_player_that_never_reads_is_killed_at_the_deadline() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let player = dir.path().join("stuck-player");
        std::fs::write(&player, "#!/bin/sh\nexec sleep 30\n").unwrap();
        std::fs::set_permissions(&player, std::fs::Permissions::from_mode(0o700)).unwrap();
        // Larger than a pipe buffer, so the write itself would block forever.
        let samples = vec![0_i16; 200_000];
        let started = Instant::now();
        assert!(!play_with(player.to_str().unwrap(), &samples).unwrap());
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
