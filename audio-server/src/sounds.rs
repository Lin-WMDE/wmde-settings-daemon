// SPDX-License-Identifier: GPL-3.0-only

//! WMDE: sounds of system events, looked up in the sound theme and played through
//! `pw-play`, so that every program asking for one gets the same switches and volume.

use cosmic_config::{Config as CosmicConfig, ConfigGet};
use cosmic_settings_audio_core::{
    ALERT_VOLUME_DEFAULT, ALERT_VOLUME_KEY, AUDIO_CONFIG, AUDIO_CONFIG_VERSION, Error, EventSound,
    SOUND_THEME, SoundEvent,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tokio::process::Command;
use tokio::sync::{Mutex, oneshot};

/// Output profile of the theme directories, per the freedesktop sound theme spec.
const PROFILE: &str = "stereo";
/// Extensions tried for a sound name, in this order.
const EXTENSIONS: &[&str] = &["oga", "ogg", "wav"];
/// The theme every theme falls back to, per the spec.
const FALLBACK_THEME: &str = "freedesktop";
/// Sounds of the theme that test speakers rather than mark an event.
const TEST_SOUNDS: &[&str] = &["audio-channel-", "audio-test-signal"];

/// Plays event sounds. One sound at a time per event: a new one cuts the previous one
/// off, so that a held volume key does not stack clicks.
#[derive(Default)]
pub struct Player {
    /// The cut-off of the sound playing per event; `None` is the preview from Settings.
    /// Dropping one stops its `pw-play`.
    playing: Mutex<HashMap<Option<SoundEvent>, oneshot::Sender<()>>>,
}

impl Player {
    /// The sound of `event`, or `sound` in its place, when the event is switched on.
    pub async fn play_event(&self, event: SoundEvent, sound: Option<String>) -> Result<(), Error> {
        let config = event_sound(event);
        if !config.enabled {
            return Ok(());
        }

        self.play(Some(event), &sound.unwrap_or(config.sound)).await
    }

    /// `sound` regardless of the event switches, for listening to it in Settings.
    pub async fn preview(&self, sound: &str) -> Result<(), Error> {
        self.play(None, sound).await
    }

    async fn play(&self, slot: Option<SoundEvent>, sound: &str) -> Result<(), Error> {
        let file = resolve(sound, &sound_dirs()).ok_or_else(|| Error::SoundNotFound {
            sound: sound.to_owned(),
        })?;

        let mut child = Command::new("pw-play")
            .arg("--media-role")
            .arg("Event")
            .arg("--volume")
            .arg(format!("{:.4}", stream_volume(alert_volume())))
            .arg("-P")
            .arg(format!(
                "{{ media.name = \"{}\", application.name = \"WMDE\" }}",
                sound_label(sound)
            ))
            .arg(&file)
            .kill_on_drop(true)
            .spawn()
            .map_err(|why| Error::IO {
                code: why.raw_os_error(),
                why: format!("pw-play: {why}"),
            })?;

        // The task owns the child and waits for it, so a finished `pw-play` is reaped
        // right away instead of staying a zombie until the next sound.
        let (cut_off, cut) = oneshot::channel::<()>();
        tokio::spawn(async move {
            tokio::select! {
                _ = child.wait() => {}
                _ = cut => {
                    let _ = child.kill().await;
                }
            }
        });

        // Replacing the previous cut-off of the slot drops it, which stops that sound.
        self.playing.lock().await.insert(slot, cut_off);
        Ok(())
    }
}

/// Names of the sounds of the sound theme and the themes it inherits, sorted.
pub fn names() -> Vec<String> {
    theme_sounds(SOUND_THEME, &sound_dirs())
}

/// The event's switch and sound from the audio config, or their defaults.
fn event_sound(event: SoundEvent) -> EventSound {
    CosmicConfig::new(AUDIO_CONFIG, AUDIO_CONFIG_VERSION)
        .ok()
        .and_then(|config| config.get::<EventSound>(event.config_key()).ok())
        .unwrap_or_else(|| event.default_sound())
}

/// The volume of event sounds in percent of the output volume.
fn alert_volume() -> u32 {
    CosmicConfig::new(AUDIO_CONFIG, AUDIO_CONFIG_VERSION)
        .ok()
        .and_then(|config| config.get::<u32>(ALERT_VOLUME_KEY).ok())
        .unwrap_or(ALERT_VOLUME_DEFAULT)
        .min(100)
}

/// A percentage on the cubic scale every volume of the stack uses, as a linear factor.
fn stream_volume(percent: u32) -> f32 {
    (percent as f32 / 100.0).powi(3)
}

/// A short name for the stream: the sound name, or the file name of a path. Quotes and
/// braces would end the properties string early, so they are dropped.
fn sound_label(sound: &str) -> String {
    Path::new(sound)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(sound)
        .chars()
        .filter(|c| !matches!(c, '"' | '{' | '}' | '\\'))
        .collect()
}

/// `sounds` directories in lookup order: the user's data directory, then the system ones.
fn sound_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = dirs::data_dir() {
        dirs.push(home.join("sounds"));
    }
    let system = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_owned());
    dirs.extend(std::env::split_paths(&system).map(|dir| dir.join("sounds")));
    dirs
}

/// A file for `sound`: an absolute path as it is, a name looked up in the sound theme.
pub fn resolve(sound: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    let path = Path::new(sound);
    if path.is_absolute() {
        return path.is_file().then(|| path.to_path_buf());
    }
    lookup(sound, SOUND_THEME, dirs)
}

/// The freedesktop sound theme lookup: the name, then the name with its last `-part`
/// dropped, and so on; each in the theme, the themes it inherits and `freedesktop`.
/// A `<name>.disabled` file switches the sound off in that theme.
pub fn lookup(name: &str, theme: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    let themes = theme_chain(theme, dirs);
    let mut name = name;
    loop {
        for theme in &themes {
            for dir in dirs {
                let base = dir.join(theme).join(PROFILE);
                if base.join(format!("{name}.disabled")).exists() {
                    return None;
                }
                for ext in EXTENSIONS {
                    let file = base.join(format!("{name}.{ext}"));
                    if file.is_file() {
                        return Some(file);
                    }
                }
            }
        }
        name = name.rsplit_once('-')?.0;
    }
}

/// Every sound name of `theme` and its chain, without the speaker test sounds and the
/// names a `.disabled` file switches off; sorted, each once.
pub fn theme_sounds(theme: &str, dirs: &[PathBuf]) -> Vec<String> {
    let mut names = std::collections::BTreeSet::new();
    for theme in theme_chain(theme, dirs) {
        for dir in dirs {
            let Ok(entries) = std::fs::read_dir(dir.join(&theme).join(PROFILE)) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let (Some(stem), Some(ext)) = (
                    path.file_stem().and_then(|stem| stem.to_str()),
                    path.extension().and_then(|ext| ext.to_str()),
                ) else {
                    continue;
                };
                if EXTENSIONS.contains(&ext)
                    && !TEST_SOUNDS.iter().any(|prefix| stem.starts_with(prefix))
                {
                    names.insert(stem.to_owned());
                }
            }
        }
    }
    names
        .into_iter()
        .filter(|name| lookup(name, theme, dirs).is_some())
        .collect()
}

/// `theme`, then what it inherits, depth first, then `freedesktop`; each once.
fn theme_chain(theme: &str, dirs: &[PathBuf]) -> Vec<String> {
    let mut chain = Vec::new();
    let mut pending = vec![theme.to_owned()];
    while let Some(theme) = pending.pop() {
        if chain.contains(&theme) {
            continue;
        }
        let inherits = inherits(&theme, dirs);
        chain.push(theme);
        // Reversed, so that the first parent listed is looked at first.
        pending.extend(inherits.into_iter().rev());
    }
    if !chain.iter().any(|theme| theme == FALLBACK_THEME) {
        chain.push(FALLBACK_THEME.to_owned());
    }
    chain
}

/// The `Inherits` list of the first `index.theme` of `theme` found in `dirs`.
fn inherits(theme: &str, dirs: &[PathBuf]) -> Vec<String> {
    dirs.iter()
        .find_map(|dir| std::fs::read_to_string(dir.join(theme).join("index.theme")).ok())
        .and_then(|index| {
            index.lines().find_map(|line| {
                line.strip_prefix("Inherits=").map(|list| {
                    list.split(',')
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned)
                        .collect()
                })
            })
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A fresh directory under the system temp dir, removed when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "wmde-sounds-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn file(&self, path: &str) -> PathBuf {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, b"").unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_name_is_found_in_the_theme_with_the_first_extension() {
        let root = TempDir::new("ext");
        let wav = root.file("freedesktop/stereo/bell.wav");
        let oga = root.file("freedesktop/stereo/bell.oga");
        let dirs = vec![root.0.clone()];
        assert_eq!(lookup("bell", "freedesktop", &dirs), Some(oga));
        fs::remove_file(root.0.join("freedesktop/stereo/bell.oga")).unwrap();
        assert_eq!(lookup("bell", "freedesktop", &dirs), Some(wav));
    }

    #[test]
    fn a_name_falls_back_by_dropping_its_last_part() {
        let root = TempDir::new("dash");
        let file = root.file("freedesktop/stereo/message.oga");
        let dirs = vec![root.0.clone()];
        assert_eq!(
            lookup("message-new-instant", "freedesktop", &dirs),
            Some(file)
        );
        assert_eq!(lookup("nothing-like-it", "freedesktop", &dirs), None);
    }

    #[test]
    fn a_user_directory_wins_over_a_system_one() {
        let user = TempDir::new("user");
        let system = TempDir::new("system");
        let mine = user.file("freedesktop/stereo/bell.oga");
        system.file("freedesktop/stereo/bell.oga");
        let dirs = vec![user.0.clone(), system.0.clone()];
        assert_eq!(lookup("bell", "freedesktop", &dirs), Some(mine));
    }

    #[test]
    fn a_theme_inherits_and_falls_back_to_freedesktop() {
        let root = TempDir::new("inherit");
        fs::create_dir_all(root.0.join("child")).unwrap();
        fs::write(
            root.0.join("child/index.theme"),
            "[Sound Theme]\nName=Child\nInherits=parent\n",
        )
        .unwrap();
        let from_parent = root.file("parent/stereo/bell.oga");
        let from_base = root.file("freedesktop/stereo/complete.oga");
        let dirs = vec![root.0.clone()];
        assert_eq!(lookup("bell", "child", &dirs), Some(from_parent));
        assert_eq!(lookup("complete", "child", &dirs), Some(from_base));
    }

    #[test]
    fn a_disabled_marker_switches_the_sound_off() {
        let root = TempDir::new("disabled");
        root.file("freedesktop/stereo/bell.oga");
        root.file("freedesktop/stereo/bell.disabled");
        assert_eq!(
            lookup("bell", "freedesktop", std::slice::from_ref(&root.0)),
            None
        );
    }

    #[test]
    fn an_absolute_path_is_taken_as_it_is() {
        let root = TempDir::new("abs");
        let file = root.file("own/ding.ogg");
        assert_eq!(resolve(file.to_str().unwrap(), &[]), Some(file.clone()));
        assert_eq!(
            resolve(root.0.join("own/none.ogg").to_str().unwrap(), &[]),
            None
        );
    }

    #[test]
    fn the_theme_lists_its_sounds_without_tests_and_disabled_ones() {
        let root = TempDir::new("names");
        root.file("freedesktop/stereo/bell.oga");
        root.file("freedesktop/stereo/complete.ogg");
        root.file("freedesktop/stereo/audio-channel-front-left.oga");
        root.file("freedesktop/stereo/audio-test-signal.oga");
        root.file("freedesktop/stereo/trash-empty.oga");
        root.file("freedesktop/stereo/trash-empty.disabled");
        root.file("freedesktop/stereo/index.theme");
        assert_eq!(
            theme_sounds("freedesktop", std::slice::from_ref(&root.0)),
            ["bell", "complete"]
        );
    }

    #[test]
    fn the_volume_follows_the_cubic_scale() {
        assert_eq!(stream_volume(100), 1.0);
        assert_eq!(stream_volume(0), 0.0);
        assert!((stream_volume(50) - 0.125).abs() < 1e-6);
    }

    #[test]
    fn the_stream_label_drops_what_would_break_the_properties() {
        assert_eq!(sound_label("message-new-instant"), "message-new-instant");
        assert_eq!(sound_label("/home/u/My \"ding\".ogg"), "My ding");
    }
}
