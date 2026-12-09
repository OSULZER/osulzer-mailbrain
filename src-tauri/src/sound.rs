//! The sound played when the spam filter moved mail: `sounds/spam.wav` (written by
//! `scripts/make-spam-sound.mjs`), embedded and played through `rodio` on a thread of its own.
//! Several moves close together play it once.

use std::io::Cursor;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const SPAM_WAV: &[u8] = include_bytes!("../sounds/spam.wav");

/// A call this soon after the last sound played is dropped.
const QUIET_FOR: Duration = Duration::from_secs(5);

static GATE: Mutex<Gate> = Mutex::new(Gate { last: None });

/// Lets a sound through unless the last one was let through less than [`QUIET_FOR`] ago.
#[derive(Debug, Default)]
struct Gate {
    last: Option<Instant>,
}

impl Gate {
    fn admit(&mut self, now: Instant) -> bool {
        if self
            .last
            .is_some_and(|t| now.saturating_duration_since(t) < QUIET_FOR)
        {
            return false;
        }
        self.last = Some(now);
        true
    }
}

/// Plays the spam sound unless it played within the last five seconds. Returns at once;
/// errors (no audio device) are ignored.
pub fn play_spam() {
    if !GATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .admit(Instant::now())
    {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("spam-sound".into())
        .spawn(|| {
            let _ = play(SPAM_WAV);
        });
}

/// Blocks until the sound has played.
fn play(wav: &'static [u8]) -> Result<(), Box<dyn std::error::Error>> {
    let mut sink = rodio::DeviceSinkBuilder::open_default_sink()?;
    sink.log_on_drop(false);
    let player = rodio::play(sink.mixer(), Cursor::new(wav))?;
    player.sleep_until_end();
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn a_second_call_within_five_seconds_is_dropped() {
        let t0 = Instant::now();
        let mut gate = Gate::default();
        assert!(gate.admit(t0));
        assert!(!gate.admit(t0 + Duration::from_millis(10)));
        assert!(!gate.admit(t0 + Duration::from_millis(4_999)));
        assert!(gate.admit(t0 + Duration::from_secs(5)));
        assert!(!gate.admit(t0 + Duration::from_secs(6)));
        assert!(gate.admit(t0 + Duration::from_secs(11)));
    }

    #[test]
    fn the_embedded_sound_is_a_wav_of_about_a_quarter_second() {
        use rodio::Source;
        let decoder = rodio::Decoder::new_wav(std::io::Cursor::new(SPAM_WAV)).unwrap();
        let length = decoder.total_duration().unwrap();
        assert!(
            length > Duration::from_millis(200) && length < Duration::from_millis(300),
            "{length:?}"
        );
    }
}
