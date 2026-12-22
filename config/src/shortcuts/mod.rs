// SPDX-License-Identifier: MPL-2.0

pub mod action;
pub use action::Action;

pub mod modifier;

pub use modifier::{Modifier, Modifiers, ModifiersDef};

mod binding;
pub use binding::{Binding, is_forbidden_unmodified_keysym};

pub mod sym;

use cosmic_config::cosmic_config_derive::CosmicConfigEntry;
use cosmic_config::{ConfigGet, CosmicConfigEntry};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use xkbcommon::xkb;

pub const ID: &str = "fun.wmde.Settings.Shortcuts";

pub type SystemActions = BTreeMap<action::System, String>;

/// Gets a cosmic-config [Config] context.
pub fn context() -> Result<cosmic_config::Config, cosmic_config::Error> {
    Config::context()
}

/// Get the current system shortcut configuration
///
/// Merges user-defined custom shortcuts to the system default config
pub fn shortcuts(context: &cosmic_config::Config) -> Shortcuts {
    // Load shortcuts defined by the system.
    let mut shortcuts = context.get::<Shortcuts>("defaults").unwrap_or_else(|why| {
        tracing::error!("shortcuts defaults config error: {why:?}");
        Shortcuts::default()
    });

    // Load custom shortcuts defined by the user.
    let custom_shortcuts = context.get::<Shortcuts>("custom").unwrap_or_else(|why| {
        tracing::error!("shortcuts custom config error: {why:?}");
        Shortcuts::default()
    });

    // Combine while overriding system shortcuts.
    shortcuts.0.extend(custom_shortcuts.0);
    shortcuts
}

/// Get a map of system actions and their configured commands
pub fn system_actions(context: &cosmic_config::Config) -> SystemActions {
    let mut config = SystemActions::default();

    // Get the system config first
    if let Ok(context) = cosmic_config::Config::system(ID, Config::VERSION) {
        match context.get::<SystemActionsImpl>("system_actions") {
            Ok(system_config) => config = system_config.0,
            Err(why) => {
                tracing::error!("failed to read system shortcuts config 'system_actions': {why:?}");
            }
        }
    }

    // Then override it with the user's config
    match context.get::<SystemActionsImpl>("system_actions") {
        Ok(user_config) => config.extend(user_config.0),
        Err(why) => {
            tracing::error!("failed to read local shortcuts config 'system_actions': {why:?}");
        }
    }

    config
}

/// cosmic-config configuration state for `fun.wmde.Settings.Shortcuts`
#[derive(Clone, Debug, Default, PartialEq, CosmicConfigEntry)]
#[version = 1]
pub struct Config {
    pub defaults: Shortcuts,
    pub custom: Shortcuts,
    pub system_actions: SystemActions,
}

impl Config {
    pub fn context() -> Result<cosmic_config::Config, cosmic_config::Error> {
        cosmic_config::Config::new(ID, Self::VERSION)
    }

    pub fn shortcuts(&self) -> impl Iterator<Item = (&Binding, &Action)> {
        self.custom.iter().chain(self.defaults.iter())
    }

    pub fn shortcut_for_action(&self, action: &Action) -> Option<String> {
        self.custom
            .shortcut_for_action(action)
            .or_else(|| self.defaults.shortcut_for_action(action))
    }
}

/// A map of defined key [Binding]s and their triggerable [Action]s
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(transparent)]
pub struct Shortcuts(pub HashMap<Binding, Action>);

struct ShortcutMapVisitor;

impl<'de> serde::de::Visitor<'de> for ShortcutMapVisitor {
    type Value = Shortcuts;

    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str("Shortcuts Map")
    }

    fn visit_map<M>(self, mut access: M) -> Result<Self::Value, M::Error>
    where
        M: serde::de::MapAccess<'de>,
    {
        let mut map = HashMap::with_capacity(access.size_hint().unwrap_or(0));

        while let Some((binding, action)) = access.next_entry::<Binding, &ron::value::RawValue>()? {
            match action.into_rust::<Action>() {
                Ok(val) => {
                    map.insert(binding, val);
                }
                Err(err) => {
                    tracing::warn!(
                        "Skipping over invalid Action ({}): {}",
                        action.get_ron(),
                        err
                    );
                    map.insert(binding, Action::Disable);
                }
            };
        }

        Ok(Shortcuts(map))
    }
}

impl<'de> Deserialize<'de> for Shortcuts {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::de::Deserializer<'de>,
    {
        deserializer.deserialize_map(ShortcutMapVisitor)
    }
}

impl Shortcuts {
    // pub fn default_shortcuts() -> Self {
    //     Shortcuts(HashMap::from([
    //         (Binding::new(Modifiers::new()))
    //     ]))
    // }

    pub fn insert_default_binding(
        &mut self,
        modifiers: Modifiers,
        keys: impl Iterator<Item = xkb::Keysym>,
        keycodes: impl Iterator<Item = xkb::Keycode>,
        action: Action,
    ) {
        if !self.0.values().any(|a| a == &action) {
            for key in keys {
                let pattern = Binding {
                    description: None,
                    modifiers: modifiers.clone(),
                    keycode: None,
                    key: Some(key),
                };
                self.0.entry(pattern).or_insert(action.clone());
            }
            for key in keycodes {
                let pattern = Binding {
                    description: None,
                    modifiers: modifiers.clone(),
                    keycode: Some(key.raw()),
                    key: None,
                };
                self.0.entry(pattern).or_insert(action.clone());
            }
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Binding, &Action)> {
        self.0.iter()
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&Binding, &mut Action)> {
        self.0.iter_mut()
    }

    pub fn shortcut_for_action(&self, action: &Action) -> Option<String> {
        self.shortcuts(action)
            .next()
            .map(|binding| binding.to_string())
    }

    /// The bindings of an action, the one to show first.
    // WMDE: the map has no order of its own, so equally preferred bindings go by their text;
    // otherwise menus and Settings differ from start to start.
    pub fn shortcuts<'a>(&'a self, action: &'a Action) -> impl Iterator<Item = &'a Binding> {
        let mut bindings: Vec<_> = self
            .0
            .iter()
            .filter(|(_, a)| *a == action)
            .map(|(b, _)| b)
            .collect();
        bindings.sort_by_cached_key(|binding| (preference(binding), binding.to_string()));
        bindings.into_iter()
    }
}

/// WMDE: how well a binding stands for its action in a menu, the least first: short bindings,
/// then arrow keys, then the rest, and fewer modifiers before more. Left and right go before up
/// and down, so that opposite actions bound to all four arrows show opposite ones.
fn preference(binding: &Binding) -> (u8, usize, bool) {
    let (group, vertical) = match binding.key {
        None => (0, false),
        Some(xkb::Keysym::Left | xkb::Keysym::Right) => (1, false),
        Some(xkb::Keysym::Up | xkb::Keysym::Down) => (1, true),
        Some(_) => (2, false),
    };
    let Modifiers {
        ctrl,
        alt,
        shift,
        logo,
    } = binding.modifiers;
    let modifiers = [ctrl, alt, shift, logo].into_iter().filter(|m| *m).count();
    (group, modifiers, vertical)
}

/// Whether a key is pressed or released.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Hash, Serialize)]
pub enum State {
    Pressed,
    Released,
}

pub struct SystemActionsImpl(SystemActions);

struct SystemActionsMapVisitor;

impl<'de> serde::de::Visitor<'de> for SystemActionsMapVisitor {
    type Value = SystemActionsImpl;

    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str("SystemActions Map")
    }

    fn visit_map<M>(self, mut access: M) -> Result<Self::Value, M::Error>
    where
        M: serde::de::MapAccess<'de>,
    {
        let mut map = BTreeMap::new();

        while let Some((action, command)) = access.next_entry::<&ron::value::RawValue, String>()? {
            match action.into_rust::<action::System>() {
                Ok(val) => {
                    map.insert(val, command);
                }
                Err(err) => {
                    tracing::warn!(
                        "Skipping over invalid SystemAction ({}): {}",
                        action.get_ron(),
                        err
                    );
                }
            };
        }

        Ok(SystemActionsImpl(map))
    }
}

impl<'de> Deserialize<'de> for SystemActionsImpl {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::de::Deserializer<'de>,
    {
        deserializer.deserialize_map(SystemActionsMapVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    /// What is chosen for an action with these bindings. Every map is hashed anew, so many of
    /// them show whether the order of a map takes part.
    fn chosen(bindings: &[&str]) -> String {
        let choose = || {
            let map = bindings
                .iter()
                .map(|binding| (Binding::from_str(binding).unwrap(), Action::Close));
            Shortcuts(map.collect())
                .shortcut_for_action(&Action::Close)
                .unwrap()
        };
        let first = choose();
        for _ in 0..100 {
            assert_eq!(choose(), first);
        }
        first
    }

    #[test]
    fn opposite_actions_show_opposite_arrows() {
        let previous = ["Super+Ctrl+Shift+Up", "Super+Ctrl+Shift+Left"];
        assert_eq!(chosen(&previous), "Super+Ctrl+Shift+Left");
        let next = ["Super+Ctrl+Shift+Down", "Super+Ctrl+Shift+Right"];
        assert_eq!(chosen(&next), "Super+Ctrl+Shift+Right");
    }

    #[test]
    fn every_binding_has_its_place() {
        let bindings = ["Super+K", "Super+Up", "Super+H", "Super+Left"];
        for _ in 0..100 {
            let map = bindings.map(|binding| (Binding::from_str(binding).unwrap(), Action::Close));
            let shortcuts = Shortcuts(map.into());
            let shown: Vec<_> = shortcuts
                .shortcuts(&Action::Close)
                .map(|binding| binding.to_string())
                .collect();
            assert_eq!(shown, ["Super+Left", "Super+Up", "Super+h", "Super+k"]);
        }
    }

    #[test]
    fn the_order_of_preference() {
        assert_eq!(chosen(&["Super+Left", "Super", "Super+A"]), "Super");
        assert_eq!(chosen(&["Super+A", "Super+Ctrl+Up"]), "Super+Ctrl+Up");
        assert_eq!(chosen(&["Super+Ctrl+Left", "Super+Up"]), "Super+Up");
        assert_eq!(chosen(&["Super+Ctrl+A", "Super+Q"]), "Super+q");
        assert_eq!(chosen(&["Super+Q", "Alt+F4", "Super+A"]), "Alt+F4");
        assert_eq!(
            Shortcuts::default().shortcut_for_action(&Action::Close),
            None
        );
    }
}
