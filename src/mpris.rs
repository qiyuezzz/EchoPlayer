//! 在会话总线上注册 MPRIS 服务，将桌面媒体命令转发给播放器并发布状态变化。

mod artwork;
mod metadata;

use std::{cell::RefCell, rc::Rc};

use adw::prelude::*;
use gtk::{gio, glib};

#[cfg(test)]
use artwork::cache_art_bytes_in_dir;
pub use artwork::{cache_art_bytes, cached_art_uri, normalize_art_url};
use metadata::{build_changed_properties, metadata_to_variant};
pub use metadata::{split_artists, track_object_path};

pub const OBJECT_PATH: &str = "/org/mpris/MediaPlayer2";
pub const BUS_NAME: &str = "org.mpris.MediaPlayer2.io.github.echoplayer.Desktop";
pub const ROOT_IFACE: &str = "org.mpris.MediaPlayer2";
pub const PLAYER_IFACE: &str = "org.mpris.MediaPlayer2.Player";
pub const PROPERTIES_IFACE: &str = "org.freedesktop.DBus.Properties";
pub const IDENTITY: &str = "EchoPlayer";
pub const DESKTOP_ENTRY: &str = "io.github.echoplayer.Desktop";

const MPRIS_XML: &str = r#"
<node>
  <interface name="org.mpris.MediaPlayer2">
    <method name="Raise"/>
    <method name="Quit"/>
    <property name="CanQuit" type="b" access="read"/>
    <property name="CanRaise" type="b" access="read"/>
    <property name="HasTrackList" type="b" access="read"/>
    <property name="Identity" type="s" access="read"/>
    <property name="DesktopEntry" type="s" access="read"/>
    <property name="SupportedUriSchemes" type="as" access="read"/>
    <property name="SupportedMimeTypes" type="as" access="read"/>
  </interface>
  <interface name="org.mpris.MediaPlayer2.Player">
    <method name="Next"/>
    <method name="Previous"/>
    <method name="Pause"/>
    <method name="PlayPause"/>
    <method name="Stop"/>
    <method name="Play"/>
    <method name="Seek">
      <arg direction="in" name="Offset" type="x"/>
    </method>
    <method name="SetPosition">
      <arg direction="in" name="TrackId" type="o"/>
      <arg direction="in" name="Position" type="x"/>
    </method>
    <method name="OpenUri">
      <arg direction="in" name="Uri" type="s"/>
    </method>
    <signal name="Seeked">
      <arg name="Position" type="x"/>
    </signal>
    <property name="PlaybackStatus" type="s" access="read"/>
    <property name="LoopStatus" type="s" access="readwrite"/>
    <property name="Rate" type="d" access="readwrite"/>
    <property name="Shuffle" type="b" access="readwrite"/>
    <property name="Metadata" type="a{sv}" access="read"/>
    <property name="Volume" type="d" access="readwrite"/>
    <property name="Position" type="x" access="read"/>
    <property name="MinimumRate" type="d" access="read"/>
    <property name="MaximumRate" type="d" access="read"/>
    <property name="CanGoNext" type="b" access="read"/>
    <property name="CanGoPrevious" type="b" access="read"/>
    <property name="CanPlay" type="b" access="read"/>
    <property name="CanPause" type="b" access="read"/>
    <property name="CanSeek" type="b" access="read"/>
    <property name="CanControl" type="b" access="read"/>
  </interface>
</node>
"#;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MprisMetadata {
    pub track_id: Option<String>,
    pub title: String,
    pub artists: Vec<String>,
    pub album: String,
    pub length_us: i64,
    pub art_url: Option<String>,
    pub lyrics: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MprisState {
    pub playback_status: &'static str,
    pub loop_status: &'static str,
    pub shuffle: bool,
    pub can_go_next: bool,
    pub can_go_previous: bool,
    pub can_play: bool,
    pub can_pause: bool,
    pub can_seek: bool,
    pub volume: f64,
    pub metadata: MprisMetadata,
}

impl Default for MprisState {
    fn default() -> Self {
        Self {
            playback_status: "Stopped",
            loop_status: "None",
            shuffle: false,
            can_go_next: false,
            can_go_previous: false,
            can_play: false,
            can_pause: false,
            can_seek: false,
            volume: 0.7,
            metadata: MprisMetadata::default(),
        }
    }
}

pub struct MprisCallbacks {
    pub position_us: Box<dyn Fn() -> i64>,
    pub raise: Box<dyn Fn()>,
    pub quit: Box<dyn Fn()>,
    pub next: Box<dyn Fn()>,
    pub previous: Box<dyn Fn()>,
    pub play: Box<dyn Fn()>,
    pub pause: Box<dyn Fn()>,
    pub play_pause: Box<dyn Fn()>,
    pub stop: Box<dyn Fn()>,
    pub seek: Box<dyn Fn(i64)>,
    pub set_position: Box<dyn Fn(String, i64)>,
    pub set_volume: Box<dyn Fn(f64)>,
    pub set_loop_status: Box<dyn Fn(String)>,
    pub set_shuffle: Box<dyn Fn(bool)>,
}

pub struct MprisService {
    connection: gio::DBusConnection,
    root_reg: Option<gio::RegistrationId>,
    player_reg: Option<gio::RegistrationId>,
    owner_id: Option<gio::OwnerId>,
    state: Rc<RefCell<MprisState>>,
}

impl MprisService {
    pub fn new(app: &adw::Application, callbacks: MprisCallbacks) -> Option<Self> {
        let connection = app
            .dbus_connection()
            .or_else(|| gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok())?;
        Self::register_on_connection(connection, BUS_NAME, callbacks)
    }

    pub fn register_on_connection(
        connection: gio::DBusConnection,
        bus_name: &str,
        callbacks: MprisCallbacks,
    ) -> Option<Self> {
        let node = gio::DBusNodeInfo::for_xml(MPRIS_XML).ok()?;
        let root_iface = node.lookup_interface(ROOT_IFACE)?;
        let player_iface = node.lookup_interface(PLAYER_IFACE)?;

        let callbacks = Rc::new(callbacks);
        let state = Rc::new(RefCell::new(MprisState::default()));

        let root_cb = callbacks.clone();
        let root_reg = connection
            .register_object(OBJECT_PATH, &root_iface)
            .method_call(move |_, _, _, _, method, _, invocation| match method {
                "Raise" => {
                    (root_cb.raise)();
                    invocation.return_value(None);
                }
                "Quit" => {
                    invocation.return_value(None);
                    let cb = root_cb.clone();
                    glib::idle_add_local_once(move || {
                        (cb.quit)();
                    });
                }
                _ => invocation.return_value(None),
            })
            .property(|_, _, _, _, prop| match prop {
                "CanQuit" | "CanRaise" => true.to_variant(),
                "HasTrackList" => false.to_variant(),
                "Identity" => IDENTITY.to_variant(),
                "DesktopEntry" => DESKTOP_ENTRY.to_variant(),
                "SupportedUriSchemes" | "SupportedMimeTypes" => Vec::<String>::new().to_variant(),
                _ => "".to_variant(),
            })
            .build()
            .ok()?;

        let player_call_cb = callbacks.clone();
        let player_get_cb = callbacks.clone();
        let player_get_state = state.clone();
        let player_set_cb = callbacks;

        let player_reg = match connection
            .register_object(OBJECT_PATH, &player_iface)
            .method_call(
                move |_, _, _, _, method, parameters, invocation| match method {
                    "Next" => {
                        (player_call_cb.next)();
                        invocation.return_value(None);
                    }
                    "Previous" => {
                        (player_call_cb.previous)();
                        invocation.return_value(None);
                    }
                    "Pause" => {
                        (player_call_cb.pause)();
                        invocation.return_value(None);
                    }
                    "PlayPause" => {
                        (player_call_cb.play_pause)();
                        invocation.return_value(None);
                    }
                    "Stop" => {
                        (player_call_cb.stop)();
                        invocation.return_value(None);
                    }
                    "Play" => {
                        (player_call_cb.play)();
                        invocation.return_value(None);
                    }
                    "Seek" => {
                        if parameters.n_children() >= 1
                            && let Some(offset) = parameters.child_value(0).get::<i64>()
                        {
                            (player_call_cb.seek)(offset);
                        }
                        invocation.return_value(None);
                    }
                    "SetPosition" => {
                        if parameters.n_children() == 2
                            && let (Some(path), Some(position)) = (
                                parameters.child_value(0).get::<glib::variant::ObjectPath>(),
                                parameters.child_value(1).get::<i64>(),
                            )
                        {
                            (player_call_cb.set_position)(path.to_string(), position);
                        }
                        invocation.return_value(None);
                    }
                    "OpenUri" => {
                        invocation.return_value(None);
                    }
                    _ => invocation.return_value(None),
                },
            )
            .property(move |_, _, _, _, prop| {
                if prop == "Position" {
                    return (player_get_cb.position_us)().to_variant();
                }
                let snapshot = player_get_state.borrow().clone();
                match prop {
                    "PlaybackStatus" => snapshot.playback_status.to_variant(),
                    "LoopStatus" => snapshot.loop_status.to_variant(),
                    "Rate" | "MinimumRate" | "MaximumRate" => 1.0_f64.to_variant(),
                    "Shuffle" => snapshot.shuffle.to_variant(),
                    "Metadata" => metadata_to_variant(&snapshot.metadata),
                    "Volume" => snapshot.volume.clamp(0.0, 1.0).to_variant(),
                    "CanGoNext" => snapshot.can_go_next.to_variant(),
                    "CanGoPrevious" => snapshot.can_go_previous.to_variant(),
                    "CanPlay" => snapshot.can_play.to_variant(),
                    "CanPause" => snapshot.can_pause.to_variant(),
                    "CanSeek" => snapshot.can_seek.to_variant(),
                    "CanControl" => true.to_variant(),
                    _ => "".to_variant(),
                }
            })
            .set_property(move |_, _, _, _, prop, value| match prop {
                "Volume" => {
                    if let Some(v) = value.get::<f64>()
                        && v.is_finite()
                    {
                        (player_set_cb.set_volume)(v.clamp(0.0, 1.0));
                        true
                    } else {
                        false
                    }
                }
                "Rate" => {
                    if let Some(v) = value.get::<f64>()
                        && v.is_finite()
                    {
                        if v <= 0.0 {
                            (player_set_cb.pause)();
                        }
                        true
                    } else {
                        false
                    }
                }
                "LoopStatus" => {
                    if let Some(status) = value.get::<String>() {
                        (player_set_cb.set_loop_status)(status);
                        true
                    } else {
                        false
                    }
                }
                "Shuffle" => {
                    if let Some(shuffle) = value.get::<bool>() {
                        (player_set_cb.set_shuffle)(shuffle);
                        true
                    } else {
                        false
                    }
                }
                _ => false,
            })
            .build()
        {
            Ok(reg) => reg,
            Err(_) => {
                let _ = connection.unregister_object(root_reg);
                return None;
            }
        };

        let owner_id = gio::bus_own_name_on_connection(
            &connection,
            bus_name,
            gio::BusNameOwnerFlags::NONE,
            |_, _| {},
            |_, _| {},
        );

        Some(Self {
            connection,
            root_reg: Some(root_reg),
            player_reg: Some(player_reg),
            owner_id: Some(owner_id),
            state,
        })
    }

    pub fn sync(&self, next: MprisState) {
        let changed = {
            let mut prev = self.state.borrow_mut();
            let diff = build_changed_properties(&prev, &next);
            if diff.is_some() {
                *prev = next;
            }
            diff
        };
        if let Some(params) = changed {
            let _ = self.connection.emit_signal(
                None,
                OBJECT_PATH,
                PROPERTIES_IFACE,
                "PropertiesChanged",
                Some(&params),
            );
        }
    }

    pub fn emit_seeked(&self, position_us: i64) {
        let params = (position_us.max(0),).to_variant();
        let _ =
            self.connection
                .emit_signal(None, OBJECT_PATH, PLAYER_IFACE, "Seeked", Some(&params));
    }
}

impl Drop for MprisService {
    fn drop(&mut self) {
        if let Some(owner_id) = self.owner_id.take() {
            gio::bus_unown_name(owner_id);
        }
        if let Some(reg) = self.player_reg.take() {
            let _ = self.connection.unregister_object(reg);
        }
        if let Some(reg) = self.root_reg.take() {
            let _ = self.connection.unregister_object(reg);
        }
    }
}

#[cfg(test)]
mod tests;
