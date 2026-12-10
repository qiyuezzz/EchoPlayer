//! 验证 MPRIS 接口描述、属性类型、封面缓存及总线上的方法调用与信号。

use std::cell::Cell;
use std::{
    fs,
    time::{SystemTime, UNIX_EPOCH},
};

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
    assert_eq!(
        art.get::<String>().unwrap(),
        "https://example.com/cover.jpg"
    );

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
    let uri =
        cache_art_bytes_in_dir(&dir, "//example.com/a.jpg", b"jpeg-bytes").expect("cached uri");
    assert!(uri.starts_with("file://"));
    let path = gio::File::for_uri(&uri).path().expect("local file path");
    assert_eq!(fs::read(&path).unwrap(), b"jpeg-bytes");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn dbus_wire_roundtrip_exposes_mpris_and_emits_signals() {
    let Ok(connection) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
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
                if signal.parameters.child_value(0).get::<String>().as_deref() == Some(PLAYER_IFACE)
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
