//! Playback backend: picks afplay / paplay / aplay and runs them.

use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(not(target_os = "macos"))]
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use super::config::{is_default_volume, sanitize_volume};
use super::discovery::find_sound_file;

/// Upper bound on concurrent fire-and-forget playback threads so a burst of
/// state transitions or a wedged audio daemon cannot leak OS threads.
const MAX_CONCURRENT_PLAYBACKS: usize = 4;

/// Maximum time a single audio player process is allowed to run before being
/// terminated. Sound effects are short (<2s); 15s is generous while preventing
/// hung PulseAudio/ALSA/CoreAudio processes from living forever.
const PLAYBACK_TIMEOUT: Duration = Duration::from_secs(15);

static ACTIVE_PLAYBACKS: AtomicUsize = AtomicUsize::new(0);

struct PlaybackSlotGuard {
    counter: &'static AtomicUsize,
}

impl PlaybackSlotGuard {
    fn try_acquire(counter: &'static AtomicUsize, limit: usize) -> Option<Self> {
        counter
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                (current < limit).then_some(current + 1)
            })
            .ok()
            .map(|_| Self { counter })
    }
}

impl Drop for PlaybackSlotGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Debug, Clone, Copy)]
struct LinuxPlayers {
    has_paplay: bool,
    has_aplay: bool,
}

#[cfg(not(target_os = "macos"))]
fn linux_players() -> LinuxPlayers {
    static PLAYERS: OnceLock<LinuxPlayers> = OnceLock::new();
    *PLAYERS.get_or_init(|| LinuxPlayers {
        has_paplay: which::which("paplay").is_ok(),
        has_aplay: which::which("aplay").is_ok(),
    })
}

fn get_audio_command_for_platform(
    path: &str,
    volume: f64,
    is_macos: bool,
    linux: LinuxPlayers,
) -> Result<(String, Vec<String>), std::io::Error> {
    let volume = sanitize_volume(volume);

    if is_macos {
        Ok((
            "afplay".to_string(),
            vec!["-v".to_string(), format!("{:.4}", volume), path.to_string()],
        ))
    } else {
        let ext = std::path::Path::new(path)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("wav");
        let pa_volume = ((volume * 65536.0).round() as u32).to_string();

        if ext.eq_ignore_ascii_case("ogg") {
            if linux.has_paplay {
                Ok((
                    "paplay".to_string(),
                    vec![format!("--volume={}", pa_volume), path.to_string()],
                ))
            } else if linux.has_aplay {
                tracing::warn!(target: "sound.playback", "paplay not found, using aplay (may not support .ogg files)");
                warn_aplay_volume_once(volume);
                Ok(("aplay".to_string(), vec![path.to_string()]))
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "No audio player found. Install alsa-utils (aplay) or pulseaudio-utils (paplay)",
                ))
            }
        } else if linux.has_aplay {
            warn_aplay_volume_once(volume);
            Ok(("aplay".to_string(), vec![path.to_string()]))
        } else if linux.has_paplay {
            Ok((
                "paplay".to_string(),
                vec![format!("--volume={}", pa_volume), path.to_string()],
            ))
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "No audio player found. Install alsa-utils (aplay) or pulseaudio-utils (paplay)",
            ))
        }
    }
}

/// Get the platform-specific audio command for playing a sound file
fn get_audio_command(path: &str, volume: f64) -> Result<(String, Vec<String>), std::io::Error> {
    #[cfg(target_os = "macos")]
    {
        get_audio_command_for_platform(
            path,
            volume,
            true,
            LinuxPlayers {
                has_paplay: false,
                has_aplay: false,
            },
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        get_audio_command_for_platform(path, volume, false, linux_players())
    }
}

/// aplay has no volume flag, so the configured volume is ignored when it's
/// the backend. Warn the user once per process so the "slider does nothing"
/// case isn't silent.
fn warn_aplay_volume_once(volume: f64) {
    use std::sync::atomic::AtomicBool;
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !is_default_volume(&volume) && !WARNED.swap(true, Ordering::Relaxed) {
        tracing::warn!(target: "sound.playback",
            "aplay does not support volume control; ignoring configured volume {:.1}. Install pulseaudio-utils (paplay) to enable volume.",
            volume
        );
    }
}

fn run_command_with_timeout(
    cmd: &str,
    args: &[String],
    timeout: Duration,
) -> Result<ExitStatus, std::io::Error> {
    let mut command = Command::new(cmd);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let mut child = command.spawn()?;
    let deadline = Instant::now() + timeout;
    let mut poll_interval = Duration::from_millis(10);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        let now = Instant::now();
        if now >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("Sound playback timed out after {}s", timeout.as_secs()),
            ));
        }
        std::thread::sleep(poll_interval.min(deadline.saturating_duration_since(now)));
        poll_interval = (poll_interval * 2).min(Duration::from_millis(100));
    }
}

fn spawn_playback_task<F>(task: F)
where
    F: FnOnce() + Send + 'static,
{
    let Some(guard) = PlaybackSlotGuard::try_acquire(&ACTIVE_PLAYBACKS, MAX_CONCURRENT_PLAYBACKS)
    else {
        tracing::debug!(
            target: "sound.playback",
            "Dropping sound playback: max concurrent playback limit ({}) reached",
            MAX_CONCURRENT_PLAYBACKS
        );
        return;
    };

    if let Err(e) = std::thread::Builder::new()
        .name("aoe-sound-play".to_string())
        .spawn(move || {
            let _guard = guard;
            task();
        })
    {
        tracing::debug!(target: "sound.playback", "Failed to spawn sound thread: {}", e);
    }
}

fn play_path_blocking(path: &std::path::Path, volume: f64) -> Result<(), std::io::Error> {
    let path_str = path.to_string_lossy();
    let (cmd, args) = get_audio_command(&path_str, volume)?;
    let status = run_command_with_timeout(&cmd, &args, PLAYBACK_TIMEOUT)?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "Sound playback failed with exit code: {:?}",
            status.code()
        )))
    }
}

/// Play a sound file by name (blocking version for testing)
pub fn play_sound_blocking(name: &str, volume: f64) -> Result<(), std::io::Error> {
    let Some(path) = find_sound_file(name) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("Sound file not found: {}", name),
        ));
    };

    play_path_blocking(&path, volume)
}

/// Play a sound file by name (fire-and-forget, non-blocking)
pub fn play_sound(name: &str, volume: f64) {
    let name = name.to_string();
    spawn_playback_task(move || {
        let Some(path) = find_sound_file(&name) else {
            tracing::debug!(target: "sound.playback", "Sound file not found: {}", name);
            return;
        };
        if let Err(e) = play_path_blocking(&path, volume) {
            tracing::debug!(target: "sound.playback", "Failed to play sound: {}", e);
        }
    });
}

/// Pick a random available sound and play it off the caller's thread so
/// transition hooks never do synchronous `read_dir` I/O on the TUI thread.
pub(super) fn play_random_sound(volume: f64) {
    spawn_playback_task(move || {
        let Some(name) = super::resolve_sound_name(None) else {
            return;
        };
        let Some(path) = find_sound_file(&name) else {
            tracing::debug!(target: "sound.playback", "Sound file not found: {}", name);
            return;
        };
        if let Err(e) = play_path_blocking(&path, volume) {
            tracing::debug!(target: "sound.playback", "Failed to play sound: {}", e);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_get_audio_command_macos_clamps_and_guards_non_finite_volume() {
        let none_linux = LinuxPlayers {
            has_paplay: false,
            has_aplay: false,
        };
        let (cmd, args) =
            get_audio_command_for_platform("/tmp/a.wav", f64::NAN, true, none_linux).unwrap();
        assert_eq!(cmd, "afplay");
        assert_eq!(args, vec!["-v", "1.0000", "/tmp/a.wav"]);

        let (_, args_inf) =
            get_audio_command_for_platform("/tmp/a.wav", f64::INFINITY, true, none_linux).unwrap();
        assert_eq!(args_inf, vec!["-v", "1.0000", "/tmp/a.wav"]);

        let (_, args_hi) =
            get_audio_command_for_platform("/tmp/a.wav", 99.0, true, none_linux).unwrap();
        assert_eq!(args_hi, vec!["-v", "1.5000", "/tmp/a.wav"]);

        let (_, args_lo) =
            get_audio_command_for_platform("/tmp/a.wav", -5.0, true, none_linux).unwrap();
        assert_eq!(args_lo, vec!["-v", "0.1000", "/tmp/a.wav"]);
    }

    #[test]
    fn test_get_audio_command_linux_selects_backend_and_clamps_volume() {
        let both = LinuxPlayers {
            has_paplay: true,
            has_aplay: true,
        };
        let (cmd, args) =
            get_audio_command_for_platform("/tmp/a.ogg", f64::NAN, false, both).unwrap();
        assert_eq!(cmd, "paplay");
        assert_eq!(args, vec!["--volume=65536", "/tmp/a.ogg"]);

        let (cmd, args) = get_audio_command_for_platform("/tmp/a.ogg", 99.0, false, both).unwrap();
        assert_eq!(cmd, "paplay");
        assert_eq!(args, vec!["--volume=98304", "/tmp/a.ogg"]);

        let (cmd, args) = get_audio_command_for_platform("/tmp/a.wav", 1.0, false, both).unwrap();
        assert_eq!(cmd, "aplay");
        assert_eq!(args, vec!["/tmp/a.wav"]);

        let paplay_only = LinuxPlayers {
            has_paplay: true,
            has_aplay: false,
        };
        let (cmd, args) =
            get_audio_command_for_platform("/tmp/a.wav", 0.5, false, paplay_only).unwrap();
        assert_eq!(cmd, "paplay");
        assert_eq!(args, vec!["--volume=32768", "/tmp/a.wav"]);

        let aplay_only = LinuxPlayers {
            has_paplay: false,
            has_aplay: true,
        };
        let (cmd, args) =
            get_audio_command_for_platform("/tmp/a.ogg", 1.0, false, aplay_only).unwrap();
        assert_eq!(cmd, "aplay");
        assert_eq!(args, vec!["/tmp/a.ogg"]);
    }

    #[test]
    fn test_get_audio_command_linux_missing_player_errors() {
        let none = LinuxPlayers {
            has_paplay: false,
            has_aplay: false,
        };
        let err = get_audio_command_for_platform("/tmp/a.wav", 1.0, false, none).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);

        let err = get_audio_command_for_platform("/tmp/a.ogg", 1.0, false, none).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn test_playback_slot_guard_enforces_limit_and_releases_on_drop() {
        static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);
        let g1 = PlaybackSlotGuard::try_acquire(&TEST_COUNTER, 2).expect("slot 1");
        let g2 = PlaybackSlotGuard::try_acquire(&TEST_COUNTER, 2).expect("slot 2");
        assert!(PlaybackSlotGuard::try_acquire(&TEST_COUNTER, 2).is_none());
        drop(g1);
        let g3 = PlaybackSlotGuard::try_acquire(&TEST_COUNTER, 2).expect("slot freed");
        drop(g2);
        drop(g3);
        assert_eq!(TEST_COUNTER.load(Ordering::Acquire), 0);
    }

    #[cfg(unix)]
    #[test]
    fn test_run_command_with_timeout_kills_hung_process() {
        let start = Instant::now();
        let err = run_command_with_timeout(
            "sh",
            &["-c".to_string(), "sleep 30".to_string()],
            Duration::from_millis(150),
        )
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn test_play_sound_blocking_missing_file_returns_not_found() {
        let err = play_sound_blocking("../nonexistent.wav", 1.0).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    }
}
