// SPDX-License-Identifier: GPL-3.0-only

//! WMDE: keeps the always-on VPN of the active network profile up.
//!
//! NetworkManager does not autoconnect VPN plugins. While some network is up and the profile's
//! plugin VPN is not, the keeper starts it, and starts it again after it drops, waiting longer
//! after each attempt that did not hold. A VPN its user took down stays down until the network
//! under it changes. WireGuard autoconnects by itself and is left alone, and so is a VPN that
//! cannot come up without its user.

use std::collections::{BTreeSet, HashMap};
use std::num::NonZeroUsize;
use std::time::Duration;

use cosmic_config::ConfigGet;
use futures::{FutureExt, StreamExt};
use serde::Deserialize;
use tokio::time::Instant;
use zbus::message::Type;
use zbus::{MatchRule, Message, MessageStream, ObjectPath, OwnedObjectPath, OwnedVariant};

const CONFIG_ID: &str = "fun.wmde.NetworkProfiles";

const NM: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const SETTINGS_PATH: &str = "/org/freedesktop/NetworkManager/Settings";
const SETTINGS: &str = "org.freedesktop.NetworkManager.Settings";
const SETTINGS_CONNECTION: &str = "org.freedesktop.NetworkManager.Settings.Connection";
const ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const OPENCONNECT: &str = "org.freedesktop.NetworkManager.openconnect";

const FIRST_WAIT: Duration = Duration::from_secs(5);
const LONGEST_WAIT: Duration = Duration::from_secs(60);
/// How often the keeper looks again without a signal.
const TICK: Duration = Duration::from_secs(15);
/// A burst of NetworkManager signals settles this long before the keeper looks.
const SETTLE: Duration = Duration::from_millis(500);

/// Connection types that carry no traffic of their own; the VPN rides on any other one,
/// Wi-Fi included.
const NOT_CARRIERS: [&str; 5] = ["vpn", "wireguard", "dummy", "loopback", "tun"];

const STATE_ACTIVATED: u32 = 2;
const STATE_DEACTIVATED: u32 = 4;
const REASON_USER_DISCONNECTED: u32 = 2;

/// The part of a network profile the keeper reads.
#[derive(Deserialize)]
struct Profile {
    id: String,
    #[serde(default)]
    vpn: Option<String>,
}

/// The uuid of the active profile's VPN.
fn profile_vpn() -> Option<String> {
    let config = cosmic_config::Config::new(CONFIG_ID, 1).ok()?;
    let active: String = config.get::<Option<String>>("active").ok().flatten()?;
    let list: Vec<Profile> = config.get("profiles").ok()?;
    list.into_iter().find(|profile| profile.id == active)?.vpn
}

/// OpenConnect always signs in; another plugin needs its user when a secret is agent-owned or
/// not saved. The settings page tells the user the same.
fn needs_user(service: &str, data: &HashMap<String, String>) -> bool {
    service == OPENCONNECT
        || data.iter().any(|(key, value)| {
            key.ends_with("-flags")
                && value
                    .trim()
                    .parse::<u32>()
                    .is_ok_and(|flags| flags & 3 != 0)
        })
}

pub async fn run() {
    loop {
        if let Err(why) = keep().await {
            log::error!("VPN keeper: {why}");
        }
        tokio::time::sleep(LONGEST_WAIT).await;
    }
}

async fn keep() -> zbus::Result<()> {
    let conn = zbus::Connection::system().await?;

    let rules = [
        MatchRule::builder()
            .msg_type(Type::Signal)
            .sender(NM)
            .path(NM_PATH)
            .interface(NM)
            .member("StateChanged")
            .build()?,
        MatchRule::builder()
            .msg_type(Type::Signal)
            .sender(NM)
            .path(NM_PATH)
            .interface(PROPERTIES)
            .member("PropertiesChanged")
            .build()?,
        MatchRule::builder()
            .msg_type(Type::Signal)
            .sender(NM)
            .interface(ACTIVE)
            .member("StateChanged")
            .build()?,
    ];
    let mut streams = Vec::with_capacity(rules.len());
    for rule in rules {
        streams.push(MessageStream::for_match_rule(rule, &conn, NonZeroUsize::new(64)).await?);
    }
    let mut signals = futures::stream::select_all(streams);

    let mut keeper = Keeper::new();
    loop {
        let wake = match keeper.step(&conn).await {
            Ok(wake) => wake,
            // NetworkManager restarting or not there.
            Err(why) => {
                log::warn!("VPN keeper: {why}");
                Instant::now() + LONGEST_WAIT
            }
        };

        tokio::select! {
            message = signals.next() => {
                let Some(message) = message else {
                    return Ok(());
                };
                if let Ok(message) = message {
                    keeper.signal(&message);
                }
                tokio::time::sleep(SETTLE).await;
                while let Some(Some(message)) = signals.next().now_or_never() {
                    if let Ok(message) = message {
                        keeper.signal(&message);
                    }
                }
            }
            () = tokio::time::sleep_until(wake) => {}
        }
    }
}

struct Keeper {
    /// The VPN's active connection, by uuid, as last seen up or coming up.
    seen: Option<(String, OwnedObjectPath)>,
    /// The VPN its user took down since the last look.
    user_down: Option<String>,
    /// A VPN its user took down, with the networks that were up then.
    held: Option<(String, BTreeSet<String>)>,
    wait: Duration,
    next: Instant,
}

impl Keeper {
    fn new() -> Self {
        Self {
            seen: None,
            user_down: None,
            held: None,
            wait: FIRST_WAIT,
            next: Instant::now(),
        }
    }

    fn signal(&mut self, message: &Message) {
        let header = message.header();
        if header
            .interface()
            .is_none_or(|interface| interface.as_str() != ACTIVE)
        {
            return;
        }
        let Some((uuid, path)) = self.seen.as_ref() else {
            return;
        };
        if header
            .path()
            .is_none_or(|from| from.as_str() != path.as_str())
        {
            return;
        }
        if let Ok((state, reason)) = message.body().deserialize::<(u32, u32)>()
            && state == STATE_DEACTIVATED
            && reason == REASON_USER_DISCONNECTED
        {
            self.user_down = Some(uuid.clone());
        }
    }

    /// Looks at the network once, starts the VPN if it is due, and says when to look again.
    async fn step(&mut self, conn: &zbus::Connection) -> zbus::Result<Instant> {
        let now = Instant::now();
        let Some(uuid) = profile_vpn() else {
            self.seen = None;
            self.held = None;
            return Ok(now + TICK);
        };

        let Some(path) = plugin_vpn(conn, &uuid).await? else {
            return Ok(now + TICK);
        };

        let active = active_connections(conn).await?;
        let carriers: BTreeSet<String> = active
            .iter()
            .filter(|conn| {
                conn.state == STATE_ACTIVATED && !NOT_CARRIERS.contains(&conn.kind.as_str())
            })
            .map(|conn| conn.uuid.clone())
            .collect();

        if let Some(vpn) = active.iter().find(|conn| conn.uuid == uuid) {
            self.seen = Some((uuid, vpn.path.clone()));
            self.held = None;
            if vpn.state == STATE_ACTIVATED {
                self.wait = FIRST_WAIT;
            }
            return Ok(now + TICK);
        }

        if self.user_down.take().as_ref() == Some(&uuid) {
            self.held = Some((uuid.clone(), carriers.clone()));
        }
        if let Some((held, under)) = self.held.as_ref() {
            if *held == uuid && *under == carriers {
                return Ok(now + TICK);
            }
            self.held = None;
        }

        if carriers.is_empty() {
            self.wait = FIRST_WAIT;
            self.next = now;
            return Ok(now + TICK);
        }
        if now < self.next {
            return Ok(self.next);
        }

        log::info!("VPN keeper: starting the network profile's VPN {uuid}");
        let root = ObjectPath::from_static_str_unchecked("/");
        if let Err(why) = conn
            .call_method(
                Some(NM),
                NM_PATH,
                Some(NM),
                "ActivateConnection",
                &(&path, &root, &root),
            )
            .await
        {
            log::warn!("VPN keeper: failed to start the VPN {uuid}: {why}");
        }
        self.next = now + self.wait;
        self.wait = (self.wait * 2).min(LONGEST_WAIT);
        Ok(self.next)
    }
}

/// The saved connection of a VPN plugin the keeper may start, by uuid.
async fn plugin_vpn(conn: &zbus::Connection, uuid: &str) -> zbus::Result<Option<OwnedObjectPath>> {
    let path: OwnedObjectPath = match conn
        .call_method(
            Some(NM),
            SETTINGS_PATH,
            Some(SETTINGS),
            "GetConnectionByUuid",
            &(uuid,),
        )
        .await
    {
        Ok(reply) => reply.body().deserialize()?,
        // The VPN was removed.
        Err(zbus::Error::MethodError(..)) => return Ok(None),
        Err(why) => return Err(why),
    };

    let settings: HashMap<String, HashMap<String, OwnedVariant>> = conn
        .call_method(
            Some(NM),
            &path,
            Some(SETTINGS_CONNECTION),
            "GetSettings",
            &(),
        )
        .await?
        .body()
        .deserialize()?;

    let text = |section: &str, key: &str| -> Option<String> {
        String::try_from(settings.get(section)?.get(key)?.try_clone().ok()?).ok()
    };
    if text("connection", "type").as_deref() != Some("vpn") {
        return Ok(None);
    }
    let service = text("vpn", "service-type").unwrap_or_default();
    let data: HashMap<String, String> = settings
        .get("vpn")
        .and_then(|vpn| vpn.get("data"))
        .and_then(|data| data.try_clone().ok())
        .and_then(|data| HashMap::try_from(data).ok())
        .unwrap_or_default();

    Ok((!needs_user(&service, &data)).then_some(path))
}

struct ActiveConnection {
    path: OwnedObjectPath,
    uuid: String,
    kind: String,
    state: u32,
}

async fn active_connections(conn: &zbus::Connection) -> zbus::Result<Vec<ActiveConnection>> {
    let paths: Vec<OwnedObjectPath> = property(conn, NM_PATH, NM, "ActiveConnections").await?;

    let mut list = Vec::with_capacity(paths.len());
    for path in paths {
        let read = async {
            Ok::<_, zbus::Error>(ActiveConnection {
                uuid: property(conn, path.as_str(), ACTIVE, "Uuid").await?,
                kind: property(conn, path.as_str(), ACTIVE, "Type").await?,
                state: property(conn, path.as_str(), ACTIVE, "State").await?,
                path: path.clone(),
            })
        };
        // A connection that went down meanwhile is gone from the list.
        if let Ok(active) = read.await {
            list.push(active);
        }
    }
    Ok(list)
}

async fn property<T>(
    conn: &zbus::Connection,
    path: &str,
    interface: &str,
    name: &str,
) -> zbus::Result<T>
where
    T: TryFrom<OwnedVariant>,
    zbus::Error: From<T::Error>,
{
    let value: OwnedVariant = conn
        .call_method(Some(NM), path, Some(PROPERTIES), "Get", &(interface, name))
        .await?
        .body()
        .deserialize()?;
    Ok(T::try_from(value)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vpns_that_need_their_user() {
        let data = |pairs: &[(&str, &str)]| -> HashMap<String, String> {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect()
        };
        let l2tp = "org.freedesktop.NetworkManager.l2tp";
        assert!(!needs_user(
            l2tp,
            &data(&[("password-flags", "0"), ("user-certpass-flags", "4")])
        ));
        assert!(needs_user(l2tp, &data(&[("password-flags", "1")])));
        assert!(needs_user(l2tp, &data(&[("password-flags", "2")])));
        assert!(needs_user(OPENCONNECT, &HashMap::new()));
    }

    #[test]
    fn a_profile_reads_without_the_fields_it_does_not_need() {
        let list: Vec<Profile> = ron::from_str(
            r#"[(id: "a", name: "Home", vpn: Some("u1"), vpn_only: true), (id: "b", name: "Work")]"#,
        )
        .unwrap();
        assert_eq!(list[0].vpn.as_deref(), Some("u1"));
        assert_eq!(list[1].id, "b");
        assert_eq!(list[1].vpn, None);
    }
}
