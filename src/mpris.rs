use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    time::{SystemTime, UNIX_EPOCH},
};

use adw::prelude::*;
use gtk::{gio, glib};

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
        let connection = app.dbus_connection().or_else(|| {
            gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok()
        })?;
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
            .method_call(move |_, _, _, _, method, _, invocation| {
                match method {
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
                }
            })
            .property(|_, _, _, _, prop| match prop {
                "CanQuit" | "CanRaise" => true.to_variant(),
                "HasTrackList" => false.to_variant(),
                "Identity" => IDENTITY.to_variant(),
                "DesktopEntry" => DESKTOP_ENTRY.to_variant(),
                "SupportedUriSchemes" | "SupportedMimeTypes" => {
                    Vec::<String>::new().to_variant()
                }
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
            .method_call(move |_, _, _, _, method, parameters, invocation| {
                match method {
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
                                parameters
                                    .child_value(0)
                                    .get::<glib::variant::ObjectPath>(),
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
                }
            })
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
        let _ = self.connection.emit_signal(
            None,
            OBJECT_PATH,
            PLAYER_IFACE,
            "Seeked",
            Some(&params),
        );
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

pub fn build_changed_properties(prev: &MprisState, next: &MprisState) -> Option<glib::Variant> {
    let dict = glib::VariantDict::new(None);
    let mut any = false;

    if prev.playback_status != next.playback_status {
        dict.insert("PlaybackStatus", next.playback_status);
        any = true;
    }
    if prev.loop_status != next.loop_status {
        dict.insert("LoopStatus", next.loop_status);
        any = true;
    }
    if prev.shuffle != next.shuffle {
        dict.insert("Shuffle", next.shuffle);
        any = true;
    }
    if prev.can_go_next != next.can_go_next {
        dict.insert("CanGoNext", next.can_go_next);
        any = true;
    }
    if prev.can_go_previous != next.can_go_previous {
        dict.insert("CanGoPrevious", next.can_go_previous);
        any = true;
    }
    if prev.can_play != next.can_play {
        dict.insert("CanPlay", next.can_play);
        any = true;
    }
    if prev.can_pause != next.can_pause {
        dict.insert("CanPause", next.can_pause);
        any = true;
    }
    if prev.can_seek != next.can_seek {
        dict.insert("CanSeek", next.can_seek);
        any = true;
    }
    if (prev.volume - next.volume).abs() > 1e-4 {
        dict.insert("Volume", next.volume.clamp(0.0, 1.0));
        any = true;
    }
    if prev.metadata != next.metadata {
        let meta = metadata_to_variant(&next.metadata);
        dict.insert_value("Metadata", &meta);
        any = true;
    }

    if !any {
        return None;
    }

    Some(glib::Variant::tuple_from_iter([
        PLAYER_IFACE.to_variant(),
        dict.end(),
        Vec::<String>::new().to_variant(),
    ]))
}

pub fn metadata_to_variant(meta: &MprisMetadata) -> glib::Variant {
    let dict = glib::VariantDict::new(None);
    if let Some(track_id) = &meta.track_id
        && let Ok(path) = glib::variant::ObjectPath::try_from(track_id.as_str())
    {
        dict.insert("mpris:trackid", &path);
    }
    if !meta.title.is_empty() {
        dict.insert("xesam:title", meta.title.as_str());
    }
    if !meta.artists.is_empty() {
        dict.insert("xesam:artist", &meta.artists);
    }
    if !meta.album.is_empty() {
        dict.insert("xesam:album", meta.album.as_str());
    }
    if meta.length_us > 0 {
        dict.insert("mpris:length", meta.length_us);
    }
    if let Some(art_url) = &meta.art_url
        && !art_url.is_empty()
    {
        dict.insert("mpris:artUrl", art_url.as_str());
    }
    if let Some(lyrics) = &meta.lyrics
        && !lyrics.is_empty()
    {
        dict.insert("xesam:asText", lyrics.as_str());
    }
    dict.end()
}

pub fn track_object_path(mid: &str) -> String {
    let sanitized: String = mid
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let suffix = if sanitized.is_empty() {
        "unknown"
    } else {
        sanitized.as_str()
    };
    format!("/io/github/echoplayer/track/{suffix}")
}

pub fn split_artists(artist: &str) -> Vec<String> {
    artist
        .split(" / ")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

pub fn normalize_art_url(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = if trimmed.starts_with("//") {
        format!("https:{trimmed}")
    } else {
        trimmed.to_owned()
    };
    if normalized.starts_with("http://")
        || normalized.starts_with("https://")
        || normalized.starts_with("file://")
    {
        Some(normalized)
    } else {
        None
    }
}

pub fn cached_art_uri(url: &str) -> Option<String> {
    let dir = art_cache_dir()?;
    let path = art_cache_path(&dir, url);
    path.is_file()
        .then(|| gio::File::for_path(&path).uri().to_string())
}

pub fn cache_art_bytes(url: &str, bytes: &[u8]) -> Option<String> {
    let dir = art_cache_dir()?;
    cache_art_bytes_in_dir(&dir, url, bytes)
}

fn cache_art_bytes_in_dir(dir: &Path, url: &str, bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    let normalized = normalize_art_url(url)?;
    fs::create_dir_all(dir).ok()?;
    let target = art_cache_path(dir, &normalized);
    if !target.is_file() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let tmp = dir.join(format!(".cover-{:016x}-{nonce}.tmp", fnv1a64(&normalized)));
        fs::write(&tmp, bytes).ok()?;
        if fs::rename(&tmp, &target).is_err() {
            let _ = fs::remove_file(&tmp);
            return None;
        }
        prune_art_cache(dir, 24);
    }
    Some(gio::File::for_path(&target).uri().to_string())
}

fn art_cache_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))?;
    Some(base.join("echoplayer").join("mpris"))
}

fn art_cache_path(dir: &Path, url: &str) -> PathBuf {
    let normalized = normalize_art_url(url).unwrap_or_else(|| url.to_owned());
    dir.join(format!("cover-{:016x}.img", fnv1a64(&normalized)))
}

fn fnv1a64(input: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in input.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn prune_art_cache(dir: &Path, max_files: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let name = path.file_name()?.to_str()?;
            if !(name.starts_with("cover-") && name.ends_with(".img")) {
                return None;
            }
            let modified = entry
                .metadata()
                .ok()
                .and_then(|meta| meta.modified().ok())
                .unwrap_or(UNIX_EPOCH);
            Some((modified, path))
        })
        .collect();
    if files.len() <= max_files {
        return;
    }
    files.sort_by_key(|(modified, _)| *modified);
    let remove_count = files.len() - max_files;
    for (_, path) in files.into_iter().take(remove_count) {
        let _ = fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn introspection_xml_parses_both_mpris_interfaces() {
        let node = gio::DBusNodeInfo::for_xml(MPRIS_XML).expect("valid MPRIS XML");
        let root = node
            .lookup_interface(ROOT_IFACE)
            .expect("root MPRIS interface");
        assert!(root.lookup_method("Raise").is_some());
        assert!(root.lookup_method("Quit").is_some());
        assert!(root.lookup_property("Identity").is_some());
        assert!(root.lookup_property("DesktopEntry").is_some());

        let player = node
            .lookup_interface(PLAYER_IFACE)
            .expect("player MPRIS interface");
        for method in [
            "Next",
            "Previous",
            "Pause",
            "PlayPause",
            "Stop",
            "Play",
            "Seek",
            "SetPosition",
            "OpenUri",
        ] {
            assert!(player.lookup_method(method).is_some(), "missing {method}");
        }
        assert!(player.lookup_signal("Seeked").is_some());
        for prop in [
            "PlaybackStatus",
            "LoopStatus",
            "Rate",
            "Shuffle",
            "Metadata",
            "Volume",
            "Position",
            "MinimumRate",
            "MaximumRate",
            "CanGoNext",
            "CanGoPrevious",
            "CanPlay",
            "CanPause",
            "CanSeek",
            "CanControl",
        ] {
            assert!(player.lookup_property(prop).is_some(), "missing {prop}");
        }
    }

    #[test]
    fn metadata_serializes_with_expected_dbus_types() {
        let empty = metadata_to_variant(&MprisMetadata::default());
        assert_eq!(empty.type_().as_str(), "a{sv}");
        assert_eq!(empty.n_children(), 0);

        let meta = MprisMetadata {
            track_id: Some(track_object_path("001abc-DEF")),
            title: "晴天".into(),
            artists: split_artists("周杰伦 / 合唱"),
            album: "叶惠美".into(),
            length_us: 269_000_000,
            art_url: Some("https://example.com/cover.jpg".into()),
            lyrics: Some("故事的小黄花\n从出生那年就飘着".into()),
        };
        let variant = metadata_to_variant(&meta);
        assert_eq!(variant.type_().as_str(), "a{sv}");

        let dict = glib::VariantDict::new(Some(&variant));
        let track_id = dict
            .lookup_value("mpris:trackid", None)
            .expect("trackid present");
        assert_eq!(track_id.type_().as_str(), "o");
        assert_eq!(
            track_id
                .get::<glib::variant::ObjectPath>()
                .unwrap()
                .as_str(),
            "/io/github/echoplayer/track/001abc_DEF"
        );

        let title = dict
            .lookup_value("xesam:title", None)
            .expect("title present");
        assert_eq!(title.type_().as_str(), "s");
        assert_eq!(title.get::<String>().unwrap(), "晴天");

        let artists = dict
            .lookup_value("xesam:artist", None)
            .expect("artist present");
        assert_eq!(artists.type_().as_str(), "as");
        assert_eq!(
            artists.get::<Vec<String>>().unwrap(),
            vec!["周杰伦".to_string(), "合唱".to_string()]
        );

        let album = dict
            .lookup_value("xesam:album", None)
            .expect("album present");
        assert_eq!(album.type_().as_str(), "s");
        assert_eq!(album.get::<String>().unwrap(), "叶惠美");

        let length = dict
            .lookup_value("mpris:length", None)
            .expect("length present");
        assert_eq!(length.type_().as_str(), "x");
        assert_eq!(length.get::<i64>().unwrap(), 269_000_000);

        let art = dict
            .lookup_value("mpris:artUrl", None)
            .expect("artUrl present");
        assert_eq!(art.type_().as_str(), "s");
        assert_eq!(art.get::<String>().unwrap(), "https://example.com/cover.jpg");

        let lyrics = dict
            .lookup_value("xesam:asText", None)
            .expect("asText present");
        assert_eq!(lyrics.type_().as_str(), "s");
        assert_eq!(
            lyrics.get::<String>().unwrap(),
            "故事的小黄花\n从出生那年就飘着"
        );
    }

    #[test]
    fn properties_changed_diff_skips_unchanged_and_unwraps_metadata() {
        let base = MprisState::default();
        assert!(build_changed_properties(&base, &base).is_none());

        let mut next = base.clone();
        next.playback_status = "Playing";
        next.loop_status = "Track";
        next.shuffle = true;
        next.can_play = true;
        next.can_pause = true;
        next.can_go_next = true;
        next.volume = 0.85;
        next.metadata = MprisMetadata {
            track_id: Some(track_object_path("abc")),
            title: "Song".into(),
            artists: vec!["Artist".into()],
            album: "Album".into(),
            length_us: 120_000_000,
            art_url: None,
            lyrics: None,
        };

        let signal = build_changed_properties(&base, &next).expect("changed properties");
        assert_eq!(signal.type_().as_str(), "(sa{sv}as)");
        assert_eq!(signal.child_value(0).get::<String>().unwrap(), PLAYER_IFACE);

        let changed_dict = glib::VariantDict::new(Some(&signal.child_value(1)));
        assert_eq!(
            changed_dict
                .lookup::<String>("PlaybackStatus")
                .unwrap()
                .as_deref(),
            Some("Playing")
        );
        assert_eq!(
            changed_dict
                .lookup::<String>("LoopStatus")
                .unwrap()
                .as_deref(),
            Some("Track")
        );
        assert_eq!(changed_dict.lookup::<bool>("Shuffle").unwrap(), Some(true));
        let meta_val = changed_dict
            .lookup_value("Metadata", None)
            .expect("Metadata in diff");
        assert_eq!(meta_val.type_().as_str(), "a{sv}");
        assert!(!changed_dict.contains("Position"));
        assert!(!changed_dict.contains("CanGoPrevious"));
    }

    #[test]
    fn art_url_normalization_and_local_cache_work() {
        assert_eq!(
            normalize_art_url("//y.gtimg.cn/music/photo.jpg").as_deref(),
            Some("https://y.gtimg.cn/music/photo.jpg")
        );
        assert_eq!(normalize_art_url("javascript:alert(1)"), None);
        assert_eq!(track_object_path(""), "/io/github/echoplayer/track/unknown");

        let dir = std::env::temp_dir().join(format!(
            "echoplayer-mpris-test-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let uri = cache_art_bytes_in_dir(&dir, "//example.com/a.jpg", b"jpeg-bytes")
            .expect("cached uri");
        assert!(uri.starts_with("file://"));
        let path = gio::File::for_uri(&uri).path().expect("local file path");
        assert_eq!(fs::read(&path).unwrap(), b"jpeg-bytes");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dbus_wire_roundtrip_exposes_mpris_and_emits_signals() {
        let Ok(connection) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
        else {
            return;
        };

        let main_loop = glib::MainLoop::new(None, false);
        let play_pause_hits = Rc::new(Cell::new(0u32));
        let next_hits = Rc::new(Cell::new(0u32));
        let seek_offset = Rc::new(Cell::new(0i64));
        let set_pos = Rc::new(RefCell::new((String::new(), 0i64)));
        let set_vol = Rc::new(Cell::new(0.0f64));

        let bus_name = format!(
            "org.mpris.MediaPlayer2.io.github.echoplayer.Test{}",
            std::process::id()
        );
        let service = MprisService::register_on_connection(
            connection.clone(),
            &bus_name,
            MprisCallbacks {
                position_us: Box::new(|| 42_000_000),
                raise: Box::new(|| {}),
                quit: Box::new(|| {}),
                next: {
                    let next_hits = next_hits.clone();
                    Box::new(move || next_hits.set(next_hits.get() + 1))
                },
                previous: Box::new(|| {}),
                play: Box::new(|| {}),
                pause: Box::new(|| {}),
                play_pause: {
                    let play_pause_hits = play_pause_hits.clone();
                    Box::new(move || play_pause_hits.set(play_pause_hits.get() + 1))
                },
                stop: Box::new(|| {}),
                seek: {
                    let seek_offset = seek_offset.clone();
                    Box::new(move |offset| seek_offset.set(offset))
                },
                set_position: {
                    let set_pos = set_pos.clone();
                    Box::new(move |track_id, pos| {
                        *set_pos.borrow_mut() = (track_id, pos);
                    })
                },
                set_volume: {
                    let set_vol = set_vol.clone();
                    Box::new(move |v| set_vol.set(v))
                },
                set_loop_status: Box::new(|_| {}),
                set_shuffle: Box::new(|_| {}),
            },
        )
        .expect("MprisService registration");

        let props_changed_count = Rc::new(Cell::new(0u32));
        let seeked_pos = Rc::new(Cell::new(-1i64));
        let unique_name = connection.unique_name().expect("unique bus name");
        let sub_props = connection.subscribe_to_signal(
            Some(unique_name.as_str()),
            Some(PROPERTIES_IFACE),
            Some("PropertiesChanged"),
            Some(OBJECT_PATH),
            None,
            gio::DBusSignalFlags::NONE,
            {
                let props_changed_count = props_changed_count.clone();
                move |signal| {
                    if signal.parameters.child_value(0).get::<String>().as_deref()
                        == Some(PLAYER_IFACE)
                    {
                        props_changed_count.set(props_changed_count.get() + 1);
                    }
                }
            },
        );
        let sub_seeked = connection.subscribe_to_signal(
            Some(unique_name.as_str()),
            Some(PLAYER_IFACE),
            Some("Seeked"),
            Some(OBJECT_PATH),
            None,
            gio::DBusSignalFlags::NONE,
            {
                let seeked_pos = seeked_pos.clone();
                move |signal| {
                    if let Some(pos) = signal.parameters.child_value(0).get::<i64>() {
                        seeked_pos.set(pos);
                    }
                }
            },
        );

        let loop_done = main_loop.clone();
        let conn_client = connection.clone();
        let target_name = unique_name.to_string();
        let pp_hits = play_pause_hits.clone();
        let nx_hits = next_hits.clone();
        let sk_off = seek_offset.clone();
        let sp_val = set_pos.clone();
        let sv_val = set_vol.clone();
        let pc_cnt = props_changed_count.clone();
        let sk_pos = seeked_pos.clone();

        glib::spawn_future_local(async move {
            let root_props = conn_client
                .call_future(
                    Some(&target_name),
                    OBJECT_PATH,
                    PROPERTIES_IFACE,
                    "GetAll",
                    Some(&(ROOT_IFACE,).to_variant()),
                    None,
                    gio::DBusCallFlags::NONE,
                    2000,
                )
                .await
                .expect("GetAll root properties");
            let root_dict = glib::VariantDict::new(Some(&root_props.child_value(0)));
            assert_eq!(
                root_dict.lookup::<String>("Identity").unwrap().as_deref(),
                Some(IDENTITY)
            );
            assert_eq!(
                root_dict
                    .lookup::<String>("DesktopEntry")
                    .unwrap()
                    .as_deref(),
                Some(DESKTOP_ENTRY)
            );

            let player_props = conn_client
                .call_future(
                    Some(&target_name),
                    OBJECT_PATH,
                    PROPERTIES_IFACE,
                    "GetAll",
                    Some(&(PLAYER_IFACE,).to_variant()),
                    None,
                    gio::DBusCallFlags::NONE,
                    2000,
                )
                .await
                .expect("GetAll player properties");
            let player_dict = glib::VariantDict::new(Some(&player_props.child_value(0)));
            assert_eq!(
                player_dict
                    .lookup::<String>("PlaybackStatus")
                    .unwrap()
                    .as_deref(),
                Some("Stopped")
            );
            assert_eq!(
                player_dict.lookup::<i64>("Position").unwrap(),
                Some(42_000_000)
            );

            conn_client
                .call_future(
                    Some(&target_name),
                    OBJECT_PATH,
                    PLAYER_IFACE,
                    "PlayPause",
                    None,
                    None,
                    gio::DBusCallFlags::NONE,
                    2000,
                )
                .await
                .expect("PlayPause call");
            conn_client
                .call_future(
                    Some(&target_name),
                    OBJECT_PATH,
                    PLAYER_IFACE,
                    "Next",
                    None,
                    None,
                    gio::DBusCallFlags::NONE,
                    2000,
                )
                .await
                .expect("Next call");
            conn_client
                .call_future(
                    Some(&target_name),
                    OBJECT_PATH,
                    PLAYER_IFACE,
                    "Seek",
                    Some(&(5_000_000_i64,).to_variant()),
                    None,
                    gio::DBusCallFlags::NONE,
                    2000,
                )
                .await
                .expect("Seek call");
            let obj_path = glib::variant::ObjectPath::try_from("/io/github/echoplayer/track/mid1")
                .expect("valid object path");
            conn_client
                .call_future(
                    Some(&target_name),
                    OBJECT_PATH,
                    PLAYER_IFACE,
                    "SetPosition",
                    Some(&(&obj_path, 90_000_000_i64).to_variant()),
                    None,
                    gio::DBusCallFlags::NONE,
                    2000,
                )
                .await
                .expect("SetPosition call");
            conn_client
                .call_future(
                    Some(&target_name),
                    OBJECT_PATH,
                    PROPERTIES_IFACE,
                    "Set",
                    Some(&(PLAYER_IFACE, "Volume", 0.42_f64.to_variant()).to_variant()),
                    None,
                    gio::DBusCallFlags::NONE,
                    2000,
                )
                .await
                .expect("Set Volume call");

            service.sync(MprisState {
                playback_status: "Playing",
                loop_status: "Track",
                shuffle: false,
                can_go_next: true,
                can_go_previous: false,
                can_play: true,
                can_pause: true,
                can_seek: true,
                volume: 0.42,
                metadata: MprisMetadata {
                    track_id: Some(track_object_path("mid1")),
                    title: "Track One".into(),
                    artists: vec!["Singer".into()],
                    album: "Album".into(),
                    length_us: 180_000_000,
                    art_url: None,
                    lyrics: Some("Line 1\nLine 2".into()),
                },
            });
            service.sync(MprisState {
                playback_status: "Playing",
                loop_status: "None",
                shuffle: true,
                can_go_next: true,
                can_go_previous: false,
                can_play: true,
                can_pause: true,
                can_seek: true,
                volume: 0.42,
                metadata: MprisMetadata {
                    track_id: Some(track_object_path("mid1")),
                    title: "Line 1".into(),
                    artists: Vec::new(),
                    album: "Album".into(),
                    length_us: 180_000_000,
                    art_url: None,
                    lyrics: Some("Line 1\nLine 2".into()),
                },
            });
            service.emit_seeked(90_000_000);

            glib::timeout_add_local_once(std::time::Duration::from_millis(80), move || {
                assert_eq!(pp_hits.get(), 1);
                assert_eq!(nx_hits.get(), 1);
                assert_eq!(sk_off.get(), 5_000_000);
                assert_eq!(
                    *sp_val.borrow(),
                    ("/io/github/echoplayer/track/mid1".to_string(), 90_000_000)
                );
                assert!((sv_val.get() - 0.42).abs() < 1e-6);
                assert!(pc_cnt.get() >= 2);
                assert_eq!(sk_pos.get(), 90_000_000);
                drop(service);
                loop_done.quit();
            });
        });

        main_loop.run();
        drop(sub_props);
        drop(sub_seeked);
    }
}
