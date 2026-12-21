// Copyright 2026 System76 <info@system76.com>
// SPDX-License-Identifier: MPL-2.0

#[cfg(feature = "codec")]
pub mod codec;

pub use zlink;
use zlink::Connection;

pub use cosmic_settings_audio_core::*;
use std::os::fd::OwnedFd;
use std::path::PathBuf;

pub async fn connect() -> zlink::Result<Client> {
    zlink::tokio::unix::connect(socket_path())
        .await
        .map(|conn| Client { conn })
}

#[derive(Debug)]
pub struct Client {
    pub conn: Connection<zlink::tokio::unix::Stream>,
}

impl Client {
    #[cfg(feature = "codec")]
    pub async fn recv_events(
        &mut self,
    ) -> zlink::Result<
        Result<
            impl futures_util::Stream<Item = Result<Event, codec::Error>> + Sync + Send + 'static,
            Error,
        >,
    > {
        use futures_util::{StreamExt, future::Either};

        match self.conn.recv_events_v2().await {
            Ok((Ok(()), mut fds)) => Ok(Ok(Either::Left(tokio_util::codec::FramedRead::new(
                tokio::net::unix::pipe::Receiver::from_owned_fd(fds.swap_remove(0)).unwrap(),
                codec::EventDecoder,
            )))),
            Ok((Err(why), _)) => Ok(Err(why)),
            Err(_) => self
                .conn
                .recv_events()
                .await
                .map(|(result, mut fds)| match result {
                    Ok(()) => Ok(Either::Right(
                        tokio_util::codec::FramedRead::new(
                            tokio::net::unix::pipe::Receiver::from_owned_fd(fds.swap_remove(0))
                                .unwrap(),
                            codec::EventV1Decoder,
                        )
                        .map(|result| result.map(Event::from)),
                    )),
                    Err(why) => Err(why),
                }),
        }
    }
}

pub fn socket_path() -> PathBuf {
    dirs::runtime_dir()
        .expect("runtime dir required by varlink service")
        .join("fun.wmde.Settings")
}

#[zlink::proxy("fun.wmde.Settings.Audio")]
pub trait CosmicAudioProxy {
    /// Request to listen to audio events through the returned `OwnedFd`.
    #[zlink(return_fds)]
    async fn recv_events(&mut self) -> zlink::Result<(Result<(), Error>, Vec<OwnedFd>)>;

    /// Request to listen to v2 audio events through the returned `OwnedFd`.
    #[zlink(return_fds)]
    async fn recv_events_v2(&mut self) -> zlink::Result<(Result<(), Error>, Vec<OwnedFd>)>;

    async fn default_sink(&mut self) -> zlink::Result<Result<Node, Error>>;

    async fn default_source(&mut self) -> zlink::Result<Result<Node, Error>>;

    async fn sink_mute_toggle(&mut self) -> zlink::Result<Result<Mute, Error>>;

    async fn sink_volume_lower(&mut self, step: u32) -> zlink::Result<Result<Volume, Error>>;

    async fn sink_volume_raise(&mut self, step: u32) -> zlink::Result<Result<Volume, Error>>;

    async fn source_mute_toggle(&mut self) -> zlink::Result<Result<Mute, Error>>;

    async fn source_volume_lower(&mut self, step: u32) -> zlink::Result<Result<Volume, Error>>;

    async fn source_volume_raise(&mut self, step: u32) -> zlink::Result<Result<Volume, Error>>;

    async fn set_default(&mut self, node_id: u32, save: bool) -> zlink::Result<Result<(), Error>>;

    /// Select the headphone profile of a device, if available.
    async fn select_headphone_profile(
        &mut self,
        device_id: u32,
    ) -> zlink::Result<Result<(), Error>>;

    /// Select the headset profile of a device, if available.
    async fn select_headset_profile(&mut self, device_id: u32) -> zlink::Result<Result<(), Error>>;

    /// Change the active profile of an audio device; changing which routes are active.
    async fn set_profile(
        &mut self,
        device_id: u32,
        profile_index: u32,
        save: bool,
    ) -> zlink::Result<Result<(), Error>>;

    /// Change the active route of an audio device.
    async fn set_route(
        &mut self,
        device_id: u32,
        card_profile_device: u32,
        route_index: u32,
        save: bool,
    ) -> zlink::Result<Result<(), Error>>;

    /// Apply a volume to the default sink node.
    async fn set_sink_volume(&mut self, volume: u32) -> zlink::Result<Result<Volume, Error>>;

    /// Apply a volume to the default source node.
    async fn set_source_volume(&mut self, volume: u32) -> zlink::Result<Result<Volume, Error>>;

    /// Apply a mute state to a node by its ID.
    async fn set_node_mute(
        &mut self,
        node_id: u32,
        mute: bool,
    ) -> zlink::Result<Result<Mute, Error>>;

    /// Apply a volume to a node by its ID.
    async fn set_node_volume(
        &mut self,
        node_id: u32,
        volume: u32,
    ) -> zlink::Result<Result<Volume, Error>>;

    /// Set the balance of a node by its ID. 1.
    async fn set_node_volume_balance(
        &mut self,
        node_id: u32,
        balance: Option<f32>,
    ) -> zlink::Result<Result<Volume, Error>>;

    /// Move a playback stream to an audio sink.
    async fn set_playback_sink(
        &mut self,
        playback_id: u32,
        sink_id: u32,
    ) -> zlink::Result<Result<(), Error>>;

    /// WMDE: play the sound of a system event, or `sound` in its place (a name in the
    /// sound theme or an absolute path), unless the event is switched off.
    async fn play_event_sound(
        &mut self,
        event: SoundEvent,
        sound: Option<String>,
    ) -> zlink::Result<Result<(), Error>>;

    /// WMDE: play the input of this node name on the output of that node name, or on the
    /// default output; or stop. The choice is saved in [`LISTEN_KEY`].
    async fn set_listen(
        &mut self,
        source: String,
        enabled: bool,
        output: Option<String>,
    ) -> zlink::Result<Result<(), Error>>;

    /// WMDE: the sounds of the sound theme to choose an event sound from.
    async fn sound_names(&mut self) -> zlink::Result<Result<SoundNames, Error>>;

    /// WMDE: play a sound at the event sound volume, regardless of the event switches.
    async fn preview_sound(&mut self, sound: String) -> zlink::Result<Result<(), Error>>;
}
